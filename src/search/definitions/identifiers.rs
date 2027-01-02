//! Keep short exact implementations distinguishable on a bare-name lookup.
use super::*;
use crate::search::search_output::{self, usage::call_of};

// An AST span does not own a whole line. Hiding another occurrence on
// that line also marks the unseen occurrence as read for the session.
pub(super) fn shared_line(d: &Candidate) -> bool {
    let Some((node, src)) = owner_context::method(d) else {
        return false;
    };
    let decl = wrapper(node);
    let before = src[..decl.start_byte()]
        .rsplit('\n')
        .next()
        .unwrap_or_default();
    let after = src[decl.end_byte()..]
        .split('\n')
        .next()
        .unwrap_or_default();
    types::mentions(before, &d.name) || types::mentions(after, &d.name)
}

// Treat an unrendered outline as all its original lines for the fit test.
// The raw block limiter and the row renderer charge different amounts.
pub(super) fn fits(out: &[SearchResult], options: &SearchOptions<'_>) -> bool {
    if instantiation::cost(out, &[], options).is_none() {
        return false;
    }
    if out.iter().all(search_output::prepared) {
        return search_output::choices_fit(out, options);
    }
    let mut full = out.to_vec();
    for hit in &mut full {
        if !search_output::prepared(hit)
            && matches!(
                hit.context_role,
                Some(ContextRole::Focused | ContextRole::CandidateOutline)
            )
        {
            hit.context_role = Some(ContextRole::Primary);
        }
    }
    search_output::choices_fit(&full, options)
}

fn local_call(d: &Candidate) -> bool {
    d.with_body(|body, src| {
        for child in body.named_children(&mut body.walk()) {
            if let Some(id) = function_name(child) {
                let name = support::text(id, src);
                if support::occurrences(body, src, name)
                    .filter(|id| {
                        id.parent()
                            .is_some_and(|p| p.child_by_field_name("function") == Some(*id))
                    })
                    .filter_map(call_of)
                    .any(|call| {
                        std::iter::successors(call.parent(), |n| n.parent())
                            .take_while(|n| *n != body)
                            .all(|n| !within::nested_function(n))
                    })
                {
                    return Some(());
                }
            }
        }
        None
    })
    .is_some()
}

fn expand(hit: &SearchResult, d: &Candidate, intent: &Intent) -> Option<SearchResult> {
    if d.code.len() > FULL_BYTES || d.runtime_row.is_some() || d.lines.0 == d.lines.1 {
        return None;
    }
    let span = d.lines.1 - d.lines.0;
    if hit.context_role == Some(ContextRole::Alternative) {
        if span >= FULL_LINES
            || hit.matched_lines.is_some()
            || !d.eligible
            || span <= d.header_lines
        {
            return None;
        }
        let mut full = owner_context::member_preserving(d, intent, &[d.lines.0])?;
        full.context_role = Some(ContextRole::Candidate);
        return Some(full);
    }
    // An outline can show a local helper while eliding its caller or vice versa.
    // Only fill a small, isolated body containing both pieces.
    let role = match hit.context_role? {
        ContextRole::Focused => ContextRole::Primary,
        ContextRole::CandidateOutline => ContextRole::Candidate,
        _ => return None,
    };
    if hit.lines != d.lines
        || span >= 2 * FULL_LINES
        || !local_call(d)
        || !navigation::readable(d, d.lines, false)
    {
        return None;
    }
    let (node, src) = owner_context::method(d)?;
    if !search_output::completion::isolated(wrapper(node), src)
        || support::text(wrapper(node), src) != d.code
    {
        return None;
    }
    let mut full = hit.clone();
    full.context_role = Some(role);
    full.code.clone_from(&d.code);
    full.matched_lines = None;
    Some(full)
}

pub(super) fn complete(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    name: &str,
    intent: &Intent,
    options: &SearchOptions<'_>,
) {
    for i in 0..out.len() {
        let hit = &out[i];
        if !matches!(
            hit.context_role,
            Some(ContextRole::Alternative | ContextRole::Focused | ContextRole::CandidateOutline)
        ) {
            continue;
        }
        let Some(d) = docs.iter().find(|d| {
            !d.test
                && d.name == name
                && d.lines.0 == hit.lines.0
                && d.path.as_path() == Path::new(&hit.file)
        }) else {
            continue;
        };
        // Mixing a free function with a method can suggest a dispatch
        // relationship. Leave those to the binding-aware forwarding pass.
        if hit.context_role == Some(ContextRole::Alternative)
            && (docs[0].owner.is_empty() || d.owner.is_empty())
        {
            continue;
        }
        if docs.iter().any(|other| {
            !std::ptr::eq(other, d)
                && other.name == name
                && other.path == d.path
                && d.lines.0 <= other.lines.1
                && other.lines.0 <= d.lines.1
        }) || out
            .iter()
            .enumerate()
            .any(|(j, h)| j != i && roots::overlaps(h, &d.path, d.lines))
        {
            continue;
        }
        let Some(full) = expand(hit, d, intent) else {
            continue;
        };
        let old = std::mem::replace(&mut out[i], full);
        if !fits(out, options) {
            out[i] = old;
        } else if old.context_role == Some(ContextRole::Alternative) {
            qualified::mark_candidates(out);
        }
    }
    caller(out, docs, name, options);
}

// A short caller in the same type can show how an implementation is
// configured. Keep the call and its outcome together. Do not follow a
// receiver on some other object, even when its type has a familiar spelling.
fn caller(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    name: &str,
    options: &SearchOptions<'_>,
) {
    let (Some(best), Some(first)) = (docs.first(), out.first()) else {
        return;
    };
    if best.test
        || best.ambiguous
        || best.owner.is_empty()
        || !bare_compound(name)
        || !matches!(
            first.context_role,
            Some(ContextRole::Primary | ContextRole::Focused)
        )
        || first.lines != best.lines
        || Path::new(&first.file) != best.path.as_path()
        || out.len() >= options.max_results.unwrap_or(usize::MAX)
        || docs.iter().skip(1).any(|d| d.exact_name && !d.test)
    {
        return;
    }
    for d in docs
        .iter()
        .skip(1)
        .filter(|d| {
            !d.test
                && d.eligible
                && d.path == best.path
                && d.code.len() <= 12000
                && d.code.contains(name)
        })
        .take(16)
    {
        if !d.can_call(best, true)
            || !consumers::same_receiver(d, best)
            || out.iter().any(|h| roots::overlaps(h, &d.path, d.lines))
        {
            continue;
        }
        let Some(mut hit) = d.with_body(|body, src| {
            let method = body.parent()?;
            let doc = regions::docstring(body, src);
            if d.lines.1 - d.lines.0 + 1 - doc.map_or(0, |(a, b)| b - a + 1) > 24
                || !search_output::completion::isolated(wrapper(method), src)
                || !navigation::readable(d, d.lines, false)
            {
                return None;
            }
            // The visited identifier must itself be a direct invocation.
            // A different, shadowed occurrence in this body is insufficient.
            let mut line = None;
            let refs = support::visit_references(method, src, None, |key, id, direct| {
                if direct && key == (name, true) && call_of(id).is_some() {
                    line.get_or_insert(id.start_position().row + 1);
                }
            });
            let line = line?;
            let (refs, _) = support::filter_enclosing_bindings(method, src, refs, HashMap::new());
            if refs.get(&(name, true)) != Some(&true) {
                return None;
            }
            let rows = src
                .lines()
                .enumerate()
                .take(d.lines.1)
                .skip(d.lines.0 - 1)
                .filter_map(|(i, s)| {
                    (!doc.is_some_and(|(a, b)| (a..=b).contains(&(i + 1))))
                        .then(|| (i + 1, s.to_owned()))
                })
                .collect();
            pair::call_excerpt(&rows, line, d.path.to_str()?)
        }) else {
            continue;
        };
        if count_block_tokens(&hit.code) > 400 {
            continue;
        }
        hit.rank = Some(out.len() + 1);
        out.push(hit);
        if fits(out, options) {
            break;
        }
        out.pop();
    }
}
