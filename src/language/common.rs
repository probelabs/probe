use std::collections::HashSet;
use tree_sitter::Node;

/// Helper function to collect all node types in the AST
pub fn collect_node_types(node: Node, node_types: &mut HashSet<String>) {
    node_types.insert(node.kind().to_string());

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_node_types(child, node_types);
    }
}

/// Returns the longest prefix of `text` that fits in `max_bytes` and ends on a
/// UTF-8 char boundary; slicing at a raw byte offset panics when a multi-byte
/// character straddles it.
pub(super) fn truncate_to_char_boundary(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}
