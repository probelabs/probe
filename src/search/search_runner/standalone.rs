//! An English stop word can itself be a symbol. Keep prose tokenization
//! unchanged and only rescue an otherwise empty, single-name search.
use crate::search::{elastic_query::Expr, tokenization::is_english_stop_word};
use regex::Regex;
use tree_sitter::{Node, Point};

pub(in crate::search) struct Name(Regex);

impl Name {
    pub(super) fn recover(query: &str, ast: &Expr) -> anyhow::Result<Option<Self>> {
        let name = query.trim();
        if !matches!(ast, Expr::Term {
            keywords, field: None, required: false, excluded: false, exact: false, ..
        } if keywords.is_empty())
            || name.is_empty()
            || !name.chars().all(char::is_alphabetic)
            || !is_english_stop_word(&name.to_lowercase())
        {
            return Ok(None);
        }
        // A bare word in documentation can occur in nearly every file.
        // Shortlist calls, bindings and member access before parsing.
        let pattern = format!(
            r"(?i)(?:\b({name})\b\s*[(\[<:={{!]|\b({name})\.\w|(?:\.|::|->|[$@])({name})\b|\b(?:type|def|fn|fun|func|function|class|interface|struct|enum|record|object|trait|module)\s+({name})\b)"
        );
        Ok(Some(Self(Regex::new(&pattern)?)))
    }

    pub(super) fn pattern(&self) -> String {
        self.0.as_str().to_owned()
    }

    /// Check matched rows on the tree already used for block extraction.
    /// Match a whole named node so quoted text and comments do not count.
    pub(in crate::search) fn check(
        &self,
        root: Node<'_>,
        row: usize,
        line: &str,
        declarations: &mut Vec<usize>,
    ) -> bool {
        let mut matched = false;
        for captures in self.0.captures_iter(line) {
            let Some(word) = captures.iter().skip(1).flatten().next() else {
                continue;
            };
            let start = Point::new(row - 1, word.start());
            let end = Point::new(row - 1, word.end());
            let Some(node) = root.descendant_for_point_range(start, end) else {
                continue;
            };
            if !identifier(node, line, start, end) {
                continue;
            }
            matched = true;
            if node.parent().is_some_and(|p| declares(p, node)) {
                declarations.push(row);
                break;
            }
        }
        matched
    }
}

fn identifier(node: Node<'_>, line: &str, start: Point, end: Point) -> bool {
    if node.end_position() != end || !node.is_named() {
        return false;
    }
    let kind = node.kind();
    // Some grammars include the variable sigil in the leaf.
    let sigil = matches!(
        kind,
        "instance_variable" | "global_variable" | "variable_name"
    ) && node.start_position().row == start.row
        && node.start_position().column + 1 == start.column
        && line[..start.column].ends_with(['$', '@']);
    if !sigil
        && (node.start_position() != start
            || !(kind.ends_with("identifier")
                || matches!(kind, "name" | "constant" | "variable_name")))
    {
        return false;
    }
    // Opaque macro payloads can contain arbitrary text such as SQL.
    !std::iter::successors(node.parent(), |parent| parent.parent())
        .any(|n| n.kind() == "token_tree")
}

fn declares(parent: Node<'_>, node: Node<'_>) -> bool {
    let kind = parent.kind();
    if kind == "function_declarator" {
        return parent.child_by_field_name("declarator") == Some(node);
    }
    parent.child_by_field_name("name") == Some(node)
        && (kind.ends_with("declaration")
            || kind.ends_with("definition")
            || kind.ends_with("_item")
            || matches!(
                kind,
                "type_spec" | "method" | "class" | "module" | "function"
            ))
}

/// Promote the narrowest result for a declaration. A surrounding class
/// can share the same match but exceed the entire page budget.
pub(super) fn prioritize(hits: &mut [crate::models::SearchResult], declarations: &[usize]) {
    for row in declarations {
        if let Some(hit) = hits
            .iter_mut()
            .filter(|hit| (hit.lines.0..=hit.lines.1).contains(row))
            .min_by_key(|hit| hit.lines.1 - hit.lines.0)
        {
            hit.rank = Some(1);
        }
    }
}
