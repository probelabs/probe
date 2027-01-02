//! Recover a qualified method when macros disrupt the enclosing C++ header.

use crate::language::test_detection::test_name;
use probe_code::models::CodeBlock;
use tree_sitter::{Node, Parser, Point};

/// A template parameter list belongs to its definition. Do not promote
/// declarations of classes, aliases, or a function without a body.
pub(super) fn template_function(mut node: Node<'_>) -> Option<Node<'_>> {
    if node.kind() != "template_declaration" {
        return None;
    }
    // A member template can have one head for the enclosing type and
    // another for the member. Follow only adjacent template wrappers.
    while node.kind() == "template_declaration" {
        node = node.named_child(node.named_child_count().checked_sub(1)?)?;
    }
    (node.kind() == "function_definition" && node.child_by_field_name("body").is_some())
        .then_some(node)
}

pub(super) fn template_test(function: Node<'_>, source: &[u8]) -> bool {
    // Pointer and reference return types wrap the function declarator.
    // Do not examine parameters or the body for a test-like identifier.
    super::cpp::declarator_name(function)
        .is_some_and(|name| name.utf8_text(source).is_ok_and(|s| filtered(s, false)))
}

fn filtered(name: &str, allow_tests: bool) -> bool {
    !allow_tests && name.split("::").any(|part| test_name(part.trim()))
}

/// An unexpanded modifier between the return type and the qualified name
/// can appear as a stray identifier or a scope with a missing separator.
/// Accept a single such error and require a complete qualified name.
pub(crate) fn method_name(function: Node<'_>) -> Option<Node<'_>> {
    let declarator = function.child_by_field_name("declarator")?;
    let mut name = declarator.child_by_field_name("declarator")?;
    if declarator.kind() != "function_declarator" || name.kind() != "qualified_identifier" {
        return None;
    }
    if function.has_error() && !declarator.has_error() {
        let modifier = declarator.prev_named_sibling()?;
        if !modifier.is_error()
            || modifier.named_child_count() != 1
            || modifier.named_child(0)?.kind() != "identifier"
            || modifier.named_child(0)?.byte_range() != modifier.byte_range()
            || modifier.prev_named_sibling()? != function.child_by_field_name("type")?
            || function
                .children(&mut function.walk())
                .any(|n| n.has_error() && n != modifier)
        {
            return None;
        }
    } else if function.has_error() {
        let missing = name.child(1)?;
        if !missing.is_missing() || missing.kind() != "::" {
            return None;
        }
        for (parent, expected) in [(function, declarator), (declarator, name), (name, missing)] {
            let mut cursor = parent.walk();
            if parent
                .children(&mut cursor)
                .any(|n| n.has_error() && n != expected)
            {
                return None;
            }
        }
        name = name.child_by_field_name("name")?;
    }
    (name.kind() == "qualified_identifier" && name.child_by_field_name("scope").is_some())
        .then_some(name)
}

fn disabled_at(node: Node<'_>, content: &str, offset: usize) -> bool {
    super::tree_cache::inactive_branch(node, content)
        && node
            .child_by_field_name("alternative")
            .is_none_or(|alt| offset < alt.start_byte())
}

/// A macro can make the enclosing namespace look like a C function. Only
/// override the file grammar for a real template at the requested point.
pub(super) fn template_at(root: Node<'_>, content: &str, line: usize) -> Option<()> {
    let row = line.checked_sub(1)?;
    let text = content.lines().nth(row)?;
    let p = Point::new(row, text.len() - text.trim_start().len());
    let leaf = root.named_descendant_for_point_range(p, p)?;
    let mut found = false;
    for node in std::iter::successors(Some(leaf), |n| n.parent()) {
        if disabled_at(node, content, leaf.start_byte()) {
            return None;
        }
        if let Some(function) = template_function(node) {
            let body = function.child_by_field_name("body")?;
            if body.kind() != "compound_statement"
                || body.has_error()
                || node.child_by_field_name("parameters")?.has_error()
                || function.child_by_field_name("declarator")?.has_error()
            {
                return None;
            }
            found = true;
        }
    }
    found.then_some(())
}

pub(super) fn recover(
    root: Node<'_>,
    content: &str,
    line: usize,
    allow_tests: bool,
) -> Option<CodeBlock> {
    let cpp: tree_sitter::Language = tree_sitter_cpp::LANGUAGE.into();
    if !root.has_error() || *root.language() != cpp {
        return None;
    }
    // Start at the requested token, including when the target is in an
    // inactive branch nested inside a method. A signature can also share
    // its line with the entire body.
    let row = line.checked_sub(1)?;
    let text = content.lines().nth(row)?;
    let p = Point::new(row, text.len() - text.trim_start().len());
    let leaf = root.named_descendant_for_point_range(p, p)?;
    let mut body = None;
    for node in std::iter::successors(Some(leaf), |n| n.parent()) {
        if disabled_at(node, content, leaf.start_byte()) {
            return None;
        }
        if node.kind() == "compound_statement" && !node.has_error() {
            body = Some(node);
        } else if node.kind() == "function_definition" && body.is_none() {
            body = node
                .child_by_field_name("body")
                .filter(|b| b.kind() == "compound_statement" && !b.has_error());
        } else if body.is_none() && node.parent().is_some_and(|p| p.is_error()) {
            // An unexpanded namespace can leave the return type, modifier,
            // qualified call and body as adjacent siblings in one ERROR.
            // Never walk past a second body or accept a different method.
            body = std::iter::successors(node.next_named_sibling(), |n| n.next_named_sibling())
                .take(3)
                .find(|n| n.kind() == "compound_statement")
                .filter(|b| !b.has_error());
        }
    }
    let body = body?;
    let parent = body.parent()?;
    let anchor = if parent.kind() == "function_definition" {
        parent
    } else if parent.is_error() {
        body.prev_named_sibling()
            .filter(|n| n.kind() == "call_expression")
            .unwrap_or(body)
    } else {
        body
    };
    let start = anchor.start_position();
    if row < start.row || row > body.end_position().row {
        return None;
    }
    let offset = anchor.start_byte().checked_sub(start.column)?;
    let brace = body.start_byte().checked_sub(offset)?;
    // Do not label part of a split declaration as a whole method.
    if let Some(previous) = content[..offset].lines().next_back() {
        let previous = previous.trim();
        if !previous.is_empty()
            && !previous.starts_with("//")
            && !previous.starts_with('#')
            && !previous.ends_with([';', '{', '}', ':'])
            && !previous.ends_with("*/")
        {
            return None;
        }
    }
    let source = content.get(offset..body.end_byte())?;
    if source.len() > 64 * 1024 || !source.get(..brace)?.lines().next()?.contains("::") {
        return None;
    }

    // Reparse only the signature through the original closing brace.
    // Require an explicit return type to avoid clipping a split signature.
    let mut parser = Parser::new();
    parser.set_language(&cpp).ok()?;
    let tree = parser.parse(source, None)?;
    let unit = tree.root_node();
    let function = unit.named_child(0)?;
    if unit.named_child_count() != 1
        || function.kind() != "function_definition"
        || function.child_by_field_name("type").is_none()
        || function.child_by_field_name("body")?.byte_range() != (brace..source.len())
    {
        return None;
    }
    let name = method_name(function)?.utf8_text(source.as_bytes()).ok()?;
    if filtered(name, allow_tests) {
        return None;
    }
    Some(CodeBlock {
        start_row: start.row,
        end_row: body.end_position().row,
        start_byte: offset + function.start_byte(),
        end_byte: body.end_byte(),
        node_type: function.kind().to_owned(),
        parent_node_type: None,
        parent_start_row: None,
        parent_end_row: None,
        parent_context: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(src: &str) -> tree_sitter::Tree {
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_cpp::LANGUAGE.into())
            .unwrap();
        parser.parse(src, None).unwrap()
    }

    #[test]
    fn signature_and_nested_statement_share_exact_method_bounds() {
        let method =
            "bool API Queue::poll() {\n  if (ready) {\n    return true;\n  }\n  return false;\n}";
        let src = format!("// π\r\n  {method}\nvoid other();\n");
        let tree = parse(&src);
        for line in [2, 4, 7] {
            let block = recover(tree.root_node(), &src, line, false).unwrap();
            assert_eq!((block.start_row, block.end_row), (1, 6));
            assert_eq!(&src[block.start_byte..block.end_byte], method);
        }
        for line in [0, 1, 8, usize::MAX] {
            assert!(recover(tree.root_node(), &src, line, false).is_none());
        }
    }

    #[test]
    fn rejects_incomplete_methods_and_unqualified_names() {
        for src in [
            "bool API Queue::poll() {\n  return true;\n",
            "bool API Queue::poll() {\n  return +;\n}",
            "bool API\nQueue::poll() {\n  return true;\n}",
            "inline\nbool API Queue::poll() {\n  return true;\n}",
            "template <class T>\nbool API Queue::poll() {\n  return +;\n}",
            "bool API poll() {\n  return Queue::ready;\n}",
            "if (Queue::ready()) {\n  return true;\n}",
        ] {
            let tree = parse(src);
            assert!(recover(tree.root_node(), src, 2, true).is_none(), "{src}");
        }
    }

    #[test]
    fn a_whole_template_can_be_recovered_without_clipping_the_head() {
        let src = "template <class T>\nbool API Queue::poll() {\n  return true;\n}";
        let tree = parse(src);
        for line in [1, 2, 3] {
            assert!(template_at(tree.root_node(), src, line).is_some());
        }
        let disabled = format!("#if 0\n{src}\n#endif");
        assert!(template_at(parse(&disabled).root_node(), &disabled, 2).is_none());
    }

    #[test]
    fn method_recovery_skips_disabled_branches_but_keeps_the_else() {
        let src = "#if 0\nbool API Queue::poll() {\n  return false;\n}\n#else\nbool API Queue::poll() {\n  return true;\n}\n#endif\n";
        let tree = parse(src);
        for line in [2, 3] {
            assert!(recover(tree.root_node(), src, line, false).is_none());
        }
        for line in [6, 7] {
            let method = recover(tree.root_node(), src, line, false).unwrap();
            assert_eq!((method.start_row, method.end_row), (5, 7));
        }
    }

    #[test]
    fn single_line_signatures_and_disabled_inner_rows() {
        let single = "bool API Queue::poll() { return ready; }";
        let block = recover(parse(single).root_node(), single, 1, false).unwrap();
        assert_eq!((block.start_row, block.end_row), (0, 0));
        let body =
            "bool API Queue::poll() {\n#if 0\n  return false;\n#else\n  return true;\n#endif\n}";
        let tree = parse(body);
        assert!(recover(tree.root_node(), body, 3, false).is_none());
        assert!(recover(tree.root_node(), body, 5, false).is_some());
    }

    #[test]
    fn multiline_parameters_share_the_verified_body() {
        let method = "void API Queue::push(Item &&item,\n    Policy policy) {\n  if (ready) {\n    submit(item, policy);\n  }\n}";
        let src = format!("bool before();\n{method}\nvoid after();\n");
        let tree = parse(&src);
        for row in [2, 3, 5, 7] {
            let block = recover(tree.root_node(), &src, row, false).unwrap();
            assert_eq!(&src[block.start_byte..block.end_byte], method);
            assert_eq!((block.start_row, block.end_row), (1, 6));
        }
        for row in [1, 8] {
            assert!(recover(tree.root_node(), &src, row, false).is_none());
        }
        let split = method.replace("API Queue", "API\nQueue");
        let tree = parse(&split);
        for line in [1, 2, 3, 5] {
            assert!(recover(tree.root_node(), &split, line, false).is_none());
        }
    }

    #[test]
    fn honors_test_filter_for_qualified_method() {
        let src = "bool API Queue::test_poll() {\n  return true;\n}";
        let tree = parse(src);
        assert!(recover(tree.root_node(), src, 2, false).is_none());
        assert!(recover(tree.root_node(), src, 2, true).is_some());
    }
}
