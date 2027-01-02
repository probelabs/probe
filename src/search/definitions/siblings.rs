//! A question may describe two operations in the same file. Keep one compact
//! counterpart when it contributes a decision, then at most one short local
//! related helper or predicate explaining that decision. Never search beyond the filtered
//! definition pool or infer a call from a shared spelling.
use super::*;

fn call(from: &Candidate, to: &Candidate, visible: Option<&[usize]>) -> Option<usize> {
    if from.path != to.path || from.ambiguous || to.ambiguous {
        return None;
    }
    from.direct.iter().find_map(|&index| {
        let (name, member, offset) = &from.calls[index];
        (name == &to.name
            && from.can_call(to, *member)
            && visible.is_none_or(|rows| rows.contains(offset)))
        .then_some(from.lines.0 + offset)
    })
}

// Keep lexical support distinct from call resolution. A comment or matching
// parameter alone is never a reason to show another body.
pub(super) fn body_evidence(doc: &Candidate, intent: &Intent) -> (u16, bool) {
    let body = doc.code.strip_prefix(&doc.signature).unwrap_or("");
    let mut mask = 0;
    let mut branch = false;
    for line in body.lines() {
        let s = line.trim_start();
        if ["//", "#", "/*", "* "].iter().any(|p| s.starts_with(p)) {
            continue;
        }
        mask |= coverage::coverage(s, intent);
        branch |= [
            "if ", "if(", "elif ", "switch ", "match ", "case ", "while ",
        ]
        .iter()
        .any(|p| s.starts_with(p))
            || s.contains(" ? ")
            || s.contains(" if ");
    }
    (mask, branch)
}

// A short reset and a deadline predicate may not call each other. Use
// a common written field as corroboration, never as a call-site annotation.
fn paired_predicate(writer: &Candidate, reader: &Candidate, intent: &Intent) -> bool {
    if writer.owner.is_empty()
        || writer.owner != reader.owner
        || reader.lines.1 - reader.lines.0 > 5
    {
        return false;
    }
    writer.code.lines().any(|line| {
        let Some((lhs, rhs)) = line.trim().split_once('=') else {
            return false;
        };
        let field = lhs.trim();
        if rhs.starts_with('=')
            || !field.contains('.')
            || !field
                .chars()
                .all(|ch| ch.is_alphanumeric() || ch == '.' || ch == '_')
            || coverage::coverage(field, intent) == 0
        {
            return false;
        }
        reader.code.lines().any(|s| {
            s.trim_start().starts_with("return ")
                && ["==", "!=", "<", ">"].iter().any(|op| s.contains(op))
                && s.split(|ch: char| !ch.is_alphanumeric() && ch != '.' && ch != '_')
                    .any(|tok| tok == field)
        })
    })
}

// A result cap can leave a local decision in the discarded tail, while
// the next page selects an entirely different primary. Keep one such
// decision in place of a detached cross-file match. Never displace an
// endpoint of a visible call or turn shared state into a call annotation.
pub(super) fn preserve_decision(
    out: &mut [SearchResult],
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
) {
    let Some(limit) = options.max_results.filter(|&n| n > 2 && n < out.len()) else {
        return;
    };
    let (page, tail) = out.split_at_mut(limit);
    let Some(best) = docs.first().filter(|d| {
        d.eligible
            && !d.test
            && d.path.as_path() == Path::new(&page[0].file)
            && d.lines == page[0].lines
            && matches!(
                page[0].context_role,
                Some(ContextRole::Primary | ContextRole::Focused)
            )
    }) else {
        return;
    };
    // Keep the primary and its first companion. A structural match can
    // recover its place only ahead of a lower-ranked detached result.
    let Some(slot) = page.iter().enumerate().rposition(|(i, hit)| {
        i >= 2
            && hit.context_role == Some(ContextRole::Support)
            && hit.file != page[0].file
            && hit.call_site.is_none()
            && !page.iter().any(|other| {
                other.call_site.as_ref().is_some_and(|site| {
                    site.file == hit.file && (hit.lines.0..=hit.lines.1).contains(&site.line)
                })
            })
    }) else {
        return;
    };
    let local = |hit: &SearchResult| {
        docs.iter().take(25).find(|d| {
            d.eligible
                && d.path == best.path
                && !d.ambiguous
                && !d.test
                && d.lines == hit.lines
                && d.path.as_path() == Path::new(&hit.file)
                && d.code == hit.code
        })
    };
    for hit in tail {
        if hit.context_role != Some(ContextRole::Support)
            || hit.call_site.is_some()
            || hit.lines.1 - hit.lines.0 >= 16
            || hit.code.len() > 2400
        {
            continue;
        }
        let Some(doc) = local(hit) else { continue };
        if !page[slot].score.is_some_and(|score| doc.score > score) {
            continue;
        }
        let guarded = call(doc, best, None).is_some() && body_evidence(doc, intent).1;
        let predicate = || {
            page.iter()
                .filter_map(local)
                .any(|writer| paired_predicate(writer, doc, intent) && writer.same_type(doc))
        };
        if (guarded || predicate()) && fits_page(page, Some(slot), &hit.code, options) {
            std::mem::swap(&mut page[slot], hit);
            return;
        }
    }
}

pub(super) fn expand(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    visible: Option<&[usize]>,
    covered: u16,
) -> u16 {
    let best = &docs[0];
    if !intent.question || intent.identifier.is_some() || best.test || intent.terms.len() < 3 {
        return covered;
    }
    let candidates: Vec<_> = docs
        .iter()
        .skip(1)
        .take(24)
        .filter(|d| {
            d.path == best.path
                && !d.test
                && !d.ambiguous
                && d.name != best.name
                && d.lines.1 - d.lines.0 < FULL_LINES
                && d.code.len() <= 2400
                && !out.iter().any(|r| {
                    Path::new(&r.file) == d.path.as_path()
                        && r.lines.0 <= d.lines.1
                        && d.lines.0 <= r.lines.1
                })
        })
        .collect();
    let selected: Vec<_> = docs
        .iter()
        .take(24)
        .filter(|d| {
            d.path == best.path
                && out.iter().any(|r| {
                    r.lines == d.lines
                        && Path::new(&r.file) == d.path.as_path()
                        && (r.code == d.code || visible.is_some() && d.lines == best.lines)
                })
        })
        .collect();
    let mut choices = Vec::new();
    for &doc in &candidates {
        let (body, branch) = body_evidence(doc, intent);
        let mask = coverage::coverage(&doc.signature, intent) | body;
        let added = (mask & !covered).count_ones();
        let hits = mask.count_ones();
        let related = selected.iter().find_map(|from| {
            call(
                from,
                doc,
                if from.lines == best.lines {
                    visible
                } else {
                    None
                },
            )
        });
        let guarded_caller = branch && call(doc, best, None).is_some();
        let same_scope = best.owner == doc.owner;
        let short = doc.lines.1 - doc.lines.0 < 12;
        // A tiny setter or constructor can match the public operation
        // without implementing it. Require a shared name term and two
        // missing body terms before lowering the peer score threshold.
        let implementation = best.lines.1 - best.lines.0 <= 4
            && short
            && (body & !covered).count_ones() >= 2
            && coverage::coverage(&doc.name, intent) & coverage::coverage(&best.name, intent) != 0;
        let distinct_action = short
            && branch
            && doc.name_hits >= 2.
            && coverage::coverage(&doc.name, intent) & !covered != 0;
        let close = doc.score
            >= best.score
                * if implementation || distinct_action {
                    0.45
                } else {
                    0.60
                };
        // A delegated decision may repeat exactly the vocabulary already
        // present in its caller. The implementation is still missing.
        let delegate =
            related.is_some() && branch && (doc.name_hits >= 2. || short && doc.name_hits >= 1.);
        // A reverse call with a guard can supply policy that the callee
        // cannot describe. Ignore unguarded forwarders.
        let policy = guarded_caller && hits >= 2 && doc.lines.1 - doc.lines.0 < 16;
        let complement = same_scope
            && close
            && hits >= 2
            && body != 0
            && (added > 0 && (branch || doc.name_hits >= 1.)
                || branch && body.count_ones() >= 3 && hits >= 4);
        // Two nearly tied wrappers can expose opposite operations using
        // the same vocabulary. Require independent query evidence in the
        // local delegate before promoting the second wrapper.
        let pair = same_scope
            && doc.name_hits >= 2.
            && best.name_hits >= 2.
            && best.lines.1 - best.lines.0 <= 4
            && doc.lines.1 - doc.lines.0 <= 4
            && doc.score >= best.score * 0.8
            && coverage::coverage(&doc.name, intent) == coverage::coverage(&best.name, intent)
            && candidates.iter().any(|d| {
                d.doc_hits >= 2 && d.lines.1 - d.lines.0 < 12 && call(doc, d, None).is_some()
            });
        if delegate || policy || complement || pair {
            choices.push(((delegate, pair, policy, added, hits), doc, related));
        }
    }
    // Stable ties go to the earlier ranked definition.
    choices.sort_by_key(|(key, _, _)| std::cmp::Reverse(*key));
    let Some((_, peer, site)) = choices.first() else {
        return covered;
    };
    let peer = *peer;
    let mut seen = covered | coverage::coverage(&peer.code, intent);
    let mut hit = result(peer, ContextRole::Support, intent);
    hit.call_site = site.map(|line| crate::models::CallSite::at(&peer.path, line));
    out.push(hit);
    // A short wrapper can check a result and advance shared state, or
    // delegate all the arithmetic to another definition. Never recurse.
    let mut extras = candidates.iter().copied().filter(|doc| {
        doc.lines.1 - doc.lines.0 < 12
            && doc.code.len() <= 800
            && (doc.lines.0 > peer.lines.1 || peer.lines.0 > doc.lines.1)
    });
    let extra = extras
        .clone()
        .find(|doc| {
            let child = call(peer, doc, None).is_some();
            let caller = call(doc, peer, None).is_some();
            if !child && !caller {
                return false;
            }
            let (body, branch) = body_evidence(doc, intent);
            branch && body != 0 || child && peer.lines.1 - peer.lines.0 <= 4 && doc.doc_hits >= 2
        })
        .or_else(|| extras.find(|doc| paired_predicate(peer, doc, intent)));
    if let Some(doc) = extra {
        seen |= coverage::coverage(&doc.code, intent);
        let mut hit = result(doc, ContextRole::Support, intent);
        hit.call_site =
            call(peer, doc, None).map(|line| crate::models::CallSite::at(&peer.path, line));
        out.push(hit);
    }
    seen
}
