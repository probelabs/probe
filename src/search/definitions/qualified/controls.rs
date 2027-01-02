//! Additional control flow needed by a compact method preview.
use super::super::*;
use crate::search::search_output;

pub(super) fn required(d: &Candidate, intent: &Intent) -> Option<Vec<usize>> {
    let mut required = vec![d.lines.0];
    if d.lines.1 - d.lines.0 >= FULL_LINES {
        // A direct lookup needs the same anchors as a primary implementation.
        // These are alternatives, not four-anchor supporting snippets.
        let (node, src) = owner_context::method(d)?;
        required.extend(
            code_anchors(&d.code, d.header_lines, intent, 12, None)
                .into_iter()
                .map(|i| d.lines.0 + i),
        );
        controls(node, src, &mut required);
    }
    Some(required)
}

// Keep the label of a selected branch and the accumulator update at the
// bottom of a selected loop. Neither is necessarily a lexical query hit.
fn controls(node: Node<'_>, src: &str, rows: &mut Vec<usize>) {
    let Some(body) = node.child_by_field_name("body") else {
        return;
    };
    if body.descendant_count() > 8192 {
        return;
    }
    if let Some(tail) = search_output::terminal_call(body) {
        rows.extend(tail);
    }
    let n = rows.len();
    let mut stack = vec![body];
    while let Some(part) = stack.pop() {
        let (lo, hi) = support::range(part);
        if !rows[..n].iter().any(|row| (lo..=hi).contains(row))
            || search_output::is_function(part.kind())
        {
            continue;
        }
        match part.kind() {
            // A handler without the operation that raised the error can
            // make the fallback look unconditional.
            "try_statement" | "try_expression" => {
                if let Some(block) = part.child_by_field_name("body") {
                    let (start, end) = support::range(block);
                    if end - start < 5 && block.byte_range().len() <= 400 {
                        rows.extend(start..=end);
                    }
                }
            }
            "switch_statement" | "switch_expression"
                if hi - lo < 10 && part.byte_range().len() <= 640 =>
            {
                rows.extend(lo..=hi);
            }
            "switch_section"
            | "switch_block_statement_group"
            | "switch_rule"
            | "case_statement" => {
                // In a short arm, an assignment can be followed by a read
                // or a return that actually establishes the outcome.
                if hi - lo < 5 && part.byte_range().len() <= 400 {
                    rows.extend(lo..=hi);
                } else {
                    rows.push(lo);
                }
            }
            "while_statement"
            | "for_statement"
            | "do_statement"
            | "foreach_statement"
            | "enhanced_for_statement"
            | "for_range_loop" => {
                if let Some((first, last)) = accumulator(part, src) {
                    rows.extend(first..=last);
                }
            }
            _ => {}
        }
        // A selected early return can leave the state update on the
        // success path implicit. Keep a short operation on a tested local
        // when it immediately follows that guard in the same block.
        if part.kind() == "if_statement" && search_output::early_exit_guard(part) {
            if let Some(line) = next_operation(part, src) {
                rows.push(line);
            }
        }
        stack.extend(part.named_children(&mut part.walk()));
    }
}

fn next_operation(guard: Node<'_>, src: &str) -> Option<usize> {
    let next = guard.next_named_sibling()?;
    if next.kind() != "expression_statement" || next.start_position().row != next.end_position().row
    {
        return None;
    }
    let call = next.named_child(0)?;
    let receiver = match call.kind() {
        "call_expression" | "invocation_expression" => {
            let target = call.child_by_field_name("function")?;
            target
                .child_by_field_name("argument")
                .or_else(|| target.child_by_field_name("expression"))?
        }
        "method_invocation" => call.child_by_field_name("object")?,
        _ => return None,
    };
    let mut names = HashSet::new();
    search_output::identifiers(
        guard.child_by_field_name("condition")?,
        src.as_bytes(),
        &mut names,
    );
    (receiver.kind() == "identifier" && names.contains(support::text(receiver, src)))
        .then_some(next.start_position().row + 1)
}

fn accumulator(node: Node<'_>, src: &str) -> Option<(usize, usize)> {
    let body = node.child_by_field_name("body")?;
    let last = body
        .named_children(&mut body.walk())
        .filter(|n| !n.is_extra())
        .last()?;
    if last.kind() != "expression_statement"
        || last.end_position().row - last.start_position().row > 3
    {
        return None;
    }
    let expr = last.named_child(0)?;
    if expr.kind() != "assignment_expression" {
        return None;
    }
    let left = expr.child_by_field_name("left")?;
    let right = expr.child_by_field_name("right")?;
    let compound = expr
        .child_by_field_name("operator")
        .is_some_and(|op| support::text(op, src) != "=");
    let mut names = HashSet::new();
    search_output::identifiers(right, src.as_bytes(), &mut names);
    (left.kind() == "identifier" && (compound || names.contains(support::text(left, src))))
        .then(|| support::range(last))
}
