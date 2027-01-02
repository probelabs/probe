//! Reassemble fragments of the same small, explicitly requested operation.
//! Only use already selected declarations, keeping their rank and source identity.
use super::super::search_output::{
    compact_rows, decision_rows, focused_rows, prepared, prepared_lines,
};
use super::*;

pub(super) fn consolidate(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
) {
    let [query] = options.queries else { return };
    let names: HashSet<_> = query
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| !s.is_empty())
        .collect();
    if names.len() < 2 || docs.len() > 1024 || out.len() > 80 {
        return;
    }
    for d in docs.iter().take(96) {
        if d.test
            || d.ambiguous
            || !d.eligible
            || !d.linkable
            || d.lexical_owner
            || d.code.is_empty()
            || d.code.len() > FULL_BYTES
            || d.lines.1 - d.lines.0 >= 64
            || !names.contains(d.name.as_str())
            || d.name.len() < 3
            || (names.len() > 2 && d.name.chars().all(char::is_lowercase))
            || explicit::pending(out, d)
            || docs.iter().any(|other| {
                other.name == d.name && (other.lines != d.lines || other.path != d.path)
            })
            || d.code.lines().any(|s| s.len() > 240)
        {
            continue;
        }
        let overlap = |h: &SearchResult| {
            Path::new(&h.file) == d.path.as_path()
                && h.lines.0 <= d.lines.1
                && h.lines.1 >= d.lines.0
        };
        let pieces: Vec<_> = out.iter().enumerate().filter(|(_, h)| overlap(h)).collect();
        let Some(&(first, h)) = pieces.first() else {
            continue;
        };
        if pieces.iter().any(|&(i, p)| {
            !prepared(p) && p.context_role != Some(ContextRole::Focused)
                || p.lines.0 < d.lines.0
                || p.lines.1 > d.lines.1
                || p.owner_resolution.is_some()
                || !p.deferred_reads.is_empty()
                || i != first
                    && (p.call_site.is_some()
                        || !matches!(
                            p.context_role,
                            Some(
                                ContextRole::Related
                                    | ContextRole::Support
                                    | ContextRole::Alternative
                            )
                        ))
        }) {
            continue;
        }
        let role = match h.context_role {
            Some(ContextRole::Focused) => ContextRole::Focused,
            Some(ContextRole::Support) if h.call_site.is_some() => ContextRole::Support,
            Some(ContextRole::Related | ContextRole::Support | ContextRole::Alternative) => {
                ContextRole::Related
            }
            _ => continue,
        };
        let mut seen = HashSet::new();
        for (_, p) in &pieces {
            if prepared(p) {
                seen.extend(prepared_lines(p).filter_map(|(n, s)| {
                    if s.trim().is_empty() {
                        None
                    } else {
                        n
                    }
                }));
            } else if let Some((source, _)) = d.snapshot() {
                seen.extend(focused_rows(p, source));
            }
        }
        if !seen.contains(&(d.name_row + 1)) {
            continue;
        }
        let Some(mut decision) = d.with_body(|body, src| {
            let lang = get_language_impl(d.path.extension()?.to_str()?)?;
            decision_rows(body, src, lang.as_ref(), &seen)
        }) else {
            continue;
        };
        let mut hit = result(d, role, intent);
        // A multiline literal can contain the renderer's gap marker at
        // column zero. A raw declaration has no synthetic rows yet.
        if prepared_lines(&hit).any(|(line, _)| line.is_none()) {
            continue;
        }
        if d.docstring
            .is_some_and(|(lo, hi)| !(lo..=hi).any(|n| seen.contains(&n)))
        {
            regions::fold(&mut hit, d);
        }
        // Keep ordinary outline gaps when completing a decision would
        // also open a large stretch of unrelated straight-line code.
        if prepared_lines(&hit)
            .any(|(n, s)| n.is_some_and(|n| !decision.contains(&n)) && !s.trim().is_empty())
        {
            if h.call_site.is_some() {
                continue;
            }
            decision.insert(d.lines.0);
            decision.insert(d.lines.1);
            hit.code = compact_rows(
                d.lines,
                prepared_lines(&hit)
                    .filter_map(|(n, s)| n.filter(|k| decision.contains(k)).map(|n| (n, s))),
            );
        }
        let cost = count_block_tokens(&hit.code);
        if cost > 640
            || !fits_page(out, Some(first), &hit.code, options)
            || !prepared_lines(&hit)
                .any(|(n, s)| n.is_some_and(|n| !seen.contains(&n)) && !s.trim().is_empty())
        {
            continue;
        }
        hit.call_site = h.call_site.clone();
        if let Some(site) = &mut hit.call_site {
            site.omitted_decision = None;
        }
        let mut i = 0;
        out.retain(|p| {
            let keep = i == first || !overlap(p);
            i += 1;
            keep
        });
        out[first] = hit;
        break;
    }
}
