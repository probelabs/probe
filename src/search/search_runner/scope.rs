//! Diagnostics for an empty file scope. Never silently widen the search.
use super::{file_list_cache, normalize_language_alias, SearchOptions};
use std::path::Path;

/// Implicit joins and explicit OR share an AST node. Only allow Boolean
/// content in one flat group or before a separate trailing file operand.
fn literal_file_operand(query: &str) -> Option<&str> {
    let query = query.trim();
    let (terms, mut target) = match query.rsplit_once(char::is_whitespace) {
        Some((terms, filter)) if filter.contains(':') => (terms.trim_end(), Some(filter)),
        _ if query.ends_with(')') => {
            let (filter, group) = query.split_once(char::is_whitespace)?;
            (group.trim_start(), Some(filter))
        }
        _ => (query, None),
    };
    let allow_boolean = target.is_some();
    let terms = if allow_boolean && terms.starts_with('(') {
        terms.strip_prefix('(')?.strip_suffix(')')?
    } else {
        terms
    };
    let mut content = false;
    for word in terms.split_whitespace() {
        if word.contains(':') {
            if target.replace(word).is_some() {
                return None;
            }
        } else if allow_boolean
            && content
            && (word.eq_ignore_ascii_case("AND") || word.eq_ignore_ascii_case("OR"))
        {
            // Require another content word. Never advise on "name OR path:pkg".
            content = false;
        } else {
            let word = word.trim_end_matches([',', '.', '?']);
            // The SDK quotes compound identifiers in otherwise plain
            // questions. Accept a single name, never quoted paths or globs.
            let flag = word.strip_prefix("--");
            let quoted = word.strip_prefix('"').and_then(|s| s.strip_suffix('"'));
            let name = flag.or(quoted).unwrap_or(word);
            if name.is_empty()
                || !name
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '_' || (c == '-' && flag.is_some()))
                || matches!(name.to_ascii_uppercase().as_str(), "AND" | "OR" | "NOT")
                || quoted.is_some_and(super::super::filters::is_filename_like)
            {
                return None;
            }
            content = true;
        }
    }
    let (field, value) = target?.split_once(':')?;
    (content && matches!(field, "path" | "file")).then_some(value)
}

/// Consult the searchable inventory already cached by the scan. Only suggest
/// replacing one literal file pattern if that pattern selected no files and
/// the alternative would select at least one. Never inspect excluded trees.
pub fn empty_scope_hint(options: &SearchOptions<'_>) -> Option<String> {
    let [query] = options.queries else {
        return None;
    };
    if options.exact || options.files_only || options.dry_run || !query.contains(':') {
        return None;
    }
    let value = literal_file_operand(query)?;
    let rooted = value.starts_with("./");
    let value = value.strip_prefix("./").unwrap_or(value);
    let directory_only = value.ends_with('/');
    let value = value.strip_suffix('/').unwrap_or(value);
    if !plain_path(value) {
        return None;
    }
    let root = options.path;
    if !root.is_dir() {
        return None;
    }
    let inventory = file_list_cache::get_file_list_by_language(
        root,
        options.allow_tests,
        options.custom_ignores,
        options.language.map(normalize_language_alias),
        options.no_gitignore,
    )
    .ok()?;
    let pattern = Path::new(value);
    let mut directory = false;
    let mut nested = false;
    let mut basename = None;
    let mut matches = 0;
    for file in &inventory.files {
        let Ok(relative) = file.strip_prefix(root) else {
            continue;
        };
        if relative == pattern {
            return None;
        }
        directory |= relative.starts_with(pattern);
        // A bare dir: operand matches a directory component at any depth.
        // Never reinterpret an explicit root or a multi-component path.
        if !rooted && !directory && !nested && !value.contains('/') {
            nested = relative.parent().is_some_and(|parent| {
                parent
                    .iter()
                    .any(|component| component == pattern.as_os_str())
            });
        }
        // filename: also matches ASCII case variants. Only name a
        // location when the suggested retry selects one file.
        if !directory_only
            && relative
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case(pattern.as_os_str()))
        {
            matches += 1;
            if relative.file_name() == Some(pattern.as_os_str()) {
                basename = Some(relative);
            }
        }
    }
    if directory {
        Some(format!(
            "No files match the literal path. To search this directory, use path:{value}/**/*"
        ))
    } else if let Some(file) = basename {
        if let Some(path) = file.to_str().filter(|_| matches == 1) {
            #[cfg(windows)]
            let path = &path.replace('\\', "/");
            if plain_path(path) {
                return Some(format!("No file matches at the search root. Found {path}. To search by name, use filename:{value}"));
            }
        }
        Some(format!("No file matches at the search root. To match this name in subdirectories, use filename:{value}"))
    } else if nested {
        Some(format!(
            "No files match the literal path. To search directories named {value}, use dir:{value}"
        ))
    } else {
        None
    }
}

// Inventory entries are untrusted too. Show only a single plain operand.
fn plain_path(value: &str) -> bool {
    value.len() <= 180
        && value.split('/').all(|s| {
            !matches!(s, "" | "." | "..")
                && s.chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
        })
}

/// Filename matching uses subwords. Never satisfy a quoted phrase by
/// finding just one of its words in a relative path.
pub(super) fn path_terms(
    plan: &crate::search::query::QueryPlan,
) -> std::borrow::Cow<'_, std::collections::HashMap<String, usize>> {
    use crate::search::elastic_query::Expr;
    let mut terms = std::borrow::Cow::Borrowed(&plan.term_indices);
    if !plan.required_terms_indices.is_empty() {
        let mut stack = vec![&plan.ast];
        while let Some(expr) = stack.pop() {
            match expr {
                Expr::Term {
                    exact: true,
                    lowercase_keywords,
                    ..
                } => {
                    for key in lowercase_keywords {
                        terms.to_mut().remove(key);
                    }
                }
                Expr::And(left, right) | Expr::Or(left, right) => {
                    stack.extend([left.as_ref(), right.as_ref()])
                }
                _ => {}
            }
        }
    }
    terms
}
