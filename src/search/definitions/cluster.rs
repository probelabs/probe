//! Complete a set of explicitly requested operations. Treat spelling
//! matches as related source, never as proof of a runtime call.
use super::*;
use crate::search::search_output::compact_rows;

// Bound the extra work independently of the caller's output limit.
const MAX_ADDITIONS: usize = 5;
const EXTRA_TOKENS: usize = 750;

// Require common state or a common requested identifier.
// Source adjacency alone says nothing about related behavior.
fn neighbor(
    d: &Candidate,
    a: &Candidate,
    hit: Option<&SearchResult>,
    names: &[&str],
    hits: &[(usize, usize)],
    peer_hits: &[(usize, usize)],
) -> bool {
    a.path == d.path
        && a.owner == d.owner
        && a.owner_range == d.owner_range
        && (d.lines.1.abs_diff(a.lines.0) <= 2 || a.lines.1.abs_diff(d.lines.0) <= 2)
        && (hit.is_some_and(|h| selector::connected::shares_member(d, a, h))
            || peer_hits
                .iter()
                .any(|&(_, k)| compound(names[k]) && hits.iter().any(|&(_, j)| j == k)))
}

fn restore(
    out: &mut [SearchResult],
    docs: &[Candidate],
    names: &[&str],
    options: &SearchOptions<'_>,
    budget: &mut usize,
) {
    for (i, d) in docs.iter().take(12).enumerate() {
        if !d.eligible || d.test || d.code.len() > 20000 || d.lines.1 - d.lines.0 > 220 {
            continue;
        }
        let Some(at) = out.iter().position(|h| {
            h.lines == d.lines
                && Path::new(&h.file) == d.path.as_path()
                && matches!(
                    h.context_role,
                    Some(ContextRole::Focused | ContextRole::Related | ContextRole::Support)
                )
                && (h.code.contains(" omitted ...") || h.matched_lines.is_some())
        }) else {
            continue;
        };
        let Some(mut rows) = within::visible(&out[at], d) else {
            continue;
        };
        let start = rows.len();
        let hits = navigation::occurrences(d, names, false);
        let mut mask = 0u16;
        for &(n, id) in &hits {
            if rows.contains(&n) {
                mask |= 1 << id;
            }
        }
        if mask.count_ones() < 2 && !(i < 3 && names.contains(&d.name.as_str())) {
            continue;
        }
        for (n, _) in hits {
            if rows.contains(&n) {
                continue;
            }
            let lo = (n.saturating_sub(8)..n).rev().find(|k| rows.contains(k));
            let hi = (n + 1..=n + 8).find(|k| rows.contains(k));
            if let (Some(lo), Some(hi)) = (lo, hi) {
                if hi - lo <= 12 {
                    rows.extend(lo..=hi);
                }
            }
        }
        if rows.len() == start || rows.len() > start + 20 {
            continue;
        }
        let code = compact_rows(
            d.lines,
            d.code.lines().enumerate().filter_map(|(i, line)| {
                let n = d.lines.0 + i;
                rows.contains(&n).then_some((n, line))
            }),
        );
        let cost = count_block_tokens(&code).saturating_sub(count_block_tokens(&out[at].code));
        if cost <= *budget && code.len() <= FULL_BYTES && fits_page(out, Some(at), &code, options) {
            *budget -= cost;
            out[at].code = code;
            out[at].matched_lines = None;
        }
    }
}

fn excerpt(
    d: &Candidate,
    intent: &Intent,
    names: &[&str],
    parameter: bool,
) -> Option<SearchResult> {
    let mut h = result(d, ContextRole::Related, intent);
    if d.lines.1 - d.lines.0 >= 38 {
        let mut keep = HashSet::new();
        keep.extend(d.lines.0..=d.lines.0 + 6);
        let hits = navigation::occurrences(d, names, true);
        // Include short exits which bypass the branch containing the names.
        d.with_body(|body, _| {
            let mut cursor = body.walk();
            for stmt in body.named_children(&mut cursor) {
                let (lo, hi) = support::range(stmt);
                // Keep a bounded callback initializer or final computation
                // when the query explicitly names this signature.
                let computation = parameter
                    && hi - lo < FULL_LINES
                    && (stmt.kind() == "return_statement"
                        || hits.iter().any(|(row, _)| (lo..=hi).contains(row)));
                if computation
                    || hi - lo <= 5 && crate::search::search_output::early_exit_guard(stmt)
                {
                    keep.extend(lo..=hi);
                }
            }
            Some(())
        });
        // A nested callback cannot qualify its enclosing function. Once
        // selected, retain relevant callback branches in the excerpt.
        for (n, _) in hits {
            keep.extend(n.saturating_sub(4)..=n + 4);
        }
        h.code = compact_rows(
            d.lines,
            d.code.lines().enumerate().filter_map(|(i, line)| {
                let n = d.lines.0 + i;
                keep.contains(&n).then_some((n, line))
            }),
        );
    } else if d.path.extension().is_some_and(|s| s == "py") {
        if let Some((lo, hi)) = d.with_body(regions::docstring) {
            h.code = compact_rows(
                d.lines,
                d.code.lines().enumerate().filter_map(|(i, line)| {
                    let n = d.lines.0 + i;
                    (!(lo..=hi).contains(&n)).then_some((n, line))
                }),
            );
        }
    }
    (h.code.len() <= 3600 && count_block_tokens(&h.code) <= 600).then_some(h)
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
    allowed: &HashSet<PathBuf>,
) {
    let [query] = options.queries else { return };
    let names: Vec<_> = query.split_whitespace().collect();
    let Some(best) = docs.first() else {
        return;
    };
    let typed_query = !best.owner.is_empty()
        && names.contains(&qualified::owner(best))
        && names.contains(&best.name.as_str());
    let compound_query = names.iter().any(|s| compound(s));
    let limit = options.max_results.unwrap_or(usize::MAX);
    if out.is_empty()
        || out.len() > limit
        || options.dry_run
        || !(3..=12).contains(&names.len())
        || !compound_query && !typed_query
    {
        return;
    }
    let docs = &docs[..docs.len().min(160)];
    let mut budget = EXTRA_TOKENS;
    if compound_query {
        restore(out, docs, &names, options, &mut budget);
    }
    let shown = |d: &Candidate| {
        out.iter().find(|h| {
            h.lines == d.lines
                && Path::new(&h.file) == d.path.as_path()
                && h.context_role != Some(ContextRole::Alternative)
        })
    };
    let anchors: Vec<_> = docs.iter().filter_map(|d| Some((d, shown(d)?))).collect();
    if anchors.is_empty() {
        return;
    }
    // Only displayed declarations can establish which similarly named
    // methods the query identifies. Reject overloaded or nested namesakes.
    let operations: Vec<_> = anchors
        .iter()
        .copied()
        .filter(|(a, _)| {
            names.contains(&a.name.as_str()) && evidence::linkable(a) && a.same_type(best)
        })
        .collect();
    let visible: HashSet<_> = anchors
        .iter()
        .map(|(d, _)| d.name.trim_start_matches('.'))
        .collect();
    let targets: HashSet<_> = anchors
        .iter()
        .flat_map(|(a, _)| a.links.iter().map(|(file, line, _)| (file, *line)))
        .collect();
    let resolved: HashSet<_> = docs
        .iter()
        .filter(|d| targets.contains(&(&d.path, d.lines.0)))
        .map(|d| d.name.trim_start_matches('.'))
        .collect();
    let mut calls = HashSet::new();
    let mut arguments = HashSet::new();
    for (d, h) in &anchors {
        selector::connected::visible_references(d, h, &mut calls, &mut arguments);
    }
    // A single compound name surrounded by ordinary words does not
    // identify a set of distinct operations. Require body or type evidence.
    let strong = names.iter().filter(|s| compound(s)).count() >= 3;
    // Compute repeated peer evidence once. Restrict it to requested
    // operations in explicitly named types.
    let peers: Vec<_> = docs
        .iter()
        .filter(|a| {
            !a.owner.is_empty()
                && names.contains(&qualified::owner(a))
                && names.contains(&a.name.as_str())
                && a.eligible
                && !a.test
                && !a.lexical_owner
                && a.code.len() <= 20000
                && allowed.contains(&*a.path)
        })
        .map(|a| (a, shown(a), navigation::occurrences(a, &names, false)))
        .collect();
    let mut choices = Vec::new();
    for (i, d) in docs.iter().enumerate() {
        let name = d.name.trim_start_matches('.');
        let owner = qualified::owner(d);
        let requested = names.contains(&name);
        let scoped = !owner.is_empty() && names.contains(&owner) && !d.lexical_owner;
        if !d.eligible
            || d.test
            || d.lexical_owner
            || !allowed.contains(&*d.path)
            || d.code.len() > 20000
            || d.lines.1 - d.lines.0 > 220
            || i >= 20 && !requested && !scoped
            || shown(d).is_some()
        {
            continue;
        }
        if anchors
            .iter()
            .any(|(a, _)| !owner.is_empty() && qualified::owner(a) == owner && !a.same_scope(d))
        {
            continue;
        }
        let hits = navigation::occurrences(d, &names, false);
        let distinct = hits.iter().fold(0u16, |m, (_, k)| m | 1 << k).count_ones();
        let other = hits
            .iter()
            .any(|&(_, k)| names[k] != name && names[k] != owner);
        let size = d.lines.1 - d.lines.0 + 1;
        let same_file = anchors.iter().any(|(a, _)| a.path == d.path);
        let constructor = calls.contains(owner)
            && matches!(name, "__init__" | "constructor" | "initialize" | "new");
        // A name occurring at a call site may be bound to a different
        // receiver. A caller needs evidence independent of that spelling.
        let back_call = hits.iter().any(|&(_, k)| visible.contains(names[k]))
            || d.calls.iter().any(|(n, _, _)| visible.contains(n.as_str()));
        let independent = hits.iter().any(|&(_, k)| {
            names[k] != name
                && names[k] != owner
                && !visible.contains(names[k])
                && compound(names[k])
        });
        let same_owner = !owner.is_empty()
            && anchors.iter().any(|(a, _)| {
                a.path == d.path && a.owner == d.owner && a.owner_range == d.owner_range
            });
        let linked = same_file
            && !d.ambiguous
            && (arguments.contains(name)
                || calls.contains(name) && (owner.is_empty() || same_owner));
        let sibling = scoped
            && size <= 12
            && peers
                .iter()
                .any(|(a, h, other)| neighbor(d, a, *h, &names, &hits, other));
        let exact = requested && !visible.contains(name);
        let constructed = constructor && other && (scoped || same_file && size <= 10);
        let corroborated = constructed
            || distinct >= 3 && !requested
            || scoped && distinct >= 2 && (strong || !back_call);
        // In short queries, use explicit scope and the displayed call
        // chain instead of the number of identifier-shaped terms.
        let exact_owner = scoped && same_owner && requested && !d.ambiguous;
        let local_call = same_file
            && other
            && calls.contains(name)
            && !d.ambiguous
            && (d.owner.is_empty()
                && hits.len() >= 2
                && anchors.iter().any(|(a, _)| {
                    a.path == d.path
                        && a.calls
                            .iter()
                            .any(|(callee, member, _)| !member && callee == name)
                })
                || !owner.is_empty() && calls.contains(owner) && size <= 12);
        let alternative = !strong
            && !resolved.contains(name)
            && requested
            && compound(name)
            && other
            && calls.contains(name)
            && out.iter().any(|h| {
                h.context_role == Some(ContextRole::Alternative)
                    && h.lines.0 == d.lines.0
                    && Path::new(&h.file) == d.path.as_path()
            });
        let related_operation = !operations.is_empty()
            && size <= FULL_LINES
            && evidence::linkable(d)
            && (exact || calls.contains(name) || scoped && distinct >= 2)
            && d.same_type(best)
            && (operations.len() >= 2
                && (exact
                    || operations.iter().any(|(a, h)| {
                        a.direct.iter().any(|&i| {
                            let (callee, member, offset) = &a.calls[i];
                            callee == name
                                && a.can_call(d, *member)
                                && within::visible(h, a)
                                    .is_some_and(|rows| rows.contains(&(a.lines.0 + offset)))
                        })
                    }))
                || scoped
                    && distinct >= 2
                    && siblings::body_evidence(d, intent).1
                    && operations.iter().any(|(a, _)| {
                        d.direct.iter().any(|&i| {
                            let (callee, member, _) = &d.calls[i];
                            callee == &a.name && d.can_call(a, *member)
                        })
                    }));
        if !compound_query && !related_operation {
            continue;
        }
        let sparse = !strong
            && !corroborated
            && (exact_owner || local_call || alternative || related_operation);
        if !strong && !corroborated && !sparse {
            continue;
        }
        // Preserve a resolved target even when only its signature was
        // selected. Equal argument spellings cannot select a new receiver.
        if !scoped
            && !alternative
            && (visible.contains(name)
                || resolved.contains(name) && !targets.contains(&(&d.path, d.lines.0)))
        {
            continue;
        }
        // A user naming both the function and a parameter has independently
        // identified its signature, even when its body delegates via a callback.
        let parameter = strong
            && back_call
            && exact
            && anchors
                .iter()
                .any(|(a, _)| a.path == d.path && names.contains(&a.name.as_str()))
            && compound(name)
            && d.owner.is_empty()
            && !d.ambiguous
            && d.with_body(|body, src| {
                let params = arguments::formals(body.parent()?, src, false)?;
                params
                    .into_iter()
                    .find(|p| {
                        *p != name
                            && names.contains(p)
                            && !visible.contains(p)
                            && pair::distinctive(p)
                    })
                    .map(|_| ())
            })
            .is_some();
        let requested_peer =
            parameter || scoped && requested || strong && exact && same_owner && distinct >= 2;
        if back_call
            && !sparse
            && !(corroborated || sibling || requested_peer || distinct >= 2 && independent)
        {
            continue;
        }
        let score = if related_operation {
            6
        } else if sparse {
            1
        } else if constructed
            || exact && (scoped || same_file && d.owner.is_empty() && !d.ambiguous)
            || sibling
        {
            5
        } else if corroborated
            || scoped
                && other
                && !back_call
                && (size <= 3 || same_owner && hits.len() > 1 && d.signature.lines().count() <= 2)
        {
            4
        } else if exact && compound(name) && (same_file || independent || size >= 5)
            || exact && name.starts_with("__") && name.ends_with("__") && size >= 4
            || exact && same_owner && other
        {
            3
        } else if distinct >= 2 && independent && i < 16 && !back_call && names.len() > 3
            || linked && size <= 12 && (other || size <= 2)
        {
            2
        } else {
            continue;
        };
        choices.push((
            std::cmp::Reverse((
                score,
                same_file && size <= 8,
                if alternative { 0 } else { distinct },
            )),
            d,
            related_operation,
            parameter,
        ));
    }
    choices.sort_by_key(|x| x.0);
    let mut seen = HashSet::new();
    for (_, d, related_operation, parameter) in choices {
        if seen.len() >= MAX_ADDITIONS || !strong && seen.len() >= 2 {
            break;
        }
        if !strong && !seen.is_empty() && !related_operation {
            continue;
        }
        // Keep explicitly requested owners distinct. Otherwise offer
        // only the best body per spelling and leave alternatives to extract.
        let owner = qualified::owner(d);
        let key = (
            d.name.trim_start_matches('.'),
            names.contains(&owner).then_some(owner),
        );
        if seen.contains(&key) {
            continue;
        }
        let alt = out.iter().position(|h| {
            h.context_role == Some(ContextRole::Alternative)
                && h.lines.0 == d.lines.0
                && h.lines.1 <= d.lines.1
                && h.code
                    .strip_suffix(" …")
                    .is_some_and(|s| s.trim() == d.signature.trim())
                && Path::new(&h.file) == d.path.as_path()
        });
        if alt.is_none() && out.len() >= limit {
            continue;
        }
        if out.iter().enumerate().any(|(i, h)| {
            Some(i) != alt
                && Path::new(&h.file) == d.path.as_path()
                && d.lines.0 <= h.lines.1
                && h.lines.0 <= d.lines.1
        }) {
            continue;
        }
        let Some(h) = excerpt(d, intent, &names, parameter) else {
            continue;
        };

        let replaced = alt.map_or(0, |i| count_block_tokens(&out[i].code));
        let cost = count_block_tokens(&h.code).saturating_sub(replaced);
        if cost > budget || !fits_page(out, alt, &h.code, options) {
            continue;
        }
        if let Some(i) = alt {
            out[i] = h;
        } else {
            out.push(h);
        }
        budget -= cost;
        seen.insert(key);
    }
}
