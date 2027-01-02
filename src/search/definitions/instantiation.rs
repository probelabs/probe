//! A declaration can hide the arguments that instantiate it. Supplement
//! only already selected files, using direct module-scope syntax.
use super::*;
use support::{range, text};

struct Binding<'a> {
    score: usize,
    invocation: Option<Node<'a>>,
    definition: Option<Node<'a>>,
}

// Outer attributes are siblings, potentially separated by comments.
pub(super) fn conditional(stmt: Node, src: &str) -> bool {
    matches!(
        stmt.parent().map(|n| n.kind()),
        Some("source_file" | "declaration_list")
    ) && std::iter::successors(stmt.prev_named_sibling(), |n| n.prev_named_sibling())
        .take_while(|n| {
            matches!(
                n.kind(),
                "attribute_item" | "line_comment" | "block_comment"
            )
        })
        .filter(|n| n.kind() == "attribute_item")
        .any(|n| {
            let Some(attr) = n.named_child(0).and_then(|a| a.named_child(0)) else {
                return true;
            };
            let path = text(attr, src);
            matches!(path, "cfg" | "cfg_attr")
                || path.rsplit("::").next().is_some_and(|s| s.trim() == "test")
        })
}

fn select<'a>(root: Node<'a>, src: &str, names: &[&str]) -> Option<Binding<'a>> {
    if root.has_error()
        || root.named_child_count() > 2048
        || (root.kind() == "source_file" && macro_links::gated_file(root, src))
    {
        return None;
    }
    let mut macros = HashMap::new();
    let mut best: Option<Binding> = None;
    for stmt in root.named_children(&mut root.walk()) {
        let gated = conditional(stmt, src);
        if stmt.kind() == "macro_definition" {
            let name = text(stmt.child_by_field_name("name")?, src);
            // A conditional redefinition can shadow an unconditional one.
            // Abstain for this spelling without suppressing other macros.
            macros
                .entry(name)
                .and_modify(|d| *d = None)
                .or_insert((!gated).then_some(stmt));
            continue;
        }
        if gated {
            continue;
        }
        let (lo, hi) = range(stmt);
        if hi - lo >= 6 || stmt.byte_range().len() > 600 {
            continue;
        }
        let call = match stmt.kind() {
            "expression_statement" => stmt.named_child(0)?,
            "macro_invocation" => stmt,
            _ => continue,
        };
        let mut hits = HashSet::new();
        let mut definition = None;
        match call.kind() {
            "call_expression" | "call" => {
                let fun = call.child_by_field_name("function")?;
                let name = text(fun, src);
                if fun.kind() != "identifier" || !names.contains(&name) {
                    continue;
                }
                hits.insert(name);
                // Match direct keyword arguments or object keys, never
                // string content, nested callbacks or computed names.
                let args = call.child_by_field_name("arguments")?;
                for arg in args.named_children(&mut args.walk()) {
                    if arg.kind() == "keyword_argument" {
                        hits.insert(text(arg.child_by_field_name("name")?, src));
                    } else if arg.kind() == "object" {
                        for pair in arg.named_children(&mut arg.walk()) {
                            if let Some(key) = pair
                                .child_by_field_name("key")
                                .filter(|n| n.kind() == "property_identifier")
                            {
                                hits.insert(text(key, src));
                            }
                        }
                    }
                }
            }
            "macro_invocation" => {
                let name = text(call.child_by_field_name("macro")?, src);
                let Some(&Some(body)) = macros.get(name) else {
                    continue;
                };
                let (start, end) = range(body);
                if end - start >= 13
                    || body.byte_range().len() > 1200
                    || macro_links::gated_body(body, src)
                {
                    continue;
                }
                definition = Some(body);
                hits.insert(name);
                for node in call
                    .named_children(&mut call.walk())
                    .filter(|n| n.kind() == "token_tree")
                {
                    for arg in node.named_children(&mut node.walk()) {
                        if matches!(arg.kind(), "identifier" | "primitive_type") {
                            hits.insert(text(arg, src));
                        }
                    }
                }
            }
            _ => continue,
        }
        hits.retain(|s| names.contains(s));
        if hits.len() < 2 || !hits.iter().any(|s| pair::distinctive(s)) {
            continue;
        }
        match &mut best {
            Some(old) if old.score > hits.len() => continue,
            Some(old) if old.score == hits.len() => {
                // Multiple instantiations can share a template. Preserve
                // that implementation without guessing a concrete type.
                old.invocation = None;
                if old.definition != definition {
                    old.definition = None;
                }
            }
            _ => {
                best = Some(Binding {
                    score: hits.len(),
                    invocation: Some(stmt),
                    definition,
                })
            }
        }
    }
    best.filter(|b| b.invocation.is_some() || b.definition.is_some())
}

// These auxiliary paths only handle a short, unqualified list of names.
// Keep operators, usage searches and explicit ranking on their own paths.
pub(in crate::search) fn operands<'a>(options: &SearchOptions<'a>) -> Option<Vec<&'a str>> {
    let [q] = options.queries else { return None };
    if options.dry_run
        || options.exact
        || options.files_only
        || options.no_merge
        || options.reranker != "bm25"
        || q.len() > 256
    {
        return None;
    }
    let names: Vec<_> = q.split_whitespace().collect();
    ((2..=6).contains(&names.len())
        && names.iter().all(|s| pair::operand(s))
        && names.iter().any(|s| pair::distinctive(s)))
    .then_some(names)
}

// Each independently delivered block is charged separately by the limiter.
pub(super) fn cost(
    out: &[SearchResult],
    extra: &[SearchResult],
    options: &SearchOptions<'_>,
) -> Option<usize> {
    let blocks = || out.iter().chain(extra);
    let tokens = |r: &SearchResult| count_block_tokens(&r.code);
    if options
        .max_results
        .is_some_and(|n| out.len() + extra.len() > n)
        || options
            .max_bytes
            .is_some_and(|n| blocks().map(|r| r.code.len()).sum::<usize>() > n)
        || options
            .max_tokens
            .is_some_and(|n| blocks().map(tokens).sum::<usize>() > n)
    {
        return None;
    }
    Some(extra.iter().map(tokens).sum())
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) {
    let Some(names) = operands(options) else {
        return;
    };
    let limit = options.max_results.unwrap_or(usize::MAX);
    if out.is_empty() || out.len() >= limit {
        return;
    }
    let mut seen = HashSet::new();
    let mut files = 0;
    let mut remaining = 360;
    // Some files contain only interfaces and macro expansions. They may
    // be shown on the page without contributing a ranked function.
    let visible: Vec<_> = out
        .iter()
        .map(|r| PathBuf::from(&r.file))
        .filter(|path| allowed.contains(path) && !is_test_file(path) && seen.insert(path.clone()))
        .take(8)
        .collect();
    for path in &visible {
        if files >= 2 || out.len() >= limit {
            break;
        }
        let Some(ext @ ("js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" | "py" | "rs")) =
            path.extension().and_then(|e| e.to_str())
        else {
            continue;
        };
        let parsed;
        let cached = docs.iter().find(|d| !d.test && d.path.as_path() == path);
        let (src, tree) = if let Some(doc) = cached {
            let Some(snapshot) = doc.snapshot() else {
                continue;
            };
            snapshot
        } else {
            let Some(snapshot) = related::parse(path) else {
                continue;
            };
            parsed = snapshot;
            &parsed
        };
        let Some(binding) = select(tree.root_node(), src, &names) else {
            continue;
        };
        let Some(lang) = get_language_impl(ext) else {
            continue;
        };
        let mut extra = Vec::new();
        for node in [binding.definition, binding.invocation]
            .into_iter()
            .flatten()
        {
            let span = range(node);
            if out
                .iter()
                .any(|r| Path::new(&r.file) == path && r.lines.0 <= span.1 && r.lines.1 >= span.0)
                || explicit::pending_except(out, path, span, |_| false)
            {
                continue;
            }
            let last = node
                .next_named_sibling()
                .filter(|n| n.kind() == "empty_statement" && range(*n).0 == span.1)
                .unwrap_or(node);
            let Some(hit) = exports::snippet(path, src, node, last)
                .filter(|_| test_free(tree, src, lang.as_ref(), span))
            else {
                extra.clear();
                break;
            };
            if crate::search::search_output::prepared_lines(&hit).any(|(row, _)| row.is_none()) {
                extra.clear();
                break;
            }
            extra.push(hit);
        }
        if extra.is_empty() || out.len() + extra.len() > limit {
            continue;
        }
        if let Some(cost) = cost(out, &extra, options).filter(|&n| n <= remaining) {
            remaining -= cost;
            files += 1;
            out.extend(extra);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chosen<'a>(ext: &str, src: &'a str, words: &[&str]) -> Vec<&'a str> {
        let tree = get_or_parse_tree_pooled(&format!("example.{ext}"), src, ext).unwrap();
        assert!(!tree.root_node().has_error());
        let Some(hit) = select(tree.root_node(), src, words) else {
            return vec![];
        };
        [hit.definition, hit.invocation]
            .into_iter()
            .flatten()
            .map(|n| text(n, src))
            .collect()
    }

    #[test]
    fn settings_require_a_direct_call_and_an_actual_key() {
        let words = ["createPool", "timeout"];
        assert_eq!(chosen("cjs", "createPool({timeout: 10});", &words).len(), 1);
        let src = "createPool({timeout: 10});";
        assert_eq!(chosen("js", src, &words), [src]);
        let src = "createPool(timeout=10)";
        assert_eq!(chosen("py", src, &words), [src]);
        for other in [
            "createPool({other: 'timeout'});",
            "obj.createPool({timeout: 1});",
            "createPool({other: {timeout: 1}});",
            "function run() { createPool({timeout: 3}); }",
            "createPool({timeout: 1});\ncreatePool({timeout: 2});",
        ] {
            assert!(chosen("js", other, &words).is_empty(), "{other}");
        }
    }

    #[test]
    fn conditional_macros_are_excluded_before_tie_breaking() {
        let template = "macro_rules! register { ($name:ident, $t:ty) => {}; }";
        let src = format!("{template}\n#[cfg(test)]\n// internal\nregister!(ReadValue, i64);");
        let terms = ["register", "ReadValue"];
        assert!(chosen("rs", &src, &terms).is_empty());
        let src = format!("{src}\nregister!(ReadValue, u32);");
        let result = chosen("rs", &src, &terms);
        assert_eq!(result.len(), 2);
        assert!(result[1].contains("u32"));
        assert!(chosen("rs", &format!("#[cfg(test)]\n{src}"), &terms).is_empty());
    }

    #[test]
    fn conditional_redefinition_invalidates_only_its_name() {
        let src = r#"macro_rules! register { ($name:ident, $t:ty) => {}; }
#[cfg(feature = "alt")]
macro_rules! register { ($name:ident, $t:ty) => { other!($name); }; }
register!(ReadValue, u32);
macro_rules! define { ($name:ident, $t:ty) => {}; }
define!(WriteValue, u64);"#;
        assert!(chosen("rs", src, &["register", "ReadValue"]).is_empty());
        assert_eq!(chosen("rs", src, &["define", "WriteValue"]).len(), 2);
    }

    #[test]
    fn tied_types_share_only_the_local_macro_implementation() {
        let template = "macro_rules! register { ($name:ident, $t:ty) => {}; }";
        let src = format!("{template}\nregister!(ReadValue, u32);\nregister!(ReadValue, i64);");
        assert_eq!(chosen("rs", &src, &["register", "ReadValue"]), [template]);
        let selected = chosen("rs", &src, &["register", "ReadValue", "i64"]);
        assert_eq!(selected.len(), 2);
        assert!(selected[1].contains("i64"));
        assert!(chosen(
            "rs",
            "register!(ReadValue, u32);",
            &["register", "ReadValue"]
        )
        .is_empty());
    }
}
