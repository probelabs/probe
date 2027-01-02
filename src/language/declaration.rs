//! Source boundaries for declarations whose metadata lives outside the named
//! node. Keep the original node for qualification, test filtering and type.
use tree_sitter::Node;

fn sibling_kind(node: Node<'_>) -> Option<&'static str> {
    match node.kind() {
        "function_item"
        | "function_signature_item"
        | "struct_item"
        | "enum_item"
        | "mod_item"
        | "impl_item"
        | "trait_item"
        | "const_item"
        | "static_item"
        | "type_item"
        | "union_item"
        | "macro_definition"
        | "associated_type"
        | "field_declaration"
        | "enum_variant" => Some("attribute_item"),
        "method_definition"
        | "method_signature"
        | "abstract_method_signature"
        | "public_field_definition"
        | "field_definition" => Some("decorator"),
        _ => None,
    }
}

pub(crate) fn start(node: Node<'_>) -> Node<'_> {
    match node.kind() {
        "function_definition"
        | "class_definition"
        | "class_declaration"
        | "abstract_class_declaration" => {
            if let Some(parent) = node.parent() {
                match parent.kind() {
                    "decorated_definition"
                        if parent.child_by_field_name("definition") == Some(node) =>
                    {
                        return parent
                    }
                    "export_statement"
                        if parent.child_by_field_name("declaration") == Some(node)
                            && parent.child_by_field_name("decorator").is_some() =>
                    {
                        return parent
                    }
                    _ => {}
                }
            }
            node
        }
        _ => {
            let Some(kind) = sibling_kind(node) else {
                return node;
            };
            let mut first = node;
            let mut before = node.prev_sibling();
            while let Some(prev) = before {
                if prev.kind() == kind {
                    first = prev;
                } else if !prev.is_extra() || prev.is_error() {
                    break;
                }
                before = prev.prev_sibling();
            }
            first
        }
    }
}

/// A location inside a detached attribute should resolve to the owning
/// declaration, rather than its entire enclosing class or impl.
pub(super) fn owner(mut node: Node<'_>) -> Option<Node<'_>> {
    while !matches!(node.kind(), "attribute_item" | "decorator") {
        node = node.parent()?;
    }
    let mut next = node.next_sibling()?;
    while next.kind() == node.kind() || (next.is_extra() && !next.is_error()) {
        next = next.next_sibling()?;
    }
    (sibling_kind(next) == Some(node.kind())).then_some(next)
}

/// Resolve detached annotations before ordinary syntax selection. Preserve
/// the caller's original line numbers in the processor for source bounds.
pub(super) fn declaration_lines(
    root: Node<'_>,
    content: &str,
    requested: &std::collections::HashSet<usize>,
) -> std::collections::HashSet<usize> {
    let mut lines = requested.clone();
    let mut offset = 0;
    for (i, line) in content
        .split_inclusive('\n')
        .take(requested.iter().copied().max().unwrap_or(0))
        .enumerate()
    {
        if requested.contains(&(i + 1)) {
            let trimmed = line.trim_start();
            if !trimmed.is_empty() {
                let pos = offset + line.len() - trimmed.len();
                if let Some(item) = root
                    .named_descendant_for_byte_range(pos, pos + 1)
                    .and_then(owner)
                {
                    lines.remove(&(i + 1));
                    lines.insert(item.start_position().row + 1);
                }
            }
        }
        offset += line.len();
    }
    lines
}
