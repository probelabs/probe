//! When several files match the same operation, use qualifiers from
//! the question to choose which implementations to open first.
use super::*;

struct File<'a> {
    path: &'a str,
    qualifiers: HashSet<String>,
    concepts: HashSet<String>,
    definitions: HashSet<String>,
    identifiers: HashSet<&'a str>,
    pageable: bool,
    calls: Vec<Call>,
}

fn describe<'a>(
    root: &Path,
    file: &'a str,
    hits: &[&'a SearchResult],
    query: &HashSet<String>,
    name: &str,
) -> Option<File<'a>> {
    let path = Path::new(file);
    let rel = path.strip_prefix(root).ok()?.with_extension("");
    if !secondary::source(root, file)
        || !safe_target(path)
        || std::fs::metadata(path).ok()?.len() > 2 * 1024 * 1024
    {
        return None;
    }
    let src = std::fs::read_to_string(path).ok()?;
    let tree = get_or_parse_tree_pooled(file, &src, path.extension()?.to_str()?).ok()?;
    let node = tree.root_node();
    if node.has_error() || node.descendant_count() > 320_000 {
        return None;
    }
    // A primary hit can start inside the body or its documentation.
    // Check the enclosing declaration as well as exact signature hits.
    let track_calls = src.len() <= 256 * 1024 && node.descendant_count() <= 32_000;
    let mut local = HashSet::new();
    let mut definitions = HashSet::new();
    let mut concepts = HashSet::new();
    let mut calls = Vec::new();
    let mut stack = vec![node];
    let mut cursor = node.walk();
    while let Some(node) = stack.pop() {
        // Do not mistake an off-page local definition for an external
        // dependency. Inspect sibling declarations but skip their bodies.
        if track_calls && is_function(node.kind()) {
            if let Some(id) = function_name(node) {
                local.insert(text(id, &src));
            }
        }
        let overlaps = hits.iter().any(|h| {
            node.start_position().row < h.lines.1 && node.end_position().row + 1 >= h.lines.0
        });
        if !overlaps && (!track_calls || is_function(node.kind())) {
            continue;
        }
        if is_function(node.kind()) {
            if let Some(id) =
                function_name(node).filter(|_| node.child_by_field_name("body").is_some())
            {
                let caller = text(id, &src);
                if caller == name {
                    // A path match explains only part of a question. Keep a
                    // competing implementation if its code mentions a concept
                    // absent from the preferred bodies. Include short literals
                    // (e.g. a mode name) but ignore comments and long prose.
                    let mut body = vec![node];
                    while let Some(token) = body.pop() {
                        if token.kind().contains("comment") {
                            continue;
                        }
                        if token.child_count() > 0 {
                            body.extend(token.named_children(&mut cursor));
                        } else if (3..=100).contains(&token.byte_range().len()) {
                            words(text(token, &src), |w| {
                                if w.len() >= 3 {
                                    let stem = term(w);
                                    if query.contains(&stem) {
                                        concepts.insert(stem);
                                    }
                                }
                            });
                        }
                    }
                }
                if track_calls {
                    calls_in(node, &src, caller, hits, &mut calls);
                }
                definitions.insert(caller.to_owned());
            }
            continue;
        }
        stack.extend(node.named_children(&mut cursor));
    }
    // An on-page local body is still a useful intermediate step. Its
    // own definition already excludes it from external nominations.
    calls.retain(|c| definitions.contains(&c.target) || !local.contains(c.target.as_str()));
    let mut qualifiers = HashSet::new();
    words(rel.to_str()?, |w| {
        let t = term(w);
        if query.contains(&t) {
            qualifiers.insert(t);
        }
    });
    let identifiers = hits
        .iter()
        .flat_map(|h| h.code.split(|c: char| !c.is_alphanumeric() && c != '_'))
        .filter(|s| !s.is_empty())
        .collect();
    // Preserve small helpers, filename hits and synthetic results. Only
    // scored lexical matches can be advertised in the skipped-file list.
    let pageable = hits
        .iter()
        .any(|r| r.lines.1.saturating_sub(r.lines.0) >= FULL_LINES)
        && hits.iter().all(|r| {
            r.context_role.is_none()
                && r.matched_by_filename != Some(true)
                && r.rank.is_some()
                && (r.tfidf_score.unwrap_or_default() > 0.0
                    || r.bm25_score.unwrap_or_default() > 0.0)
        });
    Some(File {
        path: file,
        qualifiers,
        concepts,
        definitions,
        identifiers,
        pageable,
        calls,
    })
}

impl Page<'_> {
    pub(in crate::search) fn defer(&self, page: &mut crate::models::LimitedSearchResults) {
        if self.cap > PREFIX || page.results.len() < 2 {
            return;
        }
        let Some(limits) = page.limits_applied.as_mut() else {
            return;
        };
        let name = self.name;
        let q = self.query;
        let mut query = HashSet::new();
        words(q, |w| {
            if w.len() >= 3 && !tokenization::is_stop_word(&w.to_lowercase()) {
                query.insert(term(w));
            }
        });
        // Compound filenames can appear as separate words in prose.
        for pair in q.split_whitespace().collect::<Vec<_>>().windows(2) {
            if pair
                .iter()
                .all(|w| w.len() >= 3 && w.chars().all(char::is_alphabetic))
            {
                query.insert(term(&pair.concat()));
            }
        }
        words(name, |w| {
            query.remove(&term(w));
        });
        let mut files = HashMap::<&str, Vec<&SearchResult>>::new();
        for hit in &page.results {
            files.entry(&hit.file).or_default().push(hit);
        }
        if files.len() < 2 {
            return;
        }
        let mut data = Vec::new();
        let mut other = Vec::new();
        for (file, hits) in files {
            let mut qualified = false;
            if let Some(stem) = Path::new(file).file_stem().and_then(|s| s.to_str()) {
                words(stem, |w| qualified |= query.contains(&term(w)));
            }
            if qualified && hits.iter().any(|r| r.code.contains(name)) {
                if let Some(info) = describe(&self.root, file, &hits, &query, name) {
                    data.push(info);
                }
            } else {
                other.push((file, hits));
            }
        }
        let qualified = data.len();
        if !data.iter().any(|e| e.definitions.contains(name)) {
            return;
        }
        data.extend(
            other
                .into_iter()
                .filter_map(|(file, hits)| describe(&self.root, file, &hits, &query, name)),
        );
        let owners: Vec<_> = data[..qualified]
            .iter()
            .filter(|e| e.definitions.contains(name))
            .collect();
        let mut deferred = HashSet::new();
        for e in &data[qualified..] {
            if !e.pageable
                || e.concepts
                    .iter()
                    .any(|t| !owners.iter().any(|o| o.concepts.contains(t)))
                || !owners.iter().any(|o| {
                    o.qualifiers.len() > e.qualifiers.len() && e.qualifiers.is_subset(&o.qualifiers)
                })
            {
                continue;
            }
            // A weaker implementation can share a file with an important
            // helper. Preserve declarations referenced by a selected file,
            // including short names. For supporting files also protect shared
            // compound identifiers such as state fields. Spelling cannot
            // establish dispatch, so no call is asserted to the user.
            if owners.iter().any(|o| {
                e.definitions.iter().any(|s| {
                    s != name && o.identifiers.contains(s.as_str()) && !o.definitions.contains(s)
                }) || (!e.definitions.contains(name)
                    && e.identifiers
                        .intersection(&o.identifiers)
                        .any(|s| compound(s)))
            }) {
                continue;
            }
            deferred.insert(e.path.to_owned());
        }
        if deferred.is_empty() {
            return;
        }
        // Reuse at most one freed slot for a short, related definition.
        let extra = related(
            &self.root,
            name,
            &owners,
            &data,
            &deferred,
            &page.skipped_files,
        );
        let (mut kept, mut tail): (Vec<_>, Vec<_>) = std::mem::take(&mut page.results)
            .into_iter()
            .partition(|r| !deferred.contains(&r.file));
        limits.total_bytes = kept.iter().map(|r| r.code.len()).sum();
        limits.total_tokens = kept.iter().map(|r| count_block_tokens(&r.code)).sum();
        if let Some(mut extra) = extra {
            let cost = count_block_tokens(&extra.code);
            if limits.total_tokens + cost <= self.tokens && cost <= self.tokens / 4 {
                extra.rank = Some(kept.iter().filter_map(|r| r.rank).max().unwrap_or(0) + 1);
                limits.total_tokens += cost;
                limits.total_bytes += extra.code.len();
                page.skipped_files.retain(|h| {
                    h.file != extra.file || h.lines.0 < extra.lines.0 || h.lines.1 > extra.lines.1
                });
                kept.push(extra);
            }
        }
        limits.max_results = Some(kept.len());
        tail.append(&mut page.skipped_files);
        page.results = kept;
        page.skipped_files = tail;
    }
}

#[derive(Ord, PartialOrd, Eq, PartialEq)]
struct Call {
    rank: usize,
    line: usize,
    caller: String,
    target: String,
}

fn calls_in(
    function: Node,
    src: &str,
    caller: &str,
    hits: &[&SearchResult],
    calls: &mut Vec<Call>,
) {
    let mut stack = vec![function];
    let mut cursor = function.walk();
    let mut direct = None;
    while let Some(n) = stack.pop() {
        if n != function && is_function(n.kind()) {
            continue;
        }
        if calls.len() >= 128 {
            return;
        }
        stack.extend(n.named_children(&mut cursor));
        if !matches!(
            n.kind(),
            "call"
                | "call_expression"
                | "method_invocation"
                | "invocation_expression"
                | "function_call_expression"
        ) {
            continue;
        }
        let Some(expr) = n
            .child_by_field_name("function")
            .or_else(|| n.child_by_field_name("name"))
        else {
            continue;
        };
        let callee = text(expr, src);
        let target = callee.rsplit('.').next().unwrap_or_default();
        if target.len() > 100
            || !compound(target)
            || !target.chars().all(|c| c.is_alphanumeric() || c == '_')
        {
            continue;
        }
        let line = expr.end_position().row + 1;
        let Some(rank) = hits
            .iter()
            .filter(|h| h.lines.0 <= line && line <= h.lines.1 && h.code.contains(target))
            .filter_map(|h| h.rank)
            .min()
        else {
            continue;
        };
        // Bare calls can be rebound by a parameter or assignment.
        if callee == target
            && !direct
                .get_or_insert_with(|| {
                    support::references_with_sites(function, src, None, |_, _| {}).1
                })
                .contains_key(&(target, false))
        {
            continue;
        }
        calls.push(Call {
            rank,
            line,
            caller: caller.to_owned(),
            target: target.to_owned(),
        });
    }
}

// Consider calls in the requested operation and, at most, one further
// step through a body already selected on this page. This only nominates
// a related definition. In particular, member spelling cannot prove
// which implementation is dispatched at runtime.
fn related(
    root: &Path,
    name: &str,
    owners: &[&File],
    files: &[File],
    deferred: &HashSet<String>,
    skipped: &[SearchResult],
) -> Option<SearchResult> {
    let calls = owners
        .iter()
        .flat_map(|o| o.calls.iter())
        .filter(|c| c.caller == name)
        .map(|c| c.target.as_str())
        .collect::<HashSet<_>>();
    let retained = files
        .iter()
        .filter(|f| !deferred.contains(f.path))
        .collect::<Vec<_>>();
    let mut targets = Vec::new();
    for file in &retained {
        for call in &file.calls {
            let first = call.caller == name && owners.iter().any(|o| o.path == file.path);
            if !first && !calls.contains(call.caller.as_str()) {
                continue;
            }
            if retained
                .iter()
                .any(|f| f.definitions.contains(&call.target))
            {
                continue;
            }
            targets.push((!first, call, Path::new(file.path).extension()?));
        }
    }
    targets.sort_unstable();
    // The limiter's skipped suffix need not be rank ordered. Inspect
    // the whole bounded set or abstain, never infer a unique hit from a
    // prefix. Only read files with actual lexical matches.
    if skipped.len() > 2048 || skipped.iter().map(|h| h.code.len()).sum::<usize>() > 2 * 1024 * 1024
    {
        return None;
    }
    let mut examined = HashSet::new();
    let mut attempts = 0;
    for (_, call, ext) in targets {
        let target = &call.target;
        if !examined.insert((target, ext)) {
            continue;
        }
        if examined.len() > 16 {
            break;
        }
        let mut candidates = Vec::new();
        let mut visited = HashSet::new();
        for hit in skipped {
            let path = Path::new(&hit.file);
            if hit.matched_by_filename == Some(true)
                || hit.context_role.is_some()
                || path.extension() != Some(ext)
                || !hit.code.contains(target)
                || files.iter().any(|e| e.path == hit.file)
                || !visited.insert(&hit.file)
                || !secondary::source(root, &hit.file)
            {
                continue;
            }
            attempts += 1;
            if attempts > 12 {
                return None;
            }
            if let Some(found) = collect(
                &hit.file,
                path.strip_prefix(root).ok()?,
                target,
                &HashSet::new(),
                &[],
            ) {
                for span in found {
                    if !span.helper
                        && skipped.iter().any(|h| {
                            h.file == span.hit.file
                                && h.lines.0 <= span.hit.lines.0
                                && span.hit.lines.0 <= h.lines.1
                        })
                    {
                        candidates.push(span.hit);
                    }
                }
            }
        }
        if candidates.len() == 1 {
            return candidates.pop();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_unique_call_from_the_operation_can_reuse_a_freed_slot() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let hit = |file: &str, code: &str, rank| {
            let path = root.join(file);
            std::fs::write(&path, code).unwrap();
            SearchResult {
                file: path.to_string_lossy().into_owned(),
                code: code.to_owned(),
                lines: (1, code.lines().count()),
                rank: Some(rank),
                bm25_score: Some(1.0),
                ..Default::default()
            }
        };
        let query = Page {
            root: root.to_owned(),
            name: "rate",
            query: "rate How do I compute the billing total for a card?",
            cap: 6,
            tokens: 2000,
        };
        let filler = "    x += 1\n".repeat(50);
        let distractor = hit(
            "legacy.py",
            &format!("def rate(x):\n{filler}    return x\n"),
            1,
        );
        let helper = hit("fees.py", "def card_fee(x):\n    return x * 2\n", 3);
        let sibling = hit("spare.py", "def unused_fee(x):\n    return x * 3\n", 4);
        for (params, ambiguous, local, expected) in [
            ("x", false, false, true),
            ("x, card_fee", false, false, false),
            ("x", true, false, false),
            ("x", false, true, false),
        ] {
            let source = format!(
                "def other(x):\n    return unused_fee(x)\n\ndef rate({params}):\n    return card_fee(x)\n"
            );
            let owner = hit("billing.py", &source, 2);
            if local {
                std::fs::write(&owner.file, source + "\ndef card_fee(x):\n    return 99\n")
                    .unwrap();
            }
            let mut hits = vec![distractor.clone(), owner, helper.clone(), sibling.clone()];
            if ambiguous {
                hits.push(hit("taxes.py", "def card_fee(x):\n    return x * 4\n", 5));
            }
            let mut page =
                crate::search::search_limiter::apply_limits(hits, Some(2), None, Some(2000));
            query.defer(&mut page);
            assert_eq!(page.results.len(), 1 + usize::from(expected));
            assert_eq!(
                page.skipped_files.iter().any(|h| h.file == helper.file),
                !expected
            );
            assert!(page.skipped_files.iter().any(|h| h.file == sibling.file));
            assert!(page.skipped_files.iter().any(|h| h.file == distractor.file));
            if expected {
                assert_eq!(page.results[1].file, helper.file);
                assert_eq!(page.results[1].context_role, Some(ContextRole::Related));
                assert!(page.results[1].rank > page.results[0].rank);
            }
            let limits = page.limits_applied.unwrap();
            assert_eq!(
                limits.total_tokens,
                page.results
                    .iter()
                    .map(|r| count_block_tokens(&r.code))
                    .sum::<usize>()
            );
        }
    }
}
