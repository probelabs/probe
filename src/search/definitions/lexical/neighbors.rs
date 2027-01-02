//! Use a shared call spelling as ranking evidence within lexical matches.
//! This does not identify a runtime callee or create a call-site label.
use super::*;

struct Operation {
    rank: usize,
    name: String,
    owner: String,
    returned: Option<String>,
    calls: HashSet<String>,
    terms: HashSet<String>,
}

fn collect(
    file: &str,
    indices: &[usize],
    hits: &[SearchResult],
    query: &HashSet<String>,
    cap: usize,
    out: &mut Vec<Operation>,
) {
    let Some((src, tree)) = related::parse(Path::new(file)) else {
        return;
    };
    let root = tree.root_node();
    if root.has_error() || root.descendant_count() > 64000 {
        return;
    }
    let mut declarations = HashSet::new();
    let begin = out.len();
    let mut stack = vec![root];
    let mut cursor = root.walk();
    while let Some(n) = stack.pop() {
        if !is_function(n.kind()) {
            stack.extend(n.named_children(&mut cursor));
            continue;
        }
        let Some(id) = function_name(n) else { continue };
        let (lo, hi) = range(n);
        if hi - lo > 120 || n.end_byte() - n.start_byte() > 16384 {
            continue;
        }
        let Some(&rank) = indices.iter().find(|&&i| {
            let (a, b) = hits[i].lines;
            a <= lo && b >= hi && (a == lo || lo - a <= 16) && b == hi
        }) else {
            continue;
        };
        // A compressed source line may hold many declarations. Such
        // blocks cannot be attributed to a single callee.
        if !declarations.insert(rank) {
            out.truncate(begin);
            return;
        }
        let name = text(id, &src);
        if name.is_empty() || rank >= cap && (name.len() < 5 || hi - lo > 60) {
            continue;
        }
        let mut terms = HashSet::new();
        words(text(n, &src), |w| {
            if w.len() >= 3 {
                let t = term(w);
                if query.contains(&t) {
                    terms.insert(t);
                }
            }
        });
        if terms.is_empty() && rank < cap {
            continue;
        }
        let mut calls = HashSet::new();
        if rank < cap {
            let mut nodes = vec![n];
            while let Some(expr) = nodes.pop() {
                if expr != n && is_function(expr.kind()) {
                    continue;
                }
                if matches!(
                    expr.kind(),
                    "call" | "call_expression" | "method_invocation" | "method_call_expression"
                ) {
                    if let Some(f) = expr
                        .child_by_field_name("function")
                        .or_else(|| expr.child_by_field_name("name"))
                    {
                        let target = text(f, &src)
                            .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
                            .next()
                            .unwrap_or_default();
                        if target.len() >= 5 {
                            calls.insert(target.to_owned());
                        }
                    }
                }
                nodes.extend(expr.named_children(&mut cursor));
            }
        }
        let returned = terminal::returned(n)
            .and_then(|call| call.child_by_field_name("function"))
            .and_then(|f| {
                text(f, &src)
                    .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
                    .next()
            })
            .filter(|s| calls.contains(*s))
            .map(str::to_owned);
        out.push(Operation {
            owner: evidence::owner(n, &src).0,
            returned,
            rank,
            name: name.into(),
            calls,
            terms,
        });
    }
}

pub(in crate::search) fn order(
    o: &SearchOptions<'_>,
    session: Option<&str>,
    hits: &mut [SearchResult],
) {
    let (Some(id), [q], Some(cap), Some(tokens)) =
        (session, o.queries, o.max_results, o.max_tokens)
    else {
        return;
    };
    if !(10..=20).contains(&cap)
        || tokens < 2000
        || hits.len() <= cap
        || o.exact
        || o.files_only
        || o.dry_run
        || o.no_merge
        || o.lsp
        || o.max_bytes.is_some()
        || o.reranker != "bm25"
        || q.split_whitespace().count() < 8
        || !plain_question(q)
        || hits
            .iter()
            .take(cap)
            .any(|h| h.context_role.is_some() || h.matched_by_filename == Some(true))
        || cache::SessionCache::get_cache_path(id, &cache::hash_query(q)).exists()
    {
        return;
    }
    let Ok(root) = o.path.canonicalize() else {
        return;
    };
    if !root.is_dir() {
        return;
    }
    let mut query = HashSet::new();
    words(q, |s| {
        if s.len() >= 3 && !tokenization::is_stop_word(&s.to_lowercase()) {
            query.insert(term(s));
        }
    });
    if query.len() < 5 {
        return;
    }
    // Only rescore hits already admitted by the walker and query. Bound
    // both parsing and the candidate comparison on large matches.
    let mut files = Vec::<(&str, Vec<usize>)>::new();
    for (i, h) in hits.iter().take(256).enumerate() {
        if let Some((_, ranks)) = files.iter_mut().find(|(f, _)| *f == h.file) {
            ranks.push(i);
            continue;
        }
        let path = Path::new(&h.file);
        if files.len() < 8
            && path.starts_with(&root)
            && secondary::source(&root, &h.file)
            && safe_target(path)
            && related::direct_path(&root, path)
        {
            files.push((&h.file, vec![i]));
        }
    }
    let mut ops = Vec::new();
    for (file, ranks) in files {
        collect(file, &ranks, hits, &query, cap, &mut ops)
    }
    let examples: Vec<_> = q
        .split('`')
        .skip(1)
        .step_by(2)
        .filter(|s| s.len() >= 3)
        .collect();
    // Score the pair on the whole question. Frequency here counts
    // distinct callers, never repeated calls from a single function.
    let mut candidates = Vec::new();
    for dst in ops.iter().filter(|r| r.rank >= cap) {
        let multiple = ops.iter().any(|r| r.rank != dst.rank && r.name == dst.name);
        let exact = examples.iter().any(|s| hits[dst.rank].code.contains(s));
        let mut name_hits = 0;
        words(&dst.name, |s| {
            if query.contains(&term(s)) {
                name_hits += 1
            }
        });
        let uses = ops.iter().filter(|r| r.calls.contains(&dst.name)).count();
        let mut path_terms = 0;
        if let Some(stem) = Path::new(&hits[dst.rank].file)
            .file_stem()
            .and_then(|s| s.to_str())
        {
            words(stem, |w| {
                if query.contains(&term(w)) {
                    path_terms += 1
                }
            });
        }
        for src in ops
            .iter()
            .filter(|r| r.rank < cap && r.calls.contains(&dst.name))
        {
            let coverage = src.terms.union(&dst.terms).count();
            // A wrapper that directly returns an operation from the same
            // owner is stronger evidence than a frequently used utility.
            let forwards = src.returned.as_ref() == Some(&dst.name)
                && hits[src.rank].file == hits[dst.rank].file
                && src.owner == dst.owner;

            if coverage >= 3
                && (!multiple || path_terms > 0 && name_hits > 0)
                && (exact || name_hits > 0 || uses > 1 || dst.terms.len() >= 3)
            {
                candidates.push((
                    std::cmp::Reverse((
                        exact,
                        forwards,
                        uses,
                        name_hits + path_terms,
                        dst.terms.len(),
                        coverage,
                    )),
                    src.rank,
                    dst.rank,
                ))
            }
        }
    }
    candidates.sort_unstable();
    let mut seen = HashSet::new();
    let pairs: Vec<_> = candidates
        .into_iter()
        .filter(|c| seen.insert(c.2))
        .take(2)
        .map(|(_, src, dst)| (src, dst))
        .collect();
    let replacements = plan(hits, cap, tokens, &ops, &pairs, &examples);
    if replacements.is_empty() {
        return;
    }
    if trace::enabled() {
        trace::emit("neighbors", &replacements)
    }
    for (slot, idx) in replacements {
        hits.swap(slot, idx);
    }
    for (i, h) in hits.iter_mut().enumerate() {
        h.rank = Some(i + 1)
    }
}

fn plan(
    hits: &[SearchResult],
    cap: usize,
    tokens: usize,
    ops: &[Operation],
    pairs: &[(usize, usize)],
    examples: &[&str],
) -> Vec<(usize, usize)> {
    if pairs.is_empty() || hits[..cap].iter().any(|h| h.code.len() > 256 * 1024) {
        return vec![];
    }
    // Never trade a caller for its own helper or break the next call
    // pair. Keep previously linked declarations and literal examples.
    let slots = (cap * 2 / 3..cap).rev().filter(|&i| {
        let h = &hits[i];
        if pairs.iter().any(|&(src, _)| src == i)
            || h.lines.1.saturating_sub(h.lines.0) > 120
            || h.code.len() > 16384
            || examples.iter().any(|s| {
                let value = s.trim_matches(|c: char| !c.is_alphanumeric() && c != '_');
                h.code.contains(s) || value.len() >= 3 && h.code.contains(value)
            })
        {
            return false;
        }
        !ops.iter()
            .any(|o| o.rank == i && ops.iter().any(|t| t.rank != i && t.calls.contains(&o.name)))
    });
    let swaps: Vec<_> = slots.zip(pairs.iter().map(|&(_, dst)| dst)).collect();
    // A large replacement can otherwise truncate the entire suffix.
    // Charge the proposed prefix using the limiter's exact block cost.
    let mut remaining = tokens;
    for i in 0..cap {
        let j = swaps
            .iter()
            .find(|&&(slot, _)| slot == i)
            .map_or(i, |&(_, dst)| dst);
        let Some(left) = remaining.checked_sub(count_block_tokens(&hits[j].code)) else {
            return vec![];
        };
        remaining = left;
    }
    swaps
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protect_both_callers_and_decline_an_oversized_pair() {
        let mut hits = vec![
            SearchResult {
                code: "let a = 2;".into(),
                lines: (1, 1),
                ..Default::default()
            };
            22
        ];
        let pairs = [(19, 20), (18, 21)];
        assert_eq!(
            plan(&hits, 20, 2000, &[], &pairs, &[]),
            [(17, 20), (16, 21)]
        );
        hits[20].code = "many words ".repeat(2200);
        assert!(plan(&hits, 20, 2000, &[], &pairs, &[]).is_empty());
    }
}
