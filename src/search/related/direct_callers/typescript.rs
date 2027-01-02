//! Direct named ES imports, including one local tsconfig mapping.
//! Never load a parent config, resolve packages or guess a path by suffix.
use super::commonjs::named;
use super::*;

pub(super) fn namespaces<'a>(root: Node, src: &'a str, ext: &str, name: &str) -> Vec<&'a str> {
    if !crate::language::extensions::TYPESCRIPT.contains(&ext) {
        return Vec::new();
    }
    let mut result = Vec::new();
    for export in named(root).filter(|n| n.kind() == "export_statement") {
        let ns = unwrap_declaration(export);
        if ns.kind() != "internal_module" {
            continue;
        }
        let (Some(id), Some(body)) = (
            ns.child_by_field_name("name"),
            ns.child_by_field_name("body"),
        ) else {
            continue;
        };
        if id.kind() != "identifier" || id.has_error() {
            continue;
        }
        for (item, symbol, local, kind) in declarations(body, src, ext) {
            if symbol == name
                && local == name
                && (kind == Kind::Delegate
                    || (kind == Kind::Constant
                        && unwrap_declaration(item)
                            .child_by_field_name("value")
                            .is_some_and(|n| n.kind() == "call_expression")))
            {
                // Preserve repeated declarations for the caller's ambiguity check.
                result.push(text(id, src));
            }
        }
    }
    result
}
