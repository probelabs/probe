//! Extract command functionality for extracting code blocks from files.
//!
//! This module provides functions for extracting code blocks from files based on file paths
//! and optional line numbers. When a line number is specified, it uses tree-sitter to find
//! the closest suitable parent node (function, struct, class, etc.) for that line.

pub mod definition;
mod file_paths;
mod formatter;
mod outline_diff_formatter;
mod processor;
mod prompts;
mod ranges;
pub(crate) use ranges::{can_suggest, suggested_path};
pub mod symbol_finder;
pub mod symbols;
mod target_issues;
use target_issues::{Issue, Kind};

// Re-export public functions
#[allow(unused_imports)]
pub use file_paths::{
    extract_file_paths_from_git_diff, extract_file_paths_from_text, is_git_diff_format,
    parse_file_with_line,
};
#[allow(unused_imports)]
pub use formatter::{
    format_and_print_extraction_results, format_extraction_dry_run, format_extraction_results,
};
#[allow(unused_imports)]
pub use processor::process_file_for_extraction as process_file_for_extraction_multi;
#[allow(unused_imports)]
pub use prompts::PromptTemplate;

use anyhow::{anyhow, Result};
use probe_code::extract::file_paths::FilePathInfo;
use probe_code::models::SearchResult;
pub use ranges::{ExtractMode, Policy as ExtractPolicy};
use std::io::{IsTerminal, Read};
use std::ops::Deref;
#[allow(unused_imports)]
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct ExtractionResultCompat {
    primary: SearchResult,
    all: Vec<SearchResult>,
}

impl Deref for ExtractionResultCompat {
    type Target = SearchResult;

    fn deref(&self) -> &Self::Target {
        &self.primary
    }
}

impl IntoIterator for ExtractionResultCompat {
    type Item = SearchResult;
    type IntoIter = std::vec::IntoIter<SearchResult>;

    fn into_iter(self) -> Self::IntoIter {
        self.all.into_iter()
    }
}

/// Backward-compatible extraction API used by integration tests.
///
/// This keeps the legacy signature (`lsp` flag + single-result return) while
/// delegating to the multi-result processor implementation.
#[allow(clippy::too_many_arguments)]
pub fn process_file_for_extraction(
    path: &std::path::Path,
    start_line: Option<usize>,
    end_line: Option<usize>,
    symbol: Option<&str>,
    allow_tests: bool,
    context_lines: usize,
    specific_lines: Option<&std::collections::HashSet<usize>>,
    symbols: bool,
    _lsp: bool,
) -> Result<ExtractionResultCompat> {
    let results = processor::process_file_for_extraction(
        path,
        start_line,
        end_line,
        symbol,
        allow_tests,
        context_lines,
        specific_lines,
        symbols,
    )?;
    let primary = results.first().cloned().ok_or_else(|| {
        if symbol.is_none() && (start_line.is_some() || specific_lines.is_some()) {
            anyhow!("Cannot extract lines from an empty file: {path:?}")
        } else {
            anyhow!("No extraction results for {:?}", path)
        }
    })?;
    Ok(ExtractionResultCompat {
        primary,
        all: results,
    })
}

/// Options for the extract command
pub struct ExtractOptions {
    /// Files to extract from
    pub files: Vec<String>,
    /// Custom patterns to ignore
    pub custom_ignores: Vec<String>,
    /// Number of context lines to include
    pub context_lines: usize,
    /// Output format
    pub format: String,
    /// Whether to read from clipboard
    pub from_clipboard: bool,
    /// Path to input file to read from
    pub input_file: Option<String>,
    /// Whether to write to clipboard
    pub to_clipboard: bool,
    /// Whether to perform a dry run
    pub dry_run: bool,
    /// Whether to parse input as git diff format
    pub diff: bool,
    /// Whether to allow test files and test code blocks
    pub allow_tests: bool,
    /// Whether to keep and display the original input content
    pub keep_input: bool,
    /// Optional prompt template for LLM models
    pub prompt: Option<prompts::PromptTemplate>,
    /// Optional user instructions for LLM models
    pub instructions: Option<String>,
    /// Whether to ignore .gitignore files
    pub no_gitignore: bool,
    /// Whether to include LSP-based enrichment data (compatibility field).
    #[allow(dead_code)]
    pub lsp: bool,
}

/// Handle the extract command
pub fn handle_extract(options: ExtractOptions) -> Result<()> {
    handle_extract_with_ranges(options, false)
}

/// Use explicit file:start-end coordinates for a targeted follow-up.
/// Keep the existing AST expansion for regular extracts and library callers.
pub fn handle_extract_with_ranges(options: ExtractOptions, exact_lines: bool) -> Result<()> {
    handle_extract_with_mode(
        options,
        if exact_lines {
            ExtractMode::Exact
        } else {
            ExtractMode::Syntax
        },
    )
}

pub fn handle_extract_with_mode(options: ExtractOptions, mode: ExtractMode) -> Result<()> {
    handle_extract_with_budget(options, mode, ExtractPolicy::Strict, None)
}

/// Only explicit bounded reads can opt in to reporting missing files alongside results.
pub fn handle_bounded_extract_skipping_missing(options: ExtractOptions) -> Result<()> {
    handle_extract_with_budget(
        options,
        ExtractMode::Bounded,
        ExtractPolicy::SkipMissing,
        None,
    )
}

/// Return valid bounded ranges and report recoverable per-target omissions.
pub fn handle_bounded_extract_keep_going(options: ExtractOptions) -> Result<()> {
    handle_extract_with_budget(
        options,
        ExtractMode::Bounded,
        ExtractPolicy::KeepGoing,
        None,
    )
}

/// Check the final batch against an optional source-token budget before any
/// output. Preserve the public ExtractOptions struct and unlimited entry points.
pub fn handle_extract_with_budget(
    mut options: ExtractOptions,
    mode: ExtractMode,
    policy: ExtractPolicy,
    max_tokens: Option<std::num::NonZeroUsize>,
) -> Result<()> {
    use arboard::Clipboard;
    use colored::*;

    anyhow::ensure!(
        mode == ExtractMode::Bounded || policy == ExtractPolicy::Strict,
        "Only bounded reads may skip targets"
    );
    // These modes can include extra source from outside the selected blocks.
    anyhow::ensure!(
        max_tokens.is_none() || !options.lsp,
        "extract --max-tokens cannot include LSP references. Remove --lsp and set PROBE_ENABLE_LSP=0 if enabled by configuration."
    );
    anyhow::ensure!(
        max_tokens.is_none() || (!options.keep_input && options.format != "outline-diff"),
        "extract --max-tokens cannot include --keep-input or outline-diff. Use ordinary source output without these options."
    );
    let limit = max_tokens.filter(|_| !options.dry_run);
    if options.format == "outline-xml" {
        options.format = "xml".into();
    }

    // A failed literal batch should leave stdout empty.
    let show_version = options.format != "json" && options.format != "xml";
    // Delay even the human-readable header until we know the entire batch fits.
    let start = || {
        if show_version && mode == ExtractMode::Syntax {
            println!("Probe version: {}", crate::version::get_version());
            if options.from_clipboard {
                println!("{}", "Reading from clipboard...".bold().blue());
            } else if let Some(path) = &options.input_file {
                println!("{}", format!("Reading from file: {path}...").bold().blue());
            } else if options.files.is_empty() && !std::io::stdin().is_terminal() {
                println!("{}", "Reading from stdin...".bold().blue());
            }
        }
    };
    if limit.is_none() {
        start();
    }

    // Check if debug mode is enabled
    let debug_mode = std::env::var("DEBUG").unwrap_or_default() == "1";

    if debug_mode {
        eprintln!("\n[DEBUG] ===== Extract Command Started =====");
        eprintln!("[DEBUG] Files to process: {files:?}", files = options.files);
        eprintln!(
            "[DEBUG] Custom ignores: {custom_ignores:?}",
            custom_ignores = options.custom_ignores
        );
        eprintln!(
            "[DEBUG] Context lines: {context_lines}",
            context_lines = options.context_lines
        );
        eprintln!("[DEBUG] Output format: {format}", format = options.format);
        eprintln!(
            "[DEBUG] Read from clipboard: {from_clipboard}",
            from_clipboard = options.from_clipboard
        );
        eprintln!(
            "[DEBUG] Write to clipboard: {to_clipboard}",
            to_clipboard = options.to_clipboard
        );
        eprintln!("[DEBUG] Dry run: {dry_run}", dry_run = options.dry_run);
        eprintln!("[DEBUG] Parse as git diff: {diff}", diff = options.diff);
        eprintln!(
            "[DEBUG] Allow tests: {allow_tests}",
            allow_tests = options.allow_tests
        );
        eprintln!(
            "[DEBUG] Prompt template: {prompt:?}",
            prompt = options.prompt
        );
        eprintln!(
            "[DEBUG] Instructions: {instructions:?}",
            instructions = options.instructions
        );
    }

    let _ignores = file_paths::IgnoreScope::enter(&options.custom_ignores, options.no_gitignore);

    let mut file_paths: Vec<FilePathInfo> = Vec::new();

    // Store the original input if the keep_input flag is set
    let mut original_input: Option<String> = None;

    // Explicit ranges must not pass through the free-text/glob parser,
    // syntax expansion or nested-block deduplication. Validate the entire
    // batch before writing anything and retain the caller's target order.
    if mode != ExtractMode::Syntax {
        let batch = ranges::read(&options, mode, policy)?;
        if let Some(limit) = limit {
            formatter::check_source_budget(&batch.results, limit)?;
        }
        // Agents need the omission receipt at the very start, before any source.
        if show_version && (policy != ranges::Policy::KeepGoing || batch.issues.is_empty()) {
            println!("Probe version: {}", crate::version::get_version());
        }
        let input = options.keep_input.then(|| options.files.join(" "));
        let prompt = options
            .prompt
            .as_ref()
            .map(|p| p.get_content())
            .transpose()?;
        return finish(
            &options,
            batch.results,
            Vec::new(),
            input,
            prompt,
            &batch.eof,
            &batch.issues,
            debug_mode,
        );
    }

    if options.from_clipboard {
        // Read from clipboard
        let mut clipboard = Clipboard::new()?;
        let buffer = clipboard.get_text()?;

        // Store the original input if keep_input is true
        if options.keep_input {
            original_input = Some(buffer.clone());
            if debug_mode {
                eprintln!(
                    "[DEBUG] Stored original clipboard input: {} bytes",
                    original_input.as_ref().map_or(0, |s| s.len())
                );
            }
        }

        if debug_mode {
            eprintln!(
                "[DEBUG] Reading from clipboard, content length: {} bytes",
                buffer.len()
            );
        }

        // Auto-detect git diff format or use explicit flag
        let is_diff_format = options.diff || is_git_diff_format(&buffer);

        if is_diff_format {
            // Parse as git diff format
            if debug_mode {
                eprintln!("[DEBUG] Parsing clipboard content as git diff format");
            }

            // Store the diff buffer for outline-diff format (needs raw diff text)
            if !options.dry_run && options.format == "outline-diff" && original_input.is_none() {
                original_input = Some(buffer.clone());
            }

            file_paths = extract_file_paths_from_git_diff(&buffer, options.allow_tests);
        } else {
            // Parse as regular text
            file_paths = file_paths::extract_file_paths_from_text(&buffer, options.allow_tests);
        }

        if debug_mode {
            eprintln!(
                "[DEBUG] Extracted {} file paths from clipboard",
                file_paths.len()
            );
            for (path, start, end, symbol, lines) in &file_paths {
                eprintln!(
                    "[DEBUG]   - {:?} (lines: {:?}-{:?}, symbol: {:?}, specific lines: {:?})",
                    path,
                    start,
                    end,
                    symbol,
                    lines.as_ref().map(|l| l.len())
                );
            }
        }

        if file_paths.is_empty() {
            if options.format != "json" && options.format != "xml" {
                println!("{}", "No file paths found in clipboard.".yellow().bold());
            }
            return Ok(());
        }
    } else if let Some(input_file_path) = &options.input_file {
        // Read from input file
        // Check if the file exists
        let input_path = std::path::Path::new(input_file_path);
        if !input_path.exists() {
            return Err(anyhow::anyhow!(
                "Input file does not exist: {}",
                input_file_path
            ));
        }

        // Read the file content
        let buffer = std::fs::read_to_string(input_path)?;

        // Store the original input if keep_input is true
        if options.keep_input {
            original_input = Some(buffer.clone());
            if debug_mode {
                eprintln!(
                    "[DEBUG] Stored original file input: {} bytes",
                    original_input.as_ref().map_or(0, |s| s.len())
                );
            }
        }

        if debug_mode {
            eprintln!(
                "[DEBUG] Reading from file, content length: {} bytes",
                buffer.len()
            );
        }

        // Auto-detect git diff format or use explicit flag
        let is_diff_format = options.diff || is_git_diff_format(&buffer);

        if is_diff_format {
            // Parse as git diff format
            if debug_mode {
                eprintln!("[DEBUG] Parsing file content as git diff format");
            }

            // Store the diff buffer for outline-diff format (needs raw diff text)
            if !options.dry_run && options.format == "outline-diff" && original_input.is_none() {
                original_input = Some(buffer.clone());
            }

            file_paths = extract_file_paths_from_git_diff(&buffer, options.allow_tests);
        } else {
            // Parse as regular text
            file_paths = file_paths::extract_file_paths_from_text(&buffer, options.allow_tests);
        }

        if debug_mode {
            eprintln!(
                "[DEBUG] Extracted {} file paths from input file",
                file_paths.len()
            );
            for (path, start, end, symbol, lines) in &file_paths {
                eprintln!(
                    "[DEBUG]   - {:?} (lines: {:?}-{:?}, symbol: {:?}, specific lines: {:?})",
                    path,
                    start,
                    end,
                    symbol,
                    lines.as_ref().map(|l| l.len())
                );
            }
        }

        if file_paths.is_empty() {
            if options.format != "json" && options.format != "xml" {
                println!(
                    "{}",
                    format!("No file paths found in input file: {input_file_path}")
                        .yellow()
                        .bold()
                );
            }
            return Ok(());
        }
    } else if options.files.is_empty() {
        // Check if stdin is available (not a terminal)
        let is_stdin_available = !std::io::stdin().is_terminal();

        if is_stdin_available {
            // Read from stdin
            let mut buffer = String::new();
            std::io::stdin().read_to_string(&mut buffer)?;

            // Store the original input if keep_input is true
            if options.keep_input {
                original_input = Some(buffer.clone());
                if debug_mode {
                    eprintln!(
                        "[DEBUG] Stored original stdin input: {} bytes",
                        original_input.as_ref().map_or(0, |s| s.len())
                    );
                }
            }

            if debug_mode {
                eprintln!(
                    "[DEBUG] Reading from stdin, content length: {} bytes",
                    buffer.len()
                );
            }

            // Auto-detect git diff format or use explicit flag
            let is_diff_format = options.diff || is_git_diff_format(&buffer);

            if is_diff_format {
                // Parse as git diff format
                if debug_mode {
                    eprintln!("[DEBUG] Parsing stdin content as git diff format");
                }

                // Store the diff buffer for outline-diff format (needs raw diff text)
                if !options.dry_run && options.format == "outline-diff" && original_input.is_none()
                {
                    original_input = Some(buffer.clone());
                }

                file_paths = extract_file_paths_from_git_diff(&buffer, options.allow_tests);
            } else {
                // Parse as regular text
                file_paths = file_paths::extract_file_paths_from_text(&buffer, options.allow_tests);
            }
        } else {
            // No arguments and no stdin, show help
            if options.format != "json" && options.format != "xml" {
                println!(
                    "{}",
                    "No files specified and no stdin input detected."
                        .yellow()
                        .bold()
                );
                println!("{}", "Use --help for usage information.".blue());
            }
            return Ok(());
        }

        if debug_mode {
            eprintln!(
                "[DEBUG] Extracted {} file paths from stdin",
                file_paths.len()
            );
            for (path, start, end, symbol, lines) in &file_paths {
                eprintln!(
                    "[DEBUG]   - {:?} (lines: {:?}-{:?}, symbol: {:?}, specific lines: {:?})",
                    path,
                    start,
                    end,
                    symbol,
                    lines.as_ref().map(|l| l.len())
                );
            }
        }

        if file_paths.is_empty() {
            if options.format != "json" && options.format != "xml" {
                println!("{}", "No file paths found in stdin.".yellow().bold());
            }
            return Ok(());
        }
    } else {
        // Parse command-line arguments
        if debug_mode {
            eprintln!("[DEBUG] Parsing command-line arguments");
        }

        // Store the original input if keep_input is true
        if options.keep_input {
            original_input = Some(options.files.join(" "));
            if debug_mode {
                eprintln!(
                    "[DEBUG] Stored original command-line input: {}",
                    original_input.as_ref().unwrap_or(&String::new())
                );
            }
        }

        for file in &options.files {
            if debug_mode {
                eprintln!("[DEBUG] Parsing file argument: {file}");
            }

            let paths = file_paths::parse_file_with_line(file, options.allow_tests);

            if debug_mode {
                eprintln!(
                    "[DEBUG] Parsed {} paths from argument '{}'",
                    paths.len(),
                    file
                );
                for (path, start, end, symbol, lines) in &paths {
                    eprintln!(
                        "[DEBUG]   - {:?} (lines: {:?}-{:?}, symbol: {:?}, specific lines: {:?})",
                        path,
                        start,
                        end,
                        symbol,
                        lines.as_ref().map(|l| l.len())
                    );
                }
            }

            file_paths.extend(paths);
        }
    }

    // Pasted locations and explicit syntax targets bypass directory walking.
    // Check the same paths and ignore rules as a literal read before showing
    // file names or starting worker threads. Reuse checks for repeated spans.
    let mut included = std::collections::HashMap::new();
    let mut rules = ranges::RuleCache::for_batch(file_paths.len());
    file_paths.retain(|(path, ..)| {
        *included.entry(path.clone()).or_insert_with(|| {
            // Keep missing targets on the existing I/O error path.
            !path.exists()
                || ranges::checked_path_in_batch(
                    path,
                    options.allow_tests,
                    options.no_gitignore,
                    &options.custom_ignores,
                    &mut rules,
                )
                .is_ok()
        })
    });

    // Process prompt template and instructions if provided
    let system_prompt = if let Some(prompt_template) = &options.prompt {
        if debug_mode {
            eprintln!("[DEBUG] Processing prompt template: {prompt_template:?}");
        }
        match prompt_template.get_content() {
            Ok(content) => {
                if debug_mode {
                    eprintln!(
                        "[DEBUG] Loaded prompt template content ({} bytes)",
                        content.len()
                    );
                }
                Some(content)
            }
            Err(e) => {
                eprintln!(
                    "{text}",
                    text = format!("Error loading prompt template: {e}").red()
                );
                if debug_mode {
                    eprintln!("[DEBUG] Error loading prompt template: {e}");
                }
                None
            }
        }
    } else {
        None
    };

    // Rayon collects an indexed iterator in request order, regardless of which
    // file finishes first. A single selector can return several definitions.
    use rayon::prelude::*;
    let verify_lines = std::env::var("PROBE_EXTRACT_VERIFY_LINES").as_deref() == Ok("1");
    let (batches, partial): (Vec<_>, Vec<_>) = file_paths
        .par_iter()
        .map(|(path, start, end, symbol, specific_lines)| {
            let mut fragment = Vec::new();
            let result = processor::process_with_boundaries(
                path,
                *start,
                *end,
                symbol.as_deref(),
                options.allow_tests,
                options.context_lines,
                specific_lines.as_ref(),
                false,
                verify_lines.then_some(&mut fragment),
            );
            (result, fragment)
        })
        .unzip();

    let require_start = std::env::var("PROBE_EXTRACT_REQUIRE_START").as_deref() == Ok("1");
    let statuses: Vec<_> = file_paths
        .iter()
        .zip(&batches)
        .map(|(target, batch)| match batch {
            Ok(family) => target_issues::classify(target, family, require_start),
            Err(_) => Some(Kind::ReadError),
        })
        .collect();
    let print_targets = || {
        if !show_version {
            return;
        }
        println!("{text}", text = "Files to extract:".bold().green());

        for (((path, start_line, end_line, symbol, lines), status), fragment) in
            file_paths.iter().zip(&statuses).zip(&partial)
        {
            if let (Some(start), Some(end)) = (start_line, end_line) {
                print!(
                    "  {path} (lines {start}-{end})",
                    path = path.display(),
                    start = start,
                    end = end
                );
            } else if let Some(line_num) = start_line {
                print!(
                    "  {path} (line {line_num})",
                    path = path.display(),
                    line_num = line_num
                );
            } else if let Some(sym) = symbol {
                print!("  {path} (symbol: {sym})", path = path.display());
            } else if let Some(lines_set) = lines {
                print!(
                    "  {path} (specific lines: {count} lines)",
                    path = path.display(),
                    count = lines_set.len()
                );
            } else {
                print!("  {path}", path = path.display());
            }
            if let Some(kind) = status {
                print!(" [{}]", kind.message());
            }
            if !fragment.is_empty() {
                let lines = fragment
                    .iter()
                    .map(usize::to_string)
                    .collect::<Vec<_>>()
                    .join(",");
                print!(" [Partial source lines {lines}. Read full lines for line edits.]");
            }
            println!();
        }

        if options.context_lines > 0 {
            println!(
                "Context lines: {context_lines}",
                context_lines = options.context_lines
            );
        }

        if options.dry_run {
            println!(
                "{text}",
                text = "Dry run (locations and matching symbols)".yellow()
            );
        }

        println!("Format: {format}", format = options.format);
        println!();
    };
    if limit.is_none() {
        print_targets();
    }

    let mut results = Vec::new();
    let mut errors = Vec::new();
    let mut issues = Vec::new();
    let mut requests = Vec::new();
    for (id, ((target, batch), status)) in file_paths
        .iter()
        .zip(batches)
        .zip(statuses.iter().copied())
        .enumerate()
    {
        let path = &target.0;
        if let Some(kind) = status {
            issues.push(Issue::new(target, kind));
            if kind == Kind::OutsideFile {
                continue;
            }
        }
        match batch {
            Ok(mut family) => {
                family.sort_by_key(|result| result.lines);
                if debug_mode {
                    eprintln!("[DEBUG] Extracted {} result(s) from {path:?}", family.len());
                    for result in &family {
                        eprintln!("[DEBUG] Extracted lines: {:?}", result.lines);
                        eprintln!("[DEBUG] Node type: {}", result.node_type);
                        eprintln!("[DEBUG] Code length: {} bytes", result.code.len());
                        if limit.is_none() && !options.dry_run {
                            eprintln!(
                                "[DEBUG] Estimated tokens: {}",
                                formatter::extraction_tokens(std::slice::from_ref(result), false).0
                            );
                        }
                    }
                }
                requests.resize(results.len() + family.len(), id);
                results.extend(family);
            }
            Err(e) => {
                let message = format!("Error processing file {path:?}: {e}");
                if debug_mode {
                    eprintln!("[DEBUG] Error: {message}");
                }
                if options.format != "json" && options.format != "xml" {
                    eprintln!("{}", message.red());
                }
                errors.push(message);
            }
        }
    }

    if debug_mode {
        eprintln!("[DEBUG] Before deduplication: {} results", results.len());
    }
    retain_outermost(&mut results, &requests, &file_paths);
    if let Some(limit) = limit {
        formatter::check_source_budget(&results, limit)?;
        start();
        print_targets();
    }
    if debug_mode {
        eprintln!("[DEBUG] After deduplication: {} results", results.len());
    }

    finish(
        &options,
        results,
        errors,
        original_input,
        system_prompt,
        &[],
        &issues,
        debug_mode,
    )
}

/// Symbol nodes may cover only part of their first and last lines. Without
/// byte offsets, only strictly interior lines are guaranteed to be covered.
/// Line-based reads, on the other hand, contain both boundary rows in full.
fn retain_outermost(results: &mut Vec<SearchResult>, requests: &[usize], targets: &[FilePathInfo]) {
    if results.len() < 2 {
        return;
    }
    // Visit enclosing spans first, preserving request order within a span.
    let mut order: Vec<_> = (0..results.len()).collect();
    order.sort_by_key(|&i| {
        let r = &results[i];
        (&r.file, r.lines.0, std::cmp::Reverse(r.lines.1))
    });
    let mut keep = vec![false; results.len()];
    let mut equivalent = Vec::new();
    for file in order.chunk_by(|&i, &j| results[i].file == results[j].file) {
        let mut whole_end = None;
        let mut furthest: Option<&SearchResult> = None;
        for start in file.chunk_by(|&i, &j| results[i].lines.0 == results[j].lines.0) {
            let earlier = furthest;
            for span in start.chunk_by(|&i, &j| results[i].lines.1 == results[j].lines.1) {
                let end = results[span[0]].lines.1;
                if whole_end.is_some_and(|last| end <= last)
                    || earlier.is_some_and(|outer| end < outer.lines.1)
                {
                    continue;
                }
                if furthest.is_none_or(|outer| end > outer.lines.1) {
                    furthest = Some(&results[span[0]]);
                }
                // Read-only AST matches have no editable signature, but may
                // still cover only part of a line shared with another target.
                if let Some(&whole) = span.iter().find(|&&i| {
                    targets[requests[i]].3.is_none()
                        || matches!(results[i].node_type.as_str(), "text_search" | "file")
                }) {
                    whole_end = Some(end);
                    // Keep the literal indentation and the qualified selector if
                    // both targets refer to the same declaration. Never label a
                    // line containing several declarations as one of them.
                    let symbol = span.iter().copied().find(|&i| {
                        results[i].symbol_signature.is_some()
                            && results[i]
                                .code
                                .trim()
                                .lines()
                                .eq(results[whole].code.trim().lines())
                    });
                    if let Some(i) = symbol {
                        equivalent.push((whole, i));
                        keep[whole.min(i)] = true;
                    } else {
                        keep[whole] = true;
                    }
                } else {
                    // A class and its last method can end together. Only elide
                    // the method when its source really is the enclosing tail.
                    let mut seen = std::collections::HashMap::new();
                    for &i in span {
                        let r = &results[i];
                        let tail = earlier.is_some_and(|outer| {
                            end == outer.lines.1 && outer.code.ends_with(r.code.as_str())
                        });
                        // Siblings and overloads can share every line coordinate.
                        // Preserve identical declarations in one selector's
                        // result, but suppress repeated requests for them.
                        keep[i] = !tail
                            && (span.len() == 1
                                || *seen
                                    .entry((&r.symbol_signature, &r.code))
                                    .or_insert(requests[i])
                                    == requests[i]);
                    }
                }
            }
        }
    }
    for (whole, symbol) in equivalent {
        results[whole].symbol_signature = results[symbol].symbol_signature.take();
        results.swap(whole, whole.min(symbol));
    }
    let mut keep = keep.into_iter();
    results.retain(|_| keep.next().unwrap());
}

#[allow(clippy::too_many_arguments)]
fn finish(
    options: &ExtractOptions,
    mut results: Vec<SearchResult>,
    errors: Vec<String>,
    original_input: Option<String>,
    system_prompt: Option<String>,
    eof: &[bool],
    issues: &[Issue],
    debug_mode: bool,
) -> Result<()> {
    use arboard::Clipboard;
    use colored::*;
    // Optionally enrich extracted results with LSP data (call hierarchy, references, etc.).
    // This is best-effort; extraction output remains available even if LSP enrichment fails.
    if options.lsp && !results.is_empty() {
        if debug_mode {
            eprintln!(
                "[DEBUG] LSP enabled, enriching {} extracted result(s)",
                results.len()
            );
        }
        if let Err(e) =
            crate::search::lsp_enrichment::enrich_results_with_lsp(&mut results, debug_mode)
        {
            if debug_mode {
                eprintln!("[DEBUG] LSP enrichment failed: {e}");
            }
        } else {
            // Normalize merged multi-symbol payloads into a single symbol payload so
            // extract formatter can render top-level call_hierarchy/references sections.
            for result in &mut results {
                if let Some(lsp_info) = result.lsp_info.take() {
                    if let Some(symbols) = lsp_info.get("symbols").and_then(|v| v.as_array()) {
                        if let Some(first_symbol) = symbols.first() {
                            result.lsp_info = Some(first_symbol.clone());
                        } else {
                            result.lsp_info = Some(lsp_info);
                        }
                    } else {
                        result.lsp_info = Some(lsp_info);
                    }
                }
            }
        }
    }

    if debug_mode {
        eprintln!("\n[DEBUG] ===== Extraction Summary =====");
        eprintln!("[DEBUG] Total results: {}", results.len());
        eprintln!("[DEBUG] Total errors: {}", errors.len());
        eprintln!("[DEBUG] Output format: {}", options.format);
        eprintln!("[DEBUG] Dry run: {}", options.dry_run);
    }

    // Format the results
    let res = {
        // Temporarily disable colors if writing to clipboard
        let colors_enabled = if options.to_clipboard {
            let was_enabled = colored::control::SHOULD_COLORIZE.should_colorize();
            colored::control::set_override(false);
            was_enabled
        } else {
            false
        };

        // Format the results
        let result = formatter::format_extraction_internal(
            &results,
            &options.format,
            original_input.as_deref(),
            system_prompt.as_deref(),
            options.instructions.as_deref(),
            options.dry_run,
            false,
            eof,
            issues,
        );

        // Restore color settings if they were changed
        if options.to_clipboard && colors_enabled {
            colored::control::set_override(true);
        }

        result
    };
    let mut formatted_output = res?;
    if options.lsp
        && matches!(
            options.format.as_str(),
            "terminal" | "plain" | "color" | "markdown"
        )
    {
        let missing = results.iter().filter(|r| r.lsp_info.is_none()).count();
        if missing > 0 {
            formatted_output.push_str(&format!(
                "LSP data unavailable for {missing} of {} results. Callers and references remain unknown for those results.\n",
                results.len()
            ));
        }
    }
    if options.to_clipboard {
        // Write to clipboard
        let mut clipboard = Clipboard::new()?;
        clipboard.set_text(&formatted_output)?;
        println!("{}", "Results copied to clipboard.".green().bold());

        if debug_mode {
            eprintln!(
                "[DEBUG] Wrote {} bytes to clipboard",
                formatted_output.len()
            );
        }
    } else {
        // Print to stdout
        println!("{formatted_output}");
    }

    // Print summary of errors if any (only for non-JSON/XML formats)
    if !errors.is_empty() && options.format != "json" && options.format != "xml" {
        println!();
        println!(
            "{} {} {}",
            "Encountered".red().bold(),
            errors.len(),
            if errors.len() == 1 { "error" } else { "errors" }
        );
    }

    if debug_mode {
        eprintln!("[DEBUG] ===== Extract Command Completed =====");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_siblings_share_a_line_without_hiding_each_other() {
        let dir = tempfile::tempdir().unwrap();
        for (file, source, line) in [
            ("values.go", "package p\nconst ( A = 1; B = 2; )\n", 2),
            ("values.rs", "const A: u8 = 1; const B: u8 = 2;\n", 1),
        ] {
            let path = dir.path().join(file);
            std::fs::write(&path, source).unwrap();
            let targets = [
                (path.clone(), None, None, Some("A".to_owned()), None),
                (path.clone(), None, None, Some("B".to_owned()), None),
                (path, Some(line), Some(line), None, None),
            ];
            let mut results = Vec::new();
            for (file, start, end, name, _) in &targets {
                let mut batch = process_file_for_extraction_multi(
                    file,
                    *start,
                    *end,
                    name.as_deref(),
                    false,
                    0,
                    None,
                    false,
                )
                .unwrap();
                assert_eq!(batch.len(), 1);
                results.append(&mut batch);
            }
            let whole = results.pop().unwrap();
            assert!(results.iter().all(|r| r.symbol_signature.is_none()));
            retain_outermost(&mut results, &[0, 1], &targets);
            assert_eq!(results.len(), 2, "{file}");
            assert!(results[0].code.contains("A") && results[1].code.contains("B"));
            results.push(whole);
            retain_outermost(&mut results, &[0, 1, 2], &targets);
            assert_eq!(results.len(), 1);
            assert!(results[0]
                .code
                .contains(source.lines().nth(line - 1).unwrap()));
        }
    }
}
