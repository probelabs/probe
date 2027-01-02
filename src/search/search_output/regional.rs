//! A short operation can be anonymous or nested in a module assignment.
//! Recover internal computations when the outline already shows most of
//! the operation, including multiple independent requested identifiers.
use super::*;
use support::{range, text};

pub(super) fn spans(
    q: &supplement::Query,
    src: &OutlineSource,
    shown: &HashSet<usize>,
) -> Vec<(usize, usize)> {
    if q.names.len() > 5 {
        return vec![];
    }
    let root = src.tree.as_ref().unwrap().root_node();
    let mut cursor = root.walk();
    for node in root.named_children(&mut cursor) {
        let (a, b) = range(node);
        if b <= a + 5
            || b - a > 100
            || node.byte_range().len() > FULL_BYTES
            || !shown.contains(&a)
            || !isolated(node, src.text)
        {
            continue;
        }
        let target = support::unwrap_declaration(node);
        let func = if is_function(target.kind()) {
            target
        } else {
            let Some(value) = target
                .child_by_field_name("value")
                .or_else(|| target.child_by_field_name("right"))
            else {
                continue;
            };
            if !is_function(value.kind()) {
                continue;
            }
            value
        };
        let Some(body) = func.child_by_field_name("body") else {
            continue;
        };
        let mut words = HashSet::new();
        let mut todo = vec![node];
        let mut decision = false;
        let mut walk = node.walk();
        while let Some(n) = todo.pop() {
            if n != func && is_function(n.kind()) && n.child_by_field_name("name").is_some() {
                continue;
            }
            let visible = shown.contains(&(n.start_position().row + 1));
            if visible && n.kind().ends_with("identifier") && q.names.contains(text(n, src.text)) {
                words.insert(text(n, src.text));
            }
            if !visible
                && n.start_byte() >= body.start_byte()
                && (is_guard(n.kind())
                    || matches!(
                        n.kind(),
                        "return_statement"
                            | "return_expression"
                            | "assignment"
                            | "variable_declarator"
                            | "let_declaration"
                            | "assignment_statement"
                    ))
            {
                decision = true;
            }
            todo.extend(n.named_children(&mut walk));
        }
        if words.len() < 2 || !decision {
            continue;
        }
        let missing = (a..=b)
            .filter(|i| !shown.contains(i) && !src.lines[i - 1].trim().is_empty())
            .count();
        if missing <= 24 && missing < (a..=b).filter(|i| shown.contains(i)).count() {
            return vec![(a, b)];
        }
    }
    Vec::new()
}
