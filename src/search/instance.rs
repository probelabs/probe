//! Source evidence for a single bare receiver.member lookup.
use super::{ripgrep_searcher::RipgrepSearcher, search_runner::FileMatches, support::text};
use rayon::prelude::*;
use regex::Regex;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};
use tree_sitter::Node;

#[derive(Debug)]
pub(super) struct Access<'a> {
    literal: &'a str,
    owner: &'a str,
    member: &'a str,
    assignment: Regex,
    package: Regex,
    pattern: Regex,
}

#[derive(Clone, Copy, PartialOrd, Ord, PartialEq, Eq)]
enum Evidence {
    Mention,
    Declaration,
    Alternate,
    Use,
}

impl<'a> Access<'a> {
    pub(super) fn new(query: &'a str) -> anyhow::Result<Self> {
        let (owner, member) = query
            .split_once('.')
            .ok_or_else(|| anyhow::anyhow!("Expected a dotted expression"))?;
        let start = regex::escape(owner);
        let end = regex::escape(member);
        Ok(Self {
            literal: query,
            owner,
            member,
            // A direct destructuring initializer follows the closing
            // brace, possibly with a type annotation or trailing comment.
            // Avoid parsing every file that compares or reassigns owner.
            assignment: Regex::new(&format!(r"\}}\s*(?:[:/][^;]*?)?=\s*{start}\b"))?,
            package: Regex::new(&format!(r"(?m)^[ \t]*package\s+{start}\b"))?,
            pattern: Regex::new(&format!(
                r"\b{start}[ \t\r\n]*(?:[?!&]?\.|->)[ \t\r\n]*{end}\b"
            ))?,
        })
    }

    // Decide the evidence tier across all roots before consulting the page
    // cache. Exhausting a session must not promote comments to the next page.
    pub(super) fn scan(&self, files: &[PathBuf], index: usize, debug: bool) -> FileMatches {
        let hits: Vec<_> = files
            .par_iter()
            .filter_map(|path| {
                let source = RipgrepSearcher::read_source(path, debug).ok()?;
                let (tier, rows) = self.rows(path, &source)?;
                Some((path, tier, rows))
            })
            .collect();
        // An alternate operator on its own is a discovery query. Let
        // normal term ranking retain surrounding setup and consumers.
        // With a literal or binding, include verified alternate uses too.
        if hits.iter().all(|(_, tier, _)| *tier == Evidence::Alternate) {
            return FileMatches::new();
        }
        let best = hits.iter().map(|(_, tier, _)| *tier).max();
        hits.into_iter()
            .filter(|(_, tier, _)| Some(*tier) == best || *tier == Evidence::Alternate)
            .map(|(path, _, rows)| (path.clone(), HashMap::from([(index, rows)])))
            .collect()
    }

    fn rows(&self, path: &Path, source: &str) -> Option<(Evidence, HashSet<usize>)> {
        if !source.contains(self.member) || !source.contains(self.owner) {
            return None;
        }
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let mut matches = self.pattern.find_iter(source).peekable();
        let js = matches!(
            ext,
            "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts"
        );
        let binding = js && self.assignment.is_match(source);
        let package = ext == "go" && self.package.is_match(source);
        if matches.peek().is_none() && !binding && !package {
            return None;
        }
        let prose = matches!(ext, "md" | "mdx" | "rst" | "adoc" | "txt");
        let tree = if prose {
            None
        } else {
            super::file_processing::source_tree(
                path,
                source,
                ext,
                ext == "rs" && source.contains("test"),
            )
        };
        let mut rows = HashSet::new();
        let mut mentions = HashSet::new();
        let mut anchored = false;
        let mut offset = 0;
        let mut line = 1;
        for m in matches {
            if source[..m.start()].ends_with('$') || source[m.end()..].starts_with('$') {
                continue;
            }
            let breaks = m.as_str().bytes().filter(|&b| b == b'\n').count();
            if breaks > 1 {
                continue;
            }
            let span = tree.as_ref().and_then(|t| {
                t.root_node()
                    .named_descendant_for_byte_range(m.start(), m.end())
            });
            let literal = m.as_str() == self.literal;
            if !literal
                && !span.is_some_and(|n| {
                    is_access(n.kind())
                        && n.named_descendant_for_byte_range(m.end() - self.member.len(), m.end())
                            .is_some_and(|token| text(token, source) == self.member)
                })
            {
                continue;
            }
            line += source[offset..m.start()]
                .bytes()
                .filter(|&b| b == b'\n')
                .count();
            offset = m.start();
            anchored |= literal;
            if span.is_none_or(in_text) {
                mentions.insert(line);
            } else {
                rows.extend(line..=line + breaks);
            }
        }

        if let Some(tree) = tree {
            let root = tree.root_node();
            if binding {
                for m in self.assignment.find_iter(source) {
                    let Some(id) =
                        root.named_descendant_for_byte_range(m.end() - self.owner.len(), m.end())
                    else {
                        continue;
                    };
                    if text(id, source) == self.owner {
                        if let Some(field) = bound_field(id, self.member, source) {
                            anchored = true;
                            rows.extend([
                                field.start_position().row + 1,
                                id.start_position().row + 1,
                            ]);
                        }
                    }
                }
            }
            if package
                && rows.is_empty()
                && root.named_children(&mut root.walk()).any(|n| {
                    n.kind() == "package_clause"
                        && n.named_child(0)
                            .is_some_and(|p| text(p, source) == self.owner)
                })
            {
                for f in root
                    .named_children(&mut root.walk())
                    .filter(|f| f.kind() == "function_declaration")
                {
                    if let Some(name) = f
                        .child_by_field_name("name")
                        .filter(|id| text(*id, source) == self.member)
                    {
                        rows.insert(name.start_position().row + 1);
                    }
                }
                if !rows.is_empty() {
                    return Some((Evidence::Declaration, rows));
                }
            }
        }
        if !rows.is_empty() {
            Some((
                if anchored {
                    Evidence::Use
                } else {
                    Evidence::Alternate
                },
                rows,
            ))
        } else if !mentions.is_empty() {
            Some((Evidence::Mention, mentions))
        } else {
            None
        }
    }
}

// Return the property that binds this key. The local alias alone cannot
// establish which object supplied the value.
pub(super) fn bound_field<'a>(id: Node<'a>, member: &str, source: &str) -> Option<Node<'a>> {
    let d = id.parent()?;
    if d.kind() != "variable_declarator" || d.child_by_field_name("value") != Some(id) {
        return None;
    }
    let pattern = d.child_by_field_name("name")?;
    if pattern.kind() != "object_pattern" {
        return None;
    }
    let mut cursor = pattern.walk();
    for field in pattern.named_children(&mut cursor) {
        let key = match field.kind() {
            "object_assignment_pattern" | "pair_pattern" => field.named_child(0)?,
            "shorthand_property_identifier_pattern" => field,
            _ => continue,
        };
        if text(key, source) == member {
            return Some(field);
        }
    }
    None
}

pub(super) fn is_access(kind: &str) -> bool {
    matches!(
        kind,
        "member_expression"
            | "attribute"
            | "field_expression"
            | "selector_expression"
            | "field_access"
            | "method_invocation"
            | "member_access_expression"
            | "conditional_access_expression"
            | "navigation_expression"
            | "call"
            | "member_call_expression"
    )
}

fn in_text(span: Node) -> bool {
    for n in std::iter::successors(Some(span), |n| n.parent()) {
        let kind = n.kind();
        if is_access(kind) || matches!(kind, "interpolation" | "template_substitution") {
            return false;
        }
        if kind.contains("comment")
            || kind.contains("string")
            || matches!(kind, "regex" | "text_block" | "jsx_text")
        {
            return true;
        }
    }
    false
}
