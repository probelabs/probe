//! Resolve short same-file dependencies of already visible operations.
use super::*;
pub(super) fn append(
    out: &mut Vec<SearchResult>,
    candidates: &[(usize, &Candidate)],
    docs: &[Candidate],
    names: &[&str],
    options: &SearchOptions,
    allowed: &HashSet<PathBuf>,
) {
    if options.max_bytes.is_some()
        || options.max_tokens.is_some_and(|n| n < 2000)
        || out.len() > 10
        || candidates.is_empty()
        || names.len() > 3
    {
        return;
    }
    let mut room = 420;
    let start = out.len();
    let mut queue = Vec::new();
    for (i, h) in out.iter().enumerate() {
        let matches = |d: &Candidate| d.lines == h.lines && d.path.as_path() == Path::new(&h.file);
        // A visible leaf reached through a helper can still depend on
        // constants, even when it has no more calls to follow.
        let Some(d) = candidates
            .iter()
            .map(|&(_, d)| d)
            .find(|d| matches(d))
            .or_else(|| {
                h.call_site.as_ref().and_then(|_| {
                    docs.iter().take(80).find(|d| {
                        matches(d)
                            && d.direct.is_empty()
                            && !d.ambiguous
                            && !d.test
                            && d.eligible
                            && allowed.contains(d.path.as_ref())
                    })
                })
            })
            // The primary may hand work to a helper visible in full but
            // without a call label (for instance, inside a callback).
            // Its own calls are still observable in the displayed source.
            .or_else(|| {
                if h.context_role != Some(ContextRole::Support)
                    || h.file != out[0].file
                    || h.call_site.is_some()
                    || h.lines.1 - h.lines.0 >= 24
                    || !allowed.contains(Path::new(&h.file))
                {
                    return None;
                }
                docs.iter().take(80).find(|d| {
                    matches(d)
                        && !d.test
                        && d.eligible
                        && !d.ambiguous
                        && d.owner.is_empty()
                        && !d.direct.is_empty()
                        && h.code == d.code
                        && d.snapshot().is_some_and(|(src, tree)| {
                            support::focus_node(tree.root_node(), h.lines).is_some_and(|node| {
                                node.parent() == Some(tree.root_node())
                                    && !evidence::local_import(&d.path, node, src)
                            })
                        })
                })
            })
        else {
            continue;
        };
        if !evidence::linkable(d)
            || h.owner_resolution.is_some()
            || d.lines.1 - d.lines.0 > 130
            || d.code.len() > 6000
        {
            continue;
        }
        // The terminal pass already follows a short returned call, with
        // stricter provenance rules and a dedicated result role.
        if matches!(
            h.context_role,
            Some(ContextRole::Support | ContextRole::Related)
        ) && h.call_site.is_none()
            && d.lines.1 - d.lines.0 <= 24
            && d.with_body(|body, _| terminal::returned(body.parent()?).map(|_| ()))
                .is_some()
        {
            continue;
        }
        let Some(seen) = within::visible(h, d) else {
            continue;
        };
        queue.push((i, d, seen.iter().map(|n| n - h.lines.0).collect::<Vec<_>>()));
    }
    let mut scans = 0;
    while scans < queue.len().min(6) {
        let (i, doc, offsets) = &queue[scans];
        let doc = *doc;
        scans += 1;
        let h = &out[*i];
        let path = PathBuf::from(&h.file);
        let mut next = support::linked_context(&path, h.lines, offsets, names);
        next.retain(|hit| {
            !out.iter().any(|old| roots::overlaps(old, &path, hit.lines))
                && !explicit::pending_except(out, &path, hit.lines, |_| false)
        });
        let calls = next.iter().filter(|hit| hit.call_site.is_some()).count();
        if calls > 1 && h.lines.1 - h.lines.0 > 8 {
            continue;
        }
        let first = *i < start;
        for hit in next {
            if out.len() >= options.max_results.unwrap_or(usize::MAX) || out.len() - start >= 5 {
                return;
            }
            let cost = count_block_tokens(&hit.code);
            if cost > room || !fits_page(out, None, &hit.code, options) {
                continue;
            }
            if first
                && hit.call_site.is_some()
                && hit.lines.1 - hit.lines.0 <= 6
                && doc.snapshot().is_some_and(|(src, tree)| {
                    support::focus_node(tree.root_node(), hit.lines)
                        .is_some_and(|n| !evidence::local_import(&path, n, src))
                })
            {
                queue.push((out.len(), doc, (0..=hit.lines.1 - hit.lines.0).collect()));
            }
            room -= cost;
            out.push(hit);
        }
    }
}
