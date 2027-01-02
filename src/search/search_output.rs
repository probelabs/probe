use anyhow::Result;
use regex::Regex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use probe_code::language::is_test_file;
use probe_code::models::{ContextRole, SearchLimits, SearchResult};
use probe_code::search::query::QueryPlan;
use probe_code::search::search_tokens::{count_tokens, sum_tokens_with_deduplication};
use probe_code::semantic_context::{
    classify_scope_from_node, classify_text_matches_in_block, extract_owner_symbol_from_source,
    language_name_for_path, leading_comments_from_block, EnclosingCall, EnclosingSymbol,
    ParsedSourceContext, SourceComment, SourceMatch,
};

// A prepared result normally needs no source file. When an exact read
// could duplicate it we need the original text to check each line.
fn partial_targets<'a>(results: &[&'a SearchResult]) -> impl Iterator<Item = &'a str> {
    results
        .first()
        .copied()
        .into_iter()
        .flat_map(|hit| hit.deferred_reads.iter())
        .filter_map(|read| match read {
            crate::models::DeferredRead::Candidate {
                target,
                paired: false,
                reason: "partial body" | "requested",
                ..
            } => Some(target.as_str()),
            _ => None,
        })
}

/// Create a cache of file contents for outline formatters to avoid redundant I/O
pub fn create_file_content_cache(results: &[&SearchResult]) -> HashMap<PathBuf, Arc<String>> {
    outline_cache(results, false, &mut HashMap::new())
}

// Exact extracts read the original file. Changed lines must remain barriers
// even when a test attribute shares its line with production code.
fn mask_rust_tests(path: &Path, content: &str) -> Option<(String, Vec<usize>)> {
    if file_extension(path) != "rs" || !content.contains("test") {
        return None;
    }
    let tree = super::file_processing::source_tree(path, content, "rs", true)?;
    let visible = crate::language::rust::without_test_items(tree.root_node(), content)?;
    let removed = content
        .lines()
        .zip(visible.lines())
        .enumerate()
        .filter_map(|(i, (a, b))| (a != b).then_some(i + 1))
        .collect();
    Some((visible, removed))
}

fn outline_cache(
    results: &[&SearchResult],
    exclude_tests: bool,
    hidden: &mut HashMap<PathBuf, Vec<usize>>,
) -> HashMap<PathBuf, Arc<String>> {
    outline_cache_with_hashes(results, exclude_tests, hidden, None, None)
}

fn outline_cache_with_hashes(
    results: &[&SearchResult],
    exclude_tests: bool,
    hidden: &mut HashMap<PathBuf, Vec<usize>>,
    mut original_hashes: Option<&mut HashMap<PathBuf, String>>,
    mut buffer: Option<&mut delivery::Buffer>,
) -> HashMap<PathBuf, Arc<String>> {
    let mut cache = HashMap::new();

    // Collect unique file paths
    let mut unique_files = std::collections::HashSet::new();
    for result in results {
        if !result.file.is_empty()
            && (!prepared(result) || partial_targets(results).any(|file| file == result.file))
        {
            unique_files.insert(PathBuf::from(&result.file));
        }
    }

    // Read each file once and cache the content
    for file_path in unique_files {
        if let Ok(mut content) = std::fs::read_to_string(&file_path) {
            // Compare the same raw bytes as the parser before masking tests.
            if let Some(out) = buffer.as_deref_mut() {
                out.verify_call_source(&file_path, &content);
            }
            // The outline reconstructs whole rows from disk, including gaps
            // around hits. Apply the same exclusions as lexical search here.
            if exclude_tests {
                if let Some((visible, removed)) = mask_rust_tests(&file_path, &content) {
                    // The rendered text can omit test items. Compare the
                    // unmodified bytes with the file at session commit.
                    if let Some(hashes) = original_hashes.as_deref_mut() {
                        hashes.insert(
                            file_path.clone(),
                            format!("{:x}", md5::compute(content.as_bytes())),
                        );
                    }
                    hidden.insert(file_path.clone(), removed);
                    content = visible;
                }
            }
            cache.insert(file_path, Arc::new(content));
        }
    }

    cache
}

/// Function to format and print search results according to the specified format
pub fn format_and_print_search_results(
    results: &[SearchResult],
    dry_run: bool,
    format: &str,
    query_plan: Option<&QueryPlan>,
    skipped_files: Option<&[SearchResult]>,
    limits: Option<&probe_code::models::SearchLimits>,
) {
    format_and_print_search_results_with_session(
        results,
        dry_run,
        format,
        query_plan,
        skipped_files,
        limits,
        None,
    );
}

/// Format with a public session ID only. For pagination, pair
/// `perform_probe_for_outline` with [`format_and_print_search_results_for_query`]
/// so the renderer and search use the same root.
pub fn format_and_print_search_results_with_session(
    results: &[SearchResult],
    dry_run: bool,
    format: &str,
    query_plan: Option<&QueryPlan>,
    skipped_files: Option<&[SearchResult]>,
    limits: Option<&probe_code::models::SearchLimits>,
    session: Option<&str>,
) -> Option<RenderedOutline> {
    print_results(
        results,
        dry_run,
        format,
        query_plan,
        skipped_files,
        limits,
        session,
        overflow::Paging::default(),
        false,
    )
}

/// An automatic outline may page broad lexical matches by file. Require
/// the original query, since the parsed plan loses explicit OR operators.
pub fn format_and_print_search_results_for_query(
    results: &[SearchResult],
    format: &str,
    query_plan: Option<&QueryPlan>,
    skipped_files: Option<&[SearchResult]>,
    limits: Option<&SearchLimits>,
    options: &super::SearchOptions<'_>,
) -> Option<RenderedOutline> {
    format_and_print_with_candidates(
        results,
        format,
        query_plan,
        skipped_files,
        limits,
        options,
        None,
    )
}

mod continuation;
mod delivery;
mod inventory;
mod repeats;

#[derive(Clone, Copy, PartialEq, Eq)]
enum RenderMode {
    Library,
    Cli,
    Replay,
    Buffered(delivery::Attempt),
}

/// Include the search pass's lexical shortlist when planning optional reads.
impl super::search_runner::SearchPage<'_> {
    /// Preview a marked source row when no full block fits. Never promote an
    /// arbitrary row of a repeated match or a pre-rendered excerpt to a result.
    /// Like the skipped block, the preview stays available for a larger retry.
    pub fn omitted_match(&self, plan: Option<&QueryPlan>) -> Option<(String, Option<String>)> {
        use probe_code::search::elastic_query::Expr;
        fn alternatives(expr: &Expr) -> bool {
            match expr {
                Expr::Term {
                    excluded,
                    required,
                    field,
                    ..
                } => !excluded && !required && field.is_none(),
                Expr::Or(a, b) => alternatives(a) && alternatives(b),
                Expr::And(..) => false,
            }
        }
        let (shown, skipped) = self.blocks();
        let result = skipped.first()?;
        let limits = self.results.limits_applied.as_ref()?;
        let xml = self.format == "outline-xml";
        if !shown.is_empty()
            || !(xml || self.format == "outline")
            || self.options.reranker != "bm25"
            || self.options.exact
            || self.options.files_only
            || !alternatives(&plan?.ast)
        {
            return None;
        }
        if result.context_role.is_some()
            || result.matched_by_filename == Some(true)
            || result.node_type == usage::CALL_WINDOW
            || limits.max_results == Some(0)
        {
            return None;
        }
        let offsets = result.matched_lines.as_ref()?;
        let keywords: Vec<_> = result
            .matched_keywords
            .iter()
            .flatten()
            .map(|term| term.trim_matches('"').to_lowercase())
            .collect();
        // For mixed queries a specific symbol can outweigh a repeated common
        // term. With a tied best score leave the existing compaction policy in charge.
        let mut best = None;
        let mut high = 0;
        for (offset, line) in result.code.lines().enumerate() {
            if offsets.binary_search(&offset).is_err() {
                continue;
            }
            let score = if offsets.len() == 1 {
                1
            } else {
                let lower = line.to_lowercase();
                keywords
                    .iter()
                    .filter(|term| lower.contains(*term))
                    .map(String::len)
                    .sum()
            };
            if score > high {
                best = Some((offset, line));
                high = score;
            } else if score == high {
                best = None;
            }
        }
        let (offset, line) = best?;
        let number = result.lines.0.checked_add(offset)?;
        if number > result.lines.1 {
            return None;
        }
        let location = format!("{}:{number}", result.file);
        if self.options.dry_run {
            return Some((location, None));
        }
        let preview = if xml {
            format!(
                "<file path=\"{}\">\n{number:4} {}\n</file>",
                escape_xml(&result.file),
                escape_xml(line)
            )
        } else {
            format!("{location}  {line}")
        };
        let fits = limits.max_bytes.is_none_or(|max| preview.len() <= max)
            && limits
                .max_tokens
                .is_none_or(|max| count_tokens(&preview) <= max);
        Some((location, fits.then_some(preview)))
    }

    pub fn render(&self, query_plan: Option<&QueryPlan>) -> Option<RenderedOutline> {
        self.render_mode(query_plan, RenderMode::Library)
    }

    /// Offer a verified second page only for ordinary CLI text outlines.
    pub fn render_cli(&self, query_plan: Option<&QueryPlan>) -> Option<RenderedOutline> {
        self.render_mode(query_plan, RenderMode::Cli)
    }

    /// Reconstruct the first page without printing or saving it. Commit only
    /// the ranges the caller actually received, and only after verification.
    pub fn resume(&self, query_plan: Option<&QueryPlan>, token: &str) -> Result<String> {
        self.resume_using(token, || self.render_mode(query_plan, RenderMode::Replay))
    }
    fn resume_using(
        &self,
        token: &str,
        render: impl FnOnce() -> Option<RenderedOutline>,
    ) -> Result<String> {
        anyhow::ensure!(
            self.format == "outline"
                && self.options.session.is_none()
                && !self.options.files_only
                && !self.options.dry_run
                && !self.options.lsp,
            "Repeat the original outline search with unchanged options."
        );
        let page = render()
            .filter(|p| p.continuation().as_deref() == Some(token))
            .ok_or_else(|| anyhow::anyhow!("The first page changed. Repeat the original search with the same options or restart with --session new."))?;
        let id = uuid::Uuid::new_v4().simple().to_string()[..12].to_owned();
        page.commit(&id, &self.options.queries[0])?;
        Ok(id)
    }

    fn render_mode(
        &self,
        query_plan: Option<&QueryPlan>,
        mode: RenderMode,
    ) -> Option<RenderedOutline> {
        let (shown, skipped) = self.blocks();
        format_and_print_with_candidates(
            shown,
            self.format,
            query_plan,
            Some(skipped),
            self.results.limits_applied.as_ref(),
            self.options,
            Some((self, mode)),
        )
    }
}

fn format_and_print_with_candidates(
    results: &[SearchResult],
    format: &str,
    query_plan: Option<&QueryPlan>,
    skipped_files: Option<&[SearchResult]>,
    limits: Option<&SearchLimits>,
    options: &super::SearchOptions<'_>,
    search: Option<(&super::search_runner::SearchPage<'_>, RenderMode)>,
) -> Option<RenderedOutline> {
    let mode = search.map_or(RenderMode::Library, |(_, mode)| mode);
    let search = search.map(|(page, _)| page);
    if options.files_only && matches!(format, "json" | "xml" | "outline-xml") {
        let unchecked = search
            .and_then(|page| page.results.files_skipped_early_termination)
            .unwrap_or_default();
        match inventory::render(
            results,
            skipped_files.unwrap_or_default().len(),
            unchecked,
            format,
            limits,
            options.session,
        ) {
            Ok(body) => print!("{body}"),
            Err(e) => eprintln!("Error formatting file list: {e}"),
        }
        return None;
    }
    let resumable = mode != RenderMode::Library
        && format == "outline"
        && options.session.is_none()
        && !options.dry_run
        && !options.files_only
        && !options.lsp;
    let page_files = !options.dry_run
        && matches!(format, "outline" | "outline-xml")
        && limits.is_none()
        && options.reranker == "bm25"
        && !options.files_only
        && !options.exact
        && options.max_tokens.is_none()
        && options.max_bytes.is_none()
        && options.max_results.is_none()
        && matches!(options.queries, [query] if plain_multiword(query))
        && results.iter().all(|r| r.context_role.is_none());
    // The first page may defer lower-priority matches before the
    // requested limit. Report the caller's cap in machine-readable output.
    let reported = limits.map(|l| SearchLimits {
        max_results: options.max_results,
        ..*l
    });
    // Use the same cache namespace as the search pass for both the
    // renderer's continuation checks and the eventual page receipt.
    let roots = search.map_or(&[][..], |s| s.roots.as_slice());
    let scope = (options.session.is_some() || resumable)
        .then(|| super::cache::SearchScope::for_roots(options, roots));
    let internal = options
        .session
        .zip(scope)
        .map(|(id, scope)| scope.session(id));
    let paging_options = super::SearchOptions {
        session: internal.as_deref(),
        ..*options
    };
    let mut paging = overflow::Paging::new(&paging_options, page_files, results, roots);
    if format == "outline-xml" && results.is_empty() && search.is_some() {
        paging.omitted_preview = search.and_then(|page| page.omitted_match(query_plan)?.1);
    }
    if let Some(scope) = scope.filter(|_| resumable) {
        paging.continuation =
            continuation::Continuation::new(options, scope, mode == RenderMode::Replay);
    }
    if let RenderMode::Buffered(pass) = mode {
        let mut buffer = delivery::Buffer::new(pass);
        if let Some(search) = search {
            buffer.owners.clone_from(&search.notes.call_owners);
            for (path, &hash) in &search.notes.call_snapshots {
                buffer
                    .call_snapshots
                    .insert(path.clone(), delivery::Snapshot::Original(hash));
            }
        }
        paging.continuation.buffer = Some(buffer);
    }
    if let Some(search) = search {
        paging
            .shown_declarations
            .clone_from(&search.notes.shown_declarations);
        paging.direct_lines.clone_from(&search.notes.direct_lines);
        paging.more_quoted = search.quoted_outline()
            && (search.unlisted_exact_matches()
                || search.results.files_skipped_early_termination.unwrap_or(0) > 0);
        paging.use_cues =
            search.notes.use_cues && format == "outline" && mode != RenderMode::Library;
        paging.remember_rows = mode != RenderMode::Library
            && format == "outline"
            // An adapter can truncate stdout before delivering it to the reader.
            && !std::env::var_os("PROBE_SEARCH_NO_FOLD").is_some_and(|v| v == "1")
            && !options.dry_run
            && !options.lsp
            && !options.files_only
            && (mode.replaying() || options.session.is_some() || search.scoped_page());
        if paging.remember_rows {
            paging.printed.clone_from(&search.notes.printed);
        }
        paging.disjoint.clone_from(&search.notes.disjoint);
        if matches!(format, "outline" | "outline-xml")
            && (skipped_files.is_some_and(|tail| !tail.is_empty())
                || search.notes.quoted_tail.is_some())
            && !results.is_empty()
            && results.iter().all(|hit| hit.context_role.is_none())
        {
            paging.direct_names =
                super::search_runner::oversized::direct_names(options).unwrap_or_default();
            paging.exclude_tests = !options.allow_tests;
            paging.quoted_tail.clone_from(&search.notes.quoted_tail);
        }
        paging
            .preferred_methods
            .clone_from(&search.notes.preferred_methods);
        paging.site_outline = search.notes.site_outline;
        paging.usage.clone_from(&search.notes.usage);
        paging.instance.clone_from(&search.notes.instance);
        paging.scoped_name.clone_from(&search.notes.scoped_name);
        if search.notes.member_lookup
            && options.queries[0].contains("::")
            && results.iter().all(|h| h.context_role.is_none())
        {
            paging.qualified_literal =
                Some(options.queries[0].trim().trim_end_matches("()").to_owned());
        }
        paging
            .member_choices
            .clone_from(&search.notes.member_choices);
        paging.unresolved.clone_from(&search.notes.unresolved);
        if let Some(request) = paging.batch.as_mut() {
            request.ranked.clone_from(&search.notes.ranked);
        }
        if let Some(names) = &search.compact_names {
            paging.compact_first = true;
            paging.focus_names(names);
        }
    }
    let mut page = if let Some(preview) = search.and_then(|s| s.notes.direct_preview.as_ref()) {
        let shown = results.len();
        print!("{}", preview.body);
        println!("\nFound {shown} search results");
        println!("Total bytes returned: {}", preview.body.len());
        println!("Total tokens returned: {}", preview.tokens);
        println!(
            "Static direct call lines. Ranges are inclusive. Use probe extract FILE:LINE or probe extract --bounded-lines FILE:START-END."
        );
        if shown < preview.total {
            let more = preview.total - shown;
            if options.session.is_some() {
                println!(
                    "{more} more call lines. Repeat with the returned session ID (--session <ID>)."
                );
            } else {
                println!(
                    "{more} more call lines. Restart with --session new to page through locations."
                );
            }
        }
        RenderedOutline::default()
    } else {
        print_results(
            results,
            options.dry_run,
            format,
            query_plan,
            skipped_files,
            reported.as_ref(),
            options.session,
            paging,
            !options.allow_tests,
        )?
    };
    if search.is_some_and(|s| s.scoped_page()) {
        page.acknowledge_visible_matches(skipped_files.unwrap_or_default());
    }
    page.member_lookup = search.is_some_and(|s| s.notes.member_lookup);
    page.pending_support = search.and_then(|s| s.notes.pending_support);
    if format == "outline"
        && mode != RenderMode::Replay
        && options.session.is_some()
        && search.is_some_and(|s| s.notes.possible_callers)
        && skipped_files.is_none_or(|files| files.is_empty())
        && !page.has_follow_up
        && !page.deferred_matches
        && !page.ranges.is_empty()
    {
        page.continuation.line(format_args!(
            "For possible callers, repeat with the returned session ID (--session <ID>)."
        ));
    }
    // A preview displays every selected range without any source or outline
    // clipping. Page those locations independently of full source requests.
    if options.dry_run && !options.files_only {
        page.ranges = results
            .iter()
            .filter(|r| !r.file.is_empty() && super::cache::cacheable(r))
            .map(|r| (r.file.clone(), r.lines))
            .collect();
    }
    page.scope = scope;
    Some(page)
}

// Explicit syntax and short exploratory queries keep their full output.
fn plain_multiword(query: &str) -> bool {
    let query = query.trim();
    let question = query.ends_with('?');
    let words = query.strip_suffix('?').unwrap_or(query);
    !super::definitions::asks_for_usage(query, question)
        && words
            .chars()
            .all(|c| c.is_alphanumeric() || c.is_whitespace() || c == '_' || question && c == ',')
        && !words.split_whitespace().any(|w| match w {
            "AND" | "OR" | "NOT" => true,
            _ if matches!(
                w.to_ascii_lowercase().as_str(),
                "all" | "every" | "list" | "references"
            ) =>
            {
                true
            }
            "and" | "or" | "not" => !question,
            _ => false,
        })
}

#[allow(clippy::too_many_arguments)]
fn print_results(
    results: &[SearchResult],
    dry_run: bool,
    format: &str,
    query_plan: Option<&QueryPlan>,
    skipped_files: Option<&[SearchResult]>,
    limits: Option<&SearchLimits>,
    session: Option<&str>,
    mut paging: overflow::Paging,
    exclude_tests: bool,
) -> Option<RenderedOutline> {
    let debug_mode = std::env::var("DEBUG").unwrap_or_default() == "1";

    // Give all preview renderers the same locations and zero source cost.
    // Signatures and ownership metadata can also contain source.
    let locations;
    let preview_limits;
    let (results, limits) = if dry_run {
        locations = results
            .iter()
            .map(|hit| SearchResult {
                file: hit.file.clone(),
                lines: hit.lines,
                node_type: hit.node_type.clone(),
                ..Default::default()
            })
            .collect::<Vec<_>>();
        preview_limits = limits.map(|limit| SearchLimits {
            total_bytes: 0,
            total_tokens: 0,
            ..*limit
        });
        (locations.as_slice(), preview_limits.as_ref())
    } else {
        (results, limits)
    };

    // Count valid results (with non-empty file names)
    let valid_results: Vec<&SearchResult> = results.iter().filter(|r| !r.file.is_empty()).collect();

    // Check if terminal supports colors and if output is being piped
    let use_color = match format {
        "color" => colored::control::SHOULD_COLORIZE.should_colorize(),
        _ => false,
    };

    // A file-only match has no source block. Reopening the path here
    // would expand its placeholder line into unrelated source.
    let load_outline = |paging: &mut overflow::Paging| {
        if paging.files_only || dry_run {
            HashMap::new()
        } else {
            outline_cache_with_hashes(
                &valid_results,
                exclude_tests,
                &mut paging.hidden,
                paging.remember_rows.then_some(&mut paging.original_hashes),
                paging.continuation.buffer.as_mut(),
            )
        }
    };
    // Handle different output formats
    match format {
        "color" if use_color => {
            format_and_print_color_results(&valid_results, dry_run, query_plan, debug_mode);
        }
        "json" => {
            let wrapper = json_results(
                &valid_results,
                skipped_files,
                limits,
                session,
                &paging.unresolved,
            );
            match serde_json::to_string_pretty(&wrapper) {
                Ok(body) => println!("{body}"),
                Err(e) => eprintln!("Error formatting JSON: {e}"),
            }
            return None; // Skip the summary output at the end
        }
        "xml" => {
            if let Err(e) =
                format_and_print_xml_results(&valid_results, skipped_files, limits, session)
            {
                eprintln!("Error formatting XML: {e}");
            }
            return None; // Skip the summary output at the end
        }
        "outline" => {
            let file_cache = load_outline(&mut paging);
            return Some(format_and_print_outline_results(
                &valid_results,
                dry_run,
                &file_cache,
                query_plan,
                limits,
                paging,
                session.is_some(),
                skipped_files.unwrap_or_default(),
            ));
        }
        "outline-xml" => {
            let file_cache = load_outline(&mut paging);
            return Some(format_and_print_outline_xml_results(
                &valid_results,
                dry_run,
                &file_cache,
                query_plan,
                skipped_files,
                limits,
                session,
                paging,
            ));
        }
        _ => {
            // Default format (terminal)
            for result in &valid_results {
                let file_path = Path::new(&result.file);
                let extension = file_path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .unwrap_or("");
                let is_full_file = result.node_type == "file";

                if dry_run {
                    // In dry-run mode, only print file names and line numbers
                    if is_full_file {
                        println!("File: {}", result.file);
                    } else {
                        println!(
                            "File: {}, Lines: {}-{}",
                            result.file, result.lines.0, result.lines.1
                        );
                    }
                } else {
                    if let Some(label) = candidate_label(result) {
                        println!("{label}");
                    }
                    // Normal mode with full content or symbol display
                    if is_full_file {
                        println!("File: {}", result.file);
                        println!("```{extension}");
                        println!("{}", result.code);
                        println!("```");
                    } else {
                        println!("File: {}", result.file);
                        println!(
                            "Lines: {start}-{end}",
                            start = result.lines.0,
                            end = result.lines.1
                        );
                        println!("```{extension}");
                        println!("{code}", code = result.code);
                        println!("```");
                    }
                }
                if debug_mode {
                    if let Some(rank) = result.rank {
                        // Add a display order field to show the actual ordering of results
                        eprintln!(
                            "Display Order: {}",
                            results
                                .iter()
                                .position(|r| r.file == result.file && r.lines == result.lines)
                                .unwrap_or(0)
                                + 1
                        );

                        eprintln!("Rank: {rank}");

                        if let Some(score) = result.score {
                            eprintln!("Combined Score: {score:.4}");
                        }

                        // Display the combined score rank if available, otherwise calculate it
                        if let Some(combined_rank) = result.combined_score_rank {
                            eprintln!("Combined Score Rank: {combined_rank}");
                        } else {
                            // Fall back to the old behavior if the field isn't set
                            eprintln!("Combined Score Rank: {rank}");
                        }

                        if let Some(tfidf_score) = result.tfidf_score {
                            eprintln!("TF-IDF Score: {tfidf_score:.4}");
                        }

                        if let Some(tfidf_rank) = result.tfidf_rank {
                            eprintln!("TF-IDF Rank: {tfidf_rank}");
                        }

                        if let Some(bm25_score) = result.bm25_score {
                            // Check if this is actually a BERT score by looking at the rank field
                            // When BERT reranking is used, both score and bm25_score are set to BERT score
                            let is_bert_score =
                                result.score == result.bm25_score && result.score.is_some();
                            if is_bert_score {
                                eprintln!("BERT Score: {bm25_score:.4}");
                            } else {
                                eprintln!("BM25 Score: {bm25_score:.4}");
                            }
                        }

                        if let Some(bm25_rank) = result.bm25_rank {
                            eprintln!("BM25 Rank: {bm25_rank}");
                        }

                        // Display Hybrid 2 score and rank with more prominence
                        if let Some(new_score) = result.new_score {
                            eprintln!("Hybrid 2 Score: {new_score:.4}");
                        }

                        if let Some(hybrid2_rank) = result.hybrid2_rank {
                            eprintln!("Hybrid 2 Rank: {hybrid2_rank}");
                        } else if result.new_score.is_some() {
                            eprintln!("Hybrid 2 Rank: N/A");
                        }

                        if let Some(file_unique_terms) = result.file_unique_terms {
                            eprintln!("File Unique Terms: {file_unique_terms}");
                        }

                        if let Some(file_total_matches) = result.file_total_matches {
                            eprintln!("File Total Matches: {file_total_matches}");
                        }

                        if let Some(file_match_rank) = result.file_match_rank {
                            eprintln!("File Match Rank: {file_match_rank}");
                        }

                        if let Some(block_unique_terms) = result.block_unique_terms {
                            eprintln!("Block Unique Terms: {block_unique_terms}");
                        }

                        if let Some(block_total_matches) = result.block_total_matches {
                            eprintln!("Block Total Matches: {block_total_matches}");
                        }

                        eprintln!("Type: {}", result.node_type);
                    }
                }
            }
        }
    }

    println!("Found {count} search results", count = valid_results.len());

    let total_bytes: usize = valid_results.iter().map(|r| r.code.len()).sum();

    // BATCH TOKENIZATION WITH DEDUPLICATION OPTIMIZATION:
    // Use batch processing with content deduplication for improved performance
    // when multiple identical code blocks need tokenization (common in search results)
    let code_blocks: Vec<&str> = valid_results.iter().map(|r| r.code.as_str()).collect();
    let total_tokens: usize = sum_tokens_with_deduplication(&code_blocks);
    println!("Total bytes returned: {total_bytes}");
    println!("Total tokens returned: {total_tokens}");
    None
}

/// Format and print search results with color highlighting for matching words
fn format_and_print_color_results(
    results: &[&SearchResult],
    dry_run: bool,
    query_plan: Option<&QueryPlan>,
    debug_mode: bool,
) {
    use colored::*;
    use regex::Regex;

    if results.is_empty() {
        println!("No results found.");
        println!();
        println!("💡 Tips to improve your search:");
        println!("  - Try synonyms or related terms (e.g., \"fetch\" instead of \"get\")");
        println!("  - Use broader terms without AND operators");
        println!("  - Check spelling of function/class names");
        println!("  - Remove file type filters to search all files");
        println!(
            "  - Use exact:false (default) for stemming, or exact:true for precise symbol lookup"
        );
        return;
    }

    // Print a header with the number of results
    println!("{}", format!("Found {} results", results.len()).bold());
    println!();

    // Print the results
    for (index, result) in results.iter().enumerate() {
        // Get file extension
        let file_path = Path::new(&result.file);
        let extension = file_path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("");

        // Check if this is a full file or partial file
        let is_full_file = result.node_type == "file";

        // Print result number
        println!(
            "{} {}",
            "Result".bold().blue(),
            format!("#{}", index + 1).bold().blue()
        );

        if let Some(label) = candidate_label(result) {
            println!("{label}");
        }
        // Print the file path and node info with color
        if is_full_file {
            println!(
                "{label} {file}",
                label = "File:".bold().green().yellow(),
                file = result.file
            );
        } else {
            println!(
                "{} {} ({})",
                "File:".bold().green(),
                result.file.yellow(),
                result.node_type.cyan()
            );
            println!(
                "{} {}-{}",
                "Lines:".bold().green(),
                result.lines.0,
                result.lines.1
            );
        }

        // Print additional debug information if in debug mode
        if debug_mode {
            // Print the same debug info that would be shown in standard mode
            if let Some(keywords) = &result.matched_keywords {
                eprintln!("{} {keywords:?}", "Matched Keywords:".bold().green());
            }
            if let Some(score) = result.score {
                eprintln!("{} {score:.4}", "Score:".bold().green());
            }
            if let Some(query_plan) = query_plan {
                eprintln!("{} {query_plan:?}", "Query Plan:".bold().green());
            }
        }

        if dry_run {
            // In dry-run mode, don't print the content
            continue;
        }

        // Determine the language for syntax highlighting
        let language = match extension {
            "rs" => "rust",
            "py" => "python",
            "js" => "javascript",
            "ts" => "typescript",
            "go" => "go",
            "c" | "h" => "c",
            "cpp" | "cc" | "cxx" | "hpp" => "cpp",
            "java" => "java",
            "rb" => "ruby",
            "php" => "php",
            "sh" | "bash" => "bash",
            "qml" => "javascript",
            "sol" => "solidity",
            "cr" => "crystal",
            "md" => "markdown",
            "json" => "json",
            "yaml" | "yml" => "yaml",
            "html" => "html",
            "css" => "css",
            "sql" => "sql",
            "kt" | "kts" => "kotlin",
            "swift" => "swift",
            "scala" => "scala",
            "dart" => "dart",
            "ex" | "exs" => "elixir",
            "hs" | "lhs" => "haskell",
            "clj" => "clojure",
            "lua" => "lua",
            "r" => "r",
            "pl" | "pm" => "perl",
            "proto" => "protobuf",
            _ => "",
        };

        println!("{label}", label = "Code:".bold().magenta());

        // Print the code with syntax highlighting
        if !language.is_empty() {
            println!("{code_block}", code_block = format!("```{language}").cyan());
        } else {
            println!("{code_block}", code_block = "```".cyan());
        }

        // Print code with highlighting
        // Generate patterns from the matched keywords in the search result
        let mut patterns = Vec::new();

        // Use the matched keywords from the search result if available
        if let Some(keywords) = &result.matched_keywords {
            for keyword in keywords {
                // Create a case-insensitive regex for the keyword with word boundaries
                if let Ok(regex) = Regex::new(&format!(r"(?i){}", regex::escape(keyword))) {
                    patterns.push(regex);
                }

                // Also try to match camelCase/PascalCase variations
                if let Ok(regex) = Regex::new(&format!(r"(?i){}", regex::escape(keyword))) {
                    patterns.push(regex);
                }
            }
        }

        // If no patterns were generated, add some default patterns
        if patterns.is_empty() {
            // Use lazily initialized static regexes to avoid recompilation
            lazy_static::lazy_static! {
                static ref STRUCT_REGEX: Regex = Regex::new(r"(?i)struct").unwrap();
                static ref SEARCH_REGEX: Regex = Regex::new(r"(?i)search").unwrap();
                static ref RESULT_REGEX: Regex = Regex::new(r"(?i)result").unwrap();
            }

            patterns.push(STRUCT_REGEX.clone());
            patterns.push(SEARCH_REGEX.clone());
            patterns.push(RESULT_REGEX.clone());
        }

        // Process the code line by line with inline highlighting
        for line in result.code.lines() {
            let mut output_line = String::new();
            let mut last_end = 0;
            let mut matches = Vec::new();

            // Collect all matches from all patterns
            for pattern in &patterns {
                for mat in pattern.find_iter(line) {
                    matches.push((mat.start(), mat.end()));
                }
            }

            // Sort matches by start position
            matches.sort_by_key(|&(start, _)| start);

            // Merge overlapping matches
            let mut merged_matches = Vec::new();
            for (start, end) in matches {
                if let Some((_, prev_end)) = merged_matches.last() {
                    if start <= *prev_end {
                        // Overlapping match, extend the previous one
                        let last_idx = merged_matches.len() - 1;
                        merged_matches[last_idx].1 = end.max(*prev_end);
                        continue;
                    }
                }
                merged_matches.push((start, end));
            }

            // Build the highlighted line
            for &(start, end) in &merged_matches {
                // Add text before the match
                if start > last_end {
                    output_line.push_str(&line[last_end..start]);
                }

                // Add the highlighted match
                let matched_text = &line[start..end];
                output_line.push_str(&matched_text.yellow().bold().to_string());

                last_end = end;
            }

            // Add any remaining text
            if last_end < line.len() {
                output_line.push_str(&line[last_end..]);
            }

            // Print the line (highlighted or original if no matches)
            if !merged_matches.is_empty() {
                println!("{output_line}");
            } else {
                println!("{line}");
            }
        }

        println!();

        // Print a separator between results
        if index < results.len() - 1 {
            println!();
            println!("{separator}", separator = "─".repeat(50).cyan());
            println!();
        }

        if debug_mode {
            if let Some(rank) = result.rank {
                // Add a display order field to show the actual ordering of results
                eprintln!(
                    "Display Order: {}",
                    results
                        .iter()
                        .position(|r| r.file == result.file && r.lines == result.lines)
                        .unwrap_or(0)
                        + 1
                );

                eprintln!("Rank: {rank}");

                if let Some(score) = result.score {
                    eprintln!("Combined Score: {score:.4}");
                }

                // Display the combined score rank if available, otherwise calculate it
                if let Some(combined_rank) = result.combined_score_rank {
                    eprintln!("Combined Score Rank: {combined_rank}");
                } else {
                    // Fall back to the old behavior if the field isn't set
                    eprintln!("Combined Score Rank: {rank}");
                }

                if let Some(tfidf_score) = result.tfidf_score {
                    eprintln!("TF-IDF Score: {tfidf_score:.4}");
                }

                if let Some(tfidf_rank) = result.tfidf_rank {
                    eprintln!("TF-IDF Rank: {tfidf_rank}");
                }

                if let Some(bm25_score) = result.bm25_score {
                    // Check if this is actually a BERT score by looking at the rank field
                    // When BERT reranking is used, both score and bm25_score are set to BERT score
                    let is_bert_score = result.score == result.bm25_score && result.score.is_some();
                    if is_bert_score {
                        eprintln!("BERT Score: {bm25_score:.4}");
                    } else {
                        eprintln!("BM25 Score: {bm25_score:.4}");
                    }
                }

                if let Some(bm25_rank) = result.bm25_rank {
                    eprintln!("BM25 Rank: {bm25_rank}");
                }

                // Display Hybrid 2 score and rank with more prominence
                if let Some(new_score) = result.new_score {
                    eprintln!("Hybrid 2 Score: {new_score:.4}");
                }

                if let Some(hybrid2_rank) = result.hybrid2_rank {
                    eprintln!("Hybrid 2 Rank: {hybrid2_rank}");
                } else if result.new_score.is_some() {
                    eprintln!("Hybrid 2 Rank: N/A");
                }

                if let Some(file_unique_terms) = result.file_unique_terms {
                    eprintln!("File Unique Terms: {file_unique_terms}");
                }

                if let Some(file_total_matches) = result.file_total_matches {
                    eprintln!("File Total Matches: {file_total_matches}");
                }

                if let Some(file_match_rank) = result.file_match_rank {
                    eprintln!("File Match Rank: {file_match_rank}");
                }

                if let Some(block_unique_terms) = result.block_unique_terms {
                    eprintln!("Block Unique Terms: {block_unique_terms}");
                }

                if let Some(block_total_matches) = result.block_total_matches {
                    eprintln!("Block Total Matches: {block_total_matches}");
                }

                eprintln!("Type: {}", result.node_type);
            }
        }
    } // End of for loop

    println!();
    println!("Found {} search results", results.len());

    let code_blocks: Vec<&str> = results.iter().map(|r| r.code.as_str()).collect();
    let total_tokens: usize = sum_tokens_with_deduplication(&code_blocks);
    let total_bytes: usize = results.iter().map(|r| r.code.len()).sum();
    println!("Total bytes returned: {total_bytes}");
    println!("Total tokens returned: {total_tokens}");
}

/// Helper function to escape XML special characters
fn escape_xml(s: &str) -> String {
    s.replace("&", "&amp;")
        .replace("<", "&lt;")
        .replace(">", "&gt;")
        .replace("\"", "&quot;")
        .replace("'", "&apos;")
}

/// Share the JSON schema with file lists, including empty-code metadata.
fn json_results(
    results: &[&SearchResult],
    skipped_files: Option<&[SearchResult]>,
    limits: Option<&probe_code::models::SearchLimits>,
    session: Option<&str>,
    unresolved: &[String],
) -> serde_json::Value {
    // Create a simplified version of the results for JSON output
    #[derive(serde::Serialize)]
    struct JsonResult<'a> {
        file: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        language: Option<&'static str>,
        lines: [usize; 2],
        node_type: &'a str,
        code: &'a str,
        // Structural classification of the block
        scope: &'a str,
        // Whether this result comes from a test file or contains test code
        #[serde(skip_serializing_if = "Option::is_none")]
        is_test: Option<bool>,
        // Whether this result comes from a documentation file
        #[serde(skip_serializing_if = "Option::is_none")]
        is_doc: Option<bool>,
        // Whether this result is a fenced code example in documentation
        #[serde(skip_serializing_if = "Option::is_none")]
        is_example: Option<bool>,
        // The owning symbol name (function, class, method) for this block
        #[serde(skip_serializing_if = "Option::is_none")]
        owner_symbol: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        owner_qualified_symbol: Option<String>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        enclosing_symbols: Vec<EnclosingSymbol>,
        #[serde(skip_serializing_if = "Option::is_none")]
        enclosing_call: Option<EnclosingCall>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        enclosing_calls: Vec<EnclosingCall>,
        // Raw source comments attached at the start of this block.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        leading_comments: Vec<SourceComment>,
        // Classified textual match locations within this returned block.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        matches: Vec<SourceMatch>,
        #[serde(skip_serializing_if = "Option::is_none")]
        context_role: Option<ContextRole>,
        #[serde(skip_serializing_if = "Option::is_none")]
        declaration_only: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        owner_resolution: Option<&'a crate::models::OwnerResolution>,
        // Symbol signature (when symbols flag is used)
        symbol_signature: Option<&'a String>,
        // Include other relevant fields
        matched_keywords: Option<&'a Vec<String>>,
        score: Option<f64>,
        tfidf_score: Option<f64>,
        bm25_score: Option<f64>,
        file_unique_terms: Option<usize>,
        file_total_matches: Option<usize>,
        block_unique_terms: Option<usize>,
        block_total_matches: Option<usize>,
    }

    #[derive(serde::Serialize)]
    struct SkippedFileInfo {
        file: String,
        uniq: usize,
        all: usize,
    }

    let mut parsed_files: HashMap<&Path, Option<ParsedSourceContext>> = HashMap::new();

    let json_results: Vec<JsonResult> = results
        .iter()
        .map(|r| {
            let file_path = Path::new(&r.file);
            let doc = is_doc_file(file_path);
            let fenced_example = doc && is_fenced_example(&r.node_type);

            // Compute is_test: true for real test code, NOT for doc/fenced examples
            let file_is_test = !doc && is_test_file(file_path);
            let code_is_test = !doc && !file_is_test && is_test_code_block(&r.code, &r.node_type);
            let is_test = if file_is_test || code_is_test {
                Some(true)
            } else {
                None
            };

            let scope = classify_scope(
                &r.node_type,
                &r.code,
                doc,
                fenced_example,
                is_test.is_some(),
            );
            let owner_context = if r.code.is_empty() {
                None
            } else {
                let parsed = parsed_files
                    .entry(file_path)
                    .or_insert_with(|| ParsedSourceContext::parse(file_path));
                parsed
                    .as_ref()
                    .and_then(|parsed| parsed.search_owner_context(r.lines.0, r.lines.1, &r.code))
            };
            let leading_comments = leading_comments_from_block(&r.code, r.lines.0);
            let matches = classify_text_matches_in_block(
                &r.code,
                r.lines.0,
                r.matched_keywords.as_ref(),
                &leading_comments,
            );

            JsonResult {
                file: &r.file,
                language: language_name_for_path(file_path),
                lines: [r.lines.0, r.lines.1],
                node_type: &r.node_type,
                code: &r.code,
                context_role: r.context_role,
                declaration_only: crate::language::extensions::declaration_stub(file_path)
                    .then_some(true),
                owner_resolution: r.owner_resolution.as_deref(),
                scope,
                is_test,
                is_doc: if doc { Some(true) } else { None },
                is_example: if fenced_example { Some(true) } else { None },
                owner_symbol: owner_context
                    .as_ref()
                    .and_then(|context| context.symbol.clone())
                    .or_else(|| extract_owner_symbol(&r.code, &r.node_type)),
                owner_qualified_symbol: owner_context
                    .as_ref()
                    .and_then(|context| context.qualified_symbol.clone()),
                enclosing_symbols: owner_context
                    .as_ref()
                    .map(|context| context.enclosing_symbols.clone())
                    .unwrap_or_default(),
                enclosing_call: owner_context
                    .as_ref()
                    .and_then(|context| context.enclosing_call.clone()),
                enclosing_calls: owner_context
                    .as_ref()
                    .map(|context| context.enclosing_calls.clone())
                    .unwrap_or_default(),
                leading_comments,
                matches,
                symbol_signature: r.symbol_signature.as_ref(),
                matched_keywords: r.matched_keywords.as_ref(),
                score: r.score,
                tfidf_score: r.tfidf_score,
                bm25_score: r.bm25_score,
                file_unique_terms: r.file_unique_terms,
                file_total_matches: r.file_total_matches,
                block_unique_terms: r.block_unique_terms,
                block_total_matches: r.block_total_matches,
            }
        })
        .collect();

    // BATCH TOKENIZATION WITH DEDUPLICATION OPTIMIZATION for JSON output:
    // Process all code blocks in batch to leverage content deduplication
    let code_blocks: Vec<&str> = results.iter().map(|r| r.code.as_str()).collect();
    let total_tokens = sum_tokens_with_deduplication(&code_blocks);

    // Process skipped files if provided
    let skipped_file_list: Option<Vec<SkippedFileInfo>> = skipped_files.map(|skipped| {
        use std::collections::HashMap;
        use std::collections::HashSet;

        let mut file_matches: HashMap<String, (HashSet<String>, usize)> = HashMap::new();

        for result in skipped {
            let entry = file_matches
                .entry(result.file.clone())
                .or_insert((HashSet::new(), 0));

            if let Some(keywords) = &result.matched_keywords {
                for keyword in keywords {
                    entry.0.insert(keyword.clone());
                }
            }
            entry.1 += 1;
        }

        let mut list: Vec<SkippedFileInfo> = file_matches
            .into_iter()
            .map(|(file, (unique, total))| SkippedFileInfo {
                file,
                uniq: unique.len(),
                all: total,
            })
            .collect();

        list.sort_by(|a, b| {
            b.uniq
                .cmp(&a.uniq)
                .then(b.all.cmp(&a.all))
                .then(a.file.cmp(&b.file))
        });

        list
    });

    // Create a wrapper object with results and summary
    let mut wrapper = serde_json::json!({
        "results": json_results,
        "summary": {
            "count": results.len(),
            "total_bytes": results.iter().map(|r| r.code.len()).sum::<usize>(),
            "total_tokens": total_tokens,
        },
        "version": probe_code::version::get_version()
    });

    if let Some(id) = session {
        wrapper["session"] = id.into();
    }
    if !unresolved.is_empty() {
        wrapper["unresolved"] = unresolved.into();
    }
    let hints = follow_ups(results);
    if !hints.is_empty() {
        wrapper["follow_ups"] = hints.into();
    }

    // Add limits if provided
    if let Some(limits_data) = limits {
        wrapper["limits"] = serde_json::json!({
            "max_results": limits_data.max_results,
            "max_bytes": limits_data.max_bytes,
            "max_tokens": limits_data.max_tokens,
            "total_bytes": limits_data.total_bytes,
            "total_tokens": limits_data.total_tokens,
        });
    }

    // Add skipped files if provided
    if let Some(skipped_list) = skipped_file_list {
        if !skipped_list.is_empty() {
            wrapper["skipped_files"] = serde_json::json!(skipped_list);
        }
    }

    wrapper
}

/// Check if a file is a documentation/help file based on path and extension.
fn is_doc_file(path: &Path) -> bool {
    let path_str = path.to_string_lossy();

    // Check extension
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        if matches!(ext, "md" | "mdx" | "rst" | "adoc" | "txt") {
            return true;
        }
    }

    // Check directory patterns
    let path_lower = path_str.to_lowercase();
    path_lower.contains("/docs/")
        || path_lower.contains("/doc/")
        || path_lower.contains("/help/")
        || path_lower.contains("/specs/")
        || path_lower.contains("/.proof/")
        || path_lower.contains("/examples/") && path_str.ends_with(".md")
}

/// Check if a node_type represents a fenced code block (Markdown example).
fn is_fenced_example(node_type: &str) -> bool {
    node_type == "fenced_code_block"
        || node_type == "code_block"
        || node_type == "indented_code_block"
}

/// Heuristic check for test-like code blocks based on content patterns.
///
/// This complements `is_test_file()` (which checks file naming) by detecting
/// individual test functions/blocks in files that aren't named as test files
/// (e.g., inline `#[cfg(test)]` modules in Rust, or mixed test/impl files).
fn is_test_code_block(code: &str, node_type: &str) -> bool {
    // Skip pure type/struct declarations that aren't test constructs
    let is_structural_only = node_type == "type_declaration"
        || node_type == "struct_item"
        || node_type == "struct_declaration"
        || node_type == "package_clause"
        || node_type == "import_declaration";

    if is_structural_only {
        return false;
    }

    // Check for common test patterns across languages in the code content.
    // We check the code itself rather than relying only on node_type because
    // comment-attached-to-declaration blocks may have node_type "comment"
    // while the code includes both the comment and its owning test function.
    let first_lines: String = code.lines().take(10).collect::<Vec<_>>().join("\n");

    // Rust: #[test], #[cfg(test)]
    if first_lines.contains("#[test]") || first_lines.contains("#[cfg(test)]") {
        return true;
    }

    // Python: def test_
    if first_lines.contains("def test_") {
        return true;
    }

    // JS/TS: test(...), describe(...), it(...)
    if contains_call_name(&first_lines, "test")
        || contains_call_name(&first_lines, "describe")
        || contains_call_name(&first_lines, "it")
    {
        return true;
    }

    // Go: func Test
    if first_lines.contains("func Test") {
        return true;
    }

    // Java/C#: @Test
    if first_lines.contains("@Test") {
        return true;
    }

    false
}

fn contains_call_name(code: &str, name: &str) -> bool {
    let bytes = code.as_bytes();
    let mut offset = 0;

    while let Some(relative) = code[offset..].find(name) {
        let start = offset + relative;
        let end = start + name.len();
        let before = start.checked_sub(1).map(|index| bytes[index]);
        let after = bytes.get(end).copied();

        let valid_before = before
            .map(|byte| !(byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'))
            .unwrap_or(true);

        if valid_before && after == Some(b'(') {
            return true;
        }

        offset = end;
    }

    false
}

/// Classify the structural scope of a search result block.
///
/// Returns one of: "test", "example", "doc", "function", "declaration", "module", "file"
fn classify_scope<'a>(
    node_type: &str,
    code: &str,
    is_doc: bool,
    is_example: bool,
    is_test: bool,
) -> &'a str {
    let shared_scope = classify_scope_from_node(node_type, code, is_doc, is_example, is_test);
    if shared_scope != "declaration" {
        return shared_scope;
    }

    // Comment blocks attached to functions — check code content for function signature
    if node_type.contains("comment") {
        let has_func = code.contains("func ")
            || code.contains("fn ")
            || code.contains("def ")
            || code.contains("function ")
            || code.contains("test(")
            || code.contains("describe(");
        if has_func {
            return "function";
        }
        return "declaration";
    }

    // Default: treat as declaration
    "declaration"
}

/// Extract the owning symbol name (function, class, method) from code content.
///
/// Returns the first recognizable symbol declaration name, or None.
fn extract_owner_symbol(code: &str, node_type: &str) -> Option<String> {
    // Skip doc-only blocks with no code
    if node_type == "section"
        || node_type == "document"
        || node_type == "paragraph"
        || node_type == "heading"
    {
        return None;
    }

    if let Some(owner) = extract_owner_symbol_from_source(code, node_type) {
        return Some(owner);
    }

    for line in code.lines().take(15) {
        let trimmed = line.trim();

        // Go: func TestName(... or func (r *Recv) MethodName(...
        if let Some(rest) = trimmed.strip_prefix("func ") {
            // Method with receiver: (r *Type) Name(
            if rest.starts_with('(') {
                if let Some(after_recv) = rest.split(')').nth(1) {
                    let name = after_recv.trim().split('(').next().unwrap_or("").trim();
                    if !name.is_empty() {
                        return Some(name.to_string());
                    }
                }
            } else {
                let name = rest.split('(').next().unwrap_or("").trim();
                if !name.is_empty() {
                    return Some(name.to_string());
                }
            }
        }

        // Rust: fn name( or pub fn name( or pub(crate) fn name(
        if let Some(fn_pos) = trimmed.find("fn ") {
            let after_fn = &trimmed[fn_pos + 3..];
            // Only match if "fn" is at start or preceded by whitespace/paren (not part of another word)
            let valid_prefix = fn_pos == 0
                || trimmed
                    .as_bytes()
                    .get(fn_pos - 1)
                    .map_or(false, |&b| b == b' ' || b == b')');
            if valid_prefix {
                let name = after_fn
                    .split(|c: char| c == '(' || c == '<' || c == ' ')
                    .next()
                    .unwrap_or("")
                    .trim();
                if !name.is_empty() {
                    return Some(name.to_string());
                }
            }
        }

        // Python: def name( or class Name(
        if let Some(rest) = trimmed.strip_prefix("def ") {
            let name = rest.split('(').next().unwrap_or("").trim();
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
        if let Some(rest) = trimmed.strip_prefix("class ") {
            let name = rest
                .split(|c: char| c == '(' || c == ':')
                .next()
                .unwrap_or("")
                .trim();
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }

        // JS/TS: function name(, const name =, class Name
        if let Some(rest) = trimmed.strip_prefix("function ") {
            let name = rest.split('(').next().unwrap_or("").trim();
            if !name.is_empty() && name != "*" {
                return Some(name.to_string());
            }
        }
        // async function name(
        if let Some(rest) = trimmed.strip_prefix("async function ") {
            let name = rest.split('(').next().unwrap_or("").trim();
            if !name.is_empty() && name != "*" {
                return Some(name.to_string());
            }
        }
        // export function name(
        if let Some(rest) = trimmed.strip_prefix("export function ") {
            let name = rest.split('(').next().unwrap_or("").trim();
            if !name.is_empty() && name != "*" {
                return Some(name.to_string());
            }
        }
        // export default function name(
        if let Some(rest) = trimmed.strip_prefix("export default function ") {
            let name = rest.split('(').next().unwrap_or("").trim();
            if !name.is_empty() && name != "*" {
                return Some(name.to_string());
            }
        }

        // Java/C#: public void methodName( or class ClassName
        // Look for access modifier + return type + name pattern
        if trimmed.starts_with("public ")
            || trimmed.starts_with("private ")
            || trimmed.starts_with("protected ")
            || trimmed.starts_with("internal ")
        {
            // class/interface declaration
            if trimmed.contains(" class ") || trimmed.contains(" interface ") {
                let keyword = if trimmed.contains(" class ") {
                    " class "
                } else {
                    " interface "
                };
                if let Some(after) = trimmed.split(keyword).nth(1) {
                    let name = after
                        .split(|c: char| c == '{' || c == '(' || c == '<' || c == ' ' || c == ':')
                        .next()
                        .unwrap_or("")
                        .trim();
                    if !name.is_empty() {
                        return Some(name.to_string());
                    }
                }
            }
        }

        // Go type declarations: type Name struct/interface
        if let Some(rest) = trimmed.strip_prefix("type ") {
            let name = rest.split_whitespace().next().unwrap_or("").trim();
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
    }

    None
}

/// Format and print search results in XML format
fn format_and_print_xml_results(
    results: &[&SearchResult],
    skipped_files: Option<&[SearchResult]>,
    limits: Option<&probe_code::models::SearchLimits>,
    session: Option<&str>,
) -> Result<()> {
    println!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>");
    println!("<probe_results>");
    xml_metadata(session, &follow_ups(results));

    for result in results {
        println!("  <result>");
        if let Some(label) = candidate_label(result) {
            println!("    <context>{label}</context>");
        }
        println!("    <file>{}</file>", escape_xml(&result.file));
        println!(
            "    <lines>{start}-{end}</lines>",
            start = result.lines.0,
            end = result.lines.1
        );
        println!(
            "    <node_type>{}</node_type>",
            escape_xml(&result.node_type)
        );

        if let Some(symbol_signature) = &result.symbol_signature {
            println!(
                "    <symbol_signature>{}</symbol_signature>",
                escape_xml(symbol_signature)
            );
        }

        if let Some(keywords) = &result.matched_keywords {
            println!("    <matched_keywords>");
            for keyword in keywords {
                println!("      <keyword>{}</keyword>", escape_xml(keyword));
            }
            println!("    </matched_keywords>");
        }

        if let Some(score) = result.score {
            println!("    <score>{score:.4}</score>");
        }

        if let Some(tfidf_score) = result.tfidf_score {
            println!("    <tfidf_score>{tfidf_score:.4}</tfidf_score>");
        }

        if let Some(bm25_score) = result.bm25_score {
            println!("    <bm25_score>{bm25_score:.4}</bm25_score>");
        }

        if let Some(file_unique_terms) = result.file_unique_terms {
            println!("    <file_unique_terms>{file_unique_terms}</file_unique_terms>");
        }

        if let Some(file_total_matches) = result.file_total_matches {
            println!("    <file_total_matches>{file_total_matches}</file_total_matches>");
        }

        if let Some(block_unique_terms) = result.block_unique_terms {
            println!("    <block_unique_terms>{block_unique_terms}</block_unique_terms>");
        }

        if let Some(block_total_matches) = result.block_total_matches {
            println!("    <block_total_matches>{block_total_matches}</block_total_matches>");
        }

        println!(
            "    <code><![CDATA[{}]]></code>",
            result.code.replace("]]>", "]]]]><![CDATA[>")
        );
        println!("  </result>");
    }

    // Add summary section
    println!("  <summary>");
    println!("    <count>{}</count>", results.len());
    println!(
        "    <total_bytes>{total_bytes}</total_bytes>",
        total_bytes = results.iter().map(|r| r.code.len()).sum::<usize>()
    );
    // BATCH TOKENIZATION WITH DEDUPLICATION OPTIMIZATION for XML output:
    // Process all code blocks in batch to leverage content deduplication
    let code_blocks: Vec<&str> = results.iter().map(|r| r.code.as_str()).collect();
    let total_tokens = sum_tokens_with_deduplication(&code_blocks);

    println!("    <total_tokens>{total_tokens}</total_tokens>");
    println!("  </summary>");

    // Add limits if provided
    if let Some(limits_data) = limits {
        println!("  <limits>");
        if let Some(max_results) = limits_data.max_results {
            println!("    <max_results>{max_results}</max_results>");
        }
        if let Some(max_bytes) = limits_data.max_bytes {
            println!("    <max_bytes>{max_bytes}</max_bytes>");
        }
        if let Some(max_tokens) = limits_data.max_tokens {
            println!("    <max_tokens>{max_tokens}</max_tokens>");
        }
        println!("    <total_bytes>{}</total_bytes>", limits_data.total_bytes);
        println!(
            "    <total_tokens>{}</total_tokens>",
            limits_data.total_tokens
        );
        println!("  </limits>");
    }

    // Add skipped files if provided
    if let Some(skipped) = skipped_files {
        if !skipped.is_empty() {
            use std::collections::HashMap;
            use std::collections::HashSet;

            let mut file_matches: HashMap<String, (HashSet<String>, usize)> = HashMap::new();

            for result in skipped {
                let entry = file_matches
                    .entry(result.file.clone())
                    .or_insert((HashSet::new(), 0));

                if let Some(keywords) = &result.matched_keywords {
                    for keyword in keywords {
                        entry.0.insert(keyword.clone());
                    }
                }
                entry.1 += 1;
            }

            let mut list: Vec<(String, usize, usize)> = file_matches
                .into_iter()
                .map(|(file, (unique, total))| (file, unique.len(), total))
                .collect();

            list.sort_by(|a, b| b.1.cmp(&a.1).then(b.2.cmp(&a.2)).then(a.0.cmp(&b.0)));

            println!("  <skipped_files count=\"{}\">", list.len());
            for (file, unique_matches, total_matches) in list {
                println!("    <file>");
                println!("      <path>{}</path>", escape_xml(&file));
                println!("      <uniq>{unique_matches}</uniq>");
                println!("      <all>{total_matches}</all>");
                println!("    </file>");
            }
            println!("  </skipped_files>");
        }
    }

    println!(
        "  <version>{}</version>",
        probe_code::version::get_version()
    );

    println!("</probe_results>");
    Ok(())
}

mod adjacent;
mod alternatives;
mod branch;
pub(super) mod completion;
pub(super) mod continuity;
mod decision_gaps;
mod decisions;
mod declarations;
mod initializer;
pub(super) use initializer::nearby::SITES as MAX_NEARBY_SITES;
mod invocation;
mod literal;
mod overflow;
pub(super) use literal::{literal_page, type_page};
mod paired_guard;
mod plan;
mod record_inputs;
mod scoped;
pub(super) mod secondary;
mod supplement;
mod terminal;
pub(super) mod usage;
mod value_steps;

use super::definitions::{function_name, FULL_BYTES, FULL_LINES};
use crate::language::factory::get_language_impl;
use crate::language::language_trait::LanguageImpl;
use crate::language::tree_cache::get_or_parse_tree_pooled;
use crate::models::ParentContext;
use std::collections::{BTreeMap, HashSet};
use tree_sitter::{Node, Point, Tree};

fn file_extension(path: &Path) -> &str {
    path.extension().and_then(|ext| ext.to_str()).unwrap_or("")
}

pub(super) fn is_function(kind: &str) -> bool {
    matches!(
        kind,
        "function_item"
            | "function_definition"
            | "method_definition"
            | "function_declaration"
            | "generator_function_declaration"
            | "local_function_statement"
            | "method_declaration"
            | "function"
            | "constructor_declaration"
            | "method"
            | "singleton_method"
            | "func_literal"
            | "function_expression"
            | "arrow_function"
            | "closure_expression"
            | "lambda"
    )
}

// Complete exactly named operations only where the omitted context could
// affect control flow. Even a production declaration may contain a test.
pub(super) fn decision_rows(
    body: Node,
    src: &str,
    lang: &dyn LanguageImpl,
    shown: &HashSet<usize>,
) -> Option<HashSet<usize>> {
    let mut pending = vec![body];
    let mut rows = HashSet::new();
    while let Some(node) = pending.pop() {
        if lang.is_test_node(&node, src.as_bytes()) {
            return None;
        }
        if is_guard(node.kind()) {
            let (lo, hi) = super::support::range(node);
            if super::support::text(node, src)
                .lines()
                .enumerate()
                .any(|(i, line)| {
                    !shown.contains(&(lo + i)) && line.chars().any(char::is_alphanumeric)
                })
            {
                rows.extend(lo..=hi);
            }
        }
        let mut cursor = node.walk();
        pending.extend(node.named_children(&mut cursor));
    }
    if rows.is_empty() {
        return None;
    }
    // Preserve previous anchors. Bridge short gaps around decisions while
    // leaving long runs of unrelated statements compacted.
    let (start, end) = super::support::range(body);
    rows.extend(shown);
    rows.extend([start, end]);
    let mut left = start;
    for right in start + 1..=end {
        if rows.contains(&right) {
            if right - left <= 13 {
                rows.extend(left + 1..right);
            }
            left = right;
        }
    }
    Some(rows)
}

pub(super) fn is_guard(kind: &str) -> bool {
    matches!(
        kind,
        "if_statement"
            | "if_expression"
            | "elif_clause"
            | "else_clause"
            | "if"
            | "elsif"
            | "else"
            | "while_statement"
            | "while_expression"
            | "for_statement"
            | "for_expression"
            | "for_in_statement"
            | "foreach_statement"
            | "loop_statement"
            | "loop_expression"
            | "match_statement"
            | "match_expression"
            | "match_arm"
            | "switch_statement"
            | "switch_entry"
            | "switch_case"
            | "case_clause"
            | "try_statement"
            | "try_expression"
            | "catch_clause"
            | "except_clause"
            | "finally_clause"
    )
}

fn is_comment_node(node: &Node) -> bool {
    matches!(
        node.kind(),
        "comment" | "line_comment" | "block_comment" | "documentation_comment" | "//" | "/*" | "*/"
    )
}

// A node ending at column zero ends just before that line (e.g. a Rust doc comment).
fn end_line(node: Node) -> usize {
    let end = node.end_position();
    (end.row + usize::from(end.column != 0)).max(node.start_position().row + 1)
}

// An unbraced body can start at its first statement, with comments and
// blank lines between it and the signature. Keep the last syntactic sibling
// (including punctuation and multiline parameters) in both outline paths.
pub(super) fn signature_tail<'a>(node: Node<'a>, body: Node<'a>) -> Option<Node<'a>> {
    // A block can start at the newline preceding its delimiter.
    if let Some(token) = body
        .child(0)
        .filter(|t| !t.is_named() && matches!(t.kind(), "=>" | ":" | "then" | "do"))
    {
        return Some(token);
    }
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .take_while(|child| child.end_byte() <= body.start_byte())
        .filter(|child| !is_comment_node(child))
        .last()
}

/// Use the actual body boundary. Looking for ')' or '{' loses Rust where clauses
/// and stops inside default arguments, destructuring patterns and multiline tests.
pub(super) fn header_end(node: Node, source: &[u8]) -> usize {
    let first = node.start_position().row + 1;
    if node.kind() == "match_arm" {
        return node.child_by_field_name("pattern").map_or(first, end_line);
    }
    if node.kind() == "template_declaration" {
        return node
            .child_by_field_name("parameters")
            .map_or(first, end_line);
    }
    if !is_function(node.kind()) && !is_guard(node.kind()) {
        return first;
    }
    let body = node
        .child_by_field_name("consequence")
        .or_else(|| node.child_by_field_name("body"));
    if let Some(body) = body {
        let start = body.start_position().row;
        // Some grammars put the opening delimiter inside the body.
        if source.get(body.start_byte()) == Some(&b'{') {
            return start + 1;
        }
        if let Some(last) = signature_tail(node, body) {
            return end_line(last);
        }
        return first.max(start);
    }
    node.child_by_field_name("condition")
        .map_or(first, end_line)
}

/// One shared ancestor chain per subtree, even if thousands of rows match.
/// Parent indices also avoid repeated tree-sitter walks from the root.
struct OutlineNode<'a> {
    node: Node<'a>,
    parent: Option<usize>,
    depth: usize,
}

#[derive(Default)]
struct OutlinePaths<'a> {
    nodes: Vec<OutlineNode<'a>>,
    deepest: HashMap<usize, usize>,
}

impl<'a> OutlinePaths<'a> {
    /// A tree cursor visits start and end positions in source order. Finish
    /// each requested row once we pass it. Nodes sharing the boundary row
    /// still compete on depth, with the first node winning ties.
    fn advance(&mut self, pending: &mut &[usize], row: usize, current: Option<usize>) {
        while let Some(&line) = pending.first() {
            if line > row {
                break;
            }
            if let Some(id) = current {
                let depth = self.nodes[id].depth;
                let previous = self.deepest.get(&line).map_or(0, |&i| self.nodes[i].depth);
                if depth > previous {
                    self.deepest.insert(line, id);
                }
            }
            if line == row {
                break;
            }
            *pending = &pending[1..];
        }
    }

    fn ancestors(&self, start: Option<usize>) -> impl Iterator<Item = usize> + '_ {
        std::iter::successors(start, |&id| self.nodes[id].parent)
    }
}

struct OutlineIndex<'a> {
    paths: OutlinePaths<'a>,
    comments: HashMap<usize, Vec<Node<'a>>>,
    source: &'a str,
    lines: &'a [&'a str],
    language: &'a dyn LanguageImpl,
}

impl<'a> OutlineIndex<'a> {
    fn new(
        tree: &'a tree_sitter::Tree,
        language: &'a dyn LanguageImpl,
        source: &'a str,
        lines: &'a [&'a str],
        requested: impl IntoIterator<Item = usize>,
    ) -> Self {
        let mut rows = Vec::new();
        for line in requested {
            rows.push(line);
            if let Some(next) = documented_line(lines, line) {
                rows.push(next);
            }
        }
        rows.sort_unstable();
        rows.dedup();
        let mut pending = rows.as_slice();
        let mut paths = OutlinePaths::default();
        let mut comments: HashMap<usize, Vec<Node>> = HashMap::new();
        let mut cursor = tree.walk();
        let mut stack: Vec<Option<usize>> = Vec::new();
        loop {
            let node = cursor.node();
            let first = node.start_position().row + 1;
            let last = node.end_position().row + 1;
            let parent = stack.last().copied().flatten();
            paths.advance(&mut pending, first, parent);
            // Ignore the root alone (depth zero), but retain it as an ancestor.
            let current = pending.first().filter(|&&line| line <= last).map(|_| {
                let id = paths.nodes.len();
                paths.nodes.push(OutlineNode {
                    node,
                    parent,
                    depth: stack.len(),
                });
                id
            });
            stack.push(current);
            if is_comment_node(&node) {
                // The previous lookup accepted comments starting before the
                // target and ending at most three lines before it. Index those
                // possible targets in source order, including multiline comments.
                for target in last.max(first + 1)..=last + 3 {
                    comments.entry(target).or_default().push(node);
                }
            }
            if cursor.goto_first_child() {
                continue;
            }
            loop {
                let current = stack.pop().flatten();
                paths.advance(&mut pending, cursor.node().end_position().row + 1, current);
                if cursor.goto_next_sibling() {
                    break;
                }
                if !cursor.goto_parent() {
                    return Self {
                        paths,
                        comments,
                        source,
                        lines,
                        language,
                    };
                }
            }
        }
    }

    fn preceding_comments(&self, line: usize) -> Vec<(usize, usize, String)> {
        let Some(candidates) = self.comments.get(&line) else {
            return Vec::new();
        };
        candidates
            .iter()
            .filter_map(|comment| {
                let end = comment.end_position().row + 1;
                for row in end + 1..line {
                    let text = self.lines.get(row - 1).copied().unwrap_or_default().trim();
                    if !text.is_empty()
                        && !text.starts_with("//")
                        && !text.starts_with("/*")
                        && !text.starts_with('*')
                    {
                        return None;
                    }
                }
                let text = comment.utf8_text(self.source.as_bytes()).ok()?;
                Some((comment.start_position().row + 1, end, text.to_string()))
            })
            .collect()
    }
}

/// Look ahead past documentation, attributes and blank lines just as the
/// single-line lookup does. Index the candidate line in the same cursor pass.
fn documented_line(lines: &[&str], line: usize) -> Option<usize> {
    let text = lines.get(line.checked_sub(1)?)?.trim();
    if !text.starts_with("///") && !text.starts_with("/**") {
        return None;
    }
    (line + 1..=(line + 10).min(lines.len())).find(|&next| {
        let text = lines[next - 1].trim();
        !text.starts_with("///")
            && !text.starts_with("/**")
            && !text.starts_with("#[")
            && !text.is_empty()
    })
}

fn parse_outline(
    file_path: &str,
    source: &str,
) -> Option<(tree_sitter::Tree, Box<dyn LanguageImpl>)> {
    let extension = crate::language::factory::effective_extension(
        std::path::Path::new(file_path),
        source.lines().next(),
    );
    let language = get_language_impl(extension)?;
    let tree = get_or_parse_tree_pooled(file_path, source, extension).ok()?;
    Some((tree, language))
}

fn structural_context(node: Node, lang: &dyn LanguageImpl) -> bool {
    let kind = node.kind();
    // A malformed declarator may absorb entire sibling definitions
    // into its header. It provides no reliable enclosing signature.
    if kind == "function_definition"
        && node.has_error()
        && node
            .child_by_field_name("declarator")
            .is_some_and(|d| d.has_error())
    {
        return false;
    }
    is_function(kind)
        || is_guard(kind)
        || matches!(
            kind,
            "class_definition"
                | "class_declaration"
                | "struct_item"
                | "impl_item"
                | "trait_item"
                | "interface_declaration"
                | "template_declaration"
                | "class_specifier"
                | "async_block"
                | "spawn_statement"
                | "go_statement"
                | "decorated_definition"
        )
        || (!matches!(
            kind,
            "block" | "compound_statement" | "statement_block" | "class_body"
        ) && lang.is_acceptable_parent(&node))
}

/// Both outline renderers use a single parsed tree and line table per file.
struct OutlineSource<'a> {
    literal_span: Option<(usize, usize)>,
    literal_query: bool,
    text: &'a str,
    lines: Vec<&'a str>,
    tree: Option<Tree>,
    language: Option<Box<dyn LanguageImpl>>,
}

impl<'a> OutlineSource<'a> {
    fn new(file_path: &str, text: &'a str) -> Self {
        let (tree, language) = parse_outline(file_path, text).unzip();
        Self {
            literal_span: None,
            literal_query: false,
            text,
            lines: text.lines().collect(),
            tree,
            language,
        }
    }

    fn node_at(&self, line: usize) -> Option<Node<'_>> {
        let row = line.checked_sub(1)?;
        let text = self.lines.get(row)?;
        let column = text.len() - text.trim_start().len();
        let root = self.tree.as_ref()?.root_node();
        let mut node = root.named_descendant_for_point_range(
            Point::new(row, column),
            Point::new(row, column + 1),
        )?;
        // The first token may be "export", "const" or a decorator rather
        // than the actual declaration. Keep wrappers in the ancestor chain.
        loop {
            let child = match node.kind() {
                "export_statement" => node.child_by_field_name("declaration"),
                "decorated_definition" => node.child_by_field_name("definition"),
                "lexical_declaration" | "variable_declaration" => node.named_child(0),
                "variable_declarator" => node
                    .child_by_field_name("value")
                    .filter(|v| is_function(v.kind())),
                _ => None,
            };
            let Some(child) = child else { break };
            node = child;
        }
        Some(node)
    }

    fn parents(&self, mut node: Node<'_>) -> Vec<ParentContext> {
        let Some(lang) = self.language.as_ref() else {
            return Vec::new();
        };
        let mut contexts = Vec::new();
        let target = node.start_byte();
        // A leading doc comment is usually a sibling of the function.
        if is_comment_node(&node) {
            let mut next = node.next_named_sibling();
            while let Some(n) = next {
                if is_function(n.kind()) {
                    node = n;
                    break;
                }
                if !is_comment_node(&n) && n.kind() != "attribute_item" {
                    break;
                }
                next = n.next_named_sibling();
            }
        }
        while let Some(parent) = node.parent() {
            let kind = node.kind();
            if structural_context(node, lang.as_ref()) {
                let first = node.start_position().row + 1;
                let mut comments = Vec::new();
                let mut prev = node.prev_named_sibling();
                let mut before = first;
                while let Some(c) = prev {
                    let last = end_line(c);
                    if !is_comment_node(&c) || before != last + 1 {
                        break;
                    }
                    before = c.start_position().row + 1;
                    comments.push((
                        before,
                        last,
                        c.utf8_text(self.text.as_bytes())
                            .unwrap_or_default()
                            .to_owned(),
                    ));
                    prev = c.prev_named_sibling();
                }
                comments.reverse();
                for line in (first..=header_end(node, self.text.as_bytes())).rev() {
                    if let Some(&content) = self.lines.get(line - 1) {
                        contexts.push(ParentContext {
                            node_type: kind.to_owned(),
                            start_line: line,
                            end_line: end_line(node),
                            context_line: content.to_owned(),
                            preceding_comments: if line == first {
                                std::mem::take(&mut comments)
                            } else {
                                Vec::new()
                            },
                        });
                    }
                }
                // C-style grammars can store 'else' as an unnamed token instead of an else_clause.
                if let Some(alt) = node
                    .child_by_field_name("alternative")
                    .filter(|alt| alt.start_byte() <= target)
                {
                    if let Some(token) = alt.prev_sibling().filter(|n| n.kind() == "else") {
                        let line = token.start_position().row + 1;
                        if let Some(&content) = self.lines.get(line - 1) {
                            contexts.push(ParentContext {
                                node_type: "else_clause".into(),
                                start_line: line,
                                end_line: end_line(alt),
                                context_line: content.to_owned(),
                                preceding_comments: vec![],
                            });
                        }
                    }
                }
            }
            node = parent;
        }
        contexts.reverse();
        contexts
    }
}

pub fn collect_parent_context_for_line(
    file_path: &str,
    line_num: usize,
    source: &str,
) -> Vec<ParentContext> {
    let parsed = OutlineSource::new(file_path, source);
    parsed
        .node_at(line_num)
        .map(|node| parsed.parents(node))
        .unwrap_or_default()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OutlineLineType {
    ParentContext,
    FunctionSignature,
    NestedContext,
    MatchedLine,
    ClosingBrace,
}

type OutlineLines = (Vec<(usize, OutlineLineType)>, HashMap<usize, ParentContext>);

fn focused(result: &SearchResult) -> bool {
    matches!(
        result.context_role,
        Some(ContextRole::Focused | ContextRole::CandidateOutline)
    )
}

pub(super) fn prepared(result: &SearchResult) -> bool {
    // Ordinary outline expansion can restore rejected shadows or a prior page.
    if result.node_type == usage::CALL_WINDOW
        || result.node_type == super::related::direct_callers::DIRECT_CALL
    {
        return true;
    }
    match result.context_role {
        None => false,
        Some(ContextRole::Focused | ContextRole::CandidateOutline) => {
            result.matched_lines.is_none()
        }
        Some(_) => true,
    }
}

// Identify bindings from syntax, not from substrings (which can hit comments,
// field names or values in other branches). Only inspect the immediate scope.
pub(super) fn binding(node: Node<'_>) -> Option<Node<'_>> {
    match node.kind() {
        "expression_statement"
        | "lexical_declaration"
        | "variable_declaration"
        | "var_declaration"
        | "const_declaration"
        | "function_static_declaration"
        | "local_declaration_statement" => binding(node.named_child(0)?),
        "declaration" | "init_declarator" => {
            let decl = node.child_by_field_name("declarator")?;
            binding(decl).or(Some(decl))
        }
        "const_item" | "static_item" if node.parent()?.kind() == "block" => {
            node.child_by_field_name("name")
        }
        "let_declaration" => node.child_by_field_name("pattern"),
        "variable_declarator" | "var_spec" | "const_spec" | "static_variable_declaration" => {
            node.child_by_field_name("name")
        }
        "assignment"
        | "assignment_expression"
        | "assignment_statement"
        | "short_var_declaration"
        | "compound_assignment_expr"
        | "augmented_assignment_expression"
        | "augmented_assignment" => node.child_by_field_name("left"),
        "local_variable_declaration" => binding(node.child_by_field_name("declarator")?),
        _ => None,
    }
}

fn consumes_binding(node: Node, source: &[u8], needed: &mut HashSet<&str>) -> bool {
    // Python imports can select a local implementation in either arm of a
    // try/except. Only the alias (or the first component of an unaliased
    // dotted import) binds a local, never the module of a from-import.
    if matches!(node.kind(), "import_statement" | "import_from_statement") {
        let mut cursor = node.walk();
        let mut found = false;
        for item in node.children_by_field_name("name", &mut cursor) {
            let local = item.child_by_field_name("alias").unwrap_or(item);
            if let Ok(name) = local.utf8_text(source) {
                found |= needed.remove(name.split('.').next().unwrap_or(name));
            }
        }
        return found;
    }
    // A short Go declaration group can initialize multiple returned values.
    if node.kind() == "var_declaration" {
        if let Some(group) = node.named_child(0).filter(|n| n.kind() == "var_spec_list") {
            let mut cursor = group.walk();
            let mut found = false;
            for spec in group.named_children(&mut cursor) {
                found |= consumes_binding(spec, source, needed);
            }
            return found;
        }
    }
    let Some(lhs) = binding(node) else {
        return false;
    };
    if matches!(
        lhs.kind(),
        "expression_list" | "pattern_list" | "tuple_pattern" | "array_pattern" | "object_pattern"
    ) {
        // Go's value, err := call() and tuple destructuring bind several
        // names. Resolve all of them before walking back any further.
        let mut found = false;
        let mut cursor = lhs.walk();
        for item in lhs.named_children(&mut cursor) {
            if let Ok(name) = item.utf8_text(source) {
                found |= needed.remove(name);
            }
        }
        found
    } else {
        lhs.utf8_text(source).is_ok_and(|name| needed.remove(name))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadMode {
    Symbols,
    Locals,
    WithoutReceivers,
}

pub(super) fn identifiers<'a>(node: Node, source: &'a [u8], names: &mut HashSet<&'a str>) {
    collect_identifiers(node, source, names, ReadMode::Symbols);
}

pub(super) fn local_reads<'a>(node: Node, source: &'a [u8], names: &mut HashSet<&'a str>) {
    collect_identifiers(node, source, names, ReadMode::Locals);
}

fn collect_identifiers<'a>(
    node: Node,
    source: &'a [u8],
    names: &mut HashSet<&'a str>,
    mode: ReadMode,
) {
    // An assignment does not read the previous value unless that value
    // also appears on its RHS or the assignment is compound.
    let write = binding(node).filter(|lhs| {
        // Indexed stores read both the collection and its index.
        !single_binding(node).is_some_and(|target| {
            matches!(
                target.kind(),
                "index_expression" | "subscript" | "subscript_expression"
            )
        }) && !lhs
            .next_sibling()
            .is_some_and(|op| op.kind().ends_with('=') && !matches!(op.kind(), "=" | ":="))
            && !lhs.parent().is_some_and(|p| {
                matches!(
                    p.kind(),
                    "augmented_assignment"
                        | "compound_assignment_expr"
                        | "augmented_assignment_expression"
                )
            })
    });
    let mut pending = vec![node];
    while let Some(n) = pending.pop() {
        // Import paths and aliases do not read earlier local bindings.
        if Some(n) == write || matches!(n.kind(), "import_statement" | "import_from_statement") {
            continue;
        }
        // Path components matter for symbol matching, but config::LIMIT
        // cannot consume a block-local LIMIT.
        if mode != ReadMode::Symbols {
            match n.kind() {
                "scoped_identifier" | "qualified_identifier" => {
                    if let Ok(path) = n.utf8_text(source) {
                        names.insert(path);
                    }
                    continue;
                }
                // In check(value=limit) only the argument expression reads a local.
                "keyword_argument" => {
                    pending.extend(n.child_by_field_name("value"));
                    continue;
                }
                _ => {}
            }
        }
        // Keep a qualified field distinct from an unrelated local of the same name.
        if matches!(
            n.kind(),
            "attribute"
                | "field_expression"
                | "member_expression"
                | "selector_expression"
                | "field_access"
        ) {
            if let Ok(path) = n.utf8_text(source) {
                names.insert(path);
            }
            if let Some(receiver) = n
                .named_child(0)
                .filter(|_| mode != ReadMode::WithoutReceivers)
            {
                pending.push(receiver);
            }
            continue;
        }
        if n.kind() == "identifier"
            || n.kind() == "simple_identifier"
            || n.kind() == "variable_name"
        {
            if let Ok(name) = n.utf8_text(source) {
                names.insert(name);
            }
        } else if !is_function(n.kind()) {
            let mut cursor = n.walk();
            pending.extend(n.named_children(&mut cursor));
        }
    }
}

pub(super) fn statement(node: Node<'_>) -> Node<'_> {
    if node.kind() == "expression_statement" {
        node.named_child(0).unwrap_or(node)
    } else {
        node
    }
}

// Early exits guard subsequent statements even though those statements
// aren't descendants of the if. Exclude ordinary sibling branches.
pub(super) fn early_exit_guard(node: Node<'_>) -> bool {
    guard_exit(node).is_some()
}

fn guard_exit(node: Node) -> Option<Node> {
    let node = statement(node);
    if !matches!(node.kind(), "if_statement" | "if_expression" | "if")
        || node.child_by_field_name("alternative").is_some()
    {
        return None;
    }
    node.child_by_field_name("consequence")
        .or_else(|| node.child_by_field_name("body"))
        .and_then(exit_node)
}

fn ends_in_exit(node: Node) -> bool {
    exit_node(node).is_some()
}

fn exit_node(mut node: Node) -> Option<Node> {
    while matches!(
        node.kind(),
        "block"
            | "statement_block"
            | "statement_list"
            | "compound_statement"
            | "else_clause"
            | "except_clause"
            | "catch_clause"
    ) {
        let Some(last) = node
            .named_child_count()
            .checked_sub(1)
            .and_then(|i| node.named_child(i))
        else {
            return None;
        };
        node = last;
    }
    is_exit(node).then_some(node)
}

fn loop_jump(node: Node) -> bool {
    matches!(
        statement(node).kind(),
        "continue_statement" | "continue_expression" | "break_statement" | "break_expression"
    )
}

fn is_exit(node: Node) -> bool {
    matches!(
        statement(node).kind(),
        "return_expression"
            | "return_statement"
            | "raise_statement"
            | "throw_statement"
            | "continue_statement"
            | "continue_expression"
            | "break_statement"
            | "break_expression"
    )
}

pub(super) fn single_binding(node: Node<'_>) -> Option<Node<'_>> {
    let lhs = binding(node)?;
    if lhs.kind() == "expression_list" && lhs.named_child_count() == 1 {
        lhs.named_child(0)
    } else {
        Some(lhs)
    }
}

/// A store through a receiver or pointer changes its contents without
/// replacing the binding. Restrict receiver calls to common mutation APIs.
pub(super) fn mutation_target<'a>(node: Node<'a>, source: &[u8]) -> Option<Node<'a>> {
    let operation = statement(node);
    let mut target = if matches!(
        operation.kind(),
        "update_expression" | "inc_statement" | "dec_statement"
    ) {
        operation.named_child(0)?
    } else if let Some(lhs) = single_binding(node) {
        if !matches!(
            lhs.kind(),
            "attribute"
                | "field_expression"
                | "member_expression"
                | "field_access"
                | "selector_expression"
                | "index_expression"
                | "subscript"
                | "subscript_expression"
                | "pointer_expression"
        ) {
            return None;
        }
        lhs
    } else {
        let call = operation;
        let callee = call
            .child_by_field_name("function")
            .or_else(|| call.child_by_field_name("name"))?;
        // Sorting a slice mutates the first argument. The comparator
        // controls which element a subsequent index operation selects.
        if matches!(
            callee.utf8_text(source).ok()?,
            "sort.Slice"
                | "sort.SliceStable"
                | "sort.Sort"
                | "slices.Sort"
                | "slices.SortFunc"
                | "slices.SortStableFunc"
                | "Arrays.sort"
                | "Collections.sort"
                | "qsort"
        ) {
            let first = call.child_by_field_name("arguments")?.named_child(0)?;
            return (first.kind() == "identifier").then_some(first);
        }
        let method = callee
            .child_by_field_name("attribute")
            .or_else(|| callee.child_by_field_name("field"))
            .or_else(|| callee.child_by_field_name("property"))
            .unwrap_or(callee);
        if !matches!(
            method.utf8_text(source).ok()?,
            "append"
                | "extend"
                | "push"
                | "push_str"
                | "insert"
                | "add"
                | "addAll"
                | "update"
                | "remove"
                | "sort"
                | "clear"
                | "Write"
                | "WriteByte"
                | "WriteRune"
                | "WriteString"
                | "write"
                | "write_all"
        ) {
            return None;
        }
        callee
            .child_by_field_name("object")
            .or_else(|| callee.child_by_field_name("value"))
            .or_else(|| callee.child_by_field_name("operand"))
            .or_else(|| call.child_by_field_name("object"))?
    };
    while matches!(
        target.kind(),
        "pointer_expression"
            | "update_expression"
            | "subscript"
            | "subscript_expression"
            | "index_expression"
            | "parenthesized_expression"
    ) {
        target = target.named_child(0)?;
    }
    Some(target)
}

// A callee receiving an entire object can read any of the fields its
// caller just assembled. Reading one field is deliberately different.
// Inspect only direct identifier arguments in the selected statement.
fn whole_arguments<'a>(node: Node, source: &'a [u8], arguments: &mut HashSet<&'a str>) {
    let mut stack = vec![node];
    for _ in 0..96 {
        let Some(n) = stack.pop() else { break };
        if is_function(n.kind()) || n.named_child_count() > 64 {
            continue;
        }
        if matches!(n.kind(), "arguments" | "argument_list") {
            argument_names(n, source, arguments);
        }
        let mut cursor = n.walk();
        stack.extend(n.named_children(&mut cursor));
    }
}

fn argument_names<'a>(n: Node, source: &'a [u8], arguments: &mut HashSet<&'a str>) {
    let mut cursor = n.walk();
    for arg in n.named_children(&mut cursor) {
        let arg = match arg.kind() {
            "keyword_argument" | "reference_expression" => {
                arg.child_by_field_name("value").unwrap_or(arg)
            }
            "pointer_expression" | "unary_expression"
                if arg.child(0).is_some_and(|c| c.kind() == "&") =>
            {
                arg.named_child(0).unwrap_or(arg)
            }
            _ => arg,
        };
        if arg.kind() == "identifier" {
            if let Ok(name) = arg.utf8_text(source) {
                if name != "self" && name != "this" {
                    arguments.insert(name);
                }
            }
        }
    }
}

fn relevant_write(
    node: Node,
    source: &[u8],
    needed: &mut HashSet<&str>,
    arguments: &HashSet<&str>,
) -> bool {
    consumes_binding(node, source, needed)
        || mutation_target(node, source).is_some_and(|receiver| {
            if receiver
                .utf8_text(source)
                .is_ok_and(|name| needed.contains(name))
            {
                return true;
            }
            // Keep the receiver live for its initializer and sibling field
            // writes. branch_writes already handles shadowing inside guards.
            !arguments.is_empty()
                && matches!(
                    receiver.kind(),
                    "attribute"
                        | "field_expression"
                        | "member_expression"
                        | "field_access"
                        | "selector_expression"
                )
                && receiver
                    .named_child(0)
                    .filter(|r| r.kind() == "identifier")
                    .and_then(|r| r.utf8_text(source).ok())
                    .is_some_and(|name| arguments.contains(name) && needed.contains(name))
        })
}

const MAX_ADDED: usize = 48;
const BRANCH_DEPTH: usize = 10;

pub(super) fn guard_input(node: Node<'_>) -> Option<Node<'_>> {
    node.child_by_field_name("condition")
        .or_else(|| node.child_by_field_name("right"))
        .or_else(|| node.child_by_field_name("value"))
        .or_else(|| {
            node.named_child(0)
                .filter(|n| n.kind() == "range_clause")?
                .child_by_field_name("right")
        })
}

/// Trace the live names at the end of a conditional back through each arm.
/// An assignment on just one path must not hide a value from the other path.
/// This also handles collection builders where a loop changes a returned list.
fn branch_writes<'a>(
    node: Node,
    source: &'a [u8],
    needed: &mut HashSet<&'a str>,
    arguments: &HashSet<&str>,
    selected: &mut HashSet<usize>,
    depth: usize,
) -> bool {
    let node = statement(node);
    let start = node.start_position().row + 1;
    let end = end_line(node);
    if depth == 0 || end - start > 32 || node.byte_range().len() > 4096 || needed.is_empty() {
        return false;
    }
    if matches!(
        node.kind(),
        "block" | "statement_block" | "statement_list" | "compound_statement"
    ) {
        if node.named_child_count() > 32 {
            return false;
        }
        let mut cursor = node.walk();
        let items: Vec<_> = node.named_children(&mut cursor).collect();
        // Lexically scoped declarations shadow outer names in their block.
        let mut shadowed = Vec::new();
        for item in &items {
            if matches!(
                item.kind(),
                "let_declaration"
                    | "const_item"
                    | "static_item"
                    | "lexical_declaration"
                    | "short_var_declaration"
                    | "local_variable_declaration"
                    | "declaration"
            ) {
                if let Some(name) = binding(*item).and_then(|n| n.utf8_text(source).ok()) {
                    if needed.remove(name) {
                        shadowed.push(name);
                    }
                }
            }
        }
        let mut found = false;
        for item in items.into_iter().rev() {
            // A guard that skips a mutation is part of its condition even
            // when it does not itself write a live name.
            let first = item.start_position().row + 1;
            let last = end_line(item);
            if found && last - first < 5 && early_exit_guard(item) {
                selected.extend(first..=last);
                local_reads(item, source, needed);
            } else {
                found |= branch_writes(item, source, needed, arguments, selected, depth - 1);
            }
        }
        needed.extend(shadowed);
        return found;
    }
    if is_guard(node.kind()) {
        let Some(body) = node
            .child_by_field_name("consequence")
            .or_else(|| node.child_by_field_name("body"))
            .or_else(|| {
                if node.kind() == "else_clause" {
                    node.named_child(0)
                } else if node.kind() == "except_clause" {
                    let mut cursor = node.walk();
                    let block = node
                        .named_children(&mut cursor)
                        .find(|child| child.kind() == "block");
                    block
                } else {
                    None
                }
            })
        else {
            return false;
        };
        let mut incoming = needed.clone();
        let mut changed =
            branch_writes(body, source, &mut incoming, arguments, selected, depth - 1);
        // One additional pass through the outer loop catches values carried
        // to the next iteration, such as a flag set after its first read.
        if changed
            && depth == BRANCH_DEPTH
            && !incoming.is_subset(needed)
            && matches!(
                node.kind(),
                "for_statement"
                    | "for_expression"
                    | "for_in_statement"
                    | "foreach_statement"
                    | "while_statement"
                    | "while_expression"
                    | "loop_expression"
            )
        {
            let mut carried = incoming.clone();
            branch_writes(body, source, &mut carried, arguments, selected, depth - 1);
            incoming.extend(carried);
        }
        let mut cursor = node.walk();
        if node.kind() == "try_statement" {
            for handler in node
                .named_children(&mut cursor)
                .filter(|child| matches!(child.kind(), "except_clause" | "catch_clause"))
            {
                let mut other = needed.clone();
                changed |=
                    branch_writes(handler, source, &mut other, arguments, selected, depth - 1);
                incoming.extend(other);
            }
        }
        let mut exhaustive = matches!(
            node.kind(),
            "else_clause" | "else" | "except_clause" | "catch_clause"
        );
        for alternative in node.children_by_field_name("alternative", &mut cursor) {
            let mut other = needed.clone();
            if branch_writes(
                alternative,
                source,
                &mut other,
                arguments,
                selected,
                depth - 1,
            ) {
                changed = true;
                // Go and C put the else keyword outside the alternative block.
                if let Some(keyword) = alternative.prev_sibling().filter(|n| n.kind() == "else") {
                    selected.insert(keyword.start_position().row + 1);
                }
            }
            incoming.extend(other);
            exhaustive = alternative.kind() != "elif_clause";
        }
        if !changed {
            return false;
        }
        // An exit on the complementary path explains when the value
        // cannot be produced. Keep short failures and loop jumps, never
        // expand a whole unrelated alternative just because it is nearby.
        let mut arms = node.walk();
        for arm in std::iter::once(body)
            .chain(node.children_by_field_name("alternative", &mut cursor))
            .chain(
                node.named_children(&mut arms)
                    .filter(|n| matches!(n.kind(), "except_clause" | "catch_clause")),
            )
        {
            let first = arm.start_position().row + 1;
            let last = end_line(arm);
            if last - first < 5 && ends_in_exit(arm) {
                selected.extend(first..=last);
                local_reads(arm, source, &mut incoming);
                if let Some(keyword) = arm.prev_sibling().filter(|n| n.kind() == "else") {
                    selected.insert(keyword.start_position().row + 1);
                }
            }
        }
        if exhaustive {
            needed.clear();
        }
        needed.extend(incoming);
        if let Some(test) = guard_input(node) {
            local_reads(test, source, needed);
        }
        selected.extend(start..=header_end(node, source).min(start + 4));
        if source[node.byte_range()].ends_with(b"}") {
            selected.insert(end);
        }
        return true;
    }
    if end - start < 8 && relevant_write(node, source, needed, arguments) {
        selected.extend(start..=end);
        local_reads(node, source, needed);
        return true;
    }
    false
}

/// Follow short straight-line aliases until a return or store. Only retain
/// assignments on the path to that output, discarding unused intermediate reads.
fn output_use(node: Node, source: &[u8], selected: &mut HashSet<usize>, name: &str) {
    let mut aliases = HashMap::from([(name, Vec::<usize>::new())]);
    let mut next = node.next_named_sibling();
    for _ in 0..24 {
        let Some(item) = next else { return };
        next = item.next_named_sibling();
        let first = item.start_position().row + 1;
        let last = end_line(item);
        let target = single_binding(item).and_then(|n| n.utf8_text(source).ok());
        let output = matches!(
            statement(item).kind(),
            "return_statement" | "return_expression"
        ) || mutation_target(item, source).is_some();
        if last - first >= 4 || (!output && target.is_none()) {
            if let Some(target) = target {
                aliases.remove(target);
            }
            continue;
        }
        let mut reads = HashSet::new();
        local_reads(item, source, &mut reads);
        let mut path = Vec::new();
        let mut found = false;
        for (alias, lines) in &aliases {
            if reads.contains(alias) {
                path.extend(lines.iter().copied());
                found = true;
            }
        }
        if let Some(target) = target {
            aliases.remove(target);
        }
        if found {
            path.extend(first..=last);
            path.sort_unstable();
            path.dedup();
            if path.len() > 8 || selected.len() + path.len() > MAX_ADDED {
                return;
            }
            if output {
                selected.extend(path);
                return;
            }
            if let Some(target) = target {
                aliases.insert(target, path);
            }
        }
        if aliases.is_empty() {
            return;
        }
    }
}

/// Preserve a short sequence of operations on the same destination. This
/// matters for in-place transforms: skipping one call changes the result.
/// Match the callee and its first argument structurally, within a single arm.
fn adjacent_effects<'a>(
    node: Node,
    source: &'a [u8],
    needed: &mut HashSet<&'a str>,
    selected: &mut HashSet<usize>,
) {
    let key = |n: Node| {
        let call = statement(n);
        let function = call.child_by_field_name("function")?;
        let arguments = call.child_by_field_name("arguments")?;
        let first = arguments.named_child(0)?;
        if arguments.named_child_count() < 2
            || function.kind() != "identifier"
            || first.kind() != "identifier"
        {
            return None;
        }
        Some((
            function.utf8_text(source).ok()?,
            first.utf8_text(source).ok()?,
        ))
    };
    let anchor = key(node);
    let mut destination = single_binding(node)
        .filter(|n| n.kind() == "identifier")
        .and_then(|n| n.utf8_text(source).ok());
    for backwards in [false, true] {
        let mut current = node;
        for _ in 0..4 {
            let Some(next) = (if backwards {
                current.prev_named_sibling()
            } else {
                current.next_named_sibling()
            }) else {
                break;
            };
            let start = next.start_position().row + 1;
            let end = end_line(next);
            // A continue/break immediately after a write prevents fallthrough
            // into the rest of the loop. Keep that boundary visible.
            let jump = !backwards && loop_jump(next);
            if (!jump && (anchor.is_none() || key(next) != anchor))
                || end - start >= 4
                || end - start >= MAX_ADDED.saturating_sub(selected.len())
            {
                break;
            }
            selected.extend(start..=end);
            local_reads(next, source, needed);
            if jump {
                break;
            }
            destination = anchor.map(|(_, name)| name);
            current = next;
        }
    }
    if let Some(name) = destination {
        output_use(node, source, selected, name);
    }
}

/// Walk previous siblings along the lexical path to the enclosing function.
/// Follow local assignments transitively, without crossing into adjacent scopes
/// or re-expanding large literals. This is a bounded lexical slice, not a CFG.
pub(super) fn local_dependencies(
    mut node: Node,
    source: &[u8],
    selected: &mut HashSet<usize>,
    focused: bool,
    trace_fields: bool,
) {
    let anchor = node.start_position().row + 1;
    let mut needed = HashSet::new();
    let mut arguments = HashSet::new();
    let mut remaining = 128;
    while let Some(parent) = node.parent() {
        if is_function(node.kind()) || is_function(parent.kind()) {
            break;
        }
        let in_scope = matches!(
            parent.kind(),
            "block"
                | "compound_statement"
                | "statement_block"
                | "statement_list"
                | "body_statement"
        ) || focused
            && matches!(
                parent.kind(),
                "case_statement"
                    | "switch_case"
                    | "switch_default"
                    | "switch_block_statement_group"
            );
        if is_guard(node.kind()) {
            // When the condition itself was selected, keep short outcomes
            // together. Do not expand sibling paths for a hit inside a branch.
            let first = node.start_position().row + 1;
            let last = end_line(node);
            if focused
                && first == anchor
                && last - first < 12
                && last - first < MAX_ADDED.saturating_sub(selected.len())
            {
                selected.extend(first..=last);
                local_reads(node, source, &mut needed);
            }
            if let Some(test) = guard_input(node) {
                local_reads(test, source, &mut needed);
            }
        } else if in_scope && !is_guard(statement(node).kind()) && !is_comment_node(&node) {
            // Include a short, complete statement, e.g. a fluent call chain
            // containing the match in the middle.
            let first = node.start_position().row + 1;
            let last = end_line(node);
            if last - first < 16 && last - first < MAX_ADDED.saturating_sub(selected.len()) {
                // A focused hit already owns its own row.
                selected.extend((first..=last).filter(|&line| !focused || line != anchor));
                local_reads(node, source, &mut needed);
                if focused {
                    if trace_fields {
                        whole_arguments(node, source, &mut arguments);
                    }
                    adjacent_effects(node, source, &mut needed, selected);
                }
            } else if focused && first == anchor && binding(node).is_some() {
                // Keep the leading operators of a long fluent chain without
                // pulling in the whole closure or its nested scopes.
                for (i, line) in source[node.byte_range()]
                    .split(|&b| b == b'\n')
                    .skip(1)
                    .take(5)
                    .enumerate()
                {
                    if !line.trim_ascii_start().starts_with(b".") || selected.len() >= MAX_ADDED {
                        break;
                    }
                    selected.insert(first + i + 1);
                }
            }
        }
        // A literal fallback (return None, return "", etc.) may have no
        // identifiers. Earlier exit guards explain when it is reached.
        if in_scope && (!needed.is_empty() || focused && is_exit(node)) {
            let mut sibling = node.prev_named_sibling();
            while let Some(item) = sibling {
                if remaining == 0 || selected.len() >= MAX_ADDED {
                    return;
                }
                remaining -= 1;
                sibling = item.prev_named_sibling();
                let first = item.start_position().row + 1;
                let last = end_line(item);
                if focused && is_guard(statement(item).kind()) {
                    let mut incoming = needed.clone();
                    let mut slice = HashSet::new();
                    if branch_writes(
                        item,
                        source,
                        &mut incoming,
                        &arguments,
                        &mut slice,
                        BRANCH_DEPTH,
                    ) && selected.union(&slice).count() <= MAX_ADDED
                    {
                        selected.extend(slice);
                        needed = incoming;
                        continue;
                    }
                }
                if last - first >= 12 || last - first >= MAX_ADDED - selected.len() {
                    continue;
                }
                let required = if focused {
                    relevant_write(item, source, &mut needed, &arguments)
                        || (is_function(item.kind())
                            && function_name(item)
                                .and_then(|n| n.utf8_text(source).ok())
                                .is_some_and(|name| needed.contains(name)))
                } else {
                    consumes_binding(item, source, &mut needed)
                };
                if !required && !early_exit_guard(item) {
                    continue;
                }
                selected.extend(first..=last);
                local_reads(item, source, &mut needed);
            }
        }
        node = parent;
    }
}

fn matched_lines(result: &SearchResult) -> Vec<usize> {
    let mut offsets = result.matched_lines.clone().unwrap_or_default();
    if offsets.is_empty() {
        if let Some(keywords) = &result.matched_keywords {
            let keys: Vec<_> = keywords
                .iter()
                .map(|k| k.trim_matches('"').to_lowercase())
                .filter(|k| !k.is_empty())
                .collect();
            for (i, line) in result.code.lines().enumerate() {
                let text = line.to_lowercase();
                if keys.iter().any(|k| text.contains(k)) {
                    offsets.push(i);
                }
            }
        }
    }
    if offsets.is_empty() {
        offsets.push(0);
    }
    offsets
        .into_iter()
        .filter_map(|i| result.lines.0.checked_add(i))
        .collect()
}

pub(super) fn exact_name(plan: Option<&QueryPlan>) -> Option<&str> {
    use probe_code::search::elastic_query::Expr;
    match &plan?.ast {
        Expr::Term {
            keywords,
            exact: true,
            excluded: false,
            ..
        } if keywords.len() == 1 => keywords[0].trim_matches('"').split_whitespace().next_back(),
        _ => None,
    }
}

// Declaration queries can match only the header. Show the outer control flow
// of large bodies without recursing through every nested branch in the file.
fn outer_branches(function: Node, source: &OutlineSource, selected: &mut HashSet<usize>) {
    let Some(body) = function.child_by_field_name("body") else {
        return;
    };
    let mut cursor = body.walk();
    for block in body
        .named_children(&mut cursor)
        .map(statement)
        .filter(|s| is_guard(s.kind()))
        .take(4)
    {
        let start = block.start_position().row + 1;
        let end = header_end(block, source.text.as_bytes());
        if end - start < 12 {
            selected.extend(start..=end);
            let close = end_line(block);
            if source.lines.get(close - 1).is_some_and(|s| s.trim() == "}") {
                selected.insert(close);
            }
        }
    }
}

// A file-qualified query can quote both the declaration and a detail
// inside it. Only the leading lexical hit in one file can request a body.
fn scoped_literal_span(plan: &QueryPlan, results: &[&SearchResult]) -> Option<(usize, usize)> {
    use probe_code::search::elastic_query::Expr;
    use std::collections::HashSet;
    let first = results.first()?;
    let words = first.matched_keywords.as_ref()?;
    if first.context_role.is_some()
        || words.len() < 2
        || first.lines.1.checked_sub(first.lines.0)? >= FULL_LINES
        || first.code.len() > FULL_BYTES
    {
        return None;
    }
    let mut scoped = false;
    let mut terms = HashSet::new();
    let mut pending = vec![&plan.ast];
    while let Some(term) = pending.pop() {
        match term {
            // Adjacent terms also parse as OR. Require the actual file and
            // all distinct literals to match this hit, regardless of operator.
            Expr::And(a, b) | Expr::Or(a, b) => pending.extend([a.as_ref(), b.as_ref()]),
            Expr::Term {
                field: Some(key),
                excluded: false,
                keywords,
                ..
            } if matches!(key.as_str(), "path" | "file" | "filename")
                && keywords.len() == 1
                && !scoped =>
            {
                scoped = Path::new(&first.file).ends_with(&keywords[0]);
                if !scoped {
                    return None;
                }
            }
            Expr::Term {
                field: None,
                excluded: false,
                exact: true,
                keywords,
                ..
            } if keywords.len() == 1 => {
                terms.insert(keywords[0].to_ascii_lowercase());
            }
            _ => return None,
        }
    }
    if !scoped || terms.len() < 2 || results.iter().any(|r| r.file != first.file) {
        return None;
    }
    let matched: HashSet<_> = words.iter().map(|w| w.to_ascii_lowercase()).collect();
    (terms == matched).then_some(first.lines)
}

fn collect_result(
    result: &SearchResult,
    source: &OutlineSource,
    exact: Option<&str>,
) -> OutlineLines {
    // Verify the declared name on the existing tree. The ordinary exact
    // renderer still checks the function bounds. Tight-budget rendering
    // bypasses this optional expansion.
    let exact = exact.or_else(|| {
        if source.literal_span != Some(result.lines) {
            return None;
        }
        let node = source.node_at(result.lines.0)?;
        let name = function_name(node)?
            .utf8_text(source.text.as_bytes())
            .ok()?;
        result
            .matched_keywords
            .as_ref()?
            .iter()
            .any(|word| word.eq_ignore_ascii_case(name))
            .then_some(name)
    });
    let (mut lines, closings) = collect_result_lines(result, source, exact, true);
    // Only the normal outline can use spare context here. Tight-budget
    // compaction calls collect_result_lines directly and keeps its hints.
    if exact.is_none() && focused(result) {
        if let Some((first, last)) = inline_decision(result, source, &lines) {
            lines.extend((first..=last).map(|n| (n, OutlineLineType::NestedContext)));
            lines.sort_unstable_by_key(|&(n, _)| n);
        }
    }
    (lines, closings)
}

// The ordinary backward slice stops at the condition. In a dense outline,
// also preserve a single intervening write to the state that guard tests.
// Stay within the block or a short lexical path back to an early exit.
fn guard_write(source: &OutlineSource, row: usize, shown: &impl Fn(usize) -> bool) -> Option<()> {
    let bytes = source.text.as_bytes();
    let block = |n: Node| {
        matches!(
            n.kind(),
            "block" | "statement_block" | "statement_list" | "compound_statement"
        )
    };
    let text = source.lines.get(row.checked_sub(1)?)?.trim();
    let item = std::iter::successors(Some(source.node_at(row)?), |n| n.parent())
        .take(10)
        .find(|n| n.parent().is_some_and(block))?;
    if item.has_error() || item.utf8_text(bytes).ok()? != text {
        return None;
    }
    let target = mutation_target(item, bytes).or_else(|| match statement(item).kind() {
        "assignment_statement"
        | "assignment"
        | "assignment_expression"
        | "compound_assignment_expr"
        | "augmented_assignment"
        | "augmented_assignment_expression" => single_binding(item),
        _ => None,
    })?;
    if target.kind() != "identifier" {
        return None;
    }
    let name = target.utf8_text(bytes).ok()?;
    let tests = |guard: Node| {
        let Some(test) = guard.child_by_field_name("condition") else {
            return false;
        };
        if test.byte_range().len() > 384
            || !(test.start_position().row + 1..=end_line(test)).all(shown)
        {
            return false;
        }
        let mut reads = HashSet::new();
        identifiers(test, bytes, &mut reads);
        reads.contains(name)
    };
    let mut current = item;
    for _ in 0..16 {
        let parent = current.parent()?;
        if is_function(parent.kind()) {
            // Only a directly invoked, parameterless closure shares this
            // execution path. Never follow a registered callback.
            if !shown(parent.start_position().row + 1) {
                return None;
            }
            let mut callee = parent;
            while let Some(p) = callee
                .parent()
                .filter(|p| p.kind() == "parenthesized_expression")
            {
                callee = p;
            }
            if parent
                .child_by_field_name("parameters")?
                .named_child_count()
                != 0
                || callee.parent()?.child_by_field_name("function") != Some(callee)
            {
                return None;
            }
        }
        if is_guard(parent.kind()) {
            if !shown(parent.start_position().row + 1) {
                return None;
            }
            if tests(parent) {
                return Some(());
            }
        }
        if block(parent) {
            if let Some(prev) = current.prev_named_sibling() {
                if guard_exit(prev)
                    .is_some_and(|exit| (exit.start_position().row + 1..=end_line(exit)).all(shown))
                    && shown(end_line(prev))
                    && tests(statement(prev))
                {
                    return Some(());
                }
                if let Some(binding) = binding(prev) {
                    let mut bound = HashSet::new();
                    identifiers(binding, bytes, &mut bound);
                    if bound.contains(name) {
                        return None;
                    }
                }
                current = prev;
                continue;
            }
        }
        current = parent;
    }
    None
}

// A compacted lexical result can otherwise show a tested input or a newly
// allocated output and its consumer, while eliding the only intervening write.
fn lexical_write(
    section: &[&SearchResult],
    source: &OutlineSource,
    lines: &[(usize, OutlineLineType)],
) -> Option<Vec<(usize, OutlineLineType)>> {
    let shown = |n| lines.binary_search_by_key(&n, |r| r.0).is_ok();
    let mut extra = Vec::new();
    for pair in lines
        .windows(2)
        .filter(|p| (2..=4).contains(&(p[1].0 - p[0].0)))
        .take(32)
    {
        let (a, b) = (pair[0].0, pair[1].0);
        let mut gap = source
            .lines
            .get(a..b - 1)?
            .iter()
            .enumerate()
            .filter(|(_, s)| !s.trim().is_empty());
        let Some((offset, text)) = gap.next() else {
            continue;
        };
        let row = a + 1 + offset;
        if gap.next().is_some() || text.len() > 128 {
            continue;
        }
        let covered = section.iter().any(|r| {
            r.lines.0 <= a
                && b <= r.lines.1
                && r.code.len() <= 96 * 1024
                && r.code.lines().nth(row - r.lines.0) == Some(*text)
        });
        let write = covered
            && ((transforms_input(source, row).is_some()
                && guard_write(source, row, &shown).is_some())
                || borrowed_output(source, row, a, b).is_some());
        if write
            || loop_output(source, row, a, b, &shown).is_some_and(|start| {
                covered
                    || section
                        .iter()
                        .any(|r| clipped_producer(r, source, start, a, &shown))
            })
        {
            extra.push((row, OutlineLineType::NestedContext));
            if extra.len() == 2 {
                break;
            }
        }
    }
    if extra.is_empty() {
        return None;
    }
    extra.extend_from_slice(lines);
    extra.sort_unstable_by_key(|p| p.0);
    Some(extra)
}

// Prefer a value copied or transformed under a visible guard. Merely
// incrementing a loop counter is weak evidence for an extra row.
fn transforms_input(source: &OutlineSource, row: usize) -> Option<()> {
    let write = std::iter::successors(Some(source.node_at(row)?), |n| n.parent())
        .take(6)
        .find(|n| {
            matches!(
                n.kind(),
                "assignment" | "assignment_expression" | "assignment_statement"
            )
        })?;
    let lhs = single_binding(write)?;
    if lhs.kind() != "identifier" {
        return None;
    }
    let mut rhs = write.child_by_field_name("right")?;
    if rhs.kind() == "expression_list" && rhs.named_child_count() == 1 {
        rhs = rhs.named_child(0)?
    }
    if rhs.kind() == "identifier" {
        return Some(());
    }
    let mut reads = HashSet::new();
    let bytes = source.text.as_bytes();
    identifiers(rhs, bytes, &mut reads);
    reads.contains(lhs.utf8_text(bytes).ok()?).then_some(())
}

// A lexical hit can end mid-call. Require a visible producer match and
// verify the entire hit against the parsed source before crossing the cut.
fn clipped_producer(
    result: &SearchResult,
    source: &OutlineSource,
    start: usize,
    end: usize,
    shown: &impl Fn(usize) -> bool,
) -> bool {
    let (first, last) = result.lines;
    if first == 0
        || first > start
        || !(start..=end).contains(&last)
        || result.code.len() > 96 * 1024
    {
        return false;
    }
    let (Some(offsets), Some(slice)) = (&result.matched_lines, source.lines.get(first - 1..last))
    else {
        return false;
    };
    offsets
        .iter()
        .any(|&i| (start - first..=last - first).contains(&i) && shown(first + i))
        && result.code.lines().eq(slice.iter().copied())
}

fn gap_statement<'a>(source: &'a OutlineSource<'_>, row: usize) -> Option<Node<'a>> {
    let item = std::iter::successors(Some(source.node_at(row)?), |n| n.parent())
        .take(12)
        .find(|n| n.kind() == "expression_statement")?;
    (!item.has_error()
        && item.utf8_text(source.text.as_bytes()).ok()? == source.lines[row - 1].trim())
    .then_some(item)
}

// A loop may visibly compute a value on each pass while its only store
// into the returned collection falls in a gap. Require a local on both
// sides of the loop and a visible producer in the very same body.
fn loop_output(
    source: &OutlineSource,
    row: usize,
    before: usize,
    after: usize,
    shown: &impl Fn(usize) -> bool,
) -> Option<usize> {
    let bytes = source.text.as_bytes();
    let item = gap_statement(source, row)?;
    let producer = item.prev_named_sibling()?;
    let body = item.parent()?;
    let cycle = body.parent()?;
    if !matches!(
        cycle.kind(),
        "for_statement"
            | "for_expression"
            | "for_in_statement"
            | "foreach_statement"
            | "enhanced_for_statement"
            | "while_statement"
            | "while_expression"
    ) || cycle.child_by_field_name("body")? != body
        || item.next_named_sibling().is_some()
        || producer.prev_named_sibling().is_some()
        || end_line(producer) != before
        || !shown(producer.start_position().row + 1)
        || !shown(cycle.start_position().row + 1)
        || ![row, after].contains(&end_line(cycle))
        || cycle.byte_range().len() > 2048
        || cycle.has_error()
    {
        return None;
    }
    let args = statement(item).child_by_field_name("arguments")?;
    let arg = args.named_child(0)?;
    let value = arg.utf8_text(bytes).ok()?;
    let target = mutation_target(item, bytes)?;
    let name = target.utf8_text(bytes).ok()?;
    // Rust wraps a loop followed by another statement in an expression_statement.
    let loop_statement = cycle
        .parent()
        .filter(|p| p.kind() == "expression_statement")
        .unwrap_or(cycle);
    if args.named_child_count() != 1
        || arg.kind() != "identifier"
        || target.kind() != "identifier"
        || target.start_byte() != item.start_byte()
        || value == name
        || single_binding(producer)?.utf8_text(bytes).ok()? != value
        || single_binding(loop_statement.prev_named_sibling()?)?
            .utf8_text(bytes)
            .ok()?
            != name
    {
        return None;
    }
    let mut reads = HashSet::new();
    // Do not connect a collection to a shadowing loop variable.
    for part in cycle
        .named_children(&mut cycle.walk())
        .take_while(|n| *n != body)
    {
        identifiers(part, bytes, &mut reads);
    }
    if reads.contains(name) {
        return None;
    }
    let mut tail = loop_statement.next_named_sibling()?;
    if single_binding(tail)
        .is_some_and(|id| id.kind() == "identifier" && id.utf8_text(bytes).ok() != Some(name))
    {
        tail = tail.next_named_sibling()?;
    }
    if !matches!(
        statement(tail).kind(),
        "return_statement" | "return_expression"
    ) || tail.end_byte() - cycle.end_byte() > 1024
        || tail.has_error()
    {
        return None;
    }
    local_reads(tail, bytes, &mut reads);
    reads
        .contains(name)
        .then_some(producer.start_position().row + 1)
}

// A call borrowing an output mutably is a potential producer even when
// the return value is discarded. Require adjacent initialization and use.
fn borrowed_output(source: &OutlineSource, row: usize, before: usize, after: usize) -> Option<()> {
    let bytes = source.text.as_bytes();
    let item = gap_statement(source, row)?;
    let prev = item.prev_named_sibling()?;
    let next = item.next_named_sibling()?;
    if end_line(prev) != before
        || next.start_position().row + 1 != after
        || next.byte_range().len() > 512
    {
        return None;
    }
    let id = single_binding(prev)?;
    if id.kind() != "identifier" {
        return None;
    }
    let mut reads = HashSet::new();
    identifiers(next, bytes, &mut reads);
    let name = id.utf8_text(bytes).ok()?;
    if !reads.contains(name) {
        return None;
    }
    let mut call = statement(item);
    if call.kind() == "try_expression" {
        call = call.named_child(0)?;
    }
    let args = call.child_by_field_name("arguments")?;
    let mut cursor = args.walk();
    for arg in args.named_children(&mut cursor) {
        if arg.kind() == "reference_expression"
            && arg
                .child_by_field_name("value")
                .is_some_and(|v| v.kind() == "identifier" && v.utf8_text(bytes).ok() == Some(name))
            && arg
                .named_children(&mut arg.walk())
                .any(|c| c.kind() == "mutable_specifier")
        {
            return Some(());
        }
    }
    None
}

fn inline_guard_writes(
    result: &SearchResult,
    source: &OutlineSource,
    lines: &[(usize, OutlineLineType)],
) -> Option<Vec<(usize, OutlineLineType)>> {
    if prepared(result)
        || result.context_role != Some(ContextRole::Focused)
        || result
            .matched_keywords
            .as_ref()
            .is_none_or(|terms| terms.len() < 2)
        || result.code.len() > 96 * 1024
        || lines.len() * 2 <= result.lines.1.saturating_sub(result.lines.0)
    {
        return None;
    }
    let shown = |n| lines.binary_search_by_key(&n, |r| r.0).is_ok();
    let mut extra = Vec::new();
    for pair in lines
        .windows(2)
        .filter(|pair| pair[1].0 > pair[0].0 + 1)
        .take(32)
    {
        let first = pair[0].0 + 1;
        let last = pair[1].0;
        if last - first > 3 {
            continue;
        }
        let Some(gap) = source.lines.get(first - 1..last - 1) else {
            continue;
        };
        let mut code = gap.iter().enumerate().filter(|(_, s)| !s.trim().is_empty());
        let Some((offset, text)) = code.next() else {
            continue;
        };
        let row = first + offset;
        if code.next().is_some() || text.len() > 112 || guard_write(source, row, &shown).is_none() {
            continue;
        }
        if row >= result.lines.0
            && row <= result.lines.1
            && result.code.lines().nth(row - result.lines.0) == Some(*text)
        {
            extra.push((row, OutlineLineType::NestedContext));
            if extra.len() == 4 {
                break;
            }
        }
    }
    if extra.is_empty() {
        return None;
    }
    extra.extend_from_slice(lines);
    extra.sort_unstable_by_key(|r| r.0);
    Some(extra)
}

// Prefer one small, complete decision over asking the agent to extract a
// window around it. Never show a return without its controlling condition.
fn inline_decision(
    result: &SearchResult,
    source: &OutlineSource,
    lines: &[(usize, OutlineLineType)],
) -> Option<(usize, usize)> {
    let terms = result.matched_keywords.as_deref()?;
    if prepared(result)
        || !(2..=16).contains(&terms.len())
        || result.code.len() > 96 * 1024
        || !lines.is_sorted_by_key(|r| r.0)
    {
        return None;
    }
    let gaps = gaps_in(result, lines.iter().map(|&(n, _)| n), 3);
    let gap = missing_evidence(&result.code, result.lines.0, terms, gaps, 0)?;
    let mut decision = None;
    let mut node = source.node_at(gap.anchor)?;
    while !is_function(node.kind()) {
        if is_comment_node(&node) {
            return None;
        }
        if is_guard(node.kind()) {
            decision = Some(node);
        }
        node = node.parent()?;
    }
    let branch = decision?;
    // Require the entire outer decision, including its header, to be
    // unseen. A visible "if" does not prove that "else" is visible too.
    // Reject unknown wrappers rather than flattening a conditional exit.
    let mut parent = branch.parent()?;
    if parent.kind() == "expression_statement" {
        parent = parent.parent()?;
    }
    if parent.kind() == "statement_list" {
        parent = parent.parent()?;
    }
    if parent != node.child_by_field_name("body")? {
        return None;
    }
    let first = branch.start_position().row + 1;
    let last = end_line(branch);
    if first < result.lines.0
        || last > result.lines.1
        || last.checked_sub(first)? >= 8
        || node.start_position().row + 1 != result.lines.0
        || branch.has_error()
        || lines.iter().any(|&(n, _)| (first..=last).contains(&n))
    {
        return None;
    }
    let rows = source.lines.get(first - 1..last)?;
    let original = result
        .code
        .lines()
        .skip(first - result.lines.0)
        .take(rows.len());
    (rows.iter().map(|line| line.len()).sum::<usize>() <= 512 && original.eq(rows.iter().copied()))
        .then_some((first, last))
}

// Some grammars nest an entire else-if chain under each preceding test.
// Keep the outer dispatch and the selected comparison, omitting only
// intervening simple equality checks against the same local selector.
// A fallback depends on every preceding test and must retain them all.
fn redundant_dispatch_headers(node: Node, source: &str) -> HashSet<usize> {
    fn selector<'a>(node: Node, source: &'a str) -> Option<&'a str> {
        if node.child_by_field_name("initializer").is_some() {
            return None;
        }
        let mut test = node.child_by_field_name("condition")?;
        while test.kind() == "parenthesized_expression" {
            test = test.named_child(0)?;
        }
        let lhs = test.child_by_field_name("left")?;
        let rhs = test.child_by_field_name("right")?;
        if lhs.kind() != "identifier"
            || !matches!(
                source.get(lhs.end_byte()..rhs.start_byte())?.trim(),
                "==" | "==="
            )
            || !matches!(
                rhs.kind(),
                "identifier"
                    | "number"
                    | "number_literal"
                    | "integer_literal"
                    | "int_literal"
                    | "char_literal"
                    | "string_literal"
                    | "string"
            )
        {
            return None;
        }
        source.get(lhs.byte_range())
    }
    fn previous(mut node: Node) -> Option<Node> {
        let mut parent = node.parent()?;
        if parent.kind() == "else_clause" {
            node = parent;
            parent = node.parent()?;
        }
        (matches!(parent.kind(), "if_statement" | "if_expression")
            && parent.child_by_field_name("alternative") == Some(node))
        .then_some(parent)
    }
    let mut omit = HashSet::new();
    let Some(mut branch) = std::iter::successors(Some(node), |n| n.parent())
        .take_while(|n| !is_function(n.kind()))
        .find(|n| matches!(n.kind(), "if_statement" | "if_expression"))
    else {
        return omit;
    };
    if branch
        .child_by_field_name("alternative")
        .is_some_and(|a| a.start_byte() <= node.start_byte())
    {
        return omit;
    }
    let Some(key) = selector(branch, source) else {
        return omit;
    };
    while let Some(prior) = previous(branch) {
        if previous(prior).is_none() || selector(prior, source) != Some(key) {
            break;
        }
        omit.insert(prior.start_position().row + 1);
        branch = prior;
    }
    omit
}

// A hit on a condition needs its outcome. A hit on a local binding
// immediately consumed by a return needs that expression as well. Follow
// only direct AST edges, never text in comments or a nearby nested scope.
fn decision_span(node: Node, line: usize, source: &[u8]) -> Option<(usize, usize)> {
    fn uses_binding(write: Node, read: Node, source: &[u8]) -> bool {
        let mut names = HashSet::new();
        local_reads(read, source, &mut names);
        consumes_binding(write, source, &mut names)
    }

    fn simple_arm(mut arm: Node, source: &[u8]) -> bool {
        // Unwrap the grammar's else and block/statement-list containers.
        for _ in 0..3 {
            if !matches!(
                arm.kind(),
                "else_clause"
                    | "block"
                    | "statement_block"
                    | "compound_statement"
                    | "statement_list"
            ) {
                break;
            }
            let Some(first) = arm.named_child(0) else {
                return false;
            };
            match arm.named_child_count() {
                1 => arm = first,
                2 => {
                    return arm
                        .named_child(1)
                        .is_some_and(|last| is_exit(last) && uses_binding(first, last, source));
                }
                _ => return false,
            }
        }
        is_exit(arm) || binding(arm).is_some()
    }

    for current in std::iter::successors(Some(node), |n| n.parent()).take(12) {
        if is_function(current.kind()) || is_comment_node(&current) {
            break;
        }
        if matches!(current.kind(), "if_statement" | "if_expression" | "if") {
            let first = current.start_position().row + 1;
            let last = end_line(current);
            if last - first > 9 || current.byte_range().len() > 512 {
                break;
            }
            let yes = current.child_by_field_name("consequence")?;
            let no = current.child_by_field_name("alternative");
            let condition = guard_input(current)?;
            let on_test = line <= end_line(condition);
            let on_else = no.is_some_and(|alt| alt.start_position().row + 1 == line);
            // Skip chains (including Python's repeated alternative fields).
            if last - first <= 7
                && (on_test || on_else)
                && simple_arm(yes, source)
                && no.is_none_or(|alt| {
                    simple_arm(alt, source) && alt.end_byte() == current.end_byte()
                })
            {
                // A guard returning a value and its immediate fallback
                // form the two outcomes even without an explicit else.
                let last = current
                    .next_named_sibling()
                    .filter(|next| {
                        no.is_none()
                            && ends_in_exit(yes)
                            && is_exit(*next)
                            && end_line(*next) == last + 1
                            && next.byte_range().len() <= 96
                    })
                    .map_or(last, end_line);
                // Show what a threshold tests when its input was computed
                // just before the decision, even for a match on the else.
                if let Some(prev) = current.prev_named_sibling() {
                    let start = prev.start_position().row + 1;
                    if first - start <= 2
                        && current.end_byte() - prev.start_byte() <= 512
                        && uses_binding(prev, condition, source)
                    {
                        return Some((start, last));
                    }
                }
                return Some((first, last));
            }
            // A compact fallback may assign the same destination as the
            // success path after a guard. Keep the two writes together.
            if let Some(other) = no.filter(|a| line >= a.start_position().row + 1) {
                fn terminal_write(mut arm: Node) -> Option<Node> {
                    for _ in 0..3 {
                        if !matches!(
                            arm.kind(),
                            "else_clause"
                                | "block"
                                | "statement_block"
                                | "compound_statement"
                                | "statement_list"
                        ) {
                            break;
                        }
                        arm = arm.named_child(arm.named_child_count().checked_sub(1)?)?;
                    }
                    single_binding(arm)
                }
                if let (Some(a), Some(b)) = (terminal_write(yes), terminal_write(other)) {
                    if other.end_byte() == current.end_byte()
                        && source[a.byte_range()] == source[b.byte_range()]
                    {
                        return Some((first, last));
                    }
                }
            }
            break;
        }
        if let Some(target) = single_binding(current) {
            // An exception between a producer and its return changes whether
            // the value can escape. Only bridge a guard testing that same local.
            let exit = current.next_named_sibling().and_then(|next| {
                if is_exit(next) {
                    return Some(next);
                }
                // One comment on either side still counts toward both limits.
                let code = |n| {
                    if is_comment_node(&n) {
                        n.next_named_sibling()
                    } else {
                        Some(n)
                    }
                };
                let next = code(next)?;
                let ret = code(next.next_named_sibling()?)?;
                if ret.end_byte() - current.start_byte() > 512
                    || current.has_error()
                    || ret.has_error()
                    || !matches!(
                        statement(ret).kind(),
                        "return_statement" | "return_expression"
                    )
                    || !matches!(
                        target.kind(),
                        "identifier" | "variable_name" | "simple_identifier"
                    )
                    || next.has_error()
                    || !matches!(
                        statement(guard_exit(next)?).kind(),
                        "raise_statement" | "throw_statement"
                    )
                {
                    return None;
                }
                uses_binding(current, guard_input(statement(next))?, source).then_some(ret)
            });
            if let Some(exit) = exit {
                let first = current.start_position().row + 1;
                let last = end_line(exit);
                if last - first <= 5
                    && exit.end_byte() - current.start_byte() <= 512
                    && uses_binding(current, exit, source)
                {
                    return Some((first, last));
                }
            }
        }
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Depth {
    Anchors,
    Bindings,
    Arguments,
}

fn collect_result_lines(
    result: &SearchResult,
    source: &OutlineSource,
    exact: Option<&str>,
    include_dependencies: bool,
) -> OutlineLines {
    let depth = if include_dependencies {
        Depth::Arguments
    } else {
        Depth::Anchors
    };
    collect_at_depth(result, source, exact, depth)
}

// Share the lexical short-body limits with assignments whose functions
// are siblings of the first token rather than ancestors of it.
const SHORT_BODY_RANK: usize = 6;
const SHORT_BODY_LINES: usize = 24;
const SHORT_BODY_EXTRA: usize = 20;

// The last standalone call before a return can mutate the value being
// returned or set a status field. Keep this short success path together.
pub(super) fn terminal_call(body: Node<'_>) -> Option<std::ops::RangeInclusive<usize>> {
    let ret = body.named_child(body.named_child_count().checked_sub(1)?)?;
    if ret.kind() != "return_statement" || ret.has_error() {
        return None;
    }
    let prev = ret.prev_named_sibling()?;
    if prev.kind() != "expression_statement"
        || prev.has_error()
        || !matches!(
            prev.named_child(0)?.kind(),
            "call_expression" | "invocation_expression" | "method_invocation"
        )
        || ret.end_byte() - prev.start_byte() > 240
    {
        return None;
    }
    let (start, end) = (prev.start_position().row + 1, end_line(ret));
    (end - start <= 3).then_some(start..=end)
}

fn collect_at_depth(
    result: &SearchResult,
    source: &OutlineSource,
    exact: Option<&str>,
    depth: Depth,
) -> OutlineLines {
    use OutlineLineType::*;
    let include_dependencies = depth != Depth::Anchors;
    let mut selected = BTreeMap::new();
    let mut closings = HashMap::new();
    let focused = focused(result);
    let matches = matched_lines(result);
    let mut anchors = Vec::new();
    // A lexical result can straddle several definitions. Preserve compact
    // high-density units, within their original ranked span, before outlining
    // larger bodies. Literal and focused searches keep their own policy.
    let mut complete = HashSet::new();
    let mut short_bodies = Vec::new();
    // Quoted operands still contribute to relevance and page order. Their
    // rank alone must not open an entire short body before the literal
    // branch and named-pair passes can check the evidence and page budget.
    let ranked = !focused
        && !source.literal_query
        && exact.is_none()
        && result.rank.is_some_and(|r| r <= SHORT_BODY_RANK);
    let mut room = if ranked
        && result
            .matched_keywords
            .as_ref()
            .is_some_and(|k| k.len() >= 2)
    {
        32
    } else {
        0
    };
    let mut decisions = Vec::new();
    let mut label_room = MAX_ADDED;
    let mut deps = HashSet::new();
    let start = (!matches.contains(&result.lines.0)).then_some(&result.lines.0);
    for &line in matches.iter().chain(start) {
        let Some(node) = source.node_at(line) else {
            continue;
        };
        let matched = line != result.lines.0 || matches.contains(&line);
        if let Some((first, last)) = exact
            .filter(|_| matched && !focused && label_room > 0)
            .and_then(|q| branch::invocation_label(node, source, line, q))
        {
            let added = (first..=last).filter(|n| !selected.contains_key(n)).count();
            if added <= label_room {
                label_room -= added;
                for n in first..=last {
                    selected.entry(n).or_insert(NestedContext);
                }
            }
        }
        if include_dependencies && decisions.len() < 16 {
            if let Some(span) = decision_span(node, line, source.text.as_bytes()) {
                if decisions.last() != Some(&span) {
                    decisions.push(span);
                }
            }
        }
        if include_dependencies && matched {
            if focused {
                anchors.push(node);
            } else {
                local_dependencies(node, source.text.as_bytes(), &mut deps, false, false);
            }
        }
        if !focused {
            if let Some(function) =
                std::iter::successors(Some(node), |n| n.parent()).find(|n| is_function(n.kind()))
            {
                let first = function.start_position().row + 1;
                let last = end_line(function);
                let compact = first >= result.lines.0
                    && last <= result.lines.1
                    && last.saturating_sub(first) < 32
                    && function.byte_range().len() <= 2400;
                if ranked && compact && first == line && matches.contains(&first) {
                    if let Some(tail) = function.child_by_field_name("body").and_then(terminal_call)
                    {
                        deps.extend(tail);
                    }
                }
                if ranked
                    && compact
                    && !function.has_error()
                    && short_bodies.last() != Some(&(first, last))
                {
                    short_bodies.push((first, last));
                }
                if room > 0 && compact && complete.insert(first) && !function.has_error() {
                    let hits = matches
                        .iter()
                        .filter(|&&n| (first..=last).contains(&n))
                        .count();
                    let len = last.saturating_sub(first) + 1;
                    let extra = len.saturating_sub(hits);
                    if extra <= room
                        && (hits >= 2 && hits * 8 >= len || len <= 8 && matches.contains(&first))
                    {
                        room -= extra;
                        for n in first..=last {
                            selected.entry(n).or_insert(NestedContext);
                        }
                    }
                }
                let full = exact.is_some_and(|q| {
                    function_name(function)
                        .and_then(|name| name.utf8_text(source.text.as_bytes()).ok())
                        .is_some_and(|name| name.eq_ignore_ascii_case(q))
                }) && first >= result.lines.0
                    && last <= result.lines.1
                    && last - first < FULL_LINES
                    && function.end_byte() - function.start_byte() <= FULL_BYTES;
                if full {
                    for row in first..=last {
                        selected.insert(row, FunctionSignature);
                    }
                } else if first == line && last - first > 20 && matches.contains(&line) {
                    outer_branches(function, source, &mut deps);
                }
            }
        }
        let omit = focused.then(|| redundant_dispatch_headers(node, source.text));
        for context in source.parents(node) {
            let row = context.start_line;
            if omit.as_ref().is_some_and(|headers| headers.contains(&row)) {
                continue;
            }
            if row < result.lines.0 && !focused {
                for (start, end, _) in &context.preceding_comments {
                    for l in *start..=*end {
                        selected.entry(l).or_insert(ParentContext);
                    }
                }
            }
            let kind = if is_function(&context.node_type) {
                FunctionSignature
            } else if row < result.lines.0 {
                ParentContext
            } else {
                NestedContext
            };
            selected.entry(row).or_insert(kind);
            let end = context.end_line;
            if let Some(last) = source.lines.get(end.saturating_sub(1)) {
                let close = last.trim_start();
                if end > row
                    && (close.starts_with('}')
                        || close == "end"
                        || (context.node_type == "function_definition"
                            && close.starts_with("return ")
                            && source
                                .node_at(end)
                                .filter(|n| n.kind() == "return_statement")
                                .and_then(|n| n.parent()?.parent())
                                .is_some_and(|n| {
                                    n.kind() == "function_definition"
                                        && n.start_position().row + 1 == row
                                })))
                {
                    selected.entry(end).or_insert(ClosingBrace);
                    closings.entry(end).or_insert(context);
                }
            }
        }
    }
    // Supplemental functions and related definitions can enter compaction
    // without going through the operation group. Keep the complete decorator
    // and signature for an exact declaration span on every budget attempt.
    if focused && result.code.trim_start().starts_with('@') {
        if let Some(function) = source
            .tree
            .as_ref()
            .and_then(|tree| super::support::focus_node(tree.root_node(), result.lines))
            .filter(|f| {
                f.parent()
                    .is_some_and(|p| p.kind() == "decorated_definition")
            })
        {
            for line in result.lines.0..=header_end(function, source.text.as_bytes()) {
                selected.entry(line).or_insert(FunctionSignature);
            }
        }
    }
    selected.entry(result.lines.0).or_insert(FunctionSignature);
    for &l in &matches {
        selected.insert(l, MatchedLine);
    }
    // Anchors and their enclosing conditions are already visible. Charge
    // the shared dependency budget only for additional lines.
    // Reserve the rest of a short statement before tracing earlier writes.
    // Otherwise a dependency-heavy first hit can leave a later hit as the
    // middle of an assertion, call or conditional assignment.
    for &node in &anchors {
        for stmt in std::iter::successors(Some(node), |n| n.parent()).take(24) {
            if is_function(stmt.kind()) || is_guard(stmt.kind()) {
                break;
            }
            let first = stmt.start_position().row + 1;
            let last = end_line(stmt);
            if last.saturating_sub(first) >= 8 || stmt.byte_range().len() > 800 {
                break;
            }
            if stmt.parent().is_some_and(|p| {
                matches!(
                    p.kind(),
                    "block"
                        | "statement_block"
                        | "statement_list"
                        | "compound_statement"
                        | "body_statement"
                )
            }) {
                if last > first && last - first < MAX_ADDED.saturating_sub(deps.len()) {
                    deps.extend((first..=last).filter(|l| !selected.contains_key(l)));
                }
                break;
            }
        }
    }
    for node in anchors {
        local_dependencies(
            node,
            source.text.as_bytes(),
            &mut deps,
            true,
            depth == Depth::Arguments,
        );
        deps.retain(|row| !selected.contains_key(row));
    }
    // Complete a decision atomically from the unused dependency allowance.
    // Do not displace the source matches or their reaching definitions.
    let mut room = MAX_ADDED.saturating_sub(deps.len()).min(8);
    for (first, last) in decisions {
        let added = (first..=last)
            .filter(|n| !selected.contains_key(n) && !deps.contains(n))
            .count();
        if added <= room {
            room -= added;
            deps.extend((first..=last).filter(|n| !selected.contains_key(n)));
        }
    }
    for l in deps {
        selected.entry(l).or_insert(NestedContext);
    }
    // Density is more reliable after restoring control flow. A method
    // may have only one literal hit but show nearly all its other lines.
    // A signature or its immediately preceding documentation can be
    // the only lexical match for a decision. Keep bounded, self-contained
    // units whole when the top-ranked excerpt would omit their behavior.
    let mut allowance = SHORT_BODY_EXTRA;
    for (first, last) in short_bodies {
        let len = last - first + 1;
        let missing = len - selected.range(first..=last).count();
        let direct =
            result.lines == (first, last) && len <= 8 && selected.get(&first) == Some(&MatchedLine);
        let central = result.rank.is_some_and(|rank| rank <= 3)
            && (len <= 14 && matches.contains(&first)
                || result.lines.1 - result.lines.0 < 48
                    && first.saturating_sub(result.lines.0) <= 8)
            && (matches.contains(&first)
                || matches.iter().any(|&n| n < first && first - n <= 6)
                || len - missing >= 3);
        if missing <= allowance
            && (direct
                || missing <= 3 && missing * 4 <= len
                || central && len <= SHORT_BODY_LINES
                || missing <= 6 && missing * 3 <= len)
        {
            for n in first..=last {
                selected.entry(n).or_insert(NestedContext);
            }
            allowance -= missing;
        }
    }
    if include_dependencies && exact.is_none() && (ranked || focused) {
        decisions::complete(result, source, &mut selected);
    }
    // An omitted branch separator can reverse the meaning of two adjacent
    // statements, especially in unbraced conditionals. Only fill a single
    // missing line between two selected source lines.
    let separators: Vec<_> = selected
        .keys()
        .filter_map(|&line| {
            let middle = line.checked_add(1)?;
            // A bare loop jump is often the entire body of a guard or
            // handler. A blank line before the next statement does not
            // make that control transfer optional.
            if !selected.contains_key(&middle)
                && (selected.contains_key(&(middle + 1))
                    || selected.contains_key(&(middle + 2))
                        && source.lines.get(middle)?.trim().is_empty())
                && matches!(
                    source.lines.get(line)?.trim(),
                    "break" | "break;" | "continue" | "continue;"
                )
                && source.node_at(middle).is_some_and(loop_jump)
            {
                return Some(middle);
            }
            if selected.contains_key(&middle) || !selected.contains_key(&middle.checked_add(1)?) {
                return None;
            }
            // Keep the exit of a visible guard, without expanding a table
            // of unrelated return values just because its braces are shown.
            let exit = source.lines.get(line)?.trim();
            let before_else = source
                .lines
                .get(middle)?
                .trim_start()
                .trim_start_matches('}')
                .trim_start()
                .strip_prefix("else")
                .is_some_and(|s| s.is_empty() || s.starts_with([':', ' ', '{', '\t']));
            let closing = closings
                .get(&(middle + 1))
                .filter(|ctx| ranked && is_function(&ctx.node_type));
            let terminal = closing.is_some();
            if (ranked || focused)
                && source.lines.get(line)?.len() <= 120
                && (terminal || before_else || matches!(exit, "return" | "return;"))
                && (closing.is_some_and(|ctx| terminal::isolated_statement(source, ctx))
                    || source.node_at(middle).is_some_and(|n| {
                        matches!(
                            n.kind(),
                            "return_statement"
                                | "return_expression"
                                | "raise_statement"
                                | "throw_statement"
                        ) && (terminal || n.start_position().row + 1 == middle)
                            && end_line(n) == middle
                    }))
            {
                return Some(middle);
            }
            matches!(
                source.lines.get(line)?.trim(),
                "else" | "else:" | "else {" | "} else {" | "finally:" | "} finally {"
            )
            .then_some(middle)
        })
        .collect();
    for line in separators {
        selected.insert(line, NestedContext);
    }
    selected.retain(|&line, _| {
        line > 0
            && line <= source.lines.len()
            && (!focused || (result.lines.0..=result.lines.1).contains(&line))
    });
    if focused {
        // A gap marker costs more than a blank line or closing delimiter and
        // can incorrectly imply that a step in a calculation was omitted.
        let mut separators = Vec::new();
        // In an otherwise dense outline a guard can be followed by only
        // one or two operations before the enclosing block closes. Keep the
        // effect along with the guard, with a fixed allowance per excerpt.
        let mut effects = if include_dependencies
            && selected.len() * 2 > result.lines.1.saturating_sub(result.lines.0)
        {
            4
        } else {
            0
        };
        let mut prev = None;
        for &line in selected.keys() {
            if let Some(first) = prev {
                if line - first <= 3
                    && source.lines[first - 1..line - 1].iter().all(|s| {
                        s.len() < 24
                            && matches!(
                                s.trim(),
                                "" | "}" | "};" | "});" | ")" | ");" | "]" | "];" | "}," | "end"
                            )
                    })
                {
                    separators.extend(first..line);
                } else if (1..=effects).contains(&(line - first))
                    && {
                        let gap = &source.lines[first - 1..line - 1];
                        let count = gap.iter().filter(|s| !s.trim().is_empty()).count();
                        match source.lines[line - 1].trim() {
                            "}" | "};" | "end" => {
                                count <= 2 && matches!(source.lines[first - 2].trim(), "}" | "end")
                            }
                            "} else {" => {
                                count <= 3
                                    && gap.iter().any(|s| {
                                        let s = s.trim_start();
                                        s.starts_with("if ") || s.starts_with("if(")
                                    })
                            }
                            _ => false,
                        }
                    }
                    && source.lines[first - 1..line - 1]
                        .iter()
                        .all(|s| s.len() <= 100)
                {
                    effects -= line - first;
                    separators.extend(first..line);
                }
            }
            prev = Some(line + 1);
        }
        for row in separators {
            selected.insert(row, NestedContext);
        }
    }
    if depth == Depth::Arguments && exact.is_none() && (focused || ranked) {
        adjacent::close(result, source, &mut selected);
    }
    if include_dependencies
        && exact.is_none()
        && (focused || !source.literal_query && result.rank.is_some_and(|rank| rank <= 12))
    {
        terminal::complete(result, source, &mut selected);
    }
    (selected.into_iter().collect(), closings)
}

/// Returns one-based absolute lines in source order, including declarations,
/// controlling conditions and direct local dependencies of the matches.
pub fn collect_outline_lines(
    result: &SearchResult,
    file_path: &str,
    file_cache: &HashMap<PathBuf, Arc<String>>,
) -> OutlineLines {
    if prepared(result) {
        let lines = prepared_lines(result)
            .filter_map(|(number, _)| number.map(|line| (line, OutlineLineType::MatchedLine)))
            .collect();
        return (lines, HashMap::new());
    }
    let Some(content) = file_cache.get(Path::new(file_path)) else {
        return Default::default();
    };
    file_outline(&[result], &OutlineSource::new(file_path, content), None)
}

/// Include the short bodies that the text renderer fills between anchors.
/// Freezing an expanded excerpt must not drop those existing rows.
pub(super) fn focused_rows(
    result: &SearchResult,
    content: &str,
) -> std::collections::HashSet<usize> {
    let source = OutlineSource::new(&result.file, content);
    let (lines, closings) = collect_result(result, &source, None);
    outline_rows(
        lines.into_iter(),
        &source.lines,
        &result.file,
        &closings,
        0,
        false,
    )
    .into_iter()
    .filter(|row| !row.oversized_context())
    .filter_map(|row| row.number)
    .collect()
}

/// Budget the actual focused excerpt, preserving the original line mapping
/// in the gaps. Clear matched_lines on the resulting prepared excerpt.
pub(super) fn compact_outline(result: &SearchResult, include_dependencies: bool) -> String {
    let depths = if include_dependencies {
        &[Depth::Arguments]
    } else {
        &[Depth::Anchors]
    };
    compact_at_depths(result, depths, |_| true)
}

/// A lexical supplement may end in a generic validation or conversion
/// call. Keep its local bindings, but only reconstruct whole arguments
/// when the relationship to this helper has been established.
pub(super) fn compact_support(result: &SearchResult, dependencies: bool) -> String {
    if dependencies && result.call_site.is_none() {
        compact_at_depths(result, &[Depth::Bindings], |_| true)
    } else {
        compact_outline(result, dependencies)
    }
}

// Caller context has its own small allowance. Drop field reconstruction
// before dropping the definitions of guard inputs. Reuse one parse.
pub(super) fn compact_caller(result: &SearchResult, lines: usize, bytes: usize) -> Option<String> {
    let fits = |code: &str| code.len() <= bytes && code.lines().count() <= lines;
    let code = compact_at_depths(
        result,
        &[Depth::Arguments, Depth::Bindings, Depth::Anchors],
        fits,
    );
    fits(&code).then_some(code)
}

fn compact_at_depths(
    result: &SearchResult,
    depths: &[Depth],
    fits: impl Fn(&str) -> bool,
) -> String {
    let cache = create_file_content_cache(&[result]);
    let Some(source) = cache.get(Path::new(&result.file)) else {
        return result.code.clone();
    };
    let parsed = OutlineSource::new(&result.file, source);
    // A cached search range can be stale if the source changed. Preserve
    // the original result for the caller's normal size check in that case.
    if result.lines.0 == 0 || result.lines.0 > result.lines.1 || result.lines.1 > parsed.lines.len()
    {
        return result.code.clone();
    }
    for &depth in depths {
        let (lines, _) = collect_at_depth(result, &parsed, None, depth);
        let view = compact_rows(
            result.lines,
            lines.into_iter().map(|(n, _)| (n, parsed.lines[n - 1])),
        );
        if fits(&view) {
            return view;
        }
    }
    result.code.clone()
}

pub(super) fn compact_rows<'a>(
    span: (usize, usize),
    lines: impl Iterator<Item = (usize, &'a str)>,
) -> String {
    let mut output = Vec::new();
    let mut next = span.0;
    let gap = |count| {
        let plural = if count == 1 { "" } else { "s" };
        format!("... {count} line{plural} omitted ...")
    };
    for (line, text) in lines {
        if line > next {
            output.push(gap(line - next));
        }
        output.push(text.to_owned());
        next = line + 1;
    }
    if next <= span.1 {
        output.push(gap(span.1 - next + 1));
    }
    output.join("\n")
}

#[allow(clippy::too_many_arguments)]
/// Render lines with proper gaps and ellipsis
pub fn render_outline_lines(
    lines: &[(usize, OutlineLineType)],
    file_path: &str,
    displayed_lines: &mut std::collections::HashSet<usize>,
    displayed_content: &mut Vec<String>,
    displayed_ellipsis_ranges: &mut Vec<(usize, usize)>,
    keywords: &Option<Vec<String>>,
    closing_brace_contexts: &std::collections::HashMap<usize, crate::models::ParentContext>,
    last_displayed_per_file: &mut std::collections::HashMap<String, usize>,
    file_cache: &HashMap<PathBuf, Arc<String>>,
) {
    if lines.is_empty() {
        return;
    }

    // Get the source file from cache
    let file_path_buf = PathBuf::from(file_path);
    let source = match file_cache.get(&file_path_buf) {
        Some(content) => content,
        None => return,
    };
    let source_lines: Vec<&str> = source.lines().collect();

    let mut last = *last_displayed_per_file.get(file_path).unwrap_or(&0);
    let fresh = lines
        .iter()
        .copied()
        .filter(|(n, _)| !displayed_lines.contains(n));
    let paint = highlights(keywords.as_deref().unwrap_or_default());
    for row in outline_rows(
        fresh,
        &source_lines,
        file_path,
        closing_brace_contexts,
        last,
        false,
    ) {
        if let Some(n) = row.number {
            if last > 0 && n > last + 1 {
                print_ellipsis_once(last + 1, n - 1, displayed_ellipsis_ranges);
            }
            if row.oversized_context() {
                println!("... oversized context omitted at line {n} ...");
                last = n;
                continue;
            }
            print_line_once(
                n,
                &highlight(&row.text, paint.as_ref()),
                displayed_lines,
                displayed_content,
                row.dimmed(),
            );
            last = n;
        }
    }
    last_displayed_per_file.insert(file_path.to_string(), last);
}

#[derive(Clone)]
struct OutlineRow {
    number: Option<usize>,
    text: String,
    kind: OutlineLineType,
}

impl OutlineRow {
    // A single incidental parent (e.g. a bundled JS module) can be larger
    // than a whole implementation even in an uncapped search.
    fn oversized_context(&self) -> bool {
        self.kind != OutlineLineType::MatchedLine && self.text.len() > FULL_BYTES
    }

    fn dimmed(&self) -> bool {
        !matches!(
            self.kind,
            OutlineLineType::FunctionSignature | OutlineLineType::MatchedLine
        )
    }
}

// Keep terminal decoration out of source accounting, selection and paging.
// An escape sequence can cost more tokens than the identifier it wraps.
fn highlights(keywords: &[String]) -> Option<Regex> {
    if !colored::control::SHOULD_COLORIZE.should_colorize() {
        return None;
    }
    // Match the original row once. In successive replacements a numeric
    // keyword could otherwise match the escape codes from a previous pass.
    let mut patterns = Vec::new();
    for keyword in keywords {
        let pattern = match keyword.strip_prefix('"').and_then(|k| k.strip_suffix('"')) {
            Some(inner) if !inner.is_empty() => regex::escape(inner),
            None if !keyword.is_empty() => format!(r"(?i:{})", regex::escape(keyword)),
            _ => continue,
        };
        patterns.push(pattern);
    }
    if patterns.is_empty() {
        return None;
    }
    Regex::new(&patterns.join("|")).ok()
}

fn highlight<'a>(text: &'a str, pattern: Option<&Regex>) -> std::borrow::Cow<'a, str> {
    use colored::*;
    let Some(re) = pattern else {
        return std::borrow::Cow::Borrowed(text);
    };
    re.replace_all(text, |caps: &regex::Captures| {
        caps[0].bright_yellow().bold().to_string()
    })
}

// Assemble actual rows before budgeting. Both formats can add context from
// disk beyond the selected source ranges. Text also fills short gaps and
// labels closing delimiters.
fn outline_rows(
    lines: impl Iterator<Item = (usize, OutlineLineType)>,
    source_lines: &[&str],
    file_path: &str,
    closing_brace_contexts: &HashMap<usize, ParentContext>,
    last_displayed: usize,
    xml: bool,
) -> Vec<OutlineRow> {
    render_outline(
        lines,
        source_lines,
        file_path,
        closing_brace_contexts,
        last_displayed,
        xml,
        |_| true,
    )
}

fn render_outline(
    lines: impl Iterator<Item = (usize, OutlineLineType)>,
    source_lines: &[&str],
    file_path: &str,
    closing_brace_contexts: &HashMap<usize, ParentContext>,
    mut last_displayed: usize,
    xml: bool,
    may_fill: impl Fn(usize) -> bool,
) -> Vec<OutlineRow> {
    let mut rows = Vec::new();
    // Track which blocks actually had ellipsis shown (and meet size requirements)
    let mut blocks_with_gaps_shown = std::collections::HashSet::new();
    for (line_num, line_type) in lines {
        // Handle gap from last displayed line
        if last_displayed > 0 && line_num > last_displayed.saturating_add(1) {
            let gap_size = line_num - last_displayed - 1;

            // Preserve tiny complete brace-delimited bodies. A few omitted
            // statements in the middle of a longer body stay omitted.
            if !xml
                && gap_size < 5
                && (last_displayed + 1..line_num).all(&may_fill)
                && source_lines
                    .get(last_displayed..line_num - 1)
                    .is_some_and(|gap| {
                        gap.iter().all(|line| line.trim().is_empty())
                            || (source_lines[last_displayed - 1].trim_end().ends_with('{')
                                && (line_type == OutlineLineType::ClosingBrace
                                    || gap
                                        .iter()
                                        .rev()
                                        .map(|line| line.trim())
                                        .find(|line| !line.is_empty())
                                        == Some("}")))
                    })
            {
                for gap_line in (last_displayed + 1)..line_num {
                    if gap_line > 0 && gap_line <= source_lines.len() {
                        rows.push(OutlineRow {
                            number: Some(gap_line),
                            text: source_lines[gap_line - 1].to_owned(),
                            kind: OutlineLineType::NestedContext,
                        });
                    }
                }
            } else {
                // Mark omitted code even for short gaps.
                rows.push(OutlineRow {
                    number: None,
                    text: "...".to_owned(),
                    kind: OutlineLineType::NestedContext,
                });

                // Track which blocks had ellipsis shown within them
                for (brace_line, context) in closing_brace_contexts {
                    let block_size = context.end_line.saturating_sub(context.start_line);

                    // Only mark if:
                    // 1. Block is >20 lines
                    // 2. The ellipsis gap occurs WITHIN the block boundaries (not spanning entire block)
                    if block_size > 20 {
                        // Check if this gap is within the block (some content is hidden)
                        let gap_within_block = (last_displayed + 1) > context.start_line
                            && (line_num - 1) < context.end_line;
                        if gap_within_block {
                            blocks_with_gaps_shown.insert(*brace_line);
                        }
                    }
                }
            }
        }

        // Keep the source plain until after the budget check.
        if line_num > 0 && line_num <= source_lines.len() {
            let mut line_content = source_lines[line_num - 1].to_string();

            // Add smart comment for closing braces (only for blocks >20 lines with gaps shown)
            if !xml
                && line_type == OutlineLineType::ClosingBrace
                && blocks_with_gaps_shown.contains(&line_num)
            {
                let context = closing_brace_contexts.get(&line_num).unwrap();
                let file_extension = crate::language::factory::effective_extension(
                    Path::new(file_path),
                    source_lines.first().copied(),
                );
                let context_text = truncate_label(
                    &extract_context_text(&context.context_line, &context.node_type),
                    120,
                );

                // Indentation-based languages often end a block with a
                // real statement. Keep that numbered line copyable and
                // distinguish the outline label from source comments.
                let original = source_lines[line_num - 1].trim();
                if original != "end" && original.chars().any(char::is_alphanumeric) {
                    rows.push(OutlineRow {
                        number: Some(line_num),
                        text: line_content,
                        kind: line_type,
                    });
                    rows.push(OutlineRow {
                        number: None,
                        text: format_closing_comment("", file_extension, &context_text)
                            .trim_start()
                            .to_owned(),
                        kind: OutlineLineType::ClosingBrace,
                    });
                    last_displayed = line_num;
                    continue;
                }
                line_content =
                    format_closing_comment(line_content.trim_end(), file_extension, &context_text);
            }

            rows.push(OutlineRow {
                number: Some(line_num),
                text: line_content,
                kind: line_type,
            });
        }
        last_displayed = line_num;
    }
    rows
}

pub fn print_line_once(
    line_num: usize,
    content: &str,
    displayed_lines: &mut std::collections::HashSet<usize>,
    displayed_content: &mut Vec<String>,
    is_dimmed: bool,
) {
    // Only print if we haven't displayed this line already
    if !displayed_lines.contains(&line_num) {
        use colored::*;
        if is_dimmed {
            println!("{:<4} {}", line_num, content.dimmed());
        } else {
            println!("{:<4} {}", line_num, content);
        }
        displayed_lines.insert(line_num);
        displayed_content.push(content.to_string());
    }
}

/// Get the comment prefix for a given file extension
fn get_comment_prefix(extension: &str) -> &'static str {
    match extension {
        // C-style comments
        "rs" | "c" | "h" | "cpp" | "cc" | "cxx" | "hpp" | "hxx" | "java" | "js" | "jsx" | "ts"
        | "tsx" | "cs" | "swift" | "go" | "php" | "qml" | "sol" => "//",

        // Python-style comments
        "py" | "rb" | "cr" | "sh" | "bash" | "pl" | "r" | "yaml" | "yml" => "#",
        "hs" | "lhs" => "--",

        // HTML-style comments
        "md" | "markdown" => "<!--",

        // Other comment styles could be added here
        // For now, default to // for unknown extensions
        _ => "//",
    }
}

/// Format a closing comment for the specific file type
pub fn format_closing_comment(line_content: &str, extension: &str, context_text: &str) -> String {
    match extension {
        "md" | "markdown" => {
            // For markdown, use HTML-style comments with proper closing
            format!("{} <!-- {} -->", line_content, context_text)
        }
        _ => {
            // For all other languages, use the simple comment prefix format
            let comment_prefix = get_comment_prefix(extension);
            format!("{} {} {}", line_content, comment_prefix, context_text)
        }
    }
}

/// Extract meaningful text from a context line for the closing brace comment
fn extract_context_text(context_line: &str, node_type: &str) -> String {
    let trimmed = context_line.trim();

    // Handle different construct types with specific extraction logic
    match node_type {
        // Functions - extract function name
        "function_item" | "function_definition" | "method_definition" | "function" => {
            extract_function_name(trimmed)
        }

        // Control flow - extract the condition/iterator
        "if_statement" | "if_expression" => extract_if_condition(trimmed),
        "for_statement" | "for_expression" => extract_for_condition(trimmed),
        "while_statement" | "while_expression" => extract_while_condition(trimmed),
        "match_statement" | "match_expression" => extract_match_expression(trimmed),

        // Structural items
        "impl_item" => extract_impl_target(trimmed),
        "struct_item" => extract_struct_name(trimmed),

        // Markdown-specific constructs
        "atx_heading" => extract_markdown_header(trimmed),
        "setext_heading" => extract_markdown_header(trimmed),
        "fenced_code_block" => extract_markdown_code_block(trimmed),
        "pipe_table" => extract_markdown_table(trimmed),
        "list" => extract_markdown_list(trimmed),
        "block_quote" => extract_markdown_blockquote(trimmed),

        // Default: take first meaningful part
        _ => extract_default_context(trimmed),
    }
}

/// Extract function name from function definition
fn extract_function_name(line: &str) -> String {
    // Look for patterns like "fn function_name", "def function_name", "function function_name", etc.
    if let Some(fn_pos) = line.find("fn ") {
        let after_fn = &line[fn_pos + 3..];
        if let Some(name_end) = after_fn.find('(') {
            return format!("function {}", after_fn[..name_end].trim());
        }
    }

    if let Some(def_pos) = line.find("def ") {
        let after_def = &line[def_pos + 4..];
        if let Some(name_end) = after_def.find('(') {
            return format!("function {}", after_def[..name_end].trim());
        }
    }

    // For other languages, look for common patterns (ensure word boundaries)
    for keyword in &["function", "func", "def", "public", "private", "static"] {
        // Use word boundary to avoid matching inside other words
        if let Some(pos) = line.find(&format!("{} ", keyword)) {
            let after_keyword = &line[pos + keyword.len() + 1..];
            let words: Vec<&str> = after_keyword.split_whitespace().collect();
            if !words.is_empty() {
                let name = words[0].split('(').next().unwrap_or(words[0]);
                return format!("function {}", name);
            }
        }
    }

    // Fallback: just take the first word that looks like an identifier
    let words: Vec<&str> = line.split_whitespace().collect();
    for word in words {
        if !word.is_empty() && word.chars().next().unwrap().is_alphabetic() {
            return format!("function {}", word.split('(').next().unwrap_or(word));
        }
    }

    "function".to_string()
}

// Byte slicing could panic on a Unicode identifier or translated comment.
fn truncate_label(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text.to_owned(),
    }
}

/// Extract if condition
fn extract_if_condition(line: &str) -> String {
    if let Some(if_pos) = line.find("if") {
        let after_if = &line[if_pos + 2..].trim_start();
        let condition = after_if.split('{').next().unwrap_or(after_if).trim();
        let truncated = truncate_label(condition, 15);
        format!("if {}", truncated)
    } else {
        "if".to_string()
    }
}

/// Extract for loop condition
fn extract_for_condition(line: &str) -> String {
    if let Some(for_pos) = line.find("for") {
        let after_for = &line[for_pos + 3..].trim_start();
        let condition = after_for.split('{').next().unwrap_or(after_for).trim();
        let truncated = truncate_label(condition, 15);
        format!("for {}", truncated)
    } else {
        "for".to_string()
    }
}

/// Extract while condition
fn extract_while_condition(line: &str) -> String {
    if let Some(while_pos) = line.find("while") {
        let after_while = &line[while_pos + 5..].trim_start();
        let condition = after_while.split('{').next().unwrap_or(after_while).trim();
        let truncated = truncate_label(condition, 15);
        format!("while {}", truncated)
    } else {
        "while".to_string()
    }
}

/// Extract match expression
fn extract_match_expression(line: &str) -> String {
    if let Some(match_pos) = line.find("match") {
        let after_match = &line[match_pos + 5..].trim_start();
        let expression = after_match.split('{').next().unwrap_or(after_match).trim();
        let truncated = truncate_label(expression, 15);
        format!("match {}", truncated)
    } else {
        "match".to_string()
    }
}

/// Extract impl target
fn extract_impl_target(line: &str) -> String {
    if let Some(impl_pos) = line.find("impl") {
        let after_impl = &line[impl_pos + 4..].trim_start();
        let target = after_impl.split('{').next().unwrap_or(after_impl).trim();
        let truncated = truncate_label(target, 15);
        format!("impl {}", truncated)
    } else {
        "impl".to_string()
    }
}

/// Extract struct name
fn extract_struct_name(line: &str) -> String {
    if let Some(struct_pos) = line.find("struct") {
        let after_struct = &line[struct_pos + 6..].trim_start();
        let name = after_struct
            .split_whitespace()
            .next()
            .unwrap_or("")
            .split('{')
            .next()
            .unwrap_or("");
        if !name.is_empty() {
            format!("struct {}", name)
        } else {
            "struct".to_string()
        }
    } else {
        "struct".to_string()
    }
}

/// Default context extraction - take meaningful first part
fn extract_default_context(line: &str) -> String {
    truncate_label(line, 30)
}

/// Extract header text from markdown header
fn extract_markdown_header(line: &str) -> String {
    // Remove # symbols and trim
    let header_text = line.trim_start_matches('#').trim();
    if header_text.is_empty() {
        "header".to_string()
    } else {
        format!("header: {}", truncate_label(header_text, 30))
    }
}

/// Extract code block info from markdown fenced code block
fn extract_markdown_code_block(line: &str) -> String {
    if line.starts_with("```") {
        let lang = line.trim_start_matches('`').trim();
        if lang.is_empty() {
            "code block".to_string()
        } else {
            format!("code block: {}", lang)
        }
    } else {
        "code block".to_string()
    }
}

/// Extract table info from markdown table
fn extract_markdown_table(line: &str) -> String {
    // For table headers, try to extract the first column name
    if line.starts_with('|') {
        let columns: Vec<&str> = line.split('|').collect();
        if columns.len() > 1 {
            let first_col = columns[1].trim();
            if !first_col.is_empty() && !first_col.starts_with('-') {
                return format!("table: {}", first_col);
            }
        }
    }
    "table".to_string()
}

/// Extract list info from markdown list
fn extract_markdown_list(line: &str) -> String {
    // Extract first few words from the list item
    let cleaned = line.trim_start_matches(|c: char| {
        c == '-' || c == '*' || c == '+' || c.is_numeric() || c == '.' || c.is_whitespace()
    });
    if cleaned.is_empty() {
        "list".to_string()
    } else {
        format!("list: {}", truncate_label(cleaned, 25))
    }
}

/// Extract blockquote info from markdown blockquote
fn extract_markdown_blockquote(line: &str) -> String {
    let cleaned = line.trim_start_matches(|c: char| c == '>' || c.is_whitespace());
    if cleaned.is_empty() {
        "quote".to_string()
    } else {
        format!("quote: {}", truncate_label(cleaned, 25))
    }
}

/// Centralized function to print ellipsis with deduplication
/// Tracks ranges where ellipsis have been printed to prevent duplicates
pub fn print_ellipsis_once(
    start_line: usize,
    end_line: usize,
    displayed_ellipsis_ranges: &mut Vec<(usize, usize)>,
) {
    // Check if we already have ellipsis covering this range
    let overlaps = displayed_ellipsis_ranges
        .iter()
        .any(|&(existing_start, existing_end)| {
            // Check for overlap: ranges overlap if one starts before the other ends
            !(end_line < existing_start || start_line > existing_end)
        });

    if !overlaps {
        println!("...");
        displayed_ellipsis_ranges.push((start_line, end_line));
    }
}

/// Format and print search results in outline format
fn role_order(result: &SearchResult) -> u8 {
    match result.context_role {
        Some(
            ContextRole::Primary
            | ContextRole::Focused
            | ContextRole::Candidate
            | ContextRole::CandidateOutline,
        ) => 0,
        Some(ContextRole::Support) => 1,
        Some(ContextRole::Alternative) => 2,
        None => 3,
        Some(ContextRole::Related) => 4,
    }
}

fn candidate_label(result: &SearchResult) -> Option<&'static str> {
    match result.context_role {
        Some(role @ (ContextRole::Candidate | ContextRole::CandidateOutline)) => {
            Some(role_label(role, &result.file))
        }
        _ => None,
    }
}

fn role_label(role: ContextRole, file: &str) -> &'static str {
    if matches!(
        role,
        ContextRole::Candidate
            | ContextRole::CandidateOutline
            | ContextRole::Focused
            | ContextRole::Primary
    ) && crate::language::extensions::declaration_stub(std::path::Path::new(file))
    {
        return "Type declaration (runtime unverified)";
    }
    match role {
        ContextRole::Primary => "Implementation",
        ContextRole::Focused => "Implementation (outline)",
        ContextRole::Candidate => "Candidate (owner unverified)",
        ContextRole::CandidateOutline => "Candidate (outline, owner unverified)",
        ContextRole::Support => "Supporting context",
        ContextRole::Related => "Related definition",
        ContextRole::Alternative => "Alternative",
    }
}

/// File groups follow the best result's rank. Keep selected definitions first,
/// then supporting context and alternatives. Ordinary hits remain in source order.
fn outline_groups<'a>(results: &[&'a SearchResult]) -> Vec<(&'a str, Vec<&'a SearchResult>)> {
    let mut files = HashMap::new();
    let mut groups = Vec::new();
    let mut last_related = None;
    let mut sequence = 0;
    for &result in results {
        let path = result.file.as_str();
        // Keep supplemental rows behind the original page, even if they
        // share the primary file or have earlier source coordinates.
        let related = result.context_role == Some(ContextRole::Related);
        // Group consecutive related hits only. A later supplement
        // must not move ahead of an already selected decision.
        let group = if related {
            if last_related != Some(path) {
                sequence += 1;
            }
            last_related = Some(path);
            sequence
        } else {
            0
        };
        let index = *files.entry((path, group)).or_insert_with(|| {
            groups.push((path, Vec::new()));
            groups.len() - 1
        });
        groups[index].1.push(result);
    }
    // Stable sort retains caller order when ranks are unavailable or tied.
    groups.sort_by_key(|(_, hits)| {
        hits.iter()
            .map(|r| (role_order(r), r.rank.unwrap_or(usize::MAX)))
            .min()
    });
    for (_, hits) in &mut groups {
        if hits[0].context_role != Some(ContextRole::Related) {
            // A candidate earlier in the same file must not push a
            // verified result past the reader's delivery limit.
            hits.sort_by_key(|r| (role_order(r), candidate_label(r).is_some(), r.lines.0));
        }
    }
    groups
}

// When only split terms matched, a guessed name can still contain a real
// shorter operation. Look for an entire prefix or suffix of at least two
// components in a declaration. Do not synthesize a new query.
fn shorter_operation(
    groups: &[(&str, Vec<&SearchResult>)],
    name: &str,
    file_cache: &HashMap<PathBuf, Arc<String>>,
) -> Option<usize> {
    if name.len() > 128 || !name.is_ascii() {
        return None;
    }
    let mut parts = Vec::new();
    super::definitions::words(name, |w| parts.push(w.to_ascii_lowercase()));
    if !(3..=12).contains(&parts.len()) {
        return None;
    }
    let mut choices = HashMap::new();
    for size in 2..parts.len() {
        choices.insert(parts[..size].concat(), size);
        choices.insert(parts[parts.len() - size..].concat(), size);
    }
    let mut best = None;
    let mut inspected = 0;
    for (i, (path, hits)) in groups.iter().enumerate() {
        let Some(text) = file_cache.get(Path::new(path)) else {
            continue;
        };
        if text.len() > declarations::MAX_FILE {
            continue;
        }
        // Only parse likely files. Never page ahead on a matching string,
        // example comment or a call through an unrelated receiver.
        let potential = hits.iter().any(|r| {
            r.code.match_indices('(').any(|(pos, _)| {
                let word = r.code[..pos]
                    .trim_end()
                    .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
                    .next()
                    .unwrap_or("");
                (4..=128).contains(&word.len())
                    && word.is_ascii()
                    && choices.contains_key(&word.replace('_', "").to_ascii_lowercase())
            })
        });
        if !potential {
            continue;
        }
        if inspected == 8 {
            break;
        }
        inspected += 1;
        let source = OutlineSource::new(path, text);
        for r in hits {
            for line in (r.lines.0..=r.lines.1).take(2048) {
                // The first node may be a visibility modifier or return type.
                // Only ascend within the declaration header on this line.
                let Some(node) = std::iter::successors(source.node_at(line), |n| n.parent())
                    .take_while(|n| n.start_position().row + 1 == line)
                    .find(|n| is_function(n.kind()))
                else {
                    continue;
                };
                let Some(id) = node.child_by_field_name("name") else {
                    continue;
                };
                let Ok(word) = id.utf8_text(text.as_bytes()) else {
                    continue;
                };
                if let Some(&size) = choices.get(&word.replace('_', "").to_ascii_lowercase()) {
                    if best.is_none_or(|(n, _)| size > n) {
                        best = Some((size, i));
                    }
                }
            }
        }
    }
    best.map(|(_, i)| i)
}

// A compound lookup also finds files containing only the individual
// words. On an unbounded opening keep complete files with a direct
// reference together. A continuation can still reach every other file.
fn direct_files(
    groups: &mut [(&str, Vec<&SearchResult>)],
    paging: &overflow::Paging,
    budget: &OutlineBudget,
    file_cache: &HashMap<PathBuf, Arc<String>>,
) -> usize {
    if !paging.alternatives.is_empty() && groups.len() > FILES_PER_PAGE && !paging.resuming() {
        // Adapters that do not record delivered rows cannot identify
        // partially read files. Leave their continuation order alone.
        if paging.continuing_alternatives && paging.printed.is_empty() {
            return groups.len();
        }
        return alternatives::prioritize(groups, &paging.alternatives, file_cache, &paging.printed);
    }
    let Some(name) = paging.bare_name.as_deref().filter(|name| {
        budget.implicit_limit && super::definitions::bare_compound(name) && !paging.resuming()
    }) else {
        return groups.len();
    };
    if groups.len() <= FILES_PER_PAGE
        || groups.iter().flat_map(|(_, hits)| hits).any(|r| {
            !matches!(
                r.context_role,
                None | Some(ContextRole::Primary | ContextRole::Support)
            )
        })
    {
        return groups.len();
    }
    let mut direct = HashSet::new();
    for (path, hits) in groups.iter() {
        if hits.iter().any(|r| {
            r.context_role.is_some() || super::definitions::lexical::mentions(&r.code, name)
        }) {
            direct.insert(*path);
        }
    }
    if direct.is_empty() {
        if let Some(i) = shorter_operation(groups, name, file_cache) {
            groups[..=i].rotate_right(1);
            return 1;
        }
        return groups.len();
    }
    // An exact string literal should not displace a leading declaration
    // selected from related spellings.
    direct.insert(groups[0].0);
    if groups.len() - direct.len() < FILES_PER_PAGE {
        return groups.len();
    }
    groups.sort_by_key(|(path, _)| !direct.contains(path));
    direct.len()
}

// For sparse results it is cheaper to go directly to each token. With
// many matches, one tree walk and shared ancestor paths avoid scanning the
// same siblings, headers and comments for every row. Keep focused excerpts
// on the dependency-aware compaction path.
fn dense_outline(results: &[&SearchResult], source: &OutlineSource) -> Option<OutlineLines> {
    use OutlineLineType::*;
    if results.iter().any(|hit| hit.context_role.is_some())
        || results
            .iter()
            .map(|hit| hit.matched_lines.as_ref().map_or(1, Vec::len))
            .sum::<usize>()
            < 64
    {
        return None;
    }
    let matches: Vec<_> = results.iter().map(|r| matched_lines(r)).collect();
    let index = OutlineIndex::new(
        source.tree.as_ref()?,
        source.language.as_deref()?,
        source.text,
        &source.lines,
        matches
            .iter()
            .flatten()
            .copied()
            .chain(results.iter().map(|r| r.lines.0)),
    );
    let mut selected = BTreeMap::new();
    let mut closings = HashMap::new();
    let mut visited = HashSet::new();
    let paths = &index.paths;
    for (hit, rows) in results.iter().zip(matches) {
        selected.entry(hit.lines.0).or_insert(FunctionSignature);
        for &row in &rows {
            selected.insert(row, MatchedLine);
        }
        for line in rows.into_iter().chain([hit.lines.0]) {
            let documented =
                documented_line(&source.lines, line).and_then(|n| paths.deepest.get(&n).copied());
            let start = paths
                .ancestors(documented)
                .find(|&i| is_function(paths.nodes[i].node.kind()))
                .or_else(|| paths.deepest.get(&line).copied());
            for id in paths.ancestors(start) {
                if !visited.insert(id) {
                    break;
                }
                let node = paths.nodes[id].node;
                if paths.nodes[id].parent.is_none() || !structural_context(node, index.language) {
                    continue;
                }
                let first = node.start_position().row + 1;
                let last = end_line(node);
                let kind = if is_function(node.kind()) {
                    FunctionSignature
                } else if first < hit.lines.0 {
                    ParentContext
                } else {
                    NestedContext
                };
                let comments = if first < hit.lines.0 {
                    index.preceding_comments(first)
                } else {
                    Vec::new()
                };
                for (lo, hi, _) in &comments {
                    for n in *lo..=*hi {
                        selected.entry(n).or_insert(ParentContext);
                    }
                }
                for n in first..=header_end(node, source.text.as_bytes()) {
                    selected.entry(n).or_insert(kind);
                }
                if last > first
                    && source
                        .lines
                        .get(last - 1)
                        .is_some_and(|s| s.trim_start().starts_with('}') || s.trim() == "end")
                {
                    selected.entry(last).or_insert(ClosingBrace);
                    closings
                        .entry(last)
                        .or_insert_with(|| crate::models::ParentContext {
                            node_type: node.kind().to_owned(),
                            start_line: first,
                            end_line: last,
                            context_line: source.lines[first - 1].to_owned(),
                            preceding_comments: comments,
                        });
                }
            }
        }
    }
    selected.retain(|&line, _| line > 0 && line <= source.lines.len());
    Some((selected.into_iter().collect(), closings))
}

fn file_outline(
    results: &[&SearchResult],
    source: &OutlineSource,
    exact: Option<&str>,
) -> OutlineLines {
    if let Some(outline) = dense_outline(results, source) {
        return outline;
    }
    let mut all = BTreeMap::new();
    let mut closings = HashMap::new();
    for result in results {
        let (lines, contexts) = collect_result(result, source, exact);
        for (line, kind) in lines {
            use OutlineLineType::*;
            let existing = all.entry(line).or_insert(kind);
            if kind == MatchedLine || (kind == FunctionSignature && *existing != MatchedLine) {
                *existing = kind;
            }
        }
        closings.extend(contexts);
    }
    (all.into_iter().collect(), closings)
}

// Tool arguments match the agent extract schema. An explicit range avoids
// expanding a very large function just to inspect one gap in its outline.
fn extract_hint(file: &str, location: String, reason: &str) -> Option<serde_json::Value> {
    // Both default and literal reads check ancestor ignore rules, including
    // when search was explicitly started inside an ignored directory.
    if file.contains(['"', '\'', '\n', '\r', '#']) || !crate::extract::can_suggest(Path::new(file))
    {
        return None;
    }
    // The agent's quoted-target parser treats relative backslashes as
    // escapes. Keep drive and UNC paths intact, including verbatim paths.
    #[cfg(windows)]
    let file = if Path::new(file).is_relative() {
        file.replace('\\', "/")
    } else {
        file.to_owned()
    };
    let mut targets = format!("{file}:{location}");
    if file.contains(char::is_whitespace) || file.contains(',') {
        targets = format!("\"{targets}\"");
    }
    Some(serde_json::json!({"tool":"extract","arguments":{"targets":targets},"reason":reason}))
}

/// An ordinary extract follows the AST and could expand even a tiny
/// line range to hundreds of lines. Targeted hints request literal lines.
fn range_hint(file: &str, start: usize, end: usize, reason: &str) -> Option<serde_json::Value> {
    let mut hint = extract_hint(file, format!("{start}-{end}"), reason)?;
    hint["arguments"]["exact_lines"] = true.into();
    Some(hint)
}

// Only offer a read if the caller or both sides of each omission
// survived the final page budget. Never infer an edge from an outline.
fn deferred_hint(
    hit: &SearchResult,
    budget: &OutlineBudget,
    hints: &[serde_json::Value],
) -> Option<serde_json::Value> {
    use crate::models::DeferredRead;
    hit.deferred_reads.iter().find_map(|read| match read {
        DeferredRead::Call {
            line,
            target,
            symbol,
            range,
        } if hints.is_empty() && budget.shown.contains(line) => range_hint(
            target,
            range.0,
            range.1,
            &format!("Inspect {symbol} invoked at line {line} of the primary definition's file"),
        ),
        DeferredRead::Named {
            line,
            symbol,
            range,
        } if hints.is_empty() && budget.shown.contains(line) => range_hint(
            &hit.file,
            range.0,
            range.1,
            &format!("Compare {symbol} at line {line} with the same-file definition"),
        ),
        DeferredRead::Omitted { symbol, ranges }
            if budget.dropped.is_empty()
                && hints
                    .iter()
                    .all(|h| h["arguments"].get("exact_lines").is_none()) =>
        {
            let mut targets = Vec::new();
            for &(lo, hi) in ranges {
                if lo > hi
                    || !budget.shown.contains(&lo.checked_sub(1)?)
                    || !budget.shown.contains(&hi.checked_add(1)?)
                    || budget.shown.iter().any(|n| (lo..=hi).contains(n))
                {
                    return None;
                }
                let h = range_hint(&hit.file, lo, hi, "")?;
                targets.push(h["arguments"]["targets"].as_str()?.to_owned());
            }
            Some(serde_json::json!({
                "tool":"extract",
                "arguments":{"targets":targets.join(", "), "exact_lines":true},
                "reason":format!("Read omitted logic in {symbol}")
            }))
        }
        _ => None,
    })
}

fn gaps_in(
    r: &SearchResult,
    visible: impl Iterator<Item = usize>,
    minimum: usize,
) -> Vec<(usize, usize)> {
    let mut next = r.lines.0;
    let mut gaps = Vec::new();
    for line in visible
        .filter(|n| *n >= r.lines.0 && *n <= r.lines.1)
        .chain([r.lines.1 + 1])
    {
        if line.saturating_sub(next) >= minimum {
            gaps.push((next, line - 1));
        }
        next = next.max(line + 1);
    }
    gaps
}

// Use the pre-compaction body once. No extra I/O, no unbounded function
// reads and no fallback to "the largest gap" when the omitted code is weak.
pub(super) fn record_omitted_decision(hit: &mut SearchResult, full: &str, terms: &[String]) {
    if full.len() > 96 * 1024 || terms.is_empty() || terms.len() > 16 {
        return;
    }
    let gaps = gaps_in(hit, prepared_lines(hit).filter_map(|(n, _)| n), 1);
    if let Some(site) = hit.call_site.as_mut() {
        site.omitted_decision =
            missing_evidence(full, hit.lines.0, terms, gaps, 0).map(|gap| (gap.start, gap.end));
    }
}

struct DecisionGap {
    anchor: usize,
    start: usize,
    end: usize,
    unseen: u16,
}

/// A long delegate should cost one small literal read around a new decision.
pub(super) fn delegate_window(
    code: &str,
    span: (usize, usize),
    terms: &[String],
    novel: u16,
) -> Option<(usize, usize)> {
    if novel == 0 {
        return None;
    }
    let gap = missing_evidence(code, span.0, terms, vec![span], !novel)?;
    let bytes: usize = code
        .lines()
        .skip(gap.start - span.0)
        .take(gap.end - gap.start + 1)
        .map(str::len)
        .sum();
    (bytes <= 2400).then_some((gap.start, gap.end))
}

fn missing_evidence(
    code: &str,
    first: usize,
    terms: &[String],
    gaps: Vec<(usize, usize)>,
    mut visible_terms: u16,
) -> Option<DecisionGap> {
    if gaps.is_empty() {
        return None;
    }
    // Repeated arguments in sibling branches are not a reason to read
    // more code. Require a decision or co-occurrence that adds a term
    // absent from the visible excerpt.
    let mut hidden = gaps.iter().peekable();
    for (offset, line) in code.lines().enumerate() {
        let n = first + offset;
        while hidden.peek().is_some_and(|(_, end)| *end < n) {
            hidden.next();
        }
        if hidden.peek().is_none_or(|(start, _)| n < *start) && line.len() <= 512 {
            visible_terms |= super::definitions::term_mask(line, terms);
        }
    }
    let mut gaps = gaps.into_iter().peekable();
    let mut best = None;
    for (offset, line) in code.lines().enumerate() {
        let n = first + offset;
        while gaps.peek().is_some_and(|(_, b)| *b < n) {
            gaps.next();
        }
        let Some(&(a, b)) = gaps.peek() else { break };
        let code = line.trim_start();
        if n < a
            || code.len() > 512
            || code.starts_with("//")
            || code.starts_with('#')
            || code.starts_with('*')
        {
            continue;
        }
        let mask = super::definitions::term_mask(code, terms);
        let hits = mask.count_ones();
        let decision = [
            "if ",
            "if(",
            "elif ",
            "else if ",
            "} else if ",
            "switch ",
            "switch(",
            "return ",
            "case ",
            "match ",
            "throw ",
            "raise ",
        ]
        .iter()
        .any(|s| code.starts_with(s));
        if hits == 0 || hits == 1 && !decision {
            continue;
        }
        let unseen = mask & !visible_terms;
        // A single new word in a log message or documentation block is
        // a poor reason to spend a follow-up call. Require an actual
        // decision, a write or a call with independent new evidence.
        if unseen == 0
            || !decision && !code.contains('=') && !(unseen.count_ones() >= 2 && code.contains('('))
        {
            continue;
        }
        let score = (unseen.count_ones(), decision, hits);
        if best.as_ref().is_none_or(|(old, _)| score > *old) {
            best = Some((
                score,
                DecisionGap {
                    anchor: n,
                    start: a.max(n.saturating_sub(2)),
                    end: b.min(n + 8),
                    unseen,
                },
            ));
        }
    }
    best.map(|(_, gap)| gap)
}

fn omitted_range(
    r: &SearchResult,
    visible: impl Iterator<Item = usize>,
) -> Option<serde_json::Value> {
    let gaps = gaps_in(r, visible, 3);
    if gaps.is_empty() || r.code.len() > 96 * 1024 {
        return None;
    }
    let terms = r.matched_keywords.as_deref()?;
    if terms.is_empty() || terms.len() > 16 {
        return None;
    }

    // A budget-prepared excerpt no longer contains the omitted source.
    // Check the original only for this exceptional case. Do not expand
    // the result itself or offer coordinates against a changed excerpt.
    let source;
    let code = if prepared(r) {
        use std::io::Read;
        const MAX_SOURCE: u64 = 2 * 1024 * 1024;
        let file = std::fs::File::open(&r.file).ok()?;
        if !file.metadata().ok()?.is_file() || file.metadata().ok()?.len() > MAX_SOURCE {
            return None;
        }
        let mut text = String::new();
        file.take(MAX_SOURCE + 1).read_to_string(&mut text).ok()?;
        if text.len() > MAX_SOURCE as usize {
            return None;
        }
        let span = r.lines.1.checked_sub(r.lines.0)? + 1;
        let lines: Vec<_> = text
            .lines()
            .skip(r.lines.0.checked_sub(1)?)
            .take(span)
            .collect();
        if lines.len() != span
            || prepared_lines(r).any(|(n, value)| {
                n.is_some_and(|line| lines.get(line - r.lines.0).copied() != Some(value))
            })
        {
            return None;
        }
        source = lines.join("\n");
        source.as_str()
    } else {
        &r.code
    };
    // A tight name lookup may have no body occurrences of the name.
    // In that case offer only the first continuation, never the longest gap.
    let continuation = if prepared(r)
        && terms.iter().all(|term| {
            super::definitions::term_mask(
                code.lines().next().unwrap_or(""),
                std::slice::from_ref(term),
            ) != 0
        }) {
        gaps.iter().copied().find(|(a, b)| b - a >= 7)
    } else {
        None
    };
    let Some(DecisionGap {
        start,
        end,
        unseen,
        anchor,
    }) = missing_evidence(code, r.lines.0, terms, gaps, 0)
    else {
        let (a, b) = continuation?;
        return range_hint(
            &r.file,
            a,
            b.min(a + 15),
            "Continue reading the named definition if its outline is incomplete",
        );
    };
    // Show the original words at the decision, never internal stems.
    let mut matches = Vec::new();
    super::definitions::words(code.lines().nth(anchor - r.lines.0)?, |word| {
        if matches.len() < 3
            && super::definitions::term_mask(word, terms) & unseen != 0
            && !matches.iter().any(|s| s == word)
        {
            matches.push(word.to_owned());
        }
    });
    let missing = matches.join(", ");
    range_hint(
        &r.file,
        start,
        end,
        &format!("Inspect omitted code matching {missing}"),
    )
}

// Two branches can update the same hidden state even when both labels
// and all query terms are already visible. Prefer one bounded read of the
// missing effects over a speculative lookup in a different implementation.
fn sibling_write_hint(
    hit: &SearchResult,
    source: &OutlineSource,
    shown: &[usize],
) -> Option<serde_json::Value> {
    let (lo, hi) = hit.lines;
    let terms = hit.matched_keywords.as_deref()?;
    let body = source.lines.get(lo.checked_sub(1)?..hi)?;
    if body.len() > 256
        || hit.code.len() > 32 * 1024
        || !(2..=16).contains(&terms.len())
        || !hit
            .code
            .lines()
            .map(str::trim)
            .eq(body.iter().map(|s| s.trim()))
    {
        return None;
    }
    let visible = |n| shown.binary_search(&n).is_ok();
    let assignment = |row| {
        let leaf = source.node_at(row)?;
        let write = std::iter::successors(Some(leaf), |n| n.parent())
            .take(6)
            .find(|n| binding(*n).is_some())?;
        if write.start_position().row + 1 != row || end_line(write) != row {
            return None;
        }
        let lhs = binding(write)?.utf8_text(source.text.as_bytes()).ok()?;
        let (receiver, field) = lhs.split_once('.')?;
        let simple = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_');
        if !simple(receiver) || !simple(field) {
            return None;
        }
        let arm = std::iter::successors(write.parent(), |n| n.parent()).find(|n| {
            !matches!(
                n.kind(),
                "expression_statement" | "block" | "statement_block" | "statement_list"
            )
        })?;
        if !matches!(
            arm.kind(),
            "expression_case" | "switch_case" | "match_arm" | "case_statement" | "case_clause"
        ) || !visible(arm.start_position().row + 1)
        {
            return None;
        }
        let scope = arm.parent()?;
        let selection = guard_input(scope).or_else(|| guard_input(scope.parent()?))?;
        if !visible(selection.start_position().row + 1)
            || selection.byte_range().len() > 256
            || super::definitions::term_mask(
                selection.utf8_text(source.text.as_bytes()).ok()?,
                terms,
            ) == 0
        {
            return None;
        }
        Some((scope.id(), arm.id(), lhs))
    };
    let mut previous = HashMap::new();
    for (offset, text) in body.iter().enumerate() {
        let row = offset + lo;
        if visible(row) || !text.contains('=') {
            continue;
        }
        let Some((scope, arm, lhs)) = assignment(row) else {
            continue;
        };
        if let Some((other, start)) = previous.insert((scope, lhs), (arm, row)) {
            if other != arm
                && row - start < 16
                && body[start - lo..=offset]
                    .iter()
                    .map(|s| s.len())
                    .sum::<usize>()
                    <= 2400
            {
                return range_hint(
                    &hit.file,
                    start,
                    row,
                    &format!("Compare omitted writes to {lhs} in adjacent branches"),
                );
            }
        }
    }
    None
}

fn alternative_hint(r: &SearchResult) -> Option<serde_json::Value> {
    let Some(hits) = r.matched_lines.as_ref() else {
        // A direct symbol search distinguishes overloads and owners.
        return extract_hint(
            &r.file,
            r.lines.0.to_string(),
            "Inspect the other definition if the selected scope is wrong",
        );
    };
    let &first = hits.first()?;
    let (lo, hi) = r.lines;
    // Center the read on the densest cluster of uncovered source terms.
    let mut center = first;
    let mut count = 0;
    for (i, &line) in hits.iter().enumerate() {
        let n = hits.partition_point(|p| *p < line + 12) - i;
        if n > count {
            count = n;
            center = line;
        }
    }
    let start = if hi - lo < 24 {
        lo
    } else {
        lo + center.saturating_sub(2)
    };
    let end = if hi - lo < 24 { hi } else { hi.min(start + 15) };
    range_hint(
        &r.file,
        start,
        end,
        "Check the alternative for query terms missing from the selected code",
    )
}

fn follow_ups(results: &[&SearchResult]) -> Vec<serde_json::Value> {
    let gap = results.iter().find_map(|r| {
        if !prepared(r) || !focused(r) || !r.code.contains("lines omitted ...") {
            return None;
        }
        omitted_range(r, prepared_lines(r).filter_map(|(n, _)| n))
    });
    // Prefer the alternative with the most independent matching rows.
    // For a single matching row, recommend the alternative only if the
    // entire definition fits the bounded extract. A clipped window around
    // one incidental mention provides little evidence of behavior.
    let alternative = results
        .iter()
        .filter(|r| r.context_role == Some(ContextRole::Alternative))
        .filter_map(|r| {
            let strength = match r.matched_lines.as_deref() {
                Some([]) => return None,
                None | Some([0]) => 1,
                Some(lines) => {
                    let hits = lines
                        .iter()
                        .copied()
                        .filter(|n| *n > 0)
                        .collect::<HashSet<_>>()
                        .len();
                    if hits < 2 && r.lines.1.saturating_sub(r.lines.0) >= 24 {
                        return None;
                    }
                    hits
                }
            };
            Some((strength, alternative_hint(r)?))
        })
        .reduce(|a, b| if b.0 > a.0 { b } else { a })
        .map(|(_, hint)| hint);
    gap.or(alternative).into_iter().collect()
}

/// Preview just the highest-ranked skipped block. Lower-ranked blocks are
/// not guaranteed to survive the next page's limits or session filtering.
pub fn next_page_preview(
    shown: &[SearchResult],
    skipped: &[SearchResult],
    limits: &SearchLimits,
    root: &Path,
) -> Option<String> {
    // apply_limits only partially sorts results, so the skipped suffix need
    // not be in rank order. Do not suggest paging past a block too large
    // even for an empty page.
    let hit = skipped
        .iter()
        .min_by_key(|hit| hit.rank.unwrap_or(usize::MAX))?;
    if hit.rank? == usize::MAX
        || !(is_function(&hit.node_type)
            || matches!(
                hit.node_type.as_str(),
                "export_statement" | "lexical_declaration"
            ))
        || hit.lines.0 == 0
        || hit.matched_by_filename == Some(true)
        || matches!(
            hit.context_role,
            Some(ContextRole::Alternative | ContextRole::Support | ContextRole::Related)
        )
        || hit.code.len() > 16 * 1024
        || limits.max_bytes.is_some_and(|max| hit.code.len() > max)
        || shown.iter().any(|other| {
            (other.file == hit.file && other.lines.0 <= hit.lines.1 && hit.lines.0 <= other.lines.1)
                || other.code.trim() == hit.code.trim()
        })
    {
        return None;
    }
    // Resolve the actual name from just this bounded, already retrieved
    // block. Do not replace the full-file tree cache with a snippet.
    use crate::language::parser_pool::{get_pooled_parser, return_pooled_parser};
    let path = Path::new(&hit.file);
    let ext = file_extension(path);
    let mut parser = get_pooled_parser(ext).ok()?;
    let tree = parser.parse(&hit.code, None);
    return_pooled_parser(ext, parser);
    let tree = tree?;
    let root_node = tree.root_node();
    if root_node.has_error() {
        return None;
    }
    let function = super::support::focus_node(root_node, (1, hit.code.lines().count()))?;
    let name = function_name(function)?
        .utf8_text(hit.code.as_bytes())
        .ok()?;
    let lower = name.to_lowercase();
    if name.len() > 80
        || name.chars().any(char::is_control)
        || !hit
            .matched_keywords
            .iter()
            .flatten()
            .any(|word| word.len() >= 3 && lower.contains(&word.to_lowercase()))
    {
        return None;
    }
    let file = path
        .strip_prefix(root)
        .ok()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(path)
        .to_str()?;
    if file.len() > 140
        || file.chars().any(char::is_control)
        || limits.max_tokens.is_some_and(|max| {
            hit.code.len() > max
                && crate::search::search_tokens::count_block_tokens(&hit.code) > max
        })
    {
        return None;
    }
    Some(format!("{name} at {file}:{}", hit.lines.0))
}

// Preserve any existing targeted action. Otherwise the agent can retrieve
// two complementary declarations with one exact read. Both must still be
// accessible, and a clipped page may have lost the evidence for the choice.
fn paired_hint(results: &[&SearchResult]) -> Option<serde_json::Value> {
    use crate::models::DeferredRead;
    let mut pair = results
        .first()?
        .deferred_reads
        .iter()
        .filter_map(|read| match read {
            DeferredRead::Candidate {
                paired: true,
                target,
                symbol,
                range,
                ..
            } => Some((target, symbol, range)),
            _ => None,
        });
    let (file_a, a, &(lo_a, hi_a)) = pair.next()?;
    let (file_b, b, &(lo_b, hi_b)) = pair.next()?;
    if pair.next().is_some() {
        return None;
    }
    let left = range_hint(file_a, lo_a, hi_a, "")?;
    let right = range_hint(file_b, lo_b, hi_b, "")?;
    let targets = [
        left["arguments"]["targets"].as_str()?,
        right["arguments"]["targets"].as_str()?,
    ]
    .join(", ");
    Some(serde_json::json!({
        "tool": "extract", "arguments": { "targets": targets, "exact_lines": true },
        "reason": format!("Inspect {a} and {b} together to trace the operation")
    }))
}

// Split first at the longest runs that no longer need a read.
// Preserve source order and bridge short gaps when slots are scarce.
fn remaining_reads(
    (lo, hi): (usize, usize),
    covered: impl Fn(&usize) -> bool,
    limit: usize,
) -> Vec<(usize, usize)> {
    if lo == 0 || hi < lo || hi - lo >= 120 || limit == 0 {
        return Vec::new();
    }
    let mut missing = (lo..=hi).filter(|n| !covered(n));
    let Some(first) = missing.next() else {
        return Vec::new();
    };
    let mut last = first;
    let mut bridges = Vec::new();
    for n in missing {
        if n - last > 4 {
            bridges.push((last, n));
        }
        last = n;
    }
    bridges.sort_by_key(|(a, b)| std::cmp::Reverse(b - a));
    bridges.truncate(limit - 1);
    bridges.sort_unstable();
    let mut start = first;
    let mut spans = Vec::new();
    for (end, next) in bridges {
        spans.push((start, end));
        start = next;
    }
    spans.push((start, last));
    spans
}

fn print_owner(
    out: &mut continuation::Continuation,
    owner: Option<&crate::models::ParentContext>,
    xml: bool,
) {
    if let Some(owner) = owner {
        if xml {
            out.line(format_args!("In {}", escape_xml(&owner.context_line)));
        } else {
            out.line(format_args!("In {}", owner.context_line));
        }
    }
}

// Each entry can be copied directly into the extract tool. Keep this
// separate from a recommended Follow-up and from numbered source.
fn read_options(
    results: &[&SearchResult],
    xml: bool,
    hints: &[serde_json::Value],
    budget: &OutlineBudget,
    mut batch: Option<&mut plan::Request>,
) -> Vec<String> {
    let mut output = Vec::new();
    let Some(primary) = results.first() else {
        return output;
    };
    let cwd = std::env::current_dir().ok();
    let mut rows = Vec::new();
    let mut cost = 0;
    let extra = if !budget.truncated && hints.is_empty() && supplement::compatible(primary) {
        budget.menu.select(&primary.deferred_reads)
    } else {
        Vec::new()
    };
    for read in primary.deferred_reads.iter().chain(&extra) {
        let crate::models::DeferredRead::Candidate {
            reason,
            target,
            symbol,
            range: (lo, hi),
            paired,
            ..
        } = read
        else {
            continue;
        };
        if hints.iter().any(|h| {
            h["arguments"]["targets"].as_str().is_some_and(|s| {
                s.trim_matches('"') == format!("{target}:{lo}")
                    || s.contains(&format!("{target}:{lo}-"))
            })
        }) {
            continue;
        }
        // A late selection may already have delivered a requested method.
        // Keep the hint if any line was clipped or only a signature survived.
        if !paired
            && *reason == "requested"
            && *lo > 0
            && hi.checked_sub(*lo).is_some_and(|n| n < 120)
            && budget.read_rows.get(target).is_some_and(|seen| {
                budget
                    .partial_ranges(target, (*lo, *hi), seen, 1)
                    .is_empty()
            })
        {
            continue;
        }
        let shown = budget
            .read_rows
            .get(target)
            .filter(|_| !paired && *reason == "partial body");
        let ranges = move |limit| match shown {
            Some(seen) => budget.partial_ranges(target, (*lo, *hi), seen, limit),
            None => vec![(*lo, *hi)],
        };
        let base = ranges(1);
        if base.is_empty() {
            continue;
        }
        let file = cwd
            .as_ref()
            .and_then(|base| Path::new(target).strip_prefix(base).ok())
            .and_then(Path::to_str)
            .filter(|f| !f.starts_with(['-', '~']))
            .unwrap_or(target);
        let render = move |ranges: &[(usize, usize)]| {
            let mut targets = Vec::new();
            let mut count = 0;
            for &(lo, hi) in ranges {
                if budget.hidden.get(Path::new(target)).is_some_and(|masked| {
                    masked
                        .get(masked.partition_point(|&n| n < lo))
                        .is_some_and(|&n| n <= hi)
                }) {
                    return None;
                }
                let hint = extract_hint(file, format!("{lo}-{hi}"), "")?;
                targets.push(hint["arguments"]["targets"].as_str()?.to_owned());
                count += hi - lo + 1;
            }
            let path = targets.join(" ");
            Some(if xml {
                format!(
                    "<read_option symbol=\"{}\" target=\"{}\" exact_lines=\"true\" reason=\"{reason}\"/>",
                    escape_xml(symbol),
                    escape_xml(&path)
                )
            } else {
                let unit = if count == 1 { "line" } else { "lines" };
                format!("- {path}  {symbol} · {count} {unit} · {reason}")
            })
        };
        // Charge the single-span version first. A long path repeated in a
        // batch must not suppress a different operation's read option.
        let Some(row) = render(&base) else {
            continue;
        };
        if cost + row.len() > 900 {
            continue;
        }
        cost += row.len();
        rows.push((row, ranges, render, base, target, symbol, reason));
    }
    if !rows.is_empty() {
        if !xml {
            output.push(
                "Optional reads (extract with exact_lines=true, or page for other matches)"
                    .to_owned(),
            );
        }
        // Reserve one target per option. Once the four normal slots are
        // used, allow a second span on a row only to skip a substantial
        // block of visible code. This keeps every option, with at most
        // eight targets across four rows and the same total byte limit.
        let mut spare = 4usize.saturating_sub(rows.len());
        for (mut row, ranges, render, mut spans_read, target, symbol, reason) in rows {
            for limit in (2..=1 + spare.max(1)).rev() {
                let spans = ranges(limit);
                if spans.len() < 2 {
                    break;
                }
                if spare == 0 && spans[1].0 - spans[0].1 - 1 < 8 {
                    break;
                }
                if let Some(batch) = render(&spans).filter(|b| cost - row.len() + b.len() <= 900) {
                    cost = cost - row.len() + batch.len();
                    spare = spare.saturating_sub(spans.len() - 1);
                    spans_read = spans;
                    row = batch;
                    break;
                }
            }
            if let Some(request) = batch.as_deref_mut() {
                request.offer(target, symbol, reason, &spans_read);
            }
            output.push(row);
        }
    }
    output
}

fn xml_metadata(session: Option<&str>, hints: &[serde_json::Value]) {
    if let Some(id) = session {
        println!("<session>{}</session>", escape_xml(id));
    }
    for hint in hints {
        println!("<follow_up>{}</follow_up>", escape_xml(&hint.to_string()));
    }
}

pub(super) fn prepared_lines(result: &SearchResult) -> impl Iterator<Item = (Option<usize>, &str)> {
    let mut next = result.lines.0;
    result.code.lines().map(move |line| {
        if matches!(
            result.context_role,
            Some(
                ContextRole::Focused
                    | ContextRole::CandidateOutline
                    | ContextRole::Support
                    | ContextRole::Alternative
                    | ContextRole::Related
            )
        ) {
            if let Some(count) = line
                .strip_prefix("... ")
                .and_then(|s| {
                    s.strip_suffix(" lines omitted ...")
                        .or_else(|| s.strip_suffix(" docstring lines folded ..."))
                        .or_else(|| s.strip_suffix(" line omitted ..."))
                })
                .and_then(|s| s.parse::<usize>().ok())
            {
                next = next.saturating_add(count);
                return (None, line);
            }
        }
        let number = next;
        next = next.saturating_add(1);
        (Some(number), line)
    })
}

// Selected code and alternative signatures were already prepared and budgeted
// by the ranker. Reading them back from disk could expand a signature to a body.
fn selected_rows(result: &SearchResult) -> Vec<OutlineRow> {
    prepared_lines(result)
        .map(|(number, line)| OutlineRow {
            number,
            text: line.to_string(),
            kind: OutlineLineType::MatchedLine,
        })
        .collect()
}

/// A sparse excerpt anchored at a call, distinct from an abbreviated
/// helper definition. Its visible runs have independent cache entries.
pub(super) const CALL_EXCERPT: &str = "call_site";

/// The ranges acknowledged by an outline page. Only rendered matches
/// advance the session, so a clipped block can be retrieved on a later page.
#[derive(Default)]
pub struct RenderedOutline {
    /// The CLI must publish the same footer that was included in the budget.
    pub cli_footer: Option<String>,
    continuation: continuation::Continuation,
    scope: Option<super::cache::SearchScope>,
    member_lookup: bool,
    pending_support: Option<u64>,
    cues: Vec<super::cache::CallCue>,
    deferred_matches: bool,
    coverage: Vec<super::cache::Coverage>,
    printed: Vec<(String, String, Vec<usize>)>,
    pub has_follow_up: bool,
    /// A whole matched section was omitted by an explicit source budget.
    pub omitted_section: bool,
    /// Indices in the deferred list whose matched rows were all printed.
    pub completed_skips: Vec<usize>,
    ranges: Vec<(String, (usize, usize))>,
}

impl RenderedOutline {
    fn contains_row(&self, file: &str, n: usize) -> bool {
        self.ranges
            .iter()
            .any(|(path, span)| path == file && (span.0..=span.1).contains(&n))
    }

    // A caller's AST context can already show the only hit in a
    // deferred block. Consumed ranges include gaps, so only use rows
    // verified verbatim against the source when offering a next page.
    fn acknowledge_visible_matches(&mut self, skipped: &[SearchResult]) {
        if self.printed.is_empty() || skipped.is_empty() {
            return;
        }
        let visible: HashSet<_> = self
            .printed
            .iter()
            .flat_map(|(file, _, rows)| rows.iter().map(move |&n| (file.as_str(), n)))
            .collect();
        for (index, hit) in skipped.iter().enumerate() {
            let Some(matches) = hit.matched_lines.as_deref() else {
                continue;
            };
            if hit.context_role.is_none()
                && !matches.is_empty()
                && matches.iter().all(|&offset| {
                    hit.lines.0.checked_add(offset).is_some_and(|n| {
                        n <= hit.lines.1 && visible.contains(&(hit.file.as_str(), n))
                    })
                })
                && !self.completed_skips.contains(&index)
            {
                self.completed_skips.push(index);
                for &offset in matches {
                    let n = hit.lines.0 + offset;
                    self.ranges.push((hit.file.clone(), (n, n)));
                }
            }
        }
    }

    // A clipped declaration alone cannot advance a quoted search.
    pub fn showed_match(&self, hits: &[SearchResult]) -> bool {
        hits.iter().any(|hit| {
            hit.matched_lines.as_ref().is_some_and(|offsets| {
                offsets
                    .iter()
                    .any(|offset| self.contains_row(&hit.file, hit.lines.0 + offset))
            })
        })
    }

    // Quoted supplements are held separately from ordinary skipped
    // blocks. A supplemental excerpt can finish the last unlisted hit.
    fn incomplete(&self, tail: &[SearchResult]) -> bool {
        tail.iter().any(|hit| {
            hit.matched_lines.as_ref().is_none_or(|offsets| {
                offsets.is_empty()
                    || offsets
                        .iter()
                        .any(|offset| !self.contains_row(&hit.file, hit.lines.0 + offset))
            })
        })
    }

    pub fn omitted_quoted_matches(&self, search: &super::search_runner::SearchPage<'_>) -> bool {
        search
            .notes
            .quoted_tail
            .as_deref()
            .is_some_and(|tail| self.incomplete(tail))
    }

    pub fn commit(self, session: &str, query: &str) -> Result<()> {
        if self.ranges.is_empty() {
            return Ok(());
        }
        let internal = self.scope.map(|scope| scope.session(session));
        let session = internal.as_deref().unwrap_or(session);
        super::cache::add_rendered_to_cache(
            self.ranges
                .iter()
                .map(|(file, lines)| (file.as_str(), *lines)),
            session,
            query,
            self.coverage,
            self.member_lookup,
            &self.printed,
            self.pending_support,
            self.cues,
        )
    }

    fn record(
        &mut self,
        section: &[&SearchResult],
        shown: &[usize],
        dropped: &[usize],
        disjoint: Option<&HashSet<(usize, usize)>>,
    ) {
        for hit in section {
            // A prepared, unranked call excerpt can span separate source
            // ranges. Only acknowledge actual displayed coordinates. Plain
            // helper previews must remain retrievable in their entirety.
            let excerpt =
                hit.context_role == Some(ContextRole::Support) && hit.node_type == CALL_EXCERPT;
            if !excerpt && !super::cache::cacheable(hit) {
                continue;
            }
            let (lo, hi) = hit.lines;
            let start = shown.partition_point(|n| *n < lo);
            let end = shown.partition_point(|n| *n <= hi);
            if start >= end {
                continue;
            }
            // Merging after ranking may bridge a deferred match. In that
            // case acknowledge only the rows actually present on this page.
            if !excerpt
                && (hit.context_role.is_some()
                    || !disjoint.is_some_and(|spans| spans.contains(&hit.lines)))
                && dropped
                    .get(dropped.partition_point(|n| *n < lo))
                    .is_none_or(|n| *n > hi)
            {
                // The second slot is for a ranked implementation displayed as
                // support. Its own direct dependencies may not have been
                // explored yet. A raw range or an abbreviated signature cannot
                // establish a new dependency search.
                let seed = match hit.context_role {
                    Some(
                        ContextRole::Primary
                        | ContextRole::Focused
                        | ContextRole::Candidate
                        | ContextRole::CandidateOutline,
                    ) => self.coverage.is_empty(),
                    // A linked wrapper may itself have been the next
                    // page's primary. Keep its visible edges reachable.
                    Some(ContextRole::Related) => {
                        hit.call_site.is_some()
                            && self.coverage.len() < 3
                            && hi - lo < 32
                            && hit.code.len() <= 2400
                    }
                    Some(ContextRole::Support) => {
                        self.coverage.len() == 1
                            && hit.score.is_some()
                            && hit.symbol_signature.is_some()
                            && hit.code.contains('(')
                            && hit.code.len() <= 2400
                    }
                    _ => false,
                };
                if seed && end - start <= 256 {
                    self.coverage.push(super::cache::Coverage {
                        linked: hit.context_role == Some(ContextRole::Related),
                        supporting: matches!(
                            hit.context_role,
                            Some(ContextRole::Support | ContextRole::Related)
                        ),
                        file: hit.file.clone(),
                        span: hit.lines,
                        shown: shown[start..end].to_vec(),
                    });
                }
                // Ordinary AST compaction still consumes one search result.
                self.ranges.push((hit.file.clone(), hit.lines));
            } else {
                // Only acknowledge the displayed spans of a budget-clipped
                // result. This also handles several hits merged into one.
                for span in shown[start..end].chunk_by(|a, b| a.checked_add(1) == Some(*b)) {
                    self.ranges
                        .push((hit.file.clone(), (span[0], span[span.len() - 1])));
                }
            }
        }
    }
}

/// The search limiter sees the selected blocks. Charge the actual code shown
/// here, including parent lines and any text added by the outline renderer.
/// As in --max-bytes / --max-tokens, transport markup and line numbers are
/// outside the code budget. This ledger is shared by every file and section.
#[derive(Default)]
struct OutlineBudget {
    literal_span: Option<(usize, usize)>,
    compact_call_numbers: bool,
    implicit_limit: bool,
    // On a definition page, keep its AST context ahead of the lexical
    // tail. The render ceiling still applies to every emitted line.
    prioritize_focus: bool,
    truncated: bool,
    max_bytes: Option<usize>,
    max_tokens: Option<usize>,
    bytes: usize,
    tokens: usize,
    page: RenderedOutline,
    repeats: repeats::Folds,
    // Track only AST call coordinates referenced on this page. A clipped
    // call or a delegate printed before its caller must not acquire a label.
    sites: HashMap<String, HashMap<usize, bool>>,
    batch: Option<plan::Request>,
    hidden: HashMap<PathBuf, Vec<usize>>,
    dependency_sources: Vec<(String, Arc<String>)>,
    read_rows: HashMap<String, HashSet<usize>>,
    menu: supplement::Menu,
    declarations: declarations::Pool,
    fills: Vec<completion::Fill>,
    pair_fill: Option<completion::Fill>,
    fill_sources: HashSet<u64>,
    indented: HashMap<String, HashSet<usize>>,
    blank: HashMap<String, HashSet<usize>>,
    continuity: continuity::Allowance,
    repaired_decision: bool,
    restored_rows: usize,
    outcome_rows: usize,
    nearby_files: usize,
    value_rows: usize,
    value_details: usize,
    value_detail_bytes: usize,
    value_bytes: usize,
    initializer_query: Option<String>,
    compact_sites: bool,
    shown: Vec<usize>,
    dropped: Vec<usize>,
    missing: Vec<String>,
    // A caller can cover a spelling before any matching declaration appears.
    declared: HashSet<String>,
    omitted_primary: bool,
    // Exact displayed coordinates, including context outside a ranked block.
    direct_rows: HashMap<String, HashSet<usize>>,
    invocation_available: bool,
    // Cumulative (bytes, tokens) of the last N unexpanded file groups.
    suffix_costs: Vec<(usize, usize)>,
    // Minimum number of reserved trailing files that includes this name.
    suffix_names: HashMap<String, usize>,
    named_query: bool,
    literal_query: bool,
    pair_names: Vec<String>,
    extended: bool,
    pair_remaining: usize,
    expanded_name: Option<String>,
}

// Match the SDK ceiling for unbounded outlines with lexical hits. Applying a
// token limit before ranking changes which matches seed the AST outline.
pub(super) const DEFAULT_OUTLINE_TOKENS: usize = 20_000;
const FILES_PER_PAGE: usize = 6;

impl OutlineBudget {
    // Count only numbered rows that survived the final budget. Alternative
    // signatures and annotated closing braces cannot replace an exact read.
    fn record_read_rows(&mut self, file: &str, rows: &[OutlineRow], source: &[&str]) {
        let Some(seen) = self.read_rows.get_mut(file) else {
            return;
        };
        // Compaction can omit a separator entirely. Once the missing
        // statements have been supplied by other excerpts, avoid suggesting
        // an exact read of whitespace alone. Inspect only bounded gaps in
        // the same source snapshot. Never mark omitted code as delivered.
        let mut previous = None;
        for n in rows.iter().filter_map(|row| row.number) {
            if let Some(start) = previous {
                if start < n && n - start <= 120 && n <= source.len() {
                    for i in start..n {
                        if source[i - 1].trim().is_empty() {
                            self.blank.entry(file.into()).or_default().insert(i);
                        }
                    }
                }
            }
            previous = n.checked_add(1);
        }
        seen.extend(rows.iter().filter_map(|row| {
            let n = row.number?;
            let line = *source.get(n.checked_sub(1)?)?;
            if line.trim().is_empty() {
                self.blank.entry(file.into()).or_default().insert(n);
                return None;
            }
            if self.shown.binary_search(&n).is_err() {
                return None;
            }
            if line != row.text && line.trim_start() == row.text.trim_start() {
                self.indented.entry(file.into()).or_default().insert(n);
            }
            if line != row.text {
                return None;
            }
            Some(n)
        }));
    }

    // Commit a helper only after the supplement survives rendering. Merge
    // its exact rows into an enclosing outline's continuation, leaving all
    // other holes intact. A clipped row never counts as source coverage.
    fn acknowledge_helper(&mut self, file: &str, (lo, hi): (usize, usize), before: usize) {
        let Some(seen) = self.read_rows.get(file) else {
            return;
        };
        let blank = self.blank.get(file);
        if !self.page.ranges[before..]
            .iter()
            .any(|(path, (a, b))| path == file && *a <= hi && *b >= lo)
            || !(lo..=hi).all(|n| seen.contains(&n) || blank.is_some_and(|v| v.contains(&n)))
        {
            return;
        }
        self.menu.completed(file, (lo, hi));
        if !self.page.ranges[before..]
            .iter()
            .any(|(path, span)| path == file && *span == (lo, hi))
        {
            self.page.ranges.push((file.to_owned(), (lo, hi)));
        }
        for prior in &mut self.page.coverage {
            if prior.file != file || prior.span.0 > lo || prior.span.1 < hi {
                continue;
            }
            let mut shown = prior.shown.clone();
            shown.extend((lo..=hi).filter(|n| seen.contains(n)));
            shown.sort_unstable();
            shown.dedup();
            if shown.len() <= 256 {
                prior.shown = shown;
            }
        }
    }

    // A compact preview can become complete when a later
    // supplement supplies its last missing rows. Only cache a
    // complete span after all of those rows actually fit.
    fn acknowledge_completed(&mut self, results: &[&SearchResult], before: usize) {
        let added = self.page.ranges.len();
        if before < added {
            for r in results.iter().filter(|r| {
                r.context_role == Some(ContextRole::Related) && !super::cache::cacheable(r)
            }) {
                let (lo, hi) = r.lines;
                if lo == 0
                    || hi < lo
                    || hi - lo >= 256
                    || !self.page.ranges[before..added]
                        .iter()
                        .any(|(file, (a, b))| file == &r.file && *a <= hi && *b >= lo)
                {
                    continue;
                }
                let Some(rows) = self.read_rows.get(&r.file) else {
                    continue;
                };
                if (lo..=hi).all(|n| {
                    rows.contains(&n) || self.blank.get(&r.file).is_some_and(|s| s.contains(&n))
                }) {
                    self.page.ranges.push((r.file.clone(), r.lines));
                }
            }
        }
    }

    // A visible blank separator or reindented signature need not be
    // fetched again. Count them when splitting the gaps too, so they
    // cannot force a reread of the code between them. Keep verbatim
    // coverage separate for session accounting and annotated rows.
    fn partial_ranges(
        &self,
        file: &str,
        span: (usize, usize),
        seen: &HashSet<usize>,
        limit: usize,
    ) -> Vec<(usize, usize)> {
        let blank = self.blank.get(file);
        let indented = self.indented.get(file);
        remaining_reads(
            span,
            |n| {
                seen.contains(n)
                    || blank.is_some_and(|s| s.contains(n))
                    || indented.is_some_and(|s| s.contains(n))
            },
            limit,
        )
    }

    // Preserve the complete outlines of the best-ranked files. Wait until
    // there is substantial source before splitting a page of tiny hits.
    // Deferred files never enter RenderedOutline::record or the session.
    fn enough_files(&self, shown: usize, total: usize, direct: usize, by_file: bool) -> bool {
        (shown >= direct || by_file && shown >= FILES_PER_PAGE)
            && total.saturating_sub(shown) >= FILES_PER_PAGE
            && self.tokens >= 2_000
    }

    fn for_page(
        results: &[&SearchResult],
        limits: Option<&SearchLimits>,
        plan: Option<&QueryPlan>,
    ) -> Self {
        let mut budget = Self::for_query(limits, plan);
        budget.literal_span = plan.and_then(|plan| scoped_literal_span(plan, results));
        for file in partial_targets(results) {
            budget.read_rows.entry(file.to_owned()).or_default();
        }
        // A declaration can precede thousands of ordinary matches. Its
        // role doesn't bound that tail. An internal page may also carry
        // totals even when the caller supplied no limits.
        budget.implicit_limit = limits.is_none_or(|l| {
            l.max_tokens.is_none() && l.max_bytes.is_none() && l.max_results.is_none()
        }) && results.iter().any(|hit| hit.context_role.is_none());
        budget.prioritize_focus = budget.implicit_limit
            && results
                .iter()
                .any(|r| !matches!(r.context_role, None | Some(ContextRole::Related)));
        budget
    }

    fn reserve_tail(&self) -> bool {
        (self.implicit_limit && !self.prioritize_focus)
            || self.max_bytes.is_some()
            || self.max_tokens.is_some()
    }
    fn new(limits: Option<&SearchLimits>) -> Self {
        Self {
            max_bytes: limits.and_then(|l| l.max_bytes),
            max_tokens: limits.and_then(|l| l.max_tokens),
            ..Self::default()
        }
    }

    fn for_query(limits: Option<&SearchLimits>, plan: Option<&QueryPlan>) -> Self {
        use probe_code::search::elastic_query::Expr;
        // A single symbol can tokenize to many words. Its partial matches
        // are poor evidence for opening a different function on a later page.
        Self {
            invocation_available: plan.is_some_and(|p| !matches!(p.ast, Expr::Term { .. })),
            named_query: plan.is_some_and(branch::named_query),
            literal_query: plan.is_some_and(|p| super::query::is_exact_search(&p.ast)),
            pair_remaining: 24,
            pair_names: plan.and_then(invocation::pair_names).unwrap_or_default(),
            ..Self::new(limits)
        }
    }

    fn source<'a>(&self, path: &str, text: &'a str) -> OutlineSource<'a> {
        OutlineSource {
            literal_span: self.literal_span,
            literal_query: self.literal_query,
            ..OutlineSource::new(path, text)
        }
    }

    fn register_sites(&mut self, results: &[&SearchResult]) {
        for site in results.iter().filter_map(|r| r.call_site.as_deref()) {
            self.sites
                .entry(site.file.clone())
                .or_default()
                .insert(site.line, false);
        }
    }

    fn call_label(&self, result: &SearchResult) -> Option<String> {
        let site = result.call_site.as_ref()?;
        if !matches!(
            result.context_role,
            Some(ContextRole::Support | ContextRole::Related)
        ) || !*self.sites.get(&site.file)?.get(&site.line)?
            || !self.shown.contains(&result.lines.0)
            || site.file.contains(['\n', '\r'])
        {
            return None;
        }
        if site.file == result.file {
            return Some(format!("called from line {}", site.line));
        }
        // Keep the filename when unambiguous in the already displayed source.
        let name = Path::new(&site.file).file_name()?;
        let file = if self
            .page
            .ranges
            .iter()
            .any(|(file, _)| file != &site.file && Path::new(file).file_name() == Some(name))
        {
            &site.file
        } else {
            name.to_str()?
        };
        Some(format!("called from {file}:{}", site.line))
    }

    fn reserve(&mut self, row: &OutlineRow) -> bool {
        if row.oversized_context() {
            return false;
        }
        let bytes = self.bytes.saturating_add(row.text.len());
        if self.max_bytes.is_some_and(|max| bytes > max) {
            return false;
        }
        let tokens = self.tokens.saturating_add(count_tokens(&row.text));
        if self.implicit_limit && tokens > DEFAULT_OUTLINE_TOKENS {
            self.truncated = true;
            return false;
        }
        if self.max_tokens.is_some_and(|max| tokens > max) {
            return false;
        }
        self.bytes = bytes;
        self.tokens = tokens;
        true
    }

    // An optional write must never displace a later answer, even in a
    // different file. Decline if a later AST outline has no known size yet.
    fn can_expand_focus<'a>(
        &self,
        expanded: impl FnOnce() -> Vec<OutlineRow>,
        tail: impl Iterator<Item = &'a SearchResult>,
    ) -> bool {
        if self.max_bytes.is_none() && self.max_tokens.is_none() {
            return true;
        }
        let mut trial = Self {
            bytes: self.bytes,
            tokens: self.tokens,
            max_bytes: self.max_bytes,
            max_tokens: self.max_tokens,
            ..Default::default()
        };
        let mut fits =
            |rows: Vec<OutlineRow>| rows.iter().all(|r| r.number.is_none() || trial.reserve(r));
        fits(expanded())
            && tail
                .into_iter()
                .all(|r| prepared(r) && fits(selected_rows(r)))
    }

    fn render(&mut self, rows: &[OutlineRow], xml: bool, dry_run: bool, prepared: bool) -> String {
        self.render_with_highlights(rows, xml, dry_run, prepared, None, None)
    }

    fn render_with_highlights(
        &mut self,
        rows: &[OutlineRow],
        xml: bool,
        dry_run: bool,
        prepared: bool,
        paint: Option<&Regex>,
        first: Option<(usize, usize)>,
    ) -> String {
        use colored::*;
        use std::fmt::Write;

        // Reserve matches before extra context, then emit in source order.
        let fold = std::mem::take(&mut self.repeats.mask);
        self.repeats.hidden.clear();
        let before = (self.bytes, self.tokens);
        let mut include = vec![true; rows.len()];
        let mut take = self
            .page
            .continuation
            .buffer
            .as_mut()
            .map_or(rows.len(), |out| out.reserve_rows(rows.len()));
        // Do not consume the header of the next match when the call
        // itself falls just beyond the transport boundary.
        if take > 0
            && rows
                .get(take)
                .is_some_and(|r| r.kind == OutlineLineType::MatchedLine)
            && rows[take - 1].kind != OutlineLineType::MatchedLine
            && !rows[take - 1].text.trim().is_empty()
        {
            take -= 1;
        }
        if !dry_run {
            // Source order can put a long series of tiny forwarding
            // methods before the highest ranked overload. Give that
            // method first claim on room without hiding pageable blocks.
            // Keep reservation order identical on retries. If a later call
            // falls outside the delivered prefix, its original reservation
            // still prevents a long signature from displacing earlier calls.
            let mut excluded = (0, 0);
            for priority in (if first.is_some() { 0 } else { 1 })..=2 {
                for (i, row) in rows.iter().enumerate() {
                    let Some(n) = row.number else { continue };
                    let group = if first.is_some_and(|(start, end)| start <= n && n <= end) {
                        0
                    } else if row.kind == OutlineLineType::MatchedLine {
                        1
                    } else {
                        2
                    };
                    if priority == group {
                        let old = (self.bytes, self.tokens);
                        include[i] = self.reserve(row);
                        if i >= take && include[i] {
                            excluded.0 += self.bytes - old.0;
                            excluded.1 += self.tokens - old.1;
                            include[i] = false;
                        }
                    }
                }
            }
            self.bytes -= excluded.0;
            self.tokens -= excluded.1;
        }

        self.shown.clear();
        self.dropped.clear();
        // An omitted primary row takes precedence over supplemental results,
        // even if a later section fits in full.
        if include.contains(&false) {
            self.omitted_primary = true;
            self.missing.clear();
        }
        // A blank separator can fit even after we have run out of room
        // for source. Keep one extract location without implying the
        // section was read or charging whitespace to the next match.
        if !self.implicit_limit
            && include.contains(&false)
            && !rows
                .iter()
                .zip(&include)
                .any(|(row, &show)| show && row.number.is_some() && !row.text.trim().is_empty())
        {
            (self.bytes, self.tokens) = before;
            let (mut first, mut matched) = (None, None);
            for (row, &show) in rows.iter().zip(&include) {
                if !show {
                    self.dropped.push(row.number.unwrap());
                    first.get_or_insert(row);
                    if row.kind == OutlineLineType::MatchedLine {
                        matched.get_or_insert(row);
                    }
                }
            }
            if matched.is_some_and(|hit| !hit.oversized_context()) {
                self.page.omitted_section = true;
            }
            let row = matched.or(first).expect("at least one row was omitted");
            let n = row.number.unwrap();
            let reason = if row.oversized_context() {
                "oversized context"
            } else {
                "outline budget"
            };
            return format!("... omitted at line {n} ({reason}) ...\n");
        }
        let mut out = String::new();
        let mut omitted = false;
        let mut explained_budget = false;
        // Keep clipping and paging identical. Previously seen rows are
        // folded only after every row in the section has been admitted.

        let fold = if include.contains(&false) {
            &[][..]
        } else {
            &fold[..]
        };
        // Only trim at a hard page stop. A section that exceeds an
        // explicit limit may still be followed by smaller matching rows.
        let tail = if self.truncated {
            rows.iter()
                .zip(&include)
                .rposition(|(row, &show)| {
                    show && row.number.is_some() && !row.text.trim_matches([' ', '\t']).is_empty()
                })
                .map_or(0, |i| i + 1)
        } else {
            rows.len()
        };
        for (i, (row, show)) in rows.iter().zip(include).enumerate() {
            // Charge the previous row when its full text is known. A file
            // header between rows must not count against the previous row.
            if i != 0 {
                if let Some(buffer) = &mut self.page.continuation.buffer {
                    buffer.row_ends.push(buffer.text.len() + out.len());
                }
            }
            if !show {
                let n = row.number.unwrap();
                self.dropped.push(n);
                if !omitted {
                    if row.oversized_context() {
                        writeln!(out, "... omitted at line {n} (oversized context) ...").unwrap();
                    } else if explained_budget {
                        writeln!(out, "... budget gap at {n} ...").unwrap();
                    } else {
                        writeln!(out, "... omitted at line {n} (outline budget) ...").unwrap();
                        explained_budget = true;
                    }
                }
                omitted = true;
                continue;
            }
            if let Some(n) = row.number {
                if omitted && i >= tail {
                    // This separator was reserved but will not be printed.
                    self.bytes -= row.text.len();
                    self.tokens -= count_tokens(&row.text);
                    continue;
                }
                // Numbering blank separators can cost as much space as
                // the surrounding code. Retain a visual paragraph break.
                if self.page.continuation.buffer.is_some() && row.text.trim().is_empty() {
                    if !out.is_empty() && !omitted && !out.ends_with("\n\n") {
                        out.push('\n');
                    }
                    self.repeats.bytes += row.text.len();
                    self.repeats.tokens += count_tokens(&row.text);
                    continue;
                }
                if !row.text.trim().is_empty() {
                    self.shown.push(n);
                    if row.kind != OutlineLineType::ClosingBrace {
                        self.missing
                            .retain(|name| !direct::contains(&row.text, name));
                    }
                }
                omitted = false;
                if fold.get(i) == Some(&true) {
                    self.repeats.hidden.push(n);
                    if i == 0 || !fold[i - 1] {
                        // One marker can span both a compaction gap and
                        // repeated lines, without claiming all were shown.
                        if out.ends_with("\n...\n") {
                            out.truncate(out.len() - 4);
                        }
                        if !out.ends_with(repeats::MARKER) {
                            out.push_str(repeats::MARKER);
                        }
                    }
                    self.repeats.bytes += row.text.len();
                    self.repeats.tokens += count_tokens(&row.text);
                    continue;
                }
                if dry_run {
                    writeln!(out, "{n}").unwrap();
                } else if self.compact_call_numbers && prepared && !xml {
                    writeln!(out, "{n} {}", row.text).unwrap();
                } else if xml || prepared {
                    writeln!(out, "{n:4} {}", row.text).unwrap();
                } else if row.dimmed() {
                    writeln!(
                        out,
                        "{n:<4} {}",
                        highlight(&row.text, paint).as_ref().dimmed()
                    )
                    .unwrap();
                } else {
                    writeln!(out, "{n:<4} {}", highlight(&row.text, paint)).unwrap();
                }
            } else if !omitted {
                if row.text == "..." && out.ends_with(repeats::MARKER) {
                    continue;
                }
                if row.kind == OutlineLineType::ClosingBrace {
                    // Optional labels never force a continuation.
                    if dry_run
                        || (self.implicit_limit
                            && self.tokens + count_tokens(&row.text) > DEFAULT_OUTLINE_TOKENS)
                        || !self.reserve(row)
                    {
                        continue;
                    }
                }
                writeln!(out, "{}", row.text).unwrap();
            }
        }
        if !rows.is_empty() {
            if let Some(buffer) = &mut self.page.continuation.buffer {
                buffer.row_ends.push(buffer.text.len() + out.len());
            }
        }
        if xml {
            escape_xml(&out)
        } else {
            out
        }
    }
}

fn trailing_option(
    rows: &[OutlineRow],
    source: &OutlineSource<'_>,
    seen: Option<&super::cache::Spans>,
) -> Option<Vec<OutlineRow>> {
    let mut extra = None;
    for (i, part) in rows.windows(3).enumerate() {
        let (Some(a), None, Some(b)) = (part[0].number, part[1].number, part[2].number) else {
            continue;
        };
        if a + 2 != b || part[1].text != "..." || seen.is_some_and(|s| s.contains(a + 1)) {
            continue;
        }
        let is_close = |n: usize| {
            source
                .lines
                .get(n - 1)
                .is_some_and(|s| s.trim_start().starts_with(['}', ')', ']']))
        };
        if !is_close(a) || !is_close(b) {
            continue;
        }
        let line = source.lines[a];
        if line.len() > 160 || !line.contains([':', '=']) {
            continue;
        }
        let Some(mut node) = source.node_at(a + 1) else {
            continue;
        };
        while node.start_position().row == a && node.end_position().row == a {
            if matches!(
                node.kind(),
                "pair"
                    | "field_initializer"
                    | "keyed_element"
                    | "keyword_argument"
                    | "named_argument"
                    | "named_argument_expression"
                    | "entry"
            ) {
                if node.parent().is_some_and(|p| {
                    p.start_position().row < a - 1 && p.end_position().row == b - 1
                }) {
                    extra.get_or_insert_with(|| rows.to_vec())[i + 1] = OutlineRow {
                        number: Some(a + 1),
                        text: line.to_owned(),
                        kind: OutlineLineType::NestedContext,
                    };
                }
                break;
            }
            let Some(parent) = node.parent() else { break };
            node = parent;
        }
    }
    extra
}

fn outline_keywords(section: &[&SearchResult]) -> Vec<String> {
    let mut keywords = Vec::new();
    for kw in section
        .iter()
        .flat_map(|r| r.matched_keywords.iter().flatten())
    {
        if !keywords.contains(kw) {
            keywords.push(kw.clone());
        }
    }
    keywords
}

/// Print one section per selected definition and a single source-ordered
/// outline for remaining unmarked results. XML and text use the same selection.
fn print_file_sections(
    results: &[&SearchResult],
    later: &[(&str, Vec<&SearchResult>)],
    file_path: &str,
    file_cache: &HashMap<PathBuf, Arc<String>>,
    exact: Option<&str>,
    xml: bool,
    dry_run: bool,
    budget: &mut OutlineBudget,
    paging: &overflow::Paging,
    hints: &mut Vec<serde_json::Value>,
) {
    if paging.files_only {
        return;
    }
    if dry_run {
        for hit in results {
            budget.page.continuation.line(format_args!(
                "<lines>{}-{}</lines>",
                hit.lines.0, hit.lines.1
            ));
        }
        return;
    }
    let mut source = None;
    let mut original = None;
    // A selected definition can share a file with broader lexical matches.
    // Skip only coordinates actually printed with the same source text.
    let mixed = results
        .first()
        .is_some_and(|r| r.context_role.is_some() && prepared(r))
        && results.last().is_some_and(|r| r.context_role.is_none());
    let mut displayed: HashMap<usize, &str> = HashMap::new();
    let mut remaining = results;
    let mut previous_support: Option<(usize, Option<&crate::models::ParentContext>)> = None;
    let query = paging.supplement.as_ref().filter(|_| {
        hints.is_empty()
            && (budget.read_rows.contains_key(file_path) || budget.menu.consider(file_path))
    });
    let cached = file_cache.get(Path::new(file_path));
    let can_collect = |limit: usize| {
        hints.is_empty()
            && !budget.truncated
            && budget.tokens < 3000
            && budget.declarations.accepts(file_path)
            && (cached.is_some_and(|text| text.len() <= limit)
                || cached.is_none()
                    && std::fs::metadata(file_path)
                        .is_ok_and(|m| m.is_file() && m.len() <= limit as u64))
    };
    let collect = paging
        .declarations
        .as_ref()
        .filter(|_| can_collect(declarations::MAX_FILE));
    let pair = paging.named_pair.as_ref().filter(|_| {
        budget.pair_fill.is_none()
            && !budget.repaired_decision
            && budget.declarations.emitted.len() < 8
            && can_collect(if budget.declarations.emitted.is_empty() {
                2 * declarations::MAX_FILE
            } else {
                declarations::MAX_FILE
            })
    });
    let dependencies = !xml
        && paging.dependencies.is_some()
        && budget.dependency_sources.len() < 3
        && can_collect(2 * declarations::MAX_FILE);
    let snapshot = if (query.is_some() || collect.is_some() || pair.is_some() || dependencies)
        && cached.is_none()
    {
        std::fs::read_to_string(file_path).ok()
    } else {
        None
    };
    if query.is_some() || collect.is_some() || pair.is_some() || dependencies {
        budget.read_rows.entry(file_path.to_owned()).or_default();
    }
    while let Some(result) = remaining.first() {
        if budget
            .page
            .continuation
            .buffer
            .as_ref()
            .is_some_and(|b| b.cut)
        {
            break;
        }
        let count = if result.context_role.is_some() {
            1
        } else {
            remaining.len()
        };
        let (section, tail) = remaining.split_at(count);
        remaining = tail;
        let text = cached.map(|s| s.as_str()).or(snapshot.as_deref());
        let from_disk = text.filter(|_| !prepared(result));
        let keywords = from_disk
            .map(|_| outline_keywords(section))
            .unwrap_or_default();
        let mut removed = Vec::new();
        let mut rows = if let Some(text) = from_disk {
            let parsed = source.get_or_insert_with(|| budget.source(file_path, text));
            let (mut lines, closings) = if paging.site_outline {
                literal::sites(section, parsed, exact)
            } else {
                file_outline(section, parsed, exact)
            };
            if result.context_role.is_none() {
                paging.omit_previous_rule(file_path, parsed, &mut lines);
                if let Some(request) = paging.usage.as_ref().filter(|_| paging.limited_results) {
                    usage::limit_window(parsed, &request.name, &mut lines);
                }
            }
            let render_selected = |lines: Vec<_>, fill_gaps| {
                render_outline(
                    lines.into_iter().filter(|(n, _)| {
                        result.context_role.is_some()
                            || !displayed.get(n).is_some_and(|&line| {
                                // AST slices can omit leading indentation.
                                parsed
                                    .lines
                                    .get(n - 1)
                                    .is_some_and(|s: &&str| s.trim() == line.trim())
                            })
                    }),
                    &parsed.lines,
                    file_path,
                    &closings,
                    0,
                    xml,
                    // Tiny-body expansion must not put rows back after
                    // the lexical pass removed a delivered declaration.
                    |n| {
                        fill_gaps && !paging.site_outline
                            // A tiny gap can contain a whole sibling method.
                            // Leave deferred calls to their own page.
                            && !paging.usage.as_ref().is_some_and(|request|
                                usage::additional_call(parsed, n, &request.name))
                            && !displayed.contains_key(&n)
                            && !paging
                                .shown_declarations
                                .get(file_path)
                                .is_some_and(|spans| spans.contains(n))
                    },
                )
            };
            let render = |lines| render_selected(lines, true);
            if !dry_run && result.context_role.is_none() {
                literal::fit_parent_docs(section, parsed, &mut lines, &closings, budget, &render);
                // Keep the lexical blocks, their matches and their session
                // keys. A definition inside one of them can still contribute
                // its bounded preview as ordinary, non-matching context.
                if paging.preferred_methods.iter().any(|m| m.file == file_path) {
                    let mut expanded: BTreeMap<_, _> = lines.iter().cloned().collect();
                    for method in &paging.preferred_methods {
                        if method.file != file_path
                            || !section
                                .iter()
                                .any(|h| h.lines.0 <= method.lines.0 && method.lines.1 <= h.lines.1)
                        {
                            continue;
                        }
                        for (number, original) in prepared_lines(method) {
                            if let Some(n) = number.filter(|&n| {
                                parsed
                                    .lines
                                    .get(n - 1)
                                    .is_some_and(|s| s.trim() == original.trim())
                            }) {
                                expanded.entry(n).or_insert(OutlineLineType::NestedContext);
                            }
                        }
                    }
                    if expanded.len() > lines.len() {
                        let mut extra: Vec<_> = expanded.into_iter().collect();
                        // An enclosing comment can fit by itself yet displace
                        // the requested methods when the budget increases.
                        // Price the complete outline before dropping bodies.
                        literal::fit_parent_docs(
                            section, parsed, &mut extra, &closings, budget, &render,
                        );
                        let rows = render(extra.clone());
                        // A preview may not turn a complete lexical page into
                        // a truncated one. If the original already overflows,
                        // prefer the exact declaration if its file still fits.
                        if invocation::fits(&rows, budget, later, file_cache, xml)
                            || (!budget.page.member_lookup
                                && !invocation::fits(
                                    &render(lines.clone()),
                                    budget,
                                    later,
                                    file_cache,
                                    xml,
                                )
                                && invocation::fits(&rows, budget, &[], file_cache, xml))
                        {
                            lines = extra;
                        }
                    }
                }
            }
            if let Some(request) = paging
                .usage
                .as_ref()
                .filter(|_| remaining.is_empty() && !dry_run && !paging.resuming())
            {
                let mut original = None;
                for mut extra in usage::rows(parsed, &lines, request, Path::new(&result.file))
                    .into_iter()
                    .flatten()
                {
                    if paging.limited_results {
                        usage::limit_window(parsed, &request.name, &mut extra);
                    }
                    let expanded = render(extra.clone());
                    if continuity::preserves(
                        original.get_or_insert_with(|| render(lines.clone())),
                        &expanded,
                        parsed,
                    ) && invocation::fits(&expanded, budget, later, file_cache, xml)
                    {
                        lines = extra;
                        break;
                    }
                }
            }
            if exact.is_none() && !dry_run {
                if let Some(extra) = inline_guard_writes(result, parsed, &lines) {
                    let tail = remaining
                        .iter()
                        .chain(later.iter().flat_map(|(_, hits)| hits))
                        .copied();
                    if budget.can_expand_focus(|| render(extra.clone()), tail) {
                        lines = extra;
                    }
                }
            }
            if result.context_role.is_none()
                && !paging.anchors.is_empty()
                && file_path.ends_with(".rs")
            {
                let shown = lines.iter().map(|&(n, _)| n).collect();
                if let Some((lo, hi)) = parsed.tree.as_ref().and_then(|tree| {
                    super::definitions::macro_links::visible_rule(
                        tree,
                        parsed.text,
                        &shown,
                        &paging.anchors,
                    )
                }) {
                    let mut wider = lines.clone();
                    wider.extend(
                        (lo..=hi)
                            .filter(|n| !shown.contains(n))
                            .map(|n| (n, OutlineLineType::NestedContext)),
                    );
                    wider.sort_unstable_by_key(|r| r.0);
                    if remaining.is_empty()
                        && invocation::fits(&render(wider.clone()), budget, later, file_cache, xml)
                    {
                        lines = wider;
                    }
                }
            }
            if result.context_role == Some(ContextRole::Focused)
                && !dry_run
                && exact.is_none()
                && !paging.resuming()
            {
                if let Some(added) = paging
                    .requested
                    .as_ref()
                    .and_then(|q| q.focused_gaps(result, parsed, &lines))
                    .or_else(|| {
                        continuity::Request::member(paging.focused_member.as_deref()?)
                            .focused_gaps(result, parsed, &lines)
                    })
                    .or_else(|| {
                        continuity::dispatch_gaps(
                            paging.bare_name.as_deref()?,
                            result,
                            parsed,
                            &lines,
                        )
                    })
                {
                    let tail = remaining
                        .iter()
                        .chain(later.iter().flat_map(|(_, hits)| hits))
                        .copied();
                    let expanded = render(added.clone());
                    if continuity::preserves(&render(lines.clone()), &expanded, parsed)
                        && budget.can_expand_focus(|| expanded, tail)
                    {
                        lines = added;
                    }
                }
            }
            if focused(result) {
                if let Some(hint) = omitted_range(result, lines.iter().map(|(line, _)| *line)) {
                    hints.clear();
                    hints.push(hint);
                }
            }
            let expandable = !dry_run && exact.is_none() && result.context_role.is_none();
            // Reserve half the allowance for each requested declaration.
            // Once one fits, the second can use its unspent rows too.
            // A method plus a field should still favor a focused branch.
            let mut named = None;
            if expandable {
                while let Some((index, extra)) = invocation::named_body(
                    section,
                    parsed,
                    named.as_deref().unwrap_or(&lines),
                    &budget.pair_names,
                    if budget.pair_names.len() == 2 {
                        12
                    } else {
                        budget.pair_remaining
                    },
                    24,
                )
                .or_else(|| {
                    paired_guard::expand(
                        section,
                        parsed,
                        named.as_deref().unwrap_or(&lines),
                        &budget.pair_names,
                        budget.expanded_name.as_deref(),
                        budget.pair_remaining.min(12),
                    )
                }) {
                    budget.expanded_name = Some(budget.pair_names.remove(index));
                    let prev_len = named.as_ref().map_or(lines.len(), Vec::len);
                    budget.pair_remaining -= extra.len() - prev_len;
                    named = Some(extra);
                }
            }
            let expansion = if let Some(extra) = named {
                Some(render(extra))
            } else if expandable && budget.invocation_available {
                let invocation = (keywords.len() >= 2)
                    .then(|| invocation::expand(section, parsed, &lines))
                    .flatten();
                let expansion = invocation.or_else(|| {
                    if budget.named_query {
                        branch::expand(section, parsed, &lines)
                    } else {
                        None
                    }
                });
                expansion.map(|extra| {
                    budget.invocation_available = false;
                    render(extra)
                })
            } else {
                None
            };
            let expansion = expansion.or_else(|| {
                if !expandable || budget.extended || paging.resuming() {
                    return None;
                }
                let (_, extra) =
                    invocation::named_body(section, parsed, &lines, &paging.operations, 40, 64)?;
                budget.extended = true;
                Some(render(extra))
            });
            let expansion = expansion.or_else(|| {
                if expandable
                    && (!paging.by_file || later.is_empty() && !paging.resuming())
                    && budget.max_bytes.is_none()
                {
                    lexical_write(section, parsed, &lines).map(render)
                } else {
                    None
                }
            });
            let base = expansion
                .filter(|rows| invocation::fits(rows, budget, later, file_cache, xml))
                // Raw admission failed, but the ordinary AST outline can
                // still fit. Preserve its context before narrowing further.
                .or_else(|| {
                    if !paging.compact_first {
                        return None;
                    }
                    let rows = render(lines.clone());
                    invocation::fits(&rows, budget, later, file_cache, xml).then_some(rows)
                })
                .unwrap_or_else(|| {
                    // A quoted identifier may narrow a skipped block to
                    // the requested name even when expansion is forbidden.
                    if (expandable || paging.compact_first)
                        && paging.focus(parsed, &mut lines, &mut removed)
                    {
                        budget.page.deferred_matches = true;
                    }
                    render(lines)
                });
            let base = exact
                .filter(|_| {
                    budget.initializer_query.is_some()
                        && remaining.is_empty()
                        && removed.is_empty()
                        && !budget.truncated
                        && !budget.page.deferred_matches
                })
                .and_then(|query| {
                    initializer::expand(
                        query,
                        section,
                        parsed,
                        &base,
                        budget,
                        |lines| render_selected(lines, false),
                        |rows, ledger| {
                            invocation::page_tokens(rows, ledger, later, file_cache, xml)
                        },
                    )
                })
                .unwrap_or(base);
            // Never bypass continuation filtering, consume reserved rows,
            // or displace a line restored implicitly by the text renderer.
            if expandable && !paging.resuming() && removed.is_empty() {
                let fits_extra = |rows: &[OutlineRow], ledger: &mut OutlineBudget| {
                    // Leave space for line numbers and SDK metadata.
                    let cap = ledger.max_tokens.unwrap_or(DEFAULT_OUTLINE_TOKENS);
                    invocation::page_tokens(rows, ledger, later, file_cache, xml)
                        .is_some_and(|tokens| tokens <= cap - cap / 4)
                };
                let base = paging
                    .bare_name
                    .as_deref()
                    .or(paging.scoped_name.as_deref())
                    .filter(|name| super::definitions::bare_compound(name))
                    .or(paging.instance.as_deref())
                    .and_then(|query| {
                        value_steps::complete(
                            query,
                            section,
                            parsed,
                            &base,
                            budget,
                            // The base includes any previously filled gaps. Newly
                            // exposed gaps may contain unrelated nested branches
                            // outside the selected slice and its row allowance.
                            |lines| render_selected(lines, false),
                            |next, ledger| {
                                if paging.instance.is_some() {
                                    fits_extra(next, ledger)
                                } else {
                                    invocation::fits(next, ledger, later, file_cache, xml)
                                }
                            },
                        )
                    })
                    .unwrap_or(base);
                let base = paging
                    .requested
                    .as_ref()
                    .and_then(|q| {
                        q.operations(section, parsed, &base, budget, &render, |next, ledger| {
                            invocation::fits(next, ledger, later, file_cache, xml)
                        })
                    })
                    .unwrap_or(base);
                let base =
                    if remaining.is_empty() && !budget.truncated && !budget.page.deferred_matches {
                        record_inputs::expand(section, parsed, &base)
                            .map(&render)
                            .filter(|rows| {
                                continuity::preserves(&base, rows, parsed)
                                    && invocation::fits(rows, budget, later, file_cache, xml)
                            })
                            .unwrap_or(base)
                    } else {
                        base
                    };
                // A declaration may start on the right of an assignment.
                // Keep all callers, including later files and implicit gap rows.
                let base = paging
                    .bare_name
                    .as_deref()
                    .or(paging.scoped_name.as_deref())
                    .filter(|_| {
                        !budget.extended
                            && budget.max_bytes.is_none()
                            && budget.max_tokens.is_none_or(|n| n >= 2000)
                            && !budget.truncated
                            && !budget.page.deferred_matches
                            && remaining.is_empty()
                            && !paging.by_file
                    })
                    .and_then(|name| invocation::assigned_body(name, section, parsed, &base))
                    .map(&render)
                    .filter(|rows| {
                        continuity::preserves(&base, rows, parsed) && fits_extra(rows, budget)
                    })
                    .inspect(|_| budget.extended = true)
                    .unwrap_or(base);
                // A scoped identifier may have several owners. Complete
                // each file's last use only after reserving all later hits.
                let base = paging
                    .scoped_name
                    .as_deref()
                    .filter(|_| {
                        remaining.is_empty()
                            && !budget.truncated
                            && !budget.page.deferred_matches
                            && budget.max_tokens.is_none_or(|n| n >= 2000)
                    })
                    .and_then(|name| scoped::extend(name, section, parsed, &base))
                    .map(|lines| render_selected(lines, false))
                    .filter(|rows| {
                        continuity::preserves(&base, rows, parsed) && fits_extra(rows, budget)
                    })
                    .inspect(|_| budget.extended = true)
                    .unwrap_or(base);
                // Reserve a direct match for each identifier before spending any
                // additional rows on the body of an already visible function.
                let mut base = base;
                // Reserve up to 16 more lines for a second small declaration.
                // A single declaration still has the original 32-line cap.
                let remaining_rows = 48usize.saturating_sub(budget.restored_rows);
                // Spend the existing branch allowance on local expressions only
                // in the leading files and when every primary row still fits.
                let present = |rows: &[OutlineRow], name: &str| {
                    rows.iter().any(|r| {
                        r.number.is_some()
                            && r.kind != OutlineLineType::ClosingBrace
                            && direct::contains(&r.text, name)
                    })
                };
                let nearby = budget.nearby_files < 3;
                budget.nearby_files += 1;
                if (remaining_rows > 0 || budget.outcome_rows < 12)
                    && !paging.requested_names.is_empty()
                    && !budget.omitted_primary
                    && base.len() <= 1024
                    && parsed.text.len() <= 1024 * 1024
                    && (!paging.mixed_names
                        || paired_guard::mixed_hits(parsed, &base, &paging.requested_names))
                    && section.first().is_some_and(|hit| {
                        let path = Path::new(&hit.file);
                        !crate::language::is_test_file(path)
                            && super::definitions::safe_target(path)
                    })
                    && !budget.truncated
                    && !budget.page.deferred_matches
                    && remaining.is_empty()
                {
                    let complete = budget.missing.iter().all(|name| present(&base, name));
                    if remaining_rows > 0 && complete {
                        let restored = invocation::requested_bodies(
                            section,
                            parsed,
                            &mut base,
                            &paging.requested_names,
                            remaining_rows,
                            render,
                            |next| fits_extra(next, budget),
                        );
                        budget.restored_rows += restored.unwrap_or_default();
                    }
                    // A long function stays compact. Limit the page to a few
                    // local outcomes associated with visible conditions.
                    for local in [false, true] {
                        if budget.outcome_rows >= 12 || local && !nearby {
                            break;
                        }
                        // fits_extra prices later files lazily. Check their names
                        // once, even when falling back to individual branches.
                        let mut covered = complete.then_some(true);
                        if let Some((next, count)) = paired_guard::outcomes(
                            section,
                            parsed,
                            &base,
                            &paging.requested_names,
                            12 - budget.outcome_rows,
                            local,
                            |lines| render_selected(lines, false),
                            |next| {
                                if covered == Some(false) || !fits_extra(next, budget) {
                                    return false;
                                }
                                *covered.get_or_insert_with(|| {
                                    budget.missing.iter().all(|name| {
                                        present(&base, name)
                                            || budget
                                                .suffix_names
                                                .get(name)
                                                .is_some_and(|&count| count <= later.len())
                                    })
                                })
                            },
                        ) {
                            budget.outcome_rows += count;
                            base = next;
                        }
                    }
                }
                if !budget.repaired_decision
                    && !budget.truncated
                    && !budget.page.deferred_matches
                    && (!budget.implicit_limit || budget.prioritize_focus)
                    && remaining.is_empty()
                    && removed.is_empty()
                {
                    if let Some(next) = paging
                        .repair_decisions
                        .as_ref()
                        .and_then(|q| decision_gaps::expand(q, section, parsed, &base, render))
                        .filter(|rows| invocation::fits(rows, budget, later, file_cache, xml))
                    {
                        budget.repaired_decision = true;
                        next
                    } else {
                        base
                    }
                } else {
                    base
                }
            } else {
                base
            }
        } else {
            section.iter().flat_map(|r| selected_rows(r)).collect()
        };
        if let Some(plan) = &paging.secondary {
            plan.preview(file_path, section, &mut rows);
        }
        // A lexical outline can present both methods together. Rejoin
        // their gaps here only when every other ranked row still fits.
        let mut inline_ranges = Vec::new();
        if let (Some(names), Some(text)) = (pair, text) {
            if remaining.is_empty()
                && !later.iter().any(|(path, _)| *path == file_path)
                && !budget.truncated
                && !budget.page.deferred_matches
                && hints.is_empty()
                && names.iter().all(|name| text.contains(name))
            {
                let parsed = source.get_or_insert_with(|| budget.source(file_path, text));
                if let Some((fill, inline)) =
                    completion::complete_pair(names, file_path, parsed, budget, &rows)
                {
                    if let Some(next) = inline
                        .then(|| completion::inline_pair(&rows, &fill))
                        .flatten()
                        .filter(|next| invocation::fits(next, budget, later, file_cache, xml))
                    {
                        rows = next;
                        inline_ranges = fill.ranges;
                        budget.repaired_decision = true;
                    } else {
                        budget.pair_fill = Some(fill);
                    }
                }
            }
        }
        // A compacted object can end with a single unseen option
        // between two nested closings. Keep the complete entry only
        // when the remaining unexpanded outlines still fit.
        if !xml
            && result.context_role.is_none()
            && from_disk.is_some()
            && !dry_run
            && !paging.resuming()
            && !paging.compact_first
            && remaining.is_empty()
            && removed.is_empty()
            && !budget.truncated
            && !budget.page.deferred_matches
            && !mixed
            && exact.is_none()
        {
            if let Some(parsed) = &source {
                if let Some(extra) = trailing_option(
                    &rows,
                    parsed,
                    paging.shown_declarations.get(file_path).map(|s| s.as_ref()),
                ) {
                    if invocation::page_tokens(&extra, budget, later, file_cache, xml).is_some() {
                        rows = extra;
                    }
                }
            }
        }
        // Separate selection and AST compaction from output-budget clipping.
        if !dry_run && super::definitions::trace::enabled() {
            for hit in section {
                let shown: Vec<_> = rows
                    .iter()
                    .filter_map(|row| row.number)
                    .filter(|n| (hit.lines.0..=hit.lines.1).contains(n))
                    .collect();
                super::definitions::trace::emit("prepared", (&hit.file, hit.lines, shown));
            }
        }
        let first = paging
            .preferred_methods
            .first()
            .filter(|method| {
                !budget.page.member_lookup
                    && method.file == file_path
                    && paging.preferred_methods.len() > 1
                    && paging.preferred_methods.iter().all(|m| m.file == file_path)
                    && section
                        .iter()
                        .any(|h| h.lines.0 <= method.lines.0 && method.lines.1 <= h.lines.1)
            })
            .map(|m| m.lines);
        let paint = (!xml && !dry_run && !keywords.is_empty())
            .then(|| highlights(&keywords))
            .flatten();
        let visible_source = source.as_ref().filter(|_| {
            paging.remember_rows && from_disk.is_some() && result.context_role.is_none()
        });
        let snapshot_hash = visible_source.map(|src| {
            paging
                .original_hashes
                .get(Path::new(file_path))
                .cloned()
                .unwrap_or_else(|| format!("{:x}", md5::compute(src.text.as_bytes())))
        });
        if let (Some(src), Some(hash), Some((saved, spans))) = (
            visible_source,
            snapshot_hash.as_ref(),
            paging.printed.get(file_path),
        ) {
            if hash == saved && !mixed {
                budget.repeats.mask = repeats::mask(&rows, src, spans, &budget.missing);
            }
        }
        budget.compact_call_numbers = (budget.max_tokens.is_some() || budget.implicit_limit)
            && (result.node_type == super::related::direct_callers::DIRECT_CALL
                || result.node_type == usage::CALL_WINDOW);
        let block = if first.is_some() || paint.is_some() {
            budget.render_with_highlights(
                &rows,
                xml,
                dry_run,
                from_disk.is_none(),
                paint.as_ref(),
                first,
            )
        } else {
            budget.render(&rows, xml, dry_run, from_disk.is_none())
        };
        if !budget.shown.is_empty() {
            if mixed && prepared(result) {
                for (n, line) in prepared_lines(result) {
                    if let Some(n) = n.filter(|n| budget.shown.binary_search(n).is_ok()) {
                        displayed.insert(n, line);
                    }
                }
            }
            if !dry_run {
                // Source rows are ordered, except for potentially overlapping
                // fallback blocks when the file disappeared before rendering.
                if !removed.is_empty() {
                    // Keep elisions local to this section. An ordinary
                    // compacted result later on the page remains consumed.
                    budget.dropped.extend(removed);
                    budget.dropped.sort_unstable();
                } else if from_disk.is_none() && section.len() > 1 {
                    budget.shown.sort_unstable();
                    budget.dropped.sort_unstable();
                }
                if !budget.missing.is_empty() {
                    budget
                        .direct_rows
                        .entry(file_path.to_owned())
                        .or_default()
                        .extend(&budget.shown);
                }
                if paging.quoted_tail.is_some() && !paging.requested_names.is_empty() {
                    if let Some(src) = source.as_ref() {
                        direct::note_declarations(budget, src, &paging.requested_names);
                    }
                }
                budget.page.record(
                    section,
                    &budget.shown,
                    &budget.dropped,
                    paging.disjoint.get(file_path),
                );
                // A repeated row still acknowledges the same result. Only
                // rows actually visible now can satisfy a new read or hint.
                if !budget.repeats.hidden.is_empty() {
                    budget
                        .shown
                        .retain(|n| budget.repeats.hidden.binary_search(n).is_err());
                }
                // Suggestions can come from a rendered outline or a lexical block.
                // Neither kind of hint is allowed to suppress a later match.
                if paging.use_cues && budget.page.cues.len() < 128 {
                    for row in &rows {
                        let Some(n) = row.number else { continue };
                        if budget.shown.binary_search(&n).is_err()
                            || budget
                                .hidden
                                .get(Path::new(file_path))
                                .is_some_and(|v| v.binary_search(&n).is_ok())
                        {
                            continue;
                        }
                        super::cache::observe(&mut budget.page.cues, file_path, &row.text);
                    }
                }
                if let (Some(source), Some(hash)) = (visible_source, snapshot_hash) {
                    let mut printed = repeats::verified(&rows, &source.lines, &budget.shown);
                    if let Some(masked) = budget.hidden.get(Path::new(file_path)) {
                        printed.retain(|n| masked.binary_search(n).is_err());
                    }
                    if !printed.is_empty() {
                        budget
                            .page
                            .printed
                            .push((file_path.to_owned(), hash, printed));
                    }
                }
                if let Some(batch) = budget.batch.as_mut() {
                    batch.observe(file_path, &rows, &budget.shown);
                }
                for (a, b) in inline_ranges {
                    if (a..=b).all(|n| budget.shown.binary_search(&n).is_ok()) {
                        budget.page.ranges.push((file_path.to_owned(), (a, b)));
                    }
                }
                if collect.is_some() || pair.is_some() || dependencies {
                    budget
                        .declarations
                        .emitted
                        .entry(file_path.to_owned())
                        .or_default()
                        .extend(&budget.shown);
                }
                if budget.read_rows.contains_key(file_path) {
                    if let Some(src) = &source {
                        budget.record_read_rows(file_path, &rows, &src.lines);
                    } else if let Some(text) = text {
                        let lines =
                            original.get_or_insert_with(|| text.lines().collect::<Vec<_>>());
                        budget.record_read_rows(file_path, &rows, lines);
                    }
                }
                if from_disk.is_some()
                    && focused(result)
                    && budget.dropped.is_empty()
                    && hints
                        .first()
                        .is_some_and(|hint| hint["arguments"].get("exact_lines").is_none())
                {
                    if let Some(hint) = source
                        .as_ref()
                        .and_then(|src| sibling_write_hint(result, src, &budget.shown))
                    {
                        hints[0] = hint;
                    }
                }
            }
            if !budget.page.continuation.replay
                && mixed
                && result.context_role.is_none()
                && !displayed.is_empty()
            {
                budget.page.continuation.line(format_args!("Other matches"));
            }
            if let Some(role) = result.context_role {
                let link = budget.call_label(result);
                let owner = result
                    .parent_context
                    .as_ref()
                    .and_then(|parents| parents.last())
                    .filter(|p| p.node_type == "owner");
                if let Some(label) = &link {
                    if !budget.page.continuation.replay {
                        budget
                            .page
                            .continuation
                            .line(format_args!("{} · {label}", role_label(role, &result.file)));
                        print_owner(&mut budget.page.continuation, owner, xml);
                    }
                    if hints.is_empty() {
                        if let Some((start, end)) =
                            result.call_site.as_ref().and_then(|s| s.omitted_decision)
                        {
                            hints.extend(range_hint(
                                &result.file,
                                start,
                                end,
                                "Inspect the omitted branch in the called function",
                            ));
                        }
                    }
                } else if let (ContextRole::Support, Some((end, previous_owner))) =
                    (role, previous_support)
                {
                    if !budget.page.continuation.replay {
                        if let Some(start) = rows.first().and_then(|r| r.number) {
                            if start <= end {
                                // Rank order can return to an earlier part of this
                                // file. Start a new block, not a forward omission.
                                budget.page.continuation.line(format_args!(""));
                            } else if start > end.saturating_add(1) {
                                budget.page.continuation.line(format_args!("..."));
                            }
                        }
                        // File grouping can join methods from different types.
                        // A free or unattributed definition ends any prior scope.
                        if owner != previous_owner {
                            if owner.is_some() {
                                print_owner(&mut budget.page.continuation, owner, xml);
                            } else {
                                budget
                                    .page
                                    .continuation
                                    .line(format_args!("{}", role_label(role, &result.file)));
                            }
                        }
                    }
                } else if !budget.page.continuation.replay {
                    budget
                        .page
                        .continuation
                        .line(format_args!("{}", role_label(role, &result.file)));
                    print_owner(&mut budget.page.continuation, owner, xml);
                    if let Some(resolution) = result.owner_resolution.as_deref() {
                        use crate::models::OwnerResolution;
                        let message = match resolution {
                            OwnerResolution::Inherited { chain: path } => {
                                format!("Inherited via {}", path.join(" → "))
                            }
                            OwnerResolution::UnresolvedBase { owner, base } => {
                                format!("Unresolved base {base} for {owner} in search scope")
                            }
                        };
                        budget.page.continuation.line(format_args!(
                            "{}",
                            if xml { escape_xml(&message) } else { message }
                        ));
                    }
                }
                if let Some(hint) = deferred_hint(result, budget, hints) {
                    hints.clear();
                    hints.push(hint);
                }
                // The prepared snippet may omit edge rows (e.g. a trailing
                // blank). Join only genuinely consecutive numbered runs.
                previous_support = rows
                    .last()
                    .and_then(|r| r.number)
                    .filter(|_| role == ContextRole::Support && link.is_none())
                    .map(|end| (end, owner));
            }
            if let Some(sites) = budget.sites.get_mut(file_path) {
                for (line, visible) in sites {
                    *visible |= budget.shown.contains(line);
                }
            }
        }
        // Direct SDK clients clip the numbered text after rendering. Preserve
        // the best lexical ranges separately without changing stdout, the
        // saved page, or which results the session acknowledges.
        if !xml
            && !dry_run
            && from_disk.is_some()
            && section.len() > 1
            && section.iter().all(|hit| hit.context_role.is_none())
            && budget.dropped.is_empty()
            && !budget.page.continuation.replay
            && std::env::var_os("PROBE_SEARCH_RANKS").is_some_and(|v| v == "1")
        {
            let mut ranked: Vec<_> = section
                .iter()
                .filter_map(|hit| Some((hit.rank.filter(|r| *r != usize::MAX)?, hit.lines)))
                .collect();
            ranked.sort_by_key(|&(rank, _)| rank);
            let spans: Vec<_> = ranked.into_iter().take(2).map(|(_, lines)| lines).collect();
            if !spans.is_empty() {
                let ranks = serde_json::json!([file_path, spans]);
                if let Some(out) = &mut budget.page.continuation.buffer {
                    out.ranks.push(ranks);
                } else {
                    eprintln!("PROBE_SEARCH_RANKS {ranks}");
                }
            }
        }
        budget.page.continuation.block(file_path, &block);
        if result.node_type == usage::CALL_WINDOW && !budget.shown.is_empty() {
            budget
                .page
                .continuation
                .note_calls(file_path, &budget.shown);
        }
    }
    if let (Some(q), Some(seen), Some(text)) = (
        collect,
        budget.read_rows.get(file_path),
        cached.map(|s| s.as_str()).or(snapshot.as_deref()),
    ) {
        if !later.iter().any(|(path, _)| *path == file_path)
            && text.len() <= declarations::MAX_FILE
            && !budget.truncated
            && hints.is_empty()
        {
            let parsed = source.get_or_insert_with(|| budget.source(file_path, text));
            budget
                .declarations
                .collect(q, file_path, parsed, seen, budget.indented.get(file_path));
        }
    }
    if let (Some(q), Some(seen), Some(text)) = (
        query,
        budget.read_rows.get(file_path),
        cached.map(|s| s.as_str()).or(snapshot.as_deref()),
    ) {
        // A file may appear more than once (for instance, implementation
        // then supporting context). Score only after the last section.
        if !seen.is_empty()
            && !budget.truncated
            && hints.is_empty()
            && !later.iter().any(|(path, _)| *path == file_path)
        {
            let parsed = source.get_or_insert_with(|| budget.source(file_path, text));
            budget.menu.collect(q, file_path, parsed, seen);
            if let Some(proposal) = completion::propose(
                q,
                file_path,
                parsed,
                seen,
                budget.indented.get(file_path),
                &mut budget.fill_sources,
            ) {
                budget.fills.push(proposal);
            }
        }
    }
    if dependencies
        && !later.iter().any(|(path, _)| *path == file_path)
        && budget.dependency_sources.len() < 3
        && !budget.truncated
        && hints.is_empty()
    {
        if let Some(text) = cached.cloned().or_else(|| snapshot.map(Arc::new)) {
            budget.dependency_sources.push((file_path.to_owned(), text));
        }
    }
}

pub(super) fn choices_fit(choices: &[SearchResult], options: &super::SearchOptions<'_>) -> bool {
    member_choices_fit(
        choices,
        &OutlineBudget {
            max_bytes: options.max_bytes,
            max_tokens: options.max_tokens,
            ..Default::default()
        },
    )
}

fn member_choices_fit(choices: &[SearchResult], budget: &OutlineBudget) -> bool {
    let mut trial = OutlineBudget {
        bytes: budget.bytes,
        tokens: budget.tokens,
        max_bytes: budget.max_bytes,
        max_tokens: budget.max_tokens,
        implicit_limit: budget.implicit_limit,
        ..Default::default()
    };
    choices.iter().all(|hit| {
        prepared(hit)
            && selected_rows(hit)
                .iter()
                .all(|row| row.number.is_none() || trial.reserve(row))
    })
}

// Render unverified declarations only after all actual uses. Test the
// entire set against the same row accounting as the text and XML renderers.
// A rejected set costs no space and never enters the session receipt.
fn print_member_choices(
    choices: &[SearchResult],
    budget: &mut OutlineBudget,
    hints: &mut Vec<serde_json::Value>,
    xml: bool,
) -> usize {
    use colored::*;
    if choices.is_empty()
        || budget.truncated
        || budget.page.deferred_matches
        || !budget.dropped.is_empty()
    {
        return 0;
    }
    if !member_choices_fit(choices, budget) {
        return 0;
    }
    if hints.is_empty() {
        hints.extend(follow_ups(&choices.iter().collect::<Vec<_>>()));
    }
    for hit in choices {
        if !budget.page.continuation.replay {
            if xml {
                budget.page.continuation.line(format_args!(
                    "\n<file path=\"{}\">\n",
                    escape_xml(&hit.file)
                ));
            } else {
                budget.page.continuation.line(format_args!(
                    "\n{}\n{} {}\n",
                    "---".dimmed(),
                    "File:".dimmed(),
                    hit.file.bold()
                ));
            }
        }
        print_file_sections(
            &[hit],
            &[],
            &hit.file,
            &HashMap::new(),
            None,
            xml,
            false,
            budget,
            &overflow::Paging::default(),
            hints,
        );
        if xml {
            budget.page.continuation.line(format_args!("</file>"));
        }
    }
    choices.len()
}

mod direct;

#[allow(clippy::too_many_arguments)]
fn format_and_print_outline_results(
    results: &[&SearchResult],
    dry_run: bool,
    file_cache: &HashMap<PathBuf, Arc<String>>,
    plan: Option<&QueryPlan>,
    limits: Option<&SearchLimits>,
    mut paging: overflow::Paging,
    resumable: bool,
    skipped: &[SearchResult],
) -> RenderedOutline {
    use colored::*;
    let qualified = paging.qualified_literal.clone();
    let exact = exact_name(plan).or(qualified.as_deref());
    let mut budget = OutlineBudget::for_page(results, limits, plan);
    budget.page.continuation = std::mem::take(&mut paging.continuation);
    budget.batch = paging.batch.take();
    budget.hidden = std::mem::take(&mut paging.hidden);
    budget.register_sites(results);
    budget.missing = std::mem::take(&mut paging.direct_names);
    let mut hints = follow_ups(results);
    let mut groups = outline_groups(results);
    if paging.site_outline && budget.implicit_limit {
        paging.site_outline = literal::overflows(&groups, file_cache, exact);
    }
    if !dry_run
        && plan.is_some_and(|p| p.exact)
        && !paging.resuming()
        && !paging.files_only
        && !paging.limited_results
        && budget.max_bytes.is_none()
        && (budget.max_tokens.is_some_and(|n| n >= 2000)
            || budget.implicit_limit && budget.page.continuation.buffer.is_some())
        && skipped.is_empty()
        && groups.len() <= 64
        && budget
            .page
            .continuation
            .buffer
            .as_ref()
            .is_none_or(|out| out.allow_uses)
        && results.iter().all(|r| r.context_role.is_none())
    {
        budget.compact_sites = paging.site_outline;
        budget.initializer_query = exact
            .filter(|q| q.len() <= 128 && q.contains('('))
            .map(str::to_owned);
    }
    let direct = direct_files(&mut groups, &paging, &budget, file_cache);
    // After a partial alternative, the remaining fragment can score
    // below every fresh file. Finish it before paging through more files.
    if direct == groups.len()
        && budget.page.continuation.buffer.is_some()
        && paging.continuing_alternatives
        && !paging.printed.is_empty()
    {
        groups.sort_by_key(|(path, _)| !paging.printed.contains_key(*path));
    }
    let mut deferred = 0;
    for (index, (path, hits)) in groups.iter().enumerate() {
        if budget.truncated {
            break;
        }
        if budget
            .page
            .continuation
            .buffer
            .as_mut()
            .is_some_and(|out| out.defer())
            || budget.enough_files(index, groups.len(), direct, paging.by_file)
        {
            deferred = groups.len() - index;
            break;
        }
        if dry_run && !paging.files_only {
            for hit in hits {
                budget.page.continuation.line(format_args!(
                    "File: {path}, Lines: {}-{}",
                    hit.lines.0, hit.lines.1
                ));
            }
            continue;
        }
        if !budget.page.continuation.replay {
            if index > 0 {
                budget.page.continuation.line(format_args!(""));
            }
            budget
                .page
                .continuation
                .line(format_args!("{}", "---".dimmed()));
            let direct = hits
                .first()
                .is_some_and(|h| h.node_type == super::related::direct_callers::DIRECT_CALL);
            let label = if direct
                || budget
                    .page
                    .continuation
                    .buffer
                    .as_ref()
                    .is_some_and(|out| out.relative)
            {
                std::env::current_dir()
                    .ok()
                    .and_then(|p| Path::new(path).strip_prefix(p).ok())
                    .and_then(Path::to_str)
            } else {
                None
            };
            budget.page.continuation.line(format_args!(
                "{} {}",
                "File:".dimmed(),
                label
                    .map_or_else(
                        || (*path).to_owned(),
                        |label| {
                            if !direct && !label.contains(std::path::MAIN_SEPARATOR) {
                                format!(".{}{label}", std::path::MAIN_SEPARATOR)
                            } else {
                                label.to_string()
                            }
                        }
                    )
                    .bold()
            ));
            budget.page.continuation.line(format_args!(""));
        }
        print_file_sections(
            hits,
            &groups[index + 1..],
            path,
            file_cache,
            exact,
            false,
            dry_run,
            &mut budget,
            &paging,
            &mut hints,
        );
        if !budget.page.continuation.replay {
            if let Some(lines) = paging.direct_lines.get(*path) {
                budget.page.continuation.line(format_args!("{lines}"));
            }
        }
    }
    let mut extra = 0;
    let cut = budget
        .page
        .continuation
        .buffer
        .as_ref()
        .is_some_and(|out| out.cut);
    if !dry_run && !cut {
        if hints.is_empty() && !budget.truncated && deferred == 0 {
            hints.extend(paired_hint(results));
        }
        if hints.is_empty() && deferred == 0 {
            completion::finish(&mut budget, false, paging.declarations.as_ref());
            if let Some(pair) = paging
                .dependencies
                .as_ref()
                .filter(|_| paging.unresolved.is_empty())
            {
                let before = budget.page.ranges.len();
                completion::dependencies(&mut budget, pair, results);
                budget.acknowledge_completed(results, before);
            }
        }
        extra = print_member_choices(&paging.member_choices, &mut budget, &mut hints, false);
        if extra == 0
            && (deferred == 0 || paging.continuing_alternatives && !paging.printed.is_empty())
            && hints.is_empty()
        {
            extra = direct::append(&mut budget, results, skipped, &paging, false, limits);
        }
        budget.page.has_follow_up = !hints.is_empty();
        if budget.page.continuation.replay {
            return budget.page;
        }
        let mut batch = budget.batch.take();
        if !paging.unresolved.is_empty() {
            budget.page.continuation.line(format_args!(
                "Unresolved: {}. Search separately or narrow the path.",
                paging.unresolved.join(", ")
            ));
        }
        for line in read_options(results, false, &hints, &budget, batch.as_mut()) {
            budget.page.continuation.line(format_args!("{line}"));
        }
        budget.batch = batch;
        for hint in hints {
            budget
                .page
                .continuation
                .line(format_args!("Follow-up: {hint}"));
        }
    }
    if let Some(output) = &mut budget.page.continuation.buffer {
        output.summary = output.text.len();
    }
    // Print summary at the end
    budget.page.continuation.line(format_args!(""));
    budget.page.continuation.line(format_args!(
        "Found {} search results",
        results.len() + extra
    ));

    // Repeated source consumed its original position in the selection
    // budget but was not delivered a second time.
    let total_bytes = budget.bytes.saturating_sub(budget.repeats.bytes);
    let total_tokens = budget.tokens.saturating_sub(budget.repeats.tokens);

    budget
        .page
        .continuation
        .line(format_args!("Total bytes returned: {total_bytes}"));
    budget
        .page
        .continuation
        .line(format_args!("Total tokens returned: {total_tokens}"));
    if cut {
        return budget.page;
    }
    if let Some(action) = budget
        .batch
        .and_then(|r| r.render(file_cache, &budget.hidden))
    {
        budget
            .page
            .continuation
            .line(format_args!("Optional batch: {action}"));
    }
    if budget.truncated {
        budget.page.continuation.line(format_args!(
            "\nLimits applied:\n  Default outline ceiling: {DEFAULT_OUTLINE_TOKENS} source tokens"
        ));
        let action;
        let next = if let Some(token) = budget.page.continuation() {
            action =
                format!("Increase --max-tokens for more matches or repeat with --session {token}");
            action.as_str()
        } else if resumable {
            "Use the same query and --session for more matches or increase --max-tokens."
        } else {
            "Increase --max-tokens or restart with --session new to page through matches."
        };
        budget.page.continuation.line(format_args!("Outline truncated. Read gaps with `probe extract --bounded-lines file:start-end`. {next}"));
    }
    if paging.compact_first && !budget.dropped.is_empty() && !budget.page.deferred_matches {
        if resumable {
            budget.page.continuation.line(format_args!(
                "Outline clipped. Repeat the same query and --session for more matches."
            ));
        } else {
            budget.page.continuation.line(format_args!(
                "Outline clipped. Increase --max-tokens for more matches."
            ));
        }
    }
    if budget.page.deferred_matches {
        if paging.compact_first {
            let next = if resumable {
                "Repeat the query with the same --session and a larger --max-tokens for other matches."
            } else {
                "Increase --max-tokens for other matches."
            };
            budget
                .page
                .continuation
                .line(format_args!("Focused on exact names. {next}"));
        } else if deferred == 0 && !budget.truncated {
            budget.page.continuation.line(format_args!("Focused on exact names. Repeat the same query and --session to check for other matches."));
        } else {
            budget.page.continuation.line(format_args!(
                "Focused on exact names. Some matches within these files were deferred."
            ));
        }
    }
    if deferred > 0 {
        let next = if let Some(token) = budget.page.continuation() {
            if paging.alternatives.is_empty() {
                format!("Increase --max-tokens for a larger first page or repeat with --session {token}")
            } else {
                format!("Repeat with --session {token} for other matching files.")
            }
        } else if resumable {
            "Repeat the same query and --session to continue.".to_owned()
        } else if !paging.alternatives.is_empty() {
            "Start a --session to page through the remaining files.".to_owned()
        } else {
            "Rerun with --max-tokens for a larger page or start a --session to page through matches.".to_owned()
        };
        budget.page.continuation.line(format_args!(
            "Outline paused with {deferred} more matching files. {next}"
        ));
    }
    budget.page
}

/// Format and print search results in outline XML format
/// This reuses the outline format logic but outputs in XML structure
#[allow(clippy::too_many_arguments)]
fn format_and_print_outline_xml_results(
    results: &[&SearchResult],
    dry_run: bool,
    file_cache: &HashMap<PathBuf, Arc<String>>,
    plan: Option<&QueryPlan>,
    skipped_files: Option<&[SearchResult]>,
    limits: Option<&probe_code::models::SearchLimits>,
    session: Option<&str>,
    mut paging: overflow::Paging,
) -> RenderedOutline {
    // Track content for accounting
    let qualified = paging.qualified_literal.clone();
    let exact = exact_name(plan).or(qualified.as_deref());
    let mut budget = OutlineBudget::for_page(results, limits, plan);

    budget.batch = paging.batch.take();
    budget.hidden = std::mem::take(&mut paging.hidden);
    budget.missing = std::mem::take(&mut paging.direct_names);
    let mut hints = follow_ups(results);
    println!("<matches>");
    // Keep the existing XML document, metadata and skipped inventory intact.
    if let Some(preview) = paging.omitted_preview.take() {
        budget.bytes = preview.len();
        budget.tokens = count_tokens(&preview);
        println!("{preview}");
    }

    let mut groups = outline_groups(results);
    let direct = direct_files(&mut groups, &paging, &budget, file_cache);
    let mut deferred = 0;
    for (index, (path, hits)) in groups.iter().enumerate() {
        if budget.truncated {
            break;
        }
        if budget.enough_files(index, groups.len(), direct, paging.by_file) {
            deferred = groups.len() - index;
            break;
        }
        println!();
        println!("<file path=\"{}\">", escape_xml(path));
        println!();
        print_file_sections(
            hits,
            &groups[index + 1..],
            path,
            file_cache,
            exact,
            true,
            dry_run,
            &mut budget,
            &paging,
            &mut hints,
        );
        println!("</file>");
    }
    if !dry_run {
        if hints.is_empty() && !budget.truncated && deferred == 0 {
            hints.extend(paired_hint(results));
        }
        if hints.is_empty() && deferred == 0 {
            completion::finish(&mut budget, true, paging.declarations.as_ref());
        }
        let extra = print_member_choices(&paging.member_choices, &mut budget, &mut hints, true);
        if extra == 0
            && (deferred == 0 || paging.continuing_alternatives && !paging.printed.is_empty())
            && hints.is_empty()
        {
            direct::append(
                &mut budget,
                results,
                skipped_files.unwrap_or_default(),
                &paging,
                true,
                limits,
            );
        }
        budget.page.has_follow_up = !hints.is_empty();
        xml_metadata(session, &hints);
        let mut batch = budget.batch.take();
        for name in &paging.unresolved {
            println!("<unresolved>{}</unresolved>", escape_xml(name));
        }
        for line in read_options(results, true, &hints, &budget, batch.as_mut()) {
            println!("{line}");
        }
        budget.batch = batch;
    } else {
        xml_metadata(session, &[]);
    }

    if let Some(action) = budget
        .batch
        .and_then(|r| r.render(file_cache, &budget.hidden))
    {
        println!("<optional_batch>{}</optional_batch>", escape_xml(&action));
    }
    // Print summary (similar to outline format)
    if !dry_run {
        let (total_bytes, total_tokens) = (budget.bytes, budget.tokens);

        eprintln!("Total bytes returned: {total_bytes}");
        eprintln!("Total tokens returned: {total_tokens}");
    }

    // Add limits if provided
    let truncated = budget.truncated
        || paging.more_quoted
        || paging
            .quoted_tail
            .as_deref()
            .is_some_and(|tail| budget.page.incomplete(tail))
        || budget.page.deferred_matches
        || (paging.compact_first && !budget.dropped.is_empty())
        || deferred > 0;
    if truncated || limits.is_some() {
        print!("<limits>");
    }
    if truncated {
        if budget.truncated {
            print!("<max_tokens>{DEFAULT_OUTLINE_TOKENS}</max_tokens>");
        }
        if budget.page.deferred_matches {
            print!("<focused>true</focused>");
        }
        if deferred > 0 {
            print!("<remaining_files>{deferred}</remaining_files>");
        }
        print!("<truncated>true</truncated>");
    }
    if let Some(limits_data) = limits {
        println!();
        if let Some(max_results) = limits_data.max_results {
            println!("  <max_results>{max_results}</max_results>");
        }
        if let Some(max_bytes) = limits_data.max_bytes {
            println!("  <max_bytes>{max_bytes}</max_bytes>");
        }
        if let Some(max_tokens) = limits_data.max_tokens {
            println!("  <max_tokens>{max_tokens}</max_tokens>");
        }
        println!("  <total_bytes>{}</total_bytes>", budget.bytes);
        println!("  <total_tokens>{}</total_tokens>", budget.tokens);
    }
    if truncated || limits.is_some() {
        println!("</limits>");
    }

    // Add skipped files if provided
    if let Some(skipped) = skipped_files {
        if skipped.len() > budget.page.completed_skips.len() {
            use std::collections::HashMap;
            use std::collections::HashSet;

            let mut file_matches: HashMap<String, (HashSet<String>, usize)> = HashMap::new();

            for (index, result) in skipped.iter().enumerate() {
                if budget.page.completed_skips.contains(&index) {
                    continue;
                }
                let entry = file_matches
                    .entry(result.file.clone())
                    .or_insert((HashSet::new(), 0));

                if let Some(keywords) = &result.matched_keywords {
                    for keyword in keywords {
                        entry.0.insert(keyword.clone());
                    }
                }
                entry.1 += 1;
            }

            let mut list: Vec<(String, usize, usize)> = file_matches
                .into_iter()
                .map(|(file, (unique, total))| (file, unique.len(), total))
                .collect();

            list.sort_by(|a, b| b.1.cmp(&a.1).then(b.2.cmp(&a.2)).then(a.0.cmp(&b.0)));

            println!("<skipped_files count=\"{}\">", list.len());
            for (file, unique_matches, total_matches) in list {
                println!("  <file>");
                println!("    <path>{}</path>", escape_xml(&file));
                println!("    <uniq>{unique_matches}</uniq>");
                println!("    <all>{total_matches}</all>");
                println!("  </file>");
            }
            println!("</skipped_files>");
        }
    }

    println!("</matches>");
    budget.page
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prior_runs(runs: &[(usize, usize)]) -> super::super::cache::Spans {
        serde_json::from_value(serde_json::json!(runs)).unwrap()
    }

    #[test]
    fn repeated_context_keeps_headers_matches_and_neighbors_of_new_code() {
        use OutlineLineType::*;
        let old = "prior();\n".repeat(4);
        let text = format!(
            "{old}function send(\n  value,\n) {{\n{old}if (value) {{\n{old}\
             before();\nfresh();\nafter();\n{old}matched();\n{old}}}\n}}\n"
        );
        let src = OutlineSource::new("send.js", &text);
        // Overlapping hits can classify even the first signature row as context.
        let rows: Vec<_> = src
            .lines
            .iter()
            .enumerate()
            .map(|(i, &line)| OutlineRow {
                number: Some(i + 1),
                text: line.into(),
                kind: match line {
                    "matched();" => MatchedLine,
                    "}" => ClosingBrace,
                    _ => NestedContext,
                },
            })
            .collect();
        let fresh = rows.iter().position(|r| r.text == "fresh();").unwrap() + 1;
        let prior = prior_runs(&[(1, fresh - 1), (fresh + 1, rows.len())]);
        let mask = repeats::mask(&rows, &src, &prior, &[]);
        assert_eq!(mask.len(), rows.len());
        for (row, hidden) in rows.iter().zip(mask) {
            assert_eq!(hidden, row.text == "prior();", "line {:?}", row.number);
        }
    }

    #[test]
    fn repeated_context_coalesces_gaps_without_changing_clipping() {
        use OutlineLineType::*;
        let text = format!("start();\n{}end();\n", "old();\n".repeat(9));
        let src = OutlineSource::new("run.js", &text);
        // Line 6 was compacted away. Only the two four-line runs are repeats.
        let lines = (1..=11).filter(|&n| n != 6).map(|n| {
            (
                n,
                if n == 1 || n == 11 {
                    MatchedLine
                } else {
                    NestedContext
                },
            )
        });
        let rows = outline_rows(lines, &src.lines, "run.js", &HashMap::new(), 0, false);
        let mask = repeats::mask(&rows, &src, &prior_runs(&[(1, 5), (7, 11)]), &[]);
        let mut budget = OutlineBudget::default();
        budget.repeats.mask = mask.clone();
        let block = budget.render(&rows, false, false, false);
        assert_eq!(block.matches(repeats::MARKER).count(), 1);
        assert!(!block.lines().any(|s| s == "..."));
        assert!(!block.contains("old();"));
        assert_eq!(budget.repeats.hidden, [2, 3, 4, 5, 7, 8, 9, 10]);
        assert_eq!(budget.bytes - budget.repeats.bytes, "start();end();".len());
        assert_eq!(
            budget.tokens - budget.repeats.tokens,
            count_tokens("start();") + count_tokens("end();")
        );

        // Both matches and one old row fit. Clipping takes precedence over folding.
        let limited = || OutlineBudget {
            max_bytes: Some("start();old();end();".len()),
            ..Default::default()
        };
        let mut normal = limited();
        let mut clipped = limited();
        clipped.repeats.mask = mask;
        let block = clipped.render(&rows, false, false, false);
        assert_eq!(block, normal.render(&rows, false, false, false));
        assert!(block.contains("old();") && block.contains("outline budget"));
        assert_eq!(clipped.shown, [1, 2, 11]);
        assert_eq!(clipped.dropped, normal.dropped);
        assert!(clipped.repeats.hidden.is_empty());
        assert_eq!((clipped.repeats.bytes, clipped.repeats.tokens), (0, 0));
    }

    #[test]
    fn trailing_option_requires_an_unseen_field_or_named_argument() {
        use OutlineLineType::*;
        for (path, text, restore) in [
            (
                "config.js",
                "const cfg = {\n  flags: {\n  },\n  strict: true,\n};",
                true,
            ),
            (
                "request.py",
                "send(\n  payload(\n  ),\n  timeout=30,\n)",
                true,
            ),
            (
                "write.js",
                "function write() {\n  if (ok) {\n  }\n  x = 1;\n}",
                false,
            ),
            (
                "call.js",
                "function run() {\n  if (ok) {\n  }\n  send({id: 1});\n}",
                false,
            ),
        ] {
            let src = OutlineSource::new(path, text);
            let lines = [(3, ClosingBrace), (5, ClosingBrace)].into_iter();
            let rows = outline_rows(lines, &src.lines, path, &HashMap::new(), 0, false);
            let restored = trailing_option(&rows, &src, None);
            assert_eq!(restored.is_some(), restore, "{text}");
            if let Some(next) = restored {
                assert_eq!(next[1].number, Some(4));
                assert_eq!(next[1].text, src.lines[3]);
                assert_eq!(next[1].kind, NestedContext);
                assert!(trailing_option(&rows, &src, Some(&prior_runs(&[(4, 4)]))).is_none());
            }
        }
    }

    #[test]
    fn rendered_helper_updates_only_its_own_rows_of_an_enclosing_preview() {
        let mut budget = OutlineBudget::default();
        let path = "a.js";
        budget.page.coverage.push(super::super::cache::Coverage {
            file: path.into(),
            span: (1, 20),
            shown: vec![1, 4, 19],
            supporting: false,
            linked: false,
        });
        budget.page.ranges.push((path.into(), (6, 7)));
        budget.blank.insert(path.into(), HashSet::from([5]));
        budget
            .read_rows
            .insert(path.into(), HashSet::from([4, 6, 9, 12]));
        budget.acknowledge_helper(path, (4, 7), 0);
        assert_eq!(budget.page.ranges.len(), 1);
        budget.read_rows.get_mut(path).unwrap().insert(7);
        budget.acknowledge_helper(path, (4, 7), 1);
        assert_eq!(budget.page.ranges.len(), 1);
        budget.acknowledge_helper(path, (4, 7), 0);
        assert_eq!(budget.page.ranges.last().unwrap().1, (4, 7));
        assert_eq!(budget.page.coverage[0].shown, [1, 4, 6, 7, 19]);
    }

    #[test]
    fn only_cache_completed_previews_after_rendering_their_missing_rows() {
        let r = SearchResult {
            file: "a.py".into(),
            lines: (1, 4),
            context_role: Some(ContextRole::Related),
            code: "... 2 lines omitted ...".into(),
            ..Default::default()
        };
        let mut b = OutlineBudget::default();
        b.page.ranges.push(("a.py".into(), (3, 3)));
        b.read_rows.insert("a.py".into(), HashSet::from([1, 3]));
        b.blank.insert("a.py".into(), HashSet::from([2]));
        b.acknowledge_completed(&[&r], 0);
        assert_eq!(b.page.ranges.len(), 1);
        b.read_rows.get_mut("a.py").unwrap().insert(4);
        b.acknowledge_completed(&[&r], 1);
        assert_eq!(b.page.ranges.len(), 1);
        b.acknowledge_completed(&[&r], 0);
        assert_eq!(b.page.ranges.last().unwrap().1, (1, 4));
    }

    #[test]
    fn an_annotated_or_clipped_row_still_needs_an_exact_read() {
        let mut budget = OutlineBudget::default();
        budget.read_rows.insert("a.rs".into(), HashSet::new());
        budget.shown = vec![1, 3];
        let source = ["fn f() {", "    25", "}"];
        let rows = ["fn f() {", "    25", "} // f"]
            .iter()
            .enumerate()
            .map(|(i, s)| OutlineRow {
                number: Some(i + 1),
                text: s.to_string(),
                kind: OutlineLineType::MatchedLine,
            })
            .collect::<Vec<_>>();
        budget.record_read_rows("a.rs", &rows, &source);
        assert_eq!(budget.read_rows["a.rs"], HashSet::from([1]));
    }

    #[test]
    fn a_compacted_separator_alone_does_not_need_extraction() {
        let mut budget = OutlineBudget::default();
        let path = "demo.go";
        budget.read_rows.insert(path.into(), HashSet::new());
        budget.shown = vec![1, 4];
        let src = ["start()", "work()", "    ", "finish()"];
        let rows = [1, 4].map(|n| OutlineRow {
            number: Some(n),
            text: src[n - 1].into(),
            kind: OutlineLineType::MatchedLine,
        });
        budget.record_read_rows(path, &rows, &src);
        assert_eq!(
            budget.partial_ranges(path, (1, 4), &budget.read_rows[path], 1),
            [(2, 2)]
        );
        budget.read_rows.get_mut(path).unwrap().insert(2);
        assert!(budget
            .partial_ranges(path, (1, 4), &budget.read_rows[path], 1)
            .is_empty());
    }

    #[test]
    fn read_ranges_ignore_visible_separators_but_preserve_hidden_code() {
        let mut budget = OutlineBudget::default();
        let file = "src/sample.rs";
        budget.read_rows.insert(file.into(), HashSet::new());
        // Numbered 3 was clipped. Line 8 is an annotated closing brace.
        budget.shown = vec![1, 2, 4, 5, 6, 7, 8];
        let source = [
            "    fn next() {",
            "",
            "    hidden();",
            "    a();",
            "    b();",
            "    c();",
            "    d();",
            "    }",
        ];
        let rows = source
            .iter()
            .enumerate()
            .map(|(i, text)| OutlineRow {
                number: Some(i + 1),
                text: match i {
                    0 => "fn next() {",
                    7 => "} // next",
                    _ => text,
                }
                .to_string(),
                kind: OutlineLineType::MatchedLine,
            })
            .collect::<Vec<_>>();
        budget.record_read_rows(file, &rows, &source);
        let exact = &budget.read_rows[file];
        assert_eq!(*exact, HashSet::from([4, 5, 6, 7]));
        assert_eq!(
            budget.partial_ranges(file, (1, 8), exact, 2),
            [(3, 3), (8, 8)]
        );
        assert_eq!(budget.partial_ranges(file, (1, 8), exact, 1), [(3, 8)]);
        assert!(budget.partial_ranges(file, (1, 2), exact, 2).is_empty());
        assert_eq!(
            budget.partial_ranges("other.rs", (1, 2), exact, 2),
            [(1, 2)]
        );
    }

    #[test]
    fn partial_reads_preserve_every_unseen_row_and_bound_the_batch() {
        let mut seen: HashSet<_> = (1..=40).collect();
        assert!(remaining_reads((8, 36), |n| seen.contains(n), 4).is_empty());
        assert!(remaining_reads((1, 121), |n| seen.contains(n), 4).is_empty());
        assert_eq!(remaining_reads((1, 120), |_| false, 4), [(1, 120)]);
        seen.remove(&8);
        assert_eq!(remaining_reads((8, 36), |n| seen.contains(n), 1), [(8, 8)]);
        for n in [14, 15, 18, 23, 24, 36] {
            seen.remove(&n);
        }
        assert_eq!(remaining_reads((8, 36), |n| seen.contains(n), 1), [(8, 36)]);
        assert_eq!(
            remaining_reads((8, 36), |n| seen.contains(n), 2),
            [(8, 24), (36, 36)]
        );
        assert_eq!(
            remaining_reads((8, 36), |n| seen.contains(n), 4),
            [(8, 8), (14, 18), (23, 24), (36, 36)]
        );
    }

    #[test]
    fn a_linked_result_keeps_the_implicit_lexical_ceiling() {
        let lexical = SearchResult::default();
        let extra = SearchResult {
            context_role: Some(ContextRole::Related),
            ..Default::default()
        };
        let primary = SearchResult {
            context_role: Some(ContextRole::Primary),
            ..Default::default()
        };
        assert!(OutlineBudget::for_page(&[&lexical, &extra], None, None).implicit_limit);
        assert!(OutlineBudget::for_page(&[&primary, &lexical], None, None).implicit_limit);
        assert!(!OutlineBudget::for_page(&[&primary, &extra], None, None).implicit_limit);
    }

    #[test]
    fn alternate_hint_needs_corroboration_and_picks_the_stronger_match() {
        let dir = tempfile::tempdir().unwrap();
        let competing = |file: &str, lines| SearchResult {
            file: source_file(dir.path(), file, &"fn example() {}\n".repeat(45)),
            lines: (10, 45),
            context_role: Some(ContextRole::Alternative),
            matched_lines: Some(lines),
            ..Default::default()
        };
        let incidental = competing("a.rs", vec![4]);
        let strong = competing("b.rs", vec![4, 5, 7]);
        assert!(follow_ups(&[&incidental]).is_empty());
        let short = SearchResult {
            lines: (10, 20),
            ..competing("c.rs", vec![3])
        };
        let short_hints = follow_ups(&[&short]);
        assert_eq!(
            short_hints[0]["arguments"]["targets"],
            format!("{}:10-20", short.file)
        );
        let hints = follow_ups(&[&incidental, &strong, &short]);
        assert_eq!(hints.len(), 1);
        assert_eq!(
            hints[0]["arguments"]["targets"],
            format!("{}:12-27", strong.file)
        );
        assert_eq!(hints[0]["arguments"]["exact_lines"], true);
    }

    #[test]
    fn full_pagination_key_does_not_claim_hidden_source() {
        let hit = SearchResult {
            file: "x.rs".into(),
            lines: (10, 80),
            context_role: Some(ContextRole::Focused),
            ..Default::default()
        };
        let mut page = RenderedOutline::default();
        page.record(&[&hit], &[10, 31, 32, 80], &[], None);
        assert_eq!(page.ranges, [("x.rs".into(), (10, 80))]);
        assert_eq!(page.coverage[0].shown, vec![10, 31, 32, 80]);
        let mut clipped = RenderedOutline::default();
        clipped.record(&[&hit], &[10, 31], &[32], None);
        assert!(clipped.coverage.is_empty());
        assert_eq!(clipped.ranges.len(), 2);
    }

    #[test]
    fn hints_require_code_and_use_words_from_the_source() {
        let mut result = hit("sample.py", "def handle():\n    \"\"\"\n    Upgrade requests are special.\n    \"\"\"\n    return 0",1);
        let dir = tempfile::tempdir().unwrap();
        result.file = source_file(dir.path(), "sample.py", &result.code);
        result.context_role = Some(ContextRole::Focused);
        result.matched_keywords = Some(vec!["upgrad".into(), "request".into()]);
        assert!(omitted_range(&result, [1, 5].into_iter()).is_none());
        result.code =
            "def handle():\n    if request.Upgrade:\n        return 1\n    run()\n    return 0"
                .into();
        std::fs::write(&result.file, &result.code).unwrap();
        let hint = omitted_range(&result, [1, 5].into_iter()).unwrap();
        assert!(hint["reason"].as_str().unwrap().contains("Upgrade"));
        assert_eq!(hint["arguments"]["targets"], format!("{}:2-4", result.file));
    }

    #[test]
    fn prepared_gap_uses_matching_branch_instead_of_largest_gap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.py");
        let body = format!(
            "def run():\n{}    value = 0\n{}    if limit: return value\n{}    return None",
            "    unrelated()\n".repeat(50),
            "    step()\n".repeat(4),
            "    step()\n".repeat(5)
        );
        std::fs::write(&path, body).unwrap();
        let mut hit = SearchResult {
            file: path.to_string_lossy().into_owned(),
            lines: (1,63),
            code: "def run():\n... 50 lines omitted ...\n    value = 0\n... 10 lines omitted ...\n    return None".into(),
            context_role: Some(ContextRole::Focused),
            matched_keywords: Some(vec!["limit".into()]),
            ..Default::default()
        };
        let follow = follow_ups(&[&hit]);
        assert_eq!(follow.len(), 1);
        assert!(follow[0]["arguments"]["targets"]
            .as_str()
            .unwrap()
            .ends_with(":55-62"));
        assert_eq!(follow[0]["arguments"]["exact_lines"], true);
        // A repeated operation cannot displace a specific alternative
        // carrying terms absent from the selected implementation.
        hit.matched_keywords = Some(vec!["return".into(), "value".into()]);
        let alternate = SearchResult {
            file: source_file(dir.path(), "other.py", &"pass\n".repeat(12)),
            lines: (1, 12),
            context_role: Some(ContextRole::Alternative),
            matched_lines: Some(vec![2]),
            ..Default::default()
        };
        assert_eq!(
            follow_ups(&[&hit, &alternate])[0]["arguments"]["targets"],
            format!("{}:1-12", alternate.file)
        );
        hit.matched_keywords = Some(vec!["retry".into()]);
        assert!(follow_ups(&[&hit]).is_empty());
    }

    #[test]
    fn outline_labels_do_not_split_unicode_characters() {
        assert_eq!(
            extract_default_context(&"ü".repeat(31)),
            format!("{}...", "ü".repeat(30))
        );
        assert_eq!(
            extract_if_condition("if 測試測試測試測試測試測試測試測試 {"),
            "if 測試測試測試測試測試測試測試測..."
        );
    }

    fn source_file(dir: &Path, file: &str, source: &str) -> String {
        let path = dir.join(file);
        std::fs::write(&path, source).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn hit(file: &str, code: &str, line: usize) -> SearchResult {
        SearchResult {
            file: file.into(),
            lines: (1, code.lines().count()),
            code: code.into(),
            matched_lines: Some(vec![line - 1]),
            ..SearchResult::default()
        }
    }

    #[test]
    fn dense_outlines_recover_standalone_writes_to_tested_state() {
        for (file, body, row) in [
            ("limit.go", "func emit(done bool) {\n if !done {\n  done = true\n  send()\n }\n}", 3),
            ("limit.py", "def loop(n):\n    while n > 0:\n        n -= 1\n        send()", 3),
            ("limit.rs", "fn consume(mut n: i32) {\n if n == 0 { return; }\n n -= 1;\n send(n);\n}", 3),
            ("limit.js", "function run(queue) {\n if (queue.length > 1) return;\n\n queue.push(job);\n\n send();\n}", 4),
            ("limit.ts", "function run(n: number) {\n if (!n) return;\n (async () => {\n  await work();\n  n--;\n  send();\n })();\n}", 5),
        ] {
            let source = OutlineSource::new(file, body);
            let mut r = hit(file, body, 2);
            r.context_role = Some(ContextRole::Focused);
            r.matched_keywords = Some(vec!["work".into(), "limit".into()]);
            let rows: Vec<_> = (1..=r.lines.1).filter(|&n| n != row && !source.lines[n - 1].is_empty())
                .map(|n| (n, OutlineLineType::MatchedLine)).collect();
            let rows = inline_guard_writes(&r, &source, &rows).unwrap();
            assert!(rows.contains(&(row, OutlineLineType::NestedContext)), "{file}");
        }
    }

    #[test]
    fn expansion_reserves_the_remaining_suffix_and_charges_prior_output() {
        let write = hit("a.js", "x++;", 1);
        let b = hit("b.js", "run();", 1);
        let c = hit("c.js", "stop();", 1);
        let mut cache = HashMap::new();
        for file in [&b, &c] {
            cache.insert(PathBuf::from(&file.file), Arc::new(file.code.clone()));
        }
        let files = [("b.js", vec![&b]), ("c.js", vec![&c])];
        let mut budget = OutlineBudget {
            max_bytes: Some(write.code.len() + b.code.len() + c.code.len()),
            ..Default::default()
        };
        let rows = selected_rows(&write);
        assert!(invocation::fits(&rows, &mut budget, &files, &cache, false));
        assert_eq!(budget.suffix_costs.len(), 3);
        budget.bytes = b.code.len();
        assert!(invocation::fits(
            &rows,
            &mut budget,
            &files[1..],
            &cache,
            false
        ));
        budget.bytes += 1;
        assert!(!invocation::fits(
            &rows,
            &mut budget,
            &files[1..],
            &cache,
            false
        ));
        assert!(invocation::fits(&rows, &mut budget, &[], &cache, false));
    }

    #[test]
    fn optional_write_never_consumes_a_later_result_budget() {
        let write = hit("a.js", "n--;", 1);
        let mut other = hit("b.js", "return n;", 1);
        other.context_role = Some(ContextRole::Support);
        for mut budget in [
            OutlineBudget {
                max_bytes: Some(other.code.len()),
                ..Default::default()
            },
            OutlineBudget {
                max_tokens: Some(count_tokens(&other.code)),
                ..Default::default()
            },
        ] {
            assert!(budget.can_expand_focus(|| selected_rows(&write), std::iter::empty()));
            assert!(!budget.can_expand_focus(|| selected_rows(&write), [&other].into_iter()));
            assert!(budget
                .render(&selected_rows(&other), false, false, true)
                .contains("return n;"));
        }
    }

    #[test]
    fn hidden_or_unrelated_tests_do_not_justify_writes() {
        for body in [
            "function run(n) {\n if (!n) return;\n submit(() => {\n  n--;\n  send();\n });\n}",
            "function run(n) {\n if (!n) return;\n let x = 0;\n x++;\n send();\n}",
            "function run(n) {\n if (!cfg.n) return;\n work();\n n--;\n send();\n}",
            "function run(n) {\n if (!n) return;\n work();\n log(n);\n send();\n}",
            "function run(n) {\n if (!n) return;\n work();\n n--; audit();\n send();\n}",
            "function run(n) {\n if (!n) return;\n { let n = 1;\n  n--;\n  send();\n }\n}",
        ] {
            let source = OutlineSource::new("counter.js", body);
            assert!(guard_write(&source, 4, &|_| true).is_none(), "{body}");
        }
        let body = "function run(n) {\n if (!n) return;\n work();\n n--;\n send();\n}";
        let source = OutlineSource::new("other.js", body);
        assert!(guard_write(&source, 4, &|i| i != 2).is_none());
        let body = "function run(n) {\n if (!n) {\n  return;\n }\n n--;\n send();\n}";
        let source = OutlineSource::new("exit.js", body);
        assert!(guard_write(&source, 5, &|_| true).is_some());
        assert!(guard_write(&source, 5, &|i| i != 3).is_none());
    }

    #[test]
    fn lexical_gap_checks_effects_and_input_identity() {
        let body="function encode(payload) {\n if (payload) {\n  addHeader();\n  payload = JSON.stringify(payload);\n  send(payload);\n }\n}";
        for (line, keep) in [
            ("payload = JSON.stringify(payload);", true),
            ("other = JSON.stringify(other);", false),
            ("payload++;", false),
            ("log(payload);", false),
        ] {
            let code = body.replace("payload = JSON.stringify(payload);", line);
            let source = OutlineSource::new("wrap.js", &code);
            let hit = SearchResult {
                code: code.clone(),
                lines: (1, 7),
                ..Default::default()
            };
            let lines = [1, 2, 3, 5, 6, 7].map(|n| (n, OutlineLineType::MatchedLine));
            assert_eq!(
                lexical_write(&[&hit], &source, &lines).is_some(),
                keep,
                "{code}"
            );
        }
    }

    #[test]
    fn lexical_gap_preserves_a_returned_loop_store_only() {
        let body = "async function frames(stream) {
  const chunks = []
  for (const [, frame] of stream.entries()) {
    const chunk = await render(
      frame
    )
    chunks.push(chunk)
  }
  const stamp = now()
  return {stamp, last: chunks.at(-1)}
}";
        for (code, keep) in [
            (body.to_owned(), true),
            (body.replace("push(chunk)", "push(stamp)"), false),
            (body.replace("chunks.push", "logs.push"), false),
            (body.replace("chunks.at", "logs.at"), false),
            (body.replace("push(chunk)", "includes(chunk)"), false),
            (body.replace("[, frame]", "[chunks, frame]"), false),
            (body.replace("const stamp", "const chunks"), false),
        ] {
            let source = OutlineSource::new("frames.ts", &code);
            let clipped = code.lines().take(5).collect::<Vec<_>>().join("\n");
            let matched = hit("frames.ts", &clipped, 5);
            let lines = [1, 3, 4, 5, 6, 8, 11].map(|n| (n, OutlineLineType::MatchedLine));
            let expanded = lexical_write(&[&matched], &source, &lines);
            assert_eq!(expanded.is_some(), keep, "{code}");
            if let Some(out) = expanded {
                let unrelated = hit("frames.ts", &clipped, 3);
                assert!(lexical_write(&[&unrelated], &source, &lines).is_none());
                let stale = hit("frames.ts", &clipped.replace("frame", "item"), 5);
                assert!(lexical_write(&[&stale], &source, &lines).is_none());
                assert_eq!(
                    out.iter().map(|p| p.0).collect::<Vec<_>>(),
                    [1, 3, 4, 5, 6, 7, 8, 11]
                );
            }
        }
    }

    #[test]
    fn lexical_gap_checks_the_whole_clipped_slice_at_a_nonzero_offset() {
        let code = "fn collect(items: &[u8]) -> Vec<u8> {
    let mut data = Vec::new();
    for item in items {
        let value = render(
            item
        );
        data.push(value);
    }
    return data;
}";
        let source = OutlineSource::new("frames.rs", code);
        let clipped = code.lines().skip(2).take(3).collect::<Vec<_>>().join("\n");
        let lines = [1, 3, 4, 5, 6, 8, 10].map(|n| (n, OutlineLineType::MatchedLine));
        let mut matched = hit("frames.rs", &clipped, 3);
        matched.lines = (3, 5);
        let expanded = lexical_write(&[&matched], &source, &lines).unwrap();
        assert_eq!(
            expanded.iter().map(|p| p.0).collect::<Vec<_>>(),
            [1, 3, 4, 5, 6, 7, 8, 10]
        );

        // The matched row is unchanged, but its enclosing call or loop has changed.
        for stale in [
            clipped.replace("render(", "decode("),
            clipped.replace("in items", "in other"),
        ] {
            matched.code = stale;
            assert!(lexical_write(&[&matched], &source, &lines).is_none());
        }
    }

    #[test]
    fn lexical_gap_handles_an_indentation_delimited_loop() {
        let code = "def collect(rows):\n    data = []\n    for row in rows:\n        value = render(row)\n        data.append(value)\n    return data\n";
        let source = OutlineSource::new("frames.py", code);
        let hit = SearchResult {
            code: code.to_owned(),
            lines: (1, 6),
            ..Default::default()
        };
        let lines = [1, 3, 4, 6].map(|n| (n, OutlineLineType::MatchedLine));
        let expanded = lexical_write(&[&hit], &source, &lines).unwrap();
        assert_eq!(
            expanded.iter().map(|p| p.0).collect::<Vec<_>>(),
            [1, 3, 4, 5, 6]
        );
    }

    #[test]
    fn only_restore_a_mutable_borrow_of_the_consumed_local() {
        for (arg, keep) in [
            ("&mut bytes", true),
            ("&mut other", false),
            ("&bytes", false),
        ] {
            let src = format!(
                "fn load() {{\n let mut bytes = Vec::new();\n fill({arg})?;\n\n finish(bytes)\n}}"
            );
            let source = OutlineSource::new("read.rs", &src);
            assert_eq!(borrowed_output(&source, 3, 2, 5).is_some(), keep, "{src}");
        }
    }

    #[test]
    fn focused_outline_inlines_a_small_hidden_decision_with_its_guard() {
        let body = "function price(item) {
    audit(item);
    trace(item);
    if (item.vip) {
        return discount(item);
    }
    debug(item);
    return item.cost;
}";
        let file = "price.js";
        let text = format!("// prices\n{body}");
        let source = OutlineSource::new(file, &text);
        let dir = tempfile::tempdir().unwrap();
        let mut r = hit(&source_file(dir.path(), file, &text), body, 2);
        r.lines = (2, 10);
        r.context_role = Some(ContextRole::Focused);
        r.matched_keywords = Some(vec!["price".into(), "discount".into()]);
        let rows = |lines: OutlineLines| lines.0.into_iter().map(|(n, _)| n).collect::<Vec<_>>();
        let tight = rows(collect_result_lines(&r, &source, None, true));
        assert!(omitted_range(&r, tight.iter().copied()).is_some());
        assert_eq!(rows(collect_result(&r, &source, Some("price"))), tight);
        let visible = rows(collect_result(&r, &source, None));
        assert_eq!(visible, [2, 3, 5, 6, 7, 10]);
        assert!(omitted_range(&r, visible.iter().copied()).is_none());
        let changed = text.replace("discount", "unrelated");
        let stale = OutlineSource::new(file, &changed);
        assert_eq!(rows(collect_result(&r, &stale, None)), tight);
    }

    #[test]
    fn hidden_exit_never_loses_its_else_or_case_label() {
        let dir = tempfile::tempdir().unwrap();
        for (file, body) in [
            ("cost.c", "int price(int x) {\n    if (x) {\n        return x;\n    } else {\n        return discount(x);\n    }\n}"),
            ("cost.py", "def price(x):\n    if x < 0:\n        return x\n    elif x > 5:\n        return discount(x)\n    return 0"),
            ("cost.js", "function price(x) {\n    switch (x) {\n    case 1: return x;\n    default:\n        return discount(x);\n    }\n}"),
            ("cost.go", "func price(x int) int {\n    if x == 0 {\n        return 0\n    }\n    return discount(x)\n}"),
        ] {
            let mut r = hit(&source_file(dir.path(), file, body), body, 3);
            r.context_role = Some(ContextRole::Focused);
            r.matched_keywords = Some(vec!["price".into(), "discount".into()]);
            let source = OutlineSource::new(file, body);
            let visible = [1, 2, 3].map(|n| (n, OutlineLineType::MatchedLine));
            assert!(omitted_range(&r, visible.iter().map(|r| r.0)).is_some(), "{file}");
            assert_eq!(inline_decision(&r, &source, &visible), None, "{file}");
        }
    }

    #[test]
    fn hidden_decision_does_not_expand_a_large_guard_or_nested_callable() {
        for body in [
            format!(
                "    if vip:\n{}        return discount(item)",
                "        trace(item)\n".repeat(10)
            ),
            "    def helper():\n        return discount(item)\n    trace(item)".to_string(),
        ] {
            let code = format!("def price(item):\n    audit(item)\n{body}\n    return item.cost");
            let dir = tempfile::tempdir().unwrap();
            let mut r = hit(&source_file(dir.path(), "price.py", &code), &code, 2);
            r.context_role = Some(ContextRole::Focused);
            r.matched_keywords = Some(vec!["price".into(), "discount".into()]);
            let source = OutlineSource::new("price.py", &code);
            let (lines, _) = collect_result(&r, &source, None);
            assert!(
                omitted_range(&r, lines.iter().map(|&(n, _)| n)).is_some(),
                "{lines:?}"
            );
        }
    }

    #[test]
    fn outline_budget_omits_minified_js_parent_but_keeps_the_match() {
        let body = "    return x < 3;";
        let code = format!(
            "function example(x) {{ const payload = '{}';\n{body}\n}}",
            "abcdef".repeat(2000)
        );
        let mut result = hit("bundle.js", body, 1);
        result.lines = (2, 2);
        let source = OutlineSource::new(&result.file, &code);
        let (lines, closings) = file_outline(&[&result], &source, None);
        assert!(lines.iter().any(|(n, _)| *n == 1));
        for xml in [true, false] {
            let rows = outline_rows(
                lines.iter().copied(),
                &source.lines,
                &result.file,
                &closings,
                0,
                xml,
            );
            // Generated context must also be bounded when a CLI user hasn't
            // specified a token cap.
            let mut budget = OutlineBudget::default();
            let output = budget.render(&rows, xml, false, false);
            assert!(output.contains("omitted at line 1 (oversized context)"));
            assert!(output.contains(if xml {
                "return x &lt; 3;"
            } else {
                "return x < 3;"
            }));
            assert!(!output.contains("payload"));
            assert!(budget.bytes <= body.len() + 1);
        }
    }

    #[test]
    fn blank_only_section_keeps_an_extract_location_and_refunds_space() {
        let line = |n, text: &str| OutlineRow {
            number: Some(n),
            text: text.to_owned(),
            kind: if n == 5 || n == 8 {
                OutlineLineType::MatchedLine
            } else {
                OutlineLineType::NestedContext
            },
        };
        let hidden = "this statement is too large for the remaining space";
        let rows = [
            line(1, ""),
            line(2, hidden),
            line(3, " \t"),
            line(4, ""),
            line(5, hidden),
            line(6, ""),
            line(7, hidden),
        ];
        for xml in [true, false] {
            for (max_bytes, max_tokens) in [
                (Some(2), None),
                (None, Some(count_tokens(" \t").max(count_tokens("ok")))),
            ] {
                let mut budget = OutlineBudget {
                    max_bytes,
                    max_tokens,
                    ..Default::default()
                };
                let block = budget.render(&rows, xml, false, false);
                assert_eq!(block, "... omitted at line 5 (outline budget) ...\n");
                assert_eq!((budget.tokens, budget.bytes), (0, 0));
                assert!(budget.shown.is_empty() && !budget.truncated);
                assert_eq!(budget.dropped, [2, 5, 7]);
                assert!(budget
                    .render(&[line(8, "ok")], xml, false, false)
                    .contains("ok"));
                assert_eq!(budget.shown, [8]);
                assert_eq!(budget.render(&rows, xml, true, false).lines().count(), 7);
            }
        }
    }

    #[test]
    fn blank_only_refund_preserves_prior_charges_and_oversized_reason() {
        let row = |number, text: &str, kind| OutlineRow {
            number: Some(number),
            text: text.to_owned(),
            kind,
        };
        use OutlineLineType::{MatchedLine, NestedContext};
        for xml in [true, false] {
            let mut budget = OutlineBudget {
                max_bytes: Some(4),
                ..Default::default()
            };
            let prior = [row(1, "abc", MatchedLine)];
            budget.render(&prior, xml, false, false);
            let before = (budget.bytes, budget.tokens);
            let mut rows = vec![
                row(2, " ", NestedContext),
                row(3, &"x".repeat(FULL_BYTES + 1), NestedContext),
            ];
            assert_eq!(
                budget.render(&rows, xml, false, false),
                "... omitted at line 3 (oversized context) ...\n"
            );
            assert_eq!(before, (budget.bytes, budget.tokens));
            rows.extend([row(4, "first", MatchedLine), row(5, "second", MatchedLine)]);
            assert_eq!(
                budget.render(&rows, xml, false, false),
                "... omitted at line 4 (outline budget) ...\n"
            );
            assert_eq!(budget.dropped, [3, 4, 5]);
            assert_eq!(before, (budget.bytes, budget.tokens));
        }
    }

    #[test]
    fn clipped_separators_do_not_reopen_a_gap_or_charge_hidden_bytes() {
        let line = |n, text: &str| OutlineRow {
            number: Some(n),
            text: text.to_owned(),
            kind: OutlineLineType::NestedContext,
        };
        let hidden = "this entire statement exceeds the remaining budget";
        let rows = [
            line(1, "a"),
            line(2, ""),
            line(3, hidden),
            line(4, hidden),
            line(5, hidden),
            line(6, hidden),
            line(7, "b"),
            line(8, hidden),
            line(9, ""),
            line(10, " \t"),
            line(11, hidden),
        ];
        for xml in [true, false] {
            let mut budget = OutlineBudget {
                implicit_limit: true,
                tokens: DEFAULT_OUTLINE_TOKENS
                    - count_tokens("a")
                    - count_tokens("b")
                    - count_tokens(" \t"),
                ..Default::default()
            };
            let initial = budget.tokens;
            let output = budget.render(&rows, xml, false, false);
            assert!(budget.truncated);
            assert_eq!(output.matches("omitted at line").count(), 1, "{output}");
            assert!(output.contains("omitted at line 3 (outline budget)"));
            assert!(output.contains("budget gap at 8"));
            assert_eq!(output.lines().count(), 5);
            assert_eq!(budget.shown, [1, 7]);
            assert_eq!(budget.dropped, [3, 4, 5, 6, 8, 11]);
            assert_eq!(budget.bytes, 2);
            assert_eq!(
                budget.tokens - initial,
                count_tokens("a") + count_tokens("b")
            );
            let mut explicit = OutlineBudget {
                max_bytes: Some(4),
                ..Default::default()
            };
            let kept = explicit.render(&rows, xml, false, false);
            assert!(kept.contains("budget gap at 11"));
            assert_eq!(explicit.bytes, 4);
            assert_eq!(
                budget.render(&rows, xml, true, false).lines().count(),
                rows.len()
            );
        }
    }

    #[test]
    fn outline_budget_reserves_matches_across_sections_and_marks_omissions() {
        let first = hit("first.py", "return 42", 1);
        let body = "    return b + 1";
        let lines = ["def second(b):", body];
        let selected = [
            (1, OutlineLineType::FunctionSignature),
            (2, OutlineLineType::MatchedLine),
        ];
        let expected_tokens = count_tokens(&first.code) + count_tokens(body);
        let expected_bytes = first.code.len() + body.len();
        for xml in [true, false] {
            let rows = outline_rows(
                selected.into_iter(),
                &lines,
                "second.py",
                &HashMap::new(),
                0,
                xml,
            );
            for (max_tokens, max_bytes) in
                [(Some(expected_tokens), None), (None, Some(expected_bytes))]
            {
                let mut budget = OutlineBudget::new(Some(&SearchLimits {
                    max_results: None,
                    max_bytes,
                    max_tokens,
                    total_bytes: 0,
                    total_tokens: 0,
                }));
                assert!(budget
                    .render(&selected_rows(&first), xml, false, true)
                    .contains("return 42"));
                let output = budget.render(&rows, xml, false, false);
                assert!(output.contains(body));
                assert!(!output.contains("second"));
                assert!(output.contains("omitted at line 1 (outline budget)"));
                assert_eq!(
                    (budget.tokens, budget.bytes),
                    (expected_tokens, expected_bytes)
                );
            }
        }
    }

    #[test]
    fn a_clipped_page_records_only_shown_spans_and_skips_helper_previews() {
        let mut page = RenderedOutline::default();
        let result = hit("partial.py", "a\nb\nc\nd", 2);
        page.record(&[&result], &[1, 2, 4], &[3], None);
        assert_eq!(
            page.ranges,
            vec![
                ("partial.py".to_owned(), (1, 2)),
                ("partial.py".to_owned(), (4, 4))
            ]
        );
        for code in [
            "def helper(): ...",
            "def helper():\n... 10 lines omitted ...\n    return value",
        ] {
            let mut helper = hit("helper.py", code, 1);
            helper.context_role = Some(ContextRole::Support);
            page.record(&[&helper], &[1], &[], None);
        }
        assert_eq!(page.ranges.len(), 2);
    }

    #[test]
    fn call_excerpt_records_only_displayed_runs() {
        let mut page = RenderedOutline::default();
        let mut part = hit(
            "site.py",
            "item = load()\n... 5 lines omitted ...\nreturn item",
            1,
        );
        part.node_type = CALL_EXCERPT.into();
        part.context_role = Some(ContextRole::Support);
        part.lines = (7, 13);
        page.record(&[&part], &[7, 13], &[], None);
        assert_eq!(
            page.ranges,
            [
                ("site.py".to_owned(), (7, 7)),
                ("site.py".to_owned(), (13, 13))
            ]
        );
        let mut clipped = RenderedOutline::default();
        clipped.record(&[&part], &[7], &[13], None);
        assert_eq!(clipped.ranges, [("site.py".to_owned(), (7, 7))]);
        assert!(clipped.coverage.is_empty());
    }

    #[test]
    fn closing_labels_preserve_the_numbered_statement_and_its_budget() {
        let mut lines = vec!["    step()"; 31];
        lines[0] = "def evaluate():";
        lines[30] = "    return score  # existing source note";
        let closing = HashMap::from([(
            31,
            ParentContext {
                node_type: "function_definition".into(),
                start_line: 1,
                end_line: 31,
                context_line: lines[0].into(),
                preceding_comments: vec![],
            },
        )]);
        let selected = [
            (1, OutlineLineType::FunctionSignature),
            (31, OutlineLineType::ClosingBrace),
        ];
        let rows = outline_rows(selected.into_iter(), &lines, "run.py", &closing, 0, false);
        let original = rows.iter().find(|r| r.number == Some(31)).unwrap();
        assert_eq!(original.text, lines[30]);
        let mut budget = OutlineBudget::default();
        let printed = budget.render(&rows, false, false, false);
        assert!(
            printed.contains("# existing source note\n# function evaluate"),
            "{printed}"
        );
        assert_eq!(budget.shown, [1, 31]);
        // Dry-run reports only source coordinates and gap markers.
        let dry = budget.render(&rows, false, true, false);
        assert!(!dry.contains("# function"));
        assert_eq!(budget.shown, [1, 31]);
        let mut exact = OutlineBudget {
            max_bytes: Some(lines[0].len() + lines[30].len()),
            ..Default::default()
        };
        let text = exact.render(&rows, false, false, false);
        assert!(text.trim_end().ends_with(lines[30]));
        assert_eq!(exact.shown, [1, 31]);
        assert!(exact.dropped.is_empty() && !exact.truncated);
        let xml = outline_rows(selected.into_iter(), &lines, "run.py", &closing, 0, true);
        assert!(!xml.iter().any(|r| r.text.contains("# function")));
    }

    #[test]
    fn outline_budget_counts_short_gap_fills() {
        let lines = ["function f() {", "  extra();", "}"];
        let selected = [
            (1, OutlineLineType::MatchedLine),
            (3, OutlineLineType::ClosingBrace),
        ];
        let rows = outline_rows(
            selected.into_iter(),
            &lines,
            "f.js",
            &HashMap::new(),
            0,
            false,
        );
        assert!(rows.iter().any(|row| row.text.contains("extra")));
        let mut budget = OutlineBudget {
            max_bytes: Some(lines[0].len() + 1),
            ..Default::default()
        };
        let output = budget.render(&rows, false, false, false);
        assert!(output.contains("omitted at line 2 (outline budget)"));
        assert!(!output.contains("extra"));
        assert!(output.trim_end().ends_with('}'));
    }

    #[test]
    fn selected_conditions_and_direct_output_writes_keep_their_effects() {
        let code = "def choose(size, limit):
    normal = size * 2
    small = size // 2
    if normal <= limit:
        tier = normal
    else:
        tier = small
    return tier";
        let mut result = hit("tiers.py", code, 4);
        result.context_role = Some(ContextRole::Focused);
        let src = OutlineSource::new("tiers.py", code);
        let (lines, _) = collect_result(&result, &src, None);
        for line in 2..=7 {
            assert!(lines.iter().any(|&(n, _)| n == line), "missing {line}");
        }
        let code = "fn store(s: &mut Store) {
    let value = transform();
    let noise = 7;
    s.result = value;
    s.debug = noise;
}";
        let mut result = hit("store.rs", code, 2);
        result.context_role = Some(ContextRole::Focused);
        let (lines, _) = collect_result(&result, &OutlineSource::new("store.rs", code), None);
        assert!(lines.iter().any(|&(n, _)| n == 4));
        assert!(!lines.iter().any(|&(n, _)| n == 3 || n == 5));
    }

    fn focused_lines(file: &str, code: &str, line: usize) -> Vec<usize> {
        let mut result = hit(file, code, line);
        result.context_role = Some(ContextRole::Focused);
        let (lines, _) = collect_result(&result, &OutlineSource::new(file, code), None);
        lines.into_iter().map(|(n, _)| n).collect()
    }

    #[test]
    fn focused_dispatch_omits_repeated_comparisons_but_preserves_fallback_guards() {
        let code = "int route(int state) {
    if (state == 0) {
        return a();
    } else if (state == 1) {
        return b();
    } else if (state == 2) {
        return c();
    } else {
        return fallback();
    }
}";
        let selected = focused_lines("route.c", code, 7);
        assert!(selected.contains(&2) && selected.contains(&6) && selected.contains(&7));
        assert!(!selected.contains(&4), "{selected:?}");
        let fallback = focused_lines("route.c", code, 9);
        assert!(fallback.contains(&2) && fallback.contains(&4) && fallback.contains(&6));
        for guard in ["state < 1", "state == advance()", "other == 1"] {
            let mixed = code.replace("state == 1", guard);
            assert!(focused_lines("route.c", &mixed, 7).contains(&4), "{guard}");
        }
    }

    #[test]
    fn outline_keeps_tuple_mutations_and_loop_carried_state() {
        let code = "func summarize(rows []Row) (int, map[string]int) {
    var (
        count int
        names = make(map[string]int)
    )
    var prior bool
    for _, row := range rows {
        if !row.valid {
            continue
        }
        if prior {
            key := row.name
            names[key] = row.id
            count++
        }
        debug(row)
        prior = row.active
    }
    return count, names
}";
        let lines = focused_lines("summary.go", code, 19);
        for row in [2, 3, 4, 6, 7, 8, 9, 11, 12, 13, 14, 17, 19] {
            assert!(lines.contains(&row), "missing {row}: {lines:?}");
        }
        assert!(!lines.contains(&16));
    }

    #[test]
    fn an_omitted_loop_jump_matters_even_before_a_blank_line() {
        for (body, expected) in [
            ("continue", true),
            ("break", true),
            ("# continue", false),
            ("'break'", false),
        ] {
            let code = format!(
                "def read(items):
    for item in items:
        try:
            parse(item)
        except ValueError:
            {body}

        save(item)"
            );
            let mut result = hit("read.py", &code, 5);
            result.matched_lines = Some(vec![4, 7]);
            let (rows, _) = collect_result(&result, &OutlineSource::new("read.py", &code), None);
            assert_eq!(rows.iter().any(|(i, _)| *i == 6), expected, "{body}");
        }
    }

    #[test]
    fn outline_jump_after_selected_effect_prevents_fallthrough() {
        let code = "def process(rows):
    for row in rows:
        if row.skip:
            record(row)
            continue
        unrelated(row)";
        assert_eq!(focused_lines("process.py", code, 4), [1, 2, 3, 4, 5]);
    }

    #[test]
    fn outline_literal_fallback_keeps_php_body_guards() {
        let code = "<?php
function label($value) {
    if (empty($value)) {
        return 'none';
    }
    debug($value);
    if (valid($value)) {
        return $value;
    }
    return '';
}";
        let lines = focused_lines("labels.php", code, 10);
        assert_eq!(lines, [1, 2, 3, 4, 5, 7, 8, 9, 10, 11]);
    }

    #[test]
    fn outline_in_place_sequence_stops_at_another_destination() {
        let code = "function render(args: Options) {
    const { x, y } = args;
    const output = build();
    apply(other, ignored());
    apply(output, move(x));
    apply(output, move(y));
    apply(output, resize());
    log(args);
    return output;
}";
        let lines = focused_lines("display.ts", code, 7);
        assert_eq!(lines, [1, 2, 3, 5, 6, 7, 9, 10]);
    }

    #[test]
    fn outline_keeps_failure_arm_of_assignment() {
        let code = "def read(raw):
    try:
        value = parse(raw)
    except KeyError:
        raise InvalidInput()
    debug(raw)
    return value";
        assert_eq!(focused_lines("read.py", code, 7), [1, 2, 3, 4, 5, 7]);
    }

    #[test]
    fn dense_outline_keeps_the_first_arm_before_a_visible_else() {
        let code = "function finish(item) {
    let err = item.error;
    if (!err) return;
    report(err);
    const handle = item.callback;
    if (typeof handle === 'function') {
        handle(err);
    } else {
        throw err;
    }
}";
        let mut result = hit("finish.js", code, 1);
        result.matched_lines = Some(vec![0, 1, 2, 3, 7, 8, 9, 10]);
        result.context_role = Some(ContextRole::Focused);
        let source = OutlineSource::new("finish.js", code);
        let rows = collect_result_lines(&result, &source, None, true).0;
        assert!(rows.iter().any(|(n, _)| *n == 7), "{rows:?}");
    }

    #[test]
    fn focused_rows_keep_the_renderers_tiny_guard_body() {
        // Exhaust dependency room before the last selected guard. Its
        // single operation survives in the text renderer alone.
        let guard = "    if (items.pending) {\n        ship(items);\n    }\n";
        let mut code = String::from("function flush(items) {\n");
        code.push_str(&guard.repeat(MAX_ADDED + 1));
        code.push_str("    trace();\n    log();\n    persist();\n    notify();\n    sync();\n}");
        let mut result = hit("store.js", &code, 2);
        result.context_role = Some(ContextRole::Focused);
        result.matched_lines = Some((0..=MAX_ADDED).map(|i| 1 + 3 * i).collect());
        let source = OutlineSource::new("store.js", &code);
        let (anchors, _) = collect_result(&result, &source, None);
        let ship = 3 * MAX_ADDED + 3;
        assert!(!anchors.iter().any(|&(n, _)| n == ship));
        let rows = focused_rows(&result, &code);
        assert!(rows.contains(&ship));
        assert!(!rows.contains(&(ship + 2)));
    }

    #[test]
    fn dense_outline_keeps_short_effects_between_closing_braces() {
        let code = "function redeem(order) {
    if (order.active) {
        if (order.expired) {
            throw Error('expired');
        }
        charge(order);
        delete order.pending;
    }
    return order;
}";
        let mut result = hit("order.js", code, 4);
        result.matched_lines = Some(vec![0, 1, 2, 3, 4, 7, 8, 9]);
        result.context_role = Some(ContextRole::Focused);
        let source = OutlineSource::new("order.js", code);
        let rows = |deps| {
            collect_result_lines(&result, &source, None, deps)
                .0
                .into_iter()
                .map(|(i, _)| i)
                .collect::<Vec<_>>()
        };
        assert_eq!(rows(true), (1..=10).collect::<Vec<_>>());
        assert!(!rows(false).contains(&6));
    }

    #[test]
    fn top_ranked_signature_keeps_a_short_decision_but_still_outlines_large_bodies() {
        for count in [10, 60] {
            let code=format!("function settleBalance(account) {{\n{}    if (account.frozen) return 0;\n    return account.balance;\n}}", "    tick();\n".repeat(count));
            let mut result = hit("ledger.js", &code, 1);
            result.rank = Some(1);
            let rows =
                collect_result_lines(&result, &OutlineSource::new("ledger.js", &code), None, true)
                    .0;
            if count == 10 {
                assert_eq!(rows.len(), code.lines().count(), "{rows:?}");
            } else {
                assert!(rows.len() < count / 2, "{rows:?}");
            }
        }
    }

    #[test]
    fn outline_blank_gaps_preserve_mapping_without_omission_marker() {
        let code = "def convert(x):
    v = int(x)

    return v";
        assert_eq!(focused_lines("convert.py", code, 4), [1, 2, 3, 4]);
    }

    #[test]
    fn outline_keeps_counter_updates_in_loops() {
        let code = "int count(const char *s) {
    int n = 0;
    while (*s != 0) {
        s++;
        n++;
    }
    return n;
}";
        let selected = focused_lines("count.c", code, 7);
        assert!(selected.contains(&5), "{selected:?}");
    }

    #[test]
    fn outline_return_traces_each_branch_but_not_overwritten_values() {
        let code = "def charge(price):
    base = price * 2
    total = 0
    premium = price > 100
    if premium:
        ignored = unrelated()
        total = base + 5
    else:
        total = price
    return total";
        assert_eq!(
            focused_lines("calc.py", code, 10),
            [1, 2, 4, 5, 7, 8, 9, 10]
        );
    }

    #[test]
    fn whole_arguments_retain_field_writes_and_their_guards() {
        for (file, code, last) in [
            ("send.py", "def send(user):\n    opts = Options()\n    if user.active:\n        opts.mode = route(user)\n    other.mode = debug()\n    return enqueue(opts)", 6),
            ("send.ts", "function send(user) {\n    const opts = options();\n    if (user.active) {\n        opts.mode = route(user);\n    }\n    other.mode = debug();\n    return enqueue(opts);\n}", 7),
            ("send.go", "func send(user User) int {\n    opts := options()\n    if user.active {\n        opts.mode = route(user)\n    }\n    other.mode = debug()\n    return enqueue(&opts)\n}", 7),
        ] {
            let lines = focused_lines(file, code, last);
            assert!(lines.contains(&2) && lines.contains(&3) && lines.contains(&4), "{file} {lines:?}");
            assert!(!lines.contains(&(last - 1)), "{file} {lines:?}");
            let one = code.replace("enqueue(&opts)", "enqueue(opts.key)").replace("enqueue(opts)", "enqueue(opts.key)");
            assert!(!focused_lines(file, &one, last).contains(&4), "{file}");
        }
    }

    #[test]
    fn outline_keeps_prior_values_for_partial_or_compound_writes() {
        let code = "package example
func charge(enabled bool) int {
    total := amount()
    if enabled {
        total += 2
    } else {
        total = 0
    }
    return total
}";
        assert_eq!(
            focused_lines("calc.go", code, 9),
            (1..=10).collect::<Vec<_>>()
        );

        let code = "function charge(enabled: boolean) {
    let total = amount();
    if (enabled) {
        total = 0;
    }
    if (debug) {
        let total = 42;
        total += 1;
    }
    return total;
}";
        assert_eq!(focused_lines("calc.ts", code, 10), [1, 2, 3, 4, 5, 10, 11]);
    }

    #[test]
    fn outline_traces_mutating_loops_and_local_helpers() {
        let code = "def collect(rows):
    def normalize(value):
        return value.lower()
    names = []
    for row in rows:
        if row.valid:
            ignored = row.label
            name = normalize(row.name)
            names.append(name)
            debug.append(row)
    return names";
        assert_eq!(
            focused_lines("collect.py", code, 11),
            [1, 2, 3, 4, 5, 6, 8, 9, 11]
        );
    }

    #[test]
    fn outline_forward_aliases_reach_only_live_outputs() {
        let code = "function publish() {
    const value = transform();
    const ignored = debug(value);
    const alias = normalize(value);
    out.total = alias;
    log(ignored);
}";
        assert_eq!(focused_lines("publish.js", code, 2), [1, 2, 4, 5, 7]);
        let code = "def compute():
    value = transform()
    alias = value
    alias = 0
    obj.total = alias + obj.value";
        assert_eq!(focused_lines("compute.py", code, 2), [1, 2]);
    }

    #[test]
    fn outline_keeps_handler_fallbacks_and_does_not_charge_hits_twice() {
        let code = "def measure(data):
    try:
        length = size(data)
    except TypeError:
        ignored = debug()
        length = None
    return length";
        assert_eq!(focused_lines("measure.py", code, 7), [1, 2, 3, 4, 6, 7]);
        let code = format!(
            "def measure(data):\n{}    result = size(data)\n    return result",
            "    consume(data)\n".repeat(MAX_ADDED)
        );
        let mut result = hit("measure.py", &code, 1);
        result.context_role = Some(ContextRole::Focused);
        result.matched_lines = Some((1..=MAX_ADDED).chain([MAX_ADDED + 2]).collect());
        let (lines, _) = collect_result(&result, &OutlineSource::new("measure.py", &code), None);
        assert!(lines.iter().any(|&(row, _)| row == MAX_ADDED + 2));
    }

    #[test]
    fn outline_long_chain_keeps_entry_operations_without_expanding_closure() {
        let code = format!(
            "fn collect() {{
    let result = items
        .par_iter()
        .filter_map(|value| {{
{}
            Some(value)
        }})
        .collect();
}}",
            "            unrelated();\n".repeat(20)
        );
        let lines = focused_lines("collect.rs", &code, 2);
        assert!(lines.contains(&3) && lines.contains(&4), "{lines:?}");
        assert!(!lines.iter().any(|n| (5..25).contains(n)));
    }

    #[test]
    fn outline_preserves_guard_and_transitive_local_values_without_sibling_code() {
        let code = "def charge(price, premium, qty):
    total = price * qty
    if premium and qty > 5:
        tax = 3
        unrelated = 999
        rate = 10
        discount = (total * rate) / 100
        remainder = total - discount
        final = remainder + tax
        discounted_total = final - 1
        return discounted_total
    return total

def unrelated():
    return 999";
        let file = "guarded.py";
        let mut r = hit(file, code, 10);
        r.lines.1 = 12;
        r.context_role = Some(ContextRole::Focused);
        let cache = HashMap::from([(PathBuf::from(file), Arc::new(code.to_owned()))]);
        let (lines, closings) = collect_outline_lines(&r, file, &cache);
        let rows = outline_rows(
            lines.iter().copied(),
            &code.lines().collect::<Vec<_>>(),
            file,
            &closings,
            0,
            true,
        );
        let xml = OutlineBudget::default().render(&rows, true, false, false);
        for expected in [1, 2, 3, 4, 6, 7, 8, 9, 10] {
            assert!(
                lines.iter().any(|&(n, _)| n == expected),
                "missing {expected}: {xml}"
            );
        }
        assert!(!xml.contains("unrelated"), "{xml}");
    }

    #[test]
    fn outline_compaction_retains_guard_chain_and_line_mapping() {
        let code = "fn describe(values: &[i32]) -> String {
    if values.is_empty() {
        return String::new();
    }
    let unrelated = 123;
    let records = values.iter();
    records
        .map(|value| value.to_string())
        .collect()
}";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("describe.rs");
        std::fs::write(&path, format!("// preface\n{code}")).unwrap();
        let file = path.to_str().unwrap();
        let mut result = hit(file, code, 8);
        result.lines = (2, 11);
        result.context_role = Some(ContextRole::Focused);
        result.code = compact_outline(&result, true);
        for text in [
            "if values.is_empty()",
            "return String::new();",
            "let records",
            ".collect()",
            "1 line omitted",
        ] {
            assert!(
                result.code.contains(text),
                "{text} missing from {}",
                result.code
            );
        }
        assert!(!result.code.contains("unrelated"));
        result.matched_lines = None;
        let content = OutlineBudget::default().render(&selected_rows(&result), false, false, true);
        assert!(content.contains("   9         .map"), "{content}");
        let (lines, _) = collect_outline_lines(&result, file, &HashMap::new());
        assert_eq!(lines.last().unwrap().0, 11);
        // The ranker uses this same offset list for supporting calls. The
        // hidden statement stays excluded and later anchors keep their offsets.
        let offsets: Vec<_> = lines.iter().map(|(n, _)| n - result.lines.0).collect();
        assert!(!offsets.contains(&4));
        assert!(offsets.contains(&7) && offsets.contains(&8));
        result.matched_lines = Some(vec![usize::MAX]);
        for range in [(0, 0), (4, 2), (3, usize::MAX)] {
            result.lines = range;
            assert_eq!(compact_outline(&result, true), result.code);
        }
    }

    #[test]
    fn outline_traces_go_multi_value_assignment_and_error_guard() {
        let code = "package billing
func Total(price int) int {
    tax, err := taxEstimate(price)
    if err != nil {
        return -1
    }
    unrelated := 300
    gross := price + tax
    return gross / 10
}";
        let parsed = OutlineSource::new("billing.go", code);
        let mut result = hit("billing.go", code, 9);
        result.lines.0 = 2;
        result.matched_lines = Some(vec![7]);
        result.context_role = Some(ContextRole::Focused);
        let (lines, _) = collect_result(&result, &parsed, None);
        assert_eq!(
            lines.iter().map(|l| l.0).collect::<Vec<_>>(),
            vec![2, 3, 4, 5, 6, 8, 9, 10]
        );
    }

    #[test]
    fn outline_distinguishes_reassignment_from_shadowing() {
        let code = "def total(price):
    amount = price
    amount = amount + 5
    tax = 1
    tax = 2
    return amount + tax";
        let parsed = OutlineSource::new("billing.py", code);
        let (lines, _) = collect_result(&hit("billing.py", code, 6), &parsed, None);
        assert_eq!(
            lines.iter().map(|l| l.0).collect::<Vec<_>>(),
            vec![1, 2, 3, 5, 6]
        );
    }

    #[test]
    fn unbraced_headers_stop_before_body_comments_and_blank_lines() {
        for (file, signature, end) in [
            ("billing.rb", "def total(\n  price,\n  tax\n)", "\nend"),
            ("billing.py", "def total(\n  price,\n  tax\n):", ""),
        ] {
            for gap in ["  # details\n".repeat(30), "\n".repeat(30)] {
                let code = format!("{signature}\n{gap}  return price + tax{end}");
                let source = OutlineSource::new(file, &code);
                let mut result = hit(file, &code, 35);
                result.context_role = Some(ContextRole::Focused);
                let (lines, _) = collect_result(&result, &source, None);
                let shown: Vec<_> = lines.iter().map(|l| l.0).collect();
                assert!(shown.starts_with(&[1, 2, 3, 4, 35]), "{file}: {shown:?}");
            }
        }
    }

    #[test]
    fn a_separate_expression_delimiter_survives_outlining() {
        let code = "class Report {\n  int total()\n    =>\n    // details\n    calculate();\n}";
        let source = OutlineSource::new("report.cs", code);
        let mut result = hit("report.cs", code, 5);
        result.context_role = Some(ContextRole::Focused);
        let (lines, _) = collect_result(&result, &source, None);
        let shown: Vec<_> = lines.iter().map(|l| l.0).collect();
        assert!(shown.contains(&3) && shown.contains(&5), "{shown:?}");
        assert!(!shown.contains(&4), "{shown:?}");
    }

    #[test]
    fn an_unbraced_guard_keeps_the_delimiter_after_a_newline() {
        let code = "def total(rows)\n  if rows\n  then\n    # details\n    return 42\n  end\nend";
        let source = OutlineSource::new("report.rb", code);
        let mut result = hit("report.rb", code, 5);
        result.context_role = Some(ContextRole::Focused);
        let (lines, _) = collect_result(&result, &source, None);
        let shown: Vec<_> = lines.iter().map(|l| l.0).collect();
        assert!(shown.contains(&3) && shown.contains(&5), "{shown:?}");
        assert!(!shown.contains(&4), "{shown:?}");
    }

    #[test]
    fn outline_preserves_rust_where_clause_and_nested_branch_values() {
        let code = "fn decode<T>(x: T)
where
    T: Into<u64>,
{
    let base = x.into();
    if base > 1 {
        let value = base + 1;
        println!(\"{}\", value);
    }
}";
        let parsed = OutlineSource::new("where.rs", code);
        let (lines, _) = collect_result(&hit("where.rs", code, 8), &parsed, None);
        for expected in 1..=10 {
            assert!(
                lines.iter().any(|&(n, _)| n == expected),
                "missing {expected}: {lines:?}"
            );
        }
    }

    #[test]
    fn scoped_literals_only_expand_the_matching_small_declaration() {
        let code = "fn normalize(value: i32) -> i32 {
    let flag = value;
    let other = 3;
    let tail = other + 1;
    tail
}";
        let mut hit = hit("src/math.rs", code, 1);
        hit.matched_keywords = Some(vec!["normalize".into(), "flag".into()]);
        hit.matched_lines = Some(vec![0, 1]);
        let plan = |q| crate::search::query::create_query_plan(q, false).unwrap();
        let query = plan(r#"path:math.rs "flag" "normalize""#);
        let page = OutlineBudget::for_page(&[&hit], None, Some(&query));
        let source = page.source(&hit.file, code);
        assert_eq!(
            collect_result(&hit, &source, None).0.len(),
            code.lines().count()
        );
        for q in [
            r#""flag" "normalize""#,
            r#"path:other.rs "flag" "normalize""#,
            r#"path:math.rs flag normalize"#,
        ] {
            assert!(scoped_literal_span(&plan(q), &[&hit]).is_none());
        }
        hit.lines.1 = FULL_LINES + 1;
        assert!(scoped_literal_span(&query, &[&hit]).is_none());
        hit.lines.1 = code.lines().count();
        hit.code = "x".repeat(FULL_BYTES + 1);
        assert!(scoped_literal_span(&query, &[&hit]).is_none());
    }

    #[test]
    fn scoped_literals_require_distinct_evidence_even_with_alternatives() {
        let mut result = hit("math.rs", "fn normalize() { flag(); }", 1);
        result.matched_keywords = Some(vec!["normalize".into(), "flag".into()]);
        let span = |q| {
            let plan = crate::search::query::create_query_plan(q, false).unwrap();
            scoped_literal_span(&plan, &[&result])
        };
        for q in [
            r#"path:math.rs "flag" "normalize""#,
            r#"path:math.rs OR "flag" OR "normalize""#,
            r#"path:math.rs AND "flag" AND "normalize""#,
            r#"path:math.rs "flag" "flag" "normalize""#,
        ] {
            assert_eq!(span(q), Some(result.lines), "{q}");
        }
        for q in [
            r#"path:math.rs "normalize" "normalize""#,
            r#"path:math.rs "normalize" "NORMALIZE""#,
            r#"path:math.rs ("normalize" OR "missing")"#,
            r#"path:math.rs ("flag" OR "normalize" OR "missing")"#,
            r#"path:other.rs OR "flag" OR "normalize""#,
        ] {
            assert_eq!(span(q), None, "{q}");
        }
    }

    #[test]
    fn outline_exact_expands_small_declaration_but_not_large_or_prefix() {
        let short = "fn parse_query() {\n    let x=3;\n    println!(\"{}\", x);\n}";
        let source = OutlineSource::new("sample.rs", short);
        let result = hit("sample.rs", short, 1);
        let plan = crate::search::query::create_query_plan("fn parse_query", true).unwrap();
        let exact = exact_name(Some(&plan));
        assert_eq!(collect_result(&result, &source, exact).0.len(), 4);
        assert_eq!(collect_result(&result, &source, Some("parse")).0.len(), 2);
        let long = short.replace("let x=3;", &"let x=3;\n".repeat(100));
        let source = OutlineSource::new("sample.rs", &long);
        assert_eq!(
            collect_result(&hit("sample.rs", &long, 1), &source, exact)
                .0
                .len(),
            2
        );
    }

    #[test]
    fn outline_python_class_does_not_append_unrelated_last_statement() {
        let code = "class Snapshot:
    def path(self):
        return 'here'
    def log(self):
        print('unrelated')";
        let parsed = OutlineSource::new("snapshot.py", code);
        let mut result = hit("snapshot.py", code, 1);
        result.lines = (2, 3);
        let (lines, _) = collect_result(&result, &parsed, Some("path"));
        assert_eq!(lines.iter().map(|l| l.0).collect::<Vec<_>>(), vec![1, 2, 3]);
    }

    #[test]
    fn outline_keeps_file_rank_then_source_order_and_role_order() {
        let mut best = hit("z.rs", "fn x() {}", 1);
        best.lines = (50, 50);
        best.rank = Some(1);
        let mut earliest = hit("z.rs", "fn y() {}", 1);
        earliest.rank = Some(3);
        let mut other = hit("a.rs", "fn z() {}", 1);
        other.rank = Some(2);
        let groups = outline_groups(&[&other, &best, &earliest]);
        assert_eq!(groups[0].0, "z.rs");
        assert_eq!(groups[0].1[0].lines.0, 1);
        best.context_role = Some(ContextRole::Primary);
        earliest.context_role = Some(ContextRole::Alternative);
        earliest.code = "fn y()".into();
        let groups = outline_groups(&[&other, &best, &earliest]);
        assert_eq!(groups[0].1[0].context_role, Some(ContextRole::Primary));
        assert_eq!(
            OutlineBudget::default()
                .render(&selected_rows(groups[0].1[1]), false, false, true)
                .trim(),
            "1 fn y()"
        );
    }

    #[test]
    fn a_related_definition_does_not_displace_another_files_support() {
        let mut a = hit("foo.py", "def run(): pass", 1);
        a.context_role = Some(ContextRole::Primary);
        let mut b = hit("bar.py", "def check(): pass", 1);
        b.context_role = Some(ContextRole::Support);
        let mut c = hit("foo.py", "def expire(): pass", 1);
        c.context_role = Some(ContextRole::Related);
        let groups = outline_groups(&[&a, &b, &c]);
        assert_eq!(
            groups.iter().map(|g| g.0).collect::<Vec<_>>(),
            ["foo.py", "bar.py", "foo.py"]
        );
        assert!(super::super::cache::cacheable(&c));
        c.code.push_str("\n... 4 lines omitted ...");
        assert!(!super::super::cache::cacheable(&c));
    }

    #[test]
    fn related_groups_preserve_decision_order_across_files() {
        let mut a = hit("foo.py", "def run(): pass", 1);
        let mut b = hit("bar.py", "def check(): pass", 1);
        a.context_role = Some(ContextRole::Related);
        b.context_role = Some(ContextRole::Related);
        let mut c = a.clone();
        c.lines = (9, 9);
        let groups = outline_groups(&[&a, &b, &c, &a]);
        assert_eq!(
            groups.iter().map(|g| g.0).collect::<Vec<_>>(),
            ["foo.py", "bar.py", "foo.py"]
        );
        assert_eq!(groups[2].1[0].lines.0, 9);
    }

    #[test]
    fn outline_index_matches_single_line_depth_first_lookup() {
        // Reference the previous deepest-on-this-row lookup, including its
        // first-sibling tie break and the root-only case.
        fn visit<'a>(
            node: Node<'a>,
            row: usize,
            depth: usize,
            best: &mut (usize, Option<Node<'a>>),
        ) {
            if node.start_position().row <= row && row <= node.end_position().row {
                if depth > best.0 {
                    *best = (depth, Some(node));
                }
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    visit(child, row, depth + 1, best);
                }
            }
        }
        for (file, source) in [
            (
                "outline-index.yaml",
                "a:\n  key: [first, second]\n  nested:\n    - value\nb: true\n",
            ),
            (
                "outline-index.rs",
                "fn first() { call(); call(); }\n\nfn second() {\n    nested(call());\n}\n",
            ),
        ] {
            let (tree, language) = parse_outline(file, source).unwrap();
            let lines: Vec<_> = source.lines().collect();
            let index = OutlineIndex::new(
                &tree,
                language.as_ref(),
                source,
                &lines,
                1..=lines.len() + 2,
            );
            for line in 1..=lines.len() + 2 {
                let mut path: Vec<_> = index
                    .paths
                    .ancestors(index.paths.deepest.get(&line).copied())
                    .map(|id| index.paths.nodes[id].node)
                    .collect();
                path.reverse();
                let mut best = (0, None);
                visit(tree.root_node(), line - 1, 0, &mut best);
                assert_eq!(path.last().copied(), best.1, "{file} line {line}");
                for pair in path.windows(2) {
                    assert_eq!(pair[1].parent(), Some(pair[0]));
                }
            }
        }
    }

    #[test]
    fn outline_comments_preserve_order_distance_and_intervening_code() {
        let source = "// distant\n/* a\n * b\n */\n// near\n\nfunction f() {}\n// blocked\nconst x = 1;\nfunction g() {}";
        let (tree, language) = parse_outline("outline-comments.js", source).unwrap();
        let lines: Vec<_> = source.lines().collect();
        let index = OutlineIndex::new(&tree, language.as_ref(), source, &lines, [7, 10]);
        assert_eq!(
            index.preceding_comments(7),
            vec![
                (2, 4, "/* a\n * b\n */".to_string()),
                (5, 5, "// near".to_string())
            ]
        );
        assert!(index.preceding_comments(10).is_empty());
    }

    #[test]
    fn outline_doc_comment_indexes_unmatched_function_after_attributes() {
        let source = "/// First\n/// Second\n#[inline]\nfn documented() {\n    call();\n}\n";
        let parents = collect_parent_context_for_line("outline-doc.rs", 1, source);
        assert!(parents.iter().any(|context| {
            context.node_type == "function_item" && context.start_line == 4 && context.end_line == 6
        }));
    }

    #[test]
    fn outline_dense_yaml_retains_all_matches_across_results() {
        let file = "outline-dense.yaml";
        let source: String = (1..=1024).map(|n| format!("key{n}: value\n")).collect();
        let parsed = OutlineSource::new(file, &source);
        let first = SearchResult {
            file: file.to_string(),
            lines: (1, 512),
            node_type: "block_mapping".to_string(),
            matched_lines: Some((0..512).collect()),
            ..Default::default()
        };
        let second = SearchResult {
            lines: (513, 1024),
            ..first.clone()
        };
        let (lines, closing) = file_outline(&[&first, &second], &parsed, None);
        assert_eq!(
            lines,
            (1..=1024)
                .map(|line| (line, OutlineLineType::MatchedLine))
                .collect::<Vec<_>>()
        );
        assert!(closing.is_empty());
    }

    #[test]
    fn test_get_comment_prefix() {
        // Test C-style comment languages
        assert_eq!(get_comment_prefix("rs"), "//");
        assert_eq!(get_comment_prefix("c"), "//");
        assert_eq!(get_comment_prefix("cpp"), "//");
        assert_eq!(get_comment_prefix("java"), "//");
        assert_eq!(get_comment_prefix("js"), "//");
        assert_eq!(get_comment_prefix("ts"), "//");

        // Test Python-style comment languages
        assert_eq!(get_comment_prefix("py"), "#");
        assert_eq!(get_comment_prefix("rb"), "#");
        assert_eq!(get_comment_prefix("sh"), "#");
        assert_eq!(get_comment_prefix("bash"), "#");

        // Test QML (JS-style comments)
        assert_eq!(get_comment_prefix("qml"), "//");

        // Test default
        assert_eq!(get_comment_prefix("unknown"), "//");
    }

    #[test]
    fn test_extract_function_name() {
        assert_eq!(
            extract_function_name("fn calculate_score(items: &[i32]) -> i32 {"),
            "function calculate_score"
        );
        assert_eq!(
            extract_function_name("def process_data(self):"),
            "function process_data"
        );
        assert_eq!(
            extract_function_name("function doSomething() {"),
            "function doSomething"
        );
        assert_eq!(
            extract_function_name("public void methodName(int param) {"),
            "function void"
        ); // Fixed: takes first word after keyword
        assert_eq!(
            extract_function_name("  static calculateTotal() {"),
            "function calculateTotal"
        );

        // Test edge cases
        assert_eq!(
            extract_function_name("random line without function"),
            "function random"
        ); // Takes first alphabetic word
        assert_eq!(extract_function_name(""), "function");
    }

    #[test]
    fn test_extract_if_condition() {
        assert_eq!(
            extract_if_condition("if item_count > 5 {"),
            "if item_count > 5"
        );
        // Test actual output without making assumptions about exact truncation
        let result = extract_if_condition("  if (condition && other_condition) {");
        assert!(result.starts_with("if"));
        assert!(result.contains("condition"));

        let result2 =
            extract_if_condition("if very_long_condition_that_should_be_truncated_properly {");
        assert!(result2.starts_with("if"));
        assert!(result2.contains("...") || result2.len() <= 30);

        // Test edge case - returns just the keyword with trailing space
        let result = extract_if_condition("some line without if");
        assert!(result == "if" || result == "if ");
    }

    #[test]
    fn test_extract_for_condition() {
        assert_eq!(
            extract_for_condition("for item in items {"),
            "for item in items"
        );

        // Test actual output without making assumptions about exact truncation
        let result = extract_for_condition("  for (int i = 0; i < count; i++) {");
        assert!(result.starts_with("for"));
        assert!(result.contains("int"));

        let result2 = extract_for_condition(
            "for very_long_iterator_variable_name in very_long_collection_name {",
        );
        assert!(result2.starts_with("for"));
        assert!(result2.contains("...") || result2.len() <= 30);

        // Test edge case
        let result = extract_for_condition("some line without for");
        assert!(result == "for" || result == "for ");
    }

    #[test]
    fn test_extract_while_condition() {
        assert_eq!(
            extract_while_condition("while count > 0 {"),
            "while count > 0"
        );
        assert_eq!(
            extract_while_condition("  while (condition) {"),
            "while (condition)"
        );

        let result = extract_while_condition("while very_long_condition_expression_here {");
        assert!(result.starts_with("while"));
        assert!(result.contains("...") || result.len() <= 30);

        // Test edge case
        let result = extract_while_condition("some line without while");
        assert!(result == "while" || result == "while ");
    }

    #[test]
    fn test_extract_match_expression() {
        assert_eq!(
            extract_match_expression("match item.as_str() {"),
            "match item.as_str()"
        );
        assert_eq!(
            extract_match_expression("  match self.state {"),
            "match self.state"
        );

        let result =
            extract_match_expression("match very_long_expression_that_should_be_truncated {");
        assert!(result.starts_with("match"));
        assert!(result.contains("...") || result.len() <= 30);

        // Test edge case
        let result = extract_match_expression("some line without match");
        assert!(result == "match" || result == "match ");
    }

    #[test]
    fn test_extract_impl_target() {
        assert_eq!(extract_impl_target("impl MyStruct {"), "impl MyStruct");

        let result = extract_impl_target("  impl<T> GenericStruct<T> {");
        assert!(result.starts_with("impl"));
        assert!(result.contains("GenericStruct") || result.contains("Generic"));

        let result2 = extract_impl_target("impl VeryLongStructNameThatShouldBeTruncated {");
        assert!(result2.starts_with("impl"));
        assert!(result2.contains("...") || result2.len() <= 30);

        // Test edge case
        let result = extract_impl_target("some line without impl");
        assert!(result == "impl" || result == "impl ");
    }

    #[test]
    fn test_extract_struct_name() {
        assert_eq!(extract_struct_name("struct MyStruct {"), "struct MyStruct");
        assert_eq!(
            extract_struct_name("  struct GenericStruct<T> {"),
            "struct GenericStruct<T>"
        );
        assert_eq!(extract_struct_name("struct {"), "struct");
        assert_eq!(extract_struct_name("some line without struct"), "struct");
    }

    #[test]
    fn test_extract_context_text() {
        // Test function extraction
        assert_eq!(
            extract_context_text(
                "fn calculate_score(items: &[i32]) -> i32 {",
                "function_item"
            ),
            "function calculate_score"
        );

        // Test if condition extraction
        assert_eq!(
            extract_context_text("if item_count > 5 {", "if_expression"),
            "if item_count > 5"
        );

        // Test for loop extraction
        assert_eq!(
            extract_context_text("for item in items {", "for_expression"),
            "for item in items"
        );

        // Test while loop extraction
        assert_eq!(
            extract_context_text("while count > 0 {", "while_statement"),
            "while count > 0"
        );

        // Test match extraction
        assert_eq!(
            extract_context_text("match item.as_str() {", "match_expression"),
            "match item.as_str()"
        );

        // Test impl extraction
        assert_eq!(
            extract_context_text("impl MyStruct {", "impl_item"),
            "impl MyStruct"
        );

        // Test struct extraction
        assert_eq!(
            extract_context_text("struct MyStruct {", "struct_item"),
            "struct MyStruct"
        );

        // Test default extraction
        assert_eq!(
            extract_context_text(
                "some random code line that should be truncated properly",
                "unknown_type"
            ),
            "some random code line that sho..."
        );
    }

    #[test]
    fn test_extract_default_context() {
        assert_eq!(extract_default_context("short line"), "short line");
        assert_eq!(
            extract_default_context("this is a very long line that should definitely be truncated"),
            "this is a very long line that ..."
        );
        assert_eq!(extract_default_context(""), "");
    }

    #[test]
    fn test_create_file_content_cache() {
        use std::io::Write;
        use tempfile::NamedTempFile;

        // Create temporary test files
        let mut temp_file1 = NamedTempFile::new().expect("Failed to create temp file");
        let mut temp_file2 = NamedTempFile::new().expect("Failed to create temp file");

        let content1 = "fn test() {\n    println!(\"Hello\");\n}";
        let content2 = "class Test {\n    void run() {}\n}";

        temp_file1
            .write_all(content1.as_bytes())
            .expect("Failed to write to temp file");
        temp_file2
            .write_all(content2.as_bytes())
            .expect("Failed to write to temp file");

        // Create mock search results
        let result1 = SearchResult {
            file: temp_file1.path().to_string_lossy().to_string(),
            lines: (1, 3),
            node_type: "function".to_string(),
            code: "fn test() {\n    println!(\"Hello\");\n}".to_string(),
            symbol_signature: None,
            matched_by_filename: None,
            rank: None,
            score: None,
            tfidf_score: None,
            tfidf_rank: None,
            bm25_score: None,
            bm25_rank: None,
            combined_score_rank: None,
            new_score: None,
            hybrid2_rank: None,
            file_unique_terms: None,
            file_total_matches: None,
            file_match_rank: None,
            block_unique_terms: None,
            block_total_matches: None,
            parent_file_id: None,
            block_id: None,
            matched_lines: None,
            matched_keywords: None,
            tokenized_content: None,
            lsp_info: None,
            context_role: None,
            owner_resolution: None,
            deferred_reads: Default::default(),
            call_site: None,
            parent_context: None,
        };

        let result2 = SearchResult {
            file: temp_file2.path().to_string_lossy().to_string(),
            lines: (1, 3),
            node_type: "class".to_string(),
            code: "class Test {\n    void run() {}\n}".to_string(),
            symbol_signature: None,
            matched_by_filename: None,
            rank: None,
            score: None,
            tfidf_score: None,
            tfidf_rank: None,
            bm25_score: None,
            bm25_rank: None,
            combined_score_rank: None,
            new_score: None,
            hybrid2_rank: None,
            file_unique_terms: None,
            file_total_matches: None,
            file_match_rank: None,
            block_unique_terms: None,
            block_total_matches: None,
            parent_file_id: None,
            block_id: None,
            matched_lines: None,
            matched_keywords: None,
            tokenized_content: None,
            lsp_info: None,
            context_role: None,
            owner_resolution: None,
            deferred_reads: Default::default(),
            call_site: None,
            parent_context: None,
        };

        let results = vec![&result1, &result2];

        // Test cache creation
        let cache = create_file_content_cache(&results);

        // Verify cache contains both files
        assert_eq!(cache.len(), 2);

        // Verify content is correctly cached
        let path1 = PathBuf::from(&result1.file);
        let path2 = PathBuf::from(&result2.file);

        assert!(cache.contains_key(&path1));
        assert!(cache.contains_key(&path2));

        assert_eq!(cache.get(&path1).unwrap().as_ref(), content1);
        assert_eq!(cache.get(&path2).unwrap().as_ref(), content2);
    }

    #[test]
    fn test_is_test_code_block_rust() {
        assert!(is_test_code_block(
            "#[test]\nfn test_something() {}",
            "function_item"
        ));
        assert!(is_test_code_block("#[cfg(test)]\nmod tests {}", "module"));
        assert!(!is_test_code_block("fn main() {}", "function_item"));
    }

    #[test]
    fn test_is_test_code_block_python() {
        assert!(is_test_code_block(
            "def test_something():\n    pass",
            "function_definition"
        ));
        assert!(!is_test_code_block(
            "def something():\n    pass",
            "function_definition"
        ));
    }

    #[test]
    fn test_is_test_code_block_js() {
        assert!(is_test_code_block(
            "test('gamma', () => {})",
            "call_expression"
        ));
        assert!(is_test_code_block(
            "describe('suite', () => {})",
            "call_expression"
        ));
        assert!(is_test_code_block(
            "it('should work', () => {})",
            "call_expression"
        ));
        assert!(!is_test_code_block(
            "function quorumNumerator() public view returns (uint256) {\n    return history.latest();\n}",
            "function_definition"
        ));
    }

    #[test]
    fn test_is_test_code_block_go() {
        assert!(is_test_code_block(
            "func TestSomething(t *testing.T) {}",
            "function_definition"
        ));
        assert!(!is_test_code_block(
            "func Something() {}",
            "function_definition"
        ));
    }

    #[test]
    fn test_is_test_code_block_comment_with_test_function() {
        // Comment nodes that include an attached test function should be detected
        assert!(is_test_code_block(
            "# Verifies: REQ-001\ndef test_beta():\n    pass",
            "comment"
        ));
        assert!(is_test_code_block(
            "// Verifies: REQ-001\ntest('gamma', () => {})",
            "comment"
        ));
    }

    #[test]
    fn test_is_test_code_block_type_declarations_excluded() {
        // Type declarations should never be detected as test blocks
        assert!(!is_test_code_block(
            "type TestStruct struct{}",
            "type_declaration"
        ));
        assert!(!is_test_code_block(
            "// Verifies: REQ-001\npackage workflow\ntype Foo struct{}",
            "type_declaration"
        ));
    }

    #[test]
    fn test_is_test_code_block_plain_comment_not_test() {
        // A comment without test function code should not be detected as test
        assert!(!is_test_code_block(
            "// Verifies: REQ-001\n// Some regular comment",
            "comment"
        ));
    }

    // --- is_doc_file tests ---

    #[test]
    fn test_is_doc_file_markdown() {
        assert!(is_doc_file(Path::new("README.md")));
        assert!(is_doc_file(Path::new("docs/help/checks/code_mcdc.md")));
        assert!(is_doc_file(Path::new("project/doc/guide.rst")));
        assert!(is_doc_file(Path::new("notes.txt")));
    }

    #[test]
    fn test_is_doc_file_directories() {
        assert!(is_doc_file(Path::new("/repo/docs/api.md")));
        assert!(is_doc_file(Path::new("/repo/help/commands/mcdc.md")));
        assert!(is_doc_file(Path::new("/repo/.proof/evidence.md")));
    }

    #[test]
    fn test_is_doc_file_source_not_doc() {
        assert!(!is_doc_file(Path::new("src/main.rs")));
        assert!(!is_doc_file(Path::new("pkg/workflow/workflow_test.go")));
        assert!(!is_doc_file(Path::new("lib/utils.py")));
    }

    // --- is_fenced_example tests ---

    #[test]
    fn test_is_fenced_example() {
        assert!(is_fenced_example("fenced_code_block"));
        assert!(is_fenced_example("code_block"));
        assert!(is_fenced_example("indented_code_block"));
        assert!(!is_fenced_example("function_definition"));
        assert!(!is_fenced_example("comment"));
    }

    // --- classify_scope tests ---

    #[test]
    fn test_classify_scope_test() {
        assert_eq!(
            classify_scope("function_definition", "func TestFoo()", false, false, true),
            "test"
        );
    }

    #[test]
    fn test_classify_scope_example() {
        assert_eq!(
            classify_scope(
                "fenced_code_block",
                "```go\nfunc Test()```",
                true,
                true,
                false
            ),
            "example"
        );
    }

    #[test]
    fn test_classify_scope_doc() {
        assert_eq!(
            classify_scope("section", "# Overview", true, false, false),
            "doc"
        );
    }

    #[test]
    fn test_classify_scope_function() {
        assert_eq!(
            classify_scope("function_definition", "func foo()", false, false, false),
            "function"
        );
        assert_eq!(
            classify_scope("method_declaration", "void run()", false, false, false),
            "function"
        );
        assert_eq!(
            classify_scope("arrow_function", "() => {}", false, false, false),
            "function"
        );
    }

    #[test]
    fn test_classify_scope_declaration() {
        assert_eq!(
            classify_scope("type_declaration", "type Foo struct{}", false, false, false),
            "declaration"
        );
        assert_eq!(
            classify_scope("class_declaration", "class Foo {}", false, false, false),
            "declaration"
        );
        assert_eq!(
            classify_scope("struct_item", "struct Bar {}", false, false, false),
            "declaration"
        );
        assert_eq!(
            classify_scope(
                "interface_declaration",
                "interface IFoo {}",
                false,
                false,
                false
            ),
            "declaration"
        );
    }

    #[test]
    fn test_classify_scope_module() {
        assert_eq!(
            classify_scope("module", "mod foo;", false, false, false),
            "module"
        );
        assert_eq!(
            classify_scope("program", "#!/bin/bash", false, false, false),
            "module"
        );
    }

    #[test]
    fn test_classify_scope_comment_with_function() {
        assert_eq!(
            classify_scope(
                "comment",
                "// Verifies: REQ\nfunc TestFoo(t *testing.T) {}",
                false,
                false,
                false
            ),
            "function"
        );
    }

    #[test]
    fn test_classify_scope_comment_without_function() {
        assert_eq!(
            classify_scope(
                "comment",
                "// Verifies: REQ-001\npackage workflow",
                false,
                false,
                false
            ),
            "declaration"
        );
    }

    // --- extract_owner_symbol tests ---

    #[test]
    fn test_extract_owner_go_function() {
        assert_eq!(
            extract_owner_symbol(
                "func TestFormatNested(t *testing.T) {\n    t.Parallel()\n}",
                "function_definition"
            ),
            Some("TestFormatNested".to_string())
        );
    }

    #[test]
    fn test_extract_owner_go_method() {
        assert_eq!(
            extract_owner_symbol(
                "func (c *codeMCDCCoverageCheck) Run(ctx context.Context) error {",
                "function_definition"
            ),
            Some("Run".to_string())
        );
    }

    #[test]
    fn test_extract_owner_go_type() {
        assert_eq!(
            extract_owner_symbol("type codeMCDCCoverageCheck struct{}", "type_declaration"),
            Some("codeMCDCCoverageCheck".to_string())
        );
    }

    #[test]
    fn test_extract_owner_rust_function() {
        assert_eq!(
            extract_owner_symbol("#[test]\nfn test_something() {}", "function_item"),
            Some("test_something".to_string())
        );
    }

    #[test]
    fn test_extract_owner_rust_pub_fn() {
        assert_eq!(
            extract_owner_symbol(
                "pub fn calculate_score(items: &[i32]) -> i32 {}",
                "function_item"
            ),
            Some("calculate_score".to_string())
        );
    }

    #[test]
    fn test_extract_owner_python() {
        assert_eq!(
            extract_owner_symbol("def test_beta():\n    pass", "function_definition"),
            Some("test_beta".to_string())
        );
        assert_eq!(
            extract_owner_symbol("class TestSuite:\n    pass", "class_definition"),
            Some("TestSuite".to_string())
        );
    }

    #[test]
    fn test_extract_owner_js_function() {
        assert_eq!(
            extract_owner_symbol("function handleClick() {}", "function_declaration"),
            Some("handleClick".to_string())
        );
        assert_eq!(
            extract_owner_symbol("async function fetchData() {}", "function_declaration"),
            Some("fetchData".to_string())
        );
    }

    #[test]
    fn test_extract_owner_ts_method_and_exported_arrow() {
        assert_eq!(
            extract_owner_symbol(
                "  // Implements: SYS-REQ-424\n  async evaluatePolicy(input: string): Promise<boolean> {\n    return true;\n  }",
                "method_definition"
            ),
            Some("evaluatePolicy".to_string())
        );
        assert_eq!(
            extract_owner_symbol(
                "// Implements: SYS-REQ-425\nexport const normalizeDecision = (raw: string) => {\n  return raw.trim();\n};",
                "export_statement"
            ),
            Some("normalizeDecision".to_string())
        );
    }

    #[test]
    fn test_extract_owner_comment_with_function() {
        assert_eq!(
            extract_owner_symbol(
                "// Verifies: SYS-REQ-042\nfunc TestBeta(t *testing.T) {}",
                "comment"
            ),
            Some("TestBeta".to_string())
        );
    }

    #[test]
    fn test_extract_owner_doc_nodes_none() {
        assert_eq!(extract_owner_symbol("# Heading", "heading"), None);
        assert_eq!(extract_owner_symbol("Some text", "paragraph"), None);
    }

    // --- Integration: fenced code in docs should NOT get is_test ---

    #[test]
    fn test_fenced_code_in_docs_not_test() {
        // Simulates a fenced code block in markdown docs that contains test patterns
        let code = "```go\n// Verifies: SYS-REQ-985\nfunc TestShared(t *testing.T) {\n    t.Parallel()\n}\n```";
        let node_type = "fenced_code_block";
        let file = Path::new("docs/help/checks/code_mcdc_coverage.md");

        let doc = is_doc_file(file);
        let fenced = doc && is_fenced_example(node_type);
        let file_is_test = !doc && is_test_file(file);
        let code_is_test = !doc && !file_is_test && is_test_code_block(code, node_type);

        assert!(doc, "should be doc");
        assert!(fenced, "should be fenced example");
        assert!(!file_is_test, "doc should not be test file");
        assert!(!code_is_test, "doc code should not be test code");

        let scope = classify_scope(node_type, code, doc, fenced, false);
        assert_eq!(scope, "example");
    }

    #[test]
    fn test_real_test_file_gets_test_scope() {
        let code =
            "// Verifies: SYS-REQ-985\nfunc TestFormatNested(t *testing.T) {\n    t.Parallel()\n}";
        let node_type = "function_definition";
        let file = Path::new("pkg/workflow/workflow_code_mcdc_test.go");

        let doc = is_doc_file(file);
        let file_is_test = !doc && is_test_file(file);

        assert!(!doc);
        assert!(file_is_test);

        let scope = classify_scope(node_type, code, doc, false, true);
        assert_eq!(scope, "test");
    }

    #[test]
    fn test_implementation_file_gets_declaration_scope() {
        let code =
            "// Verifies: SW-REQ-166\npackage workflow\n\ntype codeMCDCCoverageCheck struct{}";
        let node_type = "type_declaration";
        let file = Path::new("pkg/workflow/workflow_code_mcdc.go");

        let doc = is_doc_file(file);
        let file_is_test = !doc && is_test_file(file);
        let code_is_test = !doc && !file_is_test && is_test_code_block(code, node_type);

        assert!(!doc);
        assert!(!file_is_test);
        assert!(!code_is_test);

        let scope = classify_scope(node_type, code, doc, false, false);
        assert_eq!(scope, "declaration");
    }
}
