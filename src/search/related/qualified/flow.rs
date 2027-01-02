//! Select a call whose assigned result immediately feeds a return or guard.
//! Binding the receiver and choosing a source file remain the resolver's job.
use super::*;

/// Restrict the path to a single assignment and the next statement in its
/// block. Never cross a later write, intervening branch or callback body.
pub(in crate::search) fn consumed(call: Node, src: &str, rows: Option<&HashSet<usize>>) -> bool {
    let visible = |n: Node| rows.is_none_or(|r| r.contains(&n.start_position().row));
    let mut value = call;
    while let Some(p) = value.parent().filter(|n| {
        matches!(
            n.kind(),
            "parenthesized_expression" | "await_expression" | "try_expression" | "expression_list"
        ) && n.named_child_count() == 1
    }) {
        value = p;
    }
    let Some(binding) = value.parent() else {
        return false;
    };
    let (lhs, rhs) = match binding.kind() {
        "variable_declarator" | "var_spec" => ("name", "value"),
        "let_declaration" => ("pattern", "value"),
        "assignment"
        | "assignment_expression"
        | "assignment_statement"
        | "short_var_declaration" => ("left", "right"),
        _ => return false,
    };
    let Some(pattern) = binding.child_by_field_name(lhs) else {
        return false;
    };
    if binding.child_by_field_name(rhs) != Some(value)
        || binding.has_error()
        || !visible(call)
        || !visible(pattern)
    {
        return false;
    }
    let mut names = HashSet::new();
    match pattern.kind() {
        "identifier" => {
            names.insert(text(pattern, src));
        }
        "tuple_pattern" | "array_pattern" | "expression_list" | "pattern_list" => {
            for id in pattern.named_children(&mut pattern.walk()) {
                if id.kind() == "identifier" && visible(id) {
                    names.insert(text(id, src));
                }
            }
        }
        _ => return false,
    }
    names.remove("_");
    if names.is_empty() {
        return false;
    }
    let mut stmt = binding;
    while let Some(p) = stmt.parent().filter(|n| {
        matches!(
            n.kind(),
            "expression_statement"
                | "lexical_declaration"
                | "variable_declaration"
                | "local_variable_declaration"
                | "var_declaration"
        )
    }) {
        if stmt.next_named_sibling().is_some() {
            return false;
        }
        stmt = p;
    }
    let Some(parent) = stmt.parent() else {
        return false;
    };
    let Some(next) = stmt.next_named_sibling() else {
        return false;
    };
    if next.has_error() || !visible(next) {
        return false;
    }
    let expr = if next.kind() == "expression_statement" {
        next.named_child(0).unwrap_or(next)
    } else {
        next
    };
    let used = if parent.child_by_field_name("initializer") == Some(stmt)
        && parent.child_by_field_name("condition") == Some(next)
    {
        next
    } else if matches!(expr.kind(), "return_statement" | "return_expression") {
        expr
    } else if let Some(condition) = expr.child_by_field_name("condition") {
        if let Some(init) = expr.child_by_field_name("initializer") {
            // A new declaration may hide the previous value. Inspect only
            // the initializer's RHS for data from the previous assignment.
            let Some(rhs) = init
                .child_by_field_name("right")
                .or_else(|| init.child_by_field_name("value"))
            else {
                return false;
            };
            rhs
        } else {
            condition
        }
    } else if parent.kind() == "block"
        && parent.parent().is_some_and(|p| p.kind() == "function_item")
        && next.next_named_sibling().is_none()
        && !text(next, src).trim_end().ends_with(';')
    {
        expr
    } else {
        return false;
    };
    // Visit expression operands only. Declarations, nested functions and
    // patterns can reuse the same spelling in an unrelated binding.
    let mut stack = vec![used];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "identifier" | "shorthand_property_identifier"
                if visible(node) && names.contains(text(node, src)) =>
            {
                return true
            }
            "let_condition" | "match_expression" | "field_expression" => {
                stack.extend(node.child_by_field_name("value"))
            }
            "member_expression" | "field_access" => {
                stack.extend(node.child_by_field_name("object"))
            }
            "selector_expression" => stack.extend(node.child_by_field_name("operand")),
            "method_invocation" => {
                stack.extend(node.child_by_field_name("object"));
                stack.extend(node.child_by_field_name("arguments"));
            }
            "return_statement"
            | "return_expression"
            | "argument_list"
            | "arguments"
            | "expression_list"
            | "call_expression"
            | "call"
            | "binary_expression"
            | "boolean_operator"
            | "binary_operator"
            | "comparison_operator"
            | "unary_expression"
            | "unary_operator"
            | "not_operator"
            | "parenthesized_expression"
            | "ternary_expression"
            | "conditional_expression"
            | "index_expression"
            | "subscript_expression"
            | "subscript"
            | "await_expression"
            | "try_expression"
            | "tuple_expression"
            | "array_expression"
            | "array"
            | "object"
            | "pair"
            | "as_expression"
            | "cast_expression" => stack.extend(node.named_children(&mut node.walk())),
            _ => {}
        }
    }
    false
}
#[cfg(test)]
mod tests {
    use super::*;

    fn used(src: &str, lang: tree_sitter::Language, visible: Option<&[usize]>) -> bool {
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&lang).unwrap();
        let tree = parser.parse(src, None).unwrap();
        assert!(!tree.root_node().has_error(), "{src}");
        let rows = visible.map(|v| v.iter().copied().collect());
        let mut stack = vec![tree.root_node()];
        while let Some(n) = stack.pop() {
            if matches!(n.kind(), "call_expression" | "method_invocation")
                && text(n, src).contains("read(")
            {
                return consumed(n, src, rows.as_ref());
            }
            stack.extend(n.named_children(&mut n.walk()));
        }
        panic!("Missing call in {src}")
    }

    #[test]
    fn result_must_reach_visible_return_or_condition() {
        for (src, lang) in [
            (
                "function run(x){\n const [p,q]=m.read(x);\n return q ? p : 0;\n}",
                tree_sitter_javascript::LANGUAGE,
            ),
            (
                "function run(x:number){\n const [p,q]=m.read(x);\n return q ? p : 0;\n}",
                tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
            ),
            (
                "fn run(x:i32) -> i32 {\n let score=m::read(x);\n score.max(0)\n}",
                tree_sitter_rust::LANGUAGE,
            ),
            (
                "func run(x int) int {\n p,q := m.read(x)\n if !q {return 0}\n return p\n}",
                tree_sitter_go::LANGUAGE,
            ),
            (
                "class C { int run(int x) {\n int y=M.read(x);\n return cap(y);\n}}",
                tree_sitter_java::LANGUAGE,
            ),
        ] {
            assert!(used(src, lang.into(), Some(&[1, 2])), "{src}");
            assert!(!used(src, lang.into(), Some(&[1])), "{src}");
            assert!(!used(src, lang.into(), Some(&[2])), "{src}");
        }
    }

    #[test]
    fn operands_exclude_fields_callbacks_rebindings_and_match_patterns() {
        for (src, lang) in [
            (
                "function run(x){const n=m.read(x);return x.n}",
                tree_sitter_javascript::LANGUAGE,
            ),
            (
                "function run(x){const n=m.read(x);return a.map(n=>n)}",
                tree_sitter_javascript::LANGUAGE,
            ),
            (
                "function run(x){let n=m.read(x);n=42;return n}",
                tree_sitter_javascript::LANGUAGE,
            ),
            (
                "fn run(x:i32) -> i32 {let y=m::read(x);match x { y => y }}",
                tree_sitter_rust::LANGUAGE,
            ),
            (
                "func run(x int) int {n:=m.read(x);if n:=0;n==1{return 1};return 2}",
                tree_sitter_go::LANGUAGE,
            ),
            (
                "class C { int run(int x) {int n=M.read(x);return n();}}",
                tree_sitter_java::LANGUAGE,
            ),
        ] {
            assert!(!used(src, lang.into(), None), "{src}");
        }
    }
}
