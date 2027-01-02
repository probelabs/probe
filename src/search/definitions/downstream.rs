//! A selected operation may name a second operation without showing what it
//! does. Only follow a direct invocation that survived compaction.
use super::*;

pub(super) fn parts(name: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    words(name, |word| tokens.push(word.to_lowercase()));
    tokens
}

// A single repeated query word alone is weak evidence. Require another
// requested concept, or two shared leading components of the operation.
fn relevant(caller: &Candidate, target: &Candidate, bits: u16, intent: &Intent) -> bool {
    if !compound(&target.name) {
        return false;
    }
    if bits.count_ones() >= 2 {
        return true;
    }
    if target.lines.1.saturating_sub(target.lines.0) >= 16 || target.name_len > 3 {
        return false;
    }
    if bits & !term_mask(&caller.name, &intent.terms) != 0 {
        return true;
    }
    parts(&caller.name)
        .iter()
        .zip(parts(&target.name))
        .take_while(|(a, b)| *a == b)
        .take(2)
        .count()
        == 2
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) {
    if intent.forced || out.len() >= options.max_results.unwrap_or(usize::MAX) || docs.len() > 512 {
        return;
    }
    let mut choices = Vec::new();
    for hit in out.iter().take(8) {
        let Some(caller) = docs
            .iter()
            .find(|d| d.lines == hit.lines && d.path.as_path() == Path::new(&hit.file))
        else {
            continue;
        };
        if !matches!(
            hit.context_role,
            Some(ContextRole::Primary | ContextRole::Focused | ContextRole::Support)
        ) || caller.test
            || !evidence::linkable(caller)
            || caller.direct.is_empty()
        {
            continue;
        }
        let shown = std::cell::OnceCell::new();
        // call_sites sorts by name and receiver kind. Spend the scan
        // allowance once per target, even inside a large dispatch table.
        for sites in caller
            .direct
            .chunk_by(|&a, &b| {
                let (left, lm, _) = &caller.calls[a];
                let (right, rm, _) = &caller.calls[b];
                left == right && lm == rm
            })
            .take(24)
        {
            let (name, member, _) = &caller.calls[sites[0]];
            let bits = term_mask(name, &intent.terms);
            if name.len() < 4 || bits == 0 {
                continue;
            }
            let mut possible = docs.iter().filter(|d| {
                d.name == *name && d.path == caller.path && caller.can_call(d, *member)
            });
            let Some(dst) = possible.next() else { continue };
            if possible.next().is_some()
                || !dst.eligible
                || dst.test
                || !dst.linkable
                || dst.lexical_owner
                || !allowed.contains(&*dst.path)
                || dst.lines.1.saturating_sub(dst.lines.0) >= FULL_LINES
                || dst.code.len() > FULL_BYTES
                || !relevant(caller, dst, bits, intent)
                || cooccurrence::overlap(dst, out)
                || !caller.same_scope(dst)
            {
                continue;
            }
            let Some(lines) = shown.get_or_init(|| within::visible(hit, caller)) else {
                continue;
            };
            if let Some(&site) = sites.iter().find(|&&i| {
                lines.contains(&(caller.lines.0 + caller.calls[i].2))
                    && evidence::invocation(caller, dst, i, *member)
            }) {
                choices.push((
                    bits.count_ones(),
                    dst,
                    caller.lines.0 + caller.calls[site].2,
                ));
            }
        }
    }
    choices.sort_by_key(|(strength, _, _)| std::cmp::Reverse(*strength));
    for (_, d, site) in choices.into_iter().take(3) {
        let Some((mut extra, _)) = sections::prepare(d, intent, 240, 1600) else {
            continue;
        };
        if fits_page(out, None, &extra.code, options) {
            // Related results stay after their callers in display order
            // and retain continuation coverage on the next page.
            extra.call_site = Some(crate::models::CallSite::at(&d.path, site));
            out.push(extra);
            break;
        }
    }
    follow_decisions(out, docs, intent, options, allowed);
}

// Explore a bounded local path from an already selected operation. A
// callee can own the decision even if its own name is absent in the query.
fn follow_decisions(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) {
    if !intent.question
        || intent.identifier.is_some()
        || options.lsp
        || options.dry_run
        || options.session.is_none()
        || !matches!(options.queries, [q] if lexical::plain_question(q))
    {
        return;
    }
    let known = out
        .iter()
        .fold(0u16, |bits, h| bits | coverage::coverage(&h.code, intent));
    let mut remaining = 700;
    let mut start = 0;
    for depth in 0..2 {
        if out.len() >= options.max_results.unwrap_or(usize::MAX) {
            break;
        }
        let mut candidates = Vec::new();
        let mut seen = HashSet::new();
        for hit in out.iter().skip(start).take(16) {
            if hit.context_role == Some(ContextRole::Alternative) {
                continue;
            }
            let Some(caller) = docs
                .iter()
                .find(|d| d.lines == hit.lines && d.path.as_path() == Path::new(&hit.file))
            else {
                continue;
            };
            let shown = std::cell::OnceCell::new();
            for (file, line, offset) in &caller.links {
                if *file != caller.path || !allowed.contains(file.as_path()) {
                    continue;
                }
                let Some(d) = docs.iter().find(|d| d.path == *file && d.lines.0 == *line) else {
                    continue;
                };
                if d.test
                    || !evidence::linkable(d)
                    || d.lexical_owner
                    || d.code.len() > FULL_BYTES
                    || cooccurrence::overlap(d, out)
                    || !caller.same_scope(d)
                {
                    continue;
                }
                let (mask, branch) = siblings::body_evidence(d, intent);
                if !branch
                    || (depth == 0 && mask & !known == 0)
                    || mask.count_ones() < 3 - depth
                    || !shown
                        .get_or_init(|| within::visible(hit, caller))
                        .as_ref()
                        .is_some_and(|rows| rows.contains(&(caller.lines.0 + offset)))
                {
                    continue;
                }
                if seen.insert((file.as_path(), *line)) {
                    candidates.push((mask.count_ones(), d, caller.lines.0 + offset));
                }
            }
        }
        candidates.sort_by_key(|(n, d, _)| (std::cmp::Reverse(*n), d.code.len()));
        start = out.len();
        for (_, d, site) in candidates.into_iter().take(3) {
            if d.owner.is_empty()
                && d.snapshot().is_none_or(|(src, tree)| {
                    support::uncertain_callable(tree.root_node(), src, &d.name)
                })
            {
                continue;
            }
            let Some((mut hit, cost)) = sections::prepare(d, intent, remaining, FULL_BYTES) else {
                continue;
            };
            // A match hidden by compaction is not evidence. Make the
            // first hop add a query term and show a decision.
            let shown = coverage::coverage(&hit.code, intent);
            let rows: Vec<_> = d.code.lines().collect();
            if shown.count_ones() >= 3 - depth
                && (depth != 0 || shown & !known != 0)
                && selector::connected::has_visible_guard(d, &hit, |n| {
                    depth > 0
                        || n.checked_sub(d.lines.0)
                            .and_then(|idx| rows.get(idx))
                            .is_some_and(|line| coverage::coverage(line, intent) & !known != 0)
                })
                && fits_page(out, None, &hit.code, options)
            {
                hit.call_site = Some(crate::models::CallSite::at(&d.path, site));
                out.push(hit);
                remaining -= cost;
                break;
            }
        }
        if start == out.len() {
            break;
        }
    }
}
