//! Python subscription dispatch depends on the expression's role as a target.
use crate::search::support;
use tree_sitter::Node;

// Check the whole body, including bindings outside the visible excerpt. A
// bare self in a binding pattern might replace the receiver. Assignments to
// self.attr and self[key] only use it as the base of a lookup.
pub(super) fn stable_receiver(body: Node, src: &str) -> bool {
    // Work is per subscription. Avoid repeatedly walking large methods.
    if body.descendant_count() > 2048 {
        return false;
    }
    let mut stack = vec![body];
    let mut cursor = body.walk();
    while let Some(n) = stack.pop() {
        if n.kind() == "identifier" && support::text(n, src) == "self" {
            let Some(parent) = n.parent() else {
                return false;
            };
            let binding = match parent.kind() {
                "assignment" | "augmented_assignment" | "for_statement" | "for_in_clause" => {
                    parent.child_by_field_name("left") == Some(n)
                }
                "named_expression" | "function_definition" | "class_definition" => {
                    parent.child_by_field_name("name") == Some(n)
                }
                "pattern_list" | "tuple_pattern" | "list_pattern" | "list_splat_pattern"
                | "splat_pattern" | "as_pattern_target" | "as_pattern" | "dotted_name"
                | "aliased_import" | "delete_statement" => true,
                _ => false,
            };
            if binding {
                return false;
            }
        }
        stack.extend(n.named_children(&mut cursor));
    }
    true
}

fn instance_access(
    n: Node,
    src: &str,
    stable: &mut std::collections::BTreeMap<usize, bool>,
) -> bool {
    if n.kind() != "subscript"
        || n.start_position().row != n.end_position().row
        || !n
            .child_by_field_name("value")
            .is_some_and(|base| base.kind() == "identifier" && support::text(base, src) == "self")
    {
        return false;
    }
    let mut child = n;
    for parent in std::iter::successors(n.parent(), |p| p.parent()).take(32) {
        match parent.kind() {
            "function_definition" => {
                return !parent.has_error()
                    && parent.child_by_field_name("body") == Some(child)
                    && parent.parent().is_some_and(|p| p.kind() == "block")
                    && support::receiver_binding(parent, src)
                        .is_some_and(|id| support::text(id, src) == "self")
                    && *stable
                        .entry(child.start_byte())
                        .or_insert_with(|| stable_receiver(child, src));
            }
            "class_definition"
            | "lambda"
            | "type"
            | "list_comprehension"
            | "dictionary_comprehension"
            | "set_comprehension"
            | "generator_expression" => {
                return false;
            }
            _ => child = parent,
        }
    }
    false
}

pub(super) fn methods(
    n: Node,
    src: &str,
    stable: &mut std::collections::BTreeMap<usize, bool>,
) -> &'static [&'static str] {
    if !instance_access(n, src, stable) {
        return &[];
    }
    // Unpacking and parentheses preserve the target. In self[k].x = v or
    // self[k][j] = v the outer expression is assigned, so self[k] is a read.
    let mut target = n;
    while let Some(parent) = target.parent() {
        match parent.kind() {
            "parenthesized_expression"
            | "expression_list"
            | "tuple"
            | "list"
            | "pattern_list"
            | "tuple_pattern"
            | "list_pattern"
            | "list_splat_pattern" => target = parent,
            "assignment" | "augmented_assignment" | "for_statement"
                if parent.child_by_field_name("left") == Some(target) =>
            {
                return match parent.kind() {
                    "augmented_assignment" => &["__getitem__", "__setitem__"],
                    "assignment" if parent.child_by_field_name("right").is_none() => &[],
                    _ => &["__setitem__"],
                };
            }
            "delete_statement" => return &["__delitem__"],
            "as_pattern_target" => return &[],
            _ => return &["__getitem__"],
        }
    }
    &[]
}
