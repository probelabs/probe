//! Short module constants used by an explicitly requested implementation.
//! Keep just the source coordinates, never the workspace's syntax trees.
use super::{Coordinate, File, Names};
use crate::search::{
    related::unconditional,
    search_output::{completion::isolated, is_function},
    support::{range, text, unwrap_declaration},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    path::Path,
};
use tree_sitter::Node;

pub(super) struct Read {
    caller: usize,
    site: usize,
    rows: Range<usize>,
}

// Only a single, unconditional module statement can supply a value. Include
// short literal-based initializers (e.g. compiled patterns) in their entirety.
fn declaration<'t>(path: &Path, stmt: Node<'t>, src: &str) -> Option<Node<'t>> {
    let item = unwrap_declaration(stmt);
    let (id, value) = match item.kind() {
        "assignment" if stmt.kind() == "expression_statement" => (
            item.child_by_field_name("left")?,
            item.child_by_field_name("right")?,
        ),
        "variable_declarator" if item.parent()?.child(0)?.kind() == "const" => (
            item.child_by_field_name("name")?,
            item.child_by_field_name("value")?,
        ),
        "const_item" => (
            item.child_by_field_name("name")?,
            item.child_by_field_name("value")?,
        ),
        "const_spec" => {
            let values = item.child_by_field_name("value")?;
            if values.named_child_count() != 1
                || item
                    .children_by_field_name("name", &mut item.walk())
                    .count()
                    != 1
            {
                return None;
            }
            (item.child_by_field_name("name")?, values.named_child(0)?)
        }
        _ => return None,
    };
    let name = text(id, src);
    if id.kind() != "identifier"
        || name.len() > 128
        || !name.bytes().any(|b| b.is_ascii_uppercase())
        || name.bytes().any(|b| b.is_ascii_lowercase())
        || stmt.byte_range().len() > 768
        || stmt.end_position().row - stmt.start_position().row >= 12
        || !isolated(stmt, src)
        || !unconditional(path, stmt, src)
    {
        return None;
    }
    match value.kind() {
        "number"
        | "integer"
        | "float"
        | "integer_literal"
        | "int_literal"
        | "float_literal"
        | "string"
        | "string_literal"
        | "raw_string_literal"
        | "interpreted_string_literal"
        | "binary_expression"
        | "binary_operator"
        | "regex"
        | "true"
        | "false" => Some(id),
        "call" | "call_expression" => {
            let first = value.child_by_field_name("arguments")?.named_child(0)?;
            (first.kind() == "string").then_some(id)
        }
        _ => None,
    }
}

fn read(id: Node) -> bool {
    let Some(p) = id.parent() else { return false };
    match p.kind() {
        "if_statement" | "while_statement" | "if_expression" => {
            p.child_by_field_name("condition") == Some(id)
        }
        "match_arm" => p.child_by_field_name("value") == Some(id),
        "attribute" | "member_expression" => {
            p.child_by_field_name("object") == Some(id)
                && p.parent().is_some_and(|call| {
                    matches!(call.kind(), "call" | "call_expression")
                        && call.child_by_field_name("function") == Some(p)
                })
        }
        "expression_list" => p
            .parent()
            .is_some_and(|stmt| stmt.kind() == "return_statement"),
        "arguments"
        | "argument_list"
        | "binary_expression"
        | "binary_operator"
        | "comparison_operator"
        | "return_statement"
        | "return_expression"
        | "block" => true,
        _ => false,
    }
}

pub(super) fn collect(path: &Path, root: Node, src: &str) -> Vec<Read> {
    if root.has_error()
        || root.descendant_count() > 40_000
        || !matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("rs" | "py" | "go" | "js" | "mjs" | "ts" | "jsx" | "tsx")
        )
    {
        return vec![];
    }
    let mut names = BTreeMap::new();
    for stmt in root.named_children(&mut root.walk()) {
        if let Some(id) = declaration(path, stmt, src) {
            let (start, end) = range(stmt);
            names.insert(text(id, src), (id, start - 1..end));
        }
    }
    if names.is_empty() || names.len() > 64 {
        return vec![];
    }
    // Inspect every occurrence, including ones outside the displayed rows.
    // Even a later assignment or an inner parameter can shadow a module name.
    let mut sites = vec![];
    let mut stack = vec![(root, None)];
    while let Some((node, mut caller)) = stack.pop() {
        match node.kind() {
            "mod_item" => continue, // Rust nested modules have a separate namespace.
            "wildcard_import" | "use_wildcard" => return vec![],
            "with_statement" if root.kind() == "program" => return vec![],
            "import_spec"
                if node
                    .child_by_field_name("name")
                    .is_some_and(|n| text(n, src) == ".") =>
            {
                return vec![]
            }
            kind if is_function(kind) => caller = Some(node.start_position().row),
            _ => {}
        }
        stack.extend(
            node.named_children(&mut node.walk())
                .map(|child| (child, caller)),
        );
        if !matches!(
            node.kind(),
            "identifier"
                | "shorthand_property_identifier_pattern"
                | "type_identifier"
                | "package_identifier"
        ) {
            continue;
        }
        let word = text(node, src).trim_start_matches("r#");
        let Some((id, rows)) = names.get(word) else {
            continue;
        };
        if node == *id {
            continue;
        }
        if node.kind() != "identifier" || !read(node) {
            names.remove(word);
        } else if let Some(caller) = caller {
            sites.push((
                word,
                Read {
                    caller,
                    site: node.start_position().row,
                    rows: rows.clone(),
                },
            ));
            if sites.len() > 256 {
                return vec![];
            }
        }
    }
    sites
        .into_iter()
        .filter_map(|(word, site)| names.contains_key(word).then_some(site))
        .collect()
}

pub(super) fn missing(files: &[File], keys: &Names, selected: &[Coordinate]) -> Vec<Coordinate> {
    if files.iter().all(|f| f.constants.is_empty()) {
        return vec![];
    }
    let seen: BTreeSet<_> = selected.iter().copied().collect();
    let mut extra = BTreeSet::new();
    for (fi, f) in files
        .iter()
        .enumerate()
        .filter(|(_, f)| !f.constants.is_empty())
    {
        let callers: BTreeSet<_> = f
            .declarations
            .iter()
            .filter(|d| d.implementation && keys.contains(&d.name) && seen.contains(&(fi, d.start)))
            .map(|d| d.start)
            .collect();
        for item in &f.constants {
            if callers.contains(&item.caller)
                && seen.contains(&(fi, item.site))
                && item
                    .rows
                    .clone()
                    .all(|n| f.visible[n] && !seen.contains(&(fi, n)))
            {
                extra.extend(item.rows.clone().map(|n| (fi, n)));
                if extra.len() > 24 {
                    return vec![];
                }
            }
        }
    }
    extra.into_iter().collect()
}
