//! Keep nearby statements in order on sparse exact call pages.
use super::*;

pub(in crate::search) const SITES: usize = 16;

// Divide the same page allowance across matches. Missing positions
// cannot establish that the search was sparse.
pub(in crate::search::search_output) fn width(hits: &[SearchResult], limit: usize) -> usize {
    let count = hits.iter().try_fold(0usize, |n, r| {
        let sites = r.matched_lines.as_ref()?.len();
        (sites > 0 && sites <= SITES - n).then(|| n + sites)
    });
    let Some(n @ 1..) = count else { return 0 };
    ((limit / 64).min(128) / n).min(32)
}

pub(super) fn excerpt(
    query: &str,
    section: &[&SearchResult],
    src: &OutlineSource,
    base: &[OutlineRow],
    budget: &OutlineBudget,
    width: usize,
) -> Option<Vec<(usize, OutlineLineType)>> {
    if !query.ends_with('(') {
        return None;
    }
    let tree = src.tree.as_ref()?;
    let lang = src.language.as_deref()?;
    let file = &section.first()?.file;
    let hidden = budget.hidden.get(Path::new(file));
    let mut shown: BTreeMap<_, _> = base
        .iter()
        .filter_map(|r| Some((r.number?, r.kind)))
        .collect();
    let snapshot_matches = budget
        .page
        .continuation
        .buffer
        .as_ref()
        .and_then(|out| out.call_snapshots.get(Path::new(file)))
        == Some(&delivery::Snapshot::Verified);
    let initial = shown.len();
    for r in base
        .iter()
        .filter(|r| r.kind == OutlineLineType::MatchedLine)
        .take(SITES)
    {
        let Some(start) = r.number else {
            continue;
        };
        let Some(call) = branch::matched_call(tree.root_node(), src, start, query) else {
            continue;
        };
        let Some(owner) = std::iter::successors(call.parent(), |n| n.parent())
            .take(32)
            .find(|n| continuity::callable(n.kind()))
        else {
            continue;
        };
        if owner.has_error() || hidden.is_some_and(|v| v.binary_search(&start).is_ok()) {
            continue;
        }
        let Some(hit) = section
            .iter()
            .copied()
            .find(|r| r.code.len() <= 128 * 1024 && invocation::covered(call, &[r], src))
        else {
            continue;
        };
        // A statement can be a whole result. A clipped larger block
        // must not expose a sibling outside its selected interval.
        let standalone = snapshot_matches
            && std::iter::successors(Some(call), |n| n.parent())
                .take_while(|n| *n != owner)
                .any(|n| {
                    range(n) == hit.lines
                        && n.parent().is_some_and(|parent| {
                            matches!(
                                parent.kind(),
                                "block"
                                    | "statement_list"
                                    | "statement_block"
                                    | "compound_statement"
                            )
                        })
                });
        let last = range(owner).1;
        let end = (start + width)
            .min(last)
            .min(if standalone { last } else { hit.lines.1 });
        if end <= start || !definitions::test_free(tree, src.text, lang, (start, end)) {
            continue;
        }
        // Keep one continuous slice through a nearby decision. Removing
        // intervening source could hide a reassignment or a side effect.
        let mut through = (start + 6).max(range(call).1);
        let mut valid = start;
        for n in start + 1..=end {
            let Some(text) = src.lines.get(n - 1) else {
                break;
            };
            if text.len() > 192
                || hidden.is_some_and(|v| v.binary_search(&n).is_ok())
                || n == last
                    && owner.end_position().column != 0
                    && !text
                        .get(owner.end_position().column..)
                        .is_some_and(|rest| rest.trim().is_empty())
            {
                break;
            }
            if n > start + 4 {
                if let Some(node) = src.node_at(n) {
                    if std::iter::successors(Some(node), |t| t.parent())
                        .take(8)
                        .take_while(|t| range(*t).0 == n)
                        .any(|t| is_guard(t.kind()) || is_exit(t))
                    {
                        through = through.max(n + 3);
                    }
                }
            }
            valid = n;
        }
        for n in start + 1..=through.min(valid) {
            if !src.lines[n - 1].trim().is_empty() {
                shown.entry(n).or_insert(OutlineLineType::NestedContext);
            }
        }
    }
    (shown.len() > initial).then(|| shown.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use OutlineLineType::{MatchedLine, NestedContext};

    // Start with just the lexical matches so the ordinary outline cannot
    // satisfy a positive assertion or mask an unsafe addition.
    fn preview(
        file: &str,
        source: &str,
        query: &str,
        searched: &str,
        hidden: &[usize],
    ) -> Vec<(usize, OutlineLineType)> {
        let src = OutlineSource::new(file, source);
        assert!(
            !src.tree.as_ref().unwrap().root_node().has_error(),
            "{file}: {source}"
        );
        let offsets: Vec<_> = searched
            .lines()
            .enumerate()
            .filter_map(|(i, line)| line.contains(query).then_some(i))
            .collect();
        assert!(!offsets.is_empty());
        let base = outline_rows(
            offsets.iter().map(|&i| (i + 1, MatchedLine)),
            &src.lines,
            file,
            &HashMap::new(),
            0,
            false,
        );
        let hit = SearchResult {
            file: file.into(),
            code: searched.into(),
            lines: (1, searched.lines().count()),
            matched_lines: Some(offsets),
            ..Default::default()
        };
        let mut budget = OutlineBudget::default();
        if !hidden.is_empty() {
            budget.hidden.insert(PathBuf::from(file), hidden.to_vec());
        }
        let lines = width(std::slice::from_ref(&hit), 5000);
        excerpt(query, &[&hit], &src, &base, &budget, lines).unwrap_or_default()
    }

    #[test]
    fn the_call_owns_the_window_even_when_a_callback_starts_on_the_same_line() {
        for (file, source) in [
            ("job.js", "function run() { queue(() => { api.load();\n apply();\n }); outside();\n finish();\n}"),
            ("job.go", "package job\nfunc run() { enqueue(func() { api.load()\n apply()\n }); outside()\n finish()\n}"),
            ("Job.java", "class Job { void run() { queue(() -> { api.load();\n apply();\n }); outside();\n finish();\n} }"),
            ("job.rs", "fn run() { queue(|| { api.load();\n apply();\n }); outside();\n finish();\n}"),
        ] {
            let rows = preview(file, source, ".load(", source, &[]);
            let action = source.lines().position(|line| line.contains("apply()")).unwrap() + 1;
            assert!(rows.contains(&(action, NestedContext)), "{file}: {rows:?}");
            assert!(rows.iter().all(|&(n, _)| n <= action), "{file}: {rows:?}");
        }
    }

    #[test]
    fn overlapping_calls_preserve_both_matches_and_stop_at_the_python_dedent() {
        let code = "def run():\n    a = load()\n    save(a)\n    b = load()\n    return b\ndef other():\n    outside()";
        let rows = preview("job.py", code, "load(", code, &[]);
        assert_eq!(
            rows,
            [
                (2, MatchedLine),
                (3, NestedContext),
                (4, MatchedLine),
                (5, NestedContext),
            ]
        );
    }

    #[test]
    fn a_call_spelling_alone_cannot_open_an_excerpt() {
        for code in [
            "function run() { // load()\n outside();\n}",
            "function run() { log('load()');\n outside();\n}",
            "function load() {\n outside();\n}",
            "load();\noutside();",
        ] {
            assert!(
                preview("job.js", code, "load(", code, &[]).is_empty(),
                "{code}"
            );
        }
    }

    #[test]
    fn tests_in_ancestors_or_sharing_an_action_line_are_excluded() {
        for (file, code) in [
            (
                "job.rs",
                "#[cfg(test)] mod checks { fn run() {\n load();\n secret();\n} }",
            ),
            (
                "job.js",
                "function run() {\n load();\n apply(); test('private', secret);\n}",
            ),
            (
                "job.js",
                "test('private', () => {\n load();\n secret();\n});",
            ),
        ] {
            assert!(preview(file, code, "load(", code, &[]).is_empty(), "{code}");
        }
    }

    #[test]
    fn changed_sibling_text_invalidates_an_unchanged_call() {
        let code = "fn run() {\n load();\n apply();\n}";
        let old = code.replace("apply()", "previous()");
        assert!(!preview("job.rs", code, "load(", code, &[]).is_empty());
        assert!(preview("job.rs", code, "load(", &old, &[]).is_empty());
    }

    #[test]
    fn a_verified_standalone_call_does_not_verify_its_siblings() {
        let source = "fn run() {\n load();\n changed();\n}";
        let src = OutlineSource::new("job.rs", source);
        let hit = SearchResult {
            file: "job.rs".into(),
            lines: (2, 2),
            code: " load();".into(),
            matched_lines: Some(vec![0]),
            ..Default::default()
        };
        let base = outline_rows(
            [(2, MatchedLine)].into_iter(),
            &src.lines,
            "job.rs",
            &HashMap::new(),
            0,
            false,
        );
        let mut budget = OutlineBudget::default();
        assert!(excerpt("load(", &[&hit], &src, &base, &budget, 16).is_none());
        for (before, expected) in [
            (source.to_owned(), true),
            (source.replace("changed()", "previous()"), false),
        ] {
            let mut buffer = delivery::Buffer::new(Default::default());
            let hash = crate::search::file_processing::compute_content_hash(&before, &hit.file);
            buffer
                .call_snapshots
                .insert(PathBuf::from(&hit.file), delivery::Snapshot::Original(hash));
            buffer.verify_call_source(Path::new(&hit.file), source);
            budget.page.continuation.buffer = Some(buffer);
            let rows = excerpt("load(", &[&hit], &src, &base, &budget, 16).unwrap_or_default();
            assert_eq!(rows.contains(&(3, NestedContext)), expected, "{rows:?}");
        }
    }

    #[test]
    fn a_partial_outer_block_is_a_boundary_even_when_the_call_matches() {
        let code = "fn run() {\n load();\n changed();\n}";
        let clipped = "fn run() {\n load();";
        assert!(preview("job.rs", code, "load(", clipped, &[]).is_empty());
    }

    #[test]
    fn hidden_and_oversized_rows_are_barriers_not_holes() {
        let code = "fn run() {\n load();\n save();\n barrier();\n outside();\n}";
        let long = code.replace("barrier()", &format!("log(\"{}\")", "z".repeat(4096)));
        for (source, hidden) in [(code, &[4][..]), (long.as_str(), &[][..])] {
            let rows = preview("job.rs", source, "load(", source, hidden);
            assert_eq!(rows, [(2, MatchedLine), (3, NestedContext)]);
        }
    }

    #[test]
    fn a_distant_condition_cannot_skip_an_intervening_reassignment() {
        let source = "fn run() {\n let mut item = load();\n one();\n two();\n three();\n four();\n five();\n six();\n item = override_value();\n if item {\n  later();\n }\n}";
        let rows = preview("job.rs", source, "load(", source, &[]);
        assert!(!rows.is_empty());
        assert!(rows.contains(&(9, NestedContext)), "{rows:?}");
        assert!(rows.contains(&(11, NestedContext)), "{rows:?}");
    }

    #[test]
    fn merged_hits_spend_one_slot_per_matched_line() {
        let hit = |n| SearchResult {
            matched_lines: Some((0..n).collect()),
            ..Default::default()
        };
        assert!(width(&[hit(1)], 5000) > 0);
        assert_eq!(width(&[hit(2)], 5000), width(&[hit(1), hit(1)], 5000));
        for hits in [
            vec![],
            vec![hit(SITES), hit(1)],
            vec![hit(SITES + 1)],
            vec![hit(0)],
            vec![hit(1), SearchResult::default()],
        ] {
            assert_eq!(width(&hits, 5000), 0);
        }
    }
}
