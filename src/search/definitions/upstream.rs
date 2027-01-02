//! A decision or two contrasting configurations of a displayed operation.
//! Never change rank, follow an excerpt again or fetch another file.
use super::super::search_output::{is_function, is_guard};
use super::*;
use support::{range, text};

// Only real identifiers can corroborate a call. In particular a nearby
// comment, diagnostic string or the invocation's arguments cannot qualify it.
fn terms(node: Node, source: &str, skip: Node, intent: &Intent) -> u16 {
    let mut todo = vec![node];
    let mut mask = 0;
    while let Some(n) = todo.pop() {
        let k = n.kind();
        // Arguments passed to another call (e.g. a diagnostic) aren't
        // independent evidence of an operation either.
        if n == skip
            || matches!(k, "arguments" | "argument_list")
            || is_function(k)
            || k.contains("comment")
            || k.contains("string")
        {
            continue;
        }
        if k.ends_with("identifier") || k == "name" {
            mask |= term_mask(text(n, source), &intent.terms);
        } else {
            todo.extend(n.named_children(&mut n.walk()));
        }
    }
    mask
}

fn call_at<'tree>(
    body: Node<'tree>,
    source: &str,
    line: usize,
    target: &Candidate,
) -> Option<Node<'tree>> {
    let mut todo = vec![body];
    let mut call = None;
    while let Some(n) = todo.pop() {
        let (lo, hi) = range(n);
        if lo > line || hi < line || is_function(n.kind()) {
            continue;
        }
        if let Some(id) = n.child_by_field_name("function").or_else(|| {
            (n.kind() == "method_invocation")
                .then(|| n.child_by_field_name("name"))
                .flatten()
        }) {
            if range(id).1 == line
                && text(id, source).rsplit('.').next() == Some(target.name.as_str())
                && call.replace(n).is_some()
            {
                return None;
            }
        }
        todo.extend(n.named_children(&mut n.walk()));
    }
    call
}

fn decision(
    caller: &Candidate,
    target: &Candidate,
    offset: usize,
    intent: &Intent,
    query: &str,
) -> Option<(Vec<usize>, bool)> {
    caller.with_body(|body, source| {
        let line = caller.lines.0 + offset;
        let call = call_at(body, source, line, target)?;
        let mut node = call.parent()?;
        let mut returned = None;
        while node != body {
            if is_guard(node.kind()) && node.child_by_field_name("condition").is_some() {
                break;
            }
            if matches!(
                node.kind(),
                "return_statement" | "return_expression" | "return"
            ) {
                returned = Some(node);
            }
            if node.child_by_field_name("function").is_some() || is_function(node.kind()) {
                return None;
            }
            node = node.parent()?;
        }
        if node == body {
            node = returned?;
        }
        let (mut lo, hi) = range(node);
        if lo < caller.lines.0 || hi > caller.lines.1 || hi - lo >= 16 {
            return None;
        }
        let independent = !term_mask(&target.name, &intent.terms);
        // When the result of a requested operation is tested directly
        // by another requested operation, the caller's handling of that
        // result is independent evidence even if the test repeats its name.
        // A caller may itself be an explicitly requested operation whose
        // entire name is a component of the callee. A partial match on
        // the callee alone does not justify expanding an unrelated caller.
        let requested = term_mask(&caller.name, &intent.terms) & independent != 0
            || query.split_whitespace().any(|word| word == caller.name);
        let tested = requested
            && node.child_by_field_name("condition").is_some_and(|test| {
                test.start_byte() <= call.start_byte() && test.end_byte() >= call.end_byte()
            });
        if !tested && terms(node, source, call, intent) & independent == 0 {
            // A directly preceding short decision can establish the order
            // of two requested operations before an early return.
            let prev = std::iter::successors(node.prev_named_sibling(), |n| n.prev_named_sibling())
                .take(4)
                .find(|n| !n.kind().contains("comment"))?;
            if range(prev).0 < caller.lines.0
                || !is_guard(prev.kind())
                || hi - range(prev).0 >= 16
                || terms(prev, source, call, intent) & independent == 0
            {
                return None;
            }
            lo = range(prev).0;
        }
        let mut anchors = vec![0];
        anchors.extend((lo..=hi).map(|n| n - caller.lines.0));
        Some((anchors, tested))
    })
}

fn callers<'a>(docs: &'a [Candidate], target: &Candidate) -> Option<Vec<(&'a Candidate, usize)>> {
    // Uniqueness is local to the ranked declarations. If this file exceeds
    // the scan bound, abstain rather than infer uniqueness from a prefix.
    let mut found = Vec::new();
    for (i, d) in docs.iter().filter(|d| d.path == target.path).enumerate() {
        if i >= 64 {
            return None;
        }
        if d.lines == target.lines || d.test {
            continue;
        }
        if d.name == target.name && d.owner == target.owner {
            return None;
        }
        for &site in &d.direct {
            let (name, member, offset) = &d.calls[site];
            if *name == target.name && evidence::invocation(d, target, site, *member) {
                if found.len() == 2 || !evidence::linkable(d) || !d.eligible || d.lexical_owner {
                    return None;
                }
                found.push((d, *offset));
            }
        }
    }
    if let [(caller, _)] = found.as_slice() {
        if !caller.same_scope(target) {
            return None;
        }
    }
    Some(found)
}

// When the displayed calculation is only half the answer, keep one short
// caller that compares its result. Use the same direct-call checks as the
// other upstream excerpts. A nearby comparison of unrelated state is not
// evidence that the selected operation contributes to the decision.
pub(super) fn predicate(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
) {
    if out.len() >= options.max_results.unwrap_or(usize::MAX)
        || intent.terms.len() < 3
        || docs.len() > 256
    {
        return;
    }
    for target in docs.iter().take(48).filter(|d| {
        d.eligible
            && !d.ambiguous
            && !d.test
            && d.linkable
            && out.iter().take(6).any(|hit| {
                matches!(
                    hit.context_role,
                    Some(ContextRole::Primary | ContextRole::Support)
                ) && hit.lines == d.lines
                    && Path::new(&hit.file) == d.path.as_path()
                    && hit.code == d.code
            })
    }) {
        let Some(sites) = callers(docs, target) else {
            continue;
        };
        // Establish uniqueness before applying display limits. An existing
        // or oversized competing predicate still makes the choice ambiguous.
        if sites
            .iter()
            .any(|(d, _)| d.ambiguous || d.code.len() > FULL_BYTES || !d.same_scope(target))
        {
            continue;
        }
        let mut matches = sites
            .into_iter()
            .filter(|(caller, offset)| returned_comparison(caller, target, *offset, intent));
        let Some((caller, _)) = matches.next() else {
            continue;
        };
        if matches.next().is_none()
            && caller.lines.1 - caller.lines.0 < 10
            && caller.code.len() <= 800
            && !cooccurrence::overlap(caller, out)
            && fits_page(out, None, &caller.code, options)
        {
            out.push(result(caller, ContextRole::Support, intent));
            return;
        }
    }
}

fn returned_comparison(
    caller: &Candidate,
    target: &Candidate,
    offset: usize,
    intent: &Intent,
) -> bool {
    caller
        .with_body(|body, src| {
            let line = caller.lines.0 + offset;
            let call = call_at(body, src, line, target)?;
            let mut cursor = body.walk();
            let ret = body.named_children(&mut cursor).find(|n| {
                matches!(
                    n.kind(),
                    "return_statement" | "return_expression" | "return"
                )
            })?;
            let mut expr = ret.named_child(0)?;
            while matches!(expr.kind(), "expression_list" | "parenthesized_expression")
                && expr.named_child_count() == 1
            {
                expr = expr.named_child(0)?;
            }
            if !(expr.kind() == "comparison_operator"
                || expr.kind() == "binary_expression"
                    && matches!(
                        text(expr.child_by_field_name("operator")?, src),
                        "==" | "===" | "!=" | "!==" | "<" | ">" | "<=" | ">="
                    ))
                || terms(expr, src, call, intent) == 0
            {
                return None;
            }
            // The dependency resolver tracks physical source rows. Two
            // statements on the same row cannot establish this connection.
            let mut at = body.named_children(&mut cursor).filter(|n| {
                let (start, end) = range(*n);
                start <= line && line <= end && !n.kind().contains("comment")
            });
            let site = at.next()?;
            if at.next().is_some() {
                return None;
            }
            if site == ret {
                return (expr.start_byte() <= call.start_byte()
                    && expr.end_byte() >= call.end_byte())
                .then_some(());
            }
            let lhs = super::super::search_output::single_binding(site)?;
            if lhs.kind() != "identifier"
                || site.kind() == "lexical_declaration" && site.named_child_count() != 1
            {
                return None;
            }
            let mut rows = HashSet::new();
            super::super::search_output::local_dependencies(
                ret,
                src.as_bytes(),
                &mut rows,
                false,
                false,
            );
            rows.contains(&line).then_some(())
        })
        .is_some()
}

// A question can distinguish variants by their names or documentation.
// Require a distinct requested term on each side and corroborate the
// distinction with different literals passed to the same local operation.
fn variants(
    target: &Candidate,
    pair: [(&Candidate, usize); 2],
    out: &[SearchResult],
    options: &SearchOptions<'_>,
    intent: &Intent,
) -> Option<[SearchResult; 2]> {
    let [(a, _), (b, _)] = pair;
    if !intent.question
        || !compound(&target.name)
        || !target.owner.is_empty()
        || out.first()?.context_role != Some(ContextRole::Primary)
        || out[0].lines != target.lines
        || Path::new(&out[0].file) != target.path.as_path()
        || !out[0].deferred_reads.is_empty()
        || options.max_bytes.is_some()
        || options.max_tokens.is_some_and(|n| n < 2000)
        || out.len() + 2 > options.max_results.unwrap_or(usize::MAX)
        || !roots::request(options)?.contains(&target.name.as_str())
        || a.name == b.name
        || a.lines.0 <= b.lines.1 && b.lines.0 <= a.lines.1
    {
        return None;
    }
    let independent = !term_mask(&target.name, &intent.terms);
    let labels = |d: &Candidate| (d.doc_mask | term_mask(&d.name, &intent.terms)) & independent;
    let (left, right) = (labels(a), labels(b));
    if left & !right == 0 || right & !left == 0 {
        return None;
    }
    let (src, tree) = target.snapshot()?;
    if support::uncertain_callable(tree.root_node(), src, &target.name) {
        return None;
    }
    let args = |(d, offset): (&Candidate, usize)| {
        if !d.owner.is_empty()
            || d.lines.1 - d.lines.0 >= 10
            || d.code.len() > 800
            || cooccurrence::overlap(d, out)
            || !d.same_scope(target)
            || !navigation::readable(d, d.lines, false)
        {
            return None;
        }
        let decl = support::focus_node(tree.root_node(), d.lines)?;
        let call = terminal::returned(decl)?;
        let id = call.child_by_field_name("function")?;
        if text(id, src) != target.name || range(id).0 != d.lines.0 + offset {
            return None;
        }
        call.child_by_field_name("arguments")
    };
    if !arguments::contrasting_literals(args(pair[0])?, args(pair[1])?, src) {
        return None;
    }
    // If a distinguishing term came from documentation, show the
    // source of that label. Never infer which configuration is which.
    let labeled = |d: &Candidate, label: u16| {
        let mut hit = result(d, ContextRole::Related, intent);
        if term_mask(&d.name, &intent.terms) & label != 0 {
            return Some(hit);
        }
        let decl = support::focus_node(tree.root_node(), d.lines)?;
        let mut first = decl;
        for _ in 0..8 {
            let prev = first.prev_named_sibling()?;
            if !prev.kind().contains("comment")
                || prev.end_position().row + 1 != first.start_position().row
                || decl.start_position().row - prev.start_position().row > 8
                || decl.start_byte() - prev.start_byte() > 512
            {
                return None;
            }
            first = prev;
            if term_mask(text(prev, src), &intent.terms) & label != 0 {
                hit.lines.0 = range(prev).0;
                if !navigation::readable(d, hit.lines, false)
                    || out.iter().any(|h| {
                        h.file == hit.file && h.lines.0 <= hit.lines.1 && hit.lines.0 <= h.lines.1
                    })
                {
                    return None;
                }
                hit.code
                    .insert_str(0, &src[prev.start_byte()..decl.start_byte()]);
                return Some(hit);
            }
        }
        None
    };
    let hits = [labeled(a, left & !right)?, labeled(b, right & !left)?];
    let cost = hits
        .iter()
        .map(|hit| count_block_tokens(&hit.code))
        .sum::<usize>();
    (cost <= 300
        && options.max_tokens.is_none_or(|limit| {
            cost + out
                .iter()
                .map(|h| count_block_tokens(&h.code))
                .sum::<usize>()
                <= limit
        }))
    .then_some(hits)
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
) {
    if intent.terms.len() < 3 || docs.len() > 256 {
        return;
    }
    let eligible = |d: &Candidate, page: &[SearchResult]| {
        d.eligible
            && d.linkable
            && !d.test
            && !d.ambiguous
            && !d.lexical_owner
            && d.name.len() >= 4
            && d.name_hits >= 1.
            && page.iter().take(6).any(|h| {
                matches!(
                    h.context_role,
                    Some(ContextRole::Primary | ContextRole::Support)
                ) && h.lines == d.lines
                    && Path::new(&h.file) == d.path.as_path()
                    && h.code == d.code
            })
    };
    for target in docs.iter().take(48) {
        if !eligible(target, out) {
            continue;
        }
        let Some(sites) = callers(docs, target) else {
            continue;
        };
        let (caller, offset) = match sites.as_slice() {
            &[one] => one,
            &[a, b] => {
                let Some(hits) = variants(target, [a, b], out, options, intent) else {
                    continue;
                };
                out.extend(hits);
                return;
            }
            _ => continue,
        };
        if target.caller.is_some() || cooccurrence::overlap(caller, out) {
            continue;
        }
        let [query] = options.queries else { return };
        let Some((lines, tested)) = decision(caller, target, offset, intent, query) else {
            continue;
        };
        let render = |rows: &[usize]| {
            render_caller(caller, rows, intent).filter(|h| fits_page(out, None, &h.code, options))
        };
        // A small caller can include subsequent effects. Keep the original
        // guard excerpt as a fallback under either renderer or page limits.
        let full = tested && caller.lines.1 - caller.lines.0 < 20 && caller.code.len() <= 1600;
        let Some(hit) = full
            .then(|| render(&(0..=caller.lines.1 - caller.lines.0).collect::<Vec<_>>()))
            .flatten()
            .or_else(|| render(&lines))
        else {
            continue;
        };
        out.push(hit);
        return;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::early_ranker::FileMatchInfo;

    fn fixture(source: &str, file: &str) -> (tempfile::TempDir, Intent, Vec<Candidate>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(file);
        std::fs::write(&path, source).unwrap();
        let rows = source.lines().count();
        let input = EarlyRankResult {
            match_info: FileMatchInfo {
                path: path.clone(),
                content_matches: HashMap::from([(0, (1..=rows).collect())]),
                filename_matched_terms: HashSet::new(),
                estimated_lines: rows,
            },
            path,
            score: 1.,
        };
        let intent = Intent {
            terms: ["batch", "ready", "archive"].map(term).into(),
            related: HashMap::new(),
            identifier: None,
            forced: false,
            question: false,
            plain_name: false,
            actions: HashSet::new(),
        };
        let docs = candidates_in_source(&input, source, &intent, false);
        (dir, intent, docs)
    }

    fn excerpt(source: &str, file: &str) -> Option<String> {
        let (_dir, intent, docs) = fixture(source, file);
        let target = docs.iter().find(|d| d.name == "batchReady").unwrap();
        let sites = callers(&docs, target)?;
        let &[(caller, offset)] = sites.as_slice() else {
            return None;
        };
        let (lines, _) = decision(caller, target, offset, &intent, "batch ready archive")?;
        Some(render_caller(caller, &lines, &intent)?.code)
    }

    #[test]
    fn predicate_requires_a_real_dependency_on_the_visible_calculation() {
        let check = |file, source: &str| {
            let (_dir, intent, docs) = fixture(source, file);
            let target = docs.iter().find(|d| d.name == "batchReady").unwrap();
            let sites = callers(&docs, target).unwrap();
            let [(caller, offset)] = sites.as_slice() else {
                panic!("expected one caller")
            };
            returned_comparison(caller, target, *offset, &intent)
        };
        let py = "def batchReady(items):\n    return items\ndef overflow(items, archive):\n    sizes = batchReady(items)\n    total = sum(sizes)\n    return total > archive\n";
        assert!(check("sizes.py", py));
        assert!(!check("sizes.py", &py.replace("sum(sizes)", "len(items)")));
        assert!(!check(
            "sizes.py",
            &py.replace(
                "sizes = batchReady(items)",
                "unused, sizes = batchReady(items), items"
            )
        ));
        let js = "function batchReady(items) { return items.length; }\nfunction overflow(items, archive) {\n    return batchReady(items) >= archive;\n}";
        assert!(check("sizes.js", js));
        assert!(!check(
            "sizes.js",
            &js.replace(
                "return batchReady(items)",
                "batchReady(items); return items.length"
            )
        ));
        assert!(!check(
            "sizes.js",
            &js.replace(">= archive", "=== 'archive'")
        ));
    }

    #[test]
    fn keep_guard_and_returned_effect_in_multiple_languages() {
        let js = "const batchReady = b => { return b.length > 9 }
const run = b => {
  if (b.archive) {
    save(b)
  }
  if (!batchReady(b)) {
    return false
  }
  return true
}";
        let code = excerpt(js, "worker.js").unwrap();
        assert!(code.contains("b.archive") && code.contains("!batchReady(b)"));
        let py = "def batchReady(b):\n    return len(b) > 9\ndef run(b):\n    return batchReady(b) and b.archive\n";
        assert!(excerpt(py, "worker.py").unwrap().contains("and b.archive"));
        let subset = "def batchReady(b):\n    return len(b) > 9\ndef ready(b):\n    if batchReady(b):\n        return True\n";
        assert!(excerpt(subset, "worker.py")
            .unwrap()
            .contains("return True"));
    }

    #[test]
    fn rust_nested_import_can_hide_a_local_function() {
        let prefix = "fn batchReady(b: usize) -> bool { b > 0 }\n";
        let caller = "fn route(archive: bool) -> bool { return batchReady(1) && archive; }";
        assert!(excerpt(&format!("{prefix}{caller}"), "worker.rs").is_some());
        for note in [r#"let _ = "must use";"#, "/* use the guard */"] {
            let documented = caller.replace("return", &format!("{note} return"));
            assert!(excerpt(&format!("{prefix}{documented}"), "worker.rs").is_some());
        }
        let shadow = caller.replace("return", "use other::batchReady; return");
        assert!(excerpt(&format!("{prefix}{shadow}"), "worker.rs").is_none());
    }

    #[test]
    fn no_call_lists_shadowing_or_incidental_matches() {
        let prefix = "def batchReady(b):\n    return len(b) > 9\n";
        for code in [
            "def checkBatchReady(b):\n    if batchReady(b):\n        return True",
            "def run(b):\n    if b.debug:\n        log(b.archive)\n    return batchReady(b)",
            "def run(b):\n    return batchReady(b.archive)",
            "def run(b):\n    return batchReady(b)  # archive",
            "def run(b):\n    if batchReady(b):\n        return 'archive'",
            "def run(b, batchReady):\n    return batchReady(b) and b.archive",
            "def run(b):\n    return batchReady(b) and b.archive\ndef copy(b):\n    return batchReady(b)",
        ] {
            assert!(excerpt(&format!("{prefix}{code}\n"), "worker.py").is_none(), "{code}");
        }
    }

    fn options<'a>(path: &'a Path, queries: &'a [String], limit: usize) -> SearchOptions<'a> {
        SearchOptions {
            path,
            queries,
            files_only: false,
            custom_ignores: &[],
            exclude_filenames: false,
            reranker: "bm25",
            frequency_search: true,
            exact: false,
            language: None,
            max_results: Some(limit),
            max_bytes: None,
            max_tokens: None,
            allow_tests: false,
            no_merge: false,
            merge_threshold: None,
            dry_run: false,
            session: Some("modes"),
            timeout: 30,
            question: None,
            no_gitignore: false,
            lsp: false,
        }
    }

    #[test]
    fn only_one_relevant_predicate_may_fill_a_free_slot() {
        let one = "def batchReady(items):\n    return len(items)\ndef limited(items, archive):\n    return batchReady(items) > archive\n";
        let queries = [String::from(
            "Is a batch ready above the archive threshold?",
        )];
        let (dir, intent, mut docs) = fixture(one, "sizes.py");
        let mut opts = options(dir.path(), &queries, 2);
        let target = docs.iter().find(|d| d.name == "batchReady").unwrap();
        let mut out = vec![result(target, ContextRole::Support, &intent)];
        for (limit, bytes, tokens) in [(1, None, None), (2, Some(5), None), (2, None, Some(5))] {
            opts.max_results = Some(limit);
            opts.max_bytes = bytes;
            opts.max_tokens = tokens;
            predicate(&mut out, &docs, &opts, &intent);
            assert_eq!(out.len(), 1);
        }
        opts.max_tokens = None;
        predicate(&mut out, &docs, &opts, &intent);
        assert_eq!(out.len(), 2);
        opts.max_results = Some(3);
        predicate(&mut out, &docs, &opts, &intent);
        assert_eq!(out.len(), 2);
        out.pop();
        docs.iter_mut().find(|d| d.name == "limited").unwrap().test = true;
        predicate(&mut out, &docs, &opts, &intent);
        assert_eq!(out.len(), 1);

        for padding in ["".to_owned(), "    # extra work\n".repeat(12)] {
            let pair = format!("{one}def another(items, archive):\n{padding}    return batchReady(items) <= archive\n");
            let (_dir, intent, docs) = fixture(&pair, "sizes.py");
            let get = |name| {
                result(
                    docs.iter().find(|d| d.name == name).unwrap(),
                    ContextRole::Support,
                    &intent,
                )
            };
            let mut page = vec![get("batchReady")];
            predicate(&mut page, &docs, &opts, &intent);
            assert_eq!(page.len(), 1);
            page.push(get("another"));
            predicate(&mut page, &docs, &opts, &intent);
            assert_eq!(page.len(), 2);
        }
    }

    fn compare(source: &str, file: &str, question: &str, limit: usize) -> usize {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(file);
        std::fs::write(&path, source).unwrap();
        let queries = [question.into()];
        let options = options(dir.path(), &queries, limit);
        let intent = Intent::detect(&options).unwrap();
        let docs = collect_definitions(&path, source, &intent, false, None);
        let target = docs.iter().find(|d| d.name == "scaleValue").unwrap();
        let mut page = vec![result(target, ContextRole::Primary, &intent)];
        append(&mut page, &docs, &options, &intent);
        if page.len() == 3 {
            for h in &page[1..] {
                assert!(
                    h.code.contains("wide") || h.code.contains("narrow"),
                    "{}",
                    h.code
                );
                assert_eq!(h.lines.1 + 1 - h.lines.0, h.code.lines().count());
            }
        }
        page.len() - 1
    }

    #[test]
    fn contrasting_local_callers_need_two_labels_and_two_slots() {
        let q = "scaleValue How do narrow and wide modes affect rounding?";
        let go = "package units
func scaleValue(n, width int) int { return n / width }
// Pick chooses the narrow mode.
func Pick(n int) int {
    return scaleValue(n, 4)
}
// Choose selects the wide mode.
func Choose(n int) int {
    return scaleValue(n, 8)
}
";
        assert_eq!(compare(go, "units.go", q, 3), 2);
        assert_eq!(compare(go, "units.go", q, 2), 0);
        assert_eq!(compare(go, "units.go", "How does scaleValue work?", 3), 0);
        assert_eq!(compare(go, "units.go", "scaleValue narrow wide", 3), 0);
        for changed in [
            go.replace("n, 8", "n, 4"),
            go.replace("wide", "narrow"),
            format!("{go}func Third(n int) int {{ return scaleValue(n, 2) }}\n"),
        ] {
            assert_eq!(compare(&changed, "units.go", q, 3), 0, "{changed}");
        }

        let js = "function scaleValue(a, b, c, d) { return a + b + c + d; }
function narrow() { return scaleValue(1, 2, 3, 4); }
function wide() { return scaleValue(1, 2, 3, 5); }
";
        assert_eq!(compare(js, "units.js", q, 3), 2);
        let spread = js
            .replace("1, 2, 3, 4", "...[1, 2], 3, 4")
            .replace("1, 2, 3, 5", "1, 2, ...[3, 4]");
        assert_eq!(compare(&spread, "units.js", q, 3), 0);

        let py = "def scaleValue(n, mode):
    return round(n, mode)
def narrow(n):
    return scaleValue(n, 1)
def wide(n):
    return scaleValue(n, 3)
";
        assert_eq!(compare(py, "units.py", q, 3), 2);
        for extra in [
            "from overrides import *",
            "if enabled:\n    scaleValue = replacement",
        ] {
            let changed = py.replace("def narrow", &format!("{extra}\ndef narrow"));
            assert_eq!(compare(&changed, "units.py", q, 3), 0);
        }
        let shadow = py.replace("wide(n)", "wide(n, scaleValue)");
        assert_eq!(compare(&shadow, "units.py", q, 3), 0);
    }
}
