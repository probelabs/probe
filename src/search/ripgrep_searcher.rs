use crate::file_guard;
use anyhow::{Context, Result};
use regex::{RegexSet, RegexSetBuilder};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Scan hints from already-read source. A backend without this check
/// neither excludes a declaration nor promotes a potential caller.
#[derive(Debug)]
pub(super) enum Declaration {
    Member {
        owner: String,
        name: String,
        owner_marker: Option<usize>,
    },
    Identifier(String),
    CallSites(String),
    Caller {
        hint: String,
        callee: String,
    },
}

impl Declaration {
    fn marker(&self, path: &Path, source: &str) -> Option<HashSet<usize>> {
        let possible = match self {
            Self::CallSites(name) => {
                if let Some((receiver, method)) = name.rsplit_once('.') {
                    // The scan is deliberately permissive about separators
                    // and comments. Verify the token sequence in the AST.
                    return Some(super::search_output::usage::receivers::candidates(
                        source, receiver, method,
                    ));
                }
                let sites: HashSet<_> = source
                    .lines()
                    .enumerate()
                    .filter_map(|(i, line)| possible_call(line, name).then_some(i + 1))
                    .take(8)
                    .collect();
                return (!sites.is_empty()).then_some(sites);
            }
            Self::Caller { hint, callee } => {
                // The distance is a ranking hint, never a source line. The
                // runner removes this entry before evaluating any terms.
                return caller_distance(source, hint, callee).map(|n| HashSet::from([n]));
            }
            Self::Member { owner, name, .. } => {
                source.contains(owner)
                    && possible_method(path, source, name)
                    && possible_owner(path, source, owner)
            }
            Self::Identifier(name) => {
                let part = |ch: char| ch == '_' || ch.is_alphanumeric();
                source.match_indices(name).any(|(i, _)| {
                    !source[..i].ends_with(part) && !source[i + name.len()..].starts_with(part)
                })
            }
        };
        (!possible).then(HashSet::new)
    }
}

// A scan hint, not a syntax decision. Keep the rest of the matches for
// forms such as a call split across lines, or calls without parentheses.
fn possible_call(line: &str, name: &str) -> bool {
    let line = line.trim_start();
    if ["//", "/*", "*", "#", "--"]
        .iter()
        .any(|prefix| line.starts_with(prefix))
    {
        return false;
    }
    line.match_indices(name).any(|(i, _)| {
        let before = &line[..i];
        let suffix = line[i + name.len()..].trim_start();
        !before.ends_with(|c: char| c == '_' || c.is_alphanumeric())
            && (suffix.starts_with('(')
                || suffix.starts_with("?.(")
                || suffix.starts_with("::<")
                || suffix.starts_with('<')
                || suffix.starts_with('[')
                || suffix.is_empty())
    })
}

// Walk both sets of offsets once. Favor a possible header close to a
// subsequent use over a comment or a declaration in another scope.
// No syntax decisions are made until the normal AST check.
fn caller_distance(source: &str, hint: &str, callee: &str) -> Option<usize> {
    let part = |ch: char| ch == '_' || ch.is_alphanumeric();
    let mut uses = source
        .match_indices(callee)
        .filter(|&(at, _)| {
            !source[..at].ends_with(part) && !source[at + callee.len()..].starts_with(part)
        })
        .peekable();
    let mut best = None;
    for (at, _) in source.match_indices(hint) {
        let rest = source[at + hint.len()..].trim_start_matches([' ', '\t']);
        if source[..at].ends_with(part)
            || !rest.starts_with(['(', '<', '[', '=', ':', '{', '\r', '\n'])
        {
            continue;
        }
        while uses.next_if(|&(i, _)| i < at + hint.len()).is_some() {}
        let Some(&(i, _)) = uses.peek() else { break };
        best = Some(best.unwrap_or(usize::MAX).min(i - at));
    }
    best
}

/// High-performance RegexSet-based searcher for fast file pattern matching
/// This provides optimal performance through:
/// - Pre-compiled RegexSet for multi-pattern efficiency
/// - Simple file I/O without unnecessary abstraction layers
/// - Parallel processing capabilities
/// - Thread-safe design for concurrent access
#[derive(Debug)]
pub struct RipgrepSearcher {
    debug_mode: bool,
    regex_set: RegexSet,
    header: Option<(regex::Regex, usize)>,
    declaration: Option<(Declaration, usize)>,
}

impl RipgrepSearcher {
    /// Create a new RipgrepSearcher with optimized settings
    pub fn new(patterns: &[String], _enable_simd: bool) -> Result<Self> {
        let debug_mode = std::env::var("PROBE_DEBUG").unwrap_or_default() == "1";

        if debug_mode {
            eprintln!(
                "DEBUG: Creating fast RegexSet searcher with {} patterns",
                patterns.len()
            );
        }

        // Pre-compile RegexSet for efficient pattern matching
        // Check if patterns already have case-insensitive flags to avoid double-wrapping
        let case_insensitive_patterns: Vec<String> = patterns
            .iter()
            .map(|p| {
                if p.starts_with("(?i") {
                    p.clone()
                } else {
                    format!("(?i:{p})")
                }
            })
            .collect();

        // Calculate estimated regex size to avoid exceeding limits (10MB)
        let total_pattern_size: usize = case_insensitive_patterns.iter().map(|p| p.len()).sum();

        const MAX_REGEX_SIZE: usize = 8 * 1024 * 1024; // 8MB safety margin

        if total_pattern_size > MAX_REGEX_SIZE {
            return Err(anyhow::anyhow!(
                "Pattern set too large ({} bytes > {} bytes limit). Consider simplifying your query or using more specific search terms.",
                total_pattern_size,
                MAX_REGEX_SIZE
            ));
        }

        if debug_mode {
            eprintln!(
                "DEBUG: Creating RegexSet with {} patterns, total size: {} bytes",
                case_insensitive_patterns.len(),
                total_pattern_size
            );
        }

        // Use RegexSetBuilder with size limits for additional protection
        let mut builder = RegexSetBuilder::new(&case_insensitive_patterns);
        builder.size_limit(10 * 1024 * 1024); // 10MB compiled program limit

        let regex_set = builder.build().context(
            "Failed to build RegexSet during initialization - compiled regex exceeds size limits",
        )?;

        Ok(RipgrepSearcher {
            debug_mode,
            regex_set,
            header: None,
            declaration: None,
        })
    }

    /// Mark probable definitions only on already matched source rows.
    /// The caller consumes the temporary term before query evaluation.
    pub(super) fn mark_headers(&mut self, pattern: &regex::Regex, marker: usize) {
        self.header = Some((pattern.clone(), marker));
    }

    /// Mark files that cannot contain a direct declaration. An unmarked
    /// file (including one searched by another backend) still needs AST checks.
    pub(super) fn mark_non_members(&mut self, declaration: Declaration, marker: usize) {
        self.declaration = Some((declaration, marker));
    }

    pub(super) fn read_source(file_path: &Path, debug_mode: bool) -> Result<String> {
        // Read the file content with shared text-search safety checks.
        let content = match file_guard::read_searchable_text_file(file_path) {
            Ok(content) => content,
            Err(e) => {
                if debug_mode {
                    eprintln!("DEBUG: Skipping unreadable/search-denied file {file_path:?}: {e:?}");
                }
                return Err(e);
            }
        };
        Ok(content)
    }

    /// Search a single file and return term matches with line numbers
    /// This uses a fast RegexSet-based approach for maximum performance
    pub fn search_file(
        &self,
        file_path: &Path,
        pattern_to_terms: &[HashSet<usize>],
    ) -> Result<HashMap<usize, HashSet<usize>>> {
        let start_time = Instant::now();
        let mut term_map = HashMap::new();

        if self.debug_mode {
            eprintln!("DEBUG: Searching file with optimized RegexSet: {file_path:?}");
        }

        let content = Self::read_source(file_path, self.debug_mode)?;
        let mut header = self
            .header
            .as_ref()
            .filter(|_| file_path.extension().is_some_and(|e| e == "rb"));
        // Process each line (fast in-memory processing)
        for (line_number, line) in content.lines().enumerate() {
            // Skip lines that are too long
            if line.len() > 2000 {
                if self.debug_mode {
                    eprintln!(
                        "DEBUG: Skipping line {} in file {:?} - line too long ({} characters)",
                        line_number + 1,
                        file_path,
                        line.len()
                    );
                }
                continue;
            }

            // Use pre-compiled RegexSet for efficient multi-pattern matching
            let matches = self.regex_set.matches(line);
            if matches.matched_any() {
                if let Some((pattern, index)) = header {
                    // File processing skips source rows longer than 500 bytes.
                    if line.len() <= 500 && pattern.is_match(line) {
                        term_map.insert(*index, HashSet::new());
                        header = None;
                    }
                }
                // For each matched pattern, map to corresponding term indices
                for pattern_idx in matches.iter() {
                    if let Some(term_set) = pattern_to_terms.get(pattern_idx) {
                        for &term_idx in term_set {
                            term_map
                                .entry(term_idx)
                                .or_insert_with(HashSet::new)
                                .insert(line_number + 1); // Convert to 1-based line numbers
                        }
                    }
                }
            }
        }

        if self.debug_mode {
            let duration = start_time.elapsed();
            eprintln!(
                "DEBUG: Fast RegexSet search completed for {:?} in {:?} - found {} unique terms",
                file_path,
                duration,
                term_map.len()
            );
        }

        if let Some((declaration, marker)) = &self.declaration {
            if !term_map.is_empty() {
                if let Some(value) = declaration.marker(file_path, &content) {
                    term_map.insert(*marker, value);
                }
            }
            // An owner can compete even when it lacks the method and no
            // lexical term matched. The runner strips this marker and
            // drops marker-only files before evaluating the query.
            if let Declaration::Member {
                owner,
                owner_marker: Some(index),
                ..
            } = declaration
            {
                if super::definitions::needs_binding_check(file_path)
                    && super::definitions::possible_class(&content, owner)
                {
                    term_map.insert(*index, HashSet::new());
                }
            }
        }
        Ok(term_map)
    }

    /// Search multiple files in parallel using fast RegexSet-based approach
    pub fn search_files_parallel(
        &self,
        file_paths: &[PathBuf],
        pattern_to_terms: &[HashSet<usize>],
    ) -> Result<HashMap<PathBuf, HashMap<usize, HashSet<usize>>>> {
        use rayon::prelude::*;

        let start_time = Instant::now();

        if self.debug_mode {
            eprintln!(
                "DEBUG: Starting parallel RegexSet search on {} files",
                file_paths.len()
            );
        }

        // Sort file paths for deterministic processing order to fix non-deterministic behavior
        // This ensures that parallel processing always processes files in the same order
        let mut sorted_file_paths = file_paths.to_vec();
        sorted_file_paths.sort();

        // Use par_iter().filter_map() for parallel processing
        // The searcher instance is thread-safe, so we can reuse it
        let results: Vec<(PathBuf, HashMap<usize, HashSet<usize>>)> = sorted_file_paths
            .par_iter()
            .filter_map(|file_path| {
                // Reuse the shared searcher instance - it's thread-safe
                // The search_file method uses only simple file I/O and RegexSet matching
                match self.search_file(file_path, pattern_to_terms) {
                    Ok(term_map) => {
                        if !term_map.is_empty() {
                            Some((file_path.clone(), term_map))
                        } else {
                            None
                        }
                    }
                    Err(e) => {
                        if self.debug_mode {
                            eprintln!("DEBUG: Error searching file {file_path:?}: {e}");
                        }
                        None
                    }
                }
            })
            .collect();

        // Convert to HashMap via BTreeMap for deterministic ordering
        let sorted_results: std::collections::BTreeMap<PathBuf, HashMap<usize, HashSet<usize>>> =
            results.into_iter().collect();
        let final_results: HashMap<PathBuf, HashMap<usize, HashSet<usize>>> =
            sorted_results.into_iter().collect();

        if self.debug_mode {
            let duration = start_time.elapsed();
            eprintln!(
                "DEBUG: Parallel RegexSet search completed in {:?} - found matches in {} files",
                duration,
                final_results.len()
            );
        }

        Ok(final_results)
    }
}

// In these languages, an overload must live in a type declaration. A
// file full of imports, parameters or invocations can still be a literal
// result, but need not consume a slot in the bounded declaration scan.
// Keep inconclusive spellings for the AST, including comments between
// the keyword and name, escaped identifiers and preprocessor directives.
fn possible_owner(path: &Path, source: &str, owner: &str) -> bool {
    match path.extension().and_then(|ext| ext.to_str()) {
        Some("java") => {}
        Some("cs") if !source.contains('#') => {}
        _ => return true,
    }
    if source.contains("\\u") || source.contains("\\U") {
        return true;
    }
    source.match_indices(owner).any(|(i, _)| {
        let prefix = source[..i].strip_suffix('@').unwrap_or(&source[..i]);
        let before = prefix.trim_end();
        // Only inspect a whole line across a line break. Rescanning the
        // prefix for every reference on a generated line is quadratic.
        before.ends_with("*/")
            || before.ends_with('@')
            || ["class", "interface", "struct", "enum", "record"]
                .iter()
                .any(|keyword| before.ends_with(keyword))
            || (prefix[before.len()..].contains(['\r', '\n'])
                && before
                    .rsplit(['\n', '\r'])
                    .next()
                    .is_some_and(|line| line.contains("//")))
    })
}

// Ordinary calls like value.method() cannot declare a method in Go or
// Rust. Keep a dotted name near a declaration keyword for error recovery
// while a signature is being edited. Inspect each gap at most once.
fn possible_method(path: &Path, source: &str, name: &str) -> bool {
    let keyword = match path.extension().and_then(|s| s.to_str()) {
        Some("go") => "func",
        Some("rs") => "fn",
        _ => return source.contains(name),
    };
    let mut start = 0;
    for (i, _) in source.match_indices(name) {
        let Some(receiver) = source[..i].strip_suffix('.') else {
            return true;
        };
        if !receiver.ends_with(|c: char| c.is_alphanumeric() || c == '_')
            || source[start..i]
                .rsplit('{')
                .next()
                .is_some_and(|prefix| prefix.contains(keyword))
        {
            return true;
        }
        start = i;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn test_ripgrep_searcher_basic() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("test.rs");
        fs::write(&file_path, "fn main() {\n    println!(\"hello world\");\n}").unwrap();

        let patterns = vec!["fn main".to_string()];
        let searcher = RipgrepSearcher::new(&patterns, true).unwrap();

        let pattern_to_terms = vec![{
            let mut set = HashSet::new();
            set.insert(0);
            set
        }];

        let result = searcher.search_file(&file_path, &pattern_to_terms).unwrap();

        assert!(!result.is_empty());
        assert!(result.contains_key(&0));
        assert!(result[&0].contains(&1)); // Line 1 should match
    }

    #[test]
    fn test_ripgrep_searcher_parallel() {
        let dir = tempdir().unwrap();
        let file1 = dir.path().join("test1.rs");
        let file2 = dir.path().join("test2.rs");

        fs::write(&file1, "fn test1() {}").unwrap();
        fs::write(&file2, "fn test2() {}").unwrap();

        let patterns = vec!["fn test".to_string()];
        let searcher = RipgrepSearcher::new(&patterns, true).unwrap();

        let files = vec![file1.clone(), file2.clone()];
        let pattern_to_terms = vec![{
            let mut set = HashSet::new();
            set.insert(0);
            set
        }];

        let results = searcher
            .search_files_parallel(&files, &pattern_to_terms)
            .unwrap();

        assert_eq!(results.len(), 2);
        assert!(results.contains_key(&file1));
        assert!(results.contains_key(&file2));
    }

    #[test]
    fn test_avoid_double_case_insensitive_wrapping() {
        // Test that patterns already containing (?i) are not wrapped again
        let patterns = vec!["(?i)(test)".to_string(), "normal".to_string()];
        let result = RipgrepSearcher::new(&patterns, true);

        // We can't easily test the internal regex_set, but the fact that
        // it builds without error shows that the double-wrapping issue is fixed
        assert!(result.is_ok());
    }

    #[test]
    fn test_pattern_size_limit() {
        // Test that very large patterns are rejected
        let huge_pattern = "a".repeat(9 * 1024 * 1024); // 9MB pattern
        let patterns = vec![huge_pattern];

        let result = RipgrepSearcher::new(&patterns, true);
        assert!(result.is_err());

        let error_msg = result.unwrap_err().to_string();
        assert!(error_msg.contains("Pattern set too large"));
    }
}
