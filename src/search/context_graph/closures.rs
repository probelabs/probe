//! A returned object's zero-argument getter may expose a local binding
//! whose initialization and updates are entirely outside the getter.
use crate::search::support::text;
use std::ops::Range;
use tree_sitter::Node;

pub(super) fn captured(assignment: Node, src: &str) -> Option<Range<usize>> {
    let lhs = assignment.child_by_field_name("left")?;
    let rhs = assignment.child_by_field_name("right")?;
    let object = lhs.child_by_field_name("object")?;
    if lhs.kind() != "member_expression"
        || object.kind() != "identifier"
        || rhs.kind() != "arrow_function"
        || rhs.child_by_field_name("parameters")?.named_child_count() != 0
        || assignment.child(1)?.kind() != "="
    {
        return None;
    }
    let variable = rhs.child_by_field_name("body")?;
    let block = assignment.parent()?.parent()?;
    let factory = block.parent()?;
    if variable.kind() != "identifier"
        || block.kind() != "statement_block"
        || !matches!(
            factory.kind(),
            "arrow_function" | "function_expression" | "function_declaration"
        )
        || factory.end_position().row - factory.start_position().row >= 64
        || factory.byte_range().len() > 3200
        || factory.has_error()
    {
        return None;
    }
    let last = block.named_child(block.named_child_count().checked_sub(1)?)?;
    if last.kind() != "return_statement" || text(last.named_child(0)?, src) != text(object, src) {
        return None;
    }
    if assignment.parent()?.kind() != "expression_statement" {
        return None;
    }
    let mut stable = false;
    let mut found = false;
    for item in block.named_children(&mut block.walk()) {
        if item.start_byte() >= assignment.start_byte() {
            break;
        }
        if item.kind() != "lexical_declaration" {
            continue;
        }
        for d in item.named_children(&mut item.walk()) {
            if item.child(0)?.kind() == "const"
                && d.child_by_field_name("name")
                    .is_some_and(|n| text(n, src) == text(object, src))
            {
                stable = true;
            }
            if d.child_by_field_name("name")
                .is_some_and(|n| text(n, src) == text(variable, src))
                && d.child_by_field_name("value").is_some()
            {
                found = true;
            }
        }
    }
    if !found || !stable {
        return None;
    }
    let mut unit = factory;
    while let Some(p) = unit.parent().filter(|p| {
        matches!(
            p.kind(),
            "assignment_expression"
                | "variable_declarator"
                | "expression_statement"
                | "lexical_declaration"
                | "export_statement"
        )
    }) {
        if p.kind() == "lexical_declaration" && p.named_child_count() != 1 {
            return None;
        }
        unit = p;
    }
    (unit.parent()?.kind() == "program"
        && unit.start_position().column == 0
        && matches!(
            src[unit.end_byte()..]
                .lines()
                .next()
                .unwrap_or_default()
                .trim(),
            "" | ";"
        ))
    .then(|| unit.start_position().row..unit.end_position().row + 1)
}
