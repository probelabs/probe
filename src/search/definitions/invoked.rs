//! Keep one short, resolved invocation behind an explicitly named operation.
//! The parent may itself be supporting context. Avoid chasing arbitrary names
//! in a question, callbacks, outline gaps or the body we just added.
use super::*;

type Ranked = ((bool, usize, usize), SearchResult);

// Require the current source span to match the whole visible implementation.
// A compacted result is never permission to follow a hidden call.
fn source(hit: &SearchResult) -> Option<String> {
    let path = Path::new(&hit.file);
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > 2 * 1024 * 1024 || is_test_file(path) {
        return None;
    }
    let src = std::fs::read_to_string(path).ok()?;
    let (lo, hi) = hit.lines;
    let shown = src
        .lines()
        .skip(lo.checked_sub(1)?)
        .take(hi.checked_sub(lo)? + 1);
    (shown.collect::<Vec<_>>().join("\n").trim() == hit.code.trim()).then_some(src)
}

// Only count strict AST invocations. Requiring two distinct lines for a
// named target keeps a single incidental use from expanding its definition.
fn candidates_for(
    caller: &SearchResult,
    names: &[&str],
    intent: &Intent,
    allowed: &HashSet<PathBuf>,
) -> Option<Vec<Ranked>> {
    let path = Path::new(&caller.file);
    let src = source(caller)?;
    let tree = get_or_parse_tree_pooled(&caller.file, &src, path.extension()?.to_str()?).ok()?;
    let root = tree.root_node();
    let node = support::focus_node(root, caller.lines)?;
    if node.has_error() {
        return None;
    }
    let named = names.contains(&support::text(function_name(node)?, &src));
    let mut direct = Vec::new();
    let mut imported = Vec::new();
    let calls = support::call_sites(
        node,
        &src,
        caller.lines.0,
        &mut direct,
        &mut imported,
        &support::module_bindings(root, &src),
    );
    let mut rows = HashMap::<&str, HashSet<usize>>::new();
    for i in direct.into_iter().chain(imported) {
        let (name, member, offset) = &calls[i];
        if !member && name.len() >= 4 {
            rows.entry(name).or_default().insert(*offset);
        }
    }
    rows.retain(|name, offsets| named || (offsets.len() >= 2 && names.contains(name)));
    if rows.is_empty() {
        return None;
    }
    let anchors: Vec<_> = rows.values().flatten().copied().collect();
    let local = support::supporting_context_with_ranking(
        path,
        caller.lines,
        false,
        Some(&anchors),
        true,
        true,
    );
    let imported = related::dependencies_with_local(
        caller,
        Some(&anchors),
        allowed,
        false,
        &intent.terms,
        &local,
    );
    let mut hits = Vec::new();
    for hit in local.into_iter().chain(imported) {
        let Some(site) = hit.call_site.as_ref() else {
            continue;
        };
        let target = Path::new(&hit.file);
        if !allowed.contains(target)
            || hit.lines.1.saturating_sub(hit.lines.0) >= 24
            || hit.code.len() > 2400
            || hit.code.lines().any(|l| l.len() > 320)
        {
            continue;
        }
        let Some(offset) = site.line.checked_sub(caller.lines.0) else {
            continue;
        };
        let Some(line) = caller.code.lines().nth(offset) else {
            continue;
        };
        let remote;
        let (source, root) = if path == target {
            (&src, root)
        } else {
            let Some(text) = source(&hit) else { continue };
            let Ok(parsed) =
                get_or_parse_tree_pooled(&hit.file, &text, target.extension()?.to_str()?)
            else {
                continue;
            };
            remote = (text, parsed);
            (&remote.0, remote.1.root_node())
        };
        let Some(id) = support::focus_node(root, hit.lines).and_then(function_name) else {
            continue;
        };
        let name = support::text(id, source);
        let Some(sites) = rows.get(name).filter(|s| s.contains(&offset)) else {
            continue;
        };
        let requested = names.contains(&name) && sites.len() >= 2;
        if requested || named && (path == target || line.trim_start().starts_with("return ")) {
            hits.push(((requested, sites.len(), name.len()), hit));
        }
    }
    Some(hits)
}

pub(super) fn follow(
    out: &[SearchResult],
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
    allowed: &HashSet<PathBuf>,
) -> Option<SearchResult> {
    if intent.forced
        || intent.question
        || intent.identifier.is_some()
        || options.max_results.is_some_and(|n| out.len() >= n)
    {
        return None;
    }
    let names: Vec<_> = options
        .queries
        .first()?
        .split_whitespace()
        .filter(|s| super::compound(s))
        .collect();
    if names.is_empty() {
        return None;
    }
    let mut bytes = options.max_bytes.unwrap_or(usize::MAX);
    let mut tokens = options.max_tokens.unwrap_or(usize::MAX);
    let cost = |r: &SearchResult| {
        options
            .max_tokens
            .map_or(0, |_| count_block_tokens(&r.code))
    };
    for r in out {
        bytes = bytes.saturating_sub(r.code.len());
        tokens = tokens.saturating_sub(cost(r));
    }
    out.iter()
        .filter(|h| {
            matches!(
                h.context_role,
                Some(ContextRole::Primary | ContextRole::Support)
            ) && allowed.contains(Path::new(&h.file))
                && h.code.len() <= FULL_BYTES
                && graph::callable(h)
                && h.code.contains('(')
                && names.iter().any(|name| h.code.contains(name))
                && !docs.iter().any(|d| {
                    d.path.as_path() == Path::new(&h.file)
                        && d.lines == h.lines
                        && (d.test || d.ambiguous)
                })
        })
        .take(4)
        .filter_map(|h| candidates_for(h, &names, intent, allowed))
        .flatten()
        .filter(|(_, hit)| {
            hit.code.len() <= bytes
                && cost(hit) <= tokens
                && !out.iter().any(|h| {
                    h.file == hit.file && h.lines.0 <= hit.lines.1 && hit.lines.0 <= h.lines.1
                })
        })
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, h)| h)
}
