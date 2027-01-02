//! A module can choose an implementation or compute a policy once at load time.
//! Preserve the guard and both alternatives as one binding.
use super::{support, term_mask, Node};

pub(super) fn unparenthesize(mut node: Node<'_>) -> Option<Node<'_>> {
    while node.kind() == "parenthesized_expression" && node.named_child_count() == 1 {
        node = node.named_child(0)?;
    }
    Some(node)
}

fn callable(node: Node<'_>) -> bool {
    matches!(node.kind(), "arrow_function" | "function_expression")
}

// A module-level initializer can immediately invoke a factory to capture
// local state. Keep the declaration, including that state, as one bounded
// search result. The initializer's calls are not calls made by its result.
pub(super) fn returned_closure<'a>(
    node: Node<'a>,
    src: &str,
    terms: &[String],
) -> Option<(Node<'a>, Node<'a>)> {
    let call = unparenthesize(node.child_by_field_name("value")?)?;
    if call.kind() != "call_expression"
        || call.child_by_field_name("arguments")?.named_child_count() != 0
    {
        return None;
    }
    let factory = unparenthesize(call.child_by_field_name("function")?)?;
    if !callable(factory)
        || factory.child_by_field_name("name").is_some()
        || factory.child(0)?.kind() == "async"
        || factory
            .child_by_field_name("parameters")?
            .named_child_count()
            != 0
    {
        return None;
    }
    let name = node.child_by_field_name("name")?;
    let outer = super::wrapper(node);
    if name.kind() != "identifier"
        || outer.parent()?.kind() != "program"
        || outer.has_error()
        || outer.end_position().row - outer.start_position().row >= super::FULL_LINES
        || outer.byte_range().len() > super::FULL_BYTES
        || term_mask(support::text(name, src), terms) == 0
    {
        return None;
    }
    // A mutable module export may be reassigned. Only admit an isolated
    // declaration in that case, even if a second spelling is just a read.
    match node.parent()?.child(0)?.kind() {
        "const" => (),
        "var"
            if outer.kind() == "export_statement"
                && src.matches(support::text(name, src)).nth(1).is_none() =>
        {
            ()
        }
        _ => return None,
    }

    let body = factory.child_by_field_name("body")?;
    let value = if body.kind() == "statement_block" {
        // Only local initializers followed by one unconditional return.
        // Descending into a callback here would attribute its returns to
        // the outer function.
        let mut cursor = body.walk();
        let mut statements = body
            .named_children(&mut cursor)
            .filter(|n| n.kind() != "comment");
        let last = statements
            .find(|n| !matches!(n.kind(), "lexical_declaration" | "variable_declaration"))?;
        if last.kind() != "return_statement"
            || last.named_child_count() != 1
            || statements.next().is_some()
        {
            return None;
        }
        last.named_child(0)?
    } else {
        body
    };
    let closure = unparenthesize(value)?;
    (callable(closure) && closure.child_by_field_name("name").is_none()).then_some((name, outer))
}

// A module can select an implementation whose name is local to the
// function body. Keep this as evidence only, just like a property key.
// Never promote an arbitrary callback or the condition of a ternary.
pub(super) fn named_branch<'a>(
    node: Node<'a>,
    src: &str,
    names: &[&str],
) -> Option<(Node<'a>, Node<'a>)> {
    if names.is_empty() || node.kind() != "function_expression" {
        return None;
    }
    let name = node.child_by_field_name("name")?;
    if !names.contains(&support::text(name, src)) || super::function_name(node).is_some() {
        return None;
    }
    let mut value = node;
    let mut ternary = false;
    let mut conditional = false;
    // Walk only value-producing operands. Stop before the binding so that
    // a conditional assignment inside an expression cannot qualify.
    loop {
        let parent = value.parent()?;
        match parent.kind() {
            "parenthesized_expression" => (),
            "ternary_expression"
                if parent.child_by_field_name("consequence") == Some(value)
                    || parent.child_by_field_name("alternative") == Some(value) =>
            {
                ternary = true;
                conditional = true;
            }
            "binary_expression"
                if parent.child_by_field_name("right") == Some(value)
                    && matches!(
                        parent.child_by_field_name("operator")?.kind(),
                        "&&" | "||" | "??"
                    ) =>
            {
                conditional = true
            }
            _ => break,
        }
        value = parent;
    }
    if !conditional {
        return None;
    }
    let binding = value.parent()?;
    let mut outer = match binding.kind() {
        "variable_declarator" if binding.child_by_field_name("value") == Some(value) => {
            let decl = binding.parent()?;
            if !matches!(decl.kind(), "lexical_declaration" | "variable_declaration")
                || decl.named_child_count() != 1
            {
                return None;
            }
            decl
        }
        "assignment_expression"
            if binding.child_by_field_name("right") == Some(value)
                && binding.parent()?.kind() == "expression_statement" =>
        {
            binding.parent()?
        }
        "export_statement" => binding,
        _ => return None,
    };
    if outer.parent()?.kind() == "export_statement" {
        outer = outer.parent()?;
    }
    if outer.parent()?.kind() != "program" || outer.has_error() {
        return None;
    }
    // Keep a short-circuit guard even across newlines. A ternary can contain
    // another implementation, including on the same line as the requested one.
    Some((name, if ternary { node } else { outer }))
}

/// Recognize small, immutable, top-level JavaScript and TypeScript decisions.
/// Returning the declaration as a whole also keeps the export and type annotation.
pub(super) fn decision<'a>(
    node: Node<'a>,
    source: &str,
    terms: &[String],
) -> Option<(Node<'a>, Node<'a>)> {
    if node.kind() != "variable_declarator" {
        return None;
    }
    let decl = node.parent()?;
    if decl.kind() != "lexical_declaration"
        || decl.child(0)?.kind() != "const"
        || decl.named_child_count() != 1
    {
        return None;
    }
    let scope = decl.parent()?;
    let outer = match scope.kind() {
        "program" => decl,
        "export_statement" if scope.parent()?.kind() == "program" => scope,
        _ => return None,
    };
    let name = node.child_by_field_name("name")?;
    if name.kind() != "identifier"
        || outer.end_byte() - outer.start_byte() > 1024
        || outer.end_position().row - outer.start_position().row >= 12
        || outer.has_error()
    {
        return None;
    }

    let value = unparenthesize(node.child_by_field_name("value")?)?;
    let chooses_function = match value.kind() {
        "ternary_expression" => {
            let yes = callable(unparenthesize(value.child_by_field_name("consequence")?)?);
            let no = callable(unparenthesize(value.child_by_field_name("alternative")?)?);
            if yes != no {
                return None;
            }
            yes
        }
        "binary_expression"
            if matches!(
                value.child_by_field_name("operator")?.kind(),
                ">" | "<" | ">=" | "<=" | "===" | "!==" | "==" | "!=" | "&&" | "||" | "??"
            ) =>
        {
            false
        }
        _ => return None,
    };

    let named = term_mask(support::text(name, source), terms);
    if named == 0 {
        return None;
    }
    if chooses_function && named.count_ones() >= 2 {
        return Some((name, outer));
    }
    // Calculated values are common. Require a second, independent query term
    // in executable code, never just a comment, literal or type annotation.
    let mut stack = vec![value];
    let mut cursor = value.walk();
    while let Some(part) = stack.pop() {
        match part.kind() {
            "identifier" | "property_identifier" => {
                if term_mask(support::text(part, source), terms) & !named != 0 {
                    return Some((name, outer));
                }
            }
            "type_annotation" | "type_arguments" | "type_parameters" => (),
            _ => stack.extend(part.named_children(&mut cursor)),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::language::get_or_parse_tree_pooled;

    fn branch(code: &str, ext: &str) -> Option<String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("option.{ext}"));
        let tree = get_or_parse_tree_pooled(&path.to_string_lossy(), code, ext).unwrap();
        let mut cursor = tree.walk();
        let mut stack = vec![tree.root_node()];
        while let Some(node) = stack.pop() {
            if let Some((name, outer)) = named_branch(node, code, &["readChunk"]) {
                assert_eq!(support::text(name, code), "readChunk");
                return Some(support::text(outer, code).into());
            }
            stack.extend(node.named_children(&mut cursor));
        }
        None
    }

    #[test]
    fn conditional_function_preserves_its_guard_but_not_a_sibling_body() {
        for ext in ["js", "ts"] {
            for code in [
                "export default enabled && function readChunk() { return 1; };",
                "module.exports = native || (function readChunk() { return 2; });",
                "const read = native ?? function readChunk() { return 3; };",
            ] {
                assert_eq!(branch(code, ext).as_deref(), Some(code), "{code}");
            }
            let code="var read = fast\n ? function readChunk() { return 4; }\n : function other() { return 5; };";
            assert_eq!(
                branch(code, ext).as_deref(),
                Some("function readChunk() { return 4; }")
            );
        }
    }

    #[test]
    fn conditional_function_uses_syntax_across_line_breaks() {
        let guarded = "const read = native ||\n  function readChunk() { return 1; };";
        assert_eq!(branch(guarded, "js").as_deref(), Some(guarded));
        let alternatives = "const read = ok ? function readChunk() {} : function other() {};";
        assert_eq!(
            branch(alternatives, "js").as_deref(),
            Some("function readChunk() {}")
        );
    }

    #[test]
    fn conditional_function_rejects_lookalikes_and_nested_callbacks() {
        for code in [
            "const f = ok && function readChunks() {};",
            "const read = function readChunk() {};",
            "use(ok && function readChunk() {});",
            "function outer() { return ok && function readChunk() {}; }",
            "const f = (function readChunk() {}) ? one : two;",
            "const f = (function readChunk() {}) && other;",
            "const f = n + function readChunk() {};",
            "a && (f = native || function readChunk() {});",
            "const f = ok && function readChunk() {",
        ] {
            assert_eq!(branch(code, "js"), None, "{code}");
        }
    }

    fn recognizes(code: &str) -> bool {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("policy.ts");
        let tree = get_or_parse_tree_pooled(&path.to_string_lossy(), code, "ts").unwrap();
        let terms = ["shipping", "rate", "priority"].map(super::super::term);
        let mut cursor = tree.walk();
        let mut stack = vec![tree.root_node()];
        while let Some(node) = stack.pop() {
            if decision(node, code, &terms).is_some() {
                return true;
            }
            stack.extend(node.named_children(&mut cursor));
        }
        false
    }

    #[test]
    fn accepts_guarded_choices_and_corroborated_values() {
        for code in [
            "const shippingRate = (flag ? (x => 2) : (x => 7));",
            "export const rate = priority ? 2 : 7;",
            "const rate = account.priority >= 4;",
            "const rate = priority ?? 0;",
        ] {
            assert!(recognizes(code), "{code}");
        }
    }

    #[test]
    fn excludes_ambiguous_or_weak_bindings() {
        for code in [
            "let shippingRate = priority ? x => 2 : x => 7;",
            "function local() { const shippingRate = priority ? 2 : 7; }",
            "const { shippingRate } = priority ? a : b;",
            "const rate = priority > 4, other = 2;",
            "const shippingRate = priority ? x => 2 : 7;",
            "const shippingRate = priority => 2;",
            "const shippingRate = priority + 2;",
            "const shippingRate = mode === 'priority';",
            "const shippingRate = mode /* priority */ > 2;",
            "const value = priority ? shippingRate : 1;",
        ] {
            assert!(!recognizes(code), "{code}");
        }
    }
}
