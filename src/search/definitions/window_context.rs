//! Enrich a ranked co-occurrence excerpt with complete statements.
//! The ranked window is a seed. Do not infer a call edge from its text.
use super::*;
use crate::search::search_output::{
    binding, compact_rows, early_exit_guard, guard_input, identifiers, is_function, statement,
};
use support::{range, text};

fn invoked(n: Node, src: &str, names: &[&str]) -> bool {
    if !matches!(n.kind(), "call" | "call_expression") {
        return false;
    }
    n.child_by_field_name("function").is_some_and(|f| {
        let name = f
            .child_by_field_name("property")
            .or_else(|| f.child_by_field_name("attribute"))
            .or_else(|| f.child_by_field_name("field"))
            .unwrap_or(f);
        names.contains(&text(name, src))
    })
}

fn reads<'s>(node: Node, source: &'s str) -> HashSet<&'s str> {
    let mut ids = HashSet::new();
    identifiers(node, source.as_bytes(), &mut ids);
    ids
}

fn adjusts(guard: Node, src: &str, args: &HashSet<&str>) -> bool {
    let Some(cond) = guard_input(guard) else {
        return false;
    };
    let Some(body) = guard.child_by_field_name("consequence") else {
        return false;
    };
    if guard.child_by_field_name("alternative").is_some() || body.named_child_count() != 1 {
        return false;
    }
    let Some(assignment) = body.named_child(0) else {
        return false;
    };
    let assignment = if assignment.kind() == "statement_list" && assignment.named_child_count() == 1
    {
        assignment.named_child(0).unwrap_or(assignment)
    } else {
        assignment
    };
    let Some(mut lhs) = binding(assignment) else {
        return false;
    };
    if lhs.kind() == "expression_list" && lhs.named_child_count() == 1 {
        lhs = lhs.named_child(0).unwrap();
    }
    let id = text(lhs, src);
    lhs.kind() == "identifier"
        && args.contains(id)
        && reads(cond, src).contains(id)
        && matches!(
            statement(assignment).kind(),
            "assignment" | "assignment_statement" | "assignment_expression"
        )
}

// A clipped window may start inside a rejection branch. Include a preceding
// conditional update only when it adjusts one of the visible call's inputs.
fn prerequisite(stmt: Node, call: Node, src: &str, start: usize) -> Option<usize> {
    let args = reads(call.child_by_field_name("arguments")?, src);
    let mut prev = stmt.prev_named_sibling()?;
    if early_exit_guard(prev)
        && guard_input(prev).is_some_and(|n| !reads(n, src).is_disjoint(&args))
    {
        prev = prev.prev_named_sibling()?;
    }
    let first = range(prev).0;
    (first < start && range(stmt).0.saturating_sub(first) <= 10 && adjusts(prev, src, &args))
        .then_some(first)
}

fn calls<'a>(n: Node<'a>, src: &str, names: &[&str]) -> Option<Node<'a>> {
    let mut stack = vec![n];
    let mut cursor = n.walk();
    while let Some(next) = stack.pop() {
        if invoked(next, src, names) {
            return Some(next);
        }
        if !is_function(next.kind()) && !next.kind().contains("string") {
            stack.extend(next.named_children(&mut cursor));
        }
    }
    None
}

// Keep a conditional construction of the argument to another named
// operation. Only follow local identifiers in this statement list.
fn consumer(stmt: Node, src: &str, names: &[&str], end: usize) -> Option<Vec<(usize, usize)>> {
    let lhs = binding(stmt)?;
    if !matches!(
        lhs.kind(),
        "identifier"
            | "pattern_list"
            | "tuple_pattern"
            | "array_pattern"
            | "object_pattern"
            | "expression_list"
    ) {
        return None;
    }
    let values = reads(lhs, src);
    if values.is_empty() || values.len() > 6 {
        return None;
    }
    let mut guards = Vec::new();
    let mut reassigned = HashSet::new();
    for next in
        std::iter::successors(stmt.next_named_sibling(), |n| n.next_named_sibling()).take(32)
    {
        if is_function(next.kind()) || next.descendant_count() > 400 {
            return None;
        }
        let (lo, hi) = range(next);
        if matches!(
            next.kind(),
            "for_statement"
                | "for_expression"
                | "while_statement"
                | "while_expression"
                | "loop_expression"
                | "try_statement"
        ) || matches!(
            statement(next).kind(),
            "return_statement" | "return_expression" | "throw_statement" | "raise_statement"
        ) {
            return None;
        }
        if let Some(cond) = next.child_by_field_name("condition") {
            if hi > end && !reads(cond, src).is_disjoint(&values) {
                guards.push(next);
            }
            continue;
        }
        let call = statement(next);
        if lo > end && invoked(call, src, names) {
            let args = reads(call.child_by_field_name("arguments")?, src);

            let mut spans = Vec::new();
            for g in guards {
                let mut stack = vec![g];
                let mut writes = false;
                while let Some(n) = stack.pop() {
                    if is_function(n.kind()) {
                        return None;
                    }
                    if let Some(target) = binding(n) {
                        if matches!(
                            target.kind(),
                            "subscript"
                                | "subscript_expression"
                                | "index_expression"
                                | "member_expression"
                                | "attribute"
                                | "selector_expression"
                        ) && target.named_child(0).is_some_and(|object| {
                            object.kind() == "identifier"
                                && args.contains(text(object, src))
                                && !reassigned.contains(text(object, src))
                        }) {
                            writes = true;
                        }
                    }
                    stack.extend(n.named_children(&mut n.walk()));
                }
                if writes {
                    spans.push(range(g));
                }
            }
            if spans.is_empty() {
                return None;
            }
            spans.push((lo, hi));
            return Some(spans);
        }
        if let Some(n) = binding(next) {
            if matches!(
                n.kind(),
                "identifier" | "pattern_list" | "expression_list" | "tuple_pattern"
            ) {
                let written = reads(n, src);
                if !written.is_disjoint(&values) {
                    return None;
                }
                if !guards.is_empty() {
                    reassigned.extend(written);
                }
            }
        }
    }
    None
}

pub(super) fn expand(
    d: &Candidate,
    names: &[&str],
    start: usize,
    end: usize,
    allow_tests: bool,
) -> Option<String> {
    let first = d.lines.0 + start;
    let last = d.lines.0 + end - 1;
    d.with_body(|body, src| {
        let block =
            if body.named_child_count() == 1 && body.named_child(0)?.kind() == "statement_list" {
                body.named_child(0)?
            } else {
                body
            };
        let mut spans = vec![(first, last)];
        for stmt in block.named_children(&mut block.walk()) {
            let (lo, hi) = range(stmt);
            if lo < first || hi > last || binding(stmt).is_none() || stmt.descendant_count() > 120 {
                continue;
            }
            let Some(call) = calls(stmt, src, names) else {
                continue;
            };
            if let Some(begin) = prerequisite(stmt, call, src, first) {
                spans[0].0 = spans[0].0.min(begin);
            }
            if let Some(extra) = consumer(stmt, src, names, last) {
                spans.extend(extra);
                break;
            }
        }
        if spans == [(first, last)] || spans.iter().map(|(l, r)| r - l + 1).sum::<usize>() > 48 {
            return None;
        }
        for &span in &spans {
            if !navigation::readable(d, span, allow_tests) {
                return None;
            }
        }
        let code = compact_rows(
            d.lines,
            d.code
                .lines()
                .enumerate()
                .map(|(i, s)| (d.lines.0 + i, s))
                .filter(|(i, _)| *i == d.lines.0 || spans.iter().any(|(l, r)| l <= i && i <= r)),
        );
        (code.len() <= 2400).then_some(code)
    })
}
