//! Look inside the chosen definition before suggesting another file.
//! Require a syntactic signal and a bounded, contiguous omitted run.
use super::super::search_output::is_function;
use super::*;
use support::{range, text};

#[derive(Default)]
struct Evidence {
    named: u16,
    conditional: bool,
    nested: bool,
    writes: usize,
    calls: usize,
}

// Source coordinates, never string matches in comments or documentation.
fn omitted(
    called: bool,
    shown: &HashSet<usize>,
    d: &Candidate,
    names: &[&str],
) -> Option<Vec<(usize, usize)>> {
    let mut visible: Vec<_> = shown.iter().copied().collect();
    visible.sort_unstable();
    let lines: Vec<_> = d.code.lines().collect();
    let mut visible_terms = 0u16;
    let mut gaps = Vec::new();
    for pair in visible.windows(2) {
        let (start, end) = (pair[0] + 1, pair[1] - 1);
        if start > end || end - start >= 24 {
            continue;
        }
        if start < d.lines.0 || end > d.lines.1 {
            continue;
        }
        let Some(rows) = lines.get(start - d.lines.0..=end - d.lines.0) else {
            continue;
        };
        if rows.iter().any(|s| s.len() > 320) || rows.iter().map(|s| s.len()).sum::<usize>() > 2400
        {
            continue;
        }
        gaps.push(((start, end), Evidence::default()));
    }
    if gaps.is_empty() {
        return None;
    }
    let (src, tree) = d.snapshot()?;
    let node = support::focus_node(tree.root_node(), d.lines)?;
    let body = node.child_by_field_name("body")?;
    if body.has_error() || text(wrapper(node), src) != d.code {
        return None;
    }
    {
        let mut stack = vec![(body, false)];
        while let Some((node, inside)) = stack.pop() {
            let kind = node.kind();
            if kind.contains("comment")
                || kind.contains("string")
                || matches!(kind, "char_literal" | "regex")
            {
                continue;
            }
            let (start, end) = range(node);
            let nested = if is_function(kind) {
                function_name(node)
                    .is_some_and(|id| names.contains(&text(id, src)) && shown.contains(&start))
            } else {
                inside
            };
            // A declaration and a use are different evidence. Repeated uses
            // of the same identifier do not justify another gap.
            let mut term = 0u16;
            if (kind.ends_with("identifier") || kind == "constant")
                && node.byte_range().len() >= 4
                && !node
                    .parent()
                    .is_some_and(|p| function_name(p) == Some(node))
            {
                if let Some(i) = names.iter().position(|name| *name == text(node, src)) {
                    term = 1 << i;
                    if shown.contains(&start) {
                        visible_terms |= term;
                    }
                }
            }
            let i = gaps.partition_point(|((_, hi), _)| *hi < start);
            if let Some((_, e)) = gaps
                .get_mut(i)
                .filter(|((lo, hi), _)| *lo <= start && end <= *hi)
            {
                e.named |= term;
                e.conditional |= super::super::search_output::is_guard(kind)
                    || node
                        .parent()
                        .is_some_and(|n| n.child_by_field_name("condition") == Some(node));
                match kind {
                    "assignment"
                    | "assignment_expression"
                    | "compound_assignment_expr"
                    | "augmented_assignment_expression"
                    | "assignment_statement"
                    | "update_expression"
                    | "augmented_assignment"
                    | "operator_assignment" => e.writes += 1,
                    "call" | "call_expression" | "method_invocation" | "method_call_expression" => {
                        e.calls += 1
                    }
                    _ => {}
                }
                e.nested |= nested;
            }
            let mut cursor = node.walk();
            stack.extend(
                node.named_children(&mut cursor)
                    .map(|child| (child, nested)),
            );
        }
    }
    let mut proposals = gaps
        .into_iter()
        .filter_map(|(span, e)| {
            let small = span.1 - span.0 < 5;
            let effects = e.writes + e.calls;
            let priority = if (e.named & !visible_terms) != 0
                && (effects > 0 || e.conditional)
                && (span.1 - span.0 >= 5 || e.nested)
            {
                4
            } else if e.nested && effects > 0
                || small && e.conditional && e.writes > 0 && e.named != 0
            {
                // A compacted alternate branch can assign a different result
                // using the very same option as a branch already on screen.
                3
            } else if small && !e.conditional && e.writes >= 2 && e.calls == 0 {
                2
            } else if small && called && !e.conditional && e.calls >= 2 && e.writes == 0 {
                1
            } else {
                return None;
            };
            Some((priority, span))
        })
        .collect::<Vec<_>>();
    proposals.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    let top = proposals.first()?.0;
    let mut ranges = proposals
        .into_iter()
        .take(if top >= 3 { 2 } else { 1 })
        .filter(|(score, _)| *score >= top.min(3))
        .map(|(_, span)| span)
        .collect::<Vec<_>>();
    ranges.sort_unstable();
    Some(ranges)
}

pub(super) fn suggest(out: &mut [SearchResult], docs: &[Candidate], options: &SearchOptions<'_>) {
    let [query] = options.queries else { return };
    let names: Vec<_> = query.split_whitespace().collect();
    if !(3..=10).contains(&names.len()) {
        return;
    }
    for index in 0..out.len().min(options.max_results.unwrap_or(usize::MAX)) {
        let hit = &out[index];
        if !matches!(
            hit.context_role,
            Some(ContextRole::Focused | ContextRole::Support)
        ) || !(hit.matched_lines.is_some() || hit.code.contains(" omitted ..."))
        {
            continue;
        }
        let Some(d) = docs
            .iter()
            .take(16)
            .find(|d| d.lines == hit.lines && d.path.as_path() == Path::new(&hit.file))
        else {
            continue;
        };
        if !d.eligible
            || d.test
            || d.ambiguous
            || is_test_file(&d.path)
            || d.code.len() > 32768
            || d.lines.1 - d.lines.0 > 256
            || d.name.is_empty()
            || !d
                .name
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '#'))
        {
            continue;
        }
        let Some(mut shown) = within::visible(hit, d) else {
            continue;
        };
        let Some(ranges) = omitted(hit.call_site.is_some(), &shown, d, &names) else {
            continue;
        };
        // A tiny decision is cheaper to show than a tool instruction.
        if ranges.iter().map(|(lo, hi)| hi - lo + 1).sum::<usize>() <= 16 {
            for &(lo, hi) in &ranges {
                shown.extend(lo..=hi);
            }
            let code = super::super::search_output::compact_rows(
                d.lines,
                d.code.lines().enumerate().filter_map(|(i, line)| {
                    let n = d.lines.0 + i;
                    shown.contains(&n).then_some((n, line))
                }),
            );
            if code.len() <= FULL_BYTES
                && code.len() <= hit.code.len() + 1500
                && fits_page(out, Some(index), &code, options)
            {
                if let Some(site) = out[index].call_site.as_mut() {
                    if site
                        .omitted_decision
                        .is_some_and(|(lo, hi)| ranges.iter().any(|&(a, b)| a <= hi && lo <= b))
                    {
                        site.omitted_decision = None;
                    }
                }
                out[index].code = code;
                out[index].matched_lines = None;
                return;
            }
        }
        if !hit.deferred_reads.is_empty() {
            continue;
        }
        out[index].deferred_reads = Box::new([crate::models::DeferredRead::Omitted {
            symbol: d.name.clone(),
            ranges,
        }]);
        return;
    }
    requested_call(out, docs, &names);
}

// A query naming both a visible use and another definition can justify a
// comparison. A matching method name on its own does not resolve a receiver.
fn requested_call(out: &mut [SearchResult], docs: &[Candidate], names: &[&str]) {
    let (Some(hit), Some(primary)) = (out.first(), docs.first()) else {
        return;
    };
    if primary.ambiguous
        || primary.test
        || !primary.eligible
        || primary.path.as_path() != Path::new(&hit.file)
        || primary.lines != hit.lines
        || primary.code.len() > 32768
        || !matches!(
            hit.context_role,
            Some(ContextRole::Primary | ContextRole::Focused)
        )
        || !names.contains(&primary.name.as_str())
        || is_test_file(&primary.path)
        || !hit.deferred_reads.is_empty()
    {
        return;
    }
    let candidates: Vec<_> = docs
        .iter()
        .skip(1)
        .take(8)
        .filter(|d| {
            d.path == primary.path
                && d.eligible
                && !d.ambiguous
                && !d.test
                && d.name.len() >= 3
                && names.contains(&d.name.as_str())
                && d.name
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '$'))
                && d.lines.1 - d.lines.0 < 48
                && d.code.len() <= 3200
                && !cooccurrence::overlap(d, out)
                && docs
                    .iter()
                    .filter(|other| other.path == d.path && other.name == d.name)
                    .count()
                    == 1
        })
        .collect();
    if candidates.is_empty() {
        return;
    }
    let Some(shown) = within::visible(hit, primary) else {
        return;
    };
    let Some((line, d)) = primary.with_body(|body, src| {
        let mut stack = vec![body];
        while let Some(n) = stack.pop() {
            let k = n.kind();
            if k.contains("string") || k.contains("comment") {
                continue;
            }
            if matches!(
                k,
                "call" | "call_expression" | "method_invocation" | "method_call_expression"
            ) {
                if let Some(fun) = n
                    .child_by_field_name("function")
                    .or_else(|| n.child_by_field_name("method"))
                    .or_else(|| n.child_by_field_name("name"))
                {
                    let id = ["field", "property", "attribute"]
                        .iter()
                        .find_map(|key| fun.child_by_field_name(key))
                        .unwrap_or(fun);
                    let line = range(id).0;
                    if shown.contains(&line) {
                        if let Some(&d) = candidates.iter().find(|d| text(id, src) == d.name) {
                            return Some((line, d));
                        }
                    }
                }
            }
            stack.extend(n.named_children(&mut n.walk()));
        }
        None
    }) else {
        return;
    };
    out[0].deferred_reads = Box::new([crate::models::DeferredRead::Named {
        line,
        symbol: d.name.clone(),
        range: d.lines,
    }]);
}
