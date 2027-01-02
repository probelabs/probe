//! A prose question can describe a calculation without naming its function.
//! Look for terms working together locally before falling back to lexical hits.
use super::definitions::{term_mask, FULL_BYTES, FULL_LINES};
use super::support;
use crate::language::{factory::get_language_impl, get_or_parse_tree_pooled, is_test_file};
use crate::models::SearchResult;
use std::path::Path;

mod guard;
pub(super) use guard::guard_caller;

// Common syntax tokens alone cannot connect a block to the subject of
// a question. Keep them searchable but do not reward them as new topics.
fn subject_terms(terms: &[String]) -> u16 {
    terms
        .iter()
        .enumerate()
        .fold(0, |bits, (i, t)| match t.as_str() {
            "new" | "return" | "throw" | "will" => bits,
            _ => bits | (1 << i),
        })
}

// A generic name is fine when the implementation itself ties the concepts
// together. Require more than a single line (e.g. a diagnostic or import).
pub(super) fn has_local_evidence(code: &str, terms: &[String]) -> bool {
    if code.len() > FULL_BYTES || code.lines().count() > FULL_LINES {
        return false;
    }
    let subject = subject_terms(terms);
    let mut seen = 0;
    let mut repeated = 0;
    let mut joint = 0;
    for line in code.lines().map(str::trim_start) {
        if line.starts_with("//") || line.starts_with('#') || line.starts_with('*') {
            continue;
        }
        let bits = term_mask(line, terms) & subject;
        repeated |= seen & bits;
        seen |= bits;
        if bits.count_ones() >= 2 {
            joint += 1;
        }
    }
    // In a tiny function a parameter used in combination with a second
    // concept can establish the same connection as repeated joint hits.
    repeated != 0
        && (joint >= 2 && seen.count_ones() >= 3
            || code.lines().count() <= 8 && seen.count_ones() >= 2)
}

// Merged lexical blocks sometimes span an entire module. Pick a compact
// window with the most distinct terms, breaking ties by match density.
// Slice the source range too, so subsequent pages can still see other hits.
fn localize(hit: &mut SearchResult, terms: &[String]) {
    // Leave ordinary blocks intact. For oversized blocks the renderer also
    // supplies enclosing control flow and dependencies outside this window.
    const WINDOW_LINES: usize = 16;
    if hit.lines.1.saturating_sub(hit.lines.0) < FULL_LINES {
        return;
    }
    let Some(offsets) = hit.matched_lines.as_mut().filter(|v| !v.is_empty()) else {
        return;
    };
    let lines: Vec<_> = hit.code.lines().collect();
    if lines.len() != hit.lines.1 - hit.lines.0 + 1 || offsets.iter().any(|&i| i >= lines.len()) {
        return;
    }
    // File processing normally produces sorted, unique offsets. Keep the
    // bound on the window below independent of that caller invariant.
    offsets.sort_unstable();
    offsets.dedup();
    let masks: Vec<_> = offsets
        .iter()
        .map(|&i| {
            if lines[i].len() <= FULL_BYTES {
                term_mask(lines[i], terms)
            } else {
                0
            }
        })
        .collect();
    let subject = subject_terms(terms);
    let mut best = (0, 0);
    let mut window = 0..1;
    let mut end = 0;
    for (start, &offset) in offsets.iter().enumerate() {
        while end < offsets.len() && offsets[end] < offset + WINDOW_LINES {
            end += 1;
        }
        // At most WINDOW_LINES entries per window, even on dense match sets.
        let bits = masks[start..end].iter().fold(0, |a, b| a | b);
        let score = ((bits & subject).count_ones(), end - start);
        if score > best {
            best = score;
            window = start..end;
        }
    }
    let next = offsets.get(window.end).copied().unwrap_or(lines.len());
    let visible = masks[window.clone()].iter().fold(0, |a, b| a | b);
    let preceding = window
        .start
        .checked_sub(1)
        .map(|i| offsets[i] + 1)
        .unwrap_or_default();
    let kept = &offsets[window];
    let start = kept[0].saturating_sub(1).max(preceding);
    let end = (kept[kept.len() - 1] + 1).min(next - 1);
    hit.code = lines[start..=end].join("\n");
    hit.lines = (hit.lines.0 + start, hit.lines.0 + end);
    hit.matched_lines = Some(kept.iter().map(|&i| i - start).collect());
    hit.tokenized_content = None;
    hit.symbol_signature = None;
    hit.node_type = "code".into();
    hit.parent_context = None;
    let keywords: Vec<_> = terms
        .iter()
        .enumerate()
        .filter(|(i, _)| visible & (1 << i) != 0)
        .map(|(_, term)| term.clone())
        .collect();
    hit.block_unique_terms = Some(keywords.len());
    hit.block_total_matches = Some(keywords.len());
    hit.matched_keywords = Some(keywords);
}

// A lexical hit can be a slice of several symbols. Only use a precise
// callable span to establish a link, and bound any extra source reads.
fn with_callable<T>(
    hit: &SearchResult,
    check: impl FnOnce(tree_sitter::Node<'_>, &str) -> T,
) -> Option<T> {
    let path = Path::new(&hit.file);
    if std::fs::metadata(path).ok()?.len() > 512 * 1024 {
        return None;
    }
    let src = std::fs::read_to_string(path).ok()?;
    let tree = get_or_parse_tree_pooled(&hit.file, &src, path.extension()?.to_str()?).ok()?;
    let focus = support::focus_node(tree.root_node(), hit.lines)?;
    Some(check(focus, &src))
}

fn check_callable(
    hit: &SearchResult,
    check: impl FnOnce(tree_sitter::Node<'_>, &str) -> bool,
) -> Option<bool> {
    with_callable(hit, |focus, src| !focus.has_error() && check(focus, src))
}

// Wiring and the implementation can live in different files. A short
// caller may match far fewer terms than the implementation. Require the
// same named symbol in the declaration and reference, plus independent
// evidence for another part of the question.
fn companion(first: &SearchResult, hit: &SearchResult, terms: &[String], novel: u16) -> bool {
    const MAX_LINES: usize = 24;
    let primary = Path::new(&first.file);
    let path = Path::new(&hit.file);
    if novel == 0
        || primary == path
        || primary.parent() != path.parent()
        || primary.extension() != path.extension()
        || is_test_file(path)
        || hit.code.len() > FULL_BYTES
        || hit.lines.1.saturating_sub(hit.lines.0) >= MAX_LINES
    {
        return false;
    }
    let Some(name) = primary.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    if name.len() < 4
        || !hit.code.contains(name)
        || term_mask(name, terms) & subject_terms(terms) == 0
    {
        return false;
    }
    let declared = check_callable(first, |focus, src| {
        std::iter::successors(Some(focus), |n| n.parent()).any(|n| {
            n.child_by_field_name("name")
                .is_some_and(|id| support::text(id, src) == name)
        })
    });
    if declared != Some(true) {
        return false;
    }
    check_callable(hit, |focus, src| {
        if !support::references(focus, src, None).contains_key(&(name, false)) {
            return false;
        }
        // Require an identifier on two distinct lines. A log message,
        // comment or repeated term in the signature cannot qualify.
        let mut rows = [0u16; MAX_LINES];
        let mut cursor = focus.walk();
        let mut stack = vec![];
        stack.extend(focus.child_by_field_name("body"));
        while let Some(node) = stack.pop() {
            if matches!(
                node.kind(),
                "identifier" | "field_identifier" | "property_identifier"
            ) {
                if let Some(bits) = (node.start_position().row + 1)
                    .checked_sub(hit.lines.0)
                    .and_then(|row| rows.get_mut(row))
                {
                    *bits |= term_mask(support::text(node, src), terms) & novel;
                }
            }
            stack.extend(node.named_children(&mut cursor));
        }
        let mut seen = 0;
        for bits in rows {
            if bits & seen != 0 {
                return true;
            }
            seen |= bits;
        }
        false
    }) == Some(true)
}

// A short description may have more query words than the operation it
// describes. Compare syntax in a bounded set of already loaded excerpts.
// Never substitute a fragment for the file's cached syntax tree.
#[derive(Default)]
struct Roles {
    comments: u16,
    identifiers: u16,
    decisions: u16,
    computed: bool,
}

fn roles(hit: &SearchResult, terms: &[String]) -> Option<Roles> {
    use crate::language::{get_pooled_parser, return_pooled_parser};
    if hit.code.len() > FULL_BYTES
        || hit.lines.1.saturating_sub(hit.lines.0) >= FULL_LINES
        || hit.code.lines().count() != hit.lines.1.checked_sub(hit.lines.0)? + 1
    {
        return None;
    }
    let path = Path::new(&hit.file);
    if is_test_file(path) {
        return None;
    }
    let ext = path.extension()?.to_str()?;
    let mut parser = get_pooled_parser(ext).ok()?;
    let tree = parser.parse(&hit.code, None);
    return_pooled_parser(ext, parser);
    let tree = tree?;
    let mut result = Roles::default();
    let mut cursor = tree.walk();
    let subject = subject_terms(terms);
    let mut stack = vec![(tree.root_node(), false)];
    while let Some((node, inside)) = stack.pop() {
        let kind = node.kind();
        if kind.contains("comment") {
            result.comments |= term_mask(support::text(node, &hit.code), terms) & subject;
        } else if matches!(
            kind,
            "identifier"
                | "property_identifier"
                | "field_identifier"
                | "constant"
                | "shorthand_property_identifier"
        ) {
            let mask = term_mask(support::text(node, &hit.code), terms) & subject;
            result.identifiers |= mask;
            if inside {
                result.decisions |= mask;
            }
        } else if !kind.contains("string") {
            result.computed |= super::search_output::is_function(kind)
                || matches!(
                    kind,
                    "integer"
                        | "integer_literal"
                        | "number"
                        | "float"
                        | "float_literal"
                        | "int_literal"
                        | "decimal_integer_literal"
                        | "binary_expression"
                        | "binary_operator"
                        | "binary"
                        | "return_statement"
                        | "return"
                        | "boolean_operator"
                        | "true"
                        | "false"
                );
            let branch = inside
                || (super::search_output::is_guard(kind)
                    && !node.has_error()
                    && node.end_position().row > node.start_position().row);
            stack.extend(node.named_children(&mut cursor).map(|c| (c, branch)));
        }
    }
    Some(result)
}

fn compete(scored: &mut [(f64, u16, SearchResult)], terms: &[String]) {
    let Some((best, _, top)) = scored.first() else {
        return;
    };
    if *best <= 0. || scored.len() < 2 || top.lines.1.saturating_sub(top.lines.0) >= 12 {
        return;
    }
    let Some(primary) = roles(top, terms) else {
        return;
    };
    if primary.decisions != 0 {
        return;
    }
    let described = primary.comments & !primary.identifiers != 0 && !primary.computed;
    for i in 1..scored.len().min(8) {
        let (_, bits, other) = &scored[i];
        let covering = other.file == top.file
            && other.lines.0 <= top.lines.0
            && other.lines.1 >= top.lines.1
            && other.lines != top.lines;
        if bits.count_ones() < 2 || (!covering && (!described || bits & primary.comments == 0)) {
            continue;
        }
        let Some(candidate) = roles(other, terms) else {
            continue;
        };
        // When the compact block is nested inside another match, the
        // operation can use a different part of the question. Across
        // competing blocks we require terms from the description itself.
        if candidate.decisions == 0 || (!covering && candidate.decisions & primary.comments == 0) {
            continue;
        }
        let score = *best;
        if covering {
            let first = top.lines.0 - other.lines.0;
            let last = top.lines.1 - other.lines.0;
            let rows = scored[i].2.matched_lines.get_or_insert_with(Vec::new);
            rows.extend(first..=last);
            rows.sort_unstable();
            rows.dedup();
        }
        // Inherit the winning lexical score. Keep any independent peers
        // above the usual cutoff, excluding the weaker duplicate below it.
        scored[i].0 = score;
        scored[0].0 *= 0.4;
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        break;
    }
}

// Keep strong neighbors and matches that introduce new terms. Avoid
// spending the result budget on many repeats of the same weak mention.
pub(super) fn select(results: &mut Vec<SearchResult>, terms: &[String]) {
    let subject = subject_terms(terms);
    let mut scored: Vec<_> = results
        .drain(..)
        .take(64)
        .map(|mut hit| {
            localize(&mut hit, terms);
            let path = Path::new(&hit.file);
            let extension = path.extension().and_then(|s| s.to_str()).unwrap_or("");
            let mut score = hit.score.unwrap_or_default();
            if matches!(
                extension,
                "md" | "markdown" | "yml" | "yaml" | "html" | "htm"
            ) || get_language_impl(extension).is_none()
            {
                score *= 0.4;
            } else if is_test_file(path) && !terms.iter().any(|t| t == "test") {
                score *= 0.6;
            }
            let bits = hit
                .matched_keywords
                .iter()
                .flatten()
                .fold(0u16, |bits, key| {
                    match terms.iter().position(|t| t == key) {
                        Some(i) => bits | (1 << i),
                        None => bits,
                    }
                });
            // The lexical tokenizer can split or stem query terms
            // differently. Keep filename matches and verify the body with
            // the same identifier normalization used for large windows.
            let visible = if hit.code.len() <= FULL_BYTES {
                term_mask(&hit.code, terms)
            } else {
                0
            };
            let bits = (bits | visible) & subject;
            score *= 1. + bits.count_ones() as f64;
            (score, bits, hit)
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    compete(&mut scored, terms);
    let Some(&(best, _, _)) = scored.first() else {
        return;
    };
    let mut covered = 0;
    for (score, bits, mut hit) in scored {
        if results.len() == 4 {
            break;
        }
        if score < best * 0.5 {
            if results.first().is_some_and(|first| {
                !results.iter().any(|r| r.file == hit.file)
                    && companion(first, &hit, terms, bits & !covered)
            }) {
                // Keep lexical ordering and normal AST outline compaction.
                hit.score = Some(score);
                hit.rank = Some(results.len() + 1);
                results.push(hit);
                break;
            }
            continue;
        }
        if let Some(first) = results.first() {
            if bits & !covered == 0
                && (score < best * 0.7 || first.file != hit.file || results.len() >= 2)
            {
                continue;
            }
        }
        covered |= bits;
        hit.score = Some(score);
        hit.rank = Some(results.len() + 1);
        results.push(hit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::definitions::term;

    fn terms() -> Vec<String> {
        ["compress", "buffer", "flush"].map(term).to_vec()
    }

    #[test]
    fn body_evidence_requires_agreement_across_lines() {
        assert!(has_local_evidence(
            "fn run(buffer: Buffer) {\n   compress(buffer);\n   flush(buffer);\n}",
            &terms()
        ));
        assert!(!has_local_evidence(
            "fn run() {\n  // compress buffer\n  warn!(\"compress buffer flush\");\n}",
            &terms()
        ));
    }

    #[test]
    fn syntax_does_not_justify_a_definition_match() {
        assert!(!has_local_evidence(
            "fn run(buffer: Buffer) {\n return buffer;\n}",
            &["buffer", "return"].map(term)
        ));
    }

    #[test]
    fn lexical_window_preserves_offsets_and_unseen_ranges() {
        let mut hit = SearchResult {
            lines: (10, 111),
            code: format!(
                "{}compress(buffer);\nflush(buffer);",
                "buffer();\n".repeat(100)
            ),
            matched_lines: Some(vec![2, 1, 3, 0, 101, 100, 100]),
            matched_keywords: Some(vec!["stale".into()]),
            ..Default::default()
        };
        localize(&mut hit, &terms());
        assert_eq!(hit.lines, (109, 111));
        assert_eq!(hit.matched_lines.as_deref(), Some(&[1, 2][..]));
        assert_eq!(hit.code.lines().nth(1), Some("compress(buffer);"));
        assert_eq!(hit.matched_keywords, Some(terms()));
    }

    #[test]
    fn dense_window_does_not_cache_the_next_match_or_claim_other_terms() {
        let mut hit = SearchResult {
            lines: (5, 104),
            code: format!("compress(buffer);\n{}flush();", "buffer();\n".repeat(98)),
            matched_lines: Some((0..100).rev().collect()),
            matched_keywords: Some(terms()),
            ..Default::default()
        };
        localize(&mut hit, &terms());
        assert_eq!(hit.lines, (5, 20));
        assert_eq!(hit.matched_lines, Some((0..16).collect()));
        assert_eq!(hit.matched_keywords, Some(terms()[..2].to_vec()));
        assert_eq!(hit.block_unique_terms, Some(2));
        assert_eq!(hit.code.lines().count(), 16);
    }

    #[test]
    fn declaration_and_executable_reference_can_bridge_a_score_gap() {
        let dir = tempfile::tempdir().unwrap();
        let source = |file: &str, body: &str, score| {
            let path = dir.path().join(format!("{file}.java"));
            std::fs::write(&path, format!("class {file} {{\n{body}\n}}\n")).unwrap();
            SearchResult {
                file: path.to_string_lossy().into_owned(),
                code: body.into(),
                lines: (2, body.lines().count() + 1),
                score: Some(score),
                ..Default::default()
            }
        };
        let mut results = vec![
            source("FrameBuffer", "void encode() {\n compress(buffer);\n}", 10.),
            source(
                "Comment",
                "void run() {\n // new FrameBuffer()\n int flush = 1;\n schedule(flush);\n}",
                2.,
            ),
            source(
                "Logged",
                "void run() {\n encode(new FrameBuffer());\n log(\"flush\");\n // flush\n}",
                2.,
            ),
            source(
                "Runner",
                "void run() {\n int flush = 1;\n schedule(flush, new FrameBuffer());\n}",
                1.,
            ),
        ];
        select(&mut results, &terms());
        assert_eq!(results.len(), 2);
        assert!(results[1].file.ends_with("Runner.java"));
        assert_eq!(results[1].context_role, None);
        assert_eq!(results[1].rank, Some(2));
    }

    #[test]
    fn inflected_source_outranks_repeated_markup() {
        let mut results = vec![SearchResult {
            file: "stream.rs".into(),
            code: "compressing(buffers); flushing(buffers);".into(),
            matched_keywords: Some(vec!["compressing".into(), "flushing".into()]),
            score: Some(1.),
            ..Default::default()
        }];
        for file in ["docs.md", "test.yml", "example.html"] {
            results.push(SearchResult {
                file: file.into(),
                code: "compress buffer flush".repeat(2),
                matched_keywords: Some(terms()),
                score: Some(1.2),
                ..Default::default()
            });
        }
        select(&mut results, &terms());
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].file, "stream.rs");
    }

    #[test]
    fn complementary_matches_survive_repeated_mentions() {
        let mut results = vec![];
        for (file, keys) in [
            ("a.rs", vec!["compress", "buffer"]),
            ("b.rs", vec!["compress", "buffer"]),
            ("c.rs", vec!["buffer", "flush"]),
            ("d.rs", vec!["buffer"]),
        ] {
            results.push(SearchResult {
                file: file.into(),
                matched_keywords: Some(keys.into_iter().map(term).collect()),
                score: Some(1.),
                ..Default::default()
            });
        }
        select(&mut results, &terms());
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].file, "a.rs");
        assert_eq!(results[1].file, "c.rs");
    }
}
