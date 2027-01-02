//! JavaScript and TypeScript bind a callable at its initializer site.
//! Keep matching, range selection and owner-qualified replay in agreement.
use tree_sitter::Node;

use crate::language::javascript::{callable_value, wraps_expression};

/// A JS/TS callable may have its public name on the binding, not the
/// function. Walk only direct initializers, never callback arguments.
pub(super) fn callable_binding(node: Node<'_>) -> Option<Node<'_>> {
    let key = match node.kind() {
        "variable_declarator" | "public_field_definition" => node.child_by_field_name("name")?,
        "field_definition" => node.child_by_field_name("property")?,
        _ => return None,
    };
    if !matches!(
        key.kind(),
        "identifier" | "property_identifier" | "private_property_identifier"
    ) {
        return None;
    }
    callable_value(node).map(|_| key)
}

pub(super) fn binding_span(node: Node<'_>) -> Node<'_> {
    let Some(decl) = node.parent().filter(|p| {
        matches!(p.kind(), "lexical_declaration" | "variable_declaration") && !p.has_error()
    }) else {
        return node;
    };
    // Keep a grouped initializer separate from its siblings.
    let mut cursor = decl.walk();
    if decl
        .named_children(&mut cursor)
        .any(|s| s != node && !s.is_extra())
    {
        return node;
    }
    with_export(decl)
}

/// Only the declaration field owns the export prefix. A default value,
/// a nested method or a later export list does not extend the definition.
pub(super) fn with_export(decl: Node<'_>) -> Node<'_> {
    decl.parent()
        .filter(|p| {
            p.kind() == "export_statement" && p.child_by_field_name("declaration") == Some(decl)
        })
        .unwrap_or(decl)
}

// With a line break immediately after `export`, the JS and TS grammars
// can parse both keywords as standalone identifiers or mark `default`
// as an error. Recover only the exact module-level prefix. No other
// statement or punctuation may intervene.
pub(super) fn split_export<'t>(decl: Node<'t>, src: &str) -> Option<Node<'t>> {
    if decl.parent()?.kind() != "program"
        || !matches!(
            decl.kind(),
            "function_declaration"
                | "generator_function_declaration"
                | "class_declaration"
                | "abstract_class_declaration"
                | "lexical_declaration"
                | "variable_declaration"
        )
    {
        return None;
    }
    let mut cursor = decl;
    let mut default = false;
    for _ in 0..6 {
        let prev = cursor.prev_sibling()?;
        if !src
            .get(prev.end_byte()..cursor.start_byte())?
            .trim()
            .is_empty()
        {
            return None;
        }
        cursor = prev;
        match prev.kind() {
            "comment" => continue,
            "ERROR" | "expression_statement"
                if !default
                    && !matches!(decl.kind(), "lexical_declaration" | "variable_declaration")
                    && src.get(prev.byte_range())? == "default" =>
            {
                default = true
            }
            "expression_statement" if src.get(prev.byte_range())? == "export" => return Some(prev),
            _ => return None,
        }
    }
    None
}

/// These keys must be recognized both when matching a selector and
/// when printing an owner prefix for the next lookup.
pub(super) fn declaration_key(node: Node<'_>) -> Option<Node<'_>> {
    match node.kind() {
        "class_declaration"
        | "class"
        | "function_declaration"
        | "method_definition"
        | "internal_module"
        | "abstract_class_declaration"
        | "function_expression"
        | "generator_function"
        | "generator_function_declaration" => node.child_by_field_name("name").filter(|key| {
            matches!(
                key.kind(),
                "identifier"
                    | "type_identifier"
                    | "property_identifier"
                    | "private_property_identifier"
            )
        }),
        _ => callable_binding(node),
    }
}

/// Do not treat references as additional overloads, but keep the existing
/// fallback for queries such as TypeScript's `export as namespace`.
pub(super) fn reference(node: Node<'_>) -> bool {
    matches!(
        node.kind(),
        "export_statement"
            | "array"
            | "object"
            | "jsx_element"
            | "jsx_self_closing_element"
            | "expression_statement"
            | "statement_block"
    )
}

pub(super) fn qualified_name(node: Node<'_>, source: &[u8]) -> Option<String> {
    let mut names = vec![declaration_key(node)?.utf8_text(source).ok()?];
    for parent in std::iter::successors(node.parent(), |n| n.parent()) {
        // Private recursion names are not the external binding.
        if matches!(parent.kind(), "function_expression" | "generator_function") {
            let enclosing = std::iter::successors(parent.parent(), |n| n.parent())
                .find(|n| !wraps_expression(*n));
            if enclosing.and_then(callable_binding).is_some() {
                continue;
            }
        }
        if let Some(key) = declaration_key(parent) {
            names.push(key.utf8_text(source).ok()?);
        }
    }
    names.reverse();
    Some(names.join("."))
}

/// The grammar can attach a trailing comment to the declaration, its
/// body or its initializer. Follow the closing edge only, preserving
/// semicolons and all comments inside the declaration.
pub(super) fn declaration_end(mut node: Node<'_>) -> Node<'_> {
    let mut end = node;
    while let Some(mut last) = node
        .child_count()
        .checked_sub(1)
        .and_then(|i| node.child(i))
    {
        while last.is_extra() && last.kind() == "comment" {
            let Some(prev) = last.prev_sibling() else {
                return end;
            };
            last = prev;
            end = last;
        }
        node = last;
    }
    end
}
