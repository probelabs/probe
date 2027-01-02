use super::language_trait::LanguageImpl;
use tree_sitter::{Language as TSLanguage, Node};

/// Search and extract must agree on the full C/C++ declarator. The
/// reference wrapper in an `int& C::get()` has an unnamed inner field.
pub(crate) fn declarator_name(node: tree_sitter::Node<'_>) -> Option<tree_sitter::Node<'_>> {
    let mut name = node.child_by_field_name("declarator")?;
    loop {
        if let Some(inner) = name.child_by_field_name("declarator") {
            name = inner;
        } else if name.kind() == "reference_declarator" {
            let mut cursor = name.walk();
            let mut children = name
                .named_children(&mut cursor)
                .filter(|child| !child.is_extra());
            name = children.next()?;
            if children.next().is_some() {
                return None;
            }
        } else {
            return Some(name);
        }
    }
}

/// Implementation of LanguageImpl for C++
pub struct CppLanguage;

impl Default for CppLanguage {
    fn default() -> Self {
        Self::new()
    }
}

impl CppLanguage {
    pub fn new() -> Self {
        CppLanguage
    }
}

fn signature_before_body(node: &Node, source: &[u8]) -> Option<String> {
    let body = node.child_by_field_name("body")?;
    let signature = &source[node.start_byte()..body.start_byte()];
    Some(
        String::from_utf8_lossy(signature)
            .trim()
            .trim_end_matches('{')
            .trim()
            .to_string(),
    )
}

impl LanguageImpl for CppLanguage {
    fn get_tree_sitter_language(&self) -> TSLanguage {
        tree_sitter_cpp::LANGUAGE.into()
    }

    fn get_extension(&self) -> &'static str {
        "cpp"
    }

    fn is_acceptable_parent(&self, node: &Node) -> bool {
        matches!(
            node.kind(),
            "function_definition"
                | "declaration"
                | "struct_specifier"
                | "class_specifier"
                | "enum_specifier"
                | "namespace_definition"
        )
    }

    fn is_test_node(&self, node: &Node, source: &[u8]) -> bool {
        node.kind() == "function_definition" && super::header_recovery::template_test(*node, source)
    }

    fn get_symbol_signature(&self, node: &Node, source: &[u8]) -> Option<String> {
        match node.kind() {
            "function_definition" => signature_before_body(node, source),
            _ => None,
        }
    }
}
