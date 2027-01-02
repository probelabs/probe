use anyhow::{Context, Result};
use clap::CommandFactory;
use colored::*;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Instant;
use tracing_subscriber::EnvFilter;

#[macro_use]
mod cli_stdout;
mod cli;
mod grep;
mod line_search;
mod query_validator;

use cli::{Args, Commands};
use probe_code::{
    extract::{handle_extract_with_budget, ExtractMode, ExtractOptions, ExtractPolicy},
    lsp_integration::management::LspManager,
    search::{
        search_runner::{perform_probe_for_cli, resolve_session_id},
        SearchOptions,
    },
};

struct SearchParams {
    lines: cli::LineArgs,
    pattern: String,
    paths: Vec<PathBuf>,
    files_only: bool,
    ignore: Vec<String>,
    exclude_filenames: bool,
    reranker: String,
    frequency_search: bool,
    exact: bool,
    strict_elastic_syntax: bool,
    language: Option<String>,
    max_results: Option<usize>,
    max_bytes: Option<usize>,
    max_tokens: Option<usize>,
    allow_tests: bool,
    no_merge: bool,
    merge_threshold: Option<usize>,
    dry_run: bool,
    format: String,
    session: Option<String>,
    timeout: u64,
    question: Option<String>,
    no_gitignore: bool,
    verbose: bool,
    lsp: bool,
}

struct BenchmarkParams {
    bench: Option<String>,
    #[allow(dead_code)]
    sample_size: Option<usize>,
    #[allow(dead_code)]
    format: String,
    output: Option<String>,
    #[allow(dead_code)]
    compare: bool,
    #[allow(dead_code)]
    baseline: Option<String>,
    #[allow(dead_code)]
    fast: bool,
}

/// Apply configuration defaults to CLI arguments where not explicitly specified
fn apply_config_defaults(args: &mut Args, config: &probe_code::config::ResolvedConfig) {
    // Apply defaults to top-level args if not set
    if args.max_results.is_none() {
        args.max_results = config.search.max_results;
    }
    if args.max_bytes.is_none() {
        args.max_bytes = config.search.max_bytes;
    }
    if args.max_tokens.is_none() {
        args.max_tokens = config.search.max_tokens;
    }

    // Apply enable_lsp default if not explicitly set
    if !args.lsp && config.defaults.enable_lsp {
        args.lsp = true;
    }

    // Apply defaults to command-specific args
    if let Some(ref mut command) = args.command {
        match command {
            Commands::Search {
                max_results,
                max_bytes,
                max_tokens,
                allow_tests,
                no_gitignore,
                merge_threshold,
                format,
                lsp,
                reranker,
                frequency_search,
                ..
            } => {
                if max_results.is_none() {
                    *max_results = config.search.max_results;
                }
                if max_bytes.is_none() {
                    *max_bytes = config.search.max_bytes;
                }
                if max_tokens.is_none() {
                    *max_tokens = config.search.max_tokens;
                }
                if !*allow_tests {
                    *allow_tests = config.search.allow_tests;
                }
                if !*no_gitignore {
                    *no_gitignore = config.search.no_gitignore;
                }
                if merge_threshold.is_none() {
                    *merge_threshold = Some(config.search.merge_threshold);
                }
                if format == "color" {
                    // Only override if using default
                    *format = config.defaults.format.clone();
                }
                if !*lsp && config.defaults.enable_lsp {
                    *lsp = true;
                }
                if reranker == "bm25" {
                    // Only override if using default
                    *reranker = config.search.reranker.clone();
                }
                if *frequency_search && !config.search.frequency {
                    *frequency_search = false;
                }
            }
            Commands::Extract {
                definition: Some(_),
                ..
            } => {} // A definition read always uses explicit scope and output options.
            Commands::Extract {
                context_lines,
                allow_tests,
                format,
                lsp,
                include_stdlib,
                ..
            } => {
                if *context_lines == 0 {
                    // Only override if using default
                    *context_lines = config.extract.context_lines;
                }
                if !*allow_tests {
                    *allow_tests = config.extract.allow_tests;
                }
                if format == "color" {
                    // Only override if using default
                    *format = config.defaults.format.clone();
                }
                if !*lsp && config.defaults.enable_lsp {
                    *lsp = true;
                }
                if !*include_stdlib {
                    *include_stdlib = config.lsp.include_stdlib;
                }
            }
            Commands::Query {
                max_results,
                allow_tests,
                format,
                ..
            } => {
                if max_results.is_none() {
                    *max_results = config.query.max_results;
                }
                if !*allow_tests {
                    *allow_tests = config.query.allow_tests;
                }
                if format == "color" {
                    // Only override if using default
                    *format = config.defaults.format.clone();
                }
            }
            _ => {}
        }
    }
}

fn search_root(path: &std::path::Path) -> PathBuf {
    // Keep dependency expressions untouched until the search timeout is active.
    if !probe_code::path_safety::exists_no_follow(path) {
        return path.to_owned();
    }
    #[cfg(target_os = "windows")]
    if probe_code::path_safety::is_ci_environment() {
        return std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    }
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

const IGNORED_SEARCH: &str = "Search path contains an ignored directory component. No results.";

fn handle_search(mut params: SearchParams) -> Result<()> {
    if params.lines.active() {
        return line_search::run(&params, &params.lines);
    }
    // Validate query syntax if strict mode is enabled
    if params.strict_elastic_syntax {
        query_validator::validate_strict_elastic_syntax(&params.pattern)?;
    }

    // Filter each original argument before resolving ranked scopes.
    // Never redirect an empty selection to the working directory.
    if !params.paths.is_empty() {
        params
            .paths
            .retain(|p| !probe_code::search::file_list_cache::is_ignored_root(p));
        if params.paths.is_empty() {
            if matches!(params.format.as_str(), "json" | "xml") {
                probe_code::search::search_output::format_and_print_search_results(
                    &[],
                    false,
                    &params.format,
                    None,
                    None,
                    None,
                );
            } else if params.format == "outline-xml" {
                println!("<matches/>");
            } else if !params.files_only {
                println!("{IGNORED_SEARCH}");
            }
            return Ok(());
        }
    }
    let structured = matches!(params.format.as_str(), "json" | "xml" | "outline-xml");
    // Only an explicit CLI argument requests a replay. The environment may
    // already identify a session, in which case it would change page one.
    let resume = params
        .session
        .as_deref()
        .filter(|id| id.starts_with("new:"));
    let session = resolve_session_id(params.session.as_deref().filter(|_| resume.is_none()));
    if let Some(token) = resume {
        let suffix = &token[4..];
        anyhow::ensure!(suffix.len() == 16 && suffix.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid continuation. Copy the complete --session value from the previous page or restart with --session new.");
        anyhow::ensure!(
            session.is_none()
                && params.format == "outline"
                && !params.lsp
                && !params.files_only
                && !params.dry_run,
            "Repeat the original outline search with unchanged options and no PROBE_SESSION_ID."
        );
    }
    // Print version at the start for text-based formats
    if params.verbose && !structured {
        println!("Probe version: {}", probe_code::version::get_version());
    }

    let use_frequency = params.frequency_search;
    let mut heading = String::new();
    let file_list = params.files_only && !structured;

    if !structured && !file_list {
        println!("{} {}", "Pattern:".bold().green(), params.pattern);
    }
    // Preserve each positional argument. In particular a path containing a
    // space must never become two scopes, or vice versa.
    let mut paths: Vec<_> = params.paths.iter().map(|p| search_root(p)).collect();
    // Keep the requested arity until the runner validates and deduplicates
    // the resolved union. Repeated invalid roots still need a diagnostic.
    paths.sort();
    let (canonical_root, additional) = paths
        .split_first()
        .ok_or_else(|| anyhow::anyhow!("Missing search path"))?;
    if !structured {
        let display = paths
            .chunk_by(|left, right| left == right)
            .map(|group| group[0].display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        if !file_list {
            println!("{} {}", "Path:".bold().green(), display);
        }
        heading = format!("Pattern: {}\nPath: {display}\n", params.pattern);
    }

    // Show advanced options if they differ from defaults
    let mut advanced_options = Vec::<String>::new();
    if params.files_only {
        advanced_options.push("Files only".to_string());
    }
    if params.exclude_filenames {
        advanced_options.push("Exclude filenames".to_string());
    }
    if params.reranker != "hybrid" {
        advanced_options.push(format!("Reranker: {}", params.reranker));
    }
    if !use_frequency {
        advanced_options.push("Frequency search disabled".to_string());
    }
    if let Some(lang) = &params.language {
        advanced_options.push(format!("Language: {lang}"));
    }
    if params.allow_tests {
        advanced_options.push("Including tests".to_string());
    }
    if params.no_gitignore {
        advanced_options.push("Ignoring .gitignore".to_string());
    }
    if params.no_merge {
        advanced_options.push("No block merging".to_string());
    }
    if let Some(threshold) = params.merge_threshold {
        advanced_options.push(format!("Merge threshold: {threshold}"));
    }
    if params.dry_run {
        advanced_options.push("Dry run (file names and lines only)".to_string());
    }
    if let Some(session) = &params.session {
        advanced_options.push(format!("Session: {session}"));
    }

    // Show timeout if it's not the default value of 30 seconds
    if params.timeout != 30 {
        advanced_options.push(format!("Timeout: {} seconds", params.timeout));
    }

    if params.verbose && !advanced_options.is_empty() && !structured {
        println!(
            "{} {}",
            "Options:".bold().green(),
            advanced_options.join(", ")
        );
    }

    let start_time = Instant::now();

    // Create a vector with the pattern
    let query = vec![params.pattern.clone()];

    let mut search_options = SearchOptions {
        // Pass a normalized path so directory roots are always accepted.
        path: canonical_root,
        queries: &query,
        files_only: params.files_only,
        custom_ignores: &params.ignore,
        exclude_filenames: params.exclude_filenames,
        reranker: &params.reranker,
        frequency_search: use_frequency,
        exact: params.exact,
        language: params.language.as_deref(),
        max_results: params.max_results,
        max_bytes: params.max_bytes,
        max_tokens: params.max_tokens,
        allow_tests: params.allow_tests,
        no_merge: params.no_merge,
        merge_threshold: params.merge_threshold,
        dry_run: params.dry_run,
        session: session.as_deref(),
        timeout: params.timeout,
        question: params.question.as_deref(),
        no_gitignore: params.no_gitignore,
        lsp: params.lsp,
    };

    // Create the query plan regardless of whether we have results
    let query_plan = if search_options.queries.len() > 1 {
        // Join multiple queries with AND
        let combined_query = search_options.queries.join(" AND ");
        probe_code::search::query::create_query_plan(&combined_query, search_options.exact).ok()
    } else {
        probe_code::search::query::create_query_plan(
            &search_options.queries[0],
            search_options.exact,
        )
        .ok()
    };

    let resumed;
    if let Some(token) = resume {
        let original = perform_probe_for_cli(&search_options, &params.format, additional)?;
        resumed = original.resume_cli(query_plan.as_ref(), token, &heading, |output| {
            search_footer(&params, &search_options, &original, Some(output), false)
        })?;
        search_options.session = Some(&resumed);
        // Both passes share the caller's time budget, in whole seconds.
        search_options.timeout = params
            .timeout
            .saturating_sub(start_time.elapsed().as_secs());
        anyhow::ensure!(
            search_options.timeout > 0,
            "Search timed out while verifying the first page."
        );
    }

    let page = perform_probe_for_cli(&search_options, &params.format, additional)?;
    let limited_results = &page.results;
    let (shown_blocks, skipped_blocks) = page.blocks();

    // Calculate search time
    let duration = start_time.elapsed();

    if file_list {
        if !shown_blocks.is_empty() || !skipped_blocks.is_empty() {
            if params.verbose {
                println!("Search completed in {duration:.2?}");
            }
            return page.print_file_list(&heading);
        }
        // A large no-match query echo can itself exceed the whole budget.
        // Keep room for the session and the existing scope correction.
        if !params
            .max_tokens
            .is_some_and(|cap| cap >= 1024 && heading.len() > cap / 2)
        {
            print!("{heading}");
        }
    }
    if !structured {
        if let Some(id) = search_options.session {
            println!("Session ID: {id}");
        }
    }
    if shown_blocks.is_empty() {
        // Structured file inventories report omitted and unchecked counts
        // even when the caller requested zero paths.
        if params.max_results == Some(0)
            && (!structured || (params.format == "outline-xml" && !params.files_only))
        {
            if let Some(message) = page
                .direct_summary()
                .filter(|_| params.dry_run && !structured)
            {
                println!("{message}");
                return Ok(());
            }
            let hint = "The result limit is zero. Set --max-results to 1 or higher to see matches.";
            if params.format == "outline-xml" {
                println!("<matches><hint>{hint}</hint></matches>");
            } else {
                println!("{hint}");
            }
            return Ok(());
        }
        // For JSON and XML formats, still call format_and_print_search_results
        if structured {
            page.render(query_plan.as_ref());
        } else if let Some(message) = page.direct_summary().filter(|_| params.dry_run) {
            println!("{message}");
        } else {
            // Cache hits and budget skips can coexist. Only declare exhaustion
            // when no ranked match was held back by the current limits.
            let cached_skipped = limited_results.cached_blocks_skipped.unwrap_or(0);
            if cached_skipped > 0 && skipped_blocks.is_empty() {
                println!(
                    "{} {}",
                    "Filtered already-seen blocks (session deduplication):"
                        .yellow()
                        .bold(),
                    cached_skipped
                );
                println!();
                println!(
                    "{}",
                    "✓ All results retrieved for this query. No need to search again with this session.".green().bold()
                );
            } else if !skipped_blocks.is_empty() && params.format != "outline" {
                println!("Matches found, but none fit the search limits. Increase the limits or use --format outline for compact matches.");
            } else if !skipped_blocks.is_empty() && cached_skipped == 0 {
                // A budget skip is a terminal page for searchAll, not a failed query.
                println!("Matches skipped by search limits. No matching code blocks found within budget.");
                match page.omitted_match(query_plan.as_ref()) {
                    Some((_, Some(preview))) => println!("{preview}"),
                    hit => {
                        if params.max_tokens.is_some() && params.max_bytes.is_none() {
                            println!("No source fit the token budget.");
                        }
                        if let Some((location, _)) = hit {
                            println!("Use probe extract {location} for context.");
                        }
                    }
                }
            } else {
                println!("{}", "No results found.".yellow().bold());
                // The SDK recognizes these two consecutive status lines
                // to retry an empty adaptive page with its full budget.
                if !skipped_blocks.is_empty()
                    && params.format == "outline"
                    && params.max_tokens.is_some()
                    && params.max_bytes.is_none()
                    && params.max_results != Some(0)
                {
                    println!("No source fit the token budget.");
                }
                if cached_skipped == 0 && skipped_blocks.is_empty() && !search_options.dry_run {
                    let hint = page.scope_hint();
                    if let Some(hint) = hint {
                        println!("{hint}");
                    } else if !params.exact
                        && params.pattern.trim().starts_with("caller:")
                        && params.pattern.contains('#')
                    {
                        if let Some((_, name)) = params.pattern.trim().rsplit_once('#') {
                            println!("No direct calls resolved in scope. For re-exports or indirect uses try probe search 'caller:{name}'.");
                        }
                    } else if params.exact && params.pattern.trim().contains(char::is_whitespace) {
                        println!("--exact matched your whole query as one literal phrase. Omit --exact to search the words separately.");
                    } else if params.exact {
                        println!("For identifier splitting and stemming, retry with exact=false.");
                    }
                }
            }
            if cached_skipped > 0 && !skipped_blocks.is_empty() {
                println!("Matches were skipped. Increase the search limits and retry with the same session.");
            }
            if params.verbose {
                println!();
                println!("Search completed in {duration:.2?}");
            }
        }
    } else {
        // For non-JSON/XML formats, print search time (only if verbose)
        if params.verbose && !structured {
            println!("Search completed in {duration:.2?}");
            println!();
        }

        let footer = |output: Option<&probe_code::search::search_output::RenderedOutline>,
                      failed| {
            search_footer(&params, &search_options, &page, output, failed)
        };
        let mut rendered =
            page.render_cli_page(query_plan.as_ref(), &heading, |p| footer(Some(p), false));
        let mut tail = rendered
            .as_mut()
            .and_then(|p| p.cli_footer.take())
            .unwrap_or_else(|| footer(rendered.as_ref(), false));
        if let (Some(rendered), Some(id)) = (rendered, search_options.session) {
            flush_stdout();
            if let Err(e) = rendered.commit(id, &params.pattern) {
                eprintln!("Error caching displayed results: {e}");
                tail = footer(None, true);
            }
        }
        print!("{tail}");
    }

    Ok(())
}

fn search_footer(
    params: &SearchParams,
    search_options: &SearchOptions<'_>,
    page: &probe_code::search::search_runner::SearchPage<'_>,
    rendered: Option<&probe_code::search::search_output::RenderedOutline>,
    failed_to_save: bool,
) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    macro_rules! output {
        ($($arg:tt)*) => { writeln!(out, $($arg)*).unwrap() };
    }
    let structured = matches!(params.format.as_str(), "json" | "xml" | "outline-xml");
    let limited_results = &page.results;
    let (shown_blocks, skipped_blocks) = page.blocks();
    let continuation = rendered.and_then(|outline| outline.continuation());

    let omitted_literals = page.unlisted_exact_matches()
        || rendered.is_some_and(|output| output.omitted_quoted_matches(page));
    let stalled =
        page.quoted_outline() && rendered.is_some_and(|output| !output.showed_match(shown_blocks));
    let has_follow_up = rendered.is_some_and(|page| page.has_follow_up);
    // The renderer can exhaust the page after the ranker admitted all
    // remaining blocks. Only suggest a repeat if a hit made progress.
    let omitted_section = search_options.session.is_some()
        && !params.exact
        && !page.quoted_outline()
        && rendered
            .is_some_and(|output| output.omitted_section && output.showed_match(shown_blocks));
    let completed = rendered
        .map(|p| p.completed_skips.clone())
        .unwrap_or_default();
    let remaining = skipped_blocks
        .iter()
        .enumerate()
        .filter_map(|(i, hit)| (!completed.contains(&i)).then_some(hit));
    // Don't print skipped files info for JSON/XML/outline-xml formats (they include it in structured output)
    let files_not_processed = limited_results.files_skipped_early_termination.unwrap_or(0);
    if params.format == "outline"
        && !shown_blocks.is_empty()
        && !params.files_only
        && !params.dry_run
    {
        if let Some(hint) = page.macro_hint() {
            output!("{hint}");
        }
    }
    if params.format == "outline"
        && !params.exact
        && !params.files_only
        && !params.dry_run
        && !shown_blocks.is_empty()
        && params.pattern.trim().starts_with("caller:")
        && params.pattern.contains('#')
    {
        if let Some(summary) = page.direct_summary() {
            output!("{summary}");
        }
        output!("Static direct calls only. Use probe extract FILE:LINE for enclosing code.");
    }
    if params.format == "outline"
        && (omitted_literals || (files_not_processed > 0 && completed.is_empty()))
        && !params.files_only
        && !params.dry_run
        && !params.lsp
        && !has_follow_up
        && !failed_to_save
        && skipped_blocks.len() == completed.len()
    {
        let notice = if omitted_literals {
            if params.exact {
                "More exact matches omitted.".to_owned()
            } else if params.pattern.trim().starts_with("caller:") && params.pattern.contains('#') {
                "More direct calls omitted.".to_owned()
            } else {
                "More quoted matches omitted.".to_owned()
            }
        } else if params.exact || page.quoted_outline() {
            // An early stop leaves candidate files unchecked. It cannot
            // establish how many matching source lines are still there.
            format!("Search stopped with {files_not_processed} unchecked files.")
        } else {
            format!("Skipped files due to limits: {files_not_processed} (unchecked).")
        };
        if stalled {
            output!("{notice} Increase --max-tokens to show the omitted source.");
        } else if let Some(token) = &continuation {
            output!("{notice} For the next page, repeat with --session {token}");
        } else if search_options.session.is_some() {
            output!(
                "{notice} For the next page, repeat with the returned session ID (--session <ID>)."
            );
        } else {
            output!("{notice} Narrow the search or increase the budget.");
        }
    }
    // A direct page can hit the source budget after reporting its
    // remaining calls. One continuation instruction covers both limits.
    if omitted_section
        && page.direct_summary().is_none()
        && params.format == "outline"
        && !params.dry_run
        && !params.files_only
        && !params.lsp
        && !has_follow_up
        && !failed_to_save
        && skipped_blocks.is_empty()
        && files_not_processed == 0
    {
        output!("More matches omitted by the outline budget. Repeat with the returned session ID (--session <ID>).");
    }
    if !structured
        && (skipped_blocks.len() > completed.len()
            || (!completed.is_empty() && files_not_processed > 0))
    {
        if let Some(limits) = &limited_results.limits_applied {
            output!();
            output!("{}", "Limits applied:".yellow().bold());
            let implementation_page = limits.max_results != search_options.max_results;
            if let Some(max_results) = search_options.max_results {
                output!("  {} {max_results}", "Max results:".yellow());
            }
            if implementation_page {
                if page.scoped_page() {
                    output!("  Full identifier matches ranked first. Additional matches deferred.");
                } else if params.pattern.trim().starts_with("caller:") {
                    output!("  Matching callers shown first. Additional matches deferred.");
                } else {
                    output!("  Implementation matches shown first. Additional matches deferred.");
                }
            }
            if let Some(max_bytes) = limits.max_bytes {
                output!("  {} {max_bytes}", "Max bytes:".yellow());
            }
            if let Some(max_tokens) = limits.max_tokens {
                output!("  {} {max_tokens}", "Max tokens:".yellow());
            }

            output!();

            // One source file can contribute multiple skipped blocks.
            let results_skipped = skipped_blocks.len() - completed.len();
            let omitted = remaining
                .clone()
                .map(|hit| hit.file.as_str())
                .collect::<HashSet<_>>();
            let total_skipped = omitted.len() + files_not_processed;
            // A file can contribute blocks to both the page and its tail.
            let partial = shown_blocks
                .iter()
                .any(|hit| omitted.contains(hit.file.as_str()));
            let label = if page.unlisted_exact_matches() {
                "Files with omitted matches (lower bound):"
            } else if partial {
                "Files with omitted matches:"
            } else {
                "Skipped files due to limits:"
            };
            output!("{} {}", label.yellow().bold(), total_skipped);

            // In a live session a concrete candidate is more useful
            // than repeating its file in a list of aggregate counts.
            let preview = if completed.is_empty()
                && search_options.session.is_some()
                && !failed_to_save
                && !has_follow_up
                && !params.files_only
                && !params.dry_run
                && !params.exact
            {
                probe_code::search::search_output::next_page_preview(
                    shown_blocks,
                    skipped_blocks,
                    limits,
                    search_options.path,
                )
            } else {
                None
            };
            // The SDK forwards this CLI footer. Both clients need the ID
            // printed above, including when the first request used "new".
            let resume = "repeat with the session ID above (--session <ID>).";
            if let Some(candidate) = &preview {
                output!("Skipped definition {candidate}. For more matches, {resume}");
            } else if results_skipped > 0 {
                if !partial {
                    output!();
                    output!("{}", "Remaining files not shown:".yellow());
                }

                // Group skipped files by file path and aggregate match counts
                let mut file_matches: HashMap<String, (HashSet<String>, usize)> = HashMap::new();

                let cwd = std::env::current_dir().ok();
                let mut relative_paths = HashMap::new();
                for skipped in remaining.clone() {
                    let relative_path =
                        relative_paths
                            .entry(skipped.file.as_str())
                            .or_insert_with(|| {
                                cwd.as_ref()
                                    .and_then(|dir| {
                                        let abs = std::fs::canonicalize(&skipped.file).ok()?;
                                        Some(
                                            abs.strip_prefix(dir)
                                                .ok()?
                                                .to_string_lossy()
                                                .into_owned(),
                                        )
                                    })
                                    .unwrap_or_else(|| skipped.file.clone())
                            });
                    let entry = file_matches.entry(relative_path.clone()).or_default();

                    // Count unique terms (unique matches)
                    if let Some(keywords) = &skipped.matched_keywords {
                        for keyword in keywords {
                            entry.0.insert(keyword.clone());
                        }
                    }

                    // Count total matches (all occurrences)
                    entry.1 += 1;
                }

                // Convert to sorted vec for consistent display
                let mut file_list: Vec<(String, usize, usize)> = file_matches
                    .into_iter()
                    .map(|(path, (unique, total))| (path, unique.len(), total))
                    .collect();

                // Sort by unique matches (descending), then by total matches (descending)
                file_list.sort_by(|a, b| b.1.cmp(&a.1).then(b.2.cmp(&a.2)).then(a.0.cmp(&b.0)));

                file_list.truncate(5);
                let omitted = total_skipped.saturating_sub(file_list.len());
                for (file_path, unique_matches, total_matches) in file_list {
                    output!("  {file_path} ({unique_matches} terms, {total_matches} blocks)");
                }
                if files_not_processed > 0 {
                    output!("  … and {omitted} more files ({files_not_processed} unchecked)");
                } else if omitted > 0 {
                    output!("  … and {omitted} more files");
                }
            }

            // A targeted extract explains one definition. It cannot
            // retrieve deferred matches in other parts of a scoped search.
            if total_skipped > 0
                && (!has_follow_up || page.scoped_page() && remaining.clone().next().is_some())
                && preview.is_none()
            {
                if search_options.session.is_some() {
                    // A limit alone is not evidence that another page
                    // will help. Recommend only a distinct implementation
                    // or a skipped match adding a previously unseen term.
                    let adds_evidence = remaining.clone().any(|hit| {
                        matches!(
                            hit.context_role,
                            Some(
                                probe_code::models::ContextRole::Primary
                                    | probe_code::models::ContextRole::Focused
                                    | probe_code::models::ContextRole::Candidate
                                    | probe_code::models::ContextRole::CandidateOutline
                            )
                        ) || hit.matched_keywords.iter().flatten().any(|word| {
                            !shown_blocks.iter().any(|shown| {
                                shown.matched_keywords.iter().flatten().any(|w| w == word)
                            })
                        })
                    });
                    if failed_to_save {
                        output!("Could not save this page. Use extract on a listed file or search it directly.");
                    } else if page.oversized_literals() {
                        output!("Literal matches exceed this page budget. For uses, search the same name with exact=true.");
                    } else if implementation_page {
                        output!("For deferred matches, {resume}");
                    } else if adds_evidence && limited_results.results.is_empty() {
                        output!("For distinct matches, increase the token budget and {resume}");
                    } else if adds_evidence {
                        output!("For distinct matches, {resume}");
                    } else if !params.files_only
                        && !params.dry_run
                        && (partial
                            || params.exact
                            // A later file can contain verified calls even if
                            // it contributes no additional search terms.
                            || (!shown_blocks.is_empty()
                                && remaining.clone().any(|hit| page.has_receiver_call(hit))))
                    {
                        output!("For other occurrences, {resume}");
                    }
                } else if implementation_page
                    && !(page.scoped_page() && continuation.is_some())
                    && search_options.max_results.is_none()
                    && files_not_processed == 0
                    && !params.pattern.trim().starts_with("caller:")
                {
                    output!("For more matches, rerun with an explicit --max-results count. If code still does not fit, increase --max-tokens.");
                } else if let Some(token) =
                    continuation.filter(|_| results_skipped > 0 && !page.oversized_literals())
                {
                    if partial {
                        output!("Results limited. For one range, use probe extract --bounded-lines file:start-end. For the next page, repeat with --session {token}");
                    } else {
                        output!(
                            "Results limited. For the next page, repeat with --session {token}"
                        );
                    }
                } else if partial && !params.files_only && !params.dry_run {
                    output!("Results limited. For one range, use probe extract --bounded-lines file:start-end. To page through matches, restart with --session new.");
                } else {
                    output!("Results limited. Narrow the query or increase the result budget.");
                }
            }

            // Show breakdown in debug mode
            if std::env::var("PROBE_DEBUG").is_ok() && total_skipped > 0 {
                if results_skipped > 0 {
                    eprintln!(
                        "  {} {}",
                        "Results skipped after processing:".yellow(),
                        results_skipped
                    );
                }
                if files_not_processed > 0 {
                    eprintln!(
                        "  {} {}",
                        "Files not processed (early termination):".yellow(),
                        files_not_processed
                    );
                }
            }
        }
    }

    // Display information about cached blocks (when there are still results to show)
    if let Some(cached_skipped) = limited_results.cached_blocks_skipped {
        if !structured && cached_skipped > 0 {
            output!();
            output!(
                "{} {}",
                "Filtered already-seen blocks (session deduplication):"
                    .yellow()
                    .bold(),
                cached_skipped
            );
        }
    }
    out
}

fn handle_benchmark(params: BenchmarkParams) -> Result<()> {
    use std::process::Command;

    println!("{}", "Running performance benchmarks...".bold().green());

    let bench_type = params.bench.as_deref().unwrap_or("all");

    // Build the cargo bench command
    let mut cmd = Command::new("cargo");
    cmd.arg("bench");

    // Add specific benchmark if requested
    match bench_type {
        "search" => {
            cmd.arg("--bench").arg("search_benchmarks");
        }
        "timing" => {
            cmd.arg("--bench").arg("timing_benchmarks");
        }
        "parsing" => {
            cmd.arg("--bench").arg("parsing_benchmarks");
        }
        "all" => {
            // Run all benchmarks (default)
        }
        _ => {
            eprintln!("Unknown benchmark type: {bench_type}");
            return Ok(());
        }
    }

    // Add criterion options after --
    let criterion_args: Vec<String> = Vec::new();

    // Note: Criterion benchmarks don't support --sample-size from command line
    // Sample size is configured in the benchmark code itself

    // For now, keep it simple and just run the benchmarks
    // Advanced features like baseline comparison can be added later

    if !criterion_args.is_empty() {
        cmd.arg("--");
        cmd.args(criterion_args);
    }

    // Execute the benchmark
    let output = cmd.output()?;

    if !output.status.success() {
        eprintln!("Benchmark failed:");
        eprintln!("{}", String::from_utf8_lossy(&output.stderr));
        return Ok(());
    }

    // Print benchmark output
    println!("{}", String::from_utf8_lossy(&output.stdout));

    // Save output to file if requested
    if let Some(output_file) = &params.output {
        use std::fs;
        fs::write(output_file, &output.stdout)?;
        println!("Benchmark results saved to: {output_file}");
    }

    println!();
    println!("{}", "Benchmark completed successfully!".bold().green());
    println!(
        "Results are also available in: {}",
        "target/criterion/".yellow()
    );

    Ok(())
}

fn stdout_error(err: std::io::Error) -> ! {
    use std::io::{self, Write};
    if err.kind() == io::ErrorKind::BrokenPipe {
        // An early reader such as head has all it needs.
        std::process::exit(0);
    }
    let _ = writeln!(io::stderr(), "Error writing stdout: {err}");
    std::process::exit(1);
}

fn flush_stdout() {
    use std::io::{self, Write};
    if let Err(err) = io::stdout().flush() {
        stdout_error(err);
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    run().await?;
    if probe_code::CLI_STDOUT_ERROR.get().is_some() {
        flush_stdout();
    }
    Ok(())
}

async fn run() -> Result<()> {
    // Parse CLI arguments first so we can decide whether to initialize a global
    // tracing subscriber here or let the embedded daemon install its own layers.
    // This avoids clobbering the daemon's in‑memory log layer.
    let mut args = Args::parse_cli()?;

    if matches!(
        args.command,
        None | Some(
            Commands::Search { .. }
                | Commands::Related { .. }
                | Commands::Extract { .. }
                | Commands::Symbols { .. }
                | Commands::Query { .. }
        )
    ) {
        let _ = probe_code::CLI_STDOUT_ERROR.set(stdout_error);
    }

    // Decide if this process is going to run the embedded daemon in foreground.
    // When true, skip installing a global subscriber here so the daemon can
    // attach its memory/persistent layers and expose logs via `probe lsp logs`.
    use probe_code::lsp_integration::LspSubcommands;
    let is_daemon_foreground = matches!(&args.command,
        Some(Commands::Lsp { subcommand: LspSubcommands::Start { foreground, .. } }) if *foreground
    );

    if !is_daemon_foreground {
        // Initialize logging from RUST_LOG (or fallback to info). Use try_init to avoid double init.
        let _ = tracing_subscriber::fmt()
            .with_env_filter(
                EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
            )
            .with_target(true)
            .with_writer(std::io::stderr)
            .try_init();
    }
    // Set CI/Windows safety guards BEFORE any config/filesystem operations
    // This prevents stack overflow from junction point cycles on Windows CI
    #[cfg(target_os = "windows")]
    {
        if std::env::var("CI").is_ok() {
            // Disable project config discovery to avoid junction traversal
            std::env::set_var("PROBE_SKIP_PROJECT_CONFIG", "1");
            // Disable parent .gitignore discovery to avoid climbing into junction cycles
            std::env::set_var("PROBE_NO_GITIGNORE", "1");
        }
    }

    // Load global configuration
    let config = probe_code::config::get_config();

    // Args already parsed above; apply config defaults now (CLI flags win)

    // Apply config defaults to CLI args where not specified
    apply_config_defaults(&mut args, config);

    // Set/clear global autostart guard to prevent unwanted LSP daemon spawning
    // Only disable autostart for specific LSP subcommands that could cause recursion
    let _should_disable_autostart = match &args.command {
        Some(Commands::Lsp { subcommand }) => {
            use probe_code::lsp_integration::LspSubcommands;
            // Only these specific commands should disable autostart to prevent recursion
            // Note: Shutdown should NOT disable autostart as it needs to connect first
            // Note: Restart should NOT disable autostart as it needs to start a new daemon
            matches!(subcommand, LspSubcommands::Start { .. })
        }
        _ => false, // Never disable autostart for regular commands - let daemon handle lazy init
    } || config.lsp.disable_autostart; // Also check config setting

    // No more eager LSP initialization - let the daemon handle cache-first approach
    // The daemon will:
    // 1. Check cache first (fast, <100ms)
    // 2. Only initialize LSP servers on cache miss
    // 3. Auto-start daemon if needed during actual LSP operations

    match args.command {
        Some(Commands::Related {
            query,
            root,
            max_tokens,
            after_stdin,
            shared_only,
            graph_files,
            graph_file,
        }) => {
            use std::io::Read;
            let prior = if after_stdin {
                const LIMIT: u64 = 2 * 1024 * 1024;
                let mut bytes = Vec::new();
                std::io::stdin().take(LIMIT + 1).read_to_end(&mut bytes)?;
                anyhow::ensure!(bytes.len() as u64 <= LIMIT, "Prior responses exceed 2 MiB");
                let replies: Vec<String> = serde_json::from_slice(&bytes)
                    .context("Expected a JSON array of earlier text replies")?;
                anyhow::ensure!(
                    (1..=8).contains(&replies.len()),
                    "Expected one to eight replies"
                );
                replies
            } else {
                Vec::new()
            };
            use probe_code::search::context_graph::{file_view, related_page};
            let page = related_page(&query, &root, max_tokens, &prior, shared_only)?;
            if page.source.is_empty() && probe_code::search::file_list_cache::is_ignored_root(&root)
            {
                println!("{IGNORED_SEARCH}");
                return Ok(());
            }
            let view = |text: String| {
                if graph_files || !graph_file.is_empty() {
                    file_view(&query, &text, max_tokens, &graph_file)
                } else {
                    Ok(text)
                }
            };
            if graph_files {
                print!("{}", view(page.full())?);
            } else {
                // A projected file can exist only in the expanded reply.
                // In that case the smaller layouts cannot serve as fallbacks.
                let mut layouts = Vec::new();
                let mut error = None;
                for body in [Some(page.source), page.with_owners, page.with_calls]
                    .into_iter()
                    .flatten()
                {
                    match view(body) {
                        Ok(s) if layouts.last() != Some(&s) => layouts.push(s),
                        Ok(_) => {}
                        Err(e) => error = Some(e),
                    }
                }
                if layouts.is_empty() {
                    return Err(error.expect("at least one graph layout was projected"));
                }
                if std::env::var("PROBE_GRAPH_FORMAT").as_deref() == Ok("alternatives-v1") {
                    // Older clients can only process the first two variants.
                    if std::env::var("PROBE_GRAPH_CALLS").as_deref() != Ok("1") {
                        layouts.truncate(2);
                    }
                    while layouts.len() > 1 {
                        let encoded = serde_json::to_string(&layouts)?;
                        if encoded.len() <= 512 * 1024 {
                            print!("{encoded}");
                            return Ok(());
                        }
                        layouts.pop();
                    }
                }
                print!("{}", layouts.last().unwrap());
            }
        }
        // When no subcommand provided and no pattern, show help
        None if args.pattern.is_none() || args.pattern.as_ref().unwrap().is_empty() => {
            Args::command().print_help()?;
            return Ok(());
        }
        // When no subcommand but pattern is provided, fallback to search mode
        None => {
            // Use provided pattern
            let pattern = args.pattern.unwrap();

            // Use provided paths or default to current directory
            let paths = if args.paths.is_empty() {
                vec![std::path::PathBuf::from(".")]
            } else {
                args.paths
            };

            handle_search(SearchParams {
                lines: Default::default(),
                pattern,
                paths,
                files_only: args.files_only,
                ignore: args.ignore,
                exclude_filenames: args.exclude_filenames,
                reranker: args.reranker,
                frequency_search: args.frequency_search,
                exact: args.exact,
                strict_elastic_syntax: false, // Default to false for the no-subcommand case
                language: None,               // Default to None for the no-subcommand case
                max_results: args.max_results,
                max_bytes: args.max_bytes,
                max_tokens: args.max_tokens,
                allow_tests: args.allow_tests,
                no_merge: args.no_merge,
                merge_threshold: args.merge_threshold,
                dry_run: args.dry_run,
                format: args.format,
                session: args.session,
                timeout: args.timeout,
                question: args.question,
                no_gitignore: args.no_gitignore
                    || std::env::var("PROBE_NO_GITIGNORE")
                        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                        .unwrap_or(false),
                verbose: false,
                lsp: args.lsp,
            })?
        }
        Some(Commands::Search {
            graph: _,
            graph_files: _,
            graph_file: _,
            lines,
            pattern,
            paths,
            files_only,
            ignore,
            exclude_filenames,
            reranker,
            frequency_search,
            exact,
            strict_elastic_syntax,
            language,
            max_results,
            max_bytes,
            max_tokens,
            allow_tests,
            no_merge,
            merge_threshold,
            dry_run,
            format,
            session,
            timeout,
            question,
            no_gitignore,
            lsp,
        }) => handle_search(SearchParams {
            lines,
            pattern,
            paths,
            files_only,
            ignore,
            exclude_filenames,
            reranker,
            frequency_search,
            exact,
            strict_elastic_syntax,
            language,
            max_results,
            max_bytes,
            max_tokens,
            allow_tests,
            no_merge,
            merge_threshold,
            dry_run,
            format,
            session,
            timeout: timeout.unwrap_or(config.defaults.timeout),
            question,
            no_gitignore: no_gitignore
                || std::env::var("PROBE_NO_GITIGNORE")
                    .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                    .unwrap_or(false),
            verbose: false,
            lsp,
        })?,
        Some(Commands::Extract {
            files,
            definition,
            exact_lines,
            bounded_lines,
            skip_missing,
            keep_going,
            max_tokens,
            ignore,
            context_lines,
            format,
            from_clipboard,
            input_file,
            to_clipboard,
            dry_run,
            diff,
            allow_tests,
            keep_input,
            prompt,
            instructions,
            no_gitignore,
            lsp,
            include_stdlib: _,
        }) => {
            if let Some(name) = definition {
                return probe_code::extract::definition::run(
                    &files,
                    &name,
                    &format,
                    &ignore,
                    allow_tests,
                    max_tokens,
                )
                .await;
            }
            let options = ExtractOptions {
                files,
                custom_ignores: ignore,
                context_lines,
                format,
                from_clipboard,
                input_file,
                to_clipboard,
                dry_run,
                diff,
                allow_tests,
                keep_input,
                prompt: prompt.map(|p| {
                    probe_code::extract::PromptTemplate::from_str(&p).unwrap_or_else(|e| {
                        eprintln!("Warning: {e}");
                        probe_code::extract::PromptTemplate::Engineer
                    })
                }),
                instructions,
                no_gitignore: no_gitignore
                    || std::env::var("PROBE_NO_GITIGNORE")
                        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                        .unwrap_or(false),
                lsp,
            };
            let mode = if bounded_lines {
                ExtractMode::Bounded
            } else if exact_lines {
                ExtractMode::Exact
            } else {
                ExtractMode::Syntax
            };
            let policy = if keep_going {
                ExtractPolicy::KeepGoing
            } else if skip_missing {
                ExtractPolicy::SkipMissing
            } else {
                ExtractPolicy::Strict
            };
            handle_extract_with_budget(options, mode, policy, max_tokens)?;
        }
        Some(Commands::Symbols {
            files,
            format,
            allow_tests,
            strict,
            text_extensions,
        }) => probe_code::extract::symbols::handle_symbols(
            files,
            &format,
            probe_code::extract::symbols::SymbolOptions {
                allow_tests,
                strict,
                text_extensions,
            },
        )?,
        Some(Commands::Query {
            pattern,
            path,
            language,
            ignore,
            allow_tests,
            max_results,
            with_context,
            strict,
            text_extensions,
            format,
            no_gitignore,
        }) => probe_code::query::handle_query(
            &pattern,
            &path,
            language.as_deref().map(|lang| {
                // Normalize language aliases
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
            }),
            &ignore,
            allow_tests,
            max_results,
            &format,
            no_gitignore || std::env::var("PROBE_NO_GITIGNORE").unwrap_or_default() == "1",
            with_context,
            strict,
            text_extensions,
        )?,
        Some(Commands::Benchmark {
            bench,
            sample_size,
            format,
            output,
            compare,
            baseline,
            fast,
        }) => handle_benchmark(BenchmarkParams {
            bench,
            sample_size,
            format,
            output,
            compare,
            baseline,
            fast,
        })?,

        Some(Commands::Grep {
            pattern,
            paths,
            ignore_case,
            line_number,
            count,
            files_with_matches,
            files_without_match,
            invert_match,
            before_context,
            after_context,
            context,
            ignore,
            no_gitignore,
            color,
            max_count,
        }) => grep::handle_grep(grep::GrepParams {
            pattern,
            paths,
            ignore_case,
            line_number,
            count,
            files_with_matches,
            files_without_match,
            invert_match,
            before_context,
            after_context,
            context,
            ignore,
            no_gitignore: no_gitignore
                || std::env::var("PROBE_NO_GITIGNORE").unwrap_or_default() == "1",
            color,
            max_count,
        })?,

        Some(Commands::Lsp { subcommand }) => {
            // Delegate to LSP manager for actual subcommand handling. Avoid doing
            // extra readiness work here so each subcommand can control connection
            // behavior (auto-start, timeouts, formats, etc.).
            LspManager::handle_command(&subcommand, "terminal").await?;
        }
        Some(Commands::Config { subcommand }) => {
            handle_config_command(&subcommand)?;
        }
    }

    Ok(())
}

fn handle_config_command(subcommand: &cli::ConfigSubcommands) -> Result<()> {
    use cli::ConfigSubcommands;

    match subcommand {
        ConfigSubcommands::Show { format } => {
            let config = probe_code::config::get_config();

            match format.as_str() {
                "json" => {
                    println!("{}", config.to_json_string()?);
                }
                "env" => {
                    // Show as environment variables
                    println!("# Probe configuration as environment variables");
                    println!("# Set these in your shell to override config file settings");
                    println!();
                    println!("# General settings");
                    println!(
                        "export PROBE_DEBUG={}",
                        if config.defaults.debug { "1" } else { "0" }
                    );
                    println!("export PROBE_LOG_LEVEL={}", config.defaults.log_level);
                    println!(
                        "export PROBE_ENABLE_LSP={}",
                        if config.defaults.enable_lsp {
                            "true"
                        } else {
                            "false"
                        }
                    );
                    println!("export PROBE_FORMAT={}", config.defaults.format);
                    println!("export PROBE_TIMEOUT={}", config.defaults.timeout);
                    println!();
                    println!("# Search settings");
                    if let Some(max) = config.search.max_results {
                        println!("export PROBE_MAX_RESULTS={max}");
                    }
                    if let Some(max) = config.search.max_tokens {
                        println!("export PROBE_MAX_TOKENS={max}");
                    }
                    if let Some(max) = config.search.max_bytes {
                        println!("export PROBE_MAX_BYTES={max}");
                    }
                    println!(
                        "export PROBE_SEARCH_FREQUENCY={}",
                        if config.search.frequency {
                            "true"
                        } else {
                            "false"
                        }
                    );
                    println!("export PROBE_SEARCH_RERANKER={}", config.search.reranker);
                    println!(
                        "export PROBE_SEARCH_MERGE_THRESHOLD={}",
                        config.search.merge_threshold
                    );
                    println!(
                        "export PROBE_ALLOW_TESTS={}",
                        if config.search.allow_tests {
                            "true"
                        } else {
                            "false"
                        }
                    );
                    println!(
                        "export PROBE_NO_GITIGNORE={}",
                        if config.search.no_gitignore {
                            "true"
                        } else {
                            "false"
                        }
                    );
                    println!();
                    println!("# Extract settings");
                    println!(
                        "export PROBE_EXTRACT_CONTEXT_LINES={}",
                        config.extract.context_lines
                    );
                    println!();
                    println!("# LSP settings");
                    println!(
                        "export PROBE_LSP_INCLUDE_STDLIB={}",
                        if config.lsp.include_stdlib {
                            "true"
                        } else {
                            "false"
                        }
                    );
                    if let Some(ref path) = config.lsp.socket_path {
                        println!("export PROBE_LSP_SOCKET_PATH={path}");
                    }
                    println!(
                        "export PROBE_LSP_WORKSPACE_CACHE_MAX={}",
                        config.lsp.workspace_cache.max_open_caches
                    );
                    println!(
                        "export PROBE_LSP_WORKSPACE_CACHE_SIZE_MB={}",
                        config.lsp.workspace_cache.size_mb_per_workspace
                    );
                    println!(
                        "export PROBE_LSP_WORKSPACE_LOOKUP_DEPTH={}",
                        config.lsp.workspace_cache.lookup_depth
                    );
                    if let Some(ref dir) = config.lsp.workspace_cache.base_dir {
                        println!("export PROBE_LSP_WORKSPACE_CACHE_DIR={dir}");
                    }
                    println!();
                    println!("# Performance settings");
                    println!(
                        "export PROBE_TREE_CACHE_SIZE={}",
                        config.performance.tree_cache_size
                    );
                    println!(
                        "export PROBE_OPTIMIZE_BLOCKS={}",
                        if config.performance.optimize_blocks {
                            "1"
                        } else {
                            "0"
                        }
                    );
                    println!();
                    println!("# Indexing settings");
                    println!(
                        "export PROBE_INDEXING_ENABLED={}",
                        if config.indexing.enabled {
                            "true"
                        } else {
                            "false"
                        }
                    );
                    println!(
                        "export PROBE_INDEXING_AUTO_INDEX={}",
                        if config.indexing.auto_index {
                            "true"
                        } else {
                            "false"
                        }
                    );
                    println!(
                        "export PROBE_INDEXING_WATCH_FILES={}",
                        if config.indexing.watch_files {
                            "true"
                        } else {
                            "false"
                        }
                    );
                    println!(
                        "export PROBE_INDEXING_DEFAULT_DEPTH={}",
                        config.indexing.default_depth
                    );
                    println!(
                        "export PROBE_INDEXING_MAX_WORKERS={}",
                        config.indexing.max_workers
                    );
                    println!(
                        "export PROBE_INDEXING_MEMORY_BUDGET_MB={}",
                        config.indexing.memory_budget_mb
                    );
                }
                _ => {
                    eprintln!("Unknown format: {format}");
                }
            }
        }
        ConfigSubcommands::Validate { file } => {
            let config_path = if let Some(path) = file {
                std::path::PathBuf::from(path)
            } else {
                // Use default config path with robust cross-platform support
                if let Some(home_dir) = dirs::home_dir() {
                    home_dir.join(".probe").join("settings.json")
                } else {
                    // Fallback to environment variables if dirs crate fails
                    #[cfg(target_os = "windows")]
                    {
                        let userprofile = std::env::var("USERPROFILE")
                            .unwrap_or_else(|_| "C:\\Users\\Default".to_string());
                        std::path::PathBuf::from(userprofile)
                            .join(".probe")
                            .join("settings.json")
                    }
                    #[cfg(not(target_os = "windows"))]
                    {
                        let home = std::env::var("HOME").unwrap_or_else(|_| "~".to_string());
                        std::path::PathBuf::from(home)
                            .join(".probe")
                            .join("settings.json")
                    }
                }
            };

            if !config_path.exists() {
                eprintln!("Config file not found: {}", config_path.display());
                return Ok(());
            }

            let contents = std::fs::read_to_string(&config_path)
                .context(format!("Failed to read config file: {config_path:?}"))?;

            // Parse as ProbeConfig (with Options) for validation
            match serde_json::from_str::<probe_code::config::ProbeConfig>(&contents) {
                Ok(config) => {
                    // Also validate the values
                    config.validate()?;
                    println!("✓ Configuration is valid");
                }
                Err(e) => {
                    eprintln!("✗ Configuration is invalid: {e}");
                    std::process::exit(1);
                }
            }
        }
        ConfigSubcommands::Set {
            key,
            value,
            scope,
            force,
        } => {
            probe_code::config::config_ops::set_config_value(key, value, scope, *force)?;
        }
        ConfigSubcommands::Get { key, show_source } => {
            probe_code::config::config_ops::get_config_value(key, *show_source)?;
        }
        ConfigSubcommands::Reset { scope, force } => {
            probe_code::config::config_ops::reset_config(scope, *force)?;
        }
    }

    Ok(())
}
// Test comment
