//! When both endpoints are already in the outline, show the single import
//! that explains their different names. No cold read or speculative call.
use super::*;
use related::commonjs::{named, single};
use support::{range, text};

fn source<'a>(path: &Path, docs: &'a [Candidate]) -> Option<(&'a str, Node<'a>)> {
    let doc = docs.iter().find(|d| d.path.as_path() == path && !d.test)?;
    let (src, tree) = doc.snapshot.get()?.as_ref()?;
    let root = tree.root_node();
    (!root.has_error()).then_some((src, root))
}

fn target(imp: &related::Import, out: &[SearchResult], docs: &[Candidate]) -> Option<()> {
    let (src, root) = source(&imp.file, docs)?;
    if support::conditional_name(root, src, &[&imp.symbol]) {
        return None;
    }
    let export = single(named(root).filter(|&n| {
        let default = n.kind() == "export_statement"
            && n.children(&mut n.walk()).any(|t| t.kind() == "default");
        if default {
            return imp.symbol == "default";
        }
        matches!(
            n.kind(),
            "function_definition" | "class_definition" | "export_statement"
        ) && support::unwrap_declaration(n)
            .child_by_field_name("name")
            .is_some_and(|id| text(id, src) == imp.symbol)
    }))?;
    if imp.symbol == "default" {
        let value = export
            .child_by_field_name("declaration")
            .or_else(|| export.child_by_field_name("value"))?;
        if text(value.child_by_field_name("name").unwrap_or(value), src) == imp.local {
            return None;
        }
    }
    let line = range(export).0;
    out.iter()
        .any(|h| {
            Path::new(&h.file) == imp.file
                && h.lines.0 <= line
                && h.lines.1 >= line
                && arguments::visible(h, src).is_some_and(|shown| shown.contains(&line))
        })
        .then_some(())
}

fn binding(
    path: &Path,
    out: &[SearchResult],
    docs: &[Candidate],
    allowed: &HashSet<PathBuf>,
) -> Option<SearchResult> {
    let (src, root) = source(path, docs)?;
    if !src.contains("import")
        || named(root).any(|n| {
            n.kind() == "import_from_statement" && named(n).any(|t| t.kind() == "wildcard_import")
        })
    {
        return None;
    }
    let bindings = support::module_bindings(root, src);
    for (imp, stmt) in related::import_sites(path, allowed, root, src, None) {
        let name = imp.local.as_str();
        if imp.symbol == "*"
            || name == imp.symbol
            || bindings.get(name) != Some(&support::Binding::Import)
            || !out.iter().any(|h| Path::new(&h.file) == imp.file)
            || support::conditional_name(root, src, &[name])
        {
            continue;
        }
        let (lo, hi) = range(stmt);
        if lo != hi
            || text(stmt, src).len() > 160
            || out.iter().any(|h| roots::overlaps(h, path, (lo, hi)))
        {
            continue;
        }
        let referenced = out
            .iter()
            .filter(|h| Path::new(&h.file) == path && h.code.contains(name))
            .any(|h| {
                // A nested method can close over another local binding. Limit
                // proof to module-level callers and complete registry values.
                let focus = match support::focus_node(root, h.lines) {
                    Some(node) if wrapper(node).parent() == Some(root) => node,
                    Some(_) => return false,
                    None => {
                        let Some(node) = single(named(root).filter(|&n| range(n) == h.lines))
                        else {
                            return false;
                        };
                        if support::unwrap_declaration(node).kind() != "variable_declarator" {
                            return false;
                        }
                        node
                    }
                };
                let Some(shown) = arguments::visible(h, src) else {
                    return false;
                };
                let rows = shown.into_iter().map(|n| n - 1).collect();
                support::references(focus, src, Some(&rows)).contains_key(&(name, false))
            });
        if referenced && target(&imp, out, docs).is_some() {
            return exports::snippet(path, src, stmt, stmt);
        }
    }
    None
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) {
    let slots = options
        .max_results
        .unwrap_or(usize::MAX)
        .saturating_sub(out.len())
        .min(2);
    if slots == 0 || !out.windows(2).any(|w| w[0].file != w[1].file) {
        return;
    }
    let mut seen = HashSet::new();
    let hits = out
        .iter()
        .map(|h| Path::new(&h.file))
        .filter(|p| {
            matches!(
                p.extension().and_then(|e| e.to_str()),
                Some("js" | "ts" | "jsx" | "tsx" | "py")
            ) && seen.insert(*p)
        })
        .take(CANDIDATE_FILES)
        .filter_map(|path| binding(path, out, docs, allowed))
        .take(slots)
        .collect();
    heritage::append_headers(out, hits, options)
}
