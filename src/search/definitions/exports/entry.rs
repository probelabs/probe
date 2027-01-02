//! Recover small single-operation modules before the lexical fallback.
//! Require a named export and an actual call to another ranked export.
use super::*;
use crate::search::search_output::is_function;
use related::commonjs::imported_call;

// Stop at the body of the exported function (or the sole callback
// supplied to its wrapper). A nested closure has its own call sites.
fn callable(def: Node<'_>) -> Option<Node<'_>> {
    let decl = support::unwrap_declaration(def);
    if decl.kind() == "function_declaration" {
        return Some(decl);
    }
    let value = decl.child_by_field_name("value")?;
    let inner = if value.kind() == "call_expression" {
        single(named(value.child_by_field_name("arguments")?))?
    } else {
        value
    };
    matches!(inner.kind(), "function_expression" | "arrow_function").then_some(inner)
}

fn declaration<'t>(root: Node<'t>, src: &str, name: &str) -> Option<Node<'t>> {
    let export = export_value(root, src)?;
    if export.kind() != "identifier" || text(export, src) != name {
        return None;
    }
    let def = single(named(root).filter(|n| {
        let decl = match n.kind() {
            "function_declaration" => *n,
            "variable_declaration" | "lexical_declaration" if n.named_child_count() == 1 => {
                support::unwrap_declaration(*n)
            }
            _ => return false,
        };
        decl.child_by_field_name("name")
            .is_some_and(|id| text(id, src) == name)
    }))?;
    let decl = support::unwrap_declaration(def);
    callable(def)?;
    let id = decl.child_by_field_name("name")?;
    unambiguous(root, src, |n, s| s != name || n == id || n == export).then_some(def)
}

fn helper<'a>(
    path: &Path,
    src: &str,
    def: Node<'_>,
    include_callback: bool,
    docs: &'a [Candidate],
    allowed: &HashSet<PathBuf>,
) -> Option<(usize, &'a Candidate)> {
    let root = def.parent()?;
    let mut calls = HashSet::new();
    let body = callable(def)?.child_by_field_name("body")?;
    let mut pending = vec![body];
    while let Some(n) = pending.pop() {
        if is_function(n.kind()) || n.kind() == "generator_function" {
            // Only after the entry has been established, a higher ranked
            // helper in a callback supplied to the returned call is relevant.
            // A function merely returned, assigned or declared is insufficient.
            if include_callback && matches!(n.kind(), "function_expression" | "arrow_function") {
                let args = n.parent()?;
                if args.kind() == "arguments"
                    && args.parent().is_some_and(|call| {
                        call.kind() == "call_expression"
                            && call.parent().is_some_and(|ret| {
                                ret.kind() == "return_statement" && ret.parent() == Some(body)
                            })
                    })
                {
                    pending.push(n.child_by_field_name("body")?);
                }
            }
            continue;
        }
        if n.kind() == "call_expression" {
            let fun = n.child_by_field_name("function")?;
            if fun.kind() == "identifier" {
                calls.insert(text(fun, src));
            }
        }
        pending.extend(named(n));
    }
    docs.iter().enumerate().find(|(_, d)| {
        if !d.eligible
            || d.lexical_owner
            || d.test
            || !d.owner.is_empty()
            || d.ambiguous
            || d.kind != "function_declaration"
            || d.lines.1 - d.lines.0 >= 64
            || d.code.len() > FULL_BYTES
            || !calls.contains(d.name.as_str())
            || d.path.as_path() == path
            || imported_call(root, src, &d.name, path, allowed).as_ref() != Some(&*d.path)
        {
            return false;
        }
        d.snapshot().is_some_and(|(src, tree)| {
            declaration(tree.root_node(), src, &d.name)
                .is_some_and(|n| range(n) == d.lines && text(n, src) == d.code)
        })
    })
}

pub(in crate::search::definitions) fn select(
    pool: &[&EarlyRankResult],
    docs: &[Candidate],
    allowed: &HashSet<PathBuf>,
    intent: &Intent,
    options: &SearchOptions<'_>,
) -> Option<Vec<SearchResult>> {
    let [query] = options.queries else {
        return None;
    };
    if options.dry_run
        || options.exclude_filenames
        || intent.identifier.is_some()
        || intent.forced
        || options.max_results.is_some_and(|n| n < 2)
        || !docs.iter().take(12).any(|d| {
            d.kind == "function_declaration" && d.path.extension().is_some_and(|e| e == "js")
        })
    {
        return None;
    }
    let names: Vec<_> = query
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| compound(s))
        .collect();
    let paths = pool.iter().take(CANDIDATE_FILES).filter_map(|f| {
        let path = &f.path;
        let name = path.file_stem()?.to_str()?;
        (path.extension()? == "js"
            && names.contains(&name)
            && allowed.contains(path)
            && !is_test_file(path))
        .then_some((path, name))
    });
    // A filename must not displace a competing exact declaration.
    // A bundle can repeat the standalone function with deeper indentation.
    let paths = paths.filter(|(path, name)| {
        let local = docs.iter().find(|d| {
            d.eligible
                && d.path.as_path() == path.as_path()
                && d.name == *name
                && d.kind == "function_declaration"
                && !d.lexical_owner
        });
        !docs.iter().any(|d| {
            d.eligible
                && !d.test
                && d.path.as_path() != path.as_path()
                && names.contains(&d.name.as_str())
                && !local.is_some_and(|l| {
                    d.kind == l.kind
                        && d.name == l.name
                        && d.path.extension() == path.extension()
                        && d.code
                            .lines()
                            .map(str::trim_start)
                            .eq(l.code.lines().map(str::trim_start))
                })
        })
    });
    let docs = &docs[..docs.len().min(12)];
    paths
        .filter(|(p, _)| {
            docs.iter()
                .any(|d| d.eligible && !d.test && d.path.parent() == p.parent())
        })
        .take(3)
        .find_map(|(path, name)| build(path, name, docs, allowed, intent, options))
}

fn build(
    path: &Path,
    name: &str,
    docs: &[Candidate],
    allowed: &HashSet<PathBuf>,
    intent: &Intent,
    options: &SearchOptions<'_>,
) -> Option<Vec<SearchResult>> {
    let (src, tree) = related::parse(path)?;
    let def = declaration(tree.root_node(), &src, name)?;
    let mut first = snippet(path, &src, def, def)?;
    first.context_role = Some(ContextRole::Primary);
    let (rank, second) = helper(path, &src, def, false, docs, allowed)?;
    let mut out = vec![first];
    if !fits_page(&out, None, &second.code, options) {
        return None;
    }
    out.push(result(second, ContextRole::Related, intent));
    // Only carry a nested decision forward when its own independent
    // search evidence outranks the intermediate function.
    if rank > 0 && options.max_results.is_none_or(|n| n >= 3) {
        if let Some((_, d)) = second
            .snapshot()
            .and_then(|(src, tree)| {
                let decl = support::focus_node(tree.root_node(), second.lines)?;
                helper(&second.path, src, decl, true, &docs[..rank], allowed)
            })
            .filter(|(_, d)| d.path.as_path() != path && fits_page(&out, None, &d.code, options))
        {
            out.push(result(d, ContextRole::Related, intent));
        }
    }
    for (i, h) in out.iter_mut().enumerate() {
        h.rank = Some(i + 1)
    }
    Some(out)
}
