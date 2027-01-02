use super::language_trait::LanguageImpl;
use tree_sitter::{Language as TSLanguage, Node};

/// Implementation of LanguageImpl for Rust
pub struct RustLanguage;

// Determine whether the cfg predicate requires a test build. Unknown
// predicates may be true in production. Treat strings and comments as
// syntax nodes so a feature named "test" cannot match the bare flag.
fn requires_test(args: Node, source: &[u8], conjunction: bool, depth: u8) -> bool {
    if depth == 0 || args.has_error() {
        return false;
    }
    let mut cursor = args.walk();
    let mut part: Vec<Node> = Vec::new();
    let mut any = false;
    for n in args.children(&mut cursor) {
        match n.kind() {
            "(" | "line_comment" | "block_comment" => continue,
            "," | ")" => {
                if part.is_empty() {
                    continue;
                }
                let required = match part.as_slice() {
                    [flag] => flag.utf8_text(source) == Ok("test"),
                    [op, nested] if nested.kind() == "token_tree" => match op.utf8_text(source) {
                        Ok("all") => requires_test(*nested, source, true, depth - 1),
                        Ok("any") => requires_test(*nested, source, false, depth - 1),
                        _ => false,
                    },
                    _ => false,
                };
                if required == conjunction {
                    return required;
                }
                any = true;
                part.clear();
            }
            _ => part.push(n),
        }
    }
    any && !conjunction && part.is_empty()
}

fn test_attribute(attr: Node, source: &[u8]) -> bool {
    let mut cursor = attr.walk();
    let Some(body) = attr
        .named_children(&mut cursor)
        .find(|n| n.kind() == "attribute")
    else {
        return false;
    };
    let raw = body.utf8_text(source).unwrap_or("");
    let path = raw.split('(').next().unwrap_or("").trim();
    path.rsplit("::")
        .next()
        .is_some_and(|name| name.trim() == "test")
        || (path == "cfg"
            && body
                .child_by_field_name("arguments")
                .is_some_and(|args| requires_test(args, source, false, 16)))
}

/// Remove test items from lexical windows without changing source line numbers.
/// Look up only actual attribute nodes, never text inside comments or literals.
pub(crate) fn without_test_items(root: Node, source: &str) -> Option<String> {
    hide_test_items(root, source, false)
}

/// When callers query the original tree with byte columns, keep the
/// offsets of production code sharing a line with a removed test item.
pub(crate) fn hide_test_items(root: Node, source: &str, keep_columns: bool) -> Option<String> {
    let mut visible = String::new();
    let mut offset = 0;
    for (pos, _) in source.match_indices('#') {
        if pos < offset {
            continue;
        }
        let Some(attr) = root.named_descendant_for_byte_range(pos, pos + 1) else {
            continue;
        };
        if !matches!(attr.kind(), "attribute_item" | "inner_attribute_item")
            || !test_attribute(attr, source.as_bytes())
        {
            continue;
        }
        let span = if attr.kind() == "inner_attribute_item" {
            // Inner attributes apply to the enclosing file or module.
            let Some(scope) = attr.parent() else { continue };
            if scope.kind() == "declaration_list" {
                scope.parent().unwrap_or(scope).byte_range()
            } else {
                scope.byte_range()
            }
        } else {
            let Some(item) =
                std::iter::successors(attr.next_named_sibling(), |n| n.next_named_sibling())
                    .find(|n| !n.is_extra() && n.kind() != "attribute_item")
            else {
                continue;
            };
            attr.start_byte()..item.end_byte()
        };
        if span.start < offset {
            continue;
        }
        visible.push_str(&source[offset..span.start]);
        if keep_columns {
            visible.extend(
                source[span.clone()]
                    .bytes()
                    .map(|b| if b == b'\n' { '\n' } else { ' ' }),
            );
        } else {
            visible.extend(source[span.clone()].matches('\n'));
            visible.push(' ');
        }
        offset = span.end;
    }
    if offset == 0 {
        return None;
    }
    visible.push_str(&source[offset..]);
    Some(visible)
}

impl Default for RustLanguage {
    fn default() -> Self {
        Self::new()
    }
}

impl RustLanguage {
    pub fn new() -> Self {
        RustLanguage
    }
}

impl LanguageImpl for RustLanguage {
    fn get_tree_sitter_language(&self) -> TSLanguage {
        tree_sitter_rust::LANGUAGE.into()
    }

    fn get_extension(&self) -> &'static str {
        "rs"
    }

    fn is_acceptable_parent(&self, node: &Node) -> bool {
        let debug_mode = std::env::var("PROBE_DEBUG").unwrap_or_default() == "1";

        // Check for standard Rust items
        if matches!(
            node.kind(),
            "function_item"
                | "struct_item"
                | "impl_item"
                | "trait_item"
                | "enum_item"
                | "mod_item"
                | "macro_definition"
        ) {
            return true;
        }

        // For expression_statement nodes, we need to find the parent function
        if node.kind() == "expression_statement" {
            if debug_mode {
                eprintln!(
                    "DEBUG: Found expression_statement at lines {}-{}",
                    node.start_position().row + 1,
                    node.end_position().row + 1
                );
            }

            // Instead of returning true directly, we'll look for the parent function
            // and return that node in the parser.rs code
            return false;
        }

        // Special handling for token trees inside macros
        if node.kind() == "token_tree" {
            // Check if this token tree is inside a macro invocation
            if let Some(parent) = node.parent() {
                if parent.kind() == "macro_invocation" {
                    let debug_mode = std::env::var("PROBE_DEBUG").unwrap_or_default() == "1";

                    // For Rust property tests, we want to consider token trees inside macros
                    // as acceptable parents, especially for proptest! macros
                    if debug_mode {
                        eprintln!(
                            "DEBUG: Found token_tree in macro_invocation at lines {}-{}",
                            node.start_position().row + 1,
                            node.end_position().row + 1
                        );
                    }

                    // We previously tried to use the file path as a heuristic,
                    // but we don't have access to the actual file path here

                    // If the token tree is large enough (contains multiple lines of code),
                    // it's likely a meaningful code block that should be extracted
                    let node_size = node.end_position().row - node.start_position().row;
                    if node_size > 5 {
                        if debug_mode {
                            eprintln!(
                                "DEBUG: Considering large token_tree in macro as acceptable parent (size: {node_size} lines)"
                            );
                        }
                        return true;
                    }
                }
            }
        }

        false
    }

    fn is_test_node(&self, node: &Node, source: &[u8]) -> bool {
        let debug_mode = std::env::var("PROBE_DEBUG").unwrap_or_default() == "1";
        let node_type = node.kind();

        // Rust attributes are siblings of the annotated item. Walk the
        // stack through comments and other attributes, matching the actual
        // macro path rather than substrings such as cfg(not(test)).
        if matches!(node_type, "source_file" | "declaration_list" | "block") {
            let mut cursor = node.walk();
            for attr in node.named_children(&mut cursor) {
                match attr.kind() {
                    "inner_attribute_item" if test_attribute(attr, source) => return true,
                    "inner_attribute_item" | "line_comment" | "block_comment" | "shebang" => {}
                    _ => break,
                }
            }
        }
        if node_type.ends_with("_item")
            || matches!(
                node_type,
                "macro_definition" | "macro_invocation" | "expression_statement"
            )
        {
            let mut preceding = node.prev_named_sibling();
            while let Some(attr) = preceding {
                match attr.kind() {
                    "attribute_item" if test_attribute(attr, source) => return true,
                    "attribute_item" | "line_comment" | "block_comment" => {}
                    _ => break,
                }
                preceding = attr.prev_named_sibling();
            }
        }
        if node_type == "function_item" {
            let mut cursor = node.walk();
            // Also check function name starting with "test_"
            for child in node.children(&mut cursor) {
                if child.kind() == "identifier" {
                    let name = child.utf8_text(source).unwrap_or("");
                    if name.starts_with("test_") {
                        if debug_mode {
                            eprintln!("DEBUG: Test node detected (Rust): test_ function");
                        }
                        return true;
                    }
                }
            }
        }

        false
    }

    fn get_symbol_signature(&self, node: &Node, source: &[u8]) -> Option<String> {
        match node.kind() {
            "function_item" => {
                // Extract function signature without body
                // Find the block node and extract everything before it
                if let Some(block) = node.child_by_field_name("body") {
                    let sig_end = block.start_byte();
                    let sig = &source[node.start_byte()..sig_end];
                    let sig_str = String::from_utf8_lossy(sig).trim().to_string();
                    // Remove trailing { if present
                    Some(sig_str.trim_end_matches('{').trim().to_string())
                } else {
                    // For function declarations without body
                    let sig = &source[node.start_byte()..node.end_byte()];
                    Some(String::from_utf8_lossy(sig).trim().to_string())
                }
            }
            "struct_item" => {
                // Extract struct signature
                // For structs, we want the struct name and generic parameters
                if let Some(name) = node.child_by_field_name("name") {
                    let mut sig = String::new();

                    // Add visibility if present
                    if let Some(vis) = node.child_by_field_name("visibility") {
                        let vis_text = &source[vis.start_byte()..vis.end_byte()];
                        sig.push_str(&String::from_utf8_lossy(vis_text));
                        sig.push(' ');
                    }

                    sig.push_str("struct ");
                    let name_text = &source[name.start_byte()..name.end_byte()];
                    sig.push_str(&String::from_utf8_lossy(name_text));

                    // Add generic parameters if present
                    if let Some(generics) = node.child_by_field_name("type_parameters") {
                        let gen_text = &source[generics.start_byte()..generics.end_byte()];
                        sig.push_str(&String::from_utf8_lossy(gen_text));
                    }

                    // Add field summary
                    if let Some(body) = node.child_by_field_name("body") {
                        if body.kind() == "field_declaration_list" {
                            sig.push_str(" { ... }");
                        }
                    }

                    Some(sig)
                } else {
                    None
                }
            }
            "impl_item" => {
                // Extract impl signature
                let mut sig = String::new();

                // Check for impl keyword
                sig.push_str("impl");

                // Add generic parameters if present
                if let Some(generics) = node.child_by_field_name("type_parameters") {
                    let gen_text = &source[generics.start_byte()..generics.end_byte()];
                    sig.push_str(&String::from_utf8_lossy(gen_text));
                }

                // Add type
                if let Some(type_node) = node.child_by_field_name("type") {
                    sig.push(' ');
                    let type_text = &source[type_node.start_byte()..type_node.end_byte()];
                    sig.push_str(&String::from_utf8_lossy(type_text));
                }

                // Add trait if present (for trait implementations)
                if let Some(trait_node) = node.child_by_field_name("trait") {
                    sig.push_str(" for ");
                    let trait_text = &source[trait_node.start_byte()..trait_node.end_byte()];
                    sig.push_str(&String::from_utf8_lossy(trait_text));
                }

                sig.push_str(" { ... }");
                Some(sig)
            }
            "trait_item" => {
                // Extract trait signature
                if let Some(name) = node.child_by_field_name("name") {
                    let mut sig = String::new();

                    // Add visibility if present
                    if let Some(vis) = node.child_by_field_name("visibility") {
                        let vis_text = &source[vis.start_byte()..vis.end_byte()];
                        sig.push_str(&String::from_utf8_lossy(vis_text));
                        sig.push(' ');
                    }

                    sig.push_str("trait ");
                    let name_text = &source[name.start_byte()..name.end_byte()];
                    sig.push_str(&String::from_utf8_lossy(name_text));

                    // Add generic parameters if present
                    if let Some(generics) = node.child_by_field_name("type_parameters") {
                        let gen_text = &source[generics.start_byte()..generics.end_byte()];
                        sig.push_str(&String::from_utf8_lossy(gen_text));
                    }

                    sig.push_str(" { ... }");
                    Some(sig)
                } else {
                    None
                }
            }
            "enum_item" => {
                // Extract enum signature
                if let Some(name) = node.child_by_field_name("name") {
                    let mut sig = String::new();

                    // Add visibility if present
                    if let Some(vis) = node.child_by_field_name("visibility") {
                        let vis_text = &source[vis.start_byte()..vis.end_byte()];
                        sig.push_str(&String::from_utf8_lossy(vis_text));
                        sig.push(' ');
                    }

                    sig.push_str("enum ");
                    let name_text = &source[name.start_byte()..name.end_byte()];
                    sig.push_str(&String::from_utf8_lossy(name_text));

                    // Add generic parameters if present
                    if let Some(generics) = node.child_by_field_name("type_parameters") {
                        let gen_text = &source[generics.start_byte()..generics.end_byte()];
                        sig.push_str(&String::from_utf8_lossy(gen_text));
                    }

                    sig.push_str(" { ... }");
                    Some(sig)
                } else {
                    None
                }
            }
            "const_item" | "static_item" => {
                // Extract const/static signature without value
                let sig = &source[node.start_byte()..node.end_byte()];
                let sig_str = String::from_utf8_lossy(sig);

                // Find the = and remove everything after it
                if let Some(eq_pos) = sig_str.find('=') {
                    Some(sig_str[..eq_pos].trim().to_string())
                } else {
                    Some(sig_str.trim().to_string())
                }
            }
            "mod_item" => {
                // Extract module signature
                if let Some(name) = node.child_by_field_name("name") {
                    let mut sig = String::new();

                    // Add visibility if present
                    if let Some(vis) = node.child_by_field_name("visibility") {
                        let vis_text = &source[vis.start_byte()..vis.end_byte()];
                        sig.push_str(&String::from_utf8_lossy(vis_text));
                        sig.push(' ');
                    }

                    sig.push_str("mod ");
                    let name_text = &source[name.start_byte()..name.end_byte()];
                    sig.push_str(&String::from_utf8_lossy(name_text));

                    Some(sig)
                } else {
                    None
                }
            }
            "macro_definition" => {
                // Extract macro signature
                if let Some(name) = node.child_by_field_name("name") {
                    let mut sig = String::from("macro_rules! ");
                    let name_text = &source[name.start_byte()..name.end_byte()];
                    sig.push_str(&String::from_utf8_lossy(name_text));
                    sig.push_str(" { ... }");
                    Some(sig)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn is_symbol_node(&self, node: &Node) -> bool {
        self.is_acceptable_parent(node)
            || matches!(node.kind(), "const_item" | "static_item" | "type_item")
    }
}
