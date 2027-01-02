//! Class evidence for direct method searches. The file scan only nominates
//! possible owners. Never expose these paths or count them as lexical hits.
use super::{class_name, named, related, text, unparenthesize};
use std::path::{Path, PathBuf};

// A possible header can disqualify an owner, never verify it. Include
// identifiers escaped in JS, line continuations in Python and comments
// between tokens. Bound lookahead on malformed or generated source.
pub(in crate::search) fn possible_class(source: &str, name: &str) -> bool {
    if !source.contains(name) && !source.contains(r"\u") {
        return false;
    }
    let ident = |c: char| c == '_' || c == '$' || c.is_alphanumeric();
    let space = |c: char| c.is_whitespace() || c == '\u{feff}';
    source.match_indices("class").any(|(pos, keyword)| {
        let before = &source[..pos];
        if before.ends_with(ident) {
            return false;
        }
        let tail = &source[pos + keyword.len()..];
        if tail.starts_with(ident) {
            return false;
        }
        let mut header = tail.trim_start_matches(space);
        let mut remaining = 256;
        while header.starts_with("/*") || header.starts_with("//") {
            let comment = &header[2..];
            let end = if header.starts_with("/*") {
                comment
                    .as_bytes()
                    .windows(2)
                    .take(remaining)
                    .position(|pair| pair == b"*/")
                    .map(|end| end + 2)
            } else {
                comment
                    .char_indices()
                    .take(remaining)
                    .find(|(_, c)| matches!(c, '\r' | '\n' | '\u{2028}' | '\u{2029}'))
                    .map(|(end, _)| end)
            };
            let Some(end) = end else { return true };
            remaining = remaining.saturating_sub(end + 2);
            header = comment[end..].trim_start_matches(space);
        }
        if header.starts_with("\\\n") || header.starts_with("\\\r") {
            return true;
        }
        // The inner name of a class expression is optional and may
        // differ from its binding. Require a nearby assignment to the
        // requested name, even in a file containing many other classes.
        let lhs = before.trim_end();
        if (lhs.ends_with(['=', '(']) || lhs.ends_with("*/")) && assigned_to(lhs, name) {
            return true;
        }
        if header.len() == tail.len() {
            return false;
        }
        let rest = header.trim_start_matches(ident);
        let prefix = &header[..header.len() - rest.len()];
        if rest.starts_with(r"\u") {
            return name.starts_with(prefix);
        }
        prefix == name && !rest.starts_with('.')
    })
}

// Check just the binding next to the expression. A colon in a
// parameter, object literal or nested TS type is not a binding boundary.
fn assigned_to(before: &str, name: &str) -> bool {
    let start = before.char_indices().rev().nth(255).map_or(0, |(i, _)| i);
    let mut prefix = &before[start..];
    loop {
        prefix = prefix.trim_end().trim_end_matches('(').trim_end();
        if !prefix.ends_with("*/") {
            break;
        }
        let Some((left, _)) = prefix.rsplit_once("/*") else {
            return false;
        };
        prefix = left;
    }
    let Some(binding) = prefix.strip_suffix('=') else {
        return false;
    };
    let ident = |c: char| c == '_' || c == '$' || c.is_alphanumeric();
    if binding
        .trim_end()
        .strip_suffix(name)
        .is_some_and(|left| !left.ends_with(ident))
    {
        return true;
    }
    // A type annotation belongs to a variable declaration. Do not
    // accidentally consume an earlier assignment on a previous line.
    binding.rmatch_indices(name).any(|(at, _)| {
        let annotation = binding[at + name.len()..].trim_start();
        let left = &binding[..at];
        annotation.starts_with(':')
            && !annotation
                .match_indices('=')
                .any(|(i, _)| !annotation[i + 1..].starts_with('>'))
            && !left.ends_with(ident)
            && matches!(
                left.trim_end().rsplit(|c: char| !ident(c)).next(),
                Some("const" | "let" | "var")
            )
    })
}

// Tree-sitter preserves escapes in JavaScript identifiers. Decode the
// fixed-width escapes and keep undecidable spellings as possible rivals.
fn same_name(raw: &str, name: &str) -> bool {
    raw == name
        || (raw.contains(r"\u")
            && serde_json::from_str::<String>(&format!("\"{raw}\""))
                .map_or(true, |decoded| decoded == name))
}

fn competitor(path: &Path, name: &str) -> Option<bool> {
    let (source, tree) = related::parse(path)?;
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }
    let mut todo = vec![root];
    while let Some(node) = todo.pop() {
        match node.kind() {
            "class_definition" | "class_declaration" | "abstract_class_declaration" | "class" => {
                if class_name(node, &source).is_some_and(|id| same_name(id, name)) {
                    return Some(true);
                }
            }
            "variable_declarator" | "assignment_expression" => {
                let (left, right) = if node.kind() == "variable_declarator" {
                    ("name", "value")
                } else {
                    ("left", "right")
                };
                if node.child_by_field_name(left).is_some_and(|lhs| {
                    lhs.kind() == "identifier" && same_name(text(lhs, &source), name)
                }) && node
                    .child_by_field_name(right)
                    .and_then(unparenthesize)
                    .is_some_and(|v| v.kind() == "class")
                {
                    return Some(true);
                }
            }
            _ => {}
        }
        todo.extend(named(node));
    }
    Some(false)
}

// Do not reopen anything on an uncontested lookup. At most four plausible
// files can be disambiguated, each subject to the related-source limit.
// A parse failure or excess candidates must never prove uniqueness.
pub(super) fn unique<'a>(paths: impl Iterator<Item = &'a PathBuf>, name: &str) -> Option<&'a Path> {
    const MAX_RIVALS: usize = 4;
    let mut files: Vec<_> = paths.take(MAX_RIVALS + 1).map(PathBuf::as_path).collect();
    match files.as_slice() {
        [] => None,
        [only] => Some(*only),
        _ if files.len() > MAX_RIVALS => None,
        _ => {
            files.sort_unstable();
            let mut found = None;
            for path in files {
                if competitor(path, name)? && found.replace(path).is_some() {
                    return None;
                }
            }
            found
        }
    }
}
