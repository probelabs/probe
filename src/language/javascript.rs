use super::language_trait::LanguageImpl;
use tree_sitter::{Language as TSLanguage, Node};

pub(crate) fn wraps_expression(node: Node<'_>) -> bool {
    matches!(
        node.kind(),
        "parenthesized_expression"
            | "as_expression"
            | "satisfies_expression"
            | "non_null_expression"
            | "type_assertion"
    )
}

/// Shared by symbol selection and line extraction. Only transparent
/// expression wrappers can intervene between a binding and its callable.
pub(crate) fn callable_value(node: Node<'_>) -> Option<Node<'_>> {
    let mut value = node.child_by_field_name("value")?;
    while wraps_expression(value) {
        let mut cursor = value.walk();
        let mut children = value.named_children(&mut cursor).filter(|n| !n.is_extra());
        let inner = if value.kind() == "type_assertion" {
            children.last()?
        } else {
            children.next()?
        };
        value = inner;
    }
    matches!(
        value.kind(),
        "arrow_function" | "function_expression" | "generator_function"
    )
    .then_some(value)
}

pub(crate) fn callable_name(node: Node<'_>) -> Option<Node<'_>> {
    match node.kind() {
        "lexical_declaration" | "variable_declaration" => {
            let mut cursor = node.walk();
            let mut children = node.named_children(&mut cursor).filter(|n| !n.is_extra());
            let binding = children.next()?;
            if children.next().is_some() || binding.kind() != "variable_declarator" {
                return None;
            }
            callable_value(binding)?;
            binding
                .child_by_field_name("name")
                .filter(|n| n.kind() == "identifier")
        }
        "field_definition" | "public_field_definition" | "pair" => {
            callable_value(node)?;
            node.child_by_field_name(match node.kind() {
                "pair" => "key",
                "field_definition" => "property",
                _ => "name",
            })
        }
        _ => None,
    }
}

/// Keep the name when the initializer starts on the following line.
/// A callback passed through a call is still a separate function.
fn directly_bound(node: Node<'_>) -> bool {
    let mut parent = node.parent();
    while let Some(wrapper) = parent.filter(|p| wraps_expression(*p)) {
        parent = wrapper.parent();
    }
    parent.is_some_and(|p| {
        let declaration = if p.kind() == "variable_declarator" {
            p.parent()
        } else {
            Some(p)
        };
        declaration.and_then(callable_name).is_some() && callable_value(p) == Some(node)
    })
}

pub(super) fn extraction_parent(node: Node<'_>) -> Option<bool> {
    match node.kind() {
        "function" if !node.is_named() => Some(false),
        "arrow_function" | "function_expression" | "generator_function" => {
            Some(!directly_bound(node))
        }
        "generator_function_declaration" => Some(true),
        _ => callable_name(node).map(|_| true),
    }
}

pub(super) fn extraction_test(node: Node<'_>, source: &[u8]) -> bool {
    let name = match node.kind() {
        "generator_function_declaration" | "method_definition" => node.child_by_field_name("name"),
        _ => callable_name(node),
    };
    name.and_then(|n| n.utf8_text(source).ok())
        .is_some_and(super::test_detection::test_name)
        || JavaScriptLanguage.is_test_node(&node, source)
}

/// Implementation of LanguageImpl for JavaScript
pub struct JavaScriptLanguage;

impl Default for JavaScriptLanguage {
    fn default() -> Self {
        Self::new()
    }
}

impl JavaScriptLanguage {
    pub fn new() -> Self {
        JavaScriptLanguage
    }
}

/// Search can use individual statements as compact hits. A line extraction
/// needs the enclosing declaration, including the guard around a nested call.
pub(crate) struct JavaScriptExtraction;

impl LanguageImpl for JavaScriptExtraction {
    fn get_tree_sitter_language(&self) -> TSLanguage {
        JavaScriptLanguage.get_tree_sitter_language()
    }

    fn get_extension(&self) -> &'static str {
        "js"
    }

    fn is_acceptable_parent(&self, node: &Node) -> bool {
        if let Some(answer) = extraction_parent(*node) {
            return answer;
        }
        match node.kind() {
            "block" | "statement_block" => false,
            "property_identifier"
                if node.parent().is_some_and(|p| {
                    p.kind() == "method_definition" || callable_name(p).is_some()
                }) =>
            {
                false
            }
            "expression_statement" => node.parent().is_some_and(|p| p.kind() == "program"),
            _ => JavaScriptLanguage.is_acceptable_parent(node),
        }
    }

    fn is_test_node(&self, node: &Node, source: &[u8]) -> bool {
        extraction_test(*node, source)
    }
}

impl LanguageImpl for JavaScriptLanguage {
    fn get_tree_sitter_language(&self) -> TSLanguage {
        tree_sitter_javascript::LANGUAGE.into()
    }

    fn get_extension(&self) -> &'static str {
        "js"
    }

    fn is_acceptable_parent(&self, node: &Node) -> bool {
        // The anonymous function keyword on a declaration is only a
        // token. Keep walking to the enclosing named declaration.
        if node.kind() == "function" {
            return node.is_named();
        }
        matches!(
            node.kind(),
            "function_declaration"
                | "generator_function_declaration"
                | "generator_function"
                | "object"
                | "array"
                | "function_expression"
                | "method_definition"
                | "class_declaration"
                | "arrow_function"
                | "export_statement"
                | "jsx_element"
                | "jsx_self_closing_element"
                | "property_identifier"
                | "class_body"
                | "class"
                | "expression_statement"
                | "block"
                | "statement_block"
        )
    }

    fn is_test_node(&self, node: &Node, source: &[u8]) -> bool {
        // In a single-argument arrow the identifier is a parameter. Only
        // inspect the declaration name or the direct registration callee.
        match node.kind() {
            "function_declaration" => node
                .child_by_field_name("name")
                .and_then(|name| name.utf8_text(source).ok())
                .is_some_and(super::test_detection::test_name),
            "call_expression" => node
                .child_by_field_name("function")
                .and_then(|callee| match callee.kind() {
                    "identifier" => Some(callee),
                    "member_expression" => {
                        let property = callee
                            .child_by_field_name("property")?
                            .utf8_text(source)
                            .ok()?;
                        matches!(property, "only" | "skip" | "each")
                            .then(|| callee.child_by_field_name("object"))?
                    }
                    _ => None,
                })
                .and_then(|callee| callee.utf8_text(source).ok())
                .is_some_and(|name| matches!(name, "describe" | "it" | "test" | "expect")),
            _ => false,
        }
    }

    fn get_symbol_signature(&self, node: &Node, source: &[u8]) -> Option<String> {
        match node.kind() {
            "function_declaration"
            | "generator_function_declaration"
            | "function_expression"
            | "generator_function"
            | "arrow_function" => {
                // Retain async, generator markers, and destructured parameters.
                let body = node.child_by_field_name("body")?;
                let start = if node.kind() == "arrow_function" {
                    node.parent()
                        .filter(|n| n.kind() == "variable_declarator")
                        .map(|n| n.start_byte())
                        .unwrap_or(node.start_byte())
                } else {
                    node.start_byte()
                };
                let prefix = std::str::from_utf8(&source[start..body.start_byte()])
                    .ok()?
                    .trim_end();
                let binding = if start < node.start_byte() {
                    node.parent()?.parent()?.child(0)?.utf8_text(source).ok()?
                } else {
                    ""
                };
                let sig = if matches!(binding, "const" | "let" | "var") {
                    format!("{binding} {prefix}")
                } else {
                    prefix.to_owned()
                };
                Some(format!("{sig} {{ ... }}"))
            }
            "class_declaration" => {
                // Extract class signature
                if let Some(name) = node.child_by_field_name("name") {
                    let mut sig = String::from("class ");
                    let name_text = &source[name.start_byte()..name.end_byte()];
                    sig.push_str(&String::from_utf8_lossy(name_text));

                    // Add superclass if present
                    if let Some(superclass) = node.child_by_field_name("superclass") {
                        sig.push_str(" extends ");
                        let super_text = &source[superclass.start_byte()..superclass.end_byte()];
                        sig.push_str(&String::from_utf8_lossy(super_text));
                    }

                    sig.push_str(" { ... }");
                    Some(sig)
                } else {
                    None
                }
            }
            "method_definition" => {
                // Extract method signature
                let mut sig = String::new();

                // Check for static, async, or other modifiers
                let mut cursor = node.walk();
                let mut modifiers = Vec::new();

                for child in node.children(&mut cursor) {
                    match child.kind() {
                        "static" | "async" | "get" | "set" => {
                            let mod_text = &source[child.start_byte()..child.end_byte()];
                            modifiers.push(String::from_utf8_lossy(mod_text).to_string());
                        }
                        _ => {}
                    }
                }

                if !modifiers.is_empty() {
                    sig.push_str(&modifiers.join(" "));
                    sig.push(' ');
                }

                // Add method name
                if let Some(name) = node.child_by_field_name("name") {
                    let name_text = &source[name.start_byte()..name.end_byte()];
                    sig.push_str(&String::from_utf8_lossy(name_text));
                }

                // Add parameters
                if let Some(params) = node.child_by_field_name("parameters") {
                    let params_text = &source[params.start_byte()..params.end_byte()];
                    sig.push_str(&String::from_utf8_lossy(params_text));
                }

                sig.push_str(" { ... }");
                Some(sig)
            }
            "variable_declarator" => {
                // Extract variable/constant declarations
                if let Some(name) = node.child_by_field_name("name") {
                    let name_text = &source[name.start_byte()..name.end_byte()];
                    let name_str = String::from_utf8_lossy(name_text);

                    // Only show if it looks like a constant or important variable
                    if name_str.chars().any(|c| c.is_uppercase()) || name_str.contains('_') {
                        // Get the declaration kind (const, let, var) from parent
                        if let Some(parent) = node.parent() {
                            if parent.kind() == "variable_declaration" {
                                if let Some(kind_node) = parent.children(&mut parent.walk()).next()
                                {
                                    let kind_text =
                                        &source[kind_node.start_byte()..kind_node.end_byte()];
                                    let kind = String::from_utf8_lossy(kind_text);
                                    return Some(format!("{} {} = ...", kind, name_str));
                                }
                            }
                        }
                        Some(format!("{} = ...", name_str))
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            "export_statement" => {
                // Handle export statements
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    match child.kind() {
                        "function_declaration" | "class_declaration" | "variable_declaration" => {
                            if let Some(inner_sig) = self.get_symbol_signature(&child, source) {
                                return Some(format!("export {}", inner_sig));
                            }
                        }
                        _ => {}
                    }
                }
                None
            }
            _ => None,
        }
    }
}

#[test]
fn signatures_preserve_async_and_binding_kind() {
    let js = JavaScriptLanguage;
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&js.get_tree_sitter_language()).unwrap();
    let src = b"async function fetchOne(id) { return id; }\nlet fetchAll = async xs => xs;";
    let tree = parser.parse(src, None).unwrap();
    let function = tree.root_node().named_child(0).unwrap();
    let arrow = tree
        .root_node()
        .named_child(1)
        .unwrap()
        .named_child(0)
        .unwrap()
        .child_by_field_name("value")
        .unwrap();
    assert_eq!(
        js.get_symbol_signature(&function, src).unwrap(),
        "async function fetchOne(id) { ... }"
    );
    assert_eq!(
        js.get_symbol_signature(&arrow, src).unwrap(),
        "let fetchAll = async xs => { ... }"
    );
}
