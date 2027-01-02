//! Short follow-up queries can name several independent definitions. Preserve
//! exact spellings before term splitting loses their declaration boundaries.
use super::*;
use support::{range, text};

fn declaration<'a>(node: Node, src: &'a str) -> Option<&'a str> {
    let inner = support::unwrap_declaration(node);
    match inner.kind() {
        "macro_definition" | "trait_item" | "interface_declaration" => {
            Some(text(inner.child_by_field_name("name")?, src))
        }
        _ => support::declaration(node, src).map(|d| d.0),
    }
}

fn live(file: &EarlyRankResult, (lo, hi): (usize, usize)) -> bool {
    file.match_info.content_matches.values().any(|lines| {
        lines
            .get(lines.partition_point(|n| *n < lo))
            .is_some_and(|n| *n <= hi)
    })
}

// Two requested definitions can be independent. When one calls a free
// function with the other's name, though, a spelling match must not undo
// the import resolver's rejection of a shadowed or reassigned binding.
fn unresolved_call(caller: &Candidate, target: &Candidate, allowed: &HashSet<PathBuf>) -> bool {
    if caller.path == target.path || !target.owner.is_empty() || !caller.code.contains(&target.name)
    {
        return false;
    }
    caller
        .with_body(|body, src| {
            // The scope-aware call list deliberately excludes locals and
            // parameters. Check syntax first so those cannot bypass the veto.
            let mut pending = vec![body];
            let mut cursor = body.walk();
            let mut rows = HashSet::new();
            let mut quoted_call = false;
            let mut referenced = false;
            while let Some(node) = pending.pop() {
                if matches!(node.kind(), "string" | "string_fragment" | "comment") {
                    // A call shown only as text cannot establish a dependency
                    // on the selected export. Keep real callback references.
                    let value = text(node, src);
                    quoted_call |= value.match_indices(&target.name).any(|(i, name)| {
                        !value[..i].ends_with(|c: char| c.is_alphanumeric() || c == '_' || c == '$')
                            && value[i + name.len()..].trim_start().starts_with('(')
                    });
                    continue;
                }
                referenced |= node.kind() == "identifier" && text(node, src) == target.name;

                if super::super::search_output::is_function(node.kind()) {
                    continue;
                }
                if let Some(f) = node.child_by_field_name("function") {
                    if f.kind() == "identifier" && text(f, src) == target.name {
                        rows.insert(f.start_position().row);
                    }
                }
                pending.extend(node.named_children(&mut cursor));
            }
            if rows.is_empty() {
                return Some(quoted_call && !referenced);
            }
            if selector::connected::import_site(caller, target, allowed).is_some() {
                return Some(false);
            }
            // Default and separate ES exports require the full resolver.
            if !caller
                .imported
                .iter()
                .any(|&i| caller.calls[i].0 == target.name)
            {
                return Some(true);
            }
            let imports =
                related::delegates(&caller.path, src, body.parent()?, rows, allowed, false, &[]);
            Some(!imports.iter().any(|hit| {
                Path::new(&hit.file) == target.path.as_path() && hit.lines == target.lines
            }))
        })
        .unwrap_or(false)
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    pool: &[&EarlyRankResult],
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) {
    let [q] = options.queries else { return };
    let limit = options.max_results.unwrap_or(usize::MAX).min(out.len() + 3);
    if out.is_empty()
        || out.len() >= limit
        || options.dry_run
        || options.exact
        || options.no_merge
        || options.reranker != "bm25"
        || q.len() > 256
    {
        return;
    }
    let words: Vec<_> = q.split_whitespace().collect();
    if !(2..=6).contains(&words.len()) || !words.iter().all(|w| pair::operand(w)) {
        return;
    }
    let names: Vec<_> = words.into_iter().filter(|n| pair::distinctive(n)).collect();
    if names.len() < 2 || names.iter().all(|n| *n == names[0]) {
        return;
    }
    let visible: Vec<_> = docs
        .iter()
        .filter(|d| {
            out.iter()
                .any(|r| r.lines == d.lines && Path::new(&r.file) == d.path.as_path())
        })
        .collect();
    let mut units = Vec::new();
    let mut imports = HashMap::<&str, Option<(PathBuf, bool)>>::new();
    let mut occurrences = HashMap::<String, usize>::new();
    for file in pool.iter().take(CANDIDATE_FILES) {
        let path = &file.path;
        if !allowed.contains(path) || is_test_file(path) {
            continue;
        }
        let Some((src, tree)) = related::parse(path) else {
            continue;
        };
        let root = tree.root_node();
        if root.has_error() {
            continue;
        }
        let Some(lang) = path
            .extension()
            .and_then(|e| e.to_str())
            .and_then(get_language_impl)
        else {
            continue;
        };
        let js = matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("js" | "ts" | "jsx" | "tsx" | "mjs")
        );
        if js && src.contains("import") && names.iter().any(|n| src.contains(n)) {
            // Record unresolved imports too. Otherwise a package import can
            // silently pick up an unrelated same-spelling local declaration.
            let bindings = related::resolve(path, allowed, root, &src);
            for clause in root
                .named_children(&mut root.walk())
                .filter(|n| n.kind() == "import_statement")
                .filter_map(|n| n.named_child(0).filter(|c| c.kind() == "import_clause"))
            {
                for word in
                    text(clause, &src).split(|c: char| !c.is_alphanumeric() && c != '_' && c != '$')
                {
                    let Some(&name) = names.iter().find(|&&n| n == word) else {
                        continue;
                    };
                    let target = bindings
                        .iter()
                        .find(|b| b.local == name && (b.symbol == "default" || b.symbol == name))
                        .map(|b| (b.file.clone(), b.symbol == "default"));
                    imports
                        .entry(name)
                        .and_modify(|prior| {
                            if *prior != target {
                                *prior = None;
                            }
                        })
                        .or_insert(target);
                }
            }
        }
        for node in root.named_children(&mut root.walk()) {
            let default = js
                && node.kind() == "export_statement"
                && node
                    .children(&mut node.walk())
                    .any(|n| n.kind() == "default");
            let name = declaration(node, &src).filter(|n| names.contains(n));
            if !default && name.is_none() {
                continue;
            }
            // Even a hidden or oversized declaration counts for ambiguity.
            if let Some(id) = name {
                let seen = occurrences.entry(id.to_owned()).or_default();
                *seen += 1;
                if *seen > 1 && !default {
                    continue;
                }
            }
            let span = range(node);
            if let Some(id) = name {
                // Count a same-named method for ambiguity even when it
                // cannot be included. A method needs a visible invocation
                // and a second visible declaration on the same receiver.
                if visible.iter().any(|d| d.name == id) {
                    continue;
                }
                if node.kind() == "method_declaration" {
                    if !docs.iter().any(|d| {
                        d.path.as_path() == path
                            && d.lines == span
                            && d.linkable
                            && !d.ambiguous
                            && !d.owner.is_empty()
                            && visible
                                .iter()
                                .any(|v| v.path.parent() == path.parent() && v.owner == d.owner)
                            && visible.iter().any(|v| {
                                v.path.parent() == path.parent()
                                    && v.calls
                                        .iter()
                                        .any(|(name, member, _)| *member && name == id)
                                    && (v.path.as_path() == path
                                        || !path.extension().is_some_and(|ext| ext == "go")
                                        || related::peer::go_method(
                                            &v.path, v.lines, path, span, allowed, false,
                                        ))
                            })
                    }) {
                        continue;
                    }
                } else if !default
                    && support::declaration(node, &src)
                        .is_some_and(|(_, kind)| kind == support::Kind::Delegate)
                    && out.iter().any(|r| {
                        r.code
                            .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '$')
                            .any(|w| w == id)
                    })
                {
                    // A parameter or local can have the same spelling.
                    // Leave visible uses to the scope-aware call resolver.
                    continue;
                }
            }
            let hit = if live(file, span) && !explicit::pending_except(out, path, span, |_| false) {
                exports::snippet(path, &src, node, node)
                    .filter(|_| navigation::test_free(&tree, &src, lang.as_ref(), span))
            } else {
                None
            };
            units.push((path, name.map(str::to_owned), default, hit));
        }
    }
    let mut remaining = 900;
    for name in names {
        if out.len() >= limit {
            break;
        }
        if occurrences.get(name).is_some_and(|&n| n > 1) {
            continue;
        }
        let mut matches = units
            .iter()
            .filter(|(path, id, default, _)| match imports.get(name) {
                Some(None) => false,
                Some(Some((target, true))) => *default && target == *path,
                Some(Some((target, false))) => {
                    !*default && target == *path && id.as_deref() == Some(name)
                }
                None => id.as_deref() == Some(name),
            });
        let Some((path, _, _, Some(hit))) = matches.next() else {
            continue;
        };
        if matches.next().is_some()
            || out
                .iter()
                .any(|h| h.file == hit.file && h.lines.0 <= hit.lines.1 && hit.lines.0 <= h.lines.1)
        {
            continue;
        }
        if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("js" | "ts" | "jsx" | "tsx" | "mjs" | "cjs")
        ) && docs
            .iter()
            .find(|d| d.path.as_path() == path.as_path() && d.lines == hit.lines)
            .is_some_and(|caller| {
                visible
                    .iter()
                    .any(|target| unresolved_call(caller, target, allowed))
            })
        {
            continue;
        }
        let cost = count_block_tokens(&hit.code);
        if cost <= remaining && fits_page(out, None, &hit.code, options) {
            remaining -= cost;
            out.push(hit.clone());
        }
    }
}

// Two literal declarations already answer a pair query. Suppress unrelated
// partial spellings, but keep bindings, call edges and optional reads.
pub(super) fn trim_pair(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
) {
    let [q] = options.queries else { return };
    let Some(names) = pair::names(q) else { return };
    if options.dry_run
        || options.exact
        || options.no_merge
        || options.reranker != "bm25"
        || !names.iter().all(|&name| {
            pair::distinctive(name)
                && docs.iter().any(|d| {
                    !d.test
                        && d.name == name
                        && out.iter().any(|h| {
                            h.file == d.path.to_string_lossy()
                                && h.lines == d.lines
                                && h.code.contains(name)
                        })
                })
        })
    {
        return;
    }
    // Related can include unlabelled helpers. Only remove a callable if
    // none of the other visible definitions even mentions it. This keeps
    // indirect chains, including references passed as callbacks.
    let mut referenced = HashMap::new();
    for (index, hit) in out.iter().enumerate() {
        for word in hit
            .code
            .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '$')
            .filter(|s| !s.is_empty())
        {
            referenced
                .entry(word.to_owned())
                .and_modify(|i| {
                    if *i != index {
                        *i = usize::MAX;
                    }
                })
                .or_insert(index);
        }
    }
    let mut position = 0;
    out.retain(|h| {
        let i = position;
        position += 1;
        h.context_role != Some(ContextRole::Related)
            || h.call_site.is_some()
            || !h.deferred_reads.is_empty()
            || h.owner_resolution.is_some()
            || !docs.iter().any(|d| {
                d.path.as_path() == Path::new(&h.file)
                    && h.lines == d.lines
                    && referenced.get(d.name.trim_start_matches('.')) == Some(&i)
            })
            || h.code
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|s| names.contains(&s))
    });
}
