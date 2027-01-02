//! A named function can already show the tests that matter but hide all
//! their effects. Use the same two-name allowance as short declarations.
use super::super::support::{range, text};
use super::*;

fn outcome(
    guard: Node,
    source: &OutlineSource,
    shown: &HashSet<usize>,
    names: &[String],
    expanded: Option<&str>,
    section: &[&SearchResult],
) -> Option<(usize, bool, Vec<usize>)> {
    let (start, end) = range(guard);
    let condition = guard_input(guard)?;
    if end - start > 10
        || guard.byte_range().len() > 800
        || !(start..=end_line(condition)).all(|n| shown.contains(&n))
    {
        return None;
    }
    let owner =
        std::iter::successors(guard.parent(), |n| n.parent()).find(|n| is_function(n.kind()))?;
    let id = function_name(owner)?;
    let index = names.iter().position(|s| s == text(id, source.text))?;
    let header = id.start_position().row + 1;
    if !shown.contains(&header) || !shown.contains(&end_line(owner)) || owner.has_error() {
        return None;
    }
    let mut missing: Vec<_> = (start..=end).filter(|n| !shown.contains(n)).collect();
    if missing.is_empty() {
        return None;
    }

    let bytes = source.text.as_bytes();
    let mut inputs = HashSet::new();
    identifiers(condition, bytes, &mut inputs);
    let named = names
        .iter()
        .enumerate()
        .any(|(i, name)| i != index && inputs.contains(name.as_str()))
        || expanded.is_some_and(|name| inputs.contains(name));
    // Without a direct parameter match, only restore a single assignment
    // or early exit between the displayed condition and closing brace.
    if !named
        && (missing.len() != 1
            || !shown.contains(&end)
            || decision_span(guard, start, bytes).is_none())
    {
        return None;
    }
    let mut pending = vec![guard];
    while let Some(node) = pending.pop() {
        if is_function(node.kind()) {
            return None;
        }
        let mut cursor = node.walk();
        pending.extend(node.named_children(&mut cursor));
    }
    let lang = source.language.as_ref()?;
    if std::iter::successors(Some(owner), |n| n.parent()).any(|n| lang.is_test_node(&n, bytes)) {
        return None;
    }
    // A lexical fragment can end at the inner test. Allow its single final
    // outcome only when the next statement is an already displayed return.
    let bounded = named
        && guard.next_named_sibling().is_some_and(|next| {
            next.kind() == "return_statement"
                && range(next) == (end + 1, end + 1)
                && shown.contains(&(end + 1))
        });
    let hit = section.iter().find(|r| {
        let (lo, hi) = r.lines;
        lo > 0
            && lo <= header
            && hi + usize::from(bounded) >= end
            && source
                .lines
                .get(lo - 1..hi)
                .is_some_and(|s| r.code.lines().eq(s.iter().copied()))
    })?;
    if !shown.contains(&end)
        && !source
            .lines
            .get(end - 1)?
            .get(guard.end_position().column..)?
            .trim()
            .is_empty()
    {
        return None;
    }
    if named {
        // Include nearby local inputs to the exact branch, never an
        // unrelated sibling statement or the entire surrounding body.
        identifiers(guard, bytes, &mut inputs);
        for prev in std::iter::successors(guard.prev_named_sibling(), |n| n.prev_named_sibling()) {
            let (a, b) = range(prev);
            if a < hit.lines.0 || start - a > 4 || a != b || binding(prev).is_none() {
                break;
            }
            if consumes_binding(prev, bytes, &mut inputs) && !shown.contains(&a) {
                missing.push(a);
            }
        }
    }
    Some((index, named, missing))
}

pub(super) fn expand(
    section: &[&SearchResult],
    source: &OutlineSource,
    lines: &[(usize, OutlineLineType)],
    names: &[String],
    expanded: Option<&str>,
    allowance: usize,
) -> Option<(usize, Vec<(usize, OutlineLineType)>)> {
    if names.is_empty()
        || allowance == 0
        || crate::language::is_test_file(Path::new(&section.first()?.file))
    {
        return None;
    }
    let shown = lines.iter().map(|(n, _)| *n).collect();
    let mut extra = HashSet::new();
    let mut candidates = Vec::new();
    for &(row, _) in lines.iter().take(256) {
        let Some(guard) = source
            .node_at(row)
            .map(statement)
            .filter(|n| matches!(n.kind(), "if_statement" | "if_expression") && range(*n).0 == row)
        else {
            continue;
        };
        if let Some(candidate) = outcome(guard, source, &shown, names, expanded, section) {
            candidates.push(candidate);
        }
    }
    // Give explicit conditions priority over unrelated early returns.
    candidates.sort_by_key(|(_, named, _)| !named);
    let mut selected = None;
    for (i, _, missing) in candidates {
        if selected.is_some_and(|old| old != i) || extra.len() + missing.len() > allowance {
            continue;
        }
        selected = Some(i);
        extra.extend(missing);
    }
    let index = selected?;
    let mut out = lines.to_vec();
    out.extend(
        extra
            .into_iter()
            .map(|n| (n, OutlineLineType::NestedContext)),
    );
    out.sort_unstable_by_key(|(n, _)| *n);
    Some((index, out))
}

// Return only the end of a small branch inside the visible gap.
// If a long branch mentions a requested name, its first statement
// can establish the effect without exposing the rest of the body.
fn outcome_end(
    source: &OutlineSource,
    left: usize,
    right: usize,
    names: &[String],
) -> Option<usize> {
    let guard = std::iter::successors(Some(source.node_at(left)?), |n| n.parent())
        .find(|p| is_guard(p.kind()) && range(*p).0 == left)?;
    let owner = invocation::enclosing(source, left)?;
    let head = source.lines.get(left.checked_sub(1)?)?;
    let direct = names.iter().any(|n| direct::contains(head, n));
    if !direct
        && !function_name(owner).is_some_and(|id| names.iter().any(|n| n == text(id, source.text)))
    {
        return None;
    }
    let last = range(guard).1;
    let end = if last == left {
        // Consecutive early return and fallback return.
        let next = std::iter::successors(guard.next_named_sibling(), |n| n.next_named_sibling())
            .take_while(|n| range(*n).0 < right && range(*n).0 <= left + 8)
            .find(|n| !n.is_extra())?;
        if next.kind() != "return_statement"
            || range(next).1 >= right
            || !completion::isolated(next, source.text)
        {
            return None;
        }
        range(next).1
    } else if last - left <= 8 {
        if last < right && !completion::isolated(guard, source.text) {
            return None;
        }
        last.min(right - 1)
    } else {
        if !direct {
            return None;
        }
        let body = guard
            .child_by_field_name("consequence")
            .or_else(|| guard.child_by_field_name("body"))
            .or_else(|| {
                // Swift exposes an unfielded statements node. Do not
                // substitute the alternative if the first arm is empty.
                if guard.kind() != "if_statement" {
                    return None;
                }
                let mut cursor = guard.walk();
                let arms = guard.named_children(&mut cursor);
                let first_arm = arms
                    .take_while(|n| n.kind() != "else")
                    .find(|n| n.kind() == "statements");
                first_arm
            })?;
        let mut cursor = body.walk();
        let first = body.named_children(&mut cursor).find(|n| !n.is_extra())?;
        if range(first).0 <= left
            || range(first).1 >= right
            || range(first).1 > left + 4
            || is_guard(first.kind())
            || !completion::isolated(first, source.text)
        {
            return None;
        }
        range(first).1
    };
    if end - left > 8 || end > range(owner).1 {
        return None;
    }
    bounded_end(owner, left, end)
}

fn bounded_end(owner: Node, left: usize, end: usize) -> Option<usize> {
    // Walk only children overlapping the proposed lines. A callback may
    // begin after the first token of an otherwise ordinary statement.
    let mut pending = vec![owner];
    while let Some(node) = pending.pop() {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            let (a, b) = range(child);
            if a > end {
                break;
            }
            if b <= left {
                continue;
            }
            if is_function(child.kind())
                || matches!(
                    child.kind(),
                    "lambda_expression"
                        | "anonymous_method_expression"
                        | "generator_function"
                        | "anonymous_function"
                        | "lambda_literal"
                        | "closure"
                )
            {
                return None;
            }
            pending.push(child);
        }
    }
    Some(end)
}

// Only count syntax tokens, never occurrences in a string or comment.
// Cap lookups even on a very long line with a repeated query term.
fn visible_name<'a>(src: &'a OutlineSource, row: usize, name: &str) -> Option<Node<'a>> {
    let index = row.checked_sub(1)?;
    let line = *src.lines.get(index)?;
    if line.len() > 2048 || name.is_empty() {
        return None;
    }
    let root = src.tree.as_ref()?.root_node();
    let part = |c: char| c.is_alphanumeric() || c == '_';
    line.match_indices(name)
        .filter(|&(pos, _)| {
            !line[..pos].chars().next_back().is_some_and(part)
                && !line[pos + name.len()..].chars().next().is_some_and(part)
        })
        .take(4)
        .find_map(|(pos, _)| {
            let id = root.named_descendant_for_point_range(
                Point::new(index, pos),
                Point::new(index, pos + name.len()),
            )?;
            ((id.kind().ends_with("identifier") || matches!(id.kind(), "name" | "constant"))
                && text(id, src.text) == name)
                .then_some(id)
        })
}

// In a mixed list, two common names by themselves (or in strings)
// should not enable expansion of unrelated small functions.
pub(super) fn mixed_hits(src: &OutlineSource, base: &[OutlineRow], names: &[String]) -> bool {
    let mut first = None;
    let mut compound = false;
    let mut distinct = false;
    for name in names {
        if !base.iter().any(|r| {
            r.kind != OutlineLineType::ClosingBrace
                && r.number
                    .is_some_and(|n| visible_name(src, n, name).is_some())
        }) {
            continue;
        }
        compound |= super::super::definitions::bare_compound(name);
        distinct |= *first.get_or_insert(name) != name;
        if compound && distinct {
            return true;
        }
    }
    false
}

// Keep this fallback local. Require two different requested identifiers
// in the same function, or one complete expression that spans the omission.
// Returning to the same call again does not justify expanding all the
// unrelated statements between repetitions.
fn local_end(
    src: &OutlineSource,
    left: usize,
    right: usize,
    names: &[String],
    visible: &[(usize, OutlineLineType)],
) -> Option<usize> {
    // A guard with a long body has its own rule for the first statement.
    // Its first action can move the left boundary up to four rows into
    // the branch. Never use that new boundary to reopen the same gap.
    if std::iter::successors(src.node_at(left), |n| n.parent())
        .take_while(|p| !is_function(p.kind()))
        .any(|p| {
            let (start, end) = range(p);
            is_guard(p.kind()) && left <= start + 4 && end > start + 8
        })
    {
        return None;
    }
    let owner = invocation::enclosing(src, left + 1)?;
    let (start, end) = range(owner);
    if left < start
        || right > end
        || !(left + 1..right).any(|i| {
            src.lines[i - 1].chars().any(char::is_alphanumeric)
                && src.node_at(i).is_some_and(|n| !is_comment_node(&n))
        })
    {
        return None;
    }
    // Equal boundary names usually mean two unrelated references to a
    // common operation. A different name in the header is insufficient.
    if names.iter().any(|name| {
        visible_name(src, right, name).is_some()
            && (left.saturating_sub(2)..=left).any(|n| {
                visible.binary_search_by_key(&n, |r| r.0).is_ok()
                    && visible_name(src, n, name).is_some()
            })
    }) {
        return None;
    }
    let same_owner = |id: Node| {
        std::iter::successors(id.parent(), |p| p.parent()).find(|n| is_function(n.kind()))
            == Some(owner)
    };
    let local = |n: usize| (start..=end).contains(&n);
    for n in (left.saturating_sub(2)..=left)
        .chain([right])
        .filter(|&n| local(n))
    {
        if visible.binary_search_by_key(&n, |r| r.0).is_err() {
            continue;
        }
        for name in names {
            let Some(id) = visible_name(src, n, name).filter(|&id| same_owner(id)) else {
                continue;
            };
            let spans = std::iter::successors(id.parent(), |p| p.parent())
                .take_while(|p| *p != owner)
                .any(|p| {
                    let (a, b) = range(p);
                    a <= left
                        && b >= right
                        && matches!(
                            p.kind(),
                            "call"
                                | "call_expression"
                                | "method_invocation"
                                | "assignment"
                                | "assignment_expression"
                                | "argument_list"
                                | "return_statement"
                        )
                });
            if spans {
                return bounded_end(owner, left, right - 1);
            }
            if names.iter().any(|other| {
                other != name
                    && visible
                        .iter()
                        .filter(|(i, _)| {
                            // Two names on the same side cannot justify
                            // adding setup or cleanup outside both hits.
                            local(*i)
                                && (if n <= left {
                                    (right..=right + 8).contains(i)
                                } else {
                                    (left.saturating_sub(8)..=left).contains(i)
                                })
                        })
                        .any(|&(i, _)| visible_name(src, i, other).is_some_and(same_owner))
            }) {
                return bounded_end(owner, left, right - 1);
            }
        }
    }
    None
}

// An outline can show the condition that matched without its effect.
// Restore only a small hole inside the same verified function.
pub(super) fn outcomes(
    section: &[&SearchResult],
    source: &OutlineSource,
    base: &[OutlineRow],
    names: &[String],
    allowance: usize,
    local: bool,
    render: impl Fn(Vec<(usize, OutlineLineType)>) -> Vec<OutlineRow>,
    mut fits: impl FnMut(&[OutlineRow]) -> bool,
) -> Option<(Vec<OutlineRow>, usize)> {
    if section.iter().any(|r| r.context_role.is_some()) {
        return None;
    }
    let lines: Vec<_> = base
        .iter()
        .filter_map(|r| Some((r.number?, r.kind)))
        .collect();
    // Verify a section at most once, even when it contains many guards.
    let mut verified = None;
    let mut attempts = 0;
    let mut added = Vec::new();
    let mut spans = Vec::new();
    for (i, &(left, _)) in lines.iter().enumerate() {
        // Python and other indentation-based grammars may end an outline
        // at the condition without a closing delimiter on a separate line.
        let right = lines.get(i + 1).map_or(source.lines.len() + 1, |p| p.0);
        if right <= left + 1 {
            continue;
        }
        let proposed = if local {
            if right > source.lines.len()
                || right - left - 1 > 8
                || right - left - 1 + added.len() > allowance
            {
                continue;
            }
            attempts += 1;
            if attempts > 16 {
                break;
            }
            local_end(source, left, right, names, &lines)
        } else {
            outcome_end(source, left, right, names)
        };
        let Some(end) = proposed else {
            continue;
        };
        if end - left + added.len() > allowance {
            continue;
        }
        let Some(slice) = source.lines.get(left..end) else {
            continue;
        };
        if slice.iter().any(|r| r.len() > 200)
            || !slice.iter().any(|r| r.chars().any(char::is_alphanumeric))
        {
            continue;
        }
        let current = verified.get_or_insert_with(|| {
            section
                .iter()
                .filter_map(|r| {
                    let (lo, hi) = r.lines;
                    let rows = source.lines.get(lo.checked_sub(1)?..hi)?;
                    r.code.lines().eq(rows.iter().copied()).then_some((lo, hi))
                })
                .collect::<Vec<_>>()
        });
        if !current
            .iter()
            .any(|&(lo, hi)| lo <= left && hi >= if local { right } else { end })
            || !super::super::definitions::test_free(
                source.tree.as_ref()?,
                source.text,
                source.language.as_deref()?,
                (left, end),
            )
        {
            continue;
        }
        spans.push(added.len());
        added.extend(left + 1..=end);
        if added.len() == allowance {
            break;
        }
    }
    // Try the batch first. If it misses the budget, try the individual
    // effects in source order so one large effect cannot block a small one.
    let try_add = |extra: &[usize]| {
        let mut expanded = lines.clone();
        expanded.extend(
            extra
                .iter()
                .copied()
                .map(|n| (n, OutlineLineType::NestedContext)),
        );
        expanded.sort_unstable_by_key(|&(n, _)| n);
        let next = render(expanded);
        let count = next
            .iter()
            .filter(|r| r.number.is_some())
            .count()
            .checked_sub(lines.len())?;
        (count == extra.len() && continuity::preserves(base, &next, source))
            .then_some((next, count))
    };
    if added.is_empty() {
        return None;
    }
    if let Some(found) = try_add(&added).filter(|(next, _)| fits(next)) {
        return Some(found);
    }
    if spans.len() <= 1 {
        return None;
    }
    spans.push(added.len());
    spans
        .windows(2)
        .find_map(|p| try_add(&added[p[0]..p[1]]).filter(|(next, _)| fits(next)))
}
