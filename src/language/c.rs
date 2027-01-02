use super::language_trait::LanguageImpl;
use tree_sitter::{Language as TSLanguage, Node};

/// Implementation of LanguageImpl for C
pub struct CLanguage;

impl Default for CLanguage {
    fn default() -> Self {
        Self::new()
    }
}

impl CLanguage {
    pub fn new() -> Self {
        CLanguage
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

impl LanguageImpl for CLanguage {
    fn get_tree_sitter_language(&self) -> TSLanguage {
        tree_sitter_c::LANGUAGE.into()
    }

    fn get_extension(&self) -> &'static str {
        "c"
    }

    fn is_acceptable_parent(&self, node: &Node) -> bool {
        matches!(
            node.kind(),
            "function_definition" | "declaration" | "struct_specifier" | "enum_specifier"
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
