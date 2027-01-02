//! Keep examples and documentation accessible without filling a lexical
//! search page with repeated uses of an API. This applies only to the
//! first session outline, when the search also found implementation code.
use super::super::{cache, definitions, SearchOptions};
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Test,
    Doc,
    Source,
    Other,
}
fn kind(root: &Path, file: &str) -> Kind {
    let path = Path::new(file);
    let path = path.strip_prefix(root).unwrap_or(path);
    let name = path
        .file_name()
        .and_then(|v| v.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let ext = file_extension(path);
    if matches!(ext, "md" | "mdx" | "rst" | "adoc" | "txt")
        || matches!(
            name.as_str(),
            "readme" | "license" | "changelog" | "history" | "metadata" | "authors"
        )
    {
        Kind::Doc
    } else if crate::language::is_test_file(path)
        || path.components().any(|c| {
            matches!(
                c.as_os_str().to_str(),
                Some(
                    "tests"
                        | "test"
                        | "__tests__"
                        | "spec"
                        | "examples"
                        | "bench"
                        | "benches"
                        | "benchmark"
                        | "benchmarks"
                        | "fixtures"
                        | "testdata"
                )
            )
        })
        || matches!(name.as_str(), "test.rs" | "tests.rs")
    {
        Kind::Test
    } else if !matches!(
        ext,
        "json" | "xml" | "yaml" | "yml" | "toml" | "csv" | "lock"
    ) && get_language_impl(ext).is_some()
    {
        Kind::Source
    } else {
        Kind::Other
    }
}
pub(in crate::search) fn implementation(
    o: &SearchOptions<'_>,
) -> Option<(std::path::PathBuf, HashSet<String>)> {
    let [q] = o.queries else {
        return None;
    };
    // The test marker may be a component of a requested symbol
    // (TestCharge, charge_test, ChargeSpec) rather than a separate word.
    let mut test_name = false;
    for name in q.split(|c: char| !c.is_alphanumeric()) {
        definitions::words(name, |part| {
            test_name |= part.eq_ignore_ascii_case("test") || part.eq_ignore_ascii_case("spec");
        });
    }
    if test_name {
        return None;
    }
    let lower = q.to_lowercase();
    let terms = q
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|x| x.len() >= 3)
        .map(|x| x.to_lowercase())
        .collect::<HashSet<_>>();
    if ["how to use", "call sites", "used by", "show me", "where is"]
        .iter()
        .any(|phrase| lower.contains(phrase))
    {
        return None;
    }
    if terms.iter().any(|w| {
        matches!(
            w.as_str(),
            "test"
                | "regression"
                | "regressions"
                | "pytest"
                | "doctest"
                | "tests"
                | "testing"
                | "example"
                | "examples"
                | "usage"
                | "spec"
                | "specs"
                | "fixtures"
                | "fixture"
                | "benchmark"
                | "benchmarks"
                | "sample"
                | "samples"
                | "docs"
                | "doc"
                | "documentation"
                | "readme"
                | "changelog"
                | "license"
                | "documented"
                | "metadata"
                | "tutorial"
                | "manual"
                | "manuals"
                | "guide"
                | "guides"
                | "reference"
                | "references"
                | "every"
                | "list"
                | "callers"
                | "history"
        ) || w.starts_with("test_")
            || w.ends_with("_test")
    }) {
        return None;
    }
    let root = o.path.canonicalize().ok()?;
    if !root.is_dir()
        || root.file_name().is_some_and(|dir| {
            matches!(
                dir.to_str(),
                Some(
                    "docs"
                        | "tests"
                        | "test"
                        | "examples"
                        | "fixtures"
                        | "spec"
                        | "bench"
                        | "benches"
                        | "benchmark"
                        | "benchmarks"
                )
            )
        })
    {
        return None;
    }

    Some((root, terms))
}

pub(in crate::search) fn is_secondary(root: &Path, file: &str) -> bool {
    matches!(kind(root, file), Kind::Doc | Kind::Test)
}
pub(in crate::search) fn source(root: &Path, file: &str) -> bool {
    kind(root, file) == Kind::Source
}
pub(in crate::search) struct Plan {
    side: HashSet<String>,
    tests: HashSet<String>,
    terms: HashSet<String>,
}
impl Plan {
    pub(in crate::search) fn new(o: &SearchOptions<'_>, results: &[SearchResult]) -> Option<Self> {
        let (Some(id), [q]) = (o.session, o.queries) else {
            return None;
        };
        if o.exact
            || o.files_only
            || o.dry_run
            || o.no_merge
            || o.max_bytes.is_some()
            || o.reranker != "bm25"
            || q.len() > 2048
            || q.split_whitespace().count() < 3
            || q.contains([':', '"', '|', '*', '!', '/', '\\', '>', '<'])
            || q.split_whitespace()
                .any(|w| matches!(w, "AND" | "OR" | "NOT") || w.starts_with(['-', '+']))
            || definitions::asks_for_usage(q, q.ends_with('?'))
            || cache::SessionCache::get_cache_path(id, &cache::hash_query(q)).exists()
            || results
                .iter()
                .any(|h| h.context_role.is_some() || h.matched_by_filename == Some(true))
        {
            return None;
        }
        Self::for_implementation(o, results)
    }

    pub(in crate::search) fn for_implementation(
        o: &SearchOptions<'_>,
        results: &[SearchResult],
    ) -> Option<Self> {
        let (root, terms) = implementation(o)?;
        let mut seen = HashSet::new();
        let mut found = false;
        let mut tests = HashSet::new();
        let mut side = HashSet::new();
        for r in results {
            if !seen.insert(&r.file) {
                continue;
            }
            match kind(&root, &r.file) {
                Kind::Source => found = true,
                Kind::Test => {
                    tests.insert(r.file.clone());
                    side.insert(r.file.clone());
                }
                Kind::Doc => {
                    side.insert(r.file.clone());
                }
                Kind::Other => {}
            }
        }
        (found && !side.is_empty()).then_some(Self { tests, side, terms })
    }
    pub(in crate::search) fn order(&self, results: &mut [SearchResult]) {
        // Reorder before limits only when at least half the leading
        // blocks are secondary. Retain the original ordering within tiers.
        // A manual can be the only source of an API contract, so leave
        // documentation-only competition alone unless it ranks first.
        let front = &results[..results.len().min(8)];
        let secondary_count = front.iter().filter(|r| self.side.contains(&r.file)).count();
        if secondary_count * 2 >= front.len()
            && (self.side.contains(&front[0].file)
                || front.iter().any(|r| self.tests.contains(&r.file)))
        {
            self.source_first(results);
        }
    }
    pub(in crate::search) fn source_first(&self, results: &mut [SearchResult]) {
        results.sort_by_key(|r| self.side.contains(&r.file));
        for (i, r) in results.iter_mut().enumerate() {
            r.rank = Some(i + 1);
        }
    }
    pub(super) fn preview(
        &self,
        file: &str,
        section: &[&SearchResult],
        rows: &mut Vec<OutlineRow>,
    ) {
        // Manuals can be the only description of the contract. They
        // participate in ordering but keep the original outline.
        if !self.tests.contains(file) || rows.len() < 12 || section.len() > 128 {
            return;
        }
        let mut matches = Vec::new();
        for r in rows.iter() {
            let Some(n) = r.number else { continue };
            if r.kind != OutlineLineType::MatchedLine {
                continue;
            }
            let terms = r
                .text
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .filter(|w| w.len() >= 3)
                .map(|w| w.to_lowercase())
                .filter(|w| self.terms.contains(w))
                .collect::<HashSet<_>>();
            matches.push((n, terms));
        }
        if matches.is_empty() {
            return;
        }
        let mut keep = std::collections::BTreeSet::new();
        let mut seen = HashSet::new();
        // Diversify the snippets before rewarding a term already shown.
        // Source order breaks ties so repeated searches stay deterministic.
        for _ in 0..3 {
            let Some((n, terms)) = matches
                .iter()
                .filter(|(n, _)| !keep.contains(n))
                .max_by_key(|(n, terms)| {
                    (
                        terms.difference(&seen).count(),
                        terms.len(),
                        terms.iter().map(|s| s.len()).sum::<usize>(),
                        std::cmp::Reverse(*n),
                    )
                })
            else {
                break;
            };
            keep.extend(n.saturating_sub(1)..=n + 1);
            seen.extend(terms.iter().cloned());
        }
        // The contextual windows are a soft limit. Do not discard
        // the only visible occurrence of another requested identifier.
        for (n, terms) in &matches {
            if keep.contains(n) {
                seen.extend(terms.iter().cloned());
            }
        }
        for (n, terms) in &matches {
            if !terms.is_subset(&seen) {
                keep.insert(*n);
                seen.extend(terms.iter().cloned());
            }
        }
        // Keep every independent result represented. Otherwise a later
        // search would spend the page on the same file again.
        for hit in section {
            let (a, b) = hit.lines;
            if b < a || keep.range(a..=b).next().is_some() {
                continue;
            }
            if let Some((n, _)) = matches
                .iter()
                .filter(|(n, _)| a <= *n && *n <= b)
                .max_by_key(|(_, t)| t.len())
            {
                keep.insert(*n);
            }
        }
        // A selected setup line often explains very little without the
        // following assertion. Keep short contiguous passages intact,
        // using only rows already in the compacted outline.
        let mut run = Vec::new();
        let flush = |run: &mut Vec<usize>, keep: &mut std::collections::BTreeSet<usize>| {
            if run.len() <= 12 && run.iter().any(|n| keep.contains(n)) {
                keep.extend(run.iter().copied());
            }
            run.clear();
        };
        for row in rows.iter() {
            if let Some(n) = row.number.filter(|_| !row.text.trim().is_empty()) {
                if run.last().is_some_and(|last| *last + 1 != n) {
                    flush(&mut run, &mut keep);
                }
                run.push(n);
            } else {
                flush(&mut run, &mut keep);
            }
        }
        flush(&mut run, &mut keep);
        let have = rows
            .iter()
            .filter_map(|r| r.number)
            .filter(|n| keep.contains(n))
            .count();
        if have + 6 >= rows.len() {
            return;
        }
        let mut last = 0;
        let orig = std::mem::take(rows);
        let mut ns = orig.iter().filter_map(|r| r.number);
        let lo = ns.next().unwrap();
        let hi = ns.next_back().unwrap_or(lo);
        let label = if hi.saturating_sub(lo) < 400 {
            format!("Preview · extract lines {lo}-{hi} for context")
        } else {
            "Preview · extract around a shown line for context".into()
        };
        rows.push(OutlineRow {
            number: None,
            text: label,
            kind: OutlineLineType::NestedContext,
        });
        for r in orig {
            let Some(n) = r.number else { continue };
            if !keep.contains(&n) {
                continue;
            }
            if last > 0 && last + 1 != n {
                rows.push(OutlineRow {
                    number: None,
                    text: "...".into(),
                    kind: OutlineLineType::NestedContext,
                });
            }
            last = n;
            rows.push(r);
        }
    }
}
