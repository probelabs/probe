mod caller_scope;
pub(super) mod oversized;
mod pair_fallback;
mod scope;
pub(super) mod standalone;
pub use scope::empty_scope_hint;

use super::definitions::trace;

use anyhow::Result;
use probe_code::file_guard;
use probe_code::search::file_list_cache;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
// No need for term_exceptions import

use probe_code::models::{LimitedSearchResults, SearchResult};

/// Balance uneven parse costs within a ranked batch. An expensive file can
/// hold up a whole chunk, so start likely long jobs early and let each worker
/// claim another file when ready. The last matching line is already available
/// from ranking, and avoids a second filesystem walk or metadata requests.
fn prepare_batch<T: Sync, R: Send>(
    files: &[T],
    width: usize,
    estimate: impl Fn(&T) -> usize,
    process: impl Fn(&T) -> R + Sync,
) -> impl Iterator<Item = R> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut results = Vec::new();
    if width > 1 && files.len() > 1 {
        let mut order: Vec<_> = (0..files.len()).collect();
        if files.len() > width {
            order.sort_by_key(|&i| std::cmp::Reverse(estimate(&files[i])));
        }
        // This counter grants a unique slot. Rayon joins workers before
        // results are consumed, so no cross-worker publication is needed.
        let next = AtomicUsize::new(0);
        results = (0..width.min(files.len()))
            .into_par_iter()
            .flat_map_iter(|_| {
                std::iter::from_fn(|| {
                    let &i = order.get(next.fetch_add(1, Ordering::Relaxed))?;
                    Some((i, process(&files[i])))
                })
            })
            .collect();
        results.sort_unstable_by_key(|&(index, _)| index);
    }
    results.into_iter().map(|(_, result)| result)
}

/// Configuration for search with structured patterns
#[derive(Debug, Clone)]
pub struct SearchConfig<'a> {
    pub custom_ignores: &'a [String],
    pub allow_tests: bool,
    pub language: Option<&'a str>,
    pub no_gitignore: bool,
}
use probe_code::path_resolver::resolve_path;
use probe_code::search::{
    cache,
    early_ranker,
    // file_list_cache, // Add the new file_list_cache module (unused)
    file_processing::{process_with_calls, FileProcessingParams},
    filters::SearchFilters,
    query::{create_structured_patterns, QueryPlan},
    result_ranking::rank_candidates,
    search_limiter::apply_limits,
    search_options::SearchOptions,
    simd_pattern_matching::{SimdPatternConfig, SimdPatternMatcher},
    timeout,
};

/// Struct to hold timing information for different stages of the search process
pub struct SearchTimings {
    pub query_preprocessing: Option<Duration>,
    pub pattern_generation: Option<Duration>,
    pub file_searching: Option<Duration>,
    pub filename_matching: Option<Duration>,
    pub early_filtering: Option<Duration>,
    pub early_caching: Option<Duration>,
    pub early_ranking: Option<Duration>,
    pub result_processing: Option<Duration>,
    // Granular result processing timings
    pub result_processing_file_io: Option<Duration>,
    pub result_processing_line_collection: Option<Duration>,
    pub result_processing_ast_parsing: Option<Duration>,
    pub result_processing_block_extraction: Option<Duration>,
    pub result_processing_result_building: Option<Duration>,

    // Granular AST parsing sub-step timings
    pub result_processing_ast_parsing_language_init: Option<Duration>,
    pub result_processing_ast_parsing_parser_init: Option<Duration>,
    pub result_processing_ast_parsing_tree_parsing: Option<Duration>,
    pub result_processing_ast_parsing_line_map_building: Option<Duration>,

    // Granular block extraction sub-step timings
    pub result_processing_block_extraction_code_structure: Option<Duration>,
    pub result_processing_block_extraction_filtering: Option<Duration>,
    pub result_processing_block_extraction_result_building: Option<Duration>,

    // Detailed result building timings
    pub result_processing_term_matching: Option<Duration>,
    pub result_processing_compound_processing: Option<Duration>,
    pub result_processing_line_matching: Option<Duration>,
    pub result_processing_result_creation: Option<Duration>,
    pub result_processing_synchronization: Option<Duration>,
    pub result_processing_uncovered_lines: Option<Duration>,

    pub result_ranking: Option<Duration>,
    pub limit_application: Option<Duration>,
    pub block_merging: Option<Duration>,
    pub final_caching: Option<Duration>,
    pub total_search_time: Option<Duration>,
}

/// Helper function to format duration in a human-readable way
pub fn format_duration(duration: Duration) -> String {
    if duration.as_millis() < 1000 {
        let millis = duration.as_millis();
        format!("{millis}ms")
    } else {
        let secs = duration.as_secs_f64();
        format!("{secs:.2}s")
    }
}

/// Helper function to print timing information in debug mode
pub fn print_timings(timings: &SearchTimings) {
    let debug_mode = std::env::var("DEBUG").unwrap_or_default() == "1";
    if !debug_mode {
        return;
    }

    eprintln!("\n=== SEARCH TIMING INFORMATION ===");

    if let Some(duration) = timings.query_preprocessing {
        eprintln!("Query preprocessing:   {}", format_duration(duration));
    }

    if let Some(duration) = timings.pattern_generation {
        eprintln!("Pattern generation:    {}", format_duration(duration));
    }

    if let Some(duration) = timings.file_searching {
        eprintln!("File searching:        {}", format_duration(duration));
    }

    if let Some(duration) = timings.filename_matching {
        eprintln!("Filename matching:     {}", format_duration(duration));
    }

    if let Some(duration) = timings.early_filtering {
        eprintln!("Early AST filtering:   {}", format_duration(duration));
    }

    if let Some(duration) = timings.early_caching {
        eprintln!("Early caching:         {}", format_duration(duration));
    }

    if let Some(duration) = timings.early_ranking {
        eprintln!("Early ranking:         {}", format_duration(duration));
    }

    if let Some(duration) = timings.result_processing {
        eprintln!("Result processing:     {}", format_duration(duration));

        // Print granular result processing timings if available
        if let Some(duration) = timings.result_processing_file_io {
            eprintln!("  - File I/O:           {}", format_duration(duration));
        }

        if let Some(duration) = timings.result_processing_line_collection {
            eprintln!("  - Line collection:    {}", format_duration(duration));
        }

        if let Some(duration) = timings.result_processing_ast_parsing {
            eprintln!("  - AST parsing:        {}", format_duration(duration));

            // Print granular AST parsing sub-step timings
            if let Some(d) = timings.result_processing_ast_parsing_language_init {
                eprintln!("    - Language init:     {}", format_duration(d));
            }
            if let Some(d) = timings.result_processing_ast_parsing_parser_init {
                eprintln!("    - Parser init:       {}", format_duration(d));
            }
            if let Some(d) = timings.result_processing_ast_parsing_tree_parsing {
                eprintln!("    - Tree parsing:      {}", format_duration(d));
            }
            if let Some(d) = timings.result_processing_ast_parsing_line_map_building {
                eprintln!("    - Line map building: {}", format_duration(d));
            }
        }

        if let Some(duration) = timings.result_processing_block_extraction {
            eprintln!("  - Block extraction:   {}", format_duration(duration));

            // Print granular block extraction sub-step timings
            if let Some(d) = timings.result_processing_block_extraction_code_structure {
                eprintln!("    - Code structure:    {}", format_duration(d));
            }
            if let Some(d) = timings.result_processing_block_extraction_filtering {
                eprintln!("    - Filtering:         {}", format_duration(d));
            }
            if let Some(d) = timings.result_processing_block_extraction_result_building {
                eprintln!("    - Result building:   {}", format_duration(d));
            }
        }

        if let Some(duration) = timings.result_processing_result_building {
            eprintln!("  - Result building:    {}", format_duration(duration));

            // Print detailed result building timings if available
            if let Some(d) = timings.result_processing_term_matching {
                eprintln!("    - Term matching:      {}", format_duration(d));
            }
            if let Some(d) = timings.result_processing_compound_processing {
                eprintln!("    - Compound processing: {}", format_duration(d));
            }
            if let Some(d) = timings.result_processing_line_matching {
                eprintln!("    - Line matching:      {}", format_duration(d));
            }
            if let Some(d) = timings.result_processing_result_creation {
                eprintln!("    - Result creation:    {}", format_duration(d));
            }
            if let Some(d) = timings.result_processing_synchronization {
                eprintln!("    - Synchronization:    {}", format_duration(d));
            }
            if let Some(d) = timings.result_processing_uncovered_lines {
                eprintln!("    - Uncovered lines:    {}", format_duration(d));
            }
        }
    }

    if let Some(duration) = timings.result_ranking {
        eprintln!("Result ranking:        {}", format_duration(duration));
    }

    if let Some(duration) = timings.limit_application {
        eprintln!("Limit application:     {}", format_duration(duration));
    }

    if let Some(duration) = timings.block_merging {
        eprintln!("Block merging:         {}", format_duration(duration));
    }

    if let Some(duration) = timings.final_caching {
        eprintln!("Final caching:         {}", format_duration(duration));
    }

    if let Some(duration) = timings.total_search_time {
        eprintln!("Total search time:     {}", format_duration(duration));
    }

    eprintln!("===================================\n");
}

// Removed evaluate_ignoring_negatives helper function in favor of direct usage

/// Resolve once at the CLI boundary so machine-readable formats can include
/// the same ID used for caching. Library callers can also supply a resolved ID.
pub fn resolve_session_id(session: Option<&str>) -> Option<String> {
    session
        .filter(|s| !s.is_empty() && *s != "new")
        .map(str::to_owned)
        .or_else(|| {
            std::env::var("PROBE_SESSION_ID")
                .ok()
                .filter(|s| !s.is_empty() && s != "new")
        })
        .or_else(|| {
            session?;
            cache::generate_session_id()
                .map(|(id, _)| id.to_owned())
                .map_err(|err| eprintln!("Error generating session ID: {err}"))
                .ok()
        })
}

/// Library callers receive the selected source blocks directly.
pub fn perform_probe(options: &SearchOptions) -> Result<LimitedSearchResults> {
    run_search(options, &[], false, &mut SearchNotes::default()).map(|(results, _)| results)
}

/// For CLI outlines, session reads still occur here, but the caller must
/// commit the rendered page after expansion and final budget enforcement.
pub fn perform_probe_for_outline(options: &SearchOptions) -> Result<LimitedSearchResults> {
    let mut notes = SearchNotes::default();
    let (mut results, _) = run_search(options, &[], true, &mut notes)?;
    notes.finish_choices(&mut results, None, options);
    Ok(results)
}

#[derive(Default)]
pub(super) struct SearchNotes {
    pub(super) call_snapshots: HashMap<PathBuf, u64>,
    pub(super) call_owners: super::search_output::usage::owners::Files,
    pub(super) shown_declarations: cache::ShownRanges,
    pub(super) printed: cache::Printed,
    pub(super) disjoint: super::block_merging::DisjointBlocks,
    pub(super) member_lookup: bool,
    pub(super) pending_support: Option<u64>,
    pub(super) use_cues: bool,
    pub(super) instance: Option<String>,
    pub(super) preferred_methods: Vec<SearchResult>,
    pub(super) member_choices: Vec<SearchResult>,
    oversized_literals: bool,
    literal_outline: bool,
    pub(super) site_outline: bool,
    type_uses: bool,
    pub(super) scoped_name: Option<String>,
    scoped_page: bool,
    more_exact: bool,
    quoted_outline: bool,
    literal_tail: Vec<SearchResult>,
    pub(super) quoted_tail: Option<std::sync::Arc<Vec<SearchResult>>>,
    empty_scope: Option<&'static str>,
    invalid_query: bool,
    standalone_name: bool,
    macro_rows: usize,
    pub(super) ranked: Vec<String>,
    pub(super) usage: Option<super::definitions::CallerRequest>,
    pub(super) unresolved: Vec<String>,
    pub(super) possible_callers: bool,
    text_outline: bool,
    cli_only: bool,
    require_all_roots: bool,
    direct_summary: Option<String>,
    pub(super) direct_preview: Option<super::related::direct_callers::page::preview::Preview>,
    pub(super) direct_lines: HashMap<String, String>,
}

impl SearchNotes {
    // A literal block can exceed the raw limit yet fit as a compact
    // outline. Decide which declarations are missing only after admission.
    fn finish_choices(
        &mut self,
        results: &mut LimitedSearchResults,
        admitted: Option<&[SearchResult]>,
        options: &SearchOptions<'_>,
    ) {
        let choices = std::mem::take(&mut self.member_choices);
        if choices.is_empty() {
            return;
        }
        let shown = admitted.unwrap_or(&results.results);
        if shown.is_empty() {
            let mut page = super::search_limiter::limit_ranked(
                choices,
                options.max_results,
                options.max_bytes,
                options.max_tokens,
                super::search_limiter::Deferred::Symbol,
            );
            self.oversized_literals = !results.skipped_files.is_empty();
            page.skipped_files = std::mem::take(&mut results.skipped_files);
            *results = page;
            return;
        }
        // An external definition may already be visible while its inline
        // sibling isn't. Only append fully disjoint bodies.
        let (covered, separate): (Vec<_>, Vec<_>) = choices.into_iter().partition(|c| {
            shown
                .iter()
                .any(|h| h.file == c.file && h.lines.0 <= c.lines.0 && c.lines.1 <= h.lines.1)
        });
        if options
            .max_results
            .is_none_or(|n| n >= shown.len() + separate.len())
            && !shown.iter().any(|h| {
                separate
                    .iter()
                    .any(|c| c.file == h.file && h.lines.0 <= c.lines.1 && c.lines.0 <= h.lines.1)
            })
        {
            self.member_choices = separate;
        }
        self.preferred_methods = covered;
    }
}

/// Keep optional read suggestions tied to the same query and scope. These
/// paths do not participate in ranking, pagination or the session receipt.
pub struct SearchPage<'a> {
    pub results: LimitedSearchResults,
    pub(crate) options: &'a SearchOptions<'a>,
    pub(crate) format: &'a str,
    pub(super) notes: SearchNotes,
    pub(super) roots: Vec<PathBuf>,
    pub(crate) compact_names: Option<String>,
    literal_page: Option<Vec<SearchResult>>,
}

impl SearchPage<'_> {
    /// A compact receiver result can contain both source context and
    /// verified calls. Only a window with a call justifies a follow-up.
    pub fn has_receiver_call(&self, result: &SearchResult) -> bool {
        self.notes.call_owners.is_some()
            && result.node_type == super::search_output::usage::CALL_WINDOW
            && result
                .matched_lines
                .as_ref()
                .is_some_and(|lines| !lines.is_empty())
    }

    /// We deferred matches on parts of a compound identifier.
    pub fn scoped_page(&self) -> bool {
        self.notes.scoped_page
    }

    pub fn direct_summary(&self) -> Option<&str> {
        self.notes.direct_summary.as_deref()
    }

    /// A declaration preview fit, but even an empty page of this size
    /// could not hold any of the literal matches.
    pub fn oversized_literals(&self) -> bool {
        self.notes.oversized_literals
    }

    /// The bounded compact-fit inventory need not retain every deferred hit.
    pub fn unlisted_exact_matches(&self) -> bool {
        self.notes.more_exact
    }

    pub fn quoted_outline(&self) -> bool {
        self.notes.quoted_outline
    }

    /// Keep ambiguous macro input discoverable without promoting it as a call.
    pub fn macro_hint(&self) -> Option<String> {
        let count = self.notes.macro_rows;
        if count == 0 {
            return None;
        }
        let [query] = self.options.queries else {
            return None;
        };
        let (spelling, _) = super::search_output::usage::dotted_caller(query)?;
        Some(format!("Unverified macro rows: {count}. For literal occurrences try probe search --exact '{spelling}' in the same scope."))
    }

    /// Only a completed scan can distinguish a file filter miss from a text
    /// miss. Prefer a verified path correction over generic advice.
    pub fn scope_hint(&self) -> Option<String> {
        if self.notes.invalid_query {
            return Some(
                r#"Invalid search expression. Check quotes, parentheses and filter operands. Probe doesn't support /regex/. For literal alternatives use '".load(" OR ".save("'."#
                    .into(),
            );
        }
        if let Some(hint) = self.macro_hint() {
            return Some(hint);
        }
        if self.notes.empty_scope.is_none()
            && self.options.exact
            && self.options.queries.iter().any(|query| {
                query
                    .split_whitespace()
                    .any(|word| matches!(word, "AND" | "OR" | "NOT"))
            })
        {
            return Some(
                r#"--exact searched for the entire pattern literally. For Boolean search, omit --exact and quote each literal separately, e.g. '"load" OR "save"'."#
                    .into(),
            );
        }
        if self.notes.empty_scope.is_none() && !self.options.exact {
            let scope = if self.options.allow_tests {
                ""
            } else {
                " Use --allow-tests to include tests."
            };
            if self.notes.standalone_name {
                return Some(format!(
                    "No code match verified. Retry with --exact for literal text.{scope}"
                ));
            }
            if let [query] = self.options.queries {
                if let Some((request, _, Some(_))) = caller_scope::parse(query) {
                    return Some(format!("No caller met the condition in recognized syntax.{scope} Try caller:{} alone to include unverified matches.", request.name));
                }
                if let Some((_, name)) = super::search_output::usage::dotted_caller(query) {
                    return Some(format!("No verified receiver call.{scope} Try caller:{name} for other spellings, longer chains or unsupported syntax."));
                }
            }
        }
        let fallback = self.notes.empty_scope?;
        if self.roots.len() == 1 {
            if let Some(hint) = empty_scope_hint(self.options) {
                return Some(hint);
            }
        }
        Some(fallback.into())
    }

    /// Blocks offered to the renderer and those remaining for later pages.
    /// Keep the raw search result and its limit accounting intact.
    pub fn blocks(&self) -> (&[SearchResult], &[SearchResult]) {
        if let Some(page) = &self.literal_page {
            let shown = self.results.results.len();
            let tail = if shown == 0 {
                &self.results.skipped_files
            } else {
                &self.notes.literal_tail
            };
            (page, &tail[page.len() - shown..])
        } else if self.compact_names.is_some() {
            self.results.skipped_files.split_at(1)
        } else {
            (&self.results.results, &self.results.skipped_files)
        }
    }
}

pub fn perform_probe_for_output<'a>(
    options: &'a SearchOptions<'a>,
    format: &'a str,
) -> Result<SearchPage<'a>> {
    perform_probe_for_output_with_paths(options, format, &[])
}

fn resolve_root(path: &Path) -> Result<PathBuf> {
    if crate::path_safety::exists_no_follow(path) {
        return Ok(path.to_owned());
    }
    let Some(expression) = path.to_str() else {
        return Ok(path.to_owned());
    };
    let resolved = resolve_path(expression).unwrap_or_else(|_| path.to_owned());
    if (expression.starts_with("js:") || expression.starts_with("/dep/js/"))
        && file_list_cache::is_ignored_root(&resolved)
    {
        anyhow::bail!("This package resolves inside an ignored directory. Probe skips node_modules even for dependency expressions. Search a checkout of the package outside ignored directories.");
    }
    Ok(resolved)
}

/// Search the union of options.path and additional scopes in one ranked,
/// paginated operation. Keep the public single-root options API intact.
pub fn perform_probe_for_output_with_paths<'a>(
    options: &'a SearchOptions<'a>,
    format: &'a str,
    additional: &[PathBuf],
) -> Result<SearchPage<'a>> {
    output_page(options, format, additional, false)
}

/// For immediate CLI rendering. Exact text outlines may omit the optional
/// ranking vocabulary and statistics that library callers can inspect.
pub fn perform_probe_for_cli<'a>(
    options: &'a SearchOptions<'a>,
    format: &'a str,
    additional: &[PathBuf],
) -> Result<SearchPage<'a>> {
    output_page(options, format, additional, true)
}

fn output_page<'a>(
    options: &'a SearchOptions<'a>,
    format: &'a str,
    additional: &[PathBuf],
    cli_only: bool,
) -> Result<SearchPage<'a>> {
    let mut notes = SearchNotes {
        cli_only,
        require_all_roots: matches!(format, "json" | "xml" | "outline-xml"),
        text_outline: format == "outline",
        ..Default::default()
    };
    let outline = matches!(format, "outline" | "outline-xml");
    let (mut results, roots) = run_search(options, additional, outline, &mut notes)?;
    let owner = notes
        .usage
        .as_ref()
        .and_then(|_| oversized::caller_hint(options));
    let literal_page = if outline && (options.exact || notes.literal_outline) {
        let tail = if results.results.is_empty() {
            &results.skipped_files
        } else {
            &notes.literal_tail
        };
        super::search_output::literal_page(
            &results.results,
            tail,
            options,
            format == "outline-xml",
            owner,
            &mut notes.site_outline,
        )
    } else {
        None
    };
    let literal_page = literal_page.or_else(|| {
        if !outline || (!notes.type_uses && notes.scoped_name.is_none()) {
            return None;
        }
        let page = super::definitions::types::fit(
            &results,
            options,
            format == "outline-xml",
            notes.scoped_name.as_deref(),
        )?;
        // The overlay may consume only a contiguous prefix of the skipped
        // inventory. A different order would advance a session past unseen hits.
        let added = page.get(results.results.len()..)?;
        let raw = results.skipped_files.get(..added.len())?;
        if added.is_empty()
            || added
                .iter()
                .zip(raw)
                .any(|(a, b)| a.file != b.file || a.lines != b.lines)
        {
            return None;
        }
        for (shown, original) in added.iter().zip(raw) {
            if shown.matched_lines != original.matched_lines {
                notes
                    .disjoint
                    .entry(shown.file.clone())
                    .or_default()
                    .insert(shown.lines);
                notes.more_exact = true;
            }
        }
        notes.literal_tail = std::mem::take(&mut results.skipped_files);
        Some(page)
    });
    notes.finish_choices(&mut results, literal_page.as_deref(), options);
    if literal_page.is_none() {
        // Do not sacrifice detail if the compact form admitted no new hits.
        // Streaming output has no raw limit. Use its existing source
        // ceiling to recognize a crowded inventory of ordinary blocks.
        notes.site_outline &= options.max_tokens.is_none();
        // The fit check can decline an expansion. Keep the unshown
        // matches visible to the renderer for continuation guidance.
        if options.exact {
            // A short notice suffices for unscored hits. Do not silently
            // discard the evidence that this successful page is partial.
            notes.more_exact |= !notes.literal_tail.is_empty();
        } else {
            results.skipped_files.append(&mut notes.literal_tail);
        }
        notes.literal_tail = Vec::new();
    }
    Ok(SearchPage {
        roots,
        literal_page,
        compact_names: if outline {
            let spell = notes.scoped_name.as_ref().map(|name| SearchOptions {
                queries: std::slice::from_ref(name),
                ..*options
            });
            oversized::prioritize(&mut results, spell.as_ref().unwrap_or(options))
        } else {
            None
        },
        results,
        options,
        format,
        notes,
    })
}

fn run_search(
    options: &SearchOptions,
    additional: &[PathBuf],
    outline: bool,
    notes: &mut SearchNotes,
) -> Result<(LimitedSearchResults, Vec<PathBuf>)> {
    let timeout = timeout::start_timeout_thread(options.timeout);
    let mut roots = std::iter::once(options.path)
        .chain(additional.iter().map(PathBuf::as_path))
        .map(resolve_root)
        .collect::<Result<Vec<_>>>()
        .inspect_err(|_| timeout.store(true, std::sync::atomic::Ordering::SeqCst))?;
    if !additional.is_empty() {
        for root in &mut roots {
            // Keep ignored spellings intact for the inventory guard.
            // Canonicalizing a link under .visor can erase that component.
            if file_list_cache::is_ignored_root(root) {
                continue;
            }
            if cfg!(windows) && crate::path_safety::is_ci_environment() {
                if let Ok(absolute) = std::path::absolute(&*root) {
                    *root = absolute;
                }
            } else if let Ok(real) = root.canonicalize() {
                *root = real;
            }
        }
        roots.sort();
        roots.dedup();
    }

    // Both the lookup and the renderer must key the session on the requested
    // union. A retry on a reduced scope must not skip previously hidden hits.
    let mut scan_roots = std::borrow::Cow::Borrowed(&roots);
    if notes.cli_only && !additional.is_empty() {
        // Validate the requested union even when repeated arguments deduplicate
        // to a single root. A structured caller may discard partial stdout, so
        // reject an incomplete scope before consuming any session results.
        let mut missing = Vec::new();
        let mut omitted = 0;
        scan_roots.to_mut().retain(|root| {
            if root
                .metadata()
                .is_ok_and(|entry| entry.is_dir() || entry.is_file())
            {
                return true;
            }
            if missing.len() < 6 && root.as_os_str().len() <= 240 {
                missing.push(format!("{root:?}"));
            } else {
                omitted += 1;
            }
            false
        });
        if omitted != 0 {
            missing.push(format!("{omitted} more"));
        }
        if !missing.is_empty() {
            let names = missing.join(", ");
            if notes.require_all_roots || scan_roots.is_empty() {
                timeout.store(true, std::sync::atomic::Ordering::SeqCst);
                anyhow::bail!("Missing or invalid search paths: {names}. No files searched. Correct the paths and retry.");
            }
            eprintln!("Incomplete search. Missing or invalid search paths: {names}. Check these paths and retry.");
        }
    }
    let session = resolve_session_id(options.session)
        .map(|id| cache::SearchScope::for_roots(options, &roots).session(&id));
    let pass = match super::definitions::Intent::member_lookup(options, outline) {
        Some(lookup) => QueryPass::Member(lookup),
        None if outline && instance_access(options) => QueryPass::Instance,
        None => QueryPass::Original,
    };
    let instance = matches!(pass, QueryPass::Instance);
    let mut result = search_pass(
        options,
        &scan_roots,
        outline,
        session.as_deref(),
        pass,
        notes,
    );
    // Test-only matches can disappear during AST filtering. Retry split
    // terms on a real miss, never on a clipped or exhausted literal page.
    if instance
        && notes.empty_scope.is_none()
        && !notes.invalid_query
        && result.as_ref().is_ok_and(|page| {
            page.results.is_empty()
                && page.skipped_files.is_empty()
                && page.cached_blocks_skipped.unwrap_or_default() == 0
                && page.files_skipped_early_termination.unwrap_or_default() == 0
        })
    {
        result = search_pass(
            options,
            &scan_roots,
            outline,
            session.as_deref(),
            QueryPass::Original,
            notes,
        );
    }
    timeout.store(true, std::sync::atomic::Ordering::SeqCst);
    result.map(|hits| (hits, roots))
}

// Preserve the spelling of a copied field or method access. This lookup
// makes no assumption about the runtime type of its receiver.
fn instance_access(options: &SearchOptions<'_>) -> bool {
    let [raw] = options.queries else { return false };
    let text = raw.trim();
    options.reranker == "bm25"
        && !options.exact
        && !options.files_only
        && !options.no_merge
        && !options.dry_run
        && !options.lsp
        && text.contains('.')
        && !text.ends_with("()")
        && (simple_source_name(text)
            || (!text.starts_with(char::is_uppercase)
                && super::definitions::qualified::parse(text).is_some_and(|m| m.token == text)))
}

// The qualified parser intentionally excludes well-known filenames.
// Apply the same spelling-preserving search to simple source basenames.
fn simple_source_name(text: &str) -> bool {
    text.split_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty()
            && stem.chars().all(|c| c.is_alphanumeric() || c == '_')
            && crate::language::factory::get_language_impl(ext).is_some()
    })
}

enum QueryPass {
    Original,
    Keywords,
    Instance,
    LiteralMember,
    Expanded((super::definitions::Intent, String)),
    Member((super::definitions::Intent, String)),
}

fn search_pass(
    options: &SearchOptions,
    roots: &[PathBuf],
    outline: bool,
    effective_session: Option<&str>,
    pass: QueryPass,
    notes: &mut SearchNotes,
) -> Result<LimitedSearchResults> {
    *notes = SearchNotes {
        text_outline: notes.text_outline,
        cli_only: notes.cli_only,
        ..Default::default()
    };
    // Start timing the entire search process
    let total_start = Instant::now();

    let SearchOptions {
        path,
        queries,
        files_only,
        custom_ignores,
        exclude_filenames,
        reranker,
        frequency_search: _,
        exact,
        language,
        max_results,
        max_bytes,
        max_tokens,
        allow_tests,
        no_merge,
        merge_threshold,
        dry_run: _, // We don't need this in perform_probe, but need to include it in the pattern
        session: _,
        timeout: _,
        question,
        no_gitignore,
        lsp,
    } = options;

    let include_filenames = !exclude_filenames;
    let debug_mode = std::env::var("DEBUG").unwrap_or_default() == "1";

    let mut timings = SearchTimings {
        query_preprocessing: None,
        pattern_generation: None,
        file_searching: None,
        filename_matching: None,
        early_filtering: None,
        early_caching: None,
        early_ranking: None,
        result_processing: None,
        result_processing_file_io: None,
        result_processing_line_collection: None,
        result_processing_ast_parsing: None,
        result_processing_block_extraction: None,
        result_processing_result_building: None,

        // Initialize granular AST parsing sub-step timings
        result_processing_ast_parsing_language_init: None,
        result_processing_ast_parsing_parser_init: None,
        result_processing_ast_parsing_tree_parsing: None,
        result_processing_ast_parsing_line_map_building: None,

        // Initialize granular block extraction sub-step timings
        result_processing_block_extraction_code_structure: None,
        result_processing_block_extraction_filtering: None,
        result_processing_block_extraction_result_building: None,

        // Initialize detailed result building timings
        result_processing_term_matching: None,
        result_processing_compound_processing: None,
        result_processing_line_matching: None,
        result_processing_result_creation: None,
        result_processing_synchronization: None,
        result_processing_uncovered_lines: None,

        result_ranking: None,
        limit_application: None,
        block_merging: None,
        final_caching: None,
        total_search_time: None,
    };

    // Combine multiple queries with AND or just parse single query
    let qp_start = Instant::now();
    if debug_mode {
        eprintln!("DEBUG: Starting query preprocessing...");
    }

    // First, parse the query to extract filters
    let combined_query = if queries.len() > 1 {
        queries.join(" AND ")
    } else {
        queries[0].clone()
    };

    let tracing = trace::enabled();
    if tracing {
        trace::emit("begin", ());
    }
    // A lowercase scope can be an ordinary module path. Start with
    // the original query plan and reuse its files for C++ declarations.
    let (pass, scoped_method) = match pass {
        QueryPass::Member((intent, _))
            if combined_query.contains("::")
                && !combined_query.trim().starts_with(char::is_uppercase) =>
        {
            (QueryPass::Original, Some(intent))
        }
        other => (other, None),
    };
    let member_lookup = matches!(pass, QueryPass::Member(_));
    notes.member_lookup = member_lookup || matches!(pass, QueryPass::LiteralMember);
    let expanded = matches!(pass, QueryPass::Expanded(_));
    let original = matches!(pass, QueryPass::Original);
    let members = original
        .then(|| super::definitions::members::List::parse(options))
        .flatten();
    let signature = super::definitions::Signature::parse(options);
    let instance = matches!(pass, QueryPass::Instance);
    if instance
        && effective_session.is_none_or(|id| {
            !cache::SessionCache::get_cache_path(id, &cache::hash_query(&combined_query)).exists()
        })
    {
        notes.instance = Some(combined_query.trim().to_owned());
    }
    let member_literal = matches!(pass, QueryPass::LiteralMember | QueryPass::Instance);
    // A capitalized basename may first have been tried as an owner.method.
    // On a literal retry keep exact filenames eligible, like instance access.
    let source_name = member_literal && simple_source_name(combined_query.trim());
    let literal = member_literal
        .then(|| {
            let query = combined_query.trim();
            // Call syntax belongs to the query parser. A quoted pair of
            // parentheses would only match invocations with no arguments.
            match query.strip_suffix("()") {
                Some(path) => format!("\"{path}\"()"),
                None => format!("\"{query}\""),
            }
        })
        .or_else(|| signature.as_ref().map(|s| format!(r#""{}""#, s.name)));
    // Keep the spelling in the cache key, but never rank a path as
    // part of the question or pass it to the lexical query parser.
    let qualified_caller = if original && !exact && queries.len() == 1 {
        combined_query
            .trim()
            .strip_prefix("caller:")
            .and_then(|q| q.rsplit_once('#'))
    } else {
        None
    };
    let receiver = (original && !*exact && queries.len() == 1)
        .then(|| super::search_output::usage::dotted_caller(&combined_query))
        .flatten();
    let caller_query = qualified_caller
        .map(|(_, terms)| format!("caller:{terms}"))
        .or_else(|| receiver.map(|(_, name)| format!("caller:{name}")));
    let caller_text = caller_query.as_deref().unwrap_or(&combined_query);
    let (caller, caller_filters, caller_condition) = if original
        && queries.len() == 1
        && members.is_none()
        && literal.is_none()
        && !*exact
        && !*lsp
        && options.reranker == "bm25"
    {
        match caller_query
            .is_none()
            .then(|| caller_scope::parse(caller_text))
            .flatten()
        {
            Some((request, filters, condition)) => (Some(request), Some(filters), condition),
            None => (super::definitions::usage_subject(caller_text), None, None),
        }
    } else {
        (None, None, None)
    };
    if !*exact
        && combined_query.split_whitespace().any(|word| {
            word.trim_start_matches(['(', '+', '-'])
                .strip_prefix("caller:")
                .is_some_and(|subject| subject.contains('.') && !subject.contains('#'))
        })
        && (receiver.is_none() || caller.is_none())
    {
        anyhow::bail!("Use caller:object.method alone with default ranking and no --lsp. Use --exact for literal text.");
    }
    let has_qualified = !exact
        && combined_query.split_whitespace().any(|word| {
            word.trim_start_matches(['(', '+', '-'])
                .starts_with("caller:")
        })
        && combined_query.contains('#');
    if has_qualified
        && (roots.len() != 1
            || !qualified_caller
                .zip(caller.as_ref())
                .is_some_and(|((_, suffix), request)| suffix == request.name))
    {
        anyhow::bail!("Use caller:relative/file#Name with one search root, default ranking and no --lsp. Use --exact for literal text.");
    }
    if qualified_caller.is_none() {
        notes.usage.clone_from(&caller);
    }
    let usage = caller.as_ref().map(|request| request.name.as_str());
    let (intent, example) = if let Some(list) = &members {
        let (intent, text) = list.plan();
        (Some(intent), Some(text))
    } else {
        match pass {
            QueryPass::Original | QueryPass::Keywords if signature.is_some() || usage.is_some() => {
                (None, None)
            }
            QueryPass::Member((intent, text)) | QueryPass::Expanded((intent, text)) => {
                (Some(intent), Some(text))
            }
            QueryPass::Original | QueryPass::Keywords => super::definitions::Intent::parse(options),
            QueryPass::LiteralMember | QueryPass::Instance => (None, None),
        }
    };
    // Preserve the user's query plan and session key. A pair gets a
    // structural shortlist, but its lexical fallback is still a keyword search.
    let pair = if outline && intent.is_none() && usage.is_none() {
        super::definitions::Intent::pair(options)
    } else {
        None
    };
    let bare_pair = pair.is_some();
    let intent = intent.or(pair);
    // Lowercase connectives in a recognized question join clauses, not
    // Boolean operands. In particular "and what" would otherwise require
    // a match on a discarded stop word. Keep the original session key.
    let prose = intent
        .as_ref()
        .filter(|i| i.question && !bare_pair)
        .map(|_| {
            example
                .as_ref()
                .unwrap_or(&combined_query)
                .split_whitespace()
                .filter(|w| !matches!(*w, "and" | "or" | "not"))
                .collect::<Vec<_>>()
                .join(" ")
                .replace('-', " ")
        });
    let initial_ast_result = crate::search::elastic_query::parse_query(
        usage
            .or(prose.as_deref())
            .or(literal.as_deref())
            .unwrap_or(&combined_query),
        *exact || usage.is_some(),
    );
    // The lexical parser can otherwise split an unsupported regular
    // expression into unrelated words and present plausible false hits.
    // Only diagnose an unmistakable standalone escaped pattern. Quoted
    // operands, literal mode, path filters and ordinary paths stay valid.
    let regex_like = original
        && !*exact
        && !combined_query.contains('"')
        && combined_query.split_whitespace().any(|word| {
            word.strip_prefix('/')
                .and_then(|s| s.strip_suffix('/'))
                .is_some_and(|s| {
                    !s.contains('/')
                        && s.contains('\\')
                        && s.contains(['|', '?', '[', '(', '+', '*'])
                })
        });
    if initial_ast_result.is_err() || regex_like {
        notes.invalid_query = true;
        return Ok(LimitedSearchResults {
            results: Vec::new(),
            skipped_files: Vec::new(),
            limits_applied: None,
            cached_blocks_skipped: None,
            files_skipped_early_termination: None,
        });
    }

    let mut initial_ast = initial_ast_result.unwrap();
    let standalone = if original && queries.len() == 1 && !*exact {
        standalone::Name::recover(&combined_query, &initial_ast)?
    } else {
        None
    };
    if standalone.is_some() {
        initial_ast = super::elastic_query::parse_query(combined_query.trim(), true)?;
        notes.standalone_name = true;
    }

    // --exact requests literal content even when the text resembles a filename.
    let scoped_caller = caller_filters.is_some();
    let (search_filters, simplified_ast) = if let Some(filters) = caller_filters {
        (filters, Some(initial_ast))
    } else if *exact || instance || source_name {
        SearchFilters::extract_and_simplify(initial_ast)
    } else {
        SearchFilters::extract_and_simplify_with_autodetect(initial_ast)
    };

    // An identifier alone cannot reproduce file filters embedded in the
    // question. Only allow a native follow-up from an unfiltered query.
    if outline && std::env::var_os("PROBE_CAPTURE_SPANS").is_some_and(|v| v == "1") {
        eprintln!(
            "PROBE_FOLLOW_SCOPE {}",
            if roots.len() == 1 && search_filters.is_empty() && !options.lsp {
                "ok"
            } else {
                "filtered"
            }
        );
    }

    // A language restriction changes the search scope, not the identifier.
    // Only recover an unambiguous, positive symbol after filter extraction.
    // The original AST and filtered file inventory still drive matching.
    let intent = intent.or_else(|| {
        if usage.is_some()
            || (search_filters.extensions.is_empty()
                && search_filters.file_types.is_empty()
                && search_filters.languages.is_empty())
        {
            return None;
        }
        let super::elastic_query::Expr::Term {
            field: None,
            keywords,
            exact: true,
            excluded: false,
            required: false,
            ..
        } = simplified_ast.as_ref()?
        else {
            return None;
        };
        let [name] = keywords.as_slice() else {
            return None;
        };
        if !name.chars().all(|c| c.is_alphanumeric() || c == '_')
            || (name.bytes().any(|b| b.is_ascii_digit())
                && options.queries.iter().any(|q| q.contains('"')))
        {
            return None;
        }
        super::definitions::Intent::detect(&SearchOptions {
            queries: std::slice::from_ref(name),
            ..*options
        })
    });

    // Keep the scope in the parser and the session key. Only definition
    // ranking and literal candidate recovery see the identifier list alone.
    use super::definitions::Intent;
    let scoped_content =
        if outline && intent.is_none() && !search_filters.is_empty() && simplified_ast.is_some() {
            Intent::scoped_identifiers(options)
        } else {
            None
        };
    let scoped_options = scoped_content.as_ref().map(|content| SearchOptions {
        queries: std::slice::from_ref(content),
        ..*options
    });
    let scoped_intent = scoped_options
        .as_ref()
        .and_then(|plain| Intent::detect(plain).or_else(|| Intent::pair(plain)));
    let mut intent = intent;
    let mut dotted = None;

    if debug_mode && !search_filters.is_empty() {
        eprintln!("DEBUG: Extracted search filters: {search_filters:?}");
    }

    // If we have a simplified AST, create a query plan from it
    // Otherwise, if all terms were filters, we'll search all content
    let plan = if let Some(simplified_ast) = simplified_ast {
        // Stop words can erase every component of a compound identifier.
        // Keep its original spelling even when there is no rankable intent.
        let simplified_ast = if outline
            && !*exact
            && !options.files_only
            && options.reranker == "bm25"
            && queries.len() == 1
            && !options.lsp
            && !options.no_merge
            && !options.dry_run
        {
            let plain = usage.is_none()
                && literal.is_none()
                && example.is_none()
                && search_filters.is_empty();
            let subject = if plain
                && intent
                    .as_ref()
                    .is_none_or(|i| i.question_symbol().is_none())
            {
                Intent::erased_subject(&combined_query, intent.as_ref(), options)
            } else {
                None
            };
            if let Some((symbols, recovered)) = subject {
                intent = Some(recovered);
                symbols
            } else {
                if plain && intent.is_none() && scoped_intent.is_none() {
                    dotted = super::definitions::qualified::dotted_question(options);
                }
                let content = scoped_content.as_ref().unwrap_or(&combined_query);
                Intent::retain_spelling(simplified_ast, content)
            }
        } else {
            simplified_ast
        };
        // Create query plan from simplified AST that contains only content search terms
        crate::search::query::create_query_plan_from_ast(simplified_ast, *exact)?
    } else {
        // All terms were filters - create a universal query plan that matches everything
        if debug_mode {
            eprintln!("DEBUG: All query terms were filters - creating universal search plan");
        }
        crate::search::query::create_universal_query_plan()
    };

    let lookup = intent
        .as_ref()
        .or(scoped_intent.as_ref())
        .or_else(|| dotted.as_ref().map(|(intent, _)| intent));
    let qp_duration = qp_start.elapsed();
    timings.query_preprocessing = Some(qp_duration);

    if debug_mode {
        eprintln!(
            "DEBUG: Query preprocessing completed in {}",
            format_duration(qp_duration)
        );
    }

    // Pattern generation timing
    let pg_start = Instant::now();
    if debug_mode {
        eprintln!("DEBUG: Starting pattern generation...");
        eprintln!("DEBUG: Using combined pattern approach for more efficient searching");
    }

    // A recovered keyword or caller target must stand alone in source. Quoted
    // strings and --exact keep their existing substring semantics.
    let recovered = match &plan.ast {
        super::elastic_query::Expr::Term {
            keywords,
            lowercase_keywords,
            field: None,
            exact: true,
            ..
        } if !*exact => match (keywords.as_slice(), lowercase_keywords.as_slice()) {
            ([term], [lower])
                if instance
                    || usage == Some(term.as_str())
                    || (term == combined_query.trim()
                        && super::tokenization::is_programming_stop_word(lower)) =>
            {
                plan.term_indices.get(lower).map(|&index| (term, index))
            }
            _ => None,
        },
        _ => None,
    };
    let mut structured_patterns = if let Some(name) = &standalone {
        vec![(
            name.pattern(),
            plan.term_indices.values().copied().collect(),
        )]
    } else if let Some((word, index)) = recovered {
        let escaped = regex::escape(word);
        let pattern = format!(r"\b{escaped}\b");
        vec![(pattern, HashSet::from([index]))]
    } else {
        create_structured_patterns(&plan)
    };

    use super::definitions::follow::Literal;
    let mut literal = (outline
        && *exact
        && !options.lsp
        && queries.len() == 1
        && search_filters.is_empty()
        && std::env::var_os("PROBE_FOLLOW_LITERAL").is_some_and(|v| v == "1"))
    .then(|| Literal::new(&queries[0], *max_tokens, *max_bytes))
    .flatten();
    // Query terms are numbered densely from zero. Reserve the next ID only
    // during scanning and strip it before computing document frequencies.
    let marker = plan.term_indices.len();
    // A lowercase qualified name may be a module path. Track the original
    // spelling alongside the ordinary term hits, without a second file walk.
    let literal_id = marker + 1;
    let owner_marker = marker + 2;
    let path_plan = scoped_method.as_ref().and_then(|_| {
        let path = combined_query.trim();
        if path.ends_with("()") || !search_filters.is_empty() || lookup.is_some() {
            return None;
        }
        let ast = super::elastic_query::parse_query(&format!(r#""{path}""#), false).ok()?;
        let exact = super::query::create_query_plan_from_ast(ast, false).ok()?;
        if exact.term_indices.len() != 1 || !super::query::is_exact_search(&exact.ast) {
            return None;
        }
        for (pattern, _) in create_structured_patterns(&exact) {
            structured_patterns.push((pattern, HashSet::from([literal_id])));
        }
        Some(exact)
    });

    let pg_duration = pg_start.elapsed();
    timings.pattern_generation = Some(pg_duration);

    if debug_mode {
        eprintln!(
            "DEBUG: Pattern generation completed in {}",
            format_duration(pg_duration)
        );
        eprintln!(
            "DEBUG: Generated {patterns_len} patterns",
            patterns_len = structured_patterns.len()
        );
        if structured_patterns.len() == 1 {
            eprintln!("DEBUG: Successfully created a single combined pattern for all terms");
        }
    }

    // File searching timing
    let fs_start = Instant::now();
    if debug_mode {
        eprintln!("DEBUG: Starting file searching...");
    }

    /*
      Important Note on Non-Determinism:
      The code in `search_with_structured_patterns` builds a single "combined" regex
      with multiple capturing groups. If more than one subpattern can match the same
      text, the regex engine’s backtracking might fill capture group 1 vs. group 2
      differently from run to run under multithreading, producing inconsistent
      matched lines (and thus inconsistent "required terms"). That can cause files
      to be accepted or removed in “early filtering” unpredictably. If you're
      experiencing random 0-result runs, this combined-regex approach is the most
      likely culprit.
    */

    // Normalize language parameter to handle aliases
    let lang_param = language.as_ref().map(|lang| normalize_language_alias(lang));

    let search_config = SearchConfig {
        custom_ignores,
        allow_tests: *allow_tests,
        language: lang_param,
        no_gitignore: *no_gitignore,
    };

    // Qualified behavior questions can name an implementation just as
    // directly as a symbol query. Usage requests have no definition intent.
    let behavior_question = original
        && queries.len() == 1
        && lookup.is_some_and(|i| i.question)
        && !options.exact
        && search_filters.is_empty();
    let direct = ((member_lookup || scoped_method.is_some() || behavior_question)
        && outline
        && !options.lsp)
        .then(|| super::definitions::qualified::member(&queries[0]))
        .flatten();
    use super::ripgrep_searcher::Declaration;
    let pair_name =
        (outline && original && roots.len() == 1 && lookup.is_some() && search_filters.is_empty())
            .then(|| super::definitions::qualified::operands::pair_name(options))
            .flatten();
    let declaration =
        if let Some((scope, name)) = direct.as_ref().map(|m| (m.scope, m.name)).or(pair_name) {
            Some(Declaration::Member {
                owner: scope.to_owned(),
                name: name.to_owned(),
                owner_marker: direct.as_ref().map(|_| owner_marker),
            })
        } else if outline
            && !options.exact
            && !options.no_merge
            && !options.dry_run
            && options.reranker == "bm25"
            && roots.len() == 1
            && queries.len() == 1
            && lookup.is_some_and(|i| i.bare_lookup())
            && super::definitions::bare_name(queries[0].trim())
        {
            Some(Declaration::Identifier(queries[0].trim().to_owned()))
        } else {
            None
        };
    let marked = declaration.is_some();
    let identifier = matches!(declaration, Some(Declaration::Identifier(_)));
    // For caller searches the query plan deliberately contains only
    // the callee. Keep the caller spelling as a scan hint, not a term.
    let page_owner = caller
        .as_ref()
        .and_then(|c| c.owner.as_deref())
        .filter(|_| {
            outline
                && max_results.is_none()
                && !options.no_merge
                && !options.dry_run
                && !options.files_only
                && options.max_bytes.is_none()
                && options.max_tokens.is_none_or(|n| n >= 512)
        });
    let caller_hint = page_owner.filter(|_| !marked && search_filters.is_empty());
    // Scoped calls also need compact windows when a whole caller exceeds
    // the budget. Site collection sees only the verified rows.
    let bare_calls = usage
        .filter(|name| {
            notes.text_outline
                && page_owner.is_none()
                && qualified_caller.is_none()
                && max_tokens.is_some()
                && !marked
                && (scoped_caller || search_filters.is_empty())
                && !options.no_merge
                && !options.files_only
                && !options.dry_run
                && max_bytes.is_none()
                && max_results.is_none()
                && (scoped_caller || combined_query.trim().strip_prefix("caller:") == Some(*name))
        })
        .or_else(|| receiver.and(usage));
    let call_spelling = receiver.map(|(spelling, _)| spelling).or(bare_calls);
    let declaration = declaration
        .or_else(|| call_spelling.map(|name| Declaration::CallSites(name.to_owned())))
        .or_else(|| {
            caller_hint
                .zip(usage)
                .map(|(hint, callee)| Declaration::Caller {
                    hint: hint.to_owned(),
                    callee: callee.to_owned(),
                })
        });
    let (mut file_term_map, inventory) = scan_source_files(
        roots,
        &structured_patterns,
        &search_config,
        &search_filters,
        literal
            .as_ref()
            .filter(|_| effective_session.is_none())
            .map(|lit| (lit.header(), marker)),
        declaration.map(|d| (d, marker)),
        recovered
            .filter(|_| instance)
            .map(|(word, index)| super::instance::Access::new(word).map(|access| (access, index)))
            .transpose()?,
    )?;

    let Inventory {
        files: scoped_files,
        aliases,
    } = inventory;
    if scoped_files.is_empty() {
        let quoted_filename = if let [name] = search_filters.exact_filenames.as_slice() {
            combined_query.split_whitespace().any(|word| {
                word.strip_prefix('"')
                    .and_then(|text| text.strip_suffix('"'))
                    == Some(name.as_str())
            })
        } else {
            false
        };
        notes.empty_scope = Some(
            if let Some(hint) = search_filters.unsupported_scope_hint() {
                hint
            } else if quoted_filename {
                "No searchable files in this scope. Probe treated the quoted term as a filename. For literal content, prefix the quoted term with + (for example, +\"Owner.method\") and keep the other filters."
            } else if search_filters.is_empty() && lang_param.is_none() {
                // Only offer a basename lookup for one confirmed missing path.
                // An excluded or empty directory and an I/O error need different advice.
                if matches!(roots, [root] if matches!(root.try_exists(), Ok(false))) {
                    "No searchable files in this scope. The search path does not exist. Check the working directory. \
                     If you know the filename, try these from the intended root. \
                     Use probe search 'NAME filename:FILE.ext' for the implementation \
                     or probe search '+\"NAME\" filename:FILE.ext' for literal uses, without --exact."
                } else {
                    "No searchable files in this scope. Check the path and exclusions before changing the query."
                }
            } else {
                "No searchable files in this scope. Check the file filters, language, path and exclusions."
            },
        );
    }

    if let Some(lit) = literal.as_mut().filter(|_| effective_session.is_none()) {
        lit.collect(&mut file_term_map, marker);
    }

    let mut call_sites = HashMap::new();
    if bare_calls.is_some() {
        file_term_map.retain(|path, terms| {
            if let Some(rows) = terms.remove(&marker) {
                if receiver.is_some() {
                    for lines in terms.values_mut() {
                        lines.retain(|n| rows.contains(n));
                    }
                    terms.retain(|_, lines| !lines.is_empty());
                    if terms.is_empty() {
                        return false;
                    }
                }
                call_sites.insert(path.clone(), rows);
            }
            true
        });
    }
    let mut invoked = HashMap::new();
    let mut verified_names = 0;
    let mut caller_bytes = 0usize;
    let mut caller_files = std::collections::HashMap::new();
    if caller_hint.is_some() {
        for (path, terms) in &mut file_term_map {
            if let Some(distance) = terms
                .remove(&marker)
                .and_then(|values| values.into_iter().min())
            {
                caller_files.insert(path.clone(), distance);
            }
        }
    }
    let spans = if let Some(((path, _), name)) = qualified_caller.zip(usage) {
        // --language is a filter on source, not its module metadata. Reuse
        // the same walker and ignore policy when looking up manifests.
        let mut extended;
        let manifest = match Path::new(path).extension().and_then(|ext| ext.to_str()) {
            Some("go") => Some("go.mod"),
            Some("py") => Some("pyproject.toml"),
            _ => None,
        };
        let inventory = if let Some(manifest) = manifest.filter(|_| lang_param.is_some()) {
            extended = scoped_files.clone();
            let list = file_list_cache::get_file_list_by_language(
                &roots[0],
                *allow_tests,
                custom_ignores,
                None,
                *no_gitignore,
            )?;
            extended.extend(list.files.iter().filter(|p| p.ends_with(manifest)).cloned());
            &extended
        } else {
            &scoped_files
        };
        Some(super::related::direct_callers::narrow(
            &mut file_term_map,
            inventory,
            &roots[0],
            path,
            name,
            *allow_tests,
        )?)
    } else {
        None
    };
    let call_counts: HashMap<PathBuf, usize> = if qualified_caller.is_some() && notes.text_outline {
        file_term_map
            .iter()
            .filter_map(|(path, terms)| Some((path.clone(), terms.values().next()?.len())))
            .collect()
    } else {
        HashMap::new()
    };
    let mut excluded_members = HashSet::new();
    let mut class_files = HashSet::new();
    if marked {
        file_term_map.retain(|path, terms| {
            if terms.remove(&owner_marker).is_some() {
                class_files.insert(path.clone());
            }
            if terms.remove(&marker).is_some() {
                excluded_members.insert(path.clone());
            }
            !terms.is_empty()
        });
    }
    let cpp_source = |path: &Path| {
        matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("cc" | "cpp" | "cxx" | "hpp" | "hxx" | "h")
        )
    };
    let scoped_method = scoped_method.filter(|_| {
        file_term_map
            .keys()
            .any(|path| !excluded_members.contains(path) && cpp_source(path))
    });
    // Declaration::possible checks the spelling of both identifiers.
    // A potential C++ method needs the split terms. Otherwise use only
    // literal paths, even on a miss. Preserve the session key on every page.
    let module_path = path_plan.is_some() && scoped_method.is_none();
    let plan = if let Some(exact) = path_plan {
        if module_path {
            file_term_map.retain(|_, terms| {
                let Some(lines) = terms.remove(&literal_id) else {
                    return false;
                };
                terms.clear();
                terms.insert(0, lines);
                true
            });
            exact
        } else {
            file_term_map.retain(|_, terms| {
                terms.remove(&literal_id);
                !terms.is_empty()
            });
            plan
        }
    } else {
        plan
    };
    let lookup = scoped_method.as_ref().or(lookup);
    let member_lookup = member_lookup || scoped_method.is_some();
    notes.member_lookup |= member_lookup;
    let fs_duration = fs_start.elapsed();
    timings.file_searching = Some(fs_duration);

    // Print debug information about search results
    if debug_mode {
        // Calculate total matches across all files
        let total_matches: usize = file_term_map
            .values()
            .map(|term_map| term_map.values().map(|lines| lines.len()).sum::<usize>())
            .sum();

        // Get number of unique files
        let unique_files = file_term_map.keys().len();

        eprintln!(
            "DEBUG: File searching completed in {} - Found {} matches in {} unique files",
            format_duration(fs_duration),
            total_matches,
            unique_files
        );
    }

    // Build final results
    let mut all_files = file_term_map.keys().cloned().collect::<HashSet<_>>();

    // Incidental words in a question can fill the entire definition shortlist.
    // For an explicit symbol, use only files with a content hit on that name.
    // Keep the complete lexical result set available for fallback and paging.
    let supplemental = (outline && intent.is_none() && search_filters.is_empty())
        .then(|| super::definitions::examples::intent(options))
        .flatten();
    let content_files = lookup
        .or(supplemental.as_ref().map(|s| &s.intent))
        .map(|intent| {
            if let Some(index) = intent
                .question_symbol()
                .and_then(|name| plan.term_indices.get(name))
            {
                file_term_map
                    .iter()
                    .filter(|(_, terms)| terms.contains_key(index))
                    .map(|(file, _)| file.clone())
                    .collect()
            } else {
                all_files.clone()
            }
        });

    let collect_paths = outline && options.question.is_some() && search_filters.is_empty();
    let mut filename_only = HashSet::new();
    // A path can satisfy a required operand without matching any line
    // of source. Keep these IDs out of frequency and proximity scoring.
    let mut required_by_path: HashMap<PathBuf, HashSet<usize>> = HashMap::new();
    // Add filename matches if enabled
    // Skip filename matching for exact searches (--exact flag) and when all AST terms
    // are exact (e.g., quoted queries like "cleanupScopeMappings"). Filename matching
    // tokenizes terms into subwords which creates false positives for exact queries. (#527)
    let fm_start = Instant::now();
    let ast_all_exact = crate::search::query::is_exact_search(&plan.ast);
    if include_filenames && !exact && (!ast_all_exact || source_name) {
        if debug_mode {
            eprintln!("DEBUG: Starting filename matching...");
        }
        // Filename tokens and path filters are relative to each requested
        // root. Combine term IDs on overlap before opening any matched files.
        let mut filename_matches: HashMap<PathBuf, HashSet<usize>> = HashMap::new();
        // A content hit can still be missing a required term that occurs
        // in its path. Revisit those filenames without opening files again.
        let path_terms = scope::path_terms(&plan);
        let skip = HashSet::new();
        // A plain receiver.member spelling can be an actual basename.
        // Admit only that exact filename from this search's inventory.
        // Keep literal references, without stemming either half of the name.
        if source_name && plan.term_indices.len() == 1 {
            let name = combined_query.trim();
            for path in &scoped_files {
                if path.file_name().and_then(|s| s.to_str()) == Some(name)
                    && !all_files.contains(path)
                {
                    filename_matches
                        .insert(path.clone(), plan.term_indices.values().copied().collect());
                }
            }
        }
        for root in roots.iter().filter(|_| !member_literal) {
            let matches = file_list_cache::find_matching_filenames(
                root,
                queries,
                if plan.required_terms_indices.is_empty() {
                    &all_files
                } else {
                    &skip
                },
                custom_ignores,
                *allow_tests,
                &path_terms,
                lang_param,
                *no_gitignore,
            )?;
            for (file, terms) in matches {
                if search_filters.is_empty() || search_filters.matches_under(&file, root) {
                    let file = aliases.get(&file).cloned().unwrap_or(file);
                    if all_files.contains(&file) {
                        if !terms.is_disjoint(&plan.required_terms_indices) {
                            required_by_path
                                .entry(file)
                                .or_default()
                                .extend(terms.intersection(&plan.required_terms_indices));
                        }
                    } else {
                        filename_matches.entry(file).or_default().extend(terms);
                    }
                }
            }
        }

        if debug_mode {
            eprintln!(
                "DEBUG: Found {} files matching by filename",
                filename_matches.len()
            );
        }

        // Process files that matched by filename
        for (pathbuf, matched_terms) in &filename_matches {
            // Read the file content to get the total number of lines. Use the
            // same guard as content search so filename matches cannot pull in
            // binary or oversized files.
            let file_content = match file_guard::read_searchable_text_file(pathbuf.as_path()) {
                Ok(content) => content,
                Err(e) => {
                    if debug_mode {
                        eprintln!("DEBUG: Skipping filename-matched file {pathbuf:?}: {e:?}");
                    }
                    continue;
                }
            };

            // Count the number of lines in the file
            let line_count = file_content.lines().count();
            if line_count == 0 {
                if debug_mode {
                    eprintln!("DEBUG: File {pathbuf:?} is empty, skipping");
                }
                continue;
            }

            // Create a set of all line numbers in the file (1-based indexing)
            let all_line_numbers: HashSet<usize> = (1..=line_count).collect();

            // Check if this file already has term matches from content search
            let mut term_map = if let Some(existing_map) = file_term_map.get(pathbuf) {
                if debug_mode {
                    eprintln!(
                        "DEBUG: File {pathbuf:?} already has term matches from content search, extending"
                    );
                }
                existing_map.clone()
            } else {
                if debug_mode {
                    eprintln!("DEBUG: Creating new term map for file {pathbuf:?}");
                }
                HashMap::new()
            };

            // Add the matched terms to the term map with all lines
            for &term_idx in matched_terms {
                term_map
                    .entry(term_idx)
                    .or_insert_with(HashSet::new)
                    .extend(&all_line_numbers);

                if debug_mode {
                    eprintln!(
                        "DEBUG: Added term index {term_idx} to file {pathbuf:?} with all lines"
                    );
                }
            }

            if collect_paths && !file_term_map.contains_key(pathbuf) {
                filename_only.insert(pathbuf.clone());
            }
            // Update the file_term_map with the new or extended term map
            file_term_map.insert(pathbuf.clone(), term_map);
            all_files.insert(pathbuf.clone());

            if debug_mode {
                eprintln!("DEBUG: Added file {pathbuf:?} with matching terms to file_term_map");
            }
        }
    }

    if debug_mode {
        eprintln!("DEBUG: all_files after filename matches: {all_files:?}");
    }

    // Early filtering step - filter both all_files and file_term_map using full AST evaluation (including excluded terms?).
    // Actually we pass 'true' to 'evaluate(..., true)', so that ignores excluded terms, contrary to the debug comment.
    let early_filter_start = Instant::now();
    if debug_mode {
        eprintln!("DEBUG: Starting early AST filtering...");
        eprintln!("DEBUG: Before filtering: {} files", all_files.len());
    }

    // Create a new filtered file_term_map
    let mut filtered_file_term_map = HashMap::new();
    let mut filtered_all_files = HashSet::new();

    for pathbuf in &all_files {
        if let Some(term_map) = file_term_map.get(pathbuf) {
            // Extract unique terms found in the file
            let mut matched_terms: HashSet<usize> = term_map.keys().copied().collect();
            if let Some(required) = required_by_path.get(pathbuf) {
                matched_terms.extend(required);
            }

            // Evaluate the file against the AST, but we pass 'true' for ignore_negatives
            if plan.ast.evaluate(&matched_terms, &plan.term_indices, true) {
                filtered_file_term_map.insert(pathbuf.clone(), term_map.clone());
                filtered_all_files.insert(pathbuf.clone());
            } else if debug_mode {
                eprintln!("DEBUG: Early filtering removed file: {pathbuf:?}");
            }
        } else if debug_mode {
            eprintln!("DEBUG: File {pathbuf:?} not found in file_term_map during early filtering");
        }
    }

    // Replace the original maps with the filtered ones
    file_term_map = filtered_file_term_map;
    all_files = filtered_all_files;

    if debug_mode {
        eprintln!(
            "DEBUG: After early filtering: {} files remain",
            all_files.len()
        );
        eprintln!("DEBUG: all_files after early filtering: {all_files:?}");
    }

    // Lowercase conjunctions around an example may leave only manuals
    // or tests. Retry as prose in the same session and timeout. On a miss,
    // keep the original matches. The retry already carries an intent.
    if let Some(q) = supplemental.as_ref().filter(|q| q.missing(&all_files)) {
        let result = search_pass(
            options,
            roots,
            outline,
            effective_session,
            QueryPass::Expanded((q.intent.clone(), q.text.clone())),
            notes,
        )?;
        if !result.results.is_empty() || all_files.is_empty() {
            return Ok(result);
        }
    }
    // Retry only a genuine pre-pagination miss. A cached page must
    // never broaden the query, and both passes share one timeout.
    if all_files.is_empty() && intent.is_none() && search_filters.is_empty() {
        if let Some(retry) = super::definitions::Intent::retry_example(options) {
            return search_pass(
                options,
                roots,
                outline,
                effective_session,
                QueryPass::Expanded(retry),
                notes,
            );
        }
    }

    let early_filter_duration = early_filter_start.elapsed();
    timings.early_filtering = Some(early_filter_duration);

    if debug_mode {
        eprintln!(
            "DEBUG: Early AST filtering completed in {}",
            format_duration(early_filter_duration)
        );
    }

    let fm_duration = fm_start.elapsed();
    timings.filename_matching = Some(fm_duration);

    if debug_mode && include_filenames {
        eprintln!(
            "DEBUG: Filename matching completed in {}",
            format_duration(fm_duration)
        );
    }

    // Files-only can exit before parsing unless the scan is a shortlist
    // that still needs syntax verification.
    let verify_name = standalone.is_some() || caller_condition.is_some();
    let verify_syntax = receiver.is_some() || verify_name;
    if *files_only && !verify_syntax {
        let paths = all_files
            .into_iter()
            .map(|f| f.to_string_lossy().into_owned())
            .collect();
        let limited = super::file_inventory::limit(paths, options)?;

        // Set total search time
        timings.total_search_time = Some(total_start.elapsed());

        // Print timing information
        print_timings(&timings);

        return Ok(limited);
    }

    let prior = if outline
        && roots.len() == 1
        && !options.exact
        && !options.dry_run
        && !options.lsp
        && queries.len() == 1
        && search_filters.is_empty()
    {
        super::definitions::follow::lookup(path, &all_files, &queries[0], *max_tokens)
    } else {
        None
    };

    // Apply early caching if session is provided - AFTER getting ripgrep results but BEFORE processing
    let ec_start = Instant::now();
    let mut early_skipped_count = 0;
    // Resolve every requested declaration before excluding cached ranges.
    // Otherwise the first page can hide an owner or disambiguating namesake.
    if let Some(session_id) = effective_session.filter(|_| members.is_none()) {
        // Get the raw query string for caching
        let raw_query = if queries.len() > 1 {
            queries.join(" AND ")
        } else {
            queries[0].clone()
        };

        if debug_mode {
            eprintln!(
                "DEBUG: Starting early caching for session: {session_id} with query: {raw_query}"
            );
            // Print cache contents before filtering
            if let Err(e) = cache::debug_print_cache(session_id, &raw_query) {
                eprintln!("Error printing cache: {e}");
            }
        }

        // Filter matched lines using the cache
        let shown = (outline && !*exact && super::definitions::bare_name(raw_query.trim()))
            .then_some(&mut notes.shown_declarations);
        match cache::filter_matched_lines(
            &mut file_term_map,
            session_id,
            &raw_query,
            shown,
            outline.then_some(&mut notes.printed),
        ) {
            Ok(skipped) => {
                if debug_mode {
                    eprintln!("DEBUG: Early caching skipped {skipped} matched lines");
                }
                early_skipped_count = skipped;
            }
            Err(e) => {
                // Log the error but continue without early caching
                eprintln!("Error applying early cache: {e}");
            }
        }

        // Update all_files based on the filtered file_term_map
        // Intersect with existing all_files to preserve filtering
        let cached_files = file_term_map.keys().cloned().collect::<HashSet<_>>();
        all_files = all_files.intersection(&cached_files).cloned().collect();

        if debug_mode {
            eprintln!("DEBUG: all_files after caching: {all_files:?}");
        }
    }

    let ec_duration = ec_start.elapsed();
    timings.early_caching = Some(ec_duration);

    if debug_mode && effective_session.is_some() {
        eprintln!(
            "DEBUG: Early caching completed in {}",
            format_duration(ec_duration)
        );
    }

    // OPTIMIZATION: Early ranking and batch processing
    let early_ranking_start = Instant::now();

    // Step 1: Calculate early scores for all files
    if debug_mode {
        eprintln!(
            "DEBUG: Starting early ranking for {} files...",
            all_files.len()
        );
    }

    // Prepare data for early ranking
    let mut file_matches_vec = Vec::new();
    let mut file_sizes = HashMap::new();

    // Quick estimate of file sizes (in lines) - we'll use a rough estimate for now
    // In production, you might want to cache these or get actual line counts
    for pathbuf in &all_files {
        if let Some(term_map) = file_term_map.get(pathbuf) {
            // Convert HashMap<usize, HashSet<usize>> to HashMap<usize, Vec<usize>>
            let converted_map: HashMap<usize, Vec<usize>> = term_map
                .iter()
                .map(|(&term_idx, line_set)| {
                    let mut lines: Vec<usize> = line_set.iter().copied().collect();
                    lines.sort(); // Sort for deterministic ordering
                    (term_idx, lines)
                })
                .collect();

            file_matches_vec.push((pathbuf.clone(), converted_map));

            // Estimate file size based on matched lines (rough heuristic)
            let max_line = term_map
                .values()
                .flat_map(|lines| lines.iter())
                .max()
                .copied()
                .unwrap_or(100);
            file_sizes.insert(pathbuf.clone(), max_line + 100); // Add buffer for unmatched lines
        }
    }

    // Perform early ranking
    let mut ranked_files = early_ranker::rank_files_for_plan(file_matches_vec, &plan, &file_sizes);

    if collect_paths && early_skipped_count == 0 {
        notes.ranked.extend(
            ranked_files
                .iter()
                .filter(|f| !filename_only.contains(&f.path))
                .take(12)
                .filter_map(|f| f.path.to_str().map(str::to_owned)),
        );
    }
    let early_ranking_duration = early_ranking_start.elapsed();
    timings.early_ranking = Some(early_ranking_duration);
    if debug_mode {
        eprintln!(
            "DEBUG: Early ranking completed in {} - Ranked {} files",
            format_duration(early_ranking_duration),
            ranked_files.len()
        );
    }

    if tracing {
        trace::emit(
            "early",
            ranked_files.iter().map(|r| &r.path).collect::<Vec<_>>(),
        );
    }
    // Step 2: Process files in batches until limits are satisfied
    let rp_start = Instant::now();
    if debug_mode {
        eprintln!("DEBUG: Starting batch processing of top-ranked files...");
    }

    let link_values = outline
        && !*exact
        && !*files_only
        && !options.dry_run
        && !*no_merge
        && options.reranker == "bm25"
        && queries.len() == 1
        && (intent.as_ref().is_some_and(|i| i.question) || queries[0].trim_end().ends_with('?'))
        && !queries[0].contains(['"', '*', '|', '!'])
        && !queries[0].split_whitespace().any(|w| {
            matches!(w, "AND" | "NOT" | "OR")
                || w.starts_with('-') && w.chars().nth(1).is_some_and(char::is_alphabetic)
        })
        && search_filters.is_empty()
        && !super::definitions::asks_for_usage(&queries[0], true)
        && early_skipped_count == 0;
    let scoped_files: HashSet<PathBuf> = if lookup.is_some()
        || supplemental.is_some()
        || link_values
        || (outline && queries.len() == 1 && queries[0].ends_with('?'))
    {
        scoped_files.into_iter().collect()
    } else {
        HashSet::new()
    };
    let cached = effective_session
        .filter(|_| link_values || lookup.is_some() || supplemental.is_some())
        .and_then(|id| cache::SessionCache::load(id, &cache::hash_query(&combined_query)).ok());
    let link_values = link_values
        && cached
            .as_ref()
            .is_none_or(|c| c.block_identifiers.is_empty() && c.coverage.is_empty());
    let carry = behavior_question
        && outline
        && effective_session.is_some()
        && options.max_results.is_some_and(|cap| cap > 1)
        && !options.lsp
        && !options.dry_run
        && !options.files_only;
    notes.use_cues = carry;
    let mut pending = None;
    let selection = if let (Some(list), Some(intent)) = (&members, lookup) {
        list.select(
            intent,
            &ranked_files,
            &plan.term_indices,
            options,
            roots.len() == 1,
        )
        .map(|(mut hits, missing)| {
            // Exclude delivered ranges before applying the next limit. Even
            // an exhausted list is a successful resolution, never a cue to
            // return lexical matches on unrelated owners.
            if let Some(cache) = &cached {
                let original = hits.len();
                hits.retain(|hit| !cache.is_cached(&cache::generate_cache_key(hit)));
                early_skipped_count = original - hits.len();
            }
            notes.unresolved = missing;
            super::definitions::Selection::Ranked(hits)
        })
    } else {
        match (lookup, content_files.as_ref()) {
            (Some(intent), Some(files)) => super::definitions::select(
                intent,
                &ranked_files,
                files,
                &scoped_files,
                roots,
                scoped_options.as_ref().unwrap_or(options),
                outline,
                identifier,
                dotted.as_ref().map(|(_, token)| *token),
                &excluded_members,
                &class_files,
                cached.as_ref().map(|cache| (cache, &mut file_term_map)),
                carry.then_some(&mut pending),
            ),
            (None, None) if outline && search_filters.is_empty() && early_skipped_count == 0 => {
                super::definitions::pair::co_declared(&ranked_files, options)
            }
            _ => None,
        }
    };
    use super::definitions::Selection;
    let mut member_choices = None;
    let mut preferred = None;
    let mut fallback_docs = None;
    let mut type_page = None;
    let mut accessor_files = None;
    let mut deferred_tests = Vec::new();
    let type_lookup = matches!(selection, Some(Selection::Type(_)))
        && identifier
        && original
        && options.max_results.is_none()
        && search_filters.is_empty()
        && !options.files_only
        && !options.dry_run;
    let broad_word = matches!(selection, Some(Selection::BroadWord));
    let receivers = matches!(selection, Some(Selection::Receivers(_)));
    // Preserve lexical uses for an explicit conjunction. The scoped
    // parser only accepts AND between one identifier and one path filter.
    let scoped_preview = original
        && scoped_content
            .as_deref()
            .is_some_and(super::definitions::bare_name)
        && queries[0].split_whitespace().nth(1) == Some("AND")
        && cached
            .as_ref()
            .is_none_or(|c| c.block_identifiers.is_empty() && c.coverage.is_empty());
    let selection = match selection {
        Some(Selection::Ranked(hits)) if scoped_preview && !hits.is_empty() => {
            if outline
                && hits
                    .iter()
                    .any(|h| h.context_role == Some(crate::models::ContextRole::Alternative))
            {
                notes.scoped_name.clone_from(&scoped_content);
                notes.scoped_page = true;
            }
            Some(Selection::Preview(hits))
        }
        other => other,
    };
    let mut related_type = None;
    let preview = receivers
        || matches!(
            selection,
            Some(Selection::Preview(_) | Selection::RelatedType(..))
        );
    let (selection, binding) = match selection {
        Some(Selection::BroadWord) => (None, None),
        Some(Selection::Prefer(hits)) => {
            preferred = Some(hits);
            (None, None)
        }
        Some(Selection::MemberChoices(hits)) => {
            member_choices = Some(hits);
            (None, None)
        }
        Some(Selection::Lexical(docs)) => {
            fallback_docs = Some(docs);
            (None, None)
        }
        Some(Selection::Ranked(hits)) => (Some(hits), None),
        Some(Selection::WithTests(hits, tests)) => {
            deferred_tests = tests;
            (Some(hits), None)
        }
        Some(Selection::WithCallers(hits)) => {
            notes.possible_callers = true;
            (Some(hits), None)
        }
        Some(Selection::RelatedType(name, hits)) => {
            related_type = Some(name);
            type_page = Some(hits);
            (None, None)
        }
        Some(Selection::Accessors(hits, files)) => {
            accessor_files = Some(files);
            type_page = Some(hits);
            (None, None)
        }
        Some(Selection::Type(hits) | Selection::Preview(hits) | Selection::Receivers(hits)) => {
            type_page = Some(hits);
            (None, None)
        }
        Some(Selection::Binding(value)) => {
            // Give the declaration a chance even when callers fill the first batch.
            if let Some(i) = ranked_files.iter().position(|f| f.path == value.file) {
                ranked_files[..=i].rotate_right(1);
            }
            (None, Some(value))
        }
        None => (None, None),
    };
    // Only a verified declaration may replace the literal spelling. Retry
    // an unresolved member under the original session and timeout.
    if members.is_some() && selection.is_none() {
        return search_pass(
            options,
            roots,
            outline,
            effective_session,
            QueryPass::Keywords,
            notes,
        );
    }
    if member_lookup && selection.is_none() {
        let mut literal_notes = SearchNotes::default();
        let literal = search_pass(
            options,
            roots,
            outline,
            effective_session,
            QueryPass::LiteralMember,
            &mut literal_notes,
        )?;
        if scoped_method.is_some()
            && member_choices.is_none()
            && !literal
                .results
                .iter()
                .chain(&literal.skipped_files)
                .any(|r| cpp_source(Path::new(&r.file)))
            && !cached
                .as_ref()
                .is_some_and(|c| c.member_lookup && !c.block_identifiers.is_empty())
        {
            notes.member_lookup = false;
        } else {
            *notes = literal_notes;
            // Preserve actual uses and any paging information, even if a
            // literal block was too large to return. Never refill a cached page.
            if let Some(choices) = member_choices.filter(|_| {
                early_skipped_count == 0
                    && literal.cached_blocks_skipped.unwrap_or_default() == 0
                    && literal.files_skipped_early_termination.unwrap_or_default() == 0
                    && !notes.invalid_query
                    && notes.empty_scope.is_none()
            }) {
                notes.member_choices = choices;
            } else if outline
                && early_skipped_count == 0
                && literal.cached_blocks_skipped.unwrap_or_default() == 0
                && literal.files_skipped_early_termination.unwrap_or_default() == 0
                && roots.len() == 1
                && search_filters.is_empty()
                && cached
                    .as_ref()
                    .is_none_or(|c| c.block_identifiers.is_empty() && c.coverage.is_empty())
            {
                if let Some(methods) = super::definitions::qualified::operands::enclosing(
                    options,
                    &ranked_files,
                    &literal.results,
                ) {
                    notes.preferred_methods = methods;
                }
            }
            return Ok(literal);
        }
    }
    ranked_files.retain(|file| file_term_map.contains_key(&file.path));
    let selection = selection.or_else(|| {
        if !outline
            || binding.is_some()
            || early_skipped_count != 0
            || !search_filters.is_empty()
            || plan.has_required_anywhere
            || !plan.excluded_terms.is_empty()
            || signature.is_some()
        {
            return None;
        }
        super::definitions::local_ops::select(&ranked_files, options, effective_session)
    });
    let mut binding_files = None;
    let selection = if let Some(spans) = spans {
        Some(super::related::direct_callers::excerpts(
            &file_term_map,
            &all_files,
            &spans,
        ))
    } else {
        selection
    };
    let focused = selection.is_some();
    let mut final_results = selection.unwrap_or_default();
    let whole_name = (identifier
        && original
        && !focused
        && preferred.is_none()
        && type_page.is_none()
        && search_filters.is_empty()
        && !excluded_members.is_empty()
        && super::definitions::bare_compound(queries[0].trim()))
    .then(|| queries[0].trim());
    if !focused && search_filters.is_empty() && max_results.is_some() {
        if let Some(methods) = &preferred {
            ranked_files.sort_by_cached_key(|file| {
                !methods.iter().any(|m| Path::new(&m.file) == file.path)
            });
        }
    }

    let scoped_outline = notes.member_lookup && outline && combined_query.contains("::");
    let documentation = |path: &Path| {
        path.extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                ["html", "htm", "md", "markdown"]
                    .iter()
                    .any(|other| ext.eq_ignore_ascii_case(other))
            })
    };
    if !call_sites.is_empty() {
        // Use the number of distinct surviving lines only as a bounded
        // scan priority. A long file cannot grow its advantage indefinitely.
        ranked_files.sort_by_cached_key(|file| {
            let count = call_sites.get(&file.path).map_or(0, |sites| {
                file.match_info
                    .content_matches
                    .values()
                    .flatten()
                    .filter(|n| sites.contains(n))
                    .take(8)
                    .count()
            });
            (
                documentation(&file.path),
                crate::language::is_test_file(&file.path),
                std::cmp::Reverse(count),
            )
        });
    }
    // Quoted alternatives request literal spelling, not alphabetical
    // ranking. Keep the deterministic order from the file scorer through
    // block merging. Individual literal searches use relevance ranking.
    let literal_list = outline
        && original
        && !focused
        && ast_all_exact
        && roots.len() == 1
        && plan.term_indices.len() > 1
        && options.question.is_none()
        && search_filters.is_empty()
        && include_filenames
        && oversized::compound_alternatives(options).is_some();
    if literal_list {
        if let Some((root, _)) = super::search_output::secondary::implementation(options) {
            // Keep documentation and tests competitive when they are
            // the only files mentioning one of the requested names.
            let source = |file: &early_ranker::EarlyRankResult| {
                file.path
                    .to_str()
                    .is_some_and(|path| super::search_output::secondary::source(&root, path))
            };
            let mut covered = HashSet::new();
            for file in ranked_files.iter().filter(|f| source(f)) {
                covered.extend(file.match_info.content_matches.keys().copied());
                if covered.len() == plan.term_indices.len() {
                    break;
                }
            }
            ranked_files.sort_by_cached_key(|file| {
                !source(file)
                    && file
                        .match_info
                        .content_matches
                        .keys()
                        .all(|k| covered.contains(k))
            });
        }
    }
    // A page can fill during the first batch. Apply the same preference
    // here and again after the deterministic sort of literal matches.
    if scoped_outline && !focused {
        ranked_files.sort_by_key(|file| documentation(&file.path));
    }

    // Track granular timing for result processing stages
    let mut total_file_io_time = Duration::new(0, 0);
    let mut total_line_collection_time = Duration::new(0, 0);
    let mut total_ast_parsing_time = Duration::new(0, 0);
    let mut total_block_extraction_time = Duration::new(0, 0);
    let _total_result_building_time = Duration::new(0, 0);

    // Track granular timing for AST parsing sub-steps
    let mut total_ast_parsing_language_init_time = Duration::new(0, 0);
    let mut total_ast_parsing_parser_init_time = Duration::new(0, 0);
    let mut total_ast_parsing_tree_parsing_time = Duration::new(0, 0);
    let mut total_ast_parsing_line_map_building_time = Duration::new(0, 0);

    // Track granular timing for block extraction sub-steps
    let mut total_block_extraction_code_structure_time = Duration::new(0, 0);
    let mut total_block_extraction_filtering_time = Duration::new(0, 0);
    let mut total_block_extraction_result_building_time = Duration::new(0, 0);

    // Track detailed result building timings
    let mut total_term_matching_time = Duration::new(0, 0);
    let mut total_compound_processing_time = Duration::new(0, 0);
    let mut total_line_matching_time = Duration::new(0, 0);
    let mut total_result_creation_time = Duration::new(0, 0);
    let mut total_synchronization_time = Duration::new(0, 0);
    let mut total_uncovered_lines_time = Duration::new(0, 0);

    // Batch processing parameters
    const BATCH_SIZE: usize = 100;
    let estimated_files_needed = early_ranker::estimate_files_needed(
        *max_results,
        *max_tokens,
        250, // Average tokens per result estimate
    );

    // Some files on a continued page still have matches after filtering.
    // Keep them, but reserve a fresh candidate for each alternative that
    // might otherwise be crowded out by revisits. Never exceed one batch.
    let estimated_files_needed = if outline
        && original
        && !focused
        && !*exact
        && matches!(plan.ast, probe_code::search::elastic_query::Expr::Or(..))
        && early_skipped_count != 0
        && !notes.printed.is_empty()
        && max_tokens.is_some()
        && max_results.is_none()
        && estimated_files_needed < BATCH_SIZE
        && ranked_files.len() > estimated_files_needed
    {
        let revisits = ranked_files[..estimated_files_needed]
            .iter()
            .filter_map(|file| file.path.to_str())
            .filter(|path| {
                notes
                    .printed
                    .contains_key(path.strip_prefix("./").unwrap_or(path))
            })
            .count();
        (estimated_files_needed + revisits.min(plan.term_indices.len())).min(BATCH_SIZE)
    } else {
        estimated_files_needed
    };

    let estimated_files_needed = match usage {
        Some(name)
            if !focused
                && estimated_files_needed < BATCH_SIZE
                && ranked_files.len() > estimated_files_needed =>
        {
            let extra = super::search_output::usage::supplement(
                &mut ranked_files[estimated_files_needed..],
                name,
                &combined_query,
                BATCH_SIZE - estimated_files_needed,
            );
            let first = estimated_files_needed + extra;
            first
                + caller_hint.map_or(0, |hint| {
                    super::search_output::usage::owner_candidates(
                        &mut ranked_files[first..],
                        &caller_files,
                        name,
                        hint,
                        BATCH_SIZE - first,
                    )
                })
        }
        _ => estimated_files_needed,
    };

    // Candidate windows cost a few dozen tokens, not a whole function.
    // Limit the extra scan to at most one additional ordinary batch.
    let affordable = |ranked: &[early_ranker::EarlyRankResult], files: usize| {
        let mut remaining = 8 * 1024 * 1024;
        ranked
            .iter()
            .take(files)
            .take_while(|file| {
                let Ok(meta) = std::fs::symlink_metadata(&file.path) else {
                    return false;
                };
                if !meta.is_file() || meta.len() > remaining {
                    return false;
                }
                remaining -= meta.len();
                true
            })
            .count()
    };
    let call_batch = bare_calls.and(*max_tokens).map_or(0, |cap| {
        affordable(
            &ranked_files,
            call_sites.len().min(2 * BATCH_SIZE).min(cap / 48),
        )
    });
    let estimated_files_needed = estimated_files_needed.max(call_batch);
    // BM25 document frequencies must remain stable across display limits.
    // Keep bounded, token-only outline scans on their own admission budget.
    const MIN_SCORING_POOL_FILES: usize = 300;
    // Caller searches use a bounded AST recheck of leading rows. Expanding
    // the lexical pool after qualifier selection pushes those candidates
    // outside the recheck window and loses the requested owner.
    let scoring_pool_files =
        if usage.is_some() || outline && max_results.is_none() && max_tokens.is_some() {
            estimated_files_needed
        } else {
            estimated_files_needed.max(MIN_SCORING_POOL_FILES)
        };
    let mut files_processed = 0;
    let mut batch_number = 0;
    let mut should_continue = !focused;

    // Track total files available for accurate skipped file count
    let total_ranked_files = ranked_files.len();

    // Use the same batch granularity for each display limit.
    let effective_batch_size = BATCH_SIZE.min(scoring_pool_files).max(call_batch);
    // Common stems can fill the entire parsing budget before we see the
    // requested name. Reserve half the first batch for the strongest lexical
    // matches (including other spellings), then prefer possible intact uses.
    if type_lookup
        && !excluded_members.is_empty()
        && ranked_files
            .iter()
            .take(effective_batch_size)
            .filter(|f| !excluded_members.contains(&f.path))
            .take(2)
            .count()
            < 2
    {
        ranked_files.sort_by_cached_key(|f| excluded_members.contains(&f.path));
    } else if whole_name.is_some() && ranked_files.len() > effective_batch_size {
        ranked_files[effective_batch_size / 2..]
            .sort_by_cached_key(|file| excluded_members.contains(&file.path));
    }
    if debug_mode {
        eprintln!(
            "DEBUG: Using batch size {} (BATCH_SIZE={}, estimated_files_needed={})",
            effective_batch_size, BATCH_SIZE, estimated_files_needed
        );
    }

    // Bound concurrent trees and retain rank order for tie breaking and
    // pagination. Debug traces and LSP interactions stay sequential.
    let debug_search = debug_mode || std::env::var("PROBE_DEBUG").as_deref() == Ok("1");
    let width = if debug_search || *lsp {
        1
    } else {
        rayon::current_num_threads().min(4)
    };
    let literals = super::result_ranking::Literals::for_query(&plan, &combined_query);
    let term_pairs: Vec<_> = plan
        .term_indices
        .keys()
        .map(|term| (term.clone(), term.clone()))
        .collect();

    // The file estimate prices whole functions. For literal outlines keep
    // the original batch intact and let the renderer price an extra prefix
    // after compaction. Never sort these hits into the original page.
    use super::search_limiter::{EXACT_TAIL, SITE_TAIL};
    let broad_literal = *exact
        && notes.text_outline
        && original
        && !focused
        && !verify_syntax
        && queries.len() == 1
        && roots.len() == 1
        && !*files_only
        && !*lsp
        && !options.dry_run
        && max_results.is_none()
        && max_bytes.is_none()
        && max_tokens.is_none_or(|cap| cap >= 1024)
        && total_ranked_files > 8;
    let expand_literal = broad_literal
        && max_tokens.is_some()
        && estimated_files_needed == effective_batch_size
        && total_ranked_files > effective_batch_size;
    // Omit the per-block vocabulary only for a pre-ranked expansion
    // window. Diagnostics must not change the order of an ordinary page.
    let rows_only = notes.cli_only && expand_literal && !debug_search && !tracing;
    let mut original_blocks = 0;

    // A page of strings or comments must not hide a late receiver call.
    // Bound extra verification by file count and bytes even on empty pages.
    let scan_end = if verify_syntax {
        let first = scoring_pool_files.min(total_ranked_files);
        first + affordable(&ranked_files[first..], 4 * BATCH_SIZE)
    } else if expand_literal {
        effective_batch_size
            + affordable(
                &ranked_files[effective_batch_size..],
                BATCH_SIZE.min(max_tokens.unwrap_or_default() / 96),
            )
    } else {
        total_ranked_files
    };
    let mut batches = ranked_files[..scan_end].chunks(effective_batch_size);
    let mut recovering = false;
    let mut ranked_checked = 0;
    while should_continue {
        let Some(batch) = batches.next() else {
            break;
        };
        ranked_checked += batch.len();
        batch_number += 1;
        if debug_mode {
            eprintln!(
                "DEBUG: Processing batch {} ({} files)",
                batch_number,
                batch.len()
            );
        }

        let batch_start = Instant::now();
        let mut batch_results = Vec::new();

        // When a popular caller hides a likely declaration beyond the
        // normal first batch, allow two bounded AST checks. Keep every
        // original candidate. Never insert a result on a text hint alone.
        let additional = literal
            .as_ref()
            .filter(|lit| {
                !lit.is_empty() && batch_number == 1 && estimated_files_needed == batch.len()
            })
            .into_iter()
            .flat_map(|lit| lit.additional(&ranked_files[batch.len()..]));
        // A call result can consist of a single statement. Before the
        // renderer adds any siblings it must verify the original file.
        let snapshots = notes.text_outline
            && plan.exact
            && file_term_map.len() <= super::search_output::MAX_NEARBY_SITES
            && super::search_output::exact_name(Some(&plan)).is_some_and(|q| q.ends_with('('));
        let process = |early_rank_result: &early_ranker::EarlyRankResult| {
            let pathbuf = &early_rank_result.path;
            if debug_mode {
                eprintln!(
                    "DEBUG: Processing file: {pathbuf:?} (early score: {:.4})",
                    early_rank_result.score
                );
            }

            // Get the term map for this file
            if let Some(term_map) = file_term_map.get(pathbuf) {
                if debug_mode {
                    eprintln!("DEBUG: Term map for file: {term_map:?}");
                }

                // Gather matched lines - measure line collection time
                let line_collection_start = Instant::now();
                let mut all_lines = HashSet::new();
                for lineset in term_map.values() {
                    all_lines.extend(lineset.iter());
                }
                let line_collection_duration = line_collection_start.elapsed();

                if debug_mode {
                    eprintln!(
                        "DEBUG: Found {} matched lines in file in {}",
                        all_lines.len(),
                        format_duration(line_collection_duration)
                    );
                }

                // Process file with matched lines
                let filename_matched_queries =
                    required_by_path.get(pathbuf).cloned().unwrap_or_default();

                let pparams = FileProcessingParams {
                    path: pathbuf,
                    line_numbers: &all_lines,
                    allow_tests: *allow_tests,
                    term_matches: term_map,
                    num_queries: plan.term_indices.len(),
                    filename_matched_queries,
                    queries_terms: std::slice::from_ref(&term_pairs),
                    preprocessed_queries: None,
                    no_merge: *no_merge,
                    query_plan: &plan,
                    lsp: *lsp,
                };

                if debug_mode {
                    eprintln!(
                        "DEBUG: Processing file with params: {}",
                        pparams.path.display()
                    );
                }

                let mut sites = super::search_output::usage::CallSites::default();
                let mut declarations = Vec::new();
                let mut snapshot = snapshots.then_some(0);
                let result = process_with_calls(
                    &pparams,
                    call_spelling
                        .or_else(|| {
                            usage.filter(|_| caller_condition.is_some() && notes.text_outline)
                        })
                        .map(|callee| (callee, &mut sites)),
                    standalone.as_ref().map(|n| (n, &mut declarations)),
                    usage.zip(caller_condition.as_ref()),
                    rows_only,
                    // Retain the smaller statement on tight pages. A byte
                    // per token is a conservative bound for source text.
                    max_bytes
                        .unwrap_or(2400)
                        .min(max_tokens.unwrap_or(2400))
                        .min(2400),
                    snapshot.as_mut(),
                );
                Some((
                    line_collection_duration,
                    result,
                    sites,
                    declarations,
                    snapshot,
                ))
            } else {
                if debug_mode {
                    eprintln!("DEBUG: ERROR - File {pathbuf:?} not found in file_term_map but was in all_files");
                }
                None
            }
        };

        // Consume every slot in input order, including failed or empty
        // results. Supplemental candidates and serial searches stay lazy.
        let mut prepared = prepare_batch(batch, width, |f| f.match_info.estimated_lines, &process);
        for (i, early_rank_result) in batch.iter().chain(additional).enumerate() {
            if i == batch.len()
                && literal
                    .as_ref()
                    .is_some_and(|lit| batch_results.iter().any(|r| lit.fits(r)))
            {
                break;
            }
            // Serial mode and any supplemental declarations stay lazy.
            let outcome = prepared
                .next()
                .unwrap_or_else(|| process(early_rank_result));
            if let Some((line_collection_duration, result, sites, declarations, snapshot)) = outcome
            {
                total_line_collection_time += line_collection_duration;
                match result {
                    Ok((mut file_res, file_timings)) => {
                        // AST blocks and fallback windows initialize all four
                        // metrics from their distinct terms. Reconcile them
                        // before merging or ranking can supply separate totals.
                        for hit in &mut file_res {
                            if let Some(count) = literals.extracted_count(hit) {
                                hit.block_unique_terms = Some(count);
                                hit.block_total_matches = Some(count);
                                hit.file_unique_terms = Some(count);
                                hit.file_total_matches = Some(count);
                            }
                        }
                        if let Some(hash) = snapshot {
                            notes
                                .call_snapshots
                                .insert(early_rank_result.path.clone(), hash);
                        }
                        if verify_name && !file_res.is_empty() {
                            verified_names += 1;
                            if standalone.is_some() {
                                standalone::prioritize(&mut file_res, &declarations);
                            }
                        }
                        caller_bytes = caller_bytes.saturating_add(sites.source_bytes);
                        if receiver.is_some() {
                            notes.macro_rows += sites.macro_rows;
                            sites.restrict(&mut file_res);
                        }
                        if !sites.calls.is_empty() {
                            invoked.insert(early_rank_result.path.clone(), sites);
                        }
                        // Accumulate granular timings from file processing
                        if let Some(duration) = file_timings.file_io {
                            total_file_io_time += duration;
                        }
                        if let Some(duration) = file_timings.ast_parsing {
                            total_ast_parsing_time += duration;
                        }
                        if let Some(duration) = file_timings.block_extraction {
                            total_block_extraction_time += duration;
                        }

                        // Add the new granular timings for AST parsing sub-steps
                        if let Some(duration) = file_timings.ast_parsing_language_init {
                            total_ast_parsing_language_init_time += duration;
                            if debug_mode {
                                eprintln!(
                                    "DEBUG:     - Language init: {}",
                                    format_duration(duration)
                                );
                            }
                        }
                        if let Some(duration) = file_timings.ast_parsing_parser_init {
                            total_ast_parsing_parser_init_time += duration;
                            if debug_mode {
                                eprintln!(
                                    "DEBUG:     - Parser init: {}",
                                    format_duration(duration)
                                );
                            }
                        }
                        if let Some(duration) = file_timings.ast_parsing_tree_parsing {
                            total_ast_parsing_tree_parsing_time += duration;
                            if debug_mode {
                                eprintln!(
                                    "DEBUG:     - Tree parsing: {}",
                                    format_duration(duration)
                                );
                            }
                        }
                        if let Some(duration) = file_timings.ast_parsing_line_map_building {
                            total_ast_parsing_line_map_building_time += duration;
                            if debug_mode {
                                eprintln!(
                                    "DEBUG:     - Line map building: {}",
                                    format_duration(duration)
                                );
                            }
                        }

                        // Add the new granular timings for block extraction sub-steps
                        if let Some(duration) = file_timings.block_extraction_code_structure {
                            total_block_extraction_code_structure_time += duration;
                            if debug_mode {
                                eprintln!(
                                    "DEBUG:     - Code structure finding: {}",
                                    format_duration(duration)
                                );
                            }
                        }
                        if let Some(duration) = file_timings.block_extraction_filtering {
                            total_block_extraction_filtering_time += duration;
                            if debug_mode {
                                eprintln!("DEBUG:     - Filtering: {}", format_duration(duration));
                            }
                        }
                        if let Some(duration) = file_timings.block_extraction_result_building {
                            total_block_extraction_result_building_time += duration;
                            if debug_mode {
                                eprintln!(
                                    "DEBUG:     - Result building: {}",
                                    format_duration(duration)
                                );
                            }
                        }

                        // Add the detailed result building timings
                        if let Some(duration) = file_timings.result_building_term_matching {
                            total_term_matching_time += duration;
                            if debug_mode {
                                eprintln!(
                                    "DEBUG:     - Term matching: {}",
                                    format_duration(duration)
                                );
                            }
                        }
                        if let Some(duration) = file_timings.result_building_compound_processing {
                            total_compound_processing_time += duration;
                            if debug_mode {
                                eprintln!(
                                    "DEBUG:     - Compound processing: {}",
                                    format_duration(duration)
                                );
                            }
                        }
                        if let Some(duration) = file_timings.result_building_line_matching {
                            total_line_matching_time += duration;
                            if debug_mode {
                                eprintln!(
                                    "DEBUG:     - Line matching: {}",
                                    format_duration(duration)
                                );
                            }
                        }
                        if let Some(duration) = file_timings.result_building_result_creation {
                            total_result_creation_time += duration;
                            if debug_mode {
                                eprintln!(
                                    "DEBUG:     - Result creation: {}",
                                    format_duration(duration)
                                );
                            }
                        }
                        if let Some(duration) = file_timings.result_building_synchronization {
                            total_synchronization_time += duration;
                            if debug_mode {
                                eprintln!(
                                    "DEBUG:     - Synchronization: {}",
                                    format_duration(duration)
                                );
                            }
                        }
                        if let Some(duration) = file_timings.result_building_uncovered_lines {
                            total_uncovered_lines_time += duration;
                            if debug_mode {
                                eprintln!(
                                    "DEBUG:     - Uncovered lines: {}",
                                    format_duration(duration)
                                );
                            }
                        }

                        if debug_mode {
                            eprintln!("DEBUG: Got {} results from file processing", file_res.len());
                            if let Some(duration) = file_timings.file_io {
                                eprintln!("DEBUG:   File I/O time: {}", format_duration(duration));
                            }
                            if let Some(duration) = file_timings.ast_parsing {
                                eprintln!(
                                    "DEBUG:   AST parsing time: {}",
                                    format_duration(duration)
                                );
                            }
                            if let Some(duration) = file_timings.block_extraction {
                                eprintln!(
                                    "DEBUG:   Block extraction time: {}",
                                    format_duration(duration)
                                );
                            }
                            if let Some(duration) = file_timings.block_extraction_result_building {
                                eprintln!(
                                    "DEBUG:   Result building time: {}",
                                    format_duration(duration)
                                );
                            }
                        }
                        if i >= batch.len() {
                            file_res.retain(|r| literal.as_ref().is_some_and(|lit| lit.fits(r)));
                        }
                        if literal_list || broad_literal {
                            file_res.sort_by(|a, b| {
                                (a.lines, &a.node_type, &a.code).cmp(&(
                                    b.lines,
                                    &b.node_type,
                                    &b.code,
                                ))
                            });
                        }
                        batch_results.append(&mut file_res);
                    }
                    Err(e) => {
                        if debug_mode {
                            eprintln!("DEBUG: Error processing file: {e:?}");
                        }
                    }
                }
            }

            files_processed += 1;
        }

        // After processing batch, check if we should continue
        if debug_mode {
            eprintln!(
                "DEBUG: Batch {} completed in {} - Got {} results",
                batch_number,
                format_duration(batch_start.elapsed()),
                batch_results.len()
            );
        }

        if expand_literal && batch_number == 1 {
            // Preserve the first ranked file window ahead of any
            // supplemental files admitted after compaction.
            original_blocks = batch_results.len();
        }
        // Add batch results to final results
        final_results.append(&mut batch_results);

        // Check if we have enough results or files processed
        // Strings and comments can occupy whole batches of plausible
        // receiver matches. Count verified files towards this estimate.
        let useful_files = if receiver.is_some() {
            invoked.len()
        } else if verify_name {
            verified_names
        } else {
            files_processed
        };
        // A whole prefix can disappear during AST filtering, for example
        // Rust #[cfg(test)] functions. Only pay for a second window if
        // the ordinary scan would end with no usable hits. Bound it like
        // receiver verification and count live blocks toward page fill.
        if broad_literal
            && !recovering
            && final_results.is_empty()
            && ranked_checked < total_ranked_files
            && (ranked_checked == scan_end
                || (!expand_literal && useful_files >= scoring_pool_files))
        {
            let rest = &ranked_files[ranked_checked..];
            batches = rest[..affordable(rest, 4 * BATCH_SIZE)].chunks(effective_batch_size);
            recovering = true;
        }
        if recovering {
            if final_results.len() >= estimated_files_needed.min(SITE_TAIL) {
                break;
            }
            continue;
        }
        if expand_literal
            && original_blocks <= SITE_TAIL
            && final_results.len().saturating_sub(original_blocks) < SITE_TAIL
        {
            continue;
        }
        if useful_files >= scoring_pool_files {
            if debug_mode {
                eprintln!(
                    "DEBUG: Stopping batch processing - processed {files_processed} files (scoring pool: {scoring_pool_files})"
                );
            }
            should_continue = false;
        }

        // Also check if we already have way more results than needed.
        // This results-count buffer must scale with scoring_pool_files (files), not directly
        // with max_results, or it reintroduces max_results-dependent reordering: the same
        // "~2.5 results per file" estimate used to size the pool is applied here, so this
        // valve trips around the same file count regardless of --max-results. It still grows
        // for very large --max-results requests via the max_res*2.0 term.
        if let Some(max_res) = max_results {
            let buffered_max_results = ((scoring_pool_files as f64 * 2.5).ceil() as usize)
                .max((*max_res as f64 * 2.0).ceil() as usize); // 2x buffer for safety
            if final_results.len() > buffered_max_results {
                if debug_mode {
                    eprintln!(
                        "DEBUG: Stopping batch processing - have {} results (buffered max_results: {})",
                        final_results.len(),
                        buffered_max_results
                    );
                }
                should_continue = false;
            }
        }
    }

    if recovering && final_results.is_empty() && ranked_checked < total_ranked_files {
        let unchecked = total_ranked_files - ranked_checked;
        anyhow::bail!(
            "Literal scan stopped with {unchecked} unchecked files after filtering. Narrow the search path to check the remaining matches."
        );
    }
    if verify_syntax {
        let unchecked = total_ranked_files.saturating_sub(files_processed);
        if unchecked > 0 && final_results.is_empty() {
            let kind = if receiver.is_some() {
                "Receiver"
            } else {
                "Identifier"
            };
            anyhow::bail!("{kind} scan stopped with {unchecked} unchecked files. Narrow the search path or use --exact for literal occurrences.");
        }
        if *files_only {
            let paths = final_results.into_iter().map(|hit| hit.file).collect();
            let mut limited = super::file_inventory::limit(paths, options)?;
            limited.files_skipped_early_termination = (unchecked > 0).then_some(unchecked);
            return Ok(limited);
        }
    }
    let rp_duration = rp_start.elapsed();
    // Calculate the total time spent on detailed result building operations
    let detailed_result_building_time = total_term_matching_time
        + total_compound_processing_time
        + total_line_matching_time
        + total_result_creation_time
        + total_synchronization_time
        + total_uncovered_lines_time;

    // Calculate the result building time as the remaining time after accounting for other operations
    let accounted_time = total_file_io_time
        + total_line_collection_time
        + total_ast_parsing_time
        + total_block_extraction_time;
    let remaining_time = if rp_duration > accounted_time {
        rp_duration - accounted_time
    } else {
        // Use the sum of detailed timings if available, otherwise fallback to block extraction result building time
        if detailed_result_building_time > Duration::new(0, 0) {
            detailed_result_building_time
        } else {
            total_block_extraction_result_building_time
        }
    };

    timings.result_processing = Some(rp_duration);
    timings.result_processing_file_io = Some(total_file_io_time);
    timings.result_processing_line_collection = Some(total_line_collection_time);
    timings.result_processing_ast_parsing = Some(total_ast_parsing_time);
    timings.result_processing_block_extraction = Some(total_block_extraction_time);
    timings.result_processing_result_building = Some(remaining_time);

    // Set the detailed result building timings
    timings.result_processing_term_matching = Some(total_term_matching_time);
    timings.result_processing_compound_processing = Some(total_compound_processing_time);
    timings.result_processing_line_matching = Some(total_line_matching_time);
    timings.result_processing_result_creation = Some(total_result_creation_time);
    timings.result_processing_synchronization = Some(total_synchronization_time);
    timings.result_processing_uncovered_lines = Some(total_uncovered_lines_time);

    // Set the granular AST parsing sub-step timings
    timings.result_processing_ast_parsing_language_init =
        Some(total_ast_parsing_language_init_time);
    timings.result_processing_ast_parsing_parser_init = Some(total_ast_parsing_parser_init_time);
    timings.result_processing_ast_parsing_tree_parsing = Some(total_ast_parsing_tree_parsing_time);
    timings.result_processing_ast_parsing_line_map_building =
        Some(total_ast_parsing_line_map_building_time);

    // Set the granular block extraction sub-step timings
    timings.result_processing_block_extraction_code_structure =
        Some(total_block_extraction_code_structure_time);
    timings.result_processing_block_extraction_filtering =
        Some(total_block_extraction_filtering_time);
    timings.result_processing_block_extraction_result_building =
        Some(total_block_extraction_result_building_time);

    if debug_mode {
        eprintln!(
            "DEBUG: Result processing completed in {} - Generated {} results",
            format_duration(rp_duration),
            final_results.len()
        );
        eprintln!("DEBUG: Granular result processing timings:");
        eprintln!("DEBUG:   File I/O: {}", format_duration(total_file_io_time));
        eprintln!(
            "DEBUG:   Line collection: {}",
            format_duration(total_line_collection_time)
        );
        eprintln!(
            "DEBUG:   AST parsing: {}",
            format_duration(total_ast_parsing_time)
        );
        eprintln!(
            "DEBUG:     - Language init: {}",
            format_duration(total_ast_parsing_language_init_time)
        );
        eprintln!(
            "DEBUG:     - Parser init: {}",
            format_duration(total_ast_parsing_parser_init_time)
        );
        eprintln!(
            "DEBUG:     - Tree parsing: {}",
            format_duration(total_ast_parsing_tree_parsing_time)
        );
        eprintln!(
            "DEBUG:     - Line map building: {}",
            format_duration(total_ast_parsing_line_map_building_time)
        );
        eprintln!(
            "DEBUG:   Block extraction: {}",
            format_duration(total_block_extraction_time)
        );
        eprintln!(
            "DEBUG:     - Code structure finding: {}",
            format_duration(total_block_extraction_code_structure_time)
        );
        eprintln!(
            "DEBUG:     - Filtering: {}",
            format_duration(total_block_extraction_filtering_time)
        );
        eprintln!(
            "DEBUG:     - Result building: {}",
            format_duration(total_block_extraction_result_building_time)
        );
        eprintln!(
            "DEBUG:   Result building: {}",
            format_duration(remaining_time)
        );
    }
    // Exactness controls matching. Rank ordinary literal searches by
    // relevance too. Definition pages and bounded expansion windows have
    // already selected an order that the renderer must preserve.
    let rr_start = Instant::now();
    let literal_order = *exact || (ast_all_exact && usage.is_none());
    let skip_ranking = focused
        || (literal_order
            && (literal_list
                || expand_literal
                || standalone.is_some()
                || scoped_outline
                || instance));
    if debug_mode && !skip_ranking {
        eprintln!("DEBUG: Starting result ranking...");
    }
    if !skip_ranking {
        let algorithm = match *reranker {
            "lexical" | "definitions" => "bm25",
            other => other,
        };
        // Keep the directive in the cache key, out of BM25 terms.
        let target = usage
            .and_then(|_| combined_query.trim().strip_prefix("caller:"))
            .map(|text| [text.to_owned()]);
        let ranked = target.as_ref().map_or(*queries, |q| q.as_slice());
        rank_candidates(&mut final_results, ranked, algorithm, *question, &plan);

        final_results.sort_by(|a, b| {
            (a.rank.unwrap_or(usize::MAX), &a.file, a.lines).cmp(&(
                b.rank.unwrap_or(usize::MAX),
                &b.file,
                b.lines,
            ))
        });
        if tracing {
            // Broad lexical and pair fallback can prune or localize these
            // blocks. Record their actual order before either operation.
            trace::results("blocks", &final_results);
        }
        if bare_pair && early_skipped_count == 0 {
            pair_fallback::focus(&mut final_results, &queries[0], *allow_tests);
        } else if let Some(value) = binding.as_ref().filter(|_| early_skipped_count == 0) {
            let spelling = scoped_options.as_ref().unwrap_or(options).queries[0].trim();
            binding_files = pair_fallback::single(&mut final_results, spelling, value);
        } else if let Some(intent) = intent.as_ref().filter(|i| i.question) {
            // A retry after a literal example missed can find a compact
            // set of source matches. Ranking that tiny set down to only a
            // file header leaves no executable code for the agent.
            let compact_retry = expanded
                && outline
                && final_results.len() <= 4
                && final_results.iter().all(|r| r.code.len() <= 4096)
                && final_results.first().is_some_and(|r| {
                    r.lines.0 == 1
                        && final_results
                            .iter()
                            .skip(1)
                            .any(|h| h.file == r.file && h.lines.0 > r.lines.1)
                });
            if !compact_retry {
                super::fallback::select(&mut final_results, &intent.terms);
                if let Some(docs) = fallback_docs.as_ref().filter(|_| {
                    !focused
                        && early_skipped_count == 0
                        && search_filters.is_empty()
                        && !plan.has_required_anywhere
                        && plan.excluded_terms.is_empty()
                }) {
                    docs.complete(&mut final_results, intent, options, &scoped_files);
                    super::fallback::guard_caller(&mut final_results, options, &scoped_files);
                }
            }
        }
    } else if !focused {
        if literal_list || expand_literal {
            if let (Some(1), Some(cap)) = (*max_results, *max_tokens) {
                oversized::prefer_readable(&mut final_results, cap);
            }
            for (i, hit) in final_results.iter_mut().enumerate() {
                hit.rank = Some(i + 1);
            }
        } else {
            final_results.sort_by(|a, b| (&a.file, a.lines.0).cmp(&(&b.file, b.lines.0)));
        }
        if standalone.is_some() {
            final_results.sort_by_key(|hit| hit.rank.is_none());
            for (i, hit) in final_results.iter_mut().enumerate() {
                hit.rank = Some(i + 1);
            }
        }
        if scoped_outline {
            final_results.sort_by_key(|r| documentation(Path::new(&r.file)));
            for (i, hit) in final_results.iter_mut().enumerate() {
                hit.rank = Some(i + 1);
            }
        }
        // A copied access can be repeated in many examples. Keep those
        // pageable without letting the directory name decide page one.
        if instance && roots.len() == 1 && !*allow_tests && !final_results.is_empty() {
            if let Some(plan) =
                super::search_output::secondary::Plan::for_implementation(options, &final_results)
            {
                plan.source_first(&mut final_results);
            }
        }
    }

    if let Some(sig) = &signature {
        sig.order(&mut final_results, &ranked_files, options);
    }
    if outline && !skip_ranking && search_filters.is_empty() && early_skipped_count == 0 {
        if let Some(plan) = super::search_output::secondary::Plan::new(options, &final_results) {
            plan.order(&mut final_results);
        }
    }
    // The input size only bounds possible expansion after every candidate
    // file has been checked. An early stop can hide many more mentions.
    let caller_bytes = (files_processed == total_ranked_files).then_some(caller_bytes);
    let mut later_callers = Vec::new();
    if let Some(name) = usage.filter(|_| !skip_ranking) {
        if !invoked.is_empty() || !call_sites.is_empty() {
            let is_site = |hit: &SearchResult| {
                let path = Path::new(&hit.file);
                let sites = if invoked.is_empty() {
                    call_sites.get(path)
                } else {
                    invoked.get(path).map(|file| &file.calls)
                };
                sites.is_some_and(|rows| {
                    hit.matched_lines
                        .iter()
                        .flatten()
                        .any(|offset| rows.contains(&(hit.lines.0 + offset)))
                })
            };
            final_results.sort_by_cached_key(|hit| !is_site(hit));
            let count = final_results.partition_point(is_site);
            // Preserve uncertain syntax alongside recognized calls when
            // the page can afford all of the matches. A lexical hit may
            // be a generic call, a callback or an unsupported language.
            let separate = max_tokens.is_some_and(|cap| {
                super::search_output::usage::crowded(&final_results, cap, caller_bytes)
            });
            if !invoked.is_empty() && count > 0 && separate {
                later_callers = final_results.split_off(count);
            }
            for (i, hit) in final_results.iter_mut().enumerate() {
                hit.rank = Some(i + 1);
            }
        }
        if invoked.is_empty() {
            super::search_output::usage::prefer_calls::<8>(
                &mut final_results,
                name,
                &combined_query,
            );
        }
        if early_skipped_count == 0 {
            if let Some(owner) = page_owner {
                later_callers = super::search_output::usage::named_page(
                    &mut final_results,
                    name,
                    owner,
                    &caller_files,
                );
            }
        }
    }
    if tracing {
        // Definition ranking can abstain even after producing candidates.
        let route = if focused {
            "definitions"
        } else if skip_ranking {
            "exact"
        } else {
            "lexical"
        };
        trace::emit("route", (route, files_processed));
    }
    let rr_duration = rr_start.elapsed();
    timings.result_ranking = Some(rr_duration);

    if debug_mode {
        if skip_ranking {
            eprintln!(
                "DEBUG: Result ranking skipped in {}",
                format_duration(rr_duration)
            );
        } else {
            eprintln!(
                "DEBUG: Result ranking completed in {}",
                format_duration(rr_duration)
            );
        }
    }

    // We'll move the caching step AFTER limiting results
    let mut skipped_count = early_skipped_count;
    if outline
        && !*no_merge
        && search_filters.is_empty()
        && early_skipped_count == 0
        && cached
            .as_ref()
            .is_none_or(|c| c.block_identifiers.is_empty() && c.coverage.is_empty())
    {
        super::definitions::terminal::extend(&mut final_results, options);
    }
    let mut page_size = *max_results;
    if let (Some(q), Some(files)) = (&supplemental, &content_files) {
        if early_skipped_count == 0
            && cached
                .as_ref()
                .is_none_or(|c| c.block_identifiers.is_empty() && c.coverage.is_empty())
            && q.accepts(&final_results)
        {
            // The lexical page already includes matching tests. Its own
            // combine step determines which ones are deferred.
            if let Some(
                Selection::Ranked(ranked)
                | Selection::WithCallers(ranked)
                | Selection::WithTests(ranked, _),
            ) = super::definitions::select(
                &q.intent,
                &ranked_files,
                files,
                &scoped_files,
                roots,
                options,
                outline,
                false,
                None,
                &excluded_members,
                &HashSet::new(),
                None,
                None,
            ) {
                page_size = q.combine(&mut final_results, ranked, options);
            }
        }
    }
    let operation = if outline
        && search_filters.is_empty()
        && early_skipped_count == 0
        && !plan.has_required_anywhere
        && plan.excluded_terms.is_empty()
    {
        super::definitions::lexical::Page::new(options, effective_session, &final_results)
    } else {
        None
    };
    let lexical = operation
        .as_ref()
        .filter(|_| intent.is_none() && final_results.iter().all(|r| r.context_role.is_none()));
    if let Some(size) = lexical
        .as_ref()
        .and_then(|page| page.prioritize(&mut final_results, &ranked_files))
    {
        page_size = Some(size);
    }
    if outline
        && !focused
        && intent.is_none()
        && early_skipped_count == 0
        && search_filters.is_empty()
        && !plan.has_required_anywhere
        && plan.excluded_terms.is_empty()
        && page_size == *max_results
    {
        super::definitions::lexical::neighbors::order(
            options,
            effective_session,
            &mut final_results,
        );
    }
    let can_preview = outline
        && !focused
        && !skip_ranking
        && search_filters.is_empty()
        && early_skipped_count == 0;
    // A lexical batch can stop before a declaration's file or include
    // only part of an overload. Enriching an enclosing block cannot
    // recover a declaration absent from the page.
    let missing = can_preview
        && max_results.is_none()
        && max_bytes.is_none()
        && cached
            .as_ref()
            .is_none_or(|c| c.block_identifiers.is_empty() && c.coverage.is_empty())
        && preferred.as_ref().is_some_and(|methods| {
            methods
                .iter()
                .all(|m| m.context_role == Some(crate::models::ContextRole::Candidate))
                && methods.iter().any(|m| {
                    !final_results.iter().any(|h| {
                        h.file == m.file && h.lines.0 <= m.lines.0 && m.lines.1 <= h.lines.1
                    })
                })
                && max_tokens.is_none_or(|limit| {
                    let used = methods
                        .iter()
                        .map(|m| super::search_tokens::count_block_tokens(&m.code))
                        .sum();
                    super::definitions::lexical::preserves_lead(
                        methods,
                        &final_results,
                        limit.saturating_sub(used),
                    )
                })
        });
    let mut alternatives = super::definitions::lexical::Alternatives::default();
    let declarations = if missing {
        preferred.take()
    } else if can_preview && (lookup.is_none() || broad_word) {
        super::definitions::lexical::declarations(
            options,
            effective_session,
            &ranked_files,
            &final_results,
            &mut alternatives,
        )
    } else {
        None
    };
    // Keep a direct type lookup focused even without a session. Real
    // references stay on this page, and ordinary pagination can still
    // reach the lower-ranked matches on identifier fragments.
    let defer_fragments = type_page.is_some()
        && !focused
        && page_size.is_none()
        && (effective_session.is_some() || (!preview && accessor_files.is_none()));
    let competing = declarations.as_ref().is_some_and(|hits| hits.len() > 1);
    if let Some(mut page) = type_page.filter(|_| !focused).or(declarations) {
        if let Some(spelling) = scoped_content
            .as_deref()
            .filter(|_| scoped_preview && preview)
        {
            super::definitions::lexical::preserve_shared_lines(
                &mut page,
                &mut final_results,
                spelling,
                options,
            );
        }
        final_results.retain(|h| {
            !page
                .iter()
                .any(|p| p.file == h.file && p.lines.0 <= h.lines.0 && h.lines.1 <= p.lines.1)
        });
        // A strong type match can otherwise leave only its own header:
        // nearby stems consume the lexical budget and are then deferred.
        if type_lookup && page_size.is_none() {
            let name = queries[0].trim();
            super::definitions::types::prioritize(&mut final_results, name);
        }
        // Several owners can implement the same method. Keep the
        // verified lead and preserve the broad lexical order behind it
        // when the caller has not limited the number or size of results.
        let retain_order =
            notes.scoped_name.is_some() && max_results.is_none() && max_bytes.is_none();
        if preview && !retain_order && (page_size.is_none() || scoped_preview) {
            let spelling = related_type
                .as_deref()
                .unwrap_or_else(|| scoped_options.as_ref().unwrap_or(options).queries[0].trim());
            if scoped_preview || super::definitions::bare_compound(spelling) {
                // With an explicit count, show literal uses before stems.
                // The continuation keeps the original block coordinates.
                let (mut exact_hits, mut fragments): (Vec<_>, Vec<_>) = final_results
                    .into_iter()
                    .partition(|h| super::definitions::types::mentions(&h.code, spelling));
                // A small fallback can cross the end of a compacted
                // function while matching a line in its omitted body.
                if let Some(owner) = page.first().filter(|h| {
                    scoped_preview
                        && outline
                        && h.context_role == Some(crate::models::ContextRole::Focused)
                }) {
                    let (inside, rest) = fragments.into_iter().partition::<Vec<_>, _>(|hit| {
                        hit.file == owner.file
                            && hit.lines.1.saturating_sub(hit.lines.0) < 32
                            && hit.code.len() <= 2400
                            && hit.matched_lines.iter().flatten().any(|offset| {
                                hit.lines
                                    .0
                                    .checked_add(*offset)
                                    .is_some_and(|n| (owner.lines.0..=owner.lines.1).contains(&n))
                            })
                    });
                    exact_hits.extend(inside);
                    fragments = rest;
                }
                // A single short excerpt in the same file costs less
                // than a continuation when the requested count fits it.
                let finish_here = max_results.is_some_and(|n| n > page.len() + exact_hits.len())
                    && matches!(fragments.as_slice(), [last] if last.code.len() <= 256
                        && page.iter().any(|hit| hit.file == last.file));
                if !finish_here && !fragments.is_empty() {
                    notes.scoped_page = scoped_preview;
                    page_size = Some(
                        page_size
                            .unwrap_or(usize::MAX)
                            .min(page.len() + exact_hits.len()),
                    );
                }
                exact_hits.append(&mut fragments);
                final_results = exact_hits;
            }
            // Leave room for the interface or a visible reassignment.
            // The number of unrelated callers need not scale with the
            // number of types implementing the same operation.
            if receivers && final_results.len() > 2 {
                super::definitions::qualified::operands::prefer_uses(options, &mut final_results);
                page_size = Some(page_size.unwrap_or(usize::MAX).min(page.len() + 2));
            }
        }
        // A real call can help distinguish competing declarations. Keep
        // the first lexical result and leave unambiguous searches alone.
        if competing && final_results.len() > 1 {
            super::search_output::usage::prefer_calls::<32>(
                &mut final_results[1..],
                combined_query.trim(),
                &combined_query,
            );
        }
        // Give each competing definition room for a couple of uses.
        // The remaining lexical matches stay available on later pages.
        if (competing || missing) && page_size.is_none() && final_results.len() > 1 {
            let extra = alternatives.promote(&mut final_results[1..]);
            let keep = extra + page.len().min(3) * 2;
            if keep < final_results.len() {
                page_size = Some(page.len() + keep);
            }
        }
        page.append(&mut final_results);
        final_results = page;
        for (i, hit) in final_results.iter_mut().enumerate() {
            hit.rank = Some(i + 1);
        }
    }
    if let Some(literal) = literal.filter(|_| !focused) {
        literal.order(&mut final_results);
    }
    // A file filter is part of the session key, but it is not part of
    // the identifier used for compacting a hit. Only use the spelling
    // when the filtered inventory resolves to a single source file.
    if original
        && outline
        && !skip_ranking
        && preferred.is_none()
        && page_size == *max_results
        && max_bytes.is_none()
        && max_results.is_none()
        && (!search_filters.file_patterns.is_empty() || !search_filters.exact_filenames.is_empty())
        && scoped_files.len() == 1
        && final_results.first().is_some_and(|first| {
            !crate::language::is_test_file(Path::new(&first.file))
                && final_results
                    .iter()
                    .all(|h| h.file == first.file && h.context_role.is_none())
        })
    {
        if let Some(plain) = &scoped_options {
            let name = plain.queries[0].trim();
            if super::definitions::bare_compound(name) {
                page_size =
                    super::definitions::lexical::scoped_page(plain, &mut final_results, name);
                notes.scoped_page = page_size.is_some();
                notes.scoped_name = Some(name.to_owned());
            }
        }
    }
    if outline && !focused && !skip_ranking && search_filters.is_empty() {
        if preferred.is_none() && early_skipped_count == 0 {
            super::definitions::lexical::references(options, &mut final_results);
        }
        super::definitions::macro_links::promote(&mut final_results, options);
        if let Some(methods) = preferred {
            // The limiter sees whole lexical blocks before the renderer
            // can compact them. An oversized first block stops the page.
            final_results.sort_by_cached_key(|hit| {
                !methods.iter().any(|m| {
                    hit.file == m.file && hit.lines.0 <= m.lines.0 && m.lines.1 <= hit.lines.1
                }) || !super::definitions::fits(&hit.code, options)
            });
            for (i, hit) in final_results.iter_mut().enumerate() {
                hit.rank = Some(i + 1);
            }
            notes.preferred_methods = methods;
        } else if can_preview
            && roots.len() == 1
            && original
            && cached
                .as_ref()
                .is_none_or(|c| c.block_identifiers.is_empty() && c.coverage.is_empty())
        {
            if let Some(methods) = super::definitions::qualified::operands::promote(
                options,
                &ranked_files,
                &mut final_results,
            ) {
                notes.preferred_methods = methods;
            }
        }
    }
    if let Some(name) = whole_name.filter(|_| {
        !skip_ranking
            && notes.preferred_methods.is_empty()
            && binding_files.is_none()
            && final_results.iter().all(|r| r.context_role.is_none())
    }) {
        pair_fallback::prioritize(&mut final_results, name, options, documentation);
    }
    if carry && !final_results.is_empty() && page_size == *max_results {
        let cap = page_size.unwrap_or_default();
        if let Some(hit) = pending {
            // Preserve a full page unchanged, including navigation choices.
            // Revalidate again after a full page rather than bumping a result.
            if !final_results
                .iter()
                .take(cap)
                .any(|r| r.file == hit.file && r.lines.0 <= hit.lines.1 && hit.lines.0 <= r.lines.1)
            {
                if final_results.len() < cap
                    && super::definitions::fits_page(&final_results, None, &hit.code, options)
                {
                    final_results.push(hit);
                } else {
                    notes.pending_support = cached.as_ref().and_then(|c| c.pending_support);
                }
            }
        } else if focused
            && cached
                .as_ref()
                .is_some_and(|c| c.block_identifiers.is_empty())
        {
            // Keep only the first clipped support, before limit_ranked drops
            // unscored hits. A fingerprint is not a pagination receipt.
            if let Some(hit) = final_results.get(cap).filter(|r| {
                r.context_role == Some(crate::models::ContextRole::Support) && cache::cacheable(r)
            }) {
                notes.pending_support = cache::support_key(&hit.file, hit.lines, &hit.code);
            }
        }
    }
    if tracing {
        trace::results("before_limits", &final_results);
    }
    // Keep pagination metadata even without user-provided limits.
    // The outline still reports the caller's original requested cap.
    let compact_calls = notes.text_outline
        && !options.no_merge
        && !options.dry_run
        && bare_calls.is_some_and(|name| {
            !invoked.is_empty()
                && (receiver.is_some()
                    || max_tokens.is_some_and(|cap| {
                        super::search_output::usage::crowded(&final_results, cap, caller_bytes)
                    }))
                && super::search_output::usage::windows(&mut final_results, &invoked, name)
        });
    if !compact_calls && caller_condition.is_some() {
        if let Some(request) = notes.usage.as_mut() {
            // Conditions can live outside a nested call's AST result. Deliver
            // coordinates to the renderer without inventing extra call sites.
            request.conditions = Some(std::sync::Arc::new(
                invoked
                    .iter_mut()
                    .map(|(path, sites)| (path.clone(), std::mem::take(&mut sites.conditions)))
                    .collect(),
            ));
        }
    }
    if receiver.is_some() && compact_calls && max_bytes.is_none() {
        notes.call_owners = Some(std::sync::Arc::new(
            invoked
                .into_iter()
                .map(|(path, sites)| (path, sites.owners))
                .collect(),
        ));
    }
    if (!deferred_tests.is_empty() || !later_callers.is_empty()) && !final_results.is_empty() {
        page_size = Some(final_results.len().min(page_size.unwrap_or(usize::MAX)));
    }
    if qualified_caller.is_some()
        && notes.text_outline
        && !options.dry_run
        && !options.files_only
        && page_size.is_none()
        && max_bytes.is_none()
    {
        notes.direct_summary = super::related::direct_callers::page::fit(
            &mut final_results,
            max_tokens.unwrap_or(super::search_output::DEFAULT_OUTLINE_TOKENS),
            &call_counts,
            &mut notes.direct_lines,
        );
        if max_tokens.is_some() {
            // The layout already priced this many excerpts. A second,
            // implicit result cap would leave gaps before the deferred lines.
            page_size = Some(final_results.len());
        }
    }
    if outline
        && !focused
        && !options.dry_run
        && !options.lsp
        && !options.files_only
        && page_size == *max_results
    {
        if let Some(count) = page_size {
            super::block_merging::reclaim_contained(
                &mut final_results,
                count,
                *max_bytes,
                *max_tokens,
                // Keep single-symbol lookup local to the matched declaration.
                (!*no_merge
                    && !literal_order
                    && plan.term_indices.len() > 1
                    && combined_query.split_whitespace().nth(1).is_some()
                    && standalone.is_none())
                .then_some(merge_threshold.unwrap_or(5)),
            );
        }
    }
    let filtered_results = final_results;

    // Large text replies need a second tokenizer for the delivered page.
    // Overlap its one-time setup with source budgeting on multicore hosts.
    // Only the final rendering decides if and how much to cut.
    if notes.text_outline
        && !options.dry_run
        && !options.files_only
        && !options.lsp
        && options.max_tokens.is_some_and(|limit| {
            let mut bytes = 0usize;
            limit >= 1024
                && filtered_results
                    .iter()
                    .take(page_size.unwrap_or(usize::MAX))
                    .any(|r| {
                        bytes = bytes.saturating_add(r.code.len());
                        bytes > limit
                    })
        })
        && rayon::current_num_threads() > 1
    {
        rayon::spawn(|| {
            let _ = super::context_graph::tokenizer();
        });
    }

    // Apply limits
    let la_start = Instant::now();
    if debug_mode {
        eprintln!("DEBUG: Starting limit application...");
    }

    use super::search_limiter::Deferred;
    // Compact admission applies on every page. The optional surrounding
    // context in notes.instance is specific to the first page.
    notes.literal_outline = outline
        && (*exact
            || qualified_caller.is_some()
            || instance
            || (module_path || scoped_outline) && literal_order)
        && max_tokens.is_some()
        && max_bytes.is_none()
        && !options.files_only
        && !options.dry_run
        && !options.lsp;
    let quoted = outline
        && literal_order
        && !notes.literal_outline
        && oversized::direct_names(options).is_some();
    notes.quoted_outline = quoted || literal_list;
    let deferred = if notes.literal_outline || quoted {
        Deferred::ExactOutline(if broad_literal { SITE_TAIL } else { EXACT_TAIL })
    } else if compact_calls || members.is_some() || signature.is_some() {
        Deferred::Symbol
    } else if literal_order
        || (outline
            && filtered_results
                .first()
                .is_some_and(|hit| hit.rank == Some(usize::MAX))
            && oversized::unscored_alternatives(options))
    {
        Deferred::Exact
    } else {
        Deferred::Ranked
    };
    let available = filtered_results.len();
    let mut limited = if qualified_caller.is_some()
        && notes.text_outline
        && options.dry_run
        && !options.files_only
        && !filtered_results.is_empty()
    {
        let (preview, results) = super::related::direct_callers::page::preview::fit(
            filtered_results,
            options,
            page_size,
        )?;
        if results.results.is_empty() {
            notes.direct_summary = Some(format!(
                "No locations fit the limits. {} direct call lines available. Increase the limits.",
                preview.total
            ));
        }
        notes.direct_preview = Some(preview);
        results
    } else {
        super::search_limiter::limit_ranked(
            filtered_results,
            page_size,
            *max_bytes,
            *max_tokens,
            deferred,
        )
    };
    // A quoted literal keeps substring semantics, including for dotted
    // expressions. On a raw budget miss try the same bounded outline fit
    // as --exact. Leave successful pages and their receipts unchanged.
    if outline
        && original
        && literal_order
        && limited.results.is_empty()
        && !limited.skipped_files.is_empty()
        && oversized::quoted_expression(options, &plan)
    {
        notes.literal_outline = true;
    }
    if outline
        && usage.is_some()
        && !limited.skipped_files.is_empty()
        && oversized::caller_hint(options).is_some()
    {
        notes.literal_outline = true;
    }
    notes.site_outline = broad_literal
        && if max_tokens.is_some() {
            !limited.skipped_files.is_empty()
        } else {
            let budget = super::search_output::DEFAULT_OUTLINE_TOKENS;
            limited.results.len() > budget / 250
                && limited
                    .results
                    .iter()
                    .try_fold(budget * 4, |left, r| left.checked_sub(r.code.len()))
                    .is_none()
        };
    // A result cap can fill the entire page without retaining even one
    // skipped candidate. Count before merging neighboring source blocks.
    notes.more_exact = outline
        && (*exact || qualified_caller.is_some() || notes.quoted_outline)
        && !limited.results.is_empty()
        && (notes.direct_summary.is_some()
            || available > limited.results.len() + limited.skipped_files.len());
    if notes.literal_outline && !limited.results.is_empty() {
        notes.literal_tail = std::mem::take(&mut limited.skipped_files);
    } else if quoted && !limited.results.is_empty() && !limited.skipped_files.is_empty() {
        // Retain bounded supplemental hits separately from the public
        // skipped list. Only advertise matches still omitted after rendering.
        notes.quoted_tail = Some(std::sync::Arc::new(std::mem::take(
            &mut limited.skipped_files,
        )));
    }

    if defer_fragments {
        let spelling = scoped_options.as_ref().unwrap_or(options).queries[0].trim();
        super::definitions::types::defer(&mut limited, spelling, accessor_files);
        notes.type_uses = type_lookup;
    }
    if let Some(page) = &lexical {
        page.defer(&mut limited);
    }
    if !later_callers.is_empty() {
        if notes.literal_outline && !limited.results.is_empty() {
            notes.literal_tail.extend(later_callers);
        } else {
            limited.skipped_files.extend(later_callers);
        }
    }
    if !limited.results.is_empty() {
        limited.skipped_files.extend(deferred_tests);
    }
    // Do not refill the page with lower-ranked fragments from a large
    // file. Source ordering could put those ahead of the use that earned
    // the file its rank and displace it under a downstream output cap.
    if let Some(files) = binding_files {
        let before = limited.results.len();
        limited.results.retain(|hit| files.contains(&hit.file));
        if let Some(limits) = limited
            .limits_applied
            .as_mut()
            .filter(|_| before != limited.results.len())
        {
            limits.total_bytes = limited.results.iter().map(|r| r.code.len()).sum();
            if limits.max_tokens.is_some() {
                limits.total_tokens = limited
                    .results
                    .iter()
                    .map(|r| super::search_tokens::count_block_tokens(&r.code))
                    .sum();
            }
        }
    }

    // Calculate files skipped due to early termination
    let files_skipped_early_termination = if focused {
        0
    } else {
        total_ranked_files.saturating_sub(files_processed)
    };

    // Set the files skipped due to early termination
    limited.files_skipped_early_termination = if files_skipped_early_termination > 0 {
        Some(files_skipped_early_termination)
    } else {
        None
    };

    // Measure limit application timing immediately after limits are applied
    let la_duration = la_start.elapsed();
    timings.limit_application = Some(la_duration);

    if debug_mode {
        eprintln!(
            "DEBUG: Limit application completed in {}",
            format_duration(la_duration)
        );
        if files_skipped_early_termination > 0 {
            eprintln!(
                "DEBUG: Files skipped due to early termination: {files_skipped_early_termination}"
            );
        }
    }

    // Then apply caching AFTER limiting results
    let fc_start = Instant::now();

    if let Some(session_id) = effective_session {
        // Get the raw query string for caching
        let raw_query = if queries.len() > 1 {
            queries.join(" AND ")
        } else {
            queries[0].clone()
        };

        if debug_mode {
            eprintln!(
                "DEBUG: Starting final caching for session: {session_id} with query: {raw_query}"
            );
            eprintln!("DEBUG: Already skipped {early_skipped_count} lines in early caching");
            // Print cache contents before filtering
            if let Err(e) = cache::debug_print_cache(session_id, &raw_query) {
                eprintln!("Error printing cache: {e}");
            }
        }

        // Filter results using the cache - but only to count skipped blocks, not to filter
        match cache::filter_results_with_cache(&limited.results, session_id, &raw_query) {
            Ok((_, cached_skipped)) => {
                if debug_mode {
                    eprintln!("DEBUG: Final caching found {cached_skipped} cached blocks");
                    eprintln!(
                        "DEBUG: Total skipped (early + final): {}",
                        early_skipped_count + cached_skipped
                    );
                }

                skipped_count += cached_skipped;
            }
            Err(e) => {
                // Log the error but continue without caching
                eprintln!("Error checking cache: {e}");
            }
        }

        if !outline {
            if let Err(e) = cache::add_results_to_cache(&limited.results, session_id, &raw_query) {
                eprintln!("Error adding results to cache: {e}");
            }
            if debug_mode {
                eprintln!("DEBUG: Added limited results to cache before merging");
                if let Err(e) = cache::debug_print_cache(session_id, &raw_query) {
                    eprintln!("Error printing updated cache: {e}");
                }
            }
        }
    }

    // Set the cached blocks skipped count
    limited.cached_blocks_skipped = if skipped_count > 0 {
        Some(skipped_count)
    } else {
        None
    };

    let fc_duration = fc_start.elapsed();
    timings.final_caching = Some(fc_duration);

    if debug_mode && effective_session.is_some() {
        eprintln!(
            "DEBUG: Final caching completed in {}",
            format_duration(fc_duration)
        );
    }

    // Even --no-merge deduplicates nested lexical blocks. Prepared
    // excerpts and call windows have different source-coordinate semantics.
    limited.results = super::block_merging::deduplicate_contained_blocks(limited.results);

    // Optional block merging - AFTER initial caching
    let bm_start = Instant::now();
    if debug_mode && !limited.results.is_empty() && !*no_merge {
        eprintln!("DEBUG: Starting block merging...");
    }

    let mut final_results = if !compact_calls
        && !limited.results.is_empty()
        && !*no_merge
        && qualified_caller.is_none()
    {
        let merged = super::block_merging::merge_with_policy(
            limited.results.clone(),
            *merge_threshold,
            outline && merge_threshold.is_none_or(|n| n == 5),
            outline.then_some(&mut notes.disjoint),
        );

        let bm_duration = bm_start.elapsed();
        timings.block_merging = Some(bm_duration);

        if debug_mode {
            eprintln!(
                "DEBUG: Block merging completed in {} - Merged result count: {}",
                format_duration(bm_duration),
                merged.len()
            );
        }

        // Create the merged results
        let merged_results = LimitedSearchResults {
            results: merged.clone(),
            skipped_files: limited.skipped_files,
            limits_applied: limited.limits_applied,
            cached_blocks_skipped: limited.cached_blocks_skipped,
            files_skipped_early_termination: limited.files_skipped_early_termination,
        };

        // Outlines can still drop merged matches during rendering.
        if let Some(session_id) = effective_session.filter(|_| !outline) {
            // Get the raw query string for caching
            let raw_query = if queries.len() > 1 {
                queries.join(" AND ")
            } else {
                queries[0].clone()
            };

            if let Err(e) = cache::add_results_to_cache(&merged, session_id, &raw_query) {
                eprintln!("Error adding merged results to cache: {e}");
            }

            if debug_mode {
                eprintln!("DEBUG: Added merged results to cache after merging");
                // Print cache contents after adding merged results
                if let Err(e) = cache::debug_print_cache(session_id, &raw_query) {
                    eprintln!("Error printing updated cache: {e}");
                }
            }
        }

        merged_results
    } else {
        let bm_duration = bm_start.elapsed();
        timings.block_merging = Some(bm_duration);

        if debug_mode && !*no_merge {
            eprintln!(
                "DEBUG: Block merging skipped (no results or disabled) - {}",
                format_duration(bm_duration)
            );
        }

        limited
    };

    if link_values && skipped_count == 0 && !final_results.results.is_empty() {
        super::definitions::values::append(&mut final_results.results, options, &scoped_files);
    }
    if let Some(page) = operation.filter(|_| skipped_count == 0) {
        page.follow(&mut final_results, &scoped_files, options.allow_tests);
    }
    if let Some(hit) = prior {
        let same = final_results
            .results
            .first()
            .is_some_and(|head| head.file == hit.file && head.lines.0 == hit.lines.0);
        let links = final_results.results.iter().any(|r| r.call_site.is_some());
        if !(same && links) {
            let limited = apply_limits(vec![hit], *max_results, *max_bytes, *max_tokens);
            if !limited.results.is_empty() {
                return Ok(limited);
            }
        }
    }
    // Set total search time
    timings.total_search_time = Some(total_start.elapsed());
    print_timings(&timings);

    Ok(final_results)
}

/// Helper function to search files using structured patterns from a QueryPlan.
/// This function uses ripgrep's optimized search engine for maximum performance
/// and collects matches by term indices. It uses the file_list_cache to get a filtered
/// list of files respecting ignore patterns.
///
/// # Arguments
/// * `root_path` - The base path to search in
/// * `plan` - The parsed query plan
/// * `patterns` - The generated regex patterns with their term indices
/// * `config` - Search configuration options
/// * `search_filters` - File filtering options
pub fn search_with_structured_patterns(
    root_path_str: &Path,
    _plan: &QueryPlan,
    patterns: &[(String, HashSet<usize>)],
    config: &SearchConfig,
    search_filters: &SearchFilters,
) -> Result<HashMap<PathBuf, HashMap<usize, HashSet<usize>>>> {
    scan_source_files(
        &[resolve_root(root_path_str)?],
        patterns,
        config,
        search_filters,
        None,
        None,
        None,
    )
    .map(|(matches, _)| matches)
}

pub(super) type FileMatches = HashMap<PathBuf, HashMap<usize, HashSet<usize>>>;

struct Inventory {
    files: Vec<PathBuf>,
    aliases: HashMap<PathBuf, PathBuf>,
}

impl Inventory {
    fn union(mut files: Vec<PathBuf>) -> Self {
        files.sort_unstable();
        files.dedup();
        let mut aliases = HashMap::new();
        // Walkers follow directory links. Prefer the direct spelling if it
        // passed the filters, otherwise retain one eligible alias. Never add
        // the resolved target as a new path outside the selected inventory.
        if !(cfg!(windows) && crate::path_safety::is_ci_environment()) {
            let mut directories = HashMap::new();
            let mut indirect = HashMap::new();
            for file in &files {
                let (Some(parent), Some(name)) = (file.parent(), file.file_name()) else {
                    continue;
                };
                let Some(real) = directories
                    .entry(parent)
                    .or_insert_with(|| parent.canonicalize().ok())
                else {
                    continue;
                };
                if real == parent {
                    continue;
                }
                let target = real.join(name);
                if files.binary_search(&target).is_ok() {
                    aliases.insert(file.clone(), target);
                } else {
                    let first = indirect.entry(target).or_insert(file);
                    if *first != file {
                        aliases.insert(file.clone(), (*first).clone());
                    }
                }
            }
            files.retain(|f| !aliases.contains_key(f));
        }
        Self { files, aliases }
    }
}

// Imported declarations need not contain query words. Keep the same scope
// as the lexical scan, including filters, without walking the tree again.
fn scan_source_files(
    roots: &[PathBuf],
    patterns: &[(String, HashSet<usize>)],
    config: &SearchConfig,
    search_filters: &SearchFilters,
    marker: Option<(&regex::Regex, usize)>,
    member: Option<(super::ripgrep_searcher::Declaration, usize)>,
    access: Option<(super::instance::Access, usize)>,
) -> Result<(FileMatches, Inventory)> {
    use crate::search::ripgrep_searcher::RipgrepSearcher;

    let debug_mode = std::env::var("DEBUG").unwrap_or_default() == "1";
    let search_start = Instant::now();

    // Step 1: Create pattern matching infrastructure (SIMD, RipgrepSearcher, or RegexSet)
    if debug_mode {
        eprintln!("DEBUG: Starting parallel structured pattern search...");
        eprintln!(
            "DEBUG: Creating pattern matcher from {} patterns",
            patterns.len()
        );
    }

    // Extract just the patterns for matching
    let pattern_strings: Vec<String> = patterns.iter().map(|(p, _)| p.clone()).collect();

    // Try to use SIMD pattern matching first if enabled and patterns are simple enough
    let use_simd = crate::search::simd_pattern_matching::is_simd_pattern_matching_enabled()
        && pattern_strings
            .iter()
            .all(|p| !p.contains(r"\b") && !p.contains("(?i)"));

    let simd_matcher = if use_simd {
        if debug_mode {
            eprintln!(
                "DEBUG: Using SIMD pattern matching for {} patterns",
                pattern_strings.len()
            );
        }
        Some(SimdPatternMatcher::new(
            pattern_strings.clone(),
            SimdPatternConfig {
                case_insensitive: true,
                ..SimdPatternConfig::default()
            },
        ))
    } else {
        if debug_mode {
            eprintln!("DEBUG: Using RipgrepSearcher for complex patterns");
        }
        None
    };

    // Create RipgrepSearcher as fallback when SIMD is not available
    let searcher = if !use_simd && access.is_none() {
        // Format patterns for case-insensitive ripgrep search
        let formatted_patterns: Vec<String> =
            pattern_strings.iter().map(|p| format!("(?i){p}")).collect();
        let mut searcher = RipgrepSearcher::new(&formatted_patterns, true)?;
        if let Some((header, index)) = marker {
            searcher.mark_headers(header, index);
        }
        if let Some((declaration, index)) = member {
            searcher.mark_non_members(declaration, index);
        }
        Some(searcher)
    } else {
        None
    };

    // Create a mapping from pattern index to term indices
    let pattern_to_terms: Vec<HashSet<usize>> =
        patterns.iter().map(|(_, terms)| terms.clone()).collect();

    if debug_mode {
        if use_simd {
            eprintln!("DEBUG: SIMD pattern matcher created successfully");
        } else {
            eprintln!("DEBUG: RipgrepSearcher created successfully with SIMD optimizations");
        }
    }

    // Step 2: Get filtered file list from cache
    if debug_mode {
        eprintln!("DEBUG: Getting filtered file list from cache");
        eprintln!("DEBUG: Custom ignore patterns: {:?}", config.custom_ignores);
    }

    // Apply each walker's filters before taking the union. A common ancestor
    // would include unrequested siblings and change relative path semantics.
    let mut files = Vec::new();
    for root in roots {
        let list = file_list_cache::get_file_list_by_language(
            root,
            config.allow_tests,
            config.custom_ignores,
            config.language,
            config.no_gitignore,
        )?;
        files.extend(
            list.files
                .iter()
                .filter(|file| {
                    let include =
                        search_filters.is_empty() || search_filters.matches_under(file, root);
                    if debug_mode && !include {
                        eprintln!("DEBUG: Filter excluded file: {file:?}");
                    }
                    include
                })
                .cloned(),
        );
    }
    let inventory = if roots.len() > 1 {
        Inventory::union(files)
    } else {
        Inventory {
            files,
            aliases: HashMap::new(),
        }
    };
    let files = &inventory.files;

    if debug_mode {
        eprintln!("DEBUG: Got {} files after filtering", files.len());
        if use_simd {
            eprintln!("DEBUG: Starting parallel file processing with SIMD");
        } else {
            eprintln!("DEBUG: Starting parallel file processing with ripgrep");
        }
    }

    // Step 3: Process files in parallel using either SIMD or ripgrep
    let result = if let Some((access, index)) = access {
        access.scan(files, index, debug_mode)
    } else if use_simd {
        // Use SIMD-based search with deterministic collection
        let simd_matcher = Arc::new(simd_matcher);
        let pattern_to_terms = Arc::new(pattern_to_terms);

        // Sort files for deterministic processing order to fix non-deterministic behavior
        let mut sorted_files = files.clone();
        sorted_files.sort();

        // Collect results in parallel first, then sort for deterministic order
        let results_vec: Vec<_> = sorted_files
            .par_iter()
            .filter_map(|file_path| {
                let simd_matcher = Arc::clone(&simd_matcher);
                let pattern_to_terms = Arc::clone(&pattern_to_terms);

                // Search file with SIMD pattern matching
                match search_file_with_simd(file_path, &simd_matcher, &pattern_to_terms) {
                    Ok(term_map) => {
                        if !term_map.is_empty() {
                            if debug_mode {
                                eprintln!(
                                    "DEBUG: File {:?} matched patterns with {} term indices",
                                    file_path,
                                    term_map.len()
                                );
                            }
                            Some((file_path.clone(), term_map))
                        } else {
                            None
                        }
                    }
                    Err(e) => {
                        if debug_mode {
                            eprintln!("DEBUG: Error searching file {file_path:?}: {e:?}");
                        }
                        None
                    }
                }
            })
            .collect();

        // Convert to BTreeMap for deterministic ordering by file path
        let mut file_term_maps = std::collections::BTreeMap::new();
        for (path, term_map) in results_vec {
            file_term_maps.insert(path, term_map);
        }

        // Convert BTreeMap back to HashMap for compatibility with existing code
        file_term_maps.into_iter().collect::<HashMap<_, _>>()
    } else {
        // Use ripgrep-based search
        searcher
            .as_ref()
            .unwrap()
            .search_files_parallel(files, &pattern_to_terms)?
    };

    let total_duration = search_start.elapsed();

    if debug_mode {
        eprintln!(
            "DEBUG: Parallel ripgrep search completed in {} - Found matches in {} files",
            format_duration(total_duration),
            result.len()
        );
    }

    Ok((result, inventory))
}

/// Helper function to search a file with SIMD pattern matching
/// This function uses SIMD optimizations for fast multi-pattern searching
fn search_file_with_simd(
    file_path: &Path,
    simd_matcher: &Option<SimdPatternMatcher>,
    pattern_to_terms: &[HashSet<usize>],
) -> Result<HashMap<usize, HashSet<usize>>> {
    let mut term_map = HashMap::new();
    let debug_mode = std::env::var("DEBUG").unwrap_or_default() == "1";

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

    // Process each line
    for (line_number, line) in content.lines().enumerate() {
        // Skip lines that are too long
        if line.len() > 2000 {
            if debug_mode {
                eprintln!(
                    "DEBUG: Skipping line {} in file {:?} - line too long ({} characters)",
                    line_number + 1,
                    file_path,
                    line.len()
                );
            }
            continue;
        }

        // Use SIMD pattern matching if available
        if let Some(ref simd_matcher) = simd_matcher {
            if simd_matcher.has_match(line) {
                let simd_matches = simd_matcher.find_all_matches(line);
                for simd_match in simd_matches {
                    let pattern_idx = simd_match.pattern_index;
                    // Add matches for all terms associated with this pattern
                    for &term_idx in &pattern_to_terms[pattern_idx] {
                        term_map
                            .entry(term_idx)
                            .or_insert_with(HashSet::new)
                            .insert(line_number + 1); // Convert to 1-based line numbers
                    }
                }
            }
        }
    }

    Ok(term_map)
}

/// Normalize language aliases to their canonical names
/// This function maps language aliases like "ts" to their canonical names like "typescript"
pub(super) fn normalize_language_alias(lang: &str) -> &str {
    match lang.to_lowercase().as_str() {
        "rs" => "rust",
        "js" | "jsx" => "javascript",
        "ts" | "tsx" => "typescript",
        "py" => "python",
        "h" => "c",
        "cc" | "cxx" | "hpp" | "hxx" => "cpp",
        "rb" => "ruby",
        "cs" => "csharp",
        "sh" => "bash",
        "sol" => "solidity",
        "cr" => "crystal",
        "hs" | "lhs" => "haskell",
        _ => lang, // Return the original language if no alias is found
    }
}

#[cfg(test)]
mod ranked_batch_tests {
    use super::prepare_batch;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn ranked_slots_survive_uneven_work_and_failures() {
        let input: Vec<_> = (0..43usize).collect();
        let visits: Vec<_> = input.iter().map(|_| AtomicUsize::new(0)).collect();
        let result: Vec<_> = prepare_batch(
            &input,
            4,
            |&n| n * 37 % 13,
            |&n| {
                visits[n].fetch_add(1, Ordering::Relaxed);
                (n % 7 != 0).then_some(n * 2)
            },
        )
        .collect();
        assert!(visits.iter().all(|n| n.load(Ordering::Relaxed) == 1));
        assert_eq!(
            result,
            input
                .iter()
                .map(|&n| (n % 7 != 0).then_some(n * 2))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn serial_and_single_file_processing_are_deferred() {
        for (files, width) in [(&[1, 2, 3][..], 1), (&[1][..], 4), (&[][..], 4)] {
            assert_eq!(
                prepare_batch(files, width, |_| unreachable!(), |_| unreachable!()).count(),
                0
            );
        }
    }
}
