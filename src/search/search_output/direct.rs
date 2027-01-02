//! Finish an underfilled page with evidence for missing identifiers.
//! No second search. A candidate has to come from a real matched row in
//! the same scope, and nothing already printed can be displaced.
use super::*;
use crate::search::search_runner::oversized::{SCAN_BLOCKS, SCAN_BYTES};

pub(super) fn contains(line: &str, name: &str) -> bool {
    line.contains(name)
        && line
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .any(|w| w == name)
}

// Keep the two optional slots for names with no visible declaration.
pub(super) fn note_declarations(budget: &mut OutlineBudget, src: &OutlineSource, names: &[String]) {
    use crate::search::support::{range, text};
    for &row in &budget.shown {
        let Some(line) = row.checked_sub(1).and_then(|i| src.lines.get(i)) else {
            continue;
        };
        if !names
            .iter()
            .any(|n| !budget.declared.contains(n) && contains(line, n))
        {
            continue;
        }
        if let Some(id) = invocation::enclosing(src, row).and_then(function_name) {
            if range(id).0 == row && names.iter().any(|n| n == text(id, src.text)) {
                budget.declared.insert(text(id, src.text).to_owned());
            }
        }
    }
}

// Quoted alternatives often fill every name with calls before the raw
// block limiter reaches the declarations. Only supplement from actual
// lexical hits, and only if a complete short declaration fits unchanged.
fn short_declaration<'a>(
    hit: &SearchResult,
    src: &OutlineSource<'_>,
    direct: &[usize],
    names: &'a [String],
) -> Option<(&'a str, Vec<OutlineRow>)> {
    use crate::search::support::{range, text};
    for &offset in direct {
        let row = hit.lines.0.checked_add(offset)?;
        let Some(node) = invocation::enclosing(src, row) else {
            continue;
        };
        let Some((id, outer)) = invocation::requested_declaration(node) else {
            continue;
        };
        let (start, end) = range(outer);
        if range(id).0 != row
            || start == end
            || node.child_by_field_name("body").is_none()
            || !completion::isolated(outer, src.text)
        {
            continue;
        }
        let Some(name) = names.iter().find(|n| n.as_str() == text(id, src.text)) else {
            continue;
        };
        if !invocation::covered(outer, &[hit], src)
            || !crate::search::definitions::test_free(
                src.tree.as_ref()?,
                src.text,
                src.language.as_deref()?,
                (start, end),
            )
        {
            continue;
        }
        let rows = (start..=end)
            .map(|n| OutlineRow {
                number: Some(n),
                text: src.lines[n - 1].to_owned(),
                kind: if n == row {
                    OutlineLineType::MatchedLine
                } else {
                    OutlineLineType::NestedContext
                },
            })
            .collect();
        return Some((name, rows));
    }
    None
}

pub(super) fn append(
    budget: &mut OutlineBudget,
    primary: &[&SearchResult],
    skipped: &[SearchResult],
    paging: &overflow::Paging,
    xml: bool,
    limits: Option<&SearchLimits>,
) -> usize {
    let Some(cap) = budget.max_tokens else {
        return 0;
    };
    // A continuation must never rediscover a declaration from a prior page.
    // Keep the existing missing-name pass first in priority.
    let declarations = budget.missing.is_empty();
    if (declarations
        && (paging.quoted_tail.is_none()
            || paging.mixed_names
            || paging.requested_names.len() < 2
            || paging.continuing_alternatives
            || !paging.printed.is_empty()))
        || budget.omitted_primary
        || budget.truncated
        || budget.page.deferred_matches
        || !budget.dropped.is_empty()
        || budget.tokens == 0
        || budget.max_bytes.is_some()
    {
        return 0;
    }
    let slots = limits
        .and_then(|l| l.max_results)
        .unwrap_or(usize::MAX)
        .saturating_sub(primary.len())
        .min(2);
    let mut added = 0;
    let mut scanned = 0;
    let mut source_left = 1024 * 1024u64;
    let mut attempts = 0;
    let mut allowance = cap.saturating_sub(cap / 4).saturating_sub(budget.tokens);
    let tail = paging.quoted_tail.as_deref().map_or(skipped, Vec::as_slice);
    let mut requested = Vec::new();
    if declarations {
        requested.extend(
            paging
                .requested_names
                .iter()
                .filter(|name| !budget.declared.contains(*name))
                .cloned(),
        );
    }
    let mut hidden = HashMap::new();
    let mut hashes = HashMap::new();
    let mut cache: HashMap<PathBuf, Arc<String>> = HashMap::new();
    for (index, hit) in tail.iter().take(SCAN_BLOCKS).enumerate() {
        let names = if declarations {
            &requested
        } else {
            &budget.missing
        };
        if added >= slots || attempts == 4 || allowance < 48 || names.is_empty() {
            break;
        }
        scanned += hit.code.len();
        if scanned > SCAN_BYTES {
            break;
        }
        let Some(matches) = hit.matched_lines.as_deref() else {
            continue;
        };
        let path = Path::new(&hit.file);
        if declarations
            && (hit.lines.0 == 0
                || hit.lines.1.saturating_sub(hit.lines.0) >= FULL_LINES
                || hit.code.len() > FULL_BYTES
                || !matches.iter().any(|&i| i < 4)
                || primary.iter().any(|p| p.file == hit.file)
                || crate::language::is_test_file(path)
                || !crate::search::definitions::safe_target(path))
        {
            continue;
        }
        if hit.context_role.is_some()
            || hit.matched_by_filename == Some(true)
            || hit.file.is_empty()
            || !names.iter().any(|name| hit.code.contains(name.as_str()))
            || primary
                .iter()
                .any(|p| p.file == hit.file && p.lines.0 <= hit.lines.1 && hit.lines.0 <= p.lines.1)
        {
            continue;
        }
        let lines: Vec<_> = hit.code.lines().collect();
        let direct: Vec<_> = matches
            .iter()
            .copied()
            .filter(|&i| {
                lines
                    .get(i)
                    .is_some_and(|line| names.iter().any(|name| contains(line, name)))
            })
            .collect();
        if direct.is_empty() {
            continue;
        }

        // Reopen with the same source filtering as the main outline. A row
        // must still agree with the text that originally matched.
        attempts += 1;
        if !cache.contains_key(path) {
            let Some(left) = std::fs::metadata(path)
                .ok()
                .and_then(|m| source_left.checked_sub(m.len()))
            else {
                continue;
            };
            source_left = left;
            cache.extend(outline_cache_with_hashes(
                &[hit],
                paging.exclude_tests,
                &mut hidden,
                paging.remember_rows.then_some(&mut hashes),
                None,
            ));
        }
        let Some(text) = cache.get(path) else {
            continue;
        };
        let src = OutlineSource::new(&hit.file, text);
        let start = hit.lines.0.saturating_sub(1);
        if direct.iter().any(|&i| {
            src.lines.get(start + i).is_none_or(|s| {
                if i == 0 {
                    s.trim_start() != lines[i].trim_start()
                } else {
                    *s != lines[i]
                }
            })
        }) {
            continue;
        }
        let seen = budget.direct_rows.entry(hit.file.clone()).or_default();
        let previous = paging.shown_declarations.get(&hit.file);
        let (declaration, rows) = if declarations {
            let Some((name, rows)) = short_declaration(hit, &src, &direct, names) else {
                continue;
            };
            if rows
                .iter()
                .filter_map(|r| r.number)
                .any(|n| seen.contains(&n) || previous.is_some_and(|spans| spans.contains(n)))
            {
                continue;
            }
            (Some(name.to_owned()), rows)
        } else {
            let mut narrowed = hit.clone();
            narrowed.matched_lines = Some(direct);
            let (mut selected, closings) = file_outline(&[&narrowed], &src, None);
            paging.omit_previous_rule(&hit.file, &src, &mut selected);
            let mut focused = overflow::Paging::default();
            focused.compact_first = true;
            focused.supplemental = true;
            focused.focus_names(&budget.missing.join(" "));
            focused.focus(&src, &mut selected, &mut Vec::new());
            // A parent and tiny gaps may be shared by otherwise disjoint methods.
            let rows = render_outline(
                selected.into_iter().filter(|(n, _)| !seen.contains(n)),
                &src.lines,
                &hit.file,
                &closings,
                0,
                xml,
                |n| !seen.contains(&n) && !previous.is_some_and(|spans| spans.contains(n)),
            );
            (None, rows)
        };
        let mut trial = OutlineBudget {
            max_tokens: Some(allowance),
            ..Default::default()
        };
        let block = trial.render(&rows, xml, false, false);
        if !trial.dropped.is_empty() || trial.shown.is_empty() || trial.truncated {
            continue;
        }
        let cost = count_tokens(&block) + count_tokens(&hit.file) + 12;
        if cost > allowance || declarations && cost > 640 {
            continue;
        }
        if let Some(name) = declaration {
            requested.retain(|n| *n != name);
        } else {
            let before = budget.missing.len();
            budget.missing.retain(|name| {
                !rows
                    .iter()
                    .any(|r| r.kind == OutlineLineType::MatchedLine && contains(&r.text, name))
            });
            if budget.missing.len() == before {
                continue;
            }
        }
        // Use the same snapshot check as primary rows. A file can be
        // edited between rendering and committing the caller's session.
        if declarations && paging.remember_rows {
            let mut printed = repeats::verified(&rows, &src.lines, &trial.shown);
            if let Some(masked) = hidden.get(path) {
                printed.retain(|n| masked.binary_search(n).is_err());
            }
            if !printed.is_empty() {
                let hash = hashes
                    .get(path)
                    .cloned()
                    .unwrap_or_else(|| format!("{:x}", md5::compute(src.text.as_bytes())));
                budget.page.printed.push((hit.file.clone(), hash, printed));
            }
        }
        seen.extend(&trial.shown);
        allowance -= cost;
        budget.tokens += trial.tokens;
        budget.bytes += trial.bytes;
        if !budget.page.continuation.replay {
            if xml {
                println!("\n<file path=\"{}\">\n", escape_xml(&hit.file));
            } else {
                budget
                    .page
                    .continuation
                    .line(format_args!("\n---\nFile: {}\n", hit.file));
            }
        }
        budget.page.continuation.block(&hit.file, &block);
        if xml {
            println!("</file>");
        }
        if let Some(batch) = budget.batch.as_mut() {
            batch.observe(&hit.file, &rows, &trial.shown);
        }
        // A split-word search can have more matches in this same function.
        // Cache displayed rows only. Keep a partial block in the retry list.
        for span in trial.shown.chunk_by(|a, b| a.checked_add(1) == Some(*b)) {
            budget
                .page
                .ranges
                .push((hit.file.clone(), (span[0], span[span.len() - 1])));
        }
        if paging.quoted_tail.is_none()
            && matches
                .iter()
                .all(|&i| trial.shown.binary_search(&(hit.lines.0 + i)).is_ok())
        {
            budget.page.completed_skips.push(index);
        }
        added += 1;
    }
    added
}

#[cfg(test)]
mod declaration_tests {
    use super::*;

    fn candidate(root: &Path, file: &str, code: &str, matched: usize) -> SearchResult {
        let path = root.join(file);
        std::fs::write(&path, code).unwrap();
        SearchResult {
            file: path.to_str().unwrap().to_owned(),
            code: code.to_owned(),
            lines: (1, code.lines().count()),
            matched_lines: Some(vec![matched]),
            ..Default::default()
        }
    }

    fn page(tail: Vec<SearchResult>) -> overflow::Paging {
        let mut p = overflow::Paging::default();
        p.requested_names = vec!["load_entry".into(), "store_entry".into()];
        p.quoted_tail = Some(Arc::new(tail));
        p
    }

    fn first_page() -> OutlineBudget {
        let mut b = OutlineBudget {
            tokens: 120,
            max_tokens: Some(5_000),
            ..Default::default()
        };
        b.page.continuation.replay = true;
        b
    }

    #[test]
    fn quoted_tail_respects_export_and_single_binding_boundaries() {
        let tmp = tempfile::tempdir().unwrap();
        for (source, expected) in [
            ("export function load_entry() {\n  return 1;\n}", 1),
            ("export const load_entry = () => {\n  return 1;\n};", 1),
            ("const load_entry = () => {\n  return 1;\n}, other = 42;", 0),
        ] {
            let hit = candidate(tmp.path(), "source.ts", source, 0);
            let mut b = first_page();
            assert_eq!(
                append(&mut b, &[], &[], &page(vec![hit]), false, None),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn quoted_tail_uses_the_declaration_and_credits_only_visible_rows() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let caller = candidate(
            root,
            "client.c",
            "void run(void) { store_entry(load_entry()); }",
            0,
        );
        let second_call = candidate(
            root,
            "log.c",
            "void report(void) {\n    load_entry();\n}",
            1,
        );
        let source = candidate(
            root,
            "cache.c",
            "int\nload_entry(void) {\n\n    return 42;\n}",
            1,
        );
        let p = page(vec![second_call, source.clone(), source.clone()]);
        let mut b = first_page();
        assert_eq!(append(&mut b, &[&caller], &[], &p, false, None), 1);
        assert_eq!(
            b.page.ranges,
            vec![(source.file.clone(), (1, 2)), (source.file, (4, 5))]
        );
        assert!(b.page.completed_skips.is_empty());
        assert!(b.tokens > 120 && b.tokens < 5_000);
    }

    #[test]
    fn quoted_tail_rejects_changed_or_hidden_code_and_test_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let body = "fn load_entry() {\n    load();\n}";
        let old = candidate(root, "store.rs", body, 0);
        std::fs::write(&old.file, body.replace("load();", "moved();")).unwrap();
        let hidden = candidate(
            root,
            "store_test.go",
            "func load_entry() {\n    load()\n}",
            0,
        );
        let sibling = candidate(
            root,
            "cache.rs",
            "fn load_entry() {\n    load();\n} fn other() {}",
            0,
        );
        let mut b = first_page();
        assert_eq!(
            append(
                &mut b,
                &[],
                &[],
                &page(vec![old, hidden, sibling]),
                false,
                None
            ),
            0
        );
        assert_eq!(b.tokens, 120);
        assert!(b.page.ranges.is_empty());
    }

    #[test]
    fn quoted_tail_respects_reserved_tokens_and_continuations() {
        let tmp = tempfile::tempdir().unwrap();
        let source = candidate(
            tmp.path(),
            "reader.rs",
            "fn load_entry() {\n    load();\n}",
            0,
        );
        let mut p = page(vec![source.clone()]);
        let mut b = first_page();
        b.max_tokens = Some(160);
        assert_eq!(append(&mut b, &[], &[], &p, false, None), 0);
        b.max_tokens = Some(5000);
        p.continuing_alternatives = true;
        assert_eq!(append(&mut b, &[], &[], &p, false, None), 0);
        p.continuing_alternatives = false;
        assert_eq!(append(&mut b, &[&source], &[], &p, false, None), 0);
        assert_eq!(append(&mut b, &[], &[], &p, false, None), 1);
    }

    #[test]
    fn prior_definitions_and_dropped_primary_rows_do_not_spend_tail_slots() {
        let tmp = tempfile::tempdir().unwrap();
        let code = "fn load_entry() {
    store_entry();
}";
        let load = candidate(tmp.path(), "load.rs", code, 0);
        let store = candidate(
            tmp.path(),
            "store.rs",
            "fn store_entry() {
    work();
}",
            0,
        );
        let mut p = page(vec![load, store.clone()]);
        p.remember_rows = true;
        let mut b = first_page();
        b.shown = vec![1, 2, 3];
        note_declarations(
            &mut b,
            &OutlineSource::new("base.rs", code),
            &p.requested_names,
        );
        assert_eq!(b.declared.len(), 1);
        assert!(b.declared.contains("load_entry"));
        b.omitted_primary = true;
        assert_eq!(append(&mut b, &[], &[], &p, false, None), 0);
        b.omitted_primary = false;
        assert_eq!(append(&mut b, &[], &[], &p, false, None), 1);
        assert_eq!(b.page.printed.len(), 1);
        assert_eq!(b.page.printed[0].0, store.file);
        assert_eq!(
            b.page.printed[0].1,
            format!("{:x}", md5::compute(store.code.as_bytes()))
        );
    }
}
