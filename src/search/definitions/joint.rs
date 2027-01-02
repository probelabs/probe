//! Score a short requested operation together with the decision it invokes.
//! Neither half can replace an existing result or escape the normal page budget.
mod bindings;

use super::*;
use std::cmp::Reverse;

fn available(out: &[SearchResult], d: &Candidate) -> bool {
    !d.test
        && !d.lexical_owner
        && evidence::linkable(d)
        && d.lines.1 > d.lines.0
        && d.lines.1 - d.lines.0 < FULL_LINES
        && d.code.len() <= FULL_BYTES
        && !explicit::pending(out, d)
        && !out.iter().any(|h| {
            Path::new(&h.file) == d.path.as_path()
                && h.lines.0 <= d.lines.1
                && d.lines.0 <= h.lines.1
        })
}

fn stems(name: &str) -> HashSet<String> {
    let mut set = HashSet::new();
    words(name, |w| {
        set.insert(term(w));
    });
    set
}

// Prefer exact names, then a compound identifier fully explained by
// another name. A single shared word is weak unless independently
// corroborated by multiple requested operations and the caller.
fn agreement(
    a: &Candidate,
    b: &Candidate,
    caller_requested: bool,
    named: bool,
    pair: bool,
    queries: &[(&str, HashSet<String>)],
) -> Option<u8> {
    if named {
        return Some(3);
    }
    let to = stems(&b.name);
    if to.is_empty() {
        return None;
    }
    if queries.iter().any(|(q, parts)| {
        (parts.len() >= 2 || pair && *q == a.name) && !parts.is_empty() && parts.is_subset(&to)
            || to.len() >= 2 && to.is_subset(parts)
    }) {
        return Some(2);
    }
    if !pair {
        let from = stems(&a.name);
        // An explicit operation plus a separate keyword can identify a
        // helper, e.g. "render_report footer" and a call to build_footer.
        if caller_requested
            && queries.iter().any(|(word, parts)| {
                word.len() >= 3
                    && parts.len() == 1
                    && parts.is_disjoint(&from)
                    && parts.is_subset(&to)
            })
        {
            return Some(2);
        }
        if from.intersection(&to).any(|word| {
            queries
                .iter()
                .filter(|(_, parts)| parts.len() >= 2 && parts.contains(word))
                .take(2)
                .count()
                == 2
        }) {
            return Some(1);
        }
    }
    None
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
    allowed: &HashSet<PathBuf>,
) {
    let [query] = options.queries else { return };
    // Keep the optional exact-read slots available and respect explicit modes.
    let slots = options
        .max_results
        .unwrap_or(usize::MAX)
        .saturating_sub(out.len() + 4);
    if options.session.is_none()
        || options.dry_run
        || options.no_merge
        || options.reranker != "bm25"
        || options.max_bytes.is_some()
        || options.max_tokens.is_some_and(|n| n < 2000)
        || slots == 0
        || out.is_empty()
        || docs[0].test
        || query.len() > 2048
    {
        return;
    }
    // Compound-operation evidence applies to keyword lists. Shared
    // vocabulary in narrative questions is not a request to expand a body.
    if !query
        .chars()
        .all(|c| c.is_alphanumeric() || c == '_' || c.is_whitespace())
    {
        return;
    }
    let names: HashSet<_> = query.split_whitespace().collect();
    if !(2..=12).contains(&names.len()) || !names.iter().any(|s| compound(s)) {
        return;
    }
    let queries: Vec<_> = names.iter().map(|s| (*s, stems(s))).collect();
    let requested = |d: &Candidate| {
        names.contains(d.name.as_str())
            && (compound(&d.name)
                || d.name.starts_with(char::is_uppercase)
                || names.contains(d.owner.as_str()))
    };
    let mut tried = HashSet::new();
    let mut choices = Vec::new();
    let shortlist = &docs[..docs.len().min(80)];
    'callers: for (rank, a) in shortlist.iter().enumerate() {
        if a.test
            || a.direct.is_empty()
            || !evidence::linkable(a)
            || !allowed.contains(a.path.as_ref())
        {
            continue;
        }
        let mut file = out.iter().filter(|h| {
            Path::new(&h.file) == a.path.as_path()
                && h.context_role != Some(ContextRole::Alternative)
        });
        if file.clone().next().is_none() {
            continue;
        }
        let existing = file.find(|h| h.lines == a.lines);
        let shown = if let Some(h) = existing {
            let Some(rows) = within::visible(h, a) else {
                continue;
            };
            Some(rows)
        } else if slots >= 2 && requested(a) && available(out, a) {
            None
        } else {
            continue;
        };
        for &i in &a.direct {
            if tried.len() >= 24 {
                break 'callers;
            }
            let (name, member, offset) = &a.calls[i];
            if shown
                .as_ref()
                .is_some_and(|rows| !rows.contains(&(a.lines.0 + offset)))
            {
                continue;
            }
            let mut targets = shortlist.iter().filter(|b| {
                b.name == *name && b.path == a.path && evidence::invocation(a, b, i, *member)
            });
            let Some(b) = targets.next() else { continue };
            let pair = shown.is_none();
            if targets.next().is_some()
                || tried.contains(&(rank, b.lines))
                || !available(out, b)
                || a.lines.0 <= b.lines.1 && b.lines.0 <= a.lines.1
            {
                continue;
            }
            let Some(strength) = agreement(a, b, requested(a), requested(b), pair, &queries) else {
                continue;
            };
            // A shared word alone can justify only a small helper,
            // anchored at an actual request or a visible call chain.
            if strength == 1
                && (b.lines.1 - b.lines.0 >= FULL_LINES / 2
                    || !requested(a)
                        && !existing.is_some_and(|h| {
                            h.call_site.is_some()
                                || matches!(
                                    h.context_role,
                                    Some(ContextRole::Primary | ContextRole::Focused)
                                )
                        }))
            {
                continue;
            }
            tried.insert((rank, b.lines));
            if !a.same_scope(b) || !bindings::certain(a, b, *member) {
                continue;
            }
            let decision = result(b, ContextRole::Related, intent);
            if !selector::connected::visible_decision(b, &decision)
                || !navigation::readable(b, b.lines, false)
            {
                continue;
            }
            let mut hits = Vec::new();
            if pair {
                if !navigation::readable(a, a.lines, false) {
                    continue;
                }
                hits.push(result(a, ContextRole::Related, intent));
            }
            hits.push(decision);
            let cost = hits
                .iter()
                .map(|h| count_block_tokens(&h.code))
                .sum::<usize>();
            if cost > 750
                || hits.iter().any(|h| {
                    super::super::search_output::prepared_lines(h).any(|(n, _)| n.is_none())
                })
            {
                continue;
            }
            choices.push(((strength, pair, Reverse(rank), Reverse(cost)), hits));
        }
    }
    choices.sort_by_key(|p| Reverse(p.0));
    let start = out.len();
    for (_, hits) in choices {
        for hit in hits {
            if !fits_page(out, None, &hit.code, options) {
                out.truncate(start);
                break;
            }
            out.push(hit);
        }
        if out.len() > start {
            break;
        }
    }
}
