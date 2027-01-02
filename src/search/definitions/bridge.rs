//! Offer one independently relevant ranked definition suggested by a
//! visible call. This is a retrieval hint, never a resolved call edge.
use super::super::search_output::prepared_lines;
use super::*;
use std::cell::OnceCell;

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    visible: Option<&[usize]>,
    remaining: usize,
    bytes: usize,
    has_fallback: bool,
) -> bool {
    let mut sources = Vec::new();
    for (idx, hit) in out.iter().enumerate().take(10) {
        if hit.context_role == Some(ContextRole::Alternative) || !graph::callable(hit) {
            continue;
        }
        let Some(doc) = docs
            .iter()
            .find(|d| d.path.as_path() == Path::new(&hit.file) && d.lines == hit.lines)
        else {
            continue;
        };
        let offsets = prepared_lines(hit)
            .filter_map(|(n, _)| n?.checked_sub(doc.lines.0))
            .filter(|at| idx != 0 || visible.is_none_or(|v| v.contains(at)))
            .collect::<Vec<_>>();
        if !offsets.is_empty() {
            sources.push((doc, offsets, OnceCell::new()));
        }
    }
    let mut proposals = vec![];
    let best = &docs[0];
    let mut reverse = 4;
    for d in docs.iter().skip(1).take(128) {
        let name = d.name.trim_start_matches('.');
        if name.len() < 4
            || d.test
            || d.ambiguous
            || d.code.len() > 24 * 1024
            || out.iter().any(|h| {
                Path::new(&h.file) == d.path.as_path()
                    && (h.context_role != Some(ContextRole::Alternative) || h.lines.0 != d.lines.0)
                    && h.lines.0 <= d.lines.1
                    && d.lines.0 <= h.lines.1
            })
        {
            continue;
        }
        let stem = d.path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let alternative = out.iter().position(|h| {
            h.context_role == Some(ContextRole::Alternative)
                && Path::new(&h.file) == d.path.as_path()
                && h.lines.0 == d.lines.0
        });
        let mut strength = 0;
        let mut peer = false;
        for (source, offsets, cache) in &sources {
            if source.path == d.path {
                // A second local hop alone should not crowd out independent evidence.
                if !has_fallback
                    && name.len() >= 6
                    && source.direct.iter().any(|&i| {
                        let (key, member, row) = &source.calls[i];
                        key == &d.name && offsets.contains(row) && source.can_call(d, *member)
                    })
                {
                    peer |= (!d.owner.is_empty() && d.owner == source.owner)
                        || d.name.eq_ignore_ascii_case(&source.name);
                    strength = strength.max(1);
                }
                continue;
            }
            // Check locality and spelling before opening any source file.
            let parent = d.path.parent();
            if source.path.extension() != d.path.extension()
                || (parent != source.path.parent()
                    && parent.and_then(Path::parent) != source.path.parent())
                || !source.code.contains(name)
                || !(stem.eq_ignore_ascii_case(name) || source.code.contains(stem))
            {
                continue;
            }
            let targets = cache.get_or_init(|| adjacent::collect(source, Some(offsets), true));
            // A local receiver can only upgrade an existing alternative.
            // Require the owner spelling, filename and operation to agree.
            let module = targets
                .receivers
                .get(name)
                .is_some_and(|r| r.contains(stem));
            let member = alternative.is_some()
                && d.name == source.name
                && d.owner.eq_ignore_ascii_case(stem)
                && !d.owner.is_empty();
            if module && (targets.free.contains(stem) || member)
                || (name.len() >= 5
                    && stem.eq_ignore_ascii_case(name)
                    && targets.calls.contains(name)
                    && targets.free.contains(name)
                    && !targets.receivers.contains_key(name))
            {
                strength = strength.max(2);
            }
        }
        // The higher-ranked operation may be wrapped by a namesake on
        // another type. Require an explicit selector naming its owner.
        if reverse > 0
            && d.name == best.name
            && !best.owner.is_empty()
            && !d.owner.is_empty()
            && d.owner != best.owner
            && d.path.parent() == best.path.parent()
            && d.path.extension() == best.path.extension()
            && d.score >= best.score * 0.5
            && d.code.contains(&best.owner)
        {
            reverse -= 1;
            let targets = adjacent::collect(d, None, true);
            if targets
                .receivers
                .get(name)
                .is_some_and(|r| r.iter().any(|s| s.rsplit('.').next() == Some(&best.owner)))
            {
                strength = 3;
            }
        }
        if strength == 0 {
            continue;
        }
        let (body, branch) = siblings::body_evidence(d, intent);
        let agreement = (body | coverage::coverage(&d.signature, intent)).count_ones();
        if body == 0
            || (strength < 3
                && agreement < 2
                && !(strength == 1 && peer && branch && d.name_hits >= 1.))
        {
            continue;
        }
        proposals.push((
            (
                strength,
                body.count_ones(),
                branch,
                std::cmp::Reverse(d.code.len()),
            ),
            d,
            alternative,
        ));
    }
    proposals.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, d, alternative) in proposals.into_iter().take(3) {
        // Credit only the exact alternative being upgraded. Keep every
        // existing result if the replacement does not fit.
        let mut tokens = remaining;
        let mut space = bytes;
        if let Some(i) = alternative {
            tokens = tokens.saturating_add(count_block_tokens(&out[i].code));
            space = space.saturating_add(out[i].code.len());
        }
        let Some((hit, _)) = sections::prepare(d, intent, tokens.min(420), space) else {
            continue;
        };
        if let Some(i) = alternative {
            out.remove(i);
        }
        out.push(hit);
        return true;
    }
    false
}
