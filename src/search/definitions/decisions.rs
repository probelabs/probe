//! Look past the selected definitions for other decisions described by the
//! question. These matches have independent lexical evidence, never call edges.
use super::*;

const MAX_EXTRAS: usize = 5;
const EXTRA_TOKENS: usize = 900;

/// An unresolved receiver is not evidence for a particular implementation.
/// Also veto member spellings that the local call resolver cannot bind.
/// This is solely an exclusion, never a source of positive relationships.
fn mentions_member(code: &str, name: &str) -> bool {
    code.split(['.', '>', ':']).skip(1).any(|suffix| {
        suffix
            .trim_start()
            .strip_prefix(name)
            .is_some_and(|rest| rest.trim_start().starts_with(['(', '<']))
    })
}

pub(super) fn expand(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
    visible: Option<&[usize]>,
    focus: Option<&graph::Focus<'_>>,
) {
    let slots = options
        .max_results
        .unwrap_or(usize::MAX)
        .saturating_sub(out.len())
        .min(MAX_EXTRAS);
    if slots == 0 || intent.terms.len() < 3 || out.is_empty() {
        return;
    }
    // Preserve a coherent local explanation. Once the primary has local
    // support, let the next page promote alternatives before adding weaker
    // lexical matches. Signatures alone do not establish another file.
    let mut support = out[1..]
        .iter()
        .filter(|h| h.context_role != Some(ContextRole::Alternative))
        .peekable();
    if support.peek().is_some() && support.all(|h| h.file == out[0].file) {
        return;
    }
    // Avoid piling more independent matches onto a response that is
    // already dominated by supporting code. Count the prepared excerpt
    // rather than the original span of a compacted primary.
    let rows = |h: &SearchResult| {
        super::super::search_output::prepared_lines(h)
            .filter(|(n, _)| n.is_some())
            .count()
    };
    let primary = visible.map_or_else(|| rows(&out[0]), <[usize]>::len);
    let supporting: usize = out[1..].iter().map(rows).sum();
    if supporting > FULL_LINES && supporting > 2 * primary {
        return;
    }

    let mut consumed = coverage::primary_terms(&out[0], visible, intent);
    for h in out
        .iter()
        .skip(1)
        .filter(|h| h.context_role != Some(ContextRole::Alternative))
    {
        consumed |= coverage::coverage(&h.code, intent);
    }
    let selected: Vec<_> = docs
        .iter()
        .take(128)
        .filter(|d| {
            out.iter()
                .any(|r| r.lines.0 == d.lines.0 && Path::new(&r.file) == d.path.as_path())
        })
        .collect();
    let mut mentions = HashSet::new();
    for h in &selected {
        mentions.insert(h.name.as_str());
        mentions.extend(h.calls.iter().map(|(n, _, _)| n.as_str()));
    }

    // Protect the existing prefix. Only the ordinary final budget and render
    // passes may admit an excerpt to the session's displayed set.
    let mut remaining = EXTRA_TOKENS;
    let mut inspected = 0;
    let collective = selector::Collective::new(docs, out, visible);
    let mut proposals = Vec::<(f64, SearchResult)>::new();
    // Evaluate novelty, overlap and cost in the original lexical order. A
    // connectivity vote cannot turn a rejected excerpt into a proposal.
    for d in docs.iter().skip(1).take(48) {
        if proposals.len() == MAX_EXTRAS || inspected == 2 * MAX_EXTRAS || remaining == 0 {
            break;
        }
        if d.test
            || d.ambiguous
            || d.code.len() > 32768
            || d.score <= 0.
            || mentions.contains(d.name.as_str())
            || out.iter().chain(proposals.iter().map(|(_, h)| h)).any(|h| {
                Path::new(&h.file) == d.path.as_path()
                    && h.lines.0 <= d.lines.1
                    && d.lines.0 <= h.lines.1
            })
            || selected.iter().any(|h| mentions_member(&h.code, &d.name))
        {
            continue;
        }
        let (bits, branch) = siblings::body_evidence(d, intent);
        let all = bits | coverage::coverage(&d.signature, intent);
        let novel = all & !consumed != 0;
        // A repeated term can reveal a different branch. Require stronger
        // corroboration for short wrappers and for the tail of the list.
        if bits == 0
            || !novel && focus.is_some_and(|f| !f.independent(&docs[0], d))
            || (d.score < docs[0].score * 0.35 && !(branch && bits.count_ones() >= 3))
            || (!branch && all.count_ones() < 2)
            || (d.lines.1 - d.lines.0 < 6 && (!novel || all.count_ones() < 2))
            || (proposals.len() >= 2 && !novel && all.count_ones() < 3)
        {
            continue;
        }
        inspected += 1;
        let full = result(d, ContextRole::Support, intent);
        let mut hit = selector::slice_hit(&full, intent, false).unwrap_or(full);
        hit.context_role = Some(ContextRole::Related);
        regions::fold(&mut hit, d);
        let cost = count_block_tokens(&hit.code);
        if cost > 500 || hit.code.trim().is_empty() {
            continue;
        }
        let shown = coverage::coverage(&hit.code, intent);
        if cost <= remaining && shown & bits != 0 {
            consumed |= shown;
            remaining -= cost;
            let score = if shown.count_ones() >= 2 {
                d.score + collective.bonus(d) * docs[0].score
            } else {
                d.score
            };
            proposals.push((score, hit));
        }
    }
    proposals.sort_by(|a, b| b.0.total_cmp(&a.0));
    out.extend(proposals.into_iter().take(slots).map(|(_, hit)| hit));
}
