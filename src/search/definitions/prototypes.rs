//! A visible constructor can have explicitly requested methods outside its
//! declaration. Keep these assignments out of primary definition ranking.
use super::*;
use related::commonjs::{named, single, unambiguous};
use support::{range, text};

fn member<'t>(n: Node<'t>) -> Option<(Node<'t>, Node<'t>)> {
    (n.kind() == "member_expression").then_some(())?;
    Some((
        n.child_by_field_name("object")?,
        n.child_by_field_name("property")?,
    ))
}

// Account for every use of the constructor. Unknown aliases, shadowing,
// computed keys, prototype replacement and conditional writes all veto it.
fn methods<'a>(d: &'a Candidate, names: &[&str]) -> Option<Vec<(&'a str, SearchResult)>> {
    let (src, tree) = d.snapshot()?;
    let root = tree.root_node();
    let decl = support::focus_node(root, d.lines)?;
    if src.len() > 192 * 1024 || decl.parent()? != root || text(decl, src) != d.code {
        return None;
    }
    let mut seen = HashSet::new();
    let mut hits = Vec::new();
    let mut uses = HashSet::from([decl.child_by_field_name("name")?]);
    for stmt in named(root) {
        let assign = support::unwrap_declaration(stmt);
        if stmt.kind() != "expression_statement" || assign.kind() != "assignment_expression" {
            continue;
        }
        let Some((proto, key)) = member(assign.child_by_field_name("left")?) else {
            continue;
        };
        let Some((owner, property)) = member(proto) else {
            continue;
        };
        if text(owner, src) != d.name || text(property, src) != "prototype" {
            continue;
        }
        let function = assign.child_by_field_name("right")?;
        let name = text(key, src);
        if owner.kind() != "identifier"
            || function.kind() != "function_expression"
            || !seen.insert(name)
        {
            return None;
        }
        uses.insert(owner);
        if names.contains(&name) {
            let hit = SearchResult {
                file: d.path.to_string_lossy().into_owned(),
                lines: range(stmt),
                code: text(stmt, src).into(),
                context_role: Some(ContextRole::Related),
                node_type: function.kind().into(),
                ..Default::default()
            };
            hits.push((name, hit));
        }
    }
    if !(1..=2).contains(&hits.len()) {
        return None;
    }
    let mut stores = HashSet::new();
    if !unambiguous(root, src, |id, token| {
        token != d.name
            || uses.contains(&id)
            || id.parent().is_some_and(|p| {
                // A constructor stored as a field or exported by name.
                (p.kind() == "new_expression" && p.child_by_field_name("constructor") == Some(id))
                    || p.kind() == "assignment_expression"
                        && p.child_by_field_name("right") == Some(id)
                        && p.child_by_field_name("left").and_then(member).is_some_and(
                            |(obj, key)| {
                                stores.insert(text(key, src));
                                matches!(text(obj, src), "this" | "exports" | "module.exports")
                            },
                        )
            })
    }) {
        return None;
    }
    // A field can expose a second path to the prototype. Permit storage,
    // but do not follow a later read through this field or an export alias.
    let mut todo = vec![root];
    while let Some(n) = todo.pop() {
        todo.extend(named(n));
        // A stored or passed instance can acquire its own implementation
        // without an assignment spelled `this.method = ...`.
        if n.kind() == "this"
            && decl.byte_range().contains(&n.start_byte())
            && !n.parent().is_some_and(|p| {
                p.kind() == "member_expression" && p.child_by_field_name("object") == Some(n)
            })
        {
            return None;
        }
        let Some(obj) = n.child_by_field_name("object") else {
            continue;
        };
        let receiver = text(obj, src);
        if !matches!(receiver, "this" | "exports" | "module.exports") {
            continue;
        }
        let inside = receiver == "this" && decl.byte_range().contains(&n.start_byte());
        let Some((_, key)) = member(n) else {
            if inside || !stores.is_empty() {
                return None;
            }
            continue;
        };
        let name = text(key, src);
        let write = n.parent().is_some_and(|p| {
            p.kind() == "assignment_expression" && p.child_by_field_name("left") == Some(n)
        });
        if (inside && hits.iter().any(|(method, _)| *method == name))
            || (stores.contains(name) && !write)
        {
            return None;
        }
    }
    Some(hits)
}

// A requested CommonJS operation may show how both methods are used
// together. Require direct calls on the same local, never infer its type.
fn corroborates(d: &Candidate, pair: &[&str]) -> Option<()> {
    let (src, tree) = d.snapshot()?;
    let root = tree.root_node();
    if src.len() > 192 * 1024 {
        return None;
    }
    let stmt = single(named(root).filter(|n| range(*n) == d.lines))?;
    let assign = stmt.named_child(0)?;
    let (module, key) = member(assign.child_by_field_name("left")?)?;
    if text(stmt, src) != d.code
        || text(module, src) != "module.exports"
        || assign.kind() != "assignment_expression"
    {
        return None;
    }
    if !unambiguous(root, src, |n, name| {
        if name != "module" {
            return name != "exports";
        }
        let Some(value) = n.parent().filter(|p| text(*p, src) == "module.exports") else {
            return false;
        };
        let Some(parent) = value.parent() else {
            return false;
        };
        if parent.kind() == "arguments" {
            return parent
                .parent()
                .is_some_and(|p| p.kind() == "new_expression");
        }
        let Some((_, prop)) = member(parent) else {
            return false;
        };
        prop == key
            || text(prop, src) != text(key, src)
            || parent.parent().is_some_and(|p| {
                p.kind() == "assignment_expression"
                    && p.child_by_field_name("right") == Some(parent)
            })
    }) {
        return None;
    }
    let body = assign
        .child_by_field_name("right")?
        .child_by_field_name("body")?;
    let mut locals = HashMap::new();
    let mut calls = HashSet::new();
    let mut uses = HashSet::new();
    let mut receiver = None;
    for stmt in named(body) {
        let decl = support::unwrap_declaration(stmt);
        let call = if decl.kind() == "variable_declarator" {
            let id = decl.child_by_field_name("name")?;
            if locals.insert(text(id, src), id).is_some() {
                return None;
            }
            decl.child_by_field_name("value")?
        } else {
            decl
        };
        let Some((obj, key)) = call.child_by_field_name("function").and_then(member) else {
            continue;
        };
        if call.kind() == "call_expression" && pair.contains(&text(key, src)) {
            let id = text(obj, src);
            if *receiver.get_or_insert(id) != id {
                return None;
            }
            uses.insert(*locals.get(id)?);
            uses.insert(obj);
            calls.insert(text(key, src));
        }
    }
    (calls.len() == 2 && unambiguous(body, src, |n, s| Some(s) != receiver || uses.contains(&n)))
        .then_some(())
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
    allowed: &HashSet<PathBuf>,
) {
    let [query] = options.queries else { return };
    let names: Vec<_> = query.split_whitespace().collect();
    let usable = |d: &Candidate| {
        d.eligible
            && !d.test
            && !d.ambiguous
            && allowed.contains(&*d.path)
            && matches!(
                d.path.extension().and_then(|s| s.to_str()),
                Some("js" | "jsx" | "ts" | "tsx" | "cjs" | "mjs")
            )
    };
    let Some(anchor) = single(docs.iter().filter(|d| {
        d.kind == "function_declaration"
            && usable(d)
            && d.linkable
            && names.contains(&d.name.as_str())
            && out.iter().any(|h| {
                Path::new(&h.file) == d.path.as_path() && h.lines == d.lines && h.code == d.code
            })
    })) else {
        return;
    };
    let Some(hits) = methods(anchor, &names) else {
        return;
    };
    let mut add = |hit: SearchResult| {
        if hit.lines.1 - hit.lines.0 >= FULL_LINES
            || hit.code.len() > FULL_BYTES
            || count_block_tokens(&hit.code) > 520
            || out.len() >= options.max_results.unwrap_or(usize::MAX)
            || out
                .iter()
                .any(|h| h.file == hit.file && h.lines.0 <= hit.lines.1 && hit.lines.0 <= h.lines.1)
            || !fits_page(out, None, &hit.code, options)
        {
            return false;
        }
        out.push(hit);
        true
    };
    let pair: Vec<_> = hits
        .into_iter()
        .filter_map(|(name, hit)| add(hit).then_some(name))
        .collect();
    if pair.len() == 2 {
        if let Some(d) = single(docs.iter().filter(|d| {
            d.kind == "function_expression"
                && usable(d)
                && d.name
                    .strip_prefix('.')
                    .is_some_and(|name| names.contains(&name))
                && d.code.starts_with("module.exports.")
        })) {
            if corroborates(d, &pair).is_some() {
                add(result(d, ContextRole::Related, intent));
            }
        }
    }
}
