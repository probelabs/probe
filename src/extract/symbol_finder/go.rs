//! Go package values can share a spec. A name lookup returns that spec for
//! reading, without treating it or its documentation as an editable binding.
use tree_sitter::Node;

pub(super) fn is_value_spec(node: Node<'_>) -> bool {
    matches!(node.kind(), "var_spec" | "const_spec")
}

pub(super) fn package_name<'a>(spec: Node<'a>, src: &[u8], name: &str) -> Option<Node<'a>> {
    if name == "_" || spec.has_error() {
        return None;
    }
    // Grouped vars have an intervening list. Const specs always sit directly
    // inside their declaration. Neither block locals nor uses are bindings here.
    let mut decl = spec.parent()?;
    if decl.kind() == "var_spec_list" {
        decl = decl.parent()?;
    }
    if !matches!(decl.kind(), "var_declaration" | "const_declaration")
        || decl.parent()?.kind() != "source_file"
        || decl.has_error()
    {
        return None;
    }
    let mut cursor = spec.walk();
    let mut names = spec.children_by_field_name("name", &mut cursor);
    names.find(|id| id.kind() == "identifier" && !id.is_missing() && id.utf8_text(src) == Ok(name))
}

/// Preserve an inline explanation without pulling in the next binding.
pub(super) fn value_bounds<'a>(decl: Node<'a>, src: &str) -> (Node<'a>, Node<'a>) {
    let last = decl.next_named_sibling().filter(|n| {
        n.kind() == "comment"
            && n.start_position().row == decl.end_position().row
            && n.end_position().row == n.start_position().row
            && src[decl.end_byte()..n.start_byte()].trim().is_empty()
    });
    (with_docs(decl, src), last.unwrap_or(decl))
}

/// Include only contiguous, whole-line comments attached to the declaration
/// or the individual spec within a group. A trailing comment belongs above.
fn with_docs<'a>(mut first: Node<'a>, src: &str) -> Node<'a> {
    // An implicit const repeats the last non-empty expression list.
    // Preserve intervening specs because iota advances with each spec.
    if first.kind() == "const_spec" && first.child_by_field_name("value").is_none() {
        if let Some(initializer) =
            std::iter::successors(first.prev_named_sibling(), |n| n.prev_named_sibling())
                .find(|n| n.kind() == "const_spec" && n.child_by_field_name("value").is_some())
        {
            // The earlier name's own docs do not describe this constant.
            return initializer;
        }
    }
    while let Some(comment) = first.prev_named_sibling() {
        let start = comment.start_position();
        if comment.kind() != "comment"
            || comment.end_position().row + 1 != first.start_position().row
            || !src[comment.start_byte() - start.column..comment.start_byte()]
                .trim()
                .is_empty()
        {
            break;
        }
        first = comment;
    }
    first
}

#[cfg(test)]
mod tests {
    use crate::extract::symbol_finder::find_all_symbols_in_file;
    use probe_code::models::SearchResult;
    use std::path::Path;

    fn lookup(src: &str, query: &str) -> Vec<SearchResult> {
        find_all_symbols_in_file(Path::new("values.go"), query, src, false, 0).unwrap()
    }

    #[test]
    fn go_package_implicit_values_keep_the_inherited_expression() {
        let src = "package app\nconst (\n Before = 9\n // January starts the year.\n January = 1 + iota\n February\n // Third month.\n March\n After = 2\n)\n";
        let hits = lookup(src, "March");
        assert_eq!(hits.len(), 1);
        assert_eq!(
            hits[0].code,
            "January = 1 + iota\n February\n // Third month.\n March"
        );
        assert_eq!(hits[0].lines, (5, 8));
        assert!(hits[0].symbol_signature.is_none());
    }

    #[test]
    fn go_package_initializer_still_exposes_nested_types() {
        let src = "package p\nvar f = func() { type Local struct{} }\n";
        let hits = lookup(src, "Local");
        assert_eq!(hits.len(), 1);
        assert_ne!(hits[0].node_type, "text_search");
    }

    #[test]
    fn go_package_values_include_attached_docs_only() {
        let src = "package app\n// Default is mentioned here.\n\nvar Other = 1 // unrelated\n\
// Default is the fallback.\n// It uses a fixed size.\nvar Default Size =\n    newSize(9) // tail\n\
/* Maximum size. */\nconst Max = 100\n";
        for (name, kind, lines, expected) in [
            ("Default", "var_spec", (5, 8), "// Default is the fallback.\n// It uses a fixed size.\nvar Default Size =\n    newSize(9) // tail"),
            ("Max", "const_spec", (9, 10), "/* Maximum size. */\nconst Max = 100"),
        ] {
            let hits = lookup(src, name);
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].node_type, kind);
            assert_eq!(hits[0].lines, lines);
            assert_eq!(hits[0].code, expected);
            assert!(hits[0].symbol_signature.is_none());
        }
    }

    #[test]
    fn go_package_groups_and_shared_names_stay_with_their_spec() {
        let src = "package app\nvar (\n    Previous int // not attached\n    // Coordinates.\n    X, Y = pair()\n    Next int\n)\n\
const (\n    Red, Green = 1, 2\n    // Blue channel.\n    Blue = 3\n)\nvar First, Second int\n";
        for (name, expected) in [
            ("Previous", "Previous int // not attached"),
            ("X", "// Coordinates.\n    X, Y = pair()"),
            ("Y", "// Coordinates.\n    X, Y = pair()"),
            ("Red", "Red, Green = 1, 2"),
            ("Green", "Red, Green = 1, 2"),
            ("Blue", "// Blue channel.\n    Blue = 3"),
            ("Second", "var First, Second int"),
        ] {
            let hits = lookup(src, name);
            assert_eq!(hits.len(), 1, "{name}");
            assert_eq!(hits[0].code, expected, "{name}");
            assert!(hits[0].symbol_signature.is_none());
        }
    }

    #[test]
    fn go_package_positions_use_the_declared_identifier() {
        let src = "package app\n// Size is shared.\nvar MaxSize, Size = 8, 4\n";
        let (hit, position) = crate::extract::symbol_finder::find_symbol_in_file_with_position(
            Path::new("values.go"),
            "Size",
            src,
            false,
            0,
        )
        .unwrap();
        assert_eq!(hit.lines, (2, 3));
        assert_eq!(position, Some((2, 13)));
    }

    #[test]
    fn go_package_values_reject_locals_uses_and_wrong_owners() {
        let src = "package app\nfunc f() { var Limit int; const Local = 4; _ = Limit + Local }\n\
var Current Size = pkg.Make(Limit)\nvar _ = Current\nconst Limit = 9\n";
        let hits = lookup(src, "Limit");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].code, "const Limit = 9");
        for name in [
            "f.Limit",
            "Local",
            "f.Local",
            "Size",
            "Make",
            "pkg.Make",
            "_",
            "Wrong.Current",
        ] {
            let hits = lookup(src, name);
            assert!(hits.iter().all(|r| r.node_type == "text_search"), "{name}");
        }
    }
}
