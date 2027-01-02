//! Optional exact range in a uniquely named file. No symbol or call claim.
use super::super::search_output::{completion::isolated, is_function};
use super::*;
use crate::models::DeferredRead;
use support::{range, text};

fn parts(s: &str) -> Option<Vec<String>> {
    if s.len() > 100
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return None;
    }
    let mut pieces = Vec::new();
    words(s, |piece| pieces.push(piece.to_ascii_lowercase()));
    (pieces.len() >= 2 && pieces.iter().all(|p| p.len() >= 2)).then_some(pieces)
}

// Gather independent identifier evidence in bounded callables. A
// nested closure contributes to its enclosing function, but prefer the
// narrower span when it supplies all the evidence. Decline sibling ties.
fn target(root: Node, src: &str, terms: &[String], stem: &str) -> Option<(usize, usize)> {
    if root.has_error() || root.descendant_count() > 40000 {
        return None;
    }
    let exclude = term_mask(stem, terms);
    let mut calls: Vec<(Node, u16, Option<usize>)> = Vec::new();
    let mut nodes = vec![(root, None)];
    while let Some((n, mut scope)) = nodes.pop() {
        let kind = n.kind();
        if n.is_extra() || kind.contains("comment") || kind.contains("string") {
            continue;
        }
        if is_function(kind) {
            let (lo, hi) = range(n);
            if hi - lo < FULL_LINES && n.byte_range().len() <= FULL_BYTES {
                calls.push((n, 0, scope));
                scope = Some(calls.len() - 1);
            }
            // Names and unused parameters are weak evidence. Follow only
            // the implementation, including expression-bodied closures.
            if let Some(body) = n.child_by_field_name("body") {
                nodes.push((body, scope));
            }
            continue;
        } else if kind.ends_with("identifier") || kind == "name" {
            if let Some(i) = scope {
                calls[i].1 |= term_mask(text(n, src), terms) & !exclude;
            }
            continue;
        }
        nodes.extend(n.named_children(&mut n.walk()).map(|child| (child, scope)));
    }
    for i in (0..calls.len()).rev() {
        let (_, hits, parent) = calls[i];
        if let Some(p) = parent {
            calls[p].1 |= hits;
        }
    }
    let best = calls.iter().map(|(_, hits, _)| hits.count_ones()).max()?;
    if best < 2 {
        return None;
    }
    let mut candidates = calls
        .iter()
        .filter(|(_, hits, _)| hits.count_ones() == best);
    let (selected, _, _) = *candidates
        .clone()
        .min_by_key(|(node, _, _)| node.byte_range().len())?;
    if !candidates.all(|&(n, _, _)| {
        n.start_byte() <= selected.start_byte() && n.end_byte() >= selected.end_byte()
    }) {
        return None;
    }
    // Allow wrapping calls and exports on these rows. Never widen to an
    // enclosing block or the whole file to swallow a sibling statement.
    let span = range(selected);
    let mut boundary = selected;
    while !isolated(boundary, src) {
        let parent = boundary.parent()?;
        if range(parent) != span
            || parent.parent().is_none()
            || boundary.kind().ends_with("_statement")
        {
            return None;
        }
        boundary = parent;
    }
    Some(span)
}

pub(super) fn offer(
    out: &mut [SearchResult],
    pool: &[&EarlyRankResult],
    allowed: &HashSet<PathBuf>,
    intent: &Intent,
    options: &SearchOptions<'_>,
) -> Option<()> {
    let [query] = options.queries else {
        return None;
    };
    if options.dry_run
        || options.session.is_none()
        || options.max_bytes.is_some()
        || options.max_tokens.is_some_and(|n| n < 2000)
        || options.max_results.is_some_and(|n| n <= out.len())
        || query.contains([':', '"', '|', '*', '!', '/', '\\', '>', '<'])
        || query
            .split_whitespace()
            .any(|w| matches!(w, "AND" | "OR" | "NOT") || w.starts_with(['-', '+']))
        || options.lsp
        || options.no_merge
        || options.exclude_filenames
        || options.exact
        || options.files_only
        || options.reranker != "bm25"
        || query.len() > 2048
        || !out.first()?.deferred_reads.is_empty()
        || asks_for_usage(query, true)
    {
        return None;
    }
    let names: HashSet<_> = query
        .split_whitespace()
        .filter_map(|s| parts(s.trim_matches(|c: char| !c.is_alphanumeric() && c != '_')))
        .collect();
    if names.is_empty() {
        return None;
    }
    // Skip unrelated stems without allocating identifier parts for
    // every file in the search scope.
    let initials: HashSet<_> = names.iter().map(|v| v[0].as_bytes()[0]).collect();
    let matches = |p: &Path| {
        p.file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| {
                s.bytes()
                    .find(u8::is_ascii_alphanumeric)
                    .is_some_and(|b| initials.contains(&b.to_ascii_lowercase()))
            })
            .and_then(parts)
            .is_some_and(|v| names.contains(&v))
    };
    let file = pool
        .iter()
        .take(CANDIDATE_FILES)
        .find(|f| matches(&f.path))?;
    let path = &file.path;
    let ext = path.extension()?.to_str()?;
    if !allowed.contains(path)
        || is_test_file(path)
        || !safe_target(path)
        || out.iter().any(|r| Path::new(&r.file) == path)
        || !crate::extract::can_suggest(path)
        || allowed.iter().any(|p| p != path && matches(p))
    {
        return None;
    }
    let lang = get_language_impl(ext)?;
    let src = related::read_bounded(path)?;
    let tree = get_or_parse_tree_pooled(&path.to_string_lossy(), &src, ext).ok()?;
    let stem = path.file_stem()?.to_str()?;
    let span = target(tree.root_node(), &src, &intent.terms, stem)?;
    if src
        .lines()
        .take(span.1)
        .skip(span.0 - 1)
        .any(|s| s.len() > 320)
        || !file
            .match_info
            .content_matches
            .values()
            .any(|hits| hits.iter().any(|n| (span.0..=span.1).contains(n)))
        || !test_free(&tree, &src, lang.as_ref(), span)
    {
        return None;
    }
    // This file is absent from the outline cache, so its usual mask
    // cannot protect an exact read crossing a Rust test attribute.
    if ext == "rs" && src.contains("test") {
        if let Some(visible) = crate::language::rust::without_test_items(tree.root_node(), &src) {
            if src
                .lines()
                .zip(visible.lines())
                .take(span.1)
                .skip(span.0 - 1)
                .any(|(a, b)| a != b)
            {
                return None;
            }
        }
    }
    out[0].deferred_reads = Box::new([DeferredRead::Candidate {
        paired: false,
        reason: "matching filename",
        target: path.to_string_lossy().into_owned(),
        symbol: stem.to_string(),
        range: span,
    }]);
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(ext: &str, source: &str) -> Option<(usize, usize)> {
        let tree = get_or_parse_tree_pooled(&format!("capacity-check.{ext}"), source, ext).unwrap();
        target(
            tree.root_node(),
            source,
            &["limit".into(), "count".into(), "read".into(), "page".into()],
            "readPage",
        )
    }

    #[test]
    fn accepts_direct_and_anonymous_scopes() {
        assert_eq!(parts("readPage"), parts("read_page"));
        assert_eq!(parts("read-page"), parts("read_page"));
        assert_ne!(parts("readpage"), parts("read_page"));
        for (ext, source, span) in [
            (
                "ts",
                "export default wrap((limit: number) => {\n  return count < limit;\n}, {});",
                (1, 3),
            ),
            (
                "js",
                "module.exports = (count, limit) => count > limit;",
                (1, 1),
            ),
            (
                "py",
                "# unrelated\ndef check(count):\n    return count < limit\n",
                (2, 3),
            ),
            (
                "rb",
                "def check(count, limit)\n  count < limit\nend\n",
                (1, 3),
            ),
            (
                "go",
                "package api\nfunc check(count,limit int) bool { return count < limit }\n",
                (2, 2),
            ),
            (
                "rs",
                "fn check(count: u8, limit: u8) -> bool { count < limit }\n",
                (1, 1),
            ),
        ] {
            assert_eq!(find(ext, source), Some(span), "{ext}");
        }
    }

    #[test]
    fn declines_noise_ties_and_oversized_functions() {
        for src in [
            "const value = 'count limit';",
            "function a() { return readPage(count); }",
            "function a() { return count + 'limit'; }",
            "function a(limit) { /* count */ return limit; }",
            "function a() { return count; }\nfunction b() {return limit;}",
            "function a() { return count(limit); }\nfunction b() {return limit(count);}",
            "function a(count, limit) {",
            "wrap((countLimit) => 42);",
            "wrap(() => count(limit));wrap(() => limit(count));",
            "wrap(() => count(limit)); unrelated();",
        ] {
            assert_eq!(find("js", src), None, "{src}");
        }
        let big = format!(
            "function a(count) {{\n{}return limit;\n}}",
            "noop();\n".repeat(FULL_LINES)
        );
        assert_eq!(find("js", &big), None);
    }

    #[test]
    fn excludes_modified_test_registrations_and_shared_test_rows() {
        for src in [
            "it.only('example', () => count(limit));",
            "describe.skip('example', () => count(limit));",
        ] {
            let tree = get_or_parse_tree_pooled("module.js", src, "js").unwrap();
            assert!(!test_free(
                &tree,
                src,
                get_language_impl("js").unwrap().as_ref(),
                (1, 1)
            ));
        }
        assert_eq!(
            find("rs", "fn main() { count(limit); } #[cfg(test)]\nfn x() {}"),
            None
        );
    }

    #[test]
    fn keeps_the_smallest_scope_with_all_evidence() {
        assert_eq!(
            find(
                "js",
                "function run() {\n  return wrap(() => count < limit);\n}"
            ),
            Some((2, 2))
        );
        assert_eq!(
            find(
                "js",
                "function run(count) {\n  return wrap(count, () => limit);\n}"
            ),
            Some((1, 3))
        );
    }
}
