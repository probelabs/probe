//! Select complementary evidence before applying the caller's result budget.
//! Names in strings or comments never establish a call edge.
use super::{result, term_mask, Candidate, ContextRole, Intent, SearchResult};
use std::path::Path;

pub(super) fn coverage(code: &str, intent: &Intent) -> u16 {
    term_mask(code, &intent.terms)
}

// Offsets are relative to the primary result. Prepared excerpts already
// contain explicit gaps, so their text can be used without remapping.
pub(super) fn primary_terms(
    primary: &SearchResult,
    visible: Option<&[usize]>,
    intent: &Intent,
) -> u16 {
    if let Some(lines) = visible.filter(|_| primary.matched_lines.is_some()) {
        return primary
            .code
            .lines()
            .enumerate()
            .filter(|(i, _)| lines.binary_search(i).is_ok())
            .fold(0, |mask, (_, line)| mask | coverage(line, intent));
    }
    coverage(&primary.code, intent)
}

/// Relative source lines where a competing implementation can supply a
/// missing concept. Prefer explanatory code over comments or the signature.
pub(super) fn missing_evidence(doc: &Candidate, intent: &Intent, covered: u16) -> Vec<usize> {
    if doc.code.len() > 96 * 1024 || doc.code.len() <= doc.signature.len() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    let mut missing = 0;
    let signature = coverage(&doc.signature, intent);
    for (i, line) in doc.code.lines().enumerate() {
        let line = line.trim_start();
        if line.starts_with("//") || line.starts_with('#') || line.starts_with('*') {
            continue;
        }
        let novel = coverage(line, intent) & !covered;
        if novel != 0 && i >= doc.signature.lines().count() {
            missing |= novel;
            hits.push(i);
        }
    }
    // Suppress one-off mentions buried in a body. An exposed parameter
    // or name and an independent match provide a reason to inspect it.
    if missing & signature == 0 || doc.name_hits < 1. {
        return Vec::new();
    }
    hits
}

// When the question distinguishes cases, the predicate is the decision.
// Expanding the long operation after every return obscures it. Keep branch
// handlers that introduce a missing query concept in their signature.
pub(super) fn prune_branch_targets(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
) {
    let best = &docs[0];
    if !best.distinguishes_cases {
        return;
    }
    let covered = coverage(&best.code, intent);
    out.retain(|hit| {
        if hit.context_role != Some(ContextRole::Support)
            || hit.lines.1 - hit.lines.0 < 12
            || Path::new(&hit.file) != best.path.as_path()
        {
            return true;
        }
        let Some(doc) = docs
            .iter()
            .find(|d| d.lines == hit.lines && d.path == best.path)
        else {
            return true;
        };
        if coverage(&doc.signature, intent) & !covered != 0 {
            return true;
        }
        let mut returned = false;
        for (name, member, line) in &best.calls {
            if name != &doc.name || !best.can_call(doc, *member) {
                continue;
            }
            if !best
                .code
                .lines()
                .nth(*line)
                .is_some_and(|s| s.trim_start().starts_with("return "))
            {
                return true;
            }
            returned = true;
        }
        !returned
    });
}

fn included(out: &[SearchResult], doc: &Candidate) -> bool {
    out.iter()
        .any(|r| Path::new(&r.file) == doc.path.as_path() && r.lines.0 == doc.lines.0)
}

// Resolve close local candidates even when a broad caller would normally
// suppress long delegates. Require a unique definition and a real call
// on a visible line. The existing budget pass will outline long delegates.
pub(super) fn complement(
    docs: &[Candidate],
    intent: &Intent,
    visible: Option<&[usize]>,
    out: &mut Vec<SearchResult>,
    primary: u16,
) {
    if !intent.question {
        return;
    }
    let best = &docs[0];
    let covered = out[1..]
        .iter()
        .fold(primary, |mask, r| mask | coverage(&r.code, intent));
    let wrappers: Vec<_> = docs
        .iter()
        .filter(|d| {
            d.path == best.path
                && d.lines != best.lines
                && d.lines.1 - d.lines.0 < 24
                && out.iter().any(|r| {
                    Path::new(&r.file) == d.path.as_path() && r.lines == d.lines && r.code == d.code
                })
        })
        .collect();
    let extra = docs
        .iter()
        .skip(1)
        .take(12)
        .filter_map(|d| {
            if d.test
                || d.path != best.path
                || d.score < best.score * 0.50
                || d.code.len() > 32 * 1024
                || included(out, d)
                || !d.owner.is_empty() && d.owner != best.owner
            {
                return None;
            }
            let downstream = best.calls.iter().any(|(name, member, line)| {
                *name == d.name
                    && best.can_call(d, *member)
                    && visible.is_none_or(|lines| lines.contains(line))
            });
            let returned = wrappers.iter().any(|wrapper| {
                wrapper.calls.iter().any(|(name, member, offset)| {
                    *name == d.name
                        && wrapper.can_call(d, *member)
                        && wrapper.code.lines().nth(*offset).is_some_and(|line| {
                            line.trim_start().starts_with("return ")
                                || *offset + 2 >= wrapper.lines.1 - wrapper.lines.0
                                    && d.name_hits >= 1.
                        })
                })
            });
            let upstream = d.lines.1 - d.lines.0 < 24
                && d.name_hits >= 1.
                && d.calls
                    .iter()
                    .any(|(name, member, _)| *name == best.name && d.can_call(best, *member));
            if !downstream && !upstream && !returned {
                return None;
            }
            let added = (coverage(&d.code, intent) & !covered).count_ones();
            // A query can describe a policy and its mechanism using
            // the same vocabulary. The direct call and an independent
            // name match are stronger evidence than raw term novelty.
            let strong = if upstream {
                d.score >= best.score * 0.75 && d.name_hits >= 1.
            } else {
                d.score >= best.score * 0.60 && d.name_hits >= 1.
                    || d.name_hits >= 2. && d.lines.1 - d.lines.0 < 32
            };
            if !strong && (!(downstream || returned) && added < 2 || added == 0) {
                return None;
            }
            Some((d, added.min(3) as f64 + d.score / best.score))
        })
        .max_by(|a, b| a.1.total_cmp(&b.1));
    if let Some((doc, _)) = extra {
        out.push(result(doc, ContextRole::Support, intent));
    }
}

// Greedy marginal coverage. Rank executable decisions above a repeated
// signature or data shape when only one supporting slot remains.
pub(super) fn order(results: &mut Vec<SearchResult>, intent: &Intent, primary: u16) -> u16 {
    if results.len() < 2 || intent.identifier.is_some() {
        return primary;
    }
    let out = &mut results[1..];
    let mut evidence: Vec<_> = out
        .iter()
        .map(|r| {
            let mask = coverage(&r.code, intent);
            let callable = r.node_type.contains("function")
                || r.node_type.contains("method")
                || r.node_type == "export_statement";
            (
                mask,
                callable,
                r.code.lines().any(|s| {
                    ["if ", "match ", "return "]
                        .iter()
                        .any(|p| s.trim_start().starts_with(p))
                }),
            )
        })
        .collect();
    let mut seen = primary;
    for i in 0..out.len() {
        let priority = |j: usize| {
            let (mask, callable, decision) = evidence[j];
            let added = (mask & !seen).count_ones().min(3);
            (
                added * 3 + u32::from(callable) * 2 + u32::from(decision),
                mask.count_ones(),
                std::cmp::Reverse(j),
            )
        };
        let j = (i..out.len()).max_by_key(|&j| priority(j)).unwrap();
        seen |= evidence[j].0;
        evidence.swap(i, j);
        out.swap(i, j);
    }
    if !intent.question || out.len() <= 3 {
        return seen;
    }
    // Match the marginal coverage used to order helpers. After the two
    // strongest links, require a new concept or a small, relevant decision.
    // Count only retained helpers when deciding whether to offer alternatives.
    let mut covered = primary;
    let broad = evidence.len() > 5;
    let mut ranked = evidence.into_iter().enumerate();
    let mut first = true;
    results.retain(|hit| {
        if std::mem::take(&mut first) {
            return true;
        }
        let (i, (mask, callable, decision)) = ranked.next().unwrap();
        // A bound, directly indexed or iterated literal can decide the
        // result without repeating any of the words at its use site.
        let small_table = hit.node_type == "var_declaration"
            && hit.file.ends_with(".go")
            && hit.lines.1.saturating_sub(hit.lines.0) < 8
            && hit.code.len() <= 512;
        let keep = i < 2
            || small_table
            || mask & !covered != 0
            || (callable
                && hit.lines.1 - hit.lines.0 <= 8
                && (mask.count_ones() >= 2 || decision && !broad));
        if keep {
            covered |= mask;
        }
        keep
    });
    covered
}

// A short operation spelled out as separate words can be more useful than
// its signature. Never match an arbitrary subset or reordered words.
pub(super) fn spelled_out(doc: &Candidate, options: &super::SearchOptions<'_>) -> bool {
    let [q] = options.queries else {
        return false;
    };
    if doc.lines.1 - doc.lines.0 >= 8 || doc.code.len() > 512 || doc.name_hits < 2. {
        return false;
    }
    let parts = super::downstream::parts(&doc.name);
    parts.len() >= 2
        && q.split_whitespace()
            .map(str::to_lowercase)
            .collect::<Vec<_>>()
            .windows(parts.len())
            .any(|span| span == parts)
}

// Leave an unrelated namesake navigable by signature. A second type can
// still implement a delegated operation or consume a requested parameter.
pub(super) fn unrequested_owner(
    best: &Candidate,
    other: &Candidate,
    primary: &SearchResult,
    options: &super::SearchOptions<'_>,
) -> bool {
    let [q] = options.queries else {
        return false;
    };
    if best.owner.is_empty() || other.owner.is_empty() || best.owner == other.owner {
        return false;
    }
    let wanted = super::qualified::owner(best);
    let names: Vec<_> = q.split_whitespace().collect();
    if !names.contains(&wanted) || names.contains(&super::qualified::owner(other)) {
        return false;
    }
    let extra: Vec<_> = names
        .into_iter()
        .filter(|&s| s != wanted && s != best.name && super::compound(s))
        .collect();
    if !extra.is_empty() && !super::navigation::occurrences(other, &extra, false).is_empty() {
        return false;
    }
    super::selector::connected::visible_calls(best, primary)
        .is_some_and(|calls| !calls.contains(best.name.as_str()))
}
