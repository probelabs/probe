//! A bounded second look at files with live lexical hits. This pass only
//! nominates files for AST extraction. It cannot create an eligible result or
//! bypass the original path, query, or session filters.
use super::{term, words, Candidate, EarlyRankResult, Intent, CANDIDATE_FILES};
use rayon::prelude::*;
use regex::Regex;
use std::{collections::HashMap, fs::File, io::Read, sync::LazyLock};

pub(super) const SCAN_FILES: usize = 192;
const SCAN_BYTES: u64 = 6 * 1024 * 1024;
const FILE_BYTES: u64 = 512 * 1024;
const EXTRA_FILES: usize = 12;
// A source containing an explicitly named symbol can be large (e.g. a C
// translation unit). Still bound the total data read and the AST work on a
// miss, including a search for a type or a page containing only callers.
const IDENTIFIER_FILE_BYTES: u64 = 2 * 1024 * 1024;
pub(super) const IDENTIFIER_AST_FILES: usize = 2 * CANDIDATE_FILES;

// Code often uses a truncated word or its consonants. Require a distinctive
// prefix or an ordered contraction with matching ends, never edit distance.
fn abbreviated(short: &str, long: &str) -> bool {
    if short.len() < 3
        || short.len() >= long.len()
        || !long.is_ascii()
        || !short.is_ascii()
        || short.as_bytes()[0] != long.as_bytes()[0]
    {
        return false;
    }
    if long.starts_with(short) {
        return short.len() >= 4 || short.len() * 2 >= long.len();
    }
    if !long.ends_with(short.as_bytes()[short.len() - 1] as char) || short.len() * 3 < long.len() {
        return false;
    }
    let mut letters = long.bytes();
    short.bytes().all(|c| letters.any(|b| b == c))
}

fn expansion(word: &str, intent: &Intent) -> Option<usize> {
    let mut matches = intent
        .terms
        .iter()
        .enumerate()
        .filter(|(_, q)| abbreviated(word, q) || abbreviated(q, word));
    let (index, _) = matches.next()?;
    matches.next().is_none().then_some(index)
}

#[derive(Clone, Copy, Default)]
struct Hits {
    exact: u16,
    related: u16,
}

impl Hits {
    fn merge(&mut self, other: Self) {
        self.exact |= other.exact;
        self.related |= other.related;
    }

    fn score(self) -> u32 {
        self.exact.count_ones() * 3 + (self.related & !self.exact).count_ones() * 2
    }
}

fn hits(text: &str, cache: &mut HashMap<String, Hits>, intent: &Intent) -> Hits {
    let mut result = Hits::default();
    words(text, |word| {
        if !(2..=64).contains(&word.len()) {
            return;
        }
        if let Some(&h) = cache.get(word) {
            result.merge(h);
            return;
        }
        let t = term(word);
        let mut h = Hits::default();
        if let Some(i) = intent.terms.iter().position(|q| q == &t) {
            h.exact = 1 << i;
        } else if let Some(i) = intent
            .related
            .get(&t)
            .copied()
            .or_else(|| expansion(&t, intent))
        {
            h.related = 1 << i;
        }
        cache.insert(word.to_owned(), h);
        result.merge(h);
    });
    result
}

// Header hints include explicit declaration keywords, typed methods and
// arrow functions. The full AST pass verifies every promoted candidate.
fn header(line: &str) -> Option<&str> {
    if !line.contains('(') {
        return None;
    }
    static DECLARATION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(?x)^ (?:(?:pub(?:\([^)]*\))?|public|private|protected|internal|static|export|default|async|virtual|override|final|inline|unsafe|extern)\s+)*
        (?:
            (?:def|fn|fun|func|function|sub)\s+(?:\([^)]*\)\s*)?
            | (?:const|let|var)\s+
            | [\w:<>\[\],?*&]+\s+[*&]*
        )
        ([\w$]+)\s*(?:<[^>]*>\s*)?(?:\(|=\s*(?:async\s+)?(?:\(|function\b))"
    ).unwrap()
    });
    if [
        "return ", "throw ", "raise ", "new ", "if ", "else ", "for ", "while ",
    ]
    .iter()
    .any(|p| line.starts_with(p))
    {
        return None;
    }
    if let Some(m) = DECLARATION.captures(line).and_then(|c| c.get(1)) {
        return Some(m.as_str());
    }
    // Untyped methods in classes and object literals.
    let (id, args) = line.split_once('(')?;
    let id = id.trim();
    (!id.is_empty()
        && !matches!(id, "if" | "for" | "catch" | "while" | "switch")
        && id
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
        && args
            .split_once(')')
            .is_some_and(|(_, rest)| rest.trim_start().starts_with('{')))
    .then_some(id)
}

// Rank by independent signals: a specific name, adjacent documentation, or
// local agreement near executable branches. Counts are distinct query terms,
// so repeating one token cannot raise any of these scores.
fn signals(src: &str, intent: &Intent) -> [u32; 3] {
    let mut cache = HashMap::new();
    let mut scores = [0; 3];
    let mut comments = Hits::default();
    let mut window = [Hits::default(); 8];
    let mut name = Hits::default();
    let mut python_header = false;
    let mut docstring = None;
    for (row, line) in src.lines().enumerate() {
        let line = line.trim();
        window[row % 8] = Hits::default();
        if line.len() > 2048 {
            comments = Hits::default();
            python_header = false;
            docstring = None;
            continue;
        }
        let h = hits(line, &mut cache, intent);
        if python_header || docstring.is_some() {
            python_header = line.is_empty();
            let quote =
                docstring.or_else(|| ["\"\"\"", "'''"].into_iter().find(|q| line.starts_with(q)));
            if let Some(quote) = quote {
                let body = if docstring.is_some() {
                    line
                } else {
                    &line[3..]
                };
                docstring = (!body.contains(quote)).then_some(quote);
                comments.merge(h);
                if comments.score() > 0 {
                    scores[1] = scores[1].max(comments.score() * 5 + name.score());
                }
                if docstring.is_none() {
                    comments = Hits::default()
                }
                continue;
            }
        }
        if ["//", "/*", "*", "#", "--"]
            .iter()
            .any(|p| line.starts_with(p))
        {
            comments.merge(h);
            continue;
        }
        if let Some(id) = header(line) {
            name = hits(id, &mut cache, intent);
            python_header = line.starts_with("def ") || line.starts_with("async def ");
            window.fill(Hits::default());
            let mut fields = comments;
            fields.merge(h);
            if name.score() > 0 {
                scores[0] = scores[0].max(name.score() * 8 + fields.score());
            }
            if comments.score() > 0 {
                scores[1] = scores[1].max(comments.score() * 4 + fields.score() + name.score())
            }
        }
        if !line.is_empty() {
            comments = Hits::default()
        }
        window[row % 8] = h;
        let mut local = Hits::default();
        for &near in &window {
            local.merge(near);
        }
        // A lone common word among arbitrary statements is too weak to
        // spend another AST parse on. Names and docs compete separately.
        if (local.exact | local.related).count_ones() < 2 {
            continue;
        }
        let control = line.split(|c: char| !c.is_alphanumeric()).any(|w| {
            matches!(
                w,
                "if" | "return"
                    | "match"
                    | "case"
                    | "catch"
                    | "except"
                    | "raise"
                    | "throw"
                    | "switch"
                    | "while"
            )
        });
        scores[2] =
            scores[2].max(local.score() * 3 + if control { h.score() } else { 0 } + name.score());
    }
    scores
}

fn scan_plan(
    pool: &[&EarlyRankResult],
    order: impl IntoIterator<Item = usize>,
    max_size: u64,
) -> Vec<(usize, u64)> {
    let mut remaining = SCAN_BYTES;
    let mut scanned = Vec::new();
    for i in order.into_iter().take(SCAN_FILES) {
        let Ok(meta) = pool[i].path.symlink_metadata() else {
            continue;
        };
        let size = meta.len();
        if meta.is_file() && size > 0 && size <= max_size && size <= remaining {
            scanned.push((i, size));
            remaining -= size;
        }
    }
    scanned
}

pub(super) fn read_source(file: &EarlyRankResult, size: u64) -> Option<String> {
    let mut src = String::new();
    let mut input = File::open(&file.path).ok()?;
    // Don't parse a partial file if it grew after planning the scan.
    if input.metadata().ok()?.len() != size {
        return None;
    }
    (&mut input).take(size).read_to_string(&mut src).ok()?;
    (src.len() as u64 == size).then_some(src)
}

// Use the same bounded scan for one or more callable names.
// Header matches only admit a file to AST verification.
pub(super) fn declaration_sources<'a, const N: usize>(
    pool: &'a [&'a EarlyRankResult],
    names: [&'a str; N],
) -> impl Iterator<Item = (&'a EarlyRankResult, String)> + 'a {
    scan_plan(pool, 0..pool.len(), FILE_BYTES)
        .into_iter()
        .filter_map(move |(i, size)| {
            let file = pool[i];
            let src = read_source(file, size)?;
            let mut found = [false; N];
            let mut lines = src.lines().peekable();
            while let Some(line) = lines.next() {
                let line = line.trim();
                for (j, name) in names.iter().enumerate() {
                    // Parameterless methods need not contain a parenthesis.
                    // This only admits a source to the verified AST pass.
                    if !found[j]
                        && line.contains(name)
                        && (header(line) == Some(*name)
                            // A TypeScript method can have a return type
                            // between the parameters and the opening brace.
                            // This is only a hint for AST admission.
                            || (matches!(file.path.extension().and_then(|e|e.to_str()),
                                Some("ts" | "tsx" | "mts" | "cts"))
                                && line.strip_prefix(*name).is_some_and(|suffix| {
                                    suffix.trim_start().starts_with('(')
                                        && suffix.split_once(')').is_some_and(|(_,r)| {
                                            r.trim_start().starts_with(':')
                                                && (r.contains('{') || lines.peek().is_some_and(|next| next.trim_start().starts_with('{')))
                                        })
                                }))
                            // Templates and out-of-line methods can have a
                            // modifier, a template head or an owner before
                            // the name. This hint never replaces AST checks.
                            || (matches!(file.path.extension().and_then(|e| e.to_str()),
                                Some("h" | "hpp" | "hxx" | "cpp" | "cc" | "cxx"))
                                && (line.starts_with("template") || line.contains("::"))
                                && !line.starts_with("return ")
                                && !line.split('{').next().is_some_and(|head| head.contains(';'))
                                && line.split_once('(').is_some_and(|(head, _)| {
                                    head.trim_end().strip_suffix(*name).is_some_and(|prefix| {
                                        prefix.ends_with("::") || prefix.ends_with(char::is_whitespace)
                                    })
                                }))
                            || line
                                .strip_prefix("def")
                                .filter(|tail| tail.starts_with(char::is_whitespace))
                                .and_then(|tail| {
                                    tail.trim_start()
                                        .split(|c: char| {
                                            c.is_whitespace() || matches!(c, '(' | ';' | '#' | '=')
                                        })
                                        .next()?
                                        .rsplit('.')
                                        .next()
                                })
                                == Some(*name))
                    {
                        found[j] = true;
                    }
                }
                if found == [true; N] {
                    return Some((file, src));
                }
            }
            None
        })
}

// Nomination only. The type pass still requires a matching outer
// declaration at a line from the original lexical results.
fn type_header(line: &str, name: &str) -> bool {
    if !line.contains(name) {
        return false;
    }
    static TYPE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?x)^\s*(?:
              \#\[[^\]]+\]\s* | @[\w$.]+(?:\([^)]*\))?\s+
              | (?:pub(?:\([^)]*\))?|export|default|declare|public|private|protected|internal|static|abstract|final|sealed|partial|readonly|unsafe)\s+
            )*(?:class|struct|enum|interface|record|trait|type)\s+([\w$]+)"
        ).unwrap()
    });
    TYPE.captures(line).is_some_and(|c| &c[1] == name)
}

/// Scan for likely declarations before truncating the AST shortlist. A
/// popular symbol can be mentioned in many files above its implementation.
/// Keep the source so matching and parsing use the same bytes in one read.
pub(super) fn identifier_sources(
    pool: &[&EarlyRankResult],
    id: &str,
    forced: bool,
    type_name: Option<&str>,
    excluded: Option<&super::HashSet<std::path::PathBuf>>,
) -> (Vec<(usize, String)>, bool) {
    let Ok(literal) = Regex::new(&format!("(?i:{})", regex::escape(id))) else {
        return (vec![], false);
    };
    let plan = match excluded.filter(|e| !e.is_empty() && pool.len() > SCAN_FILES) {
        Some(misses) => {
            let ids = 0..pool.len();
            let others = |i: &usize| misses.contains(&pool[*i].path);
            let order = ids.clone().filter(|i| !others(i)).chain(ids.filter(others));
            scan_plan(pool, order, IDENTIFIER_FILE_BYTES)
        }
        None => scan_plan(pool, 0..pool.len(), IDENTIFIER_FILE_BYTES),
    };
    // A partial name cannot disambiguate a type if any live candidate
    // was skipped, changed during the scan, or dropped by the AST cap.
    let complete = std::sync::atomic::AtomicBool::new(plan.len() == pool.len());
    let mut sources: Vec<_> = plan
        .par_iter()
        .filter_map(|&(i, size)| {
            let Some(src) = read_source(pool[i], size) else {
                complete.store(false, std::sync::atomic::Ordering::Relaxed);
                return None;
            };
            let found = literal.is_match(&src);
            if !found && !forced {
                return None;
            }
            let declaration = found
                && plan.len() > CANDIDATE_FILES
                && src.lines().any(|line| {
                    line.len() <= 2048
                        && literal.is_match(line)
                        && header(line.trim()).is_some_and(|name| name.to_lowercase() == id)
                });
            Some((!found, !declaration, i, src))
        })
        .collect();
    sources.sort_unstable_by_key(|&(missing, other, i, _)| (missing, other, i));
    // Preserve the first callable batch and every callable hint. Only
    // reorder the remaining contenders when the AST cap would drop files.
    if let Some(name) = type_name.filter(|_| sources.len() > IDENTIFIER_AST_FILES) {
        sources[CANDIDATE_FILES..].sort_by_cached_key(|(missing, other, i, src)| {
            let ty = *other
                && src
                    .lines()
                    .any(|line| line.len() <= 2048 && type_header(line, name));
            (*missing, *other, !ty, *i)
        });
    }
    let complete = complete.into_inner() && sources.len() <= IDENTIFIER_AST_FILES;
    let selected = sources
        .into_iter()
        .take(IDENTIFIER_AST_FILES)
        .map(|(_, _, i, src)| (i, src))
        .collect();
    (selected, complete)
}

pub(super) fn shortlist(pool: &[&EarlyRankResult], intent: &Intent) -> Vec<usize> {
    if intent.identifier.is_some() || pool.len() <= CANDIDATE_FILES {
        return Vec::new();
    }
    // Keep early lexical runners-up, but leave room for tightly clustered
    // matches buried in large files. Only inspect paths in the supplied pool.
    let mut order: Vec<_> = (CANDIDATE_FILES..pool.len()).collect();
    if order.len() > SCAN_FILES {
        order[SCAN_FILES / 3..].sort_by_cached_key(|&i| {
            let mut clusters = HashMap::new();
            for lines in pool[i].match_info.content_matches.values() {
                let mut last = None;
                for &line in lines.iter().take(16) {
                    let bin = line / 12;
                    if last != Some(bin) {
                        *clusters.entry(bin).or_insert(0usize) += 1;
                        last = Some(bin)
                    }
                }
            }
            std::cmp::Reverse(clusters.into_values().max().unwrap_or(0))
        });
    }
    let scanned = scan_plan(pool, order, FILE_BYTES);
    let results: Vec<_> = scanned
        .par_iter()
        .filter_map(|&(i, size)| {
            let src = read_source(pool[i], size)?;
            Some((i, signals(&src, intent)))
        })
        .collect();
    let mut lanes: [Vec<_>; 3] = std::array::from_fn(|lane| {
        // Break ties by original lexical rank regardless of Rayon scheduling.
        let mut files: Vec<_> = results
            .iter()
            .filter(|(_, s)| s[lane] >= 6)
            .map(|&(i, s)| (std::cmp::Reverse(s[lane]), i))
            .collect();
        files.sort_unstable();
        files.into_iter().map(|(_, i)| i).rev().collect()
    });
    let mut output = Vec::new();
    loop {
        let prev = output.len();
        for lane in &mut lanes {
            while let Some(i) = lane.pop() {
                if !output.contains(&i) {
                    output.push(i);
                    break;
                }
            }
            if output.len() == EXTRA_FILES {
                return output;
            }
        }
        if output.len() == prev {
            return output;
        }
    }
}

// Repository vocabulary is query-local. Observations come from actual AST
// names, signatures and documentation, never arbitrary body co-occurrences.
pub(super) fn vocabulary(docs: &[Candidate], intent: &Intent) -> HashMap<String, usize> {
    if intent.identifier.is_some() {
        return HashMap::new();
    }
    learn(
        docs.iter().filter(|d| !d.test && d.eligible).map(|d| {
            (
                d.name.as_str(),
                d.signature.as_str(),
                d.doc.as_str(),
                d.doc_mask,
            )
        }),
        intent,
    )
}

fn learn<'a>(
    docs: impl Iterator<Item = (&'a str, &'a str, &'a str, u16)>,
    intent: &Intent,
) -> HashMap<String, usize> {
    static GLOSS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b([A-Za-z]{3,40})\s+\(([A-Za-z]{2,24})\)").unwrap());
    let mut evidence = HashMap::<String, u16>::new();
    for (name, signature, doc, mask) in docs {
        let mut anchors = 0u16;
        let mut aliases = Vec::new();
        words(name, |w| {
            let token = term(w);
            if let Some(i) = intent.terms.iter().position(|t| t == &token) {
                anchors |= 1 << i;
            } else if w.len() >= 2 && !intent.related.contains_key(&token) {
                aliases.push(token);
            }
        });
        if aliases.is_empty() {
            continue;
        }
        let mut corroboration = mask;
        words(signature, |w| {
            let t = term(w);
            if let Some(i) = intent.terms.iter().position(|q| q == &t) {
                corroboration |= 1 << i;
            }
        });
        for alias in &aliases {
            if let Some(i) = expansion(alias, intent) {
                // Either the signature/doc spells out this abbreviation or
                // a different query term anchors the same symbol name.
                if corroboration & (1 << i) != 0 || anchors & !(1 << i) != 0 {
                    *evidence.entry(alias.clone()).or_default() |= 1 << i;
                }
            }
        }
        if doc.contains('(') {
            // Only consider explicit abbreviations used in a symbol name.
            // Ordinary parenthetical prose must not become a synonym.
            for pair in GLOSS.captures_iter(doc) {
                if !pair[2].chars().all(|ch| ch.is_uppercase()) {
                    continue;
                }
                let long = term(&pair[1]);
                let short = term(&pair[2]);
                for (a, b) in [(&long, &short), (&short, &long)] {
                    if aliases.contains(a) {
                        if let Some(i) = intent.terms.iter().position(|t| t == b) {
                            *evidence.entry(a.clone()).or_default() |= 1 << i;
                        }
                    }
                }
            }
        }
    }
    evidence
        .into_iter()
        .filter(|(_, mask)| mask.count_ones() == 1)
        .map(|(alias, mask)| (alias, mask.trailing_zeros() as usize))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::early_ranker::FileMatchInfo;
    use std::collections::HashSet;

    fn intent(input: &str) -> Intent {
        Intent {
            terms: input.split_whitespace().map(term).collect(),
            related: HashMap::new(),
            identifier: None,
            forced: false,
            question: true,
            plain_name: false,
            actions: HashSet::new(),
        }
    }

    fn file(path: std::path::PathBuf, source: &str, lines: &[usize]) -> EarlyRankResult {
        std::fs::write(&path, source).unwrap();
        EarlyRankResult {
            match_info: FileMatchInfo {
                path: path.clone(),
                content_matches: HashMap::from([(0, lines.to_vec())]),
                filename_matched_terms: HashSet::new(),
                estimated_lines: source.lines().count(),
            },
            path,
            score: 1.,
        }
    }

    fn select_one(
        files: &[EarlyRankResult],
        q: &Intent,
        session: Option<super::super::Session<'_>>,
    ) -> Option<Vec<crate::models::SearchResult>> {
        let paths: HashSet<_> = files.iter().map(|f| f.path.clone()).collect();
        let options = crate::search::SearchOptions {
            path: files[0].path.parent().unwrap(),
            queries: &[],
            files_only: false,
            custom_ignores: &[],
            exclude_filenames: false,
            reranker: "bm25",
            frequency_search: true,
            exact: false,
            language: None,
            max_results: Some(1),
            max_bytes: None,
            max_tokens: None,
            allow_tests: true,
            no_merge: false,
            merge_threshold: None,
            dry_run: false,
            session: None,
            timeout: 30,
            question: None,
            no_gitignore: false,
            lsp: false,
        };
        match super::super::select(
            q,
            files,
            &paths,
            &paths,
            &[options.path.to_owned()],
            &options,
            false,
            false,
            None,
            &Default::default(),
            &Default::default(),
            session,
            None,
        )? {
            super::super::Selection::Ranked(hits) => Some(hits),
            _ => unreachable!(),
        }
    }

    #[test]
    fn identifier_reads_and_ast_work_are_bounded_even_on_misses() {
        let dir = tempfile::tempdir().unwrap();
        let files: Vec<_> = (0..SCAN_FILES + 1)
            .map(|i| {
                let src = if i == 100 {
                    "def parse_order(x): return OrderContext(x)"
                } else {
                    "def render(x: OrderContext): return parse_order(x)"
                };
                file(dir.path().join(format!("source{i}.py")), src, &[1])
            })
            .collect();
        let refs: Vec<_> = files.iter().collect();
        let plan = scan_plan(&refs, 0..refs.len(), IDENTIFIER_FILE_BYTES);
        assert_eq!(plan.len(), SCAN_FILES);
        let (sources, complete) = identifier_sources(&refs, "ordercontext", false, None, None);
        assert!(!complete);
        assert_eq!(sources.len(), IDENTIFIER_AST_FILES);
        let mut q = intent("order context");
        q.question = false;
        q.identifier = Some("ordercontext".into());
        assert!(
            select_one(&files, &q, None).is_none(),
            "types should fall back to lexical hits"
        );

        // Prefer an actual declaration far beyond the AST cap to repeated calls.
        let mut q = intent("parse order");
        q.question = false;
        q.identifier = Some("parse_order".into());
        let selected = select_one(&files, &q, None).unwrap();
        assert!(selected[0].code.starts_with("def parse_order"));
        let mut cache = crate::search::cache::SessionCache::new("page".into(), "query".into());
        cache.add_to_cache(crate::search::cache::generate_cache_key(&selected[0]));
        let mut live = HashMap::new();
        assert!(
            select_one(&files, &q, Some((&cache, &mut live))).is_none(),
            "callers must remain accessible through lexical fallback on page two"
        );
    }

    #[test]
    fn identifier_scan_limits_each_file_and_total_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let files: Vec<_> = (0..6)
            .map(|i| {
                let f = file(dir.path().join(format!("source{i}.rs")), "", &[]);
                let size = IDENTIFIER_FILE_BYTES + u64::from(i == 0);
                File::create(&f.path).unwrap().set_len(size).unwrap();
                f
            })
            .collect();
        let refs: Vec<_> = files.iter().collect();
        let plan = scan_plan(&refs, 0..refs.len(), IDENTIFIER_FILE_BYTES);
        assert!(plan.iter().all(|&(i, _)| i != 0));
        assert_eq!(plan.iter().map(|&(_, n)| n).sum::<u64>(), SCAN_BYTES);
    }

    #[test]
    fn cached_doc_comment_does_not_hide_constants_or_tail_definitions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("billing.py");
        let mut files = vec![file(
            path.clone(),
            "# invoice total\ndef invoice_total(x):\n    return x\n\nINVOICE_TOTAL = 20\n",
            &[1, 5],
        )];
        let mut cache = crate::search::cache::SessionCache::new("page".into(), "query".into());
        cache.add_to_cache(crate::search::cache::range_key(
            &path.to_string_lossy(),
            (2, 3),
        ));
        let q = intent("invoice total");
        let mut live = HashMap::from([(path.clone(), HashMap::from([(0, HashSet::from([1, 5]))]))]);
        assert!(select_one(&files, &q, Some((&cache, &mut live))).is_none());
        assert_eq!(live[&path][&0], HashSet::from([5]));

        // The already-served name is not a strong hit for this page.
        for i in 0..CANDIDATE_FILES {
            files.push(file(
                dir.path().join(format!("other{i}.py")),
                "INVOICE = 1",
                &[1],
            ));
        }
        files.push(file(
            dir.path().join("another.py"),
            "def invoice_total(x): return x * 3",
            &[1],
        ));
        let selected = select_one(&files, &q, Some((&cache, &mut live))).unwrap();
        assert!(selected[0].code.contains("return x * 3"));
    }

    #[test]
    fn question_shortlist_keeps_production_ahead_of_repeated_tests() {
        let dir = tempfile::tempdir().unwrap();
        let mut files: Vec<_> = (0..CANDIDATE_FILES + 5)
            .map(|i| {
                file(
                    dir.path().join(format!("test_example{i}.py")),
                    "def test_invoice_total(x): return x",
                    &[1],
                )
            })
            .collect();
        files.push(file(
            dir.path().join("billing.py"),
            "def invoice_total(x): return x * 2",
            &[1],
        ));
        let result = select_one(&files, &intent("invoice total"), None).unwrap();
        assert!(result[0].file.ends_with("billing.py"));
        let explicit = select_one(&files, &intent("test invoice total"), None).unwrap();
        assert!(explicit[0].file.contains("test_example"));
    }

    #[test]
    fn header_hints_include_methods_and_arrows_but_not_calls() {
        for line in [
            "func (c *Client) verifyPacket(x []byte) bool {",
            "async def verifyPacket(x):",
            "export const verifyPacket = (msg: Msg) => {",
            "pub(crate) fn verifyPacket<T>(x:T) -> bool {",
            "public static boolean verifyPacket(byte[] x) {",
            "verifyPacket(x) {",
        ] {
            assert_eq!(header(line), Some("verifyPacket"), "{line}");
        }
        assert_eq!(header("return verifyPacket(x)"), None);
        assert_eq!(header("verifyPacket(x);"), None);
    }

    #[test]
    fn python_docstrings_do_not_become_the_next_methods_docs() {
        let q = intent("validate packet checksum");
        let single = signals(
            "def test(x):\n    \"\"\"Validate packet checksum.\"\"\"\n    return x",
            &q,
        );
        let multi = signals("def test(x):\n    \"\"\"Validate\n    packet checksum.\n    \"\"\"\n    return x\ndef validatePacketChecksum(): pass", &q);
        assert!(single[1] > 0);
        assert_eq!(single[1], multi[1]);
    }

    #[test]
    fn independent_file_signals_are_distinct_and_saturating() {
        let q = intent("validate packet checksum");
        let name = signals("fn validatePacketChecksum() {}", &q);
        let doc = signals("// Validate a packet checksum\nfunc ok() {}", &q);
        let guard = signals(
            "def valid(x):\n  if packet.checksum:\n     return validate(x)",
            &q,
        );
        let repeated = signals(&"validate();\n".repeat(100), &q);
        assert_eq!(repeated, [0; 3]);
        assert!(name[0] > doc[0] && doc[1] > name[1]);
        assert!(guard[2] > repeated[2]);
        assert!(signals("func validatePkt() {}", &q)[0] > signals("func validate() {}", &q)[0]);
    }

    #[test]
    fn parallel_scan_retains_clustered_tail_and_skips_original_pool() {
        let dir = tempfile::tempdir().unwrap();
        let last = CANDIDATE_FILES + SCAN_FILES + 1;
        let files: Vec<_> = (0..=last)
            .map(|i| {
                let path = dir.path().join(format!("sample{i}.rs"));
                let mut content_matches = HashMap::from([(0, vec![1])]);
                if i == last {
                    content_matches.insert(1, vec![1]);
                    std::fs::write(&path, "fn verifyPacket() {}").unwrap();
                } else {
                    std::fs::write(&path, "fn verify() {}").unwrap();
                }
                EarlyRankResult {
                    match_info: FileMatchInfo {
                        path: path.clone(),
                        content_matches,
                        filename_matched_terms: HashSet::new(),
                        estimated_lines: 1,
                    },
                    path,
                    score: 1.,
                }
            })
            .collect();
        let refs: Vec<_> = files.iter().collect();
        let mut q = intent("verify packet");
        let result = shortlist(&refs, &q);
        assert_eq!(result.first(), Some(&last));
        assert!(result.iter().all(|&i| i >= CANDIDATE_FILES));
        assert!(result.len() <= EXTRA_FILES);
        assert_eq!(result, shortlist(&refs, &q));
        q.identifier = Some("verifyPacket".to_string());
        assert!(shortlist(&refs, &q).is_empty());
    }

    #[test]
    fn abbreviations_need_corroboration_without_ambiguous_expansion() {
        let q = intent("validate packet header");
        let inferred = learn(
            [("validatePkt", "", "", 0), ("readHdr", "", "header", 4)].into_iter(),
            &q,
        );
        assert_eq!(inferred.get("pkt"), Some(&1));
        assert_eq!(inferred.get("hdr"), Some(&2));
        assert!(learn([("readHdr", "", "", 0)].into_iter(), &q).is_empty());
        assert!(learn(
            [("validateHdr", "", "", 0)].into_iter(),
            &intent("validate header holder")
        )
        .is_empty());
    }

    #[test]
    fn glossary_requires_explicit_unambiguous_repo_evidence() {
        let q = intent("split message");
        assert!(learn([("sendPDU", "", "message (optional)", 2)].into_iter(), &q).is_empty());
        assert_eq!(
            learn([("sendPDU", "", "message (PDU)", 2)].into_iter(), &q).get("pdu"),
            Some(&1)
        );
        assert!(learn(
            [
                ("sendPDU", "", "message (PDU)", 2),
                ("otherPDU", "", "split (PDU)", 1)
            ]
            .into_iter(),
            &q
        )
        .is_empty());
    }
}

pub(super) fn class_pattern(name: &str) -> Option<Regex> {
    Regex::new(&format!(r"\bclass\s+{}\b", regex::escape(name))).ok()
}

pub(super) fn can_scan_members(pool: &[&EarlyRankResult]) -> bool {
    scan_plan(pool, 0..pool.len(), IDENTIFIER_FILE_BYTES).len() == pool.len()
}

// The group fallback parses all literal hits. Limit total AST input
// before opening files, including on unsuccessful searches.
pub(super) fn operation_sources(pool: &[&EarlyRankResult]) -> Option<Vec<(usize, String)>> {
    if pool.len() > SCAN_FILES {
        return None;
    }
    bounded_sources(pool, FILE_BYTES)
}

// An incomplete scan cannot establish that a declaration is unique.
pub(super) fn member_sources(pool: &[&EarlyRankResult]) -> Option<Vec<(usize, String)>> {
    bounded_sources(pool, SCAN_BYTES)
}

fn bounded_sources(pool: &[&EarlyRankResult], limit: u64) -> Option<Vec<(usize, String)>> {
    let plan = scan_plan(pool, 0..pool.len(), IDENTIFIER_FILE_BYTES);
    if plan.len() != pool.len() || plan.iter().map(|(_, size)| size).sum::<u64>() > limit {
        return None;
    }
    plan.into_iter()
        .map(|(i, size)| Some((i, read_source(pool[i], size)?)))
        .collect()
}

/// A subclass without its own method is absent from the callable shortlist.
/// Locate its declaration in the lexical pool, declining partial scans so an
/// unseen duplicate in the tail cannot turn an ambiguous owner into a match.
pub(super) fn class_source<'a>(
    pool: &[&'a EarlyRankResult],
    name: &str,
) -> Option<&'a std::path::Path> {
    let plan = scan_plan(pool, 0..pool.len(), IDENTIFIER_FILE_BYTES);
    if plan.len() != pool.len() {
        return None;
    }
    let pattern = class_pattern(name)?;
    let mut path = None;
    for (idx, size) in plan {
        let source = read_source(pool[idx], size)?;
        if pattern.is_match(&source) && path.replace(pool[idx].path.as_path()).is_some() {
            return None;
        }
    }
    path
}
