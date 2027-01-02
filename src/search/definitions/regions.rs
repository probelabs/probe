//! Look for a second decision in the files the selector has already reached.
use super::super::search_output::{compact_rows, prepared_lines};
use super::*;

pub(super) fn docstring(body: tree_sitter::Node, src: &str) -> Option<(usize, usize)> {
    let mut cursor = body.walk();
    let stmt = body
        .named_children(&mut cursor)
        .find(|n| n.kind() != "comment")?;
    let literal = stmt.named_child(0)?;
    if stmt.kind() != "expression_statement"
        || stmt.named_child_count() != 1
        || literal.kind() != "string"
        || !src[literal.start_byte()..].starts_with(['\'', '"'])
        || !src[stmt.end_byte()..].split('\n').next()?.trim().is_empty()
    {
        return None;
    }
    // A stub's only behavior contract may be in its docstring.
    let next = stmt.next_named_sibling()?;
    if matches!(support::text(next, src).trim(), "pass" | "...") {
        return None;
    }
    Some(support::range(stmt))
}

// A signature alternative can already expose a return or throw. Preserve
// those coordinates when a new slice adds an earlier decision.
fn expand(old: &SearchResult, hit: &mut SearchResult, d: &Candidate) -> bool {
    let visible = |h: &SearchResult| {
        prepared_lines(h)
            .filter(|(_, s)| !s.trim().is_empty())
            .filter_map(|(n, _)| n)
            .collect::<HashSet<_>>()
    };
    let before = visible(old);
    let after = visible(hit);
    if after.is_subset(&before) {
        return false;
    }
    if !before.is_subset(&after) {
        let rows = d
            .code
            .lines()
            .enumerate()
            .map(|(i, text)| (d.lines.0 + i, text))
            .filter(|(n, _)| before.contains(n) || after.contains(n));
        hit.code = compact_rows(d.lines, rows);
    }
    true
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
) {
    if intent.terms.len() < 3
        || out
            .iter()
            .filter(|h| h.context_role == Some(ContextRole::Related))
            .count()
            >= 4
    {
        return;
    }
    let used_tokens: usize = out.iter().map(|h| count_block_tokens(&h.code)).sum();
    let used_bytes: usize = out.iter().map(|h| h.code.len()).sum();
    // Do not add a same-named method from an unrelated receiver when
    // the selected context already contains its counterpart.
    let selected: Vec<_> = docs
        .iter()
        .take(128)
        .filter(|d| {
            !d.owner.is_empty()
                && out.iter().any(|h| {
                    h.context_role != Some(ContextRole::Alternative)
                        && h.lines.0 == d.lines.0
                        && Path::new(&h.file) == d.path.as_path()
                })
        })
        .collect();
    let mut proposals = Vec::new();
    for (rank, d) in docs.iter().enumerate().skip(1).take(10) {
        // Another implementation of the primary symbol is an alternative,
        // even when its compact outcome has room for more lines.
        if d.test
            || d.ambiguous
            || d.name == docs[0].name
            || d.code.len() > 16 * 1024
            || d.score < docs[0].score * 0.4
        {
            continue;
        }
        let same = |h: &SearchResult| Path::new(&h.file) == d.path.as_path();
        if !out.iter().any(same) {
            continue;
        }
        let alt = out.iter().position(|h| {
            same(h) && h.context_role == Some(ContextRole::Alternative) && h.lines.0 == d.lines.0
        });
        if alt.is_none()
            && !d.owner.is_empty()
            && selected
                .iter()
                .any(|other| d.path == other.path && d.name == other.name && d.owner != other.owner)
        {
            continue;
        }
        if out.iter().enumerate().any(|(i, h)| {
            Some(i) != alt && same(h) && h.lines.0 <= d.lines.1 && d.lines.0 <= h.lines.1
        }) {
            continue;
        }
        if alt.is_none() && out.len() >= options.max_results.unwrap_or(usize::MAX) {
            continue;
        }
        let (body, branch) = siblings::body_evidence(d, intent);
        let agreement = (body | coverage::coverage(&d.signature, intent)).count_ones();
        // Repeated vocabulary is useful in a second operation. Outside
        // the leading matches, require corroboration from a shared owner
        // or a strong match across several distinct concepts.
        let peer = !d.owner.is_empty()
            && selected
                .iter()
                .any(|other| d.path == other.path && d.owner == other.owner);
        if !branch
            || body == 0
            || agreement < 2
            || rank > 2
                && !peer
                && alt.is_none()
                && (agreement < 4 || d.score < docs[0].score * 0.65)
            || agreement == 2 && d.name_hits < 1. && alt.is_none() && d.score < docs[0].score * 0.65
        {
            continue;
        }
        let offer = agreement as f64 + 4. * d.score / docs[0].score.max(1.);
        proposals.push((offer, d, alt));
    }
    proposals.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (_, d, alt) in proposals.into_iter().take(2) {
        let old = alt.map(|i| &out[i]);
        let available = options
            .max_tokens
            .unwrap_or(usize::MAX)
            .saturating_sub(used_tokens - old.map_or(0, |h| count_block_tokens(&h.code)));
        let space = options
            .max_bytes
            .unwrap_or(usize::MAX)
            .saturating_sub(used_bytes - old.map_or(0, |h| h.code.len()));
        let available = available.min(360);
        let full = result(d, ContextRole::Support, intent);
        let Some(hit) = [false, true].into_iter().find_map(|tight| {
            let mut hit = match selector::slice_hit(&full, intent, tight) {
                Some(slice) => slice,
                None if !tight => full.clone(),
                None => return None,
            };
            hit.context_role = Some(ContextRole::Related);
            fold(&mut hit, d);
            if old.is_some_and(|h| !expand(h, &mut hit, d)) {
                return None;
            }
            (hit.code.len() <= space && count_block_tokens(&hit.code) <= available).then_some(hit)
        }) else {
            continue;
        };
        if let Some(i) = alt {
            out.remove(i);
        }
        out.push(hit);
        break;
    }
}

// Keep the implementation, dropping a long leading docstring on secondary
// evidence only. Require matching source spans and leave existing slices alone.
pub(super) fn trim(out: &mut [SearchResult], docs: &[Candidate]) {
    for hit in out.iter_mut().skip(1).filter(|h| {
        // Ranked supporting definitions can seed the next page. Folding
        // one creates an apparent gap for the continuation walk.
        h.context_role == Some(ContextRole::Related)
            || h.context_role == Some(ContextRole::Support) && h.score.is_none()
    }) {
        if let Some(d) = docs.iter().take(128).find(|d| {
            d.docstring.is_some()
                && d.lines == hit.lines
                && d.path.as_path() == Path::new(&hit.file)
        }) {
            fold(hit, d);
        }
    }
}
pub(super) fn fold(hit: &mut SearchResult, d: &Candidate) {
    if let Some((first, last)) = d.docstring {
        if last - first >= 4 && first > d.lines.0 && last < d.lines.1 && hit.code == d.code {
            let mut lines = Vec::new();
            for (i, line) in hit.code.lines().enumerate() {
                let n = d.lines.0 + i;
                if n == first {
                    lines.push(format!(
                        "... {} docstring lines folded ...",
                        last - first + 1
                    ));
                } else if !(first..=last).contains(&n) {
                    lines.push(line.to_owned());
                }
            }
            hit.code = lines.join("\n");
        }
    }
}
