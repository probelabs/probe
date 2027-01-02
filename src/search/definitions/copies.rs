//! On a fresh outline a bundled class and its original can occupy both
//! leading positions. Keep the original together with its own supporting
//! methods. Continuations and explicit source searches retain both files.
use super::{owner_context, support, Candidate};
use tree_sitter::Node;

// Leading indentation is part of a multiline literal. Bail out of the
// whitespace fallback before comparing lines in such classes.
fn indentation_safe(owner: Node<'_>) -> bool {
    let mut cursor = owner.walk();
    for _ in 0..16_384 {
        let n = cursor.node();
        if n.kind().starts_with("jsx_")
            || matches!(n.kind(), "template_string" | "string")
                && n.start_position().row != n.end_position().row
        {
            return false;
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return true;
            }
        }
    }
    false
}

fn same_source(a: &str, b: &str) -> bool {
    a.lines()
        .map(|s| s.trim_start_matches([' ', '\t']))
        .eq(b.lines().map(|s| s.trim_start_matches([' ', '\t'])))
}

fn declaration(d: &Candidate) -> Option<(&str, Node<'_>, bool)> {
    let (node, src) = owner_context::method(d)?;
    let owner = node.parent()?.parent()?;
    if owner.kind() != "class_declaration"
        || owner.has_error()
        || owner.byte_range().len() > 128 * 1024
        || support::text(node, src) != d.code
    {
        return None;
    }
    let parent = owner.parent()?;
    let exported = parent.kind() == "export_statement" && parent.parent()?.kind() == "program";
    if !exported {
        // Require a nested class behind a UMD wrapper, not just a filename
        // or a generated marker. Check only the preamble before the class.
        let function = parent.parent()?;
        if !matches!(function.kind(), "function_expression" | "arrow_function") {
            return None;
        }
        let argument = std::iter::successors(Some(function), |n| n.parent())
            .take(6)
            .find(|n| n.kind() != "parenthesized_expression" && *n != function)?;
        if argument.kind() != "arguments" || argument.parent()?.kind() != "call_expression" {
            return None;
        }
        let head = &src.as_bytes()[..function.start_byte().min(2048)];
        let text = std::str::from_utf8(head).unwrap_or_else(|e| &src[..e.valid_up_to()]);
        if parent.kind() != "statement_block"
            || !text.contains("define.amd")
            || !text.contains("module.exports")
            || !text.contains("typeof define")
        {
            return None;
        }
    }
    Some((src.get(owner.byte_range())?, owner, exported))
}

pub(super) fn prefer(docs: &mut Vec<Candidate>, reserved: &mut Vec<Candidate>, query: &str) {
    let [first, second, ..] = docs.as_slice() else {
        return;
    };
    if first.kind != "method_definition"
        || second.kind != first.kind
        || first.owner.is_empty()
        || first.owner != second.owner
        || first.name != second.name
        || first.path == second.path
        || first.test
        || second.test
        || first.ambiguous
        || second.ambiguous
        || first.path.extension() != second.path.extension()
        || first.score.total_cmp(&second.score).is_ne()
        || !same_source(&first.code, &second.code)
        || docs[2..]
            .iter()
            .any(|d| d.owner == first.owner && d.name == first.name)
        || query.split(|c: char| !c.is_alphanumeric()).any(|w| {
            matches!(
                w.to_ascii_lowercase().as_str(),
                "umd" | "bundle" | "bundled" | "generated" | "dist" | "amd" | "commonjs"
            )
        })
    {
        return;
    }
    let (Some((a, na, left)), Some((b, nb, right))) = (declaration(first), declaration(second))
    else {
        return;
    };
    if left == right
        || a != b && !(same_source(a, b) && indentation_safe(na) && indentation_safe(nb))
    {
        return;
    }
    let copy = if left { second } else { first };
    let (path, range) = (copy.path.clone(), copy.owner_range);
    // The surrounding closures may bind different helpers. Defer only
    // the paired class methods, leaving other declarations available.
    let keep =
        |d: &Candidate| d.path != path || d.owner_range != range || d.kind != "method_definition";
    docs.retain(keep);
    reserved.retain(keep);
}
