//! A visible call can lead to a declaration with no query words. Walk a
//! single file from the entry, stopping at ambiguity, branching or a cycle.
use super::*;
use crate::search::search_output::{is_guard, prepared_lines};
use related::commonjs::single;

fn edge(d: &Candidate) -> Option<(&str, usize)> {
    let [(name, false, offset)] = d.calls.as_slice() else {
        return None;
    };
    if d.direct.as_slice() != [0]
        || !d.owner.is_empty()
        || d.test
        || d.lexical_owner
        || !evidence::linkable(d)
    {
        return None;
    }
    d.with_body(|body, src| related::unconditional(&d.path, body.parent()?, src).then_some(()))?;
    Some((name, d.lines.0 + offset))
}

// Keep the call and the decisions/returns it feeds. Reuse the ordinary
// dependency scanner so non-adjacent inputs remain in the excerpt.
fn excerpt(d: &Candidate, site: usize, intent: &Intent) -> Option<SearchResult> {
    let mut h = result(d, ContextRole::Related, intent);
    if d.lines.1 - d.lines.0 < 16 {
        return Some(h);
    }
    let rows = d.with_body(|body, src| {
        let mut rows: HashSet<_> = (d.lines.0..=range(body).0).collect();
        rows.insert(d.lines.1);
        let tail = named(body).filter(|n| !n.is_extra()).last();
        let mut stack = vec![body];
        while let Some(n) = stack.pop() {
            if n != body && within::nested_function(n) {
                return None;
            }
            if Some(n) == tail
                || matches!(
                    n.kind(),
                    "return_expression"
                        | "return_statement"
                        | "throw_statement"
                        | "raise_statement"
                        | "assert_statement"
                        | "macro_invocation"
                )
                || n.child_by_field_name("function").is_some()
                || is_guard(n.kind())
            {
                let n = if n.child_by_field_name("function").is_some() {
                    std::iter::successors(Some(n), |node| node.parent())
                        .take_while(|node| *node != body && !is_guard(node.kind()))
                        .last()?
                } else {
                    n
                };
                let (lo, hi) = range(n);
                if hi - lo > 12 {
                    return None;
                }
                rows.extend(lo..=hi);
                local_dependencies(n, src.as_bytes(), &mut rows, false, false);
            }
            stack.extend(named(n));
        }
        (rows.contains(&site) && rows.len() < 36).then_some(rows)
    })?;
    h.code = compact_rows(
        d.lines,
        d.code.lines().enumerate().filter_map(|(i, l)| {
            let row = d.lines.0 + i;
            rows.contains(&row).then_some((row, l))
        }),
    );
    Some(h)
}

pub(super) fn follow(
    out: &[SearchResult],
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions,
    allowed: &HashSet<PathBuf>,
    names: &[&str],
) -> Option<Vec<SearchResult>> {
    let first = out.first()?;
    let entry = single(docs.iter().filter(|d| {
        d.name == names[0] && d.path.as_path() == Path::new(&first.file) && d.lines == first.lines
    }))?;
    let end = single(
        docs.iter()
            .filter(|d| d.name == names[1] && d.path == entry.path),
    )?;
    let (next, site) = edge(entry)?;
    if next == end.name
        || !allowed.contains(entry.path.as_ref())
        || !within::visible(first, entry)?.contains(&site)
        || !out.iter().any(|h| {
            h.file == first.file
                && h.lines == end.lines
                && h.context_role != Some(ContextRole::Alternative)
        })
        || !end.owner.is_empty()
        || !evidence::linkable(end)
    {
        return None;
    }
    let (src, tree) = entry.snapshot()?;
    if src.len() > 96 * 1024 || tree.root_node().has_error() {
        return None;
    }
    let uncertain = |name: &str| support::uncertain_callable(tree.root_node(), src, name);
    if uncertain(&entry.name)
        || !end.with_body(|b, s| Some(related::unconditional(&end.path, b.parent()?, s)))?
    {
        return None;
    }
    let pool = collect_definitions(&entry.path, src, intent, false, None);
    let mut path = vec![];
    let mut caller = entry;
    for _ in 0..3 {
        let (name, _) = edge(caller)?;
        let target = single(pool.iter().filter(|d| d.name == name && d.owner.is_empty()))?;
        if uncertain(name)
            || target.lines == entry.lines
            || !evidence::invocation(caller, target, 0, false)
            || !caller.same_scope(target)
            || !evidence::linkable(target)
        {
            return None;
        }
        if target.lines == end.lines {
            break;
        }
        path.push(target);
        caller = target;
    }
    if path.is_empty() || path.len() > 2 {
        return None;
    }
    let mut page = out.to_vec();
    let mut added = Vec::new();
    for &d in &path {
        if page.iter().any(|h| {
            h.file == first.file
                && h.lines == d.lines
                && (h.code == d.code
                    || within::visible(h, d)
                        .is_some_and(|rows| edge(d).is_some_and(|(_, at)| rows.contains(&at))))
        }) {
            continue;
        }
        let h = excerpt(d, edge(d)?.1, intent)?;
        let shown = within::visible(&h, d)?;
        for old in page.iter().filter(|old| overlap(old, d)) {
            if !replaceable(old)
                || prepared_lines(old).any(|(row, l)| {
                    !l.trim().is_empty() && row.is_some_and(|n| !shown.contains(&n))
                })
            {
                return None;
            }
        }
        page.retain(|old| !overlap(old, d));
        added.push(h);
    }
    // Only retire unrelated callers of the leaf when the requested path
    // is unbranched. Never discard navigation, attached sites or other hits.
    for other in docs.iter().take(48).filter(|d| {
        d.path == entry.path
            && d.lines != entry.lines
            && d.lines != end.lines
            && !path.iter().any(|v| v.lines == d.lines)
    }) {
        if other.calls.len() != 1
            || other.calls[0].0 != end.name
            || !page.iter().any(|h| overlap(h, other))
        {
            continue;
        }
        // A bare reference can pass a callback even when direct calls
        // form a straight line. Keep every sibling mentioned elsewhere.
        if src.matches(other.name.as_str()).take(2).count() != 1
            || page
                .iter()
                .any(|h| h.file != first.file && h.code.contains(&other.name))
            || other.code.contains(names[0])
            || edge(other).is_none()
            || !other.same_scope(end)
            || !evidence::invocation(other, end, 0, false)
        {
            continue;
        }
        // A plain support excerpt may also contain the module header.
        // Preserve that prefix at its original coordinates.
        if page.iter().filter(|h| overlap(h, other)).all(|h| {
            replaceable(h)
                && (h.lines.0 >= other.lines.0
                    || h.context_role == Some(ContextRole::Support)
                        && h.symbol_signature.is_none()
                        && h.code.lines().count() == h.lines.1 - h.lines.0 + 1)
                && prepared_lines(h)
                    .all(|(n, l)| l.trim().is_empty() || n.is_none_or(|r| r <= other.lines.1))
        }) {
            page.retain_mut(|h| {
                if !overlap(h, other) {
                    return true;
                }
                if h.lines.0 >= other.lines.0 {
                    return false;
                }
                h.lines.1 = other.lines.0 - 1;
                h.code = h
                    .code
                    .lines()
                    .take(other.lines.0 - h.lines.0)
                    .collect::<Vec<_>>()
                    .join("\n");
                !h.code.trim().is_empty()
            });
        }
    }
    if added.is_empty() && page.len() == out.len() {
        return None;
    }
    if added
        .iter()
        .map(|h| count_block_tokens(&h.code))
        .sum::<usize>()
        > 600
        || page.len() + added.len() > options.max_results.unwrap_or(usize::MAX)
    {
        return None;
    }
    roots::refresh_reads(&mut page, &added);
    for h in added {
        if !fits_page(&page, None, &h.code, options) {
            return None;
        }
        page.push(h);
    }
    Some(page)
}

fn overlap(h: &SearchResult, d: &Candidate) -> bool {
    Path::new(&h.file) == d.path.as_path() && h.lines.0 <= d.lines.1 && h.lines.1 >= d.lines.0
}

fn replaceable(h: &SearchResult) -> bool {
    matches!(
        h.context_role,
        Some(ContextRole::Related | ContextRole::Support)
    ) && h.call_site.is_none()
        && h.deferred_reads.is_empty()
        && h.owner_resolution.is_none()
}
