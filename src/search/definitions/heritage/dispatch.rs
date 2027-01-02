//! Resolve an explicit call on the parent of a visible method. The
//! imported body need not share any words with the original query.
use super::*;

pub(super) fn stable(root: Node, class: Node, src: &str, owner: &str) -> bool {
    !support::conditional_name(root, src, &[owner, base(class, src).unwrap_or(owner)])
}

fn ordinary(n: Node) -> bool {
    matches!(n.kind(), "method_definition" | "function_definition")
        && !n
            .children(&mut n.walk())
            .any(|c| matches!(c.kind(), "get" | "set" | "decorator"))
        && !n
            .prev_named_sibling()
            .is_some_and(|p| p.kind() == "decorator")
}

// Reject parameter, local and module shadowing of Python's builtin.
// A plain use as the callee of another super() is harmless.
fn builtin(root: Node, src: &str) -> bool {
    let mut todo = vec![root];
    while let Some(n) = todo.pop() {
        if n.kind() == "identifier"
            && text(n, src) == "super"
            && !n
                .parent()
                .is_some_and(|p| p.child_by_field_name("function") == Some(n))
        {
            return false;
        }
        todo.extend(named(n));
    }
    true
}

fn invocation(d: &Candidate, hit: &SearchResult, query: &str) -> Option<(String, usize)> {
    let python = language(&d.path)?;
    let rows = within::visible(hit, d)?;
    d.with_body(|body, src| {
        let method = body.parent()?;
        let class = method.parent()?.parent()?;
        if !ordinary(method)
            || support::range(class) != d.owner_range
            || class_name(class, src)? != owner(d)
            || python
                && (support::receiver_binding(method, src).is_none()
                    || !builtin(d.snapshot()?.1.root_node(), src))
        {
            return None;
        }
        let returned = terminal::returned(method);
        let mut todo = vec![body];
        let mut best = None;
        while let Some(n) = todo.pop() {
            if matches!(
                n.kind(),
                "class" | "class_declaration" | "class_definition" | "lambda" | "arrow_function"
            ) || within::nested_function(n)
            {
                continue;
            }
            todo.extend(named(n));
            let Some(f) = n.child_by_field_name("function") else {
                continue;
            };
            let Some(obj) = f.child_by_field_name("object") else {
                continue;
            };
            let id = if python {
                if obj.kind() != "call" || text(obj, src) != "super()" {
                    continue;
                }
                f.child_by_field_name("attribute")?
            } else {
                if obj.kind() != "super" {
                    continue;
                }
                f.child_by_field_name("property")?
            };
            let line = id.start_position().row + 1;
            if !(obj.start_position().row + 1..=line).all(|i| rows.contains(&i)) {
                continue;
            }
            let name = text(id, src);
            // Python mangles private names separately for each class.
            if python && name.starts_with("__") && !name.ends_with("__") {
                continue;
            }
            // A returned value takes priority over an earlier side effect
            // unless the question asks about a specific method.
            let requested = query
                .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '$')
                .any(|word| word == name);
            let key = (name != d.name, !requested, returned != Some(n), line, name);
            best = Some(best.map_or(key, |prev| key.min(prev)));
        }
        best.map(|(_, _, _, line, name)| (name.to_owned(), line))
    })
}

fn resolve_parent(
    d: &Candidate,
    hit: &SearchResult,
    allowed: &HashSet<PathBuf>,
    query: &str,
) -> Option<(String, SearchResult)> {
    if d.test || d.ambiguous || d.lexical_owner || d.owner.is_empty() {
        return None;
    }
    let (name, site) = invocation(d, hit, query)?;
    let member = Member {
        token: &name,
        scope: owner(d),
        name: &name,
    };
    let (parent, _) = follow(
        Some(d),
        &member,
        &d.path,
        &mut vec![],
        allowed,
        |path, class, method, src, tree| {
            let lines = support::range(method);
            if !ordinary(method)
                || support::static_method(method) != d.static_method
                || path == d.path.as_path() && lines.0 <= d.lines.1 && d.lines.0 <= lines.1
                || named(class.child_by_field_name("body")?).any(|s| {
                    s != method && !s.is_extra() && {
                        let span = support::range(s);
                        span.0 <= lines.1 && lines.0 <= span.1
                    }
                })
                || !navigation::test_free(
                    tree,
                    src,
                    get_language_impl(path.extension()?.to_str()?)?.as_ref(),
                    lines,
                )
            {
                return None;
            }
            Some(SearchResult {
                file: path.to_string_lossy().into_owned(),
                lines,
                code: text(method, src).to_owned(),
                node_type: method.kind().to_owned(),
                context_role: Some(ContextRole::Support),
                parent_context: Some(vec![crate::models::ParentContext {
                    node_type: "owner".into(),
                    start_line: support::range(class).0,
                    end_line: support::range(class).1,
                    context_line: class_name(class, src)?.to_owned(),
                    preceding_comments: vec![],
                }]),
                call_site: Some(crate::models::CallSite::at(&d.path, site)),
                ..Default::default()
            })
        },
    )?;
    Some((name, parent?))
}

pub(in crate::search::definitions) fn add_parent(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    allowed: &HashSet<PathBuf>,
    options: &SearchOptions<'_>,
) {
    if options.max_results == Some(1) {
        return;
    }
    let Some(hit) = out.first().filter(|hit| hit.code.contains("super")) else {
        return;
    };
    let Some(d) = docs
        .iter()
        .find(|d| d.path.as_path() == Path::new(&hit.file) && d.lines == hit.lines)
    else {
        return;
    };
    let query = options.queries.first().map_or("", |q| q.as_str());
    let Some((name, parent)) = resolve_parent(d, hit, allowed, query) else {
        return;
    };
    // Only suppress an incidental namesake of the requested override.
    // Preserve other operations, explicit comparisons and independent edges.
    let override_lookup =
        name == d.name && query.contains(owner(d)) && d.code.matches(&name).count() == 2;
    out.retain(|r| {
        if r.file == parent.file && r.lines.0 == parent.lines.0 {
            return false;
        }
        !override_lookup
            || r.context_role != Some(ContextRole::Support)
            || r.call_site.is_some()
            || !docs.iter().any(|other| {
                other.path.as_path() == Path::new(&r.file)
                    && other.lines == r.lines
                    && other.name == name
                    && !other.owner.is_empty()
                    && !query.contains(owner(other))
            })
    });
    out.insert(1, parent);
}
