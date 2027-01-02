use anyhow::{Context, Result};
use lazy_static::lazy_static;
use lru::LruCache;
use rayon::prelude::*;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use probe_code::language::{is_test_file, parser::parse_blocks};
use probe_code::models::SearchResult;
use probe_code::ranking;
use probe_code::search::tokenization;

// Use the same path as declaration lookup and OutlineSource. Original
// Rust and the view with test items hidden may both be needed repeatedly.
// Keep them in separate slots so one does not evict the other.
pub(super) fn source_tree(
    path: &Path,
    content: &str,
    extension: &str,
    mask_tests: bool,
) -> Option<tree_sitter::Tree> {
    let path = path.to_string_lossy();
    let key = if mask_tests {
        std::borrow::Cow::Owned(format!("{path}_rs"))
    } else {
        path
    };
    crate::language::get_or_parse_tree_pooled(&key, content, extension).ok()
}

// PHASE 3B OPTIMIZATION: Global tokenization cache for term matching
// This cache stores tokenized results to avoid redundant tokenization of the same content
lazy_static! {
    static ref TOKENIZATION_CACHE: Mutex<LruCache<u64, Vec<String>>> = {
        // Cache up to 10,000 tokenized results
        Mutex::new(LruCache::new(std::num::NonZeroUsize::new(10_000).unwrap()))
    };
}

/// Compute a fast hash for cache key generation
pub(super) fn compute_content_hash(content: &str, filename: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    content.hash(&mut hasher);
    filename.hash(&mut hasher);
    hasher.finish()
}

/// Structure to hold timing information for file processing stages
pub struct FileProcessingTimings {
    pub file_io: Option<Duration>,

    // AST parsing timings
    pub ast_parsing: Option<Duration>,
    pub ast_parsing_language_init: Option<Duration>,
    pub ast_parsing_parser_init: Option<Duration>,
    pub ast_parsing_tree_parsing: Option<Duration>,
    pub ast_parsing_line_map_building: Option<Duration>,

    // Block extraction timings
    pub block_extraction: Option<Duration>,
    pub block_extraction_code_structure: Option<Duration>,
    pub block_extraction_filtering: Option<Duration>,
    pub block_extraction_result_building: Option<Duration>,

    // Detailed result building timings
    pub result_building_term_matching: Option<Duration>,
    pub result_building_compound_processing: Option<Duration>,
    pub result_building_line_matching: Option<Duration>,
    pub result_building_result_creation: Option<Duration>,
    pub result_building_synchronization: Option<Duration>,
    pub result_building_uncovered_lines: Option<Duration>,
}

/// Parameters for file processing
#[derive(Clone)]
pub struct FileProcessingParams<'a> {
    pub path: &'a Path,
    pub line_numbers: &'a HashSet<usize>,
    pub allow_tests: bool,
    pub term_matches: &'a HashMap<usize, HashSet<usize>>,
    #[allow(dead_code)]
    pub num_queries: usize,
    /// Required terms already satisfied by the relative path.
    pub filename_matched_queries: HashSet<usize>,
    pub queries_terms: &'a [Vec<(String, String)>],
    pub preprocessed_queries: Option<&'a [Vec<String>]>,
    pub query_plan: &'a crate::search::query::QueryPlan,

    #[allow(dead_code)]
    pub no_merge: bool,
    pub lsp: bool,
}

/// A filename match may mark every line in a file. Index the hits once rather
/// than rescanning all of them for every AST block and fallback window.
struct LineMatchIndex {
    by_term: Vec<(usize, Vec<usize>)>,
    all_lines: Vec<usize>,
}

impl LineMatchIndex {
    fn new(term_matches: &HashMap<usize, HashSet<usize>>) -> Self {
        let mut by_term = Vec::with_capacity(term_matches.len());
        let mut all_lines = Vec::new();
        for (&term, lines) in term_matches {
            let mut sorted: Vec<_> = lines.iter().copied().collect();
            sorted.sort_unstable();
            all_lines.extend_from_slice(&sorted);
            by_term.push((term, sorted));
        }
        all_lines.sort_unstable();
        all_lines.dedup();
        Self { by_term, all_lines }
    }

    fn terms_in(&self, (start, end): (usize, usize)) -> HashSet<usize> {
        self.by_term
            .iter()
            .filter_map(|(term, lines)| {
                let first = lines.partition_point(|&line| line < start);
                lines.get(first).filter(|&&line| line <= end).map(|_| *term)
            })
            .collect()
    }

    /// Only materialize code and tokenize if the AST accepts this span.
    /// Return the term IDs for keyword reporting, including filename hits.
    fn accepted_terms(
        &self,
        span: (usize, usize),
        plan: &crate::search::query::QueryPlan,
        path_terms: &HashSet<usize>,
        debug_mode: bool,
    ) -> Option<HashSet<usize>> {
        if plan.is_simple_query && self.by_term.is_empty() {
            return None;
        }
        let mut terms = self.terms_in(span);
        // Required terms in the relative path participate in evaluation,
        // but do not create synthetic source row matches.
        terms.extend(path_terms);
        evaluate_block_terms(span, &terms, plan, debug_mode).then_some(terms)
    }

    /// SearchResult uses sorted, distinct, zero-based offsets within the block.
    fn relative_lines(&self, (start, end): (usize, usize)) -> Option<Vec<usize>> {
        let first = self.all_lines.partition_point(|&line| line < start);
        let tail = &self.all_lines[first..];
        let count = tail.partition_point(|&line| line <= end);
        (count > 0).then(|| tail[..count].iter().map(|&line| line - start).collect())
    }
}

/// Evaluate whether a block of lines satisfies a complex AST query
/// using the 'evaluate' method in `elastic_query::Expr`. We assume
/// the 'term_matches' map uses the same indexing as the AST's QueryPlan term_indices.
#[allow(dead_code)]
pub fn filter_code_block_with_ast(
    block_lines: (usize, usize),
    term_matches: &HashMap<usize, HashSet<usize>>,
    plan: &crate::search::query::QueryPlan,
    debug_mode: bool,
) -> bool {
    // A single span doesn't benefit from building and sorting a reusable index.
    if plan.is_simple_query && term_matches.is_empty() {
        return false;
    }
    let matched_terms = term_matches
        .iter()
        .filter_map(|(&term, lines)| {
            lines
                .iter()
                .any(|&line| block_lines.0 <= line && line <= block_lines.1)
                .then_some(term)
        })
        .collect();
    evaluate_block_terms(block_lines, &matched_terms, plan, debug_mode)
}

fn evaluate_block_terms(
    block_lines: (usize, usize),
    matched_terms: &HashSet<usize>,
    plan: &crate::search::query::QueryPlan,
    debug_mode: bool,
) -> bool {
    if debug_mode {
        eprintln!(
            "DEBUG: Checking for terms in block {}-{}",
            block_lines.0, block_lines.1
        );
        eprintln!("DEBUG: Matched terms: {matched_terms:?}");
        eprintln!("DEBUG: Term indices: {:?}", plan.term_indices);
        eprintln!("DEBUG: Excluded terms: {:?}", plan.excluded_terms);
        eprintln!("DEBUG: AST: {:?}", plan.ast);

        // Add detailed information about which exact keywords matched
        eprintln!("DEBUG: ===== MATCHED KEYWORDS DETAILS =====");
        // PHASE 4 OPTIMIZATION: Pre-allocate with estimated size
        let mut matched_keywords = Vec::with_capacity(plan.term_indices.len());
        for (term, &idx) in &plan.term_indices {
            if matched_terms.contains(&idx) {
                matched_keywords.push(term);
                eprintln!(
                    "DEBUG: Keyword '{}' matched in block {}-{}",
                    term, block_lines.0, block_lines.1
                );
            }
        }
        if matched_keywords.is_empty() {
            eprintln!("DEBUG: No keywords matched in this block");
        } else {
            eprintln!("DEBUG: All matched keywords: {matched_keywords:?}");
        }
        eprintln!("DEBUG: ===================================");
    }

    // PHASE 3C OPTIMIZATION: Use fast path evaluation
    if let Some(result) = plan.ast.evaluate_fast_path(matched_terms, plan) {
        if debug_mode {
            eprintln!(
                "DEBUG: Fast path evaluation for block {}-{}: {}",
                block_lines.0, block_lines.1, result
            );
        }
        return result;
    }

    // Check if we have any matches at all
    if matched_terms.is_empty() && !plan.has_only_excluded_terms && !plan.is_universal_query {
        if debug_mode {
            eprintln!(
                "DEBUG: No matched terms in block {}-{}, returning false",
                block_lines.0, block_lines.1
            );
        }
        return false;
    }

    // Universal query - accept all blocks
    if plan.is_universal_query && matched_terms.is_empty() {
        if debug_mode {
            eprintln!(
                "DEBUG: Universal query - accepting block {}-{}",
                block_lines.0, block_lines.1
            );
        }
        return true;
    }

    // Use the AST evaluation directly
    if debug_mode {
        eprintln!("DEBUG: ===== AST EVALUATION =====");
        eprintln!("DEBUG: Matched terms: {matched_terms:?}");
        eprintln!("DEBUG: Term indices: {:?}", plan.term_indices);
    }

    // PHASE 3C OPTIMIZATION: Use cached evaluation when possible
    // Note: We can't use mutable reference in filter_code_block_with_ast,
    // so we fall back to regular evaluation here
    let result = plan.ast.evaluate(matched_terms, &plan.term_indices, false);

    if debug_mode {
        eprintln!("DEBUG: ===== EVALUATION RESULT =====");
        eprintln!("DEBUG: AST evaluation result: {result}");
        eprintln!(
            "DEBUG: Block {}-{} will be {}",
            block_lines.0,
            block_lines.1,
            if result { "INCLUDED" } else { "EXCLUDED" }
        );
        eprintln!("DEBUG: ============================");
    }

    let decision = result;

    if debug_mode {
        eprintln!(
            "DEBUG: Block {}-{} matched terms: {:?}",
            block_lines.0, block_lines.1, matched_terms
        );
        eprintln!("DEBUG: AST evaluation result: {decision}");
    }

    if debug_mode {
        eprintln!(
            "DEBUG: filter_code_block_with_ast => lines {block_lines:?} => matched {matched_terms:?}, decision={decision}"
        );
    }
    decision
}

/// Evaluate whether a tokenized block satisfies a complex AST query
/// using the 'evaluate' method in `elastic_query::Expr`.
pub fn filter_tokenized_block(
    tokenized_content: &[String],
    _term_indices: &HashMap<String, usize>,
    plan: &crate::search::query::QueryPlan,
    debug_mode: bool,
) -> bool {
    // Early termination: if query has only excluded terms and content is empty, return true
    if tokenized_content.is_empty() {
        return plan.has_only_excluded_terms;
    }

    // PHASE 3C OPTIMIZATION: Batch term index resolution
    let mut matched_terms = resolve_term_indices_batch(tokenized_content, &plan.term_indices);

    // PHASE 3C OPTIMIZATION: Early termination for required terms with indices
    if !plan.required_terms_indices.is_empty() {
        let has_all_required = plan
            .required_terms_indices
            .iter()
            .all(|idx| matched_terms.contains(idx));

        if !has_all_required {
            // Check for special cases in compound words
            let missing_required: Vec<usize> = plan
                .required_terms_indices
                .iter()
                .filter(|idx| !matched_terms.contains(idx))
                .copied()
                .collect();

            let mut check_special_cases = false;
            for idx in &missing_required {
                // PHASE 5 OPTIMIZATION: Use pre-computed special case info
                if plan.special_case_indices.contains(idx) {
                    // Use pre-computed lowercase term for O(n) lookup (but avoid is_special_case call)
                    if let Some(term_lower) = plan.special_case_terms_lower.get(idx) {
                        if tokenized_content.iter().any(|t| t == term_lower) {
                            matched_terms.insert(*idx);
                            check_special_cases = true;
                        }
                    }
                }
            }

            if !check_special_cases {
                return false;
            }
        }
    }

    // PHASE 3C OPTIMIZATION: Early termination for simple queries
    if plan.is_simple_query && !matched_terms.is_empty() {
        return true;
    }

    // PHASE 5 OPTIMIZATION: Use pre-computed special case indices
    // Skip the expensive is_special_case() calls by using pre-computed data
    for &idx in &plan.special_case_indices {
        // Skip if we already matched this term
        if matched_terms.contains(&idx) {
            continue;
        }

        // Use pre-computed lowercase term
        if let Some(term_lower) = plan.special_case_terms_lower.get(&idx) {
            if tokenized_content.iter().any(|t| t == term_lower) {
                matched_terms.insert(idx);
                if debug_mode {
                    // Find the original term for debug output
                    if let Some(term) = plan
                        .term_indices
                        .iter()
                        .find(|(_, &i)| i == idx)
                        .map(|(t, _)| t)
                    {
                        eprintln!("DEBUG: Special case term '{term}' matched in tokenized content");
                    }
                }
            }
        }
    }

    if debug_mode {
        eprintln!("DEBUG: Checking for terms in tokenized block");
        eprintln!("DEBUG: Tokenized content: {tokenized_content:?}");
        eprintln!("DEBUG: Matched terms: {matched_terms:?}");
        eprintln!("DEBUG: Term indices: {:?}", plan.term_indices);
        eprintln!("DEBUG: Excluded terms: {:?}", plan.excluded_terms);
        eprintln!("DEBUG: AST: {:?}", plan.ast);

        // Add detailed information about which exact keywords matched
        eprintln!("DEBUG: ===== MATCHED KEYWORDS DETAILS =====");
        // PHASE 4 OPTIMIZATION: Pre-allocate with estimated size
        let mut matched_keywords = Vec::with_capacity(plan.term_indices.len());
        for (term, &idx) in &plan.term_indices {
            if matched_terms.contains(&idx) {
                matched_keywords.push(term);
                eprintln!("DEBUG: Keyword '{term}' matched in tokenized block");
            }
        }
        if matched_keywords.is_empty() {
            eprintln!("DEBUG: No keywords matched in this block");
        } else {
            eprintln!("DEBUG: All matched keywords: {matched_keywords:?}");
        }
        eprintln!("DEBUG: ===================================");
    }

    // Check if we have any matches at all
    if matched_terms.is_empty() {
        // Check if the query only contains excluded terms
        if plan.has_only_excluded_terms {
            return true;
        }
        // Check if this is a universal query (e.g., filename-only search)
        if plan.is_universal_query {
            if debug_mode {
                eprintln!("DEBUG: Universal query - accepting all blocks");
            }
            return true;
        }
        if debug_mode {
            eprintln!("DEBUG: No matched terms in tokenized block, returning false");
        }
        return false;
    }

    // Use the AST evaluation directly
    if debug_mode {
        eprintln!("DEBUG: ===== AST EVALUATION =====");
        eprintln!("DEBUG: Matched terms: {matched_terms:?}");
        eprintln!("DEBUG: Term indices: {:?}", plan.term_indices);
    }

    // PHASE 3C OPTIMIZATION: Use fast-path evaluation when possible
    if let Some(result) = plan.ast.evaluate_fast_path(&matched_terms, plan) {
        if debug_mode {
            eprintln!("DEBUG: Fast path evaluation result: {result}");
        }
        return result;
    }

    // Use the evaluate function from the elastic query module
    let result = plan.ast.evaluate(&matched_terms, &plan.term_indices, false);

    if debug_mode {
        eprintln!("DEBUG: ===== EVALUATION RESULT =====");
        eprintln!("DEBUG: AST evaluation result: {result}");
        eprintln!(
            "DEBUG: Block will be {}",
            if result { "INCLUDED" } else { "EXCLUDED" }
        );
        eprintln!("DEBUG: ============================");
    }

    let decision = result;

    if debug_mode {
        eprintln!("DEBUG: Tokenized block matched terms: {matched_terms:?}");
        eprintln!("DEBUG: AST evaluation result: {decision}");
        eprintln!(
            "DEBUG: filter_tokenized_block => matched {matched_terms:?}, decision={decision}"
        );
    }

    decision
}

/// Determines a better node type for fallback context by analyzing the line content
fn determine_fallback_node_type(line: &str, extension: Option<&str>) -> String {
    let trimmed = line.trim();

    if trimmed.starts_with("//")
        || trimmed.starts_with("/*")
        || trimmed.starts_with("*")
        || (trimmed.starts_with("#") && extension.is_some_and(|ext| ext == "py" || ext == "rb"))
        || trimmed.starts_with("'''")
        || trimmed.starts_with("\"\"\"")
    {
        return "comment".to_string();
    }

    let lowercase = trimmed.to_lowercase();

    if (trimmed.contains("fn ")
        && (trimmed.contains("(") || trimmed.contains(")"))
        && extension == Some("rs"))
        || (trimmed.contains("func ") && extension == Some("go"))
        || (trimmed.contains("function ")
            && extension.is_some_and(|ext| ext == "js" || ext == "ts"))
        || (lowercase.contains("def ") && extension == Some("py"))
        || (trimmed.contains("public")
            && trimmed.contains("void")
            && extension.is_some_and(|ext| ext == "java" || ext == "kt"))
    {
        return "function".to_string();
    }

    // For languages with a real AST implementation, the generic
    // "class "/"interface " substring heuristic only applies when the keyword
    // stands alone — not glued inside identifiers or dotted paths like
    // `org.gnome.desktop.interface` in shell one-liners. Unsupported
    // languages keep the legacy substring behavior for text search.
    let class_like = if extension
        .is_some_and(|ext| crate::language::factory::get_language_impl(ext).is_some())
    {
        contains_standalone_keyword(trimmed, "class")
            || contains_standalone_keyword(trimmed, "interface")
    } else {
        trimmed.contains("class ") || trimmed.contains("interface ")
    };

    if class_like
        || (trimmed.contains("struct ")
            && extension
                .is_some_and(|ext| ext == "rs" || ext == "go" || ext == "c" || ext == "cpp"))
        || (trimmed.contains("type ") && trimmed.contains("struct") && extension == Some("go"))
        || (trimmed.contains("enum "))
    {
        return "class".to_string();
    }

    if trimmed.starts_with("import ")
        || trimmed.starts_with("from ")
        || trimmed.starts_with("require ")
        || trimmed.starts_with("use ")
        || trimmed.starts_with("#include ")
    {
        return "import".to_string();
    }

    if (trimmed.starts_with("let ") || trimmed.starts_with("var ") || trimmed.starts_with("const "))
        || (trimmed.contains("=") && !trimmed.contains("==") && !trimmed.contains("=>"))
    {
        return "variable_declaration".to_string();
    }

    if trimmed.starts_with("if ")
        || trimmed.starts_with("for ")
        || trimmed.starts_with("while ")
        || trimmed.starts_with("switch ")
        || trimmed.starts_with("match ")
    {
        return "control_flow".to_string();
    }

    "code".to_string()
}

/// Batch processing context for uncovered lines optimization
struct BatchProcessingContext<'a> {
    match_index: &'a LineMatchIndex,
    uncovered_lines: &'a [usize],
    covered_lines: &'a mut HashSet<usize>,
    lines: &'a [&'a str],
    params: &'a FileProcessingParams<'a>,
    extension: &'a str,
    unique_query_terms: &'a HashSet<String>,
    results: &'a mut Vec<SearchResult>,
    timings: &'a mut FileProcessingTimings,
    debug_mode: bool,
}

/// Merge overlapping fallback windows and check their terms before tokenizing.
fn process_uncovered_lines_batch(ctx: &mut BatchProcessingContext) {
    if ctx.uncovered_lines.is_empty() {
        return;
    }

    if ctx.debug_mode {
        eprintln!(
            "DEBUG: SMART CONTEXT WINDOW MERGING: Processing {} uncovered lines with enhanced merging",
            ctx.uncovered_lines.len()
        );
    }

    // Test detection optimization: Use pooled parser for better performance
    let mut parser_opt = None;
    if !ctx.params.allow_tests && ctx.extension != "rs" {
        if let Some(language_impl) = crate::language::factory::get_language_impl(ctx.extension) {
            // Use pooled parser for test detection as well
            if let Ok(parser) = crate::language::get_pooled_parser(ctx.extension) {
                parser_opt = Some((parser, language_impl));
            }
        }
    }

    // VOCABULARY CACHE OPTIMIZATION: Cached vocabulary is now accessed directly through
    // tokenization::split_compound_word_for_filtering() calls, eliminating repeated vocabulary loading

    // SMART CONTEXT WINDOW MERGING: Pre-compute context windows with enhanced merging
    let default_context_size = 5;
    // PHASE 4 OPTIMIZATION: Pre-allocate with line numbers size
    let mut context_windows = Vec::with_capacity(ctx.params.line_numbers.len());

    // PHASE 3A OPTIMIZATION: Pre-compile query terms into lowercase for faster matching
    let query_terms_lower: HashSet<String> = ctx
        .unique_query_terms
        .iter()
        .map(|s| s.to_lowercase())
        .collect();

    if ctx.debug_mode {
        let file_text_lower = ctx.lines.join("\n").to_lowercase();
        if !query_terms_lower
            .iter()
            .any(|term| file_text_lower.contains(term))
        {
            eprintln!("DEBUG: SMART MERGING: No query terms found in file content, processing minimal contexts");
        }
    }

    let skip_test_file = !ctx.params.allow_tests && is_test_file(ctx.params.path);
    // Step 1: Generate all potential context windows with pre-filtering
    for &line_num in ctx.uncovered_lines {
        // Skip if line is already covered by previous processing
        if ctx.covered_lines.contains(&line_num) {
            if ctx.debug_mode {
                eprintln!("DEBUG: Line {line_num} already covered, skipping");
            }
            continue;
        }

        // Skip fallback context for test files if allow_tests is false
        if skip_test_file {
            if ctx.debug_mode {
                eprintln!(
                    "DEBUG: Skipping fallback context for test file: {:?}",
                    ctx.params.path
                );
            }
            continue;
        }

        // Check if the line is in a test function/module using the shared parser
        if !ctx.params.allow_tests && line_num <= ctx.lines.len() {
            if let Some((ref mut parser, ref language_impl)) = parser_opt {
                let line_content = ctx.lines[line_num - 1];

                if let Some(tree) = parser.parse(line_content, None) {
                    let node = tree.root_node();
                    if language_impl.is_test_node(&node, line_content.as_bytes()) {
                        if ctx.debug_mode {
                            eprintln!(
                                "DEBUG: Skipping fallback context for test code: '{}'",
                                line_content.trim()
                            );
                        }
                        continue;
                    }
                }
            }
        }

        // Calculate context window bounds
        let line_idx = line_num - 1;
        let context_start_idx = line_idx.saturating_sub(default_context_size);
        let context_end_idx = std::cmp::min(line_idx + default_context_size, ctx.lines.len() - 1);

        if context_start_idx <= context_end_idx {
            let context_start = context_start_idx + 1;
            let context_end = context_end_idx + 1;
            context_windows.push((
                line_num,
                context_start,
                context_end,
                context_start_idx,
                context_end_idx,
            ));
        }
    }

    if ctx.debug_mode {
        eprintln!("DEBUG: Generated {} context windows", context_windows.len());
    }

    // Step 2: Enhanced merging with smart gap detection and aggressive combining
    // At the start of a file multiple hits can share a clipped window.
    // The first hit determines the AST node kind (and ranking boost).
    // Resolve ties by source line, independent of hash-set iteration.
    context_windows.sort_by_key(|&(line, start, _, _, _)| (start, line));

    // PHASE 4 OPTIMIZATION: Pre-allocate with context windows size
    let mut merged_windows = Vec::with_capacity(context_windows.len());
    let mut current_window: Option<(Vec<usize>, usize, usize, usize, usize)> = None;

    // SMART MERGING OPTIMIZATION: Use dynamic threshold based on context density
    // PHASE 3A OPTIMIZATION: More aggressive merging reduces number of contexts to process
    let dynamic_merge_threshold = if context_windows.len() > 10 {
        // More aggressive merging for many context windows
        default_context_size + 3 // Increased from +2 to +3 for better batching
    } else if context_windows.len() > 5 {
        // Medium merging for moderate windows
        default_context_size + 1
    } else {
        // Standard merging for fewer windows
        1
    };

    for (line_num, context_start, context_end, context_start_idx, context_end_idx) in
        context_windows
    {
        match current_window.as_mut() {
            None => {
                // First window
                current_window = Some((
                    vec![line_num],
                    context_start,
                    context_end,
                    context_start_idx,
                    context_end_idx,
                ));
            }
            Some((lines, _, current_end, _, current_end_idx)) => {
                // ENHANCED MERGING: More aggressive gap detection
                let gap = if context_start > *current_end {
                    context_start - *current_end - 1
                } else {
                    0 // Overlapping
                };

                // Merge if overlapping, adjacent, or within dynamic threshold
                if context_start <= *current_end + dynamic_merge_threshold {
                    // SMART MERGING: Extend current window and track all original lines
                    lines.push(line_num);
                    *current_end = (*current_end).max(context_end);
                    *current_end_idx = (*current_end_idx).max(context_end_idx);

                    if ctx.debug_mode && gap > 1 {
                        eprintln!("DEBUG: SMART MERGING: Merged contexts with gap of {gap} lines (threshold: {dynamic_merge_threshold})");
                    }
                } else {
                    // Gap too large, finalize current window and start new one
                    merged_windows.push(current_window.take().unwrap());
                    current_window = Some((
                        vec![line_num],
                        context_start,
                        context_end,
                        context_start_idx,
                        context_end_idx,
                    ));

                    if ctx.debug_mode {
                        eprintln!("DEBUG: SMART MERGING: Gap of {gap} lines exceeds threshold {dynamic_merge_threshold}, creating new window");
                    }
                }
            }
        }
    }

    // Don't forget to add the last window
    if let Some(window) = current_window {
        merged_windows.push(window);
    }

    if ctx.debug_mode {
        eprintln!(
            "DEBUG: SMART MERGING: Merged into {} optimized context windows (reduced from {})",
            merged_windows.len(),
            ctx.uncovered_lines.len()
        );
        for (i, (lines, start, end, _, _)) in merged_windows.iter().enumerate() {
            eprintln!(
                "DEBUG: Window {}: lines {:?} -> context {}-{} (size: {} lines)",
                i,
                lines,
                start,
                end,
                end - start + 1
            );
        }
    }

    // PHASE 3A OPTIMIZATION: Pre-allocate results vector with estimated capacity
    // This avoids vector reallocation during result creation
    let estimated_results = merged_windows.len();
    ctx.results.reserve(estimated_results);

    // Merged windows are disjoint. Tokenize each accepted window only once.
    for (original_lines, context_start, context_end, context_start_idx, context_end_idx) in
        merged_windows
    {
        let span = (context_start, context_end);
        ctx.covered_lines.extend(context_start..=context_end);
        let Some(matched_term_indices) = ctx.match_index.accepted_terms(
            span,
            ctx.params.query_plan,
            &ctx.params.filename_matched_queries,
            ctx.debug_mode,
        ) else {
            continue;
        };
        let context_code = ctx.lines[context_start_idx..=context_end_idx].join("\n");

        // Determine node type based on the first original line (for consistency with original behavior)
        let primary_line = original_lines[0];
        let node_type =
            determine_fallback_node_type(ctx.lines[primary_line - 1], Some(ctx.extension));

        if ctx.debug_mode {
            eprintln!("DEBUG: Inferred node type for merged fallback context: {node_type}");
            eprintln!(
                "DEBUG: Processing merged context window: lines {}-{} (size: {}) covering original lines: {:?}",
                context_start,
                context_end,
                context_end - context_start + 1,
                original_lines
            );
        }

        // TEST FUNCTION FILTERING: Skip merged context windows that contain test functions when allow_tests=false
        if !ctx.params.allow_tests {
            // Use string-based test detection for merged context windows since AST parsing
            // of extracted context may not preserve full structure needed for is_test_node
            let is_test_context = context_code.contains("#[test]")
                || context_code.lines().any(|line| {
                    let trimmed = line.trim();
                    trimmed.starts_with("fn test_") || trimmed.starts_with("pub fn test_")
                });

            if ctx.debug_mode {
                eprintln!(
                    "DEBUG: Test function check for merged context window at lines {context_start}-{context_end}: is_test={is_test_context}"
                );
            }

            if is_test_context {
                if ctx.debug_mode {
                    eprintln!(
                        "DEBUG: Filtering out merged context window at lines {context_start}-{context_end} (contains test function)"
                    );
                }
                continue;
            }
        }

        // AGGRESSIVE PRE-FILTERING: Fast string contains() check before expensive tokenization
        // This optimization skips contexts that obviously don't contain any query terms
        // String contains() is ~100x faster than full tokenization + compound word processing
        //
        // FILENAME MATCH FIX: For filename-based matches, be more lenient with pre-filtering
        // When a file matches by filename, we should include context even if individual lines
        // don't contain query terms, because the user's intent is to see the file content
        //
        // HEURISTIC: Detect filename matches by checking if any term matches ALL lines in the file
        // This is characteristic of filename-based matching where the entire file is considered relevant
        let file_line_count = ctx.lines.len();
        let is_likely_filename_match = ctx
            .params
            .term_matches
            .values()
            .any(|lines| lines.len() >= file_line_count);
        // PHASE 3A OPTIMIZATION: Reuse pre-computed lowercase query terms
        let context_text_lower = context_code.to_lowercase();
        let has_potential_query_matches = query_terms_lower
            .iter()
            .any(|term| context_text_lower.contains(term));

        // Skip aggressive pre-filtering for filename matches to preserve all context
        if !has_potential_query_matches && !is_likely_filename_match {
            if ctx.debug_mode {
                eprintln!(
                    "DEBUG: AGGRESSIVE PRE-FILTERING: Context {context_start}-{context_end} contains no query terms, skipping expensive processing"
                );
            }
            continue;
        }

        if ctx.debug_mode {
            if has_potential_query_matches {
                eprintln!(
                    "DEBUG: AGGRESSIVE PRE-FILTERING: Context {context_start}-{context_end} passed pre-filter, proceeding with tokenization"
                );
            } else if is_likely_filename_match {
                eprintln!(
                    "DEBUG: AGGRESSIVE PRE-FILTERING: Context {context_start}-{context_end} bypassed pre-filter due to filename match, proceeding with tokenization"
                );
            }
        }

        let context_terms = if ctx.params.query_plan.exact {
            ranking::preprocess_text_with_filename(
                &context_code,
                &ctx.params
                    .path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy(),
            )
        } else {
            ranking::preprocess_text(&context_code)
        };

        {
            // Start measuring compound word processing time
            let compound_start = Instant::now();

            // BATCH OPTIMIZATION: Calculate metrics once for the entire merged context window
            // PHASE 3A OPTIMIZATION: Use HashSet for O(1) lookups instead of Vec iterations
            let context_terms_set: HashSet<&String> = context_terms.iter().collect();

            let direct_matches: HashSet<&String> = ctx
                .unique_query_terms
                .iter()
                .filter(|t| context_terms_set.contains(t))
                .collect();

            let mut compound_matches = HashSet::new();
            // VOCABULARY CACHE OPTIMIZATION: Use cached vocabulary for filtering compound word processing
            // PHASE 3A OPTIMIZATION: Skip compound processing if no query terms have multiple parts
            let needs_compound_processing = ctx
                .unique_query_terms
                .iter()
                .any(|t| t.contains('_') || t.contains('-'));

            if needs_compound_processing {
                for qterm in ctx.unique_query_terms {
                    if direct_matches.contains(&qterm) {
                        continue;
                    }
                    // Use cached compound word splitting optimized for filtering operations
                    let parts = tokenization::split_compound_word_for_filtering(qterm);
                    if parts.len() > 1 && parts.iter().all(|part| context_terms_set.contains(&part))
                    {
                        compound_matches.insert(qterm);
                    }
                }
            }

            // Add to compound processing time
            let compound_duration = compound_start.elapsed();
            if let Some(duration) = ctx.timings.result_building_compound_processing {
                ctx.timings.result_building_compound_processing =
                    Some(duration + compound_duration);
            } else {
                ctx.timings.result_building_compound_processing = Some(compound_duration);
            }

            let context_unique_terms = direct_matches.len() + compound_matches.len();
            let context_total_matches = direct_matches.len() + compound_matches.len();

            // Collect matched keywords for merged fallback context
            // PHASE 4 OPTIMIZATION: Pre-allocate with estimated size
            let mut matched_keywords = Vec::with_capacity(ctx.params.query_plan.term_indices.len());

            // Add direct matches
            matched_keywords.extend(direct_matches.iter().map(|s| (*s).clone()));

            // Add compound matches
            matched_keywords.extend(compound_matches.iter().map(|s| (*s).clone()));

            // Start measuring line matching time
            let line_matching_start = Instant::now();

            let matched_lines = ctx.match_index.relative_lines(span);

            // Add to line matching time
            let line_matching_duration = line_matching_start.elapsed();
            if let Some(duration) = ctx.timings.result_building_line_matching {
                ctx.timings.result_building_line_matching = Some(duration + line_matching_duration);
            } else {
                ctx.timings.result_building_line_matching = Some(line_matching_duration);
            }

            // Add the corresponding terms from the query plan
            for (term, &idx) in &ctx.params.query_plan.term_indices {
                if matched_term_indices.contains(&idx)
                    && !ctx.params.query_plan.excluded_terms.contains(term)
                {
                    matched_keywords.push(term.clone());
                }
            }

            // Remove duplicates
            matched_keywords.sort();
            matched_keywords.dedup();

            // Start measuring result creation time
            let result_creation_start = Instant::now();

            // Symbol signature not used since symbols functionality was removed
            let symbol_signature = None;

            // BATCH OPTIMIZATION: Create single result for merged context window instead of multiple individual results
            let result = SearchResult {
                file: ctx.params.path.to_string_lossy().to_string(),
                lines: (context_start, context_end),
                node_type,
                code: context_code,
                symbol_signature,
                matched_by_filename: None,
                rank: None,
                score: None,
                tfidf_score: None,
                bm25_score: None,
                tfidf_rank: None,
                bm25_rank: None,
                new_score: None,
                hybrid2_rank: None,
                combined_score_rank: None,
                file_unique_terms: Some(context_unique_terms),
                file_total_matches: Some(context_total_matches),
                file_match_rank: None,
                block_unique_terms: Some(context_unique_terms),
                block_total_matches: Some(context_total_matches),
                parent_file_id: None,
                block_id: None,
                matched_keywords: if matched_keywords.is_empty() {
                    None
                } else {
                    Some(matched_keywords)
                },
                matched_lines,
                tokenized_content: Some(context_terms),
                lsp_info: None,
                context_role: None,
                owner_resolution: None,
                deferred_reads: Default::default(),
                call_site: None,
                parent_context: None,
            };

            // Add to result creation time
            let result_creation_duration = result_creation_start.elapsed();
            if let Some(duration) = ctx.timings.result_building_result_creation {
                ctx.timings.result_building_result_creation =
                    Some(duration + result_creation_duration);
            } else {
                ctx.timings.result_building_result_creation = Some(result_creation_duration);
            }

            // Start measuring synchronization time (in this case, just adding to results)
            let sync_start = Instant::now();

            ctx.results.push(result);

            // Add to synchronization time
            let sync_duration = sync_start.elapsed();
            if let Some(duration) = ctx.timings.result_building_synchronization {
                ctx.timings.result_building_synchronization = Some(duration + sync_duration);
            } else {
                ctx.timings.result_building_synchronization = Some(sync_duration);
            }
        }
    }

    // Return parser to pool if it was used
    if let Some((parser, _)) = parser_opt {
        crate::language::return_pooled_parser(ctx.extension, parser);
    }

    if ctx.debug_mode {
        eprintln!(
            "DEBUG: SMART CONTEXT WINDOW MERGING: Completed processing {} uncovered lines",
            ctx.uncovered_lines.len()
        );
    }
}

// PHASE 3B OPTIMIZATION: Cache for pre-tokenized query terms across file processing
thread_local! {
    static QUERY_TERMS_CACHE: RefCell<HashMap<String, Vec<String>>> = RefCell::new(HashMap::new());
}

// PHASE 3C OPTIMIZATION: Batch term index resolution
fn resolve_term_indices_batch(
    tokens: &[String],
    term_indices: &HashMap<String, usize>,
) -> HashSet<usize> {
    let mut matched_terms = HashSet::with_capacity(tokens.len().min(term_indices.len()));

    for token in tokens {
        if let Some(&idx) = term_indices.get(token) {
            matched_terms.insert(idx);
        }
    }

    matched_terms
}

/// Main function for processing a file with matched lines
pub fn process_file_with_results(
    params: &FileProcessingParams,
) -> Result<(Vec<SearchResult>, FileProcessingTimings)> {
    process_with_calls(params, None, None, None, false, 0, None)
}

pub(super) fn process_with_calls(
    params: &FileProcessingParams,
    mut calls: Option<(&str, &mut super::search_output::usage::CallSites)>,
    name: Option<(&super::search_runner::standalone::Name, &mut Vec<usize>)>,
    caller_condition: Option<(&str, &crate::search::query::QueryPlan)>,
    rows_only: bool,
    short_body_bytes: usize,
    snapshot: Option<&mut u64>,
) -> Result<(Vec<SearchResult>, FileProcessingTimings)> {
    let mut timings = FileProcessingTimings {
        file_io: None,

        // AST parsing timings
        ast_parsing: None,
        ast_parsing_language_init: None,
        ast_parsing_parser_init: None,
        ast_parsing_tree_parsing: None,
        ast_parsing_line_map_building: None,

        // Block extraction timings
        block_extraction: None,
        block_extraction_code_structure: None,
        block_extraction_filtering: None,
        block_extraction_result_building: None,

        // Detailed result building timings
        result_building_term_matching: None,
        result_building_compound_processing: None,
        result_building_line_matching: None,
        result_building_result_creation: None,
        result_building_synchronization: None,
        result_building_uncovered_lines: None,
    };

    // Measure file I/O time
    let file_io_start = Instant::now();
    let content = fs::read_to_string(params.path)
        .context(format!("Failed to read file: {:?}", params.path))?;
    let file_io_duration = file_io_start.elapsed();
    if let Some(hash) = snapshot {
        *hash = compute_content_hash(&content, &params.path.to_string_lossy());
    }
    timings.file_io = Some(file_io_duration);

    // Extensionless shell scripts resolve to the synthetic "sh" extension via
    // first-line shebang sniffing; everything else is byte-identical to before.
    let extension =
        crate::language::factory::effective_extension(params.path, content.lines().next());

    // Get debug mode setting
    let debug_mode = std::env::var("PROBE_DEBUG").unwrap_or_default() == "1";

    // Keep a matched literal up to the scanner's 2,000-byte limit.
    // In particular caller: scans a single literal before ranking. Blanking
    // its row here can silently remove that file from a mixed BM25 page.
    // The smaller limit still applies to surrounding source.
    let literal = matches!(
        &params.query_plan.ast,
        crate::search::elastic_query::Expr::Term {
            exact: true,
            field: None,
            excluded: false,
            ..
        }
    );
    let mut lines: Vec<&str> = content
        .lines()
        .enumerate()
        .map(|(i, line)| {
            if line.len() > 500
                && !(literal && line.len() <= 2000 && params.line_numbers.contains(&(i + 1)))
            {
                if debug_mode {
                    eprintln!(
                        "DEBUG: Skipping line {} with length {} (exceeds 500 character limit)",
                        i + 1,
                        line.len()
                    );
                }
                ""
            } else {
                line
            }
        })
        .collect();
    let mut results = Vec::new();
    let mut covered_lines = HashSet::new();

    // Prepare query terms once for the entire file
    let query_terms: Vec<String> = if let Some(prep) = params.preprocessed_queries {
        prep.iter().flat_map(|v| v.iter().cloned()).collect()
    } else {
        params
            .queries_terms
            .iter()
            .flat_map(|pairs| pairs.iter().map(|(_, s)| s.clone()))
            .collect()
    };
    let unique_query_terms: HashSet<String> = query_terms.into_iter().collect();

    if debug_mode {
        eprintln!("DEBUG: Processing file: {:?}", params.path);
        eprintln!("DEBUG:   matched lines: {:?}", params.line_numbers);
        eprintln!("DEBUG:   file I/O time: {file_io_duration:?}");
        eprintln!(
            "DEBUG: Processing {} unique query terms",
            unique_query_terms.len()
        );
    }

    // Measure AST parsing time with sub-steps
    let ast_parsing_start = Instant::now();

    // PARSER POOLING OPTIMIZATION: Use pooled parsers to avoid expensive initialization
    //
    // Previous implementation created a new parser for each file:
    // - Parser::new() + set_language() for every file (expensive)
    // - Language implementation lookup for every file (redundant)
    //
    // New implementation uses parser pooling:
    // - Reuses pre-configured parsers from a thread-safe pool
    // - Eliminates parser creation and language setup overhead
    // - Automatically manages parser lifecycle (get/return)

    // Measure language initialization time (now minimal due to pooling)
    let language_init_start = Instant::now();
    let language_supported = crate::language::factory::get_language_impl(extension).is_some();
    let language_init_duration = language_init_start.elapsed();
    timings.ast_parsing_language_init = Some(language_init_duration);

    // Measure parser initialization time (now minimal due to pooling)
    let parser_init_start = Instant::now();
    // Parser initialization is now handled internally by the pooling system
    let parser_init_duration = parser_init_start.elapsed();
    timings.ast_parsing_parser_init = Some(parser_init_duration);

    // Measure tree parsing time (this is where the real optimization happens)
    let tree_parsing_start = Instant::now();
    let mask_tests = extension == "rs" && !params.allow_tests && content.contains("test");

    // Capture the parsed tree instead of discarding it
    let parsed_tree = if language_supported {
        // Use the new pooled parser approach - this eliminates the expensive
        // parser creation and language setup that was happening for each file
        source_tree(params.path, &content, extension, mask_tests)
    } else {
        None
    };
    let tree_parsing_duration = tree_parsing_start.elapsed();
    timings.ast_parsing_tree_parsing = Some(tree_parsing_duration);

    // Measure line map building time (this is an approximation since we can't directly measure it)
    let line_map_building_start = Instant::now();

    // Rust test guards are often on another line. Use the full syntax tree
    // before either the AST renderer or lexical fallback slices whole rows.
    let visible = if mask_tests {
        parsed_tree.as_ref().and_then(|tree| {
            crate::language::rust::hide_test_items(
                tree.root_node(),
                &content,
                name.is_some() || caller_condition.is_some(),
            )
        })
    } else {
        None
    };
    // Some grammars expose syntax without an outline renderer. Keep these
    // extra trees local to queries that require syntax verification.
    let extra = if !language_supported
        && (name.is_some()
            || caller_condition.is_some()
            || calls
                .as_ref()
                .is_some_and(|(callee, _)| callee.contains('.')))
    {
        super::search_output::usage::receivers::parse(extension, &content)
    } else {
        None
    };
    let syntax = parsed_tree.as_ref().or(extra.as_ref());
    let (mut matches, matched_lines, filtered);
    let params = if visible.is_some() || name.is_some() || caller_condition.is_some() {
        matches = params.term_matches.clone();
        if let Some(visible) = visible.as_deref() {
            let mut changed = HashMap::new();
            for (i, (line, text)) in lines.iter_mut().zip(visible.lines()).enumerate() {
                if !line.is_empty() && *line != text {
                    *line = text.trim_end();
                    if params.line_numbers.contains(&(i + 1)) {
                        changed.insert(i + 1, line.to_lowercase());
                    }
                }
            }
            // A single row can contain both production and test code. Drop
            // matches from the removed portion as well as fully hidden rows.
            for (term, index) in &params.query_plan.term_indices {
                if let Some(rows) = matches.get_mut(index) {
                    rows.retain(|row| changed.get(row).is_none_or(|line| line.contains(term)));
                }
            }
        }
        if let Some((name, declarations)) = name {
            let Some(tree) = syntax else {
                return Ok((results, timings));
            };
            for rows in matches.values_mut() {
                rows.retain(|&row| {
                    row.checked_sub(1)
                        .and_then(|n| lines.get(n))
                        .is_some_and(|line| name.check(tree.root_node(), row, line, declarations))
                });
            }
        }
        if let Some((callee, condition)) = caller_condition {
            let Some(tree) = syntax else {
                return Ok((results, timings));
            };
            let source = visible.as_deref().unwrap_or(&content).as_bytes();
            let mut checked = HashMap::new();
            for rows in matches.values_mut() {
                rows.retain(|&row| {
                    let Some(index) = row.checked_sub(1).filter(|&i| i < lines.len()) else {
                        return false;
                    };
                    super::search_output::usage::caller_blocks(
                        tree.root_node(),
                        lines[index],
                        index,
                        callee,
                    )
                    .any(|block| {
                        let witnesses = checked.entry(block.id()).or_insert_with(|| {
                            let body = super::search_output::usage::caller_text(block, source)?;
                            let tokens = super::tokenization::tokenize(&body);
                            if !filter_tokenized_block(
                                &tokens,
                                &condition.term_indices,
                                condition,
                                debug_mode,
                            ) {
                                return None;
                            }
                            let mut rows = Vec::new();
                            if calls.is_some() {
                                let mut seen = HashSet::new();
                                for (i, line) in body.lines().enumerate() {
                                    let old = seen.len();
                                    seen.extend(
                                        super::tokenization::tokenize(line)
                                            .iter()
                                            .filter_map(|t| condition.term_indices.get(t).copied()),
                                    );
                                    if seen.len() > old {
                                        rows.push(block.start_position().row + i + 1);
                                    }
                                    if seen.len() == condition.term_indices.len() {
                                        break;
                                    }
                                }
                            }
                            Some(rows)
                        });
                        let Some(witnesses) = witnesses else {
                            return false;
                        };
                        if let Some((_, sites)) = calls.as_mut() {
                            sites.witnesses(row, witnesses, &lines);
                        }
                        true
                    })
                });
            }
        }
        matched_lines = matches.values().flatten().copied().collect::<HashSet<_>>();
        if matched_lines.is_empty() {
            return Ok((results, timings));
        }
        filtered = FileProcessingParams {
            line_numbers: &matched_lines,
            term_matches: &matches,
            ..params.clone()
        };
        &filtered
    } else {
        params
    };

    // Build the index after the test, declaration and caller filters. A
    // removed match must not affect AST acceptance or appear in offsets.
    let match_index = LineMatchIndex::new(params.term_matches);

    // Inspect only surviving matches while the tree and source are still here.
    if let Some((name, sites)) = calls {
        sites.source_bytes = content.len();
        if let Some(tree) = syntax {
            sites.collect(tree.root_node(), &lines, params.line_numbers, name);
        }
    }

    // A tree clone shares its read-only syntax nodes. Keep the same parse
    // for signature extraction rather than looking up a second cache key.
    let signature_tree = parsed_tree.clone();
    let code_blocks_result = parse_blocks(
        &content,
        extension,
        params.line_numbers,
        params.allow_tests,
        parsed_tree,
        false,
        short_body_bytes,
    );

    let line_map_building_duration = line_map_building_start.elapsed();
    timings.ast_parsing_line_map_building = Some(line_map_building_duration);

    // Calculate total AST parsing time
    let ast_parsing_duration = ast_parsing_start.elapsed();
    timings.ast_parsing = Some(ast_parsing_duration);

    if debug_mode {
        eprintln!("DEBUG:   AST parsing time: {ast_parsing_duration:?}");
        eprintln!("DEBUG:     - Language init: {language_init_duration:?}");
        eprintln!("DEBUG:     - Parser init: {parser_init_duration:?}");
        eprintln!("DEBUG:     - Tree parsing: {tree_parsing_duration:?}");
        eprintln!("DEBUG:     - Line map building: {line_map_building_duration:?}");
    }

    // Exact text outlines skip ranking. For a single positive literal the
    // row map already supplies every possible keyword and its offsets.
    // Check the surviving rows after masking and keep the normal path for
    // filename-only matches, uncovered lines and other query plans.
    let literal_term = if rows_only && literal && params.query_plan.term_indices.len() == 1 {
        params.query_plan.term_indices.values().next().copied()
    } else {
        None
    };

    let exact_terms = super::query::is_exact_search(&params.query_plan.ast);
    if let Ok(code_blocks) = code_blocks_result {
        // PHASE 4 OPTIMIZATION: Pre-allocate results with code blocks size
        results.reserve(code_blocks.len());

        if debug_mode {
            eprintln!("DEBUG: AST parsing successful");
            eprintln!("DEBUG:   Found {} code blocks", code_blocks.len());

            for (i, block) in code_blocks.iter().enumerate() {
                eprintln!(
                    "DEBUG:   Block {}: type={}, lines={}-{}",
                    i + 1,
                    block.node_type,
                    block.start_row + 1,
                    block.end_row + 1
                );
            }
        }

        let file_id = params.path.to_string_lossy().to_string();

        // Preserve the append order and duplicates of preprocess_text_with_filename.
        let filename_terms = std::sync::OnceLock::new();

        // Measure block extraction time with sub-steps
        let block_extraction_start = Instant::now();

        // Measure code structure finding time
        let _code_structure_start = Instant::now();
        let code_structure_duration = Arc::new(Mutex::new(Duration::new(0, 0)));
        let filtering_duration = Arc::new(Mutex::new(Duration::new(0, 0)));
        let result_building_duration = Arc::new(Mutex::new(Duration::new(0, 0)));

        // Track detailed result building timings
        let term_matching_duration = Arc::new(Mutex::new(Duration::new(0, 0)));
        let compound_processing_duration = Arc::new(Mutex::new(Duration::new(0, 0)));
        let line_matching_duration = Arc::new(Mutex::new(Duration::new(0, 0)));
        let result_creation_duration = Arc::new(Mutex::new(Duration::new(0, 0)));
        let synchronization_duration = Arc::new(Mutex::new(Duration::new(0, 0)));

        // Prepare shared resources for parallel processing
        // PHASE 4 OPTIMIZATION: Pre-allocate shared results with estimated capacity
        let shared_results = Arc::new(Mutex::new(Vec::with_capacity(code_blocks.len())));
        let shared_covered_lines = Arc::new(Mutex::new(HashSet::new()));

        // Process blocks in parallel
        code_blocks
            .par_iter()
            .enumerate()
            .for_each(|(block_idx, block)| {
                // Start measuring code structure finding time for this block
                let block_start = Instant::now();

                let start_line = block.start_row + 1;
                let end_line = block.end_row + 1;

                let (final_start_line, final_end_line, is_nested_struct) = if extension == "go"
                    && block.node_type == "struct_type"
                    && block
                        .parent_node_type
                        .as_ref()
                        .is_some_and(|p| p == "function_declaration" || p == "method_declaration")
                {
                    if let Some(ps) = block.parent_start_row {
                        if let Some(pe) = block.parent_end_row {
                            (ps + 1, pe + 1, true)
                        } else {
                            (start_line, end_line, false)
                        }
                    } else {
                        (start_line, end_line, false)
                    }
                } else {
                    (start_line, end_line, false)
                };

                // Even rejected AST blocks cover their lines. Otherwise a fallback
                // window could reintroduce a block that failed the query.
                shared_covered_lines
                    .lock()
                    .unwrap()
                    .extend(final_start_line..=final_end_line);
                let span = (final_start_line, final_end_line);
                let filtering_start = Instant::now();
                let accepted = match_index.accepted_terms(
                    span,
                    params.query_plan,
                    &params.filename_matched_queries,
                    debug_mode,
                );
                let filtering_elapsed = filtering_start.elapsed();
                *filtering_duration.lock().unwrap() += filtering_elapsed;

                if let Some(matched_term_indices) = accepted {
                    let full_code = if final_start_line > 0 && final_end_line <= lines.len() {
                        lines[final_start_line - 1..final_end_line].join("\n")
                    } else {
                        String::new()
                    };
                    *code_structure_duration.lock().unwrap() +=
                        block_start.elapsed().saturating_sub(filtering_elapsed);

                    // Start measuring term matching time
                    let term_matching_start = Instant::now();

                    let row_match = literal_term.is_some_and(|index| {
                        matched_term_indices.contains(&index)
                            && !params.filename_matched_queries.contains(&index)
                    });
                    let mut block_terms = if row_match {
                        Vec::new()
                    } else {
                        let cache_key = compute_content_hash(&full_code, &file_id);
                        let mut cache = TOKENIZATION_CACHE.lock().unwrap();
                        if let Some(cached_terms) = cache.get(&cache_key) {
                            if debug_mode {
                                eprintln!("DEBUG: PHASE 3B - Using cached tokenization for block");
                            }
                            cached_terms.clone()
                        } else {
                            drop(cache); // Release lock before tokenization
                            let mut terms = ranking::preprocess_text(&full_code);
                            terms.extend(
                                filename_terms
                                    .get_or_init(|| {
                                        ranking::tokenize(
                                            &params
                                                .path
                                                .file_name()
                                                .unwrap_or_default()
                                                .to_string_lossy(),
                                        )
                                    })
                                    .iter()
                                    .cloned(),
                            );
                            let mut cache = TOKENIZATION_CACHE.lock().unwrap();
                            cache.put(cache_key, terms.clone());
                            if debug_mode {
                                eprintln!("DEBUG: PHASE 3B - Cached new tokenization for block");
                            }
                            terms
                        }
                    };

                    // Only restore literals verified by the scanner, and only on
                    // this copy. Mixed queries verify their own literal operands
                    // during ranking so stems cannot masquerade as literal hits.
                    if exact_terms && !row_match {
                        for (term, index) in &params.query_plan.term_indices {
                            if matched_term_indices.contains(index) && !block_terms.contains(term) {
                                block_terms.push(term.clone());
                            }
                        }
                    }

                    // End term matching time measurement
                    let term_matching_block_duration = term_matching_start.elapsed();
                    {
                        let mut duration = term_matching_duration.lock().unwrap();
                        *duration += term_matching_block_duration;
                    }

                    // Start measuring result building time
                    let result_building_start = Instant::now();

                    // Start measuring term matching time
                    let direct_matches_start = Instant::now();

                    // PHASE 3B OPTIMIZATION: Convert block_terms to HashSet for O(1) lookups
                    let block_terms_set: HashSet<&String> = block_terms.iter().collect();
                    // OPTIMIZED: Instead of checking every block term against query terms (O(n*m)),
                    // iterate through query terms and check if they exist in block terms (O(m*1))
                    // This is much more efficient when there are many block terms but fewer query terms
                    let direct_matches: HashSet<&String> = unique_query_terms
                        .iter()
                        .filter(|query_term| block_terms_set.contains(query_term))
                        .collect();

                    let direct_matches_duration = direct_matches_start.elapsed();
                    {
                        let mut duration = term_matching_duration.lock().unwrap();
                        *duration += direct_matches_duration;
                    }

                    // Start measuring compound word processing time
                    let compound_start = Instant::now();

                    let mut compound_matches = HashSet::new();
                    // PHASE 3B OPTIMIZATION: Use cached vocabulary and pre-computed splits
                    QUERY_TERMS_CACHE.with(|cache| {
                        if row_match {
                            return;
                        }
                        let mut cache_ref = cache.borrow_mut();
                        for qterm in &unique_query_terms {
                            if block_terms_set.contains(qterm) {
                                continue;
                            }
                            // Check cache first
                            let parts = if let Some(cached_parts) = cache_ref.get(qterm) {
                                cached_parts.clone()
                            } else {
                                let parts = tokenization::split_compound_word_for_filtering(qterm);
                                cache_ref.insert(qterm.clone(), parts.clone());
                                parts
                            };
                            if parts.len() > 1
                                && parts.iter().all(|part| block_terms_set.contains(&part))
                            {
                                compound_matches.insert(qterm);
                            }
                        }
                    });

                    let compound_duration = compound_start.elapsed();
                    {
                        let mut duration = compound_processing_duration.lock().unwrap();
                        *duration += compound_duration;
                    }

                    let block_unique_terms = direct_matches.len() + compound_matches.len();
                    let block_total_matches = direct_matches.len() + compound_matches.len();

                    // Collect matched keywords
                    // PHASE 4 OPTIMIZATION: Pre-allocate with estimated size
                    let mut matched_keywords =
                        Vec::with_capacity(params.query_plan.term_indices.len());

                    // Add direct matches
                    matched_keywords.extend(direct_matches.iter().map(|s| (*s).clone()));

                    // Add compound matches
                    matched_keywords.extend(compound_matches.iter().map(|s| (*s).clone()));

                    // Start measuring line matching time
                    let line_matching_start = Instant::now();

                    let matched_lines = match_index.relative_lines(span);

                    let line_matching_duration_value = line_matching_start.elapsed();
                    {
                        let mut duration = line_matching_duration.lock().unwrap();
                        *duration += line_matching_duration_value;
                    }

                    // Add the corresponding terms from the query plan
                    for (term, &idx) in &params.query_plan.term_indices {
                        if matched_term_indices.contains(&idx)
                            && !params.query_plan.excluded_terms.contains(term)
                        {
                            matched_keywords.push(term.clone());
                        }
                    }

                    // Remove duplicates
                    matched_keywords.sort();
                    matched_keywords.dedup();

                    // Start measuring result creation time
                    let result_creation_start = Instant::now();

                    // For now, we'll leave LSP info as None during initial processing
                    // LSP info will be added in a post-processing step if enabled
                    let result = SearchResult {
                        file: params.path.to_string_lossy().to_string(),
                        lines: (final_start_line, final_end_line),
                        node_type: if is_nested_struct {
                            block
                                .parent_node_type
                                .clone()
                                .unwrap_or_else(|| block.node_type.clone())
                        } else {
                            block.node_type.clone()
                        },
                        code: full_code,
                        // Derive the symbol signature from the AST block's byte
                        // range (None for blocks/languages without signatures)
                        symbol_signature: extract_symbol_signature(
                            true,
                            signature_tree.as_ref(),
                            extension,
                            content.as_bytes(),
                            block.start_byte,
                            block.end_byte,
                            debug_mode,
                        ),
                        matched_by_filename: None,
                        rank: None,
                        score: None,
                        tfidf_score: None,
                        bm25_score: None,
                        tfidf_rank: None,
                        bm25_rank: None,
                        new_score: None,
                        hybrid2_rank: None,
                        combined_score_rank: None,
                        file_unique_terms: (!row_match).then_some(block_unique_terms),
                        file_total_matches: (!row_match).then_some(block_total_matches),
                        file_match_rank: None,
                        block_unique_terms: (!row_match).then_some(block_unique_terms),
                        block_total_matches: (!row_match).then_some(block_total_matches),
                        parent_file_id: Some(file_id.clone()),
                        block_id: Some(block_idx),
                        matched_keywords: if matched_keywords.is_empty() {
                            None
                        } else {
                            Some(matched_keywords)
                        },
                        matched_lines,
                        tokenized_content: (!row_match).then_some(block_terms),
                        lsp_info: None,
                        context_role: None,
                        owner_resolution: None,
                        deferred_reads: Default::default(),
                        call_site: None,
                        parent_context: None,
                    };

                    let result_creation_duration_value = result_creation_start.elapsed();
                    {
                        let mut duration = result_creation_duration.lock().unwrap();
                        *duration += result_creation_duration_value;
                    }

                    // Start measuring synchronization time
                    let sync_start = Instant::now();

                    // Add result to shared results
                    {
                        let mut results = shared_results.lock().unwrap();
                        results.push(result);
                    }

                    let sync_duration = sync_start.elapsed();
                    {
                        let mut duration = synchronization_duration.lock().unwrap();
                        *duration += sync_duration;
                    }

                    // End result building time measurement
                    let result_building_block_duration = result_building_start.elapsed();
                    {
                        let mut duration = result_building_duration.lock().unwrap();
                        *duration += result_building_block_duration;
                    }
                }
            });

        // Extract results from shared resources
        results = Arc::try_unwrap(shared_results)
            .unwrap_or_else(|_| panic!("Failed to unwrap Arc"))
            .into_inner()
            .unwrap();

        covered_lines = Arc::try_unwrap(shared_covered_lines)
            .unwrap_or_else(|_| panic!("Failed to unwrap Arc"))
            .into_inner()
            .unwrap();

        // Extract durations from Arc<Mutex<>>
        let code_structure_duration_value = Arc::try_unwrap(code_structure_duration)
            .unwrap_or_else(|_| panic!("Failed to unwrap Arc"))
            .into_inner()
            .unwrap();

        let filtering_duration_value = Arc::try_unwrap(filtering_duration)
            .unwrap_or_else(|_| panic!("Failed to unwrap Arc"))
            .into_inner()
            .unwrap();

        let result_building_duration_value = Arc::try_unwrap(result_building_duration)
            .unwrap_or_else(|_| panic!("Failed to unwrap Arc"))
            .into_inner()
            .unwrap();

        // Extract detailed result building timings
        let term_matching_duration_value = Arc::try_unwrap(term_matching_duration)
            .unwrap_or_else(|_| panic!("Failed to unwrap Arc"))
            .into_inner()
            .unwrap();

        let compound_processing_duration_value = Arc::try_unwrap(compound_processing_duration)
            .unwrap_or_else(|_| panic!("Failed to unwrap Arc"))
            .into_inner()
            .unwrap();

        let line_matching_duration_value = Arc::try_unwrap(line_matching_duration)
            .unwrap_or_else(|_| panic!("Failed to unwrap Arc"))
            .into_inner()
            .unwrap();

        let result_creation_duration_value = Arc::try_unwrap(result_creation_duration)
            .unwrap_or_else(|_| panic!("Failed to unwrap Arc"))
            .into_inner()
            .unwrap();

        let synchronization_duration_value = Arc::try_unwrap(synchronization_duration)
            .unwrap_or_else(|_| panic!("Failed to unwrap Arc"))
            .into_inner()
            .unwrap();

        // Store the sub-step timings
        let block_extraction_duration = block_extraction_start.elapsed();
        timings.block_extraction = Some(block_extraction_duration);
        timings.block_extraction_code_structure = Some(code_structure_duration_value);
        timings.block_extraction_filtering = Some(filtering_duration_value);
        timings.block_extraction_result_building = Some(result_building_duration_value);

        // Store detailed result building timings
        timings.result_building_term_matching = Some(term_matching_duration_value);
        timings.result_building_compound_processing = Some(compound_processing_duration_value);
        timings.result_building_line_matching = Some(line_matching_duration_value);
        timings.result_building_result_creation = Some(result_creation_duration_value);
        timings.result_building_synchronization = Some(synchronization_duration_value);

        if debug_mode {
            eprintln!("DEBUG:   Block extraction time: {block_extraction_duration:?}");
            eprintln!("DEBUG:     - Code structure finding: {code_structure_duration_value:?}");
            eprintln!("DEBUG:     - Filtering: {filtering_duration_value:?}");
            eprintln!("DEBUG:     - Result building: {result_building_duration_value:?}");
        }
    }

    // Collect all uncovered lines first without processing them
    // PHASE 4 OPTIMIZATION: Pre-allocate uncovered lines vector
    let mut uncovered_lines = Vec::with_capacity(params.line_numbers.len());
    for &line_num in params.line_numbers {
        if !covered_lines.contains(&line_num) {
            if debug_mode {
                eprintln!("DEBUG: Line {line_num} not covered, will use fallback context");
            }
            uncovered_lines.push(line_num);
        }
    }

    // Start measuring uncovered lines processing time
    let uncovered_lines_start = Instant::now();

    // BATCH OPTIMIZATION: Process uncovered lines in batches to improve performance by 8-12 seconds
    // Instead of processing each uncovered line individually, we batch them by file and process
    // multiple lines together. This eliminates parser creation overhead and reduces repeated work.
    if !uncovered_lines.is_empty() {
        let mut batch_ctx = BatchProcessingContext {
            match_index: &match_index,
            uncovered_lines: &uncovered_lines,
            covered_lines: &mut covered_lines,
            lines: &lines,
            params,
            extension,
            unique_query_terms: &unique_query_terms,
            results: &mut results,
            timings: &mut timings,
            debug_mode,
        };
        process_uncovered_lines_batch(&mut batch_ctx);
    }

    // End uncovered lines processing time measurement
    let uncovered_lines_duration = uncovered_lines_start.elapsed();
    timings.result_building_uncovered_lines = Some(uncovered_lines_duration);

    if debug_mode {
        eprintln!("DEBUG: File processing timings:");
        if let Some(duration) = timings.file_io {
            eprintln!("DEBUG:   File I/O: {duration:?}");
        }
        if let Some(duration) = timings.ast_parsing {
            eprintln!("DEBUG:   AST parsing: {duration:?}");
            if let Some(d) = timings.ast_parsing_language_init {
                eprintln!("DEBUG:     - Language init: {d:?}");
            }
            if let Some(d) = timings.ast_parsing_parser_init {
                eprintln!("DEBUG:     - Parser init: {d:?}");
            }
            if let Some(d) = timings.ast_parsing_tree_parsing {
                eprintln!("DEBUG:     - Tree parsing: {d:?}");
            }
            if let Some(d) = timings.ast_parsing_line_map_building {
                eprintln!("DEBUG:     - Line map building: {d:?}");
            }
        }
        if let Some(duration) = timings.block_extraction {
            eprintln!("DEBUG:   Block extraction: {duration:?}");
            if let Some(d) = timings.block_extraction_code_structure {
                eprintln!("DEBUG:     - Code structure finding: {d:?}");
            }
            if let Some(d) = timings.block_extraction_filtering {
                eprintln!("DEBUG:     - Filtering: {d:?}");
            }
            if let Some(d) = timings.block_extraction_result_building {
                eprintln!("DEBUG:     - Result building: {d:?}");
            }
        }
    }

    if debug_mode {
        eprintln!("DEBUG: Detailed result building timings:");
        if let Some(duration) = timings.result_building_term_matching {
            eprintln!("DEBUG:   Term matching: {duration:?}");
        }
        if let Some(duration) = timings.result_building_compound_processing {
            eprintln!("DEBUG:   Compound word processing: {duration:?}");
        }
        if let Some(duration) = timings.result_building_line_matching {
            eprintln!("DEBUG:   Line range matching: {duration:?}");
        }
        if let Some(duration) = timings.result_building_result_creation {
            eprintln!("DEBUG:   Result creation: {duration:?}");
        }
        if let Some(duration) = timings.result_building_synchronization {
            eprintln!("DEBUG:   Synchronization: {duration:?}");
        }
        if let Some(duration) = timings.result_building_uncovered_lines {
            eprintln!("DEBUG:   Uncovered lines processing: {duration:?}");
        }
    }

    Ok((results, timings))
}

/// Helper function to extract symbol signature from a code block using the AST tree
/// Returns the symbol signature if symbols mode is enabled and extraction succeeds
fn extract_symbol_signature(
    symbols_enabled: bool,
    tree: Option<&tree_sitter::Tree>,
    extension: &str,
    source: &[u8],
    start_byte: usize,
    end_byte: usize,
    debug_mode: bool,
) -> Option<String> {
    if !symbols_enabled {
        return None;
    }

    let tree = tree?;
    let language_impl = crate::language::factory::get_language_impl(extension)?;

    if debug_mode {
        eprintln!("DEBUG: Extracting symbol signature for byte range {start_byte}-{end_byte}");
    }

    // Find the node at the given byte range
    let root_node = tree.root_node();
    find_node_and_extract_signature(
        &root_node,
        start_byte,
        end_byte,
        source,
        &*language_impl,
        debug_mode,
    )
}

/// Helper function to extract symbol signature from code content directly
/// This is used for fallback contexts where we don't have precise byte ranges
#[allow(dead_code)]
fn extract_symbol_signature_from_content(
    extension: &str,
    content: &str,
    debug_mode: bool,
) -> Option<String> {
    let language_impl = crate::language::factory::get_language_impl(extension)?;

    if debug_mode {
        eprintln!("DEBUG: Extracting symbol signature from content snippet");
    }

    // Try to parse the content as a standalone snippet
    if let Ok(mut parser) = crate::language::get_pooled_parser(extension) {
        if let Some(tree) = parser.parse(content, None) {
            let root_node = tree.root_node();

            // Look for the most significant node in the content
            let signature = find_best_symbol_signature(
                &root_node,
                content.as_bytes(),
                &*language_impl,
                debug_mode,
            );

            // Return parser to pool
            crate::language::return_pooled_parser(extension, parser);

            signature
        } else {
            if debug_mode {
                eprintln!("DEBUG: Failed to parse content for symbol signature");
            }
            None
        }
    } else {
        if debug_mode {
            eprintln!("DEBUG: Failed to get parser for symbol signature extraction");
        }
        None
    }
}

/// Find the best symbol signature from a parsed tree by looking for significant nodes
#[allow(dead_code)]
fn find_best_symbol_signature(
    node: &tree_sitter::Node,
    source: &[u8],
    language_impl: &dyn crate::language::language_trait::LanguageImpl,
    debug_mode: bool,
) -> Option<String> {
    // Try current node first
    if let Some(signature) = language_impl.get_symbol_signature(node, source) {
        if debug_mode {
            eprintln!(
                "DEBUG: Found symbol signature for node type '{}': {}",
                node.kind(),
                signature
            );
        }
        return Some(signature);
    }

    // If no signature for current node, try children
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if let Some(signature) =
            find_best_symbol_signature(&child, source, language_impl, debug_mode)
        {
            return Some(signature);
        }
    }

    None
}

/// Helper function to find the most appropriate node within a byte range and extract its signature
/// This avoids lifetime issues by directly extracting the signature instead of returning nodes
fn find_node_and_extract_signature(
    node: &tree_sitter::Node,
    start_byte: usize,
    end_byte: usize,
    source: &[u8],
    language_impl: &dyn crate::language::language_trait::LanguageImpl,
    debug_mode: bool,
) -> Option<String> {
    // First, find the smallest node that completely contains the target range
    let containing_node = find_smallest_containing_node(node, start_byte, end_byte)?;

    // Then, traverse upward from that node to find a parent with symbol signature
    find_symbol_signature_upward(&containing_node, source, language_impl, debug_mode)
}

/// Find the smallest node that completely contains the given byte range
fn find_smallest_containing_node<'a>(
    node: &tree_sitter::Node<'a>,
    start_byte: usize,
    end_byte: usize,
) -> Option<tree_sitter::Node<'a>> {
    // Check if current node contains the range
    if node.start_byte() <= start_byte && node.end_byte() >= end_byte {
        // Look for a smaller child node that also contains the range
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if let Some(smaller_node) = find_smallest_containing_node(&child, start_byte, end_byte)
            {
                return Some(smaller_node);
            }
        }
        // No smaller child found, this node is the smallest container
        Some(*node)
    } else {
        None
    }
}

/// Traverse upward from a node to find the first parent (or self) with a symbol signature
fn find_symbol_signature_upward(
    node: &tree_sitter::Node,
    source: &[u8],
    language_impl: &dyn crate::language::language_trait::LanguageImpl,
    debug_mode: bool,
) -> Option<String> {
    let mut current_node = Some(*node);

    while let Some(node) = current_node {
        if debug_mode {
            eprintln!(
                "DEBUG: Checking node of type '{}' for symbol signature (range {}-{})",
                node.kind(),
                node.start_byte(),
                node.end_byte()
            );
        }

        // Skip source_file nodes unless we're at the root
        if node.kind() != "source_file" {
            if let Some(signature) = language_impl.get_symbol_signature(&node, source) {
                if debug_mode {
                    eprintln!(
                        "DEBUG: Found symbol signature for node type '{}': {}",
                        node.kind(),
                        signature
                    );
                }
                return Some(signature);
            } else if debug_mode {
                eprintln!(
                    "DEBUG: No symbol signature available for node type '{}'",
                    node.kind()
                );
            }
        }

        // Move to parent
        current_node = node.parent();
    }

    if debug_mode {
        eprintln!("DEBUG: No symbol signature found in any parent node");
    }
    None
}

/// Returns true when `keyword` occurs in `line` as a standalone word:
/// followed by whitespace or end-of-line, and preceded by the start of the
/// line or a character that cannot be part of an identifier or dotted path.
/// This prevents dotted names such as `org.gnome.desktop.interface` from
/// being mistaken for a class/interface declaration.
fn contains_standalone_keyword(line: &str, keyword: &str) -> bool {
    let bytes = line.as_bytes();
    let kw_len = keyword.len();
    let mut offset = 0;

    while let Some(pos) = line[offset..].find(keyword) {
        let idx = offset + pos;
        let after_ok = idx + kw_len == bytes.len() || bytes[idx + kw_len].is_ascii_whitespace();
        let before_ok = idx == 0 || {
            let c = bytes[idx - 1] as char;
            !(c.is_alphanumeric() || c == '_' || c == '.' || c == '$' || c == '-')
        };
        if before_ok && after_ok {
            return true;
        }
        offset = idx + kw_len;
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexed_hits_match_full_scan_across_overlapping_and_empty_spans() {
        let matches = HashMap::from([
            (8, (2..=21).collect::<HashSet<_>>()),
            (5, HashSet::from([1, 7, 14, 21, 23])),
            (0, HashSet::from([3, 6, 7, 14])),
            (3, HashSet::new()),
        ]);
        let index = LineMatchIndex::new(&matches);
        for start in 1..=24 {
            for end in 1..=24 {
                let mut terms = HashSet::new();
                let mut offsets = std::collections::BTreeSet::new();
                for (&term, hits) in &matches {
                    for &line in hits {
                        if (start..=end).contains(&line) {
                            terms.insert(term);
                            offsets.insert(line - start);
                        }
                    }
                }
                assert_eq!(index.terms_in((start, end)), terms);
                assert_eq!(
                    index.relative_lines((start, end)),
                    (!offsets.is_empty()).then(|| offsets.into_iter().collect())
                );
            }
        }
    }

    #[test]
    fn required_path_terms_do_not_create_source_rows() {
        let plan = crate::search::query::create_query_plan("+cat +dog", false).unwrap();
        let path_terms = HashSet::from([plan.term_indices["cat"]]);
        let hits = HashMap::from([(plan.term_indices["dog"], HashSet::from([5]))]);
        let index = LineMatchIndex::new(&hits);
        assert!(index
            .accepted_terms((1, 4), &plan, &path_terms, false)
            .is_none());
        assert!(index
            .accepted_terms((2, 6), &plan, &path_terms, false)
            .is_some());
        assert_eq!(index.relative_lines((2, 6)), Some(vec![3]));
        assert!(index
            .accepted_terms((2, 6), &plan, &HashSet::new(), false)
            .is_none());
    }

    #[test]
    fn rejected_ast_blocks_stay_covered_and_do_not_merge_into_a_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("animals.rs");
        fs::write(
            &path,
            "fn cat() {}\nfn dog() {}\nfn pair() { cat(); dog(); }\n",
        )
        .unwrap();
        let plan = crate::search::query::create_query_plan("cat AND dog", false).unwrap();
        let hits = HashMap::from([
            (plan.term_indices["cat"], HashSet::from([1, 3])),
            (plan.term_indices["dog"], HashSet::from([2, 3])),
        ]);
        let (results, _) = process_file_with_results(&FileProcessingParams {
            path: &path,
            line_numbers: &HashSet::from([1, 2, 3]),
            allow_tests: true,
            term_matches: &hits,
            num_queries: 1,
            filename_matched_queries: HashSet::new(),
            queries_terms: &[],
            preprocessed_queries: Some(&[vec!["cat".into(), "dog".into()]]),
            query_plan: &plan,
            no_merge: false,
            lsp: false,
        })
        .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].lines, (3, 3));
        assert_eq!(results[0].matched_lines, Some(vec![0]));
        assert_eq!(
            results[0].tokenized_content,
            Some(ranking::preprocess_text_with_filename(
                &results[0].code,
                &path.file_name().unwrap().to_string_lossy()
            ))
        );
    }

    #[test]
    fn test_contains_standalone_keyword() {
        assert!(contains_standalone_keyword("class Foo {", "class"));
        assert!(contains_standalone_keyword("public class Foo {", "class"));
        assert!(contains_standalone_keyword(
            "export default interface Bar {",
            "interface"
        ));
        assert!(contains_standalone_keyword("interface", "interface"));

        // Glued to identifiers or dotted paths must not match
        assert!(!contains_standalone_keyword(
            "gsettings set org.gnome.desktop.interface clock-show-weekday true",
            "interface"
        ));
        assert!(!contains_standalone_keyword("myclass = 1", "class"));
        assert!(!contains_standalone_keyword(
            "$HOME/.config/classes.list",
            "class"
        ));
    }

    #[test]
    fn test_fallback_node_type_dotted_interface_name_is_not_class() {
        // Bash one-liner containing a dotted `org.gnome.desktop.interface`
        // path must not be classified as a "class" block now that Bash has a
        // real AST implementation.
        let line = r#"gsettings set org.gnome.desktop.interface gtk-enable-primary-paste true"#;
        assert_eq!(
            determine_fallback_node_type(line, Some("sh")),
            "code",
            "gsettings one-liner should not be classified as class"
        );
        assert_eq!(determine_fallback_node_type(line, Some("bash")), "code");

        // Real declarations in supported languages keep working
        assert_eq!(
            determine_fallback_node_type("public class Widget {", Some("java")),
            "class"
        );
        assert_eq!(
            determine_fallback_node_type("export interface Config {", Some("ts")),
            "class"
        );

        // Unsupported languages keep the legacy substring behavior
        assert_eq!(
            determine_fallback_node_type("something interface thing", Some("xyz")),
            "class"
        );
    }
}
