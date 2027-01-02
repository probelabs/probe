//! Rank declarations already admitted by a two-term Boolean search. The
//! operands are hints about ownership, never evidence that a call resolves.
use super::super::*;

// Look up exact declaration locations in the existing syntax tree. Avoid
// walking and scoring every unrelated function just to order lexical hits.
pub(in crate::search::definitions) fn nodes<'t>(
    root: Node<'t>,
    src: &str,
    name: &str,
) -> Vec<Node<'t>> {
    let mut out = Vec::new();
    for (i, _) in src.match_indices(name).take(1024) {
        let end = i + name.len();
        let Some(id) = root.named_descendant_for_byte_range(i, end) else {
            continue;
        };
        if id.byte_range() != (i..end) {
            continue;
        }
        if let Some(node) = std::iter::successors(id.parent(), |n| n.parent())
            .take(6)
            .find(|&n| {
                function_name(n).is_some_and(|f| {
                    f == id || (f.kind() == "qualified_identifier" && f.end_byte() == end)
                })
            })
        {
            out.push(node);
            if out.len() == 64 {
                break;
            }
        }
    }
    out
}

fn query<'a>(options: &SearchOptions<'a>) -> Option<&'a str> {
    let [query] = options.queries else {
        return None;
    };
    if query.len() > 2048
        || options.lsp
        || options.exact
        || options.no_merge
        || options.files_only
        || options.dry_run
        || options.reranker != "bm25"
        || options.max_bytes.is_some()
        || options.max_results.is_some()
    {
        return None;
    }
    Some(query)
}

pub(in crate::search) fn pair_name<'a>(options: &SearchOptions<'a>) -> Option<(&'a str, &'a str)> {
    let [scope, name] = pair::identifiers(query(options)?)?;
    scope
        .starts_with(char::is_uppercase)
        .then_some((scope, name))
}

// A pair also matches each term separately. Give both spellings together
// priority in the two usage slots following a complete family.
pub(in crate::search) fn prefer_uses(options: &SearchOptions<'_>, hits: &mut [SearchResult]) {
    if let Some((scope, name)) = pair_name(options) {
        let n = hits.len().min(retrieval::SCAN_FILES);
        hits[..n].sort_by_cached_key(|h| !(h.code.contains(scope) && h.code.contains(name)));
    }
}

pub(in crate::search) fn promote(
    options: &SearchOptions<'_>,
    files: &[EarlyRankResult],
    hits: &mut [SearchResult],
) -> Option<Vec<SearchResult>> {
    let mut words = query(options)?.split_whitespace();
    let a = words.next()?;
    let next = words.next()?;
    let b = if next == "AND" { words.next()? } else { next };
    if words.next().is_some() || !pair::operand(a) || !pair::operand(b) || a == b {
        return None;
    }
    let (scope, name) = if a.starts_with(char::is_uppercase) {
        (a, b)
    } else if b.starts_with(char::is_uppercase) {
        (b, a)
    } else {
        return None;
    };
    let n = retrieval::SCAN_FILES.min(hits.len());
    let prefix = &mut hits[..n];
    let selected = select(options, files, prefix, scope, name, false)?;
    let mut order = vec![usize::MAX; prefix.len()];
    for (k, (pos, _)) in selected.iter().enumerate() {
        order[*pos] = k;
    }
    for (h, k) in prefix.iter_mut().zip(order) {
        h.rank = Some(k);
    }
    prefix.sort_by_key(|h| h.rank);
    for (i, h) in prefix.iter_mut().enumerate() {
        h.rank = Some(i + 1);
    }
    Some(selected.into_iter().map(|(_, method)| method).collect())
}

// On a literal retry, only expand enclosing methods of admitted uses.
// Never replace or reorder calls or claim a resolved declaration.
pub(in crate::search) fn enclosing(
    options: &SearchOptions<'_>,
    files: &[EarlyRankResult],
    hits: &[SearchResult],
) -> Option<Vec<SearchResult>> {
    let m = qualified::member(query(options)?)?;
    let selected = select(
        options,
        files,
        &hits[..hits.len().min(retrieval::SCAN_FILES)],
        m.scope,
        m.name,
        true,
    )?;
    Some(selected.into_iter().map(|(_, method)| method).collect())
}

fn select(
    options: &SearchOptions<'_>,
    files: &[EarlyRankResult],
    prefix: &[SearchResult],
    scope: &str,
    name: &str,
    literal: bool,
) -> Option<Vec<(usize, SearchResult)>> {
    if prefix.is_empty() || prefix.iter().any(|h| h.context_role.is_some()) {
        return None;
    }
    let dotted = if literal {
        query(options)?.to_owned()
    } else {
        format!("{scope}.{name}")
    };
    let (intent, _) = Intent::member_lookup(
        &SearchOptions {
            queries: std::slice::from_ref(&dotted),
            ..*options
        },
        true,
    )?;
    // Only the existing filtered prefix is eligible for promotion.
    let paths: HashSet<_> = prefix
        .iter()
        .filter(|h| h.code.contains(name))
        .map(|h| Path::new(&h.file))
        .collect();
    let pool: Vec<_> = files
        .iter()
        .filter(|f| paths.contains(f.path.as_path()) && !is_test_file(&f.path))
        .take(CANDIDATE_FILES)
        .collect();
    let mut choices = Vec::new();
    for (i, src) in retrieval::member_sources(&pool)? {
        if !src.contains(scope) || !src.contains(name) {
            continue;
        }
        let file = pool[i];
        let lexical = RankedFile {
            common_name: None,
            matches: &file.match_info,
            requested_names: &[],
        };
        for d in collect_matching(&file.path, &src, &intent, false, Some(lexical), Some(name)) {
            if !d.eligible
                || d.test
                || d.lexical_owner
                || d.runtime_row.is_some()
                || !(d.name == name && qualified::owner(&d) == scope
                    || qualified::external(&d, scope, name))
            {
                continue;
            }
            let Some(pos) = prefix.iter().position(|h| {
                Path::new(&h.file) == file.path
                    && h.lines.0 <= d.lines.0
                    && d.lines.1 <= h.lines.1
                    && (!literal
                        || h.matched_lines.as_ref().is_some_and(|lines| {
                            lines.iter().any(|offset| {
                                (d.lines.0..=d.lines.1).contains(&h.lines.0.saturating_add(*offset))
                            })
                        }))
                    && fits(&h.code, options)
            }) else {
                continue;
            };
            let Some((node, _)) = owner_context::method(&d) else {
                continue;
            };
            let Some(body) = node.child_by_field_name("body") else {
                continue;
            };
            let count = body
                .named_children(&mut body.walk())
                .filter(|s| !s.is_extra())
                .take(6)
                .count();
            choices.push((std::cmp::Reverse(count), pos, d));
        }
    }
    if choices.is_empty() {
        return None;
    }
    choices.sort_by_key(|(count, pos, _)| (*count, *pos));
    let mut methods = Vec::new();
    for (_, pos, d) in choices.into_iter().take(16) {
        if methods.iter().any(|(p, _)| *p == pos) {
            continue;
        }
        let Some(method) = owner_context::member_hit(&d, &intent) else {
            continue;
        };
        methods.push((pos, method));
        if methods.len() == 3 {
            break;
        }
    }
    (!methods.is_empty()).then_some(methods)
}

#[test]
fn targeted_walk_skips_inactive_branches_and_keeps_else() {
    let intent = Intent {
        terms: vec!["store".to_string(), "lookup".to_string()],
        related: HashMap::new(),
        identifier: None,
        forced: false,
        question: true,
        plain_name: false,
        actions: HashSet::new(),
    };
    let src = "#if 0\nint Store::lookup(int k) { return -1; }\n#else\nint Store::lookup(int k) { return 7; }\n#endif\n";
    let path = Path::new("lookup.cpp");
    let all = collect_definitions(path, src, &intent, false, None);
    let found = collect_matching(path, src, &intent, false, None, Some("lookup"));
    assert_eq!(all.len(), 1);
    assert_eq!(found.len(), 1);
    assert_eq!(all[0].lines, found[0].lines);
    assert!(found[0].code.contains("return 7;"));
}
