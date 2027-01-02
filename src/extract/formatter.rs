//! Functions for formatting and printing extraction results.
//!
//! This module provides functions for formatting and printing extraction results
//! in various formats (terminal, markdown, plain, json, xml, color).

use anyhow::Result;
use probe_code::models::SearchResult;
use probe_code::search::search_tokens::{count_block_tokens, sum_tokens_with_deduplication};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as FmtWrite;
use std::path::Path;

mod lsp;

use super::outline_diff_formatter;
use super::target_issues::{Issue, Kind};

/// Only report collisions between definitions with the same leaf name in
/// one file. A line selector also works when overloads share a qualified name.
fn write_symbol_hints(output: &mut String, results: &[SearchResult]) -> std::fmt::Result {
    use colored::Colorize;
    use std::collections::BTreeMap;

    let mut groups = BTreeMap::new();
    for result in results {
        if let Some(name) = result.symbol_signature.as_deref() {
            let leaf = name.rsplit('.').next().unwrap_or(name);
            groups
                .entry((result.file.as_str(), leaf))
                .or_insert_with(Vec::new)
                .push((result.lines.0, name, result.node_type.as_str()));
        }
    }
    for ((file, leaf), mut matches) in groups {
        // Parallel extraction can finish in any order. Keep the guidance
        // stable without changing the order of the extracted blocks.
        matches.sort_unstable();
        matches.dedup_by_key(|m| m.0);
        if matches.len() < 2 {
            continue;
        }
        writeln!(
            output,
            "{}",
            format!(
                "Note: Found {} symbols named \"{}\" in {}. Select by line with file:line.",
                matches.len(),
                leaf,
                file
            )
            .yellow()
            .bold()
        )?;
        for (line, name, kind) in matches {
            writeln!(output, "  - {name} ({kind}, line {line})")?;
        }
        writeln!(output)?;
    }
    Ok(())
}

// End one CDATA section and start the next without changing the decoded value.
fn cdata(value: &str) -> std::borrow::Cow<'_, str> {
    if value.contains("]]>") {
        value.replace("]]>", "]]]]><![CDATA[>").into()
    } else {
        value.into()
    }
}

// A bare name still matches methods, and two overloads can have identical
// qualified names. Only recommend a selector when it distinguishes the hits.
fn disambiguation(results: &[SearchResult]) -> Option<&'static str> {
    let mut groups: HashMap<_, HashSet<_>> = HashMap::new();
    let mut ambiguous = false;
    let mut repeated = false;
    let mut locations = HashSet::new();
    for result in results {
        let Some(name) = result.symbol_signature.as_deref() else {
            continue;
        };
        let file = result.file.as_str();
        let (owner, leaf) = name.rsplit_once('.').unwrap_or(("", name));
        let owners = groups.entry((file, leaf)).or_default();
        if !locations.insert((file, name, result.lines)) {
            return Some("Multiple definitions share a name and source range. A line range includes all definitions on those lines.");
        }
        repeated |= !owners.insert(owner) || (owners.len() > 1 && owners.contains(""));
        ambiguous |= owners.len() > 1;
    }
    if repeated {
        Some("For repeated names, use --exact-lines file:start-end with the listed range (up to 256 KiB per target).")
    } else if ambiguous {
        Some("Use file#Owner.name with the listed qualified name to select one match.")
    } else {
        None
    }
}

// p50k pieces can have a leading space, but never cross from a non-space
// into whitespace. Keep each whitespace run with the following word, so
// cutting around large runs cannot change the count of adjacent source.
// Both whitespace and identifiers can trigger quadratic token merges.
fn oversized_runs(text: &str) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
    const LIMIT: usize = 8192;
    let text = if text.len() > LIMIT { text } else { "" };
    let mut was_space = true;
    let mut start = 0;
    text.char_indices()
        .filter_map(move |(i, ch)| {
            let is_space = ch.is_whitespace();
            let boundary = is_space && !was_space;
            was_space = is_space;
            boundary.then_some(i)
        })
        .chain(std::iter::once(text.len()))
        .filter_map(move |end| {
            let run = start..end;
            start = end;
            (run.len() > LIMIT).then_some(run)
        })
}

// Use the same boundaries for admission and display. Cutting ordinary
// text into chunks can make the reported estimate exceed the bound.
fn token_spans(text: &str) -> impl Iterator<Item = (&str, &str)> {
    let mut start = 0;
    oversized_runs(text)
        .chain(std::iter::once(text.len()..text.len()))
        .map(move |run| {
            let exact = &text[start..run.start];
            start = run.end;
            (exact, &text[run])
        })
}

/// Charge every emitted block, including repeated literal ranges. The block
/// token cache is shared with the formatter. Never admit a batch on an estimate:
/// for estimated totals, each token consumes at least one byte of UTF-8.
pub(super) fn check_source_budget(
    results: &[SearchResult],
    limit: std::num::NonZeroUsize,
) -> Result<()> {
    check_text_budget(results.iter().map(|result| result.code.as_str()), limit)
}

pub(super) fn check_text_budget<'a>(
    blocks: impl Iterator<Item = &'a str>,
    limit: std::num::NonZeroUsize,
) -> Result<()> {
    let mut tokens = SourceTokens::default();
    for block in blocks {
        tokens.add(block);
    }
    tokens.check(limit)
}

#[derive(Default)]
pub(super) struct SourceTokens {
    required: usize,
    conservative: bool,
}

impl SourceTokens {
    pub(super) fn add(&mut self, block: &str) {
        for (exact, long) in token_spans(block) {
            self.conservative |= !long.is_empty();
            if !exact.is_empty() {
                self.required = self.required.saturating_add(count_block_tokens(exact));
            }
            self.required = self.required.saturating_add(long.len());
        }
    }

    pub(super) fn exceeds(&self, limit: std::num::NonZeroUsize) -> bool {
        self.required > limit.get()
    }

    pub(super) fn check(&self, limit: std::num::NonZeroUsize) -> Result<()> {
        if !self.exceeds(limit) {
            return Ok(());
        }
        let required = self.required;
        let reason = if self.conservative {
            "Cannot verify the source token limit for long lines. Conservative upper bound"
        } else {
            "Extracted source tokens"
        };
        anyhow::bail!(
            "{reason}: {required}, exceeding --max-tokens {limit}. No source returned. \
             Use --max-tokens {required}, split the batch or request a smaller range with probe extract --bounded-lines FILE:START-END."
        );
    }
}

// The tokenizer's merge step can take quadratic time on one very long
// identifier. Split only the input to the counter, never the returned source.
// A merge could have crossed a chunk boundary, so disclose the estimate.
pub(super) fn extraction_tokens(results: &[SearchResult], symbols: bool) -> (usize, bool) {
    let mut blocks = Vec::new();
    let mut estimated = false;
    for result in results {
        let text = if symbols {
            result.symbol_signature.as_deref().unwrap_or_default()
        } else {
            &result.code
        };
        for (exact, mut long) in token_spans(text) {
            if !exact.is_empty() {
                blocks.push(exact);
            }
            estimated |= !long.is_empty();
            while !long.is_empty() {
                let mut cut = long.len().min(4096);
                while !long.is_char_boundary(cut) {
                    cut -= 1;
                }
                blocks.push(&long[..cut]);
                long = &long[cut..];
            }
        }
    }
    (sum_tokens_with_deduplication(&blocks), estimated)
}

/// A single internal function that handles both dry-run and non-dry-run formatting.
///
/// # Arguments
///
/// * `results` - The search results to format
/// * `format` - The output format (terminal, markdown, plain, json, or color)
/// * `original_input` - Optional original user input
/// * `system_prompt` - Optional system prompt for LLM models
/// * `user_instructions` - Optional user instructions for LLM models
/// * `is_dry_run` - Whether to preview locations and symbols without source code
/// * `symbols` - Whether to show symbol signatures instead of full code
/// * `eof` - One flag per bounded result, empty for syntax and strict reads.
#[allow(clippy::too_many_arguments)]
pub(super) fn format_extraction_internal(
    results: &[SearchResult],
    format: &str,
    original_input: Option<&str>,
    system_prompt: Option<&str>,
    user_instructions: Option<&str>,
    is_dry_run: bool,
    symbols: bool,
    eof: &[bool],
    issues: &[Issue],
) -> Result<String> {
    debug_assert!(eof.is_empty() || eof.len() == results.len());
    let mut output = String::new();

    // Handle outline-diff format separately
    if format == "outline-diff" && !is_dry_run {
        return outline_diff_formatter::format_outline_diff(results, original_input);
    }

    match format {
        // ---------------------------------------
        // JSON output
        // ---------------------------------------
        "json" => {
            if is_dry_run {
                // DRY-RUN JSON structure
                #[derive(Serialize)]
                struct JsonDryRunResult<'a> {
                    file: &'a str,
                    #[serde(serialize_with = "serialize_lines_as_array")]
                    lines: (usize, usize),
                    node_type: &'a str,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    symbol_signature: Option<&'a str>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    eof: Option<bool>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    lsp_info: Option<&'a serde_json::Value>,
                }

                // Helper function to serialize lines as an array
                fn serialize_lines_as_array<S>(
                    lines: &(usize, usize),
                    serializer: S,
                ) -> std::result::Result<S::Ok, S::Error>
                where
                    S: serde::Serializer,
                {
                    use serde::ser::SerializeSeq;
                    let mut seq = serializer.serialize_seq(Some(2))?;
                    seq.serialize_element(&lines.0)?;
                    seq.serialize_element(&lines.1)?;
                    seq.end()
                }

                let json_results: Vec<JsonDryRunResult> = results
                    .iter()
                    .enumerate()
                    .map(|(i, r)| JsonDryRunResult {
                        file: &r.file,
                        lines: r.lines,
                        node_type: &r.node_type,
                        symbol_signature: r.symbol_signature.as_deref(),
                        eof: eof.get(i).copied(),
                        lsp_info: r.lsp_info.as_ref(),
                    })
                    .collect();

                // Create a wrapper object with results and summary
                let mut wrapper = serde_json::json!({
                    "results": json_results,
                    "summary": {
                        "count": results.len(),
                    },
                    "version": probe_code::version::get_version()
                });

                if let Some(advice) = disambiguation(results) {
                    wrapper["disambiguation"] = advice.into();
                }

                // Add system prompt, user instructions, and original_input if provided
                if let Some(prompt) = system_prompt {
                    wrapper["system_prompt"] = serde_json::Value::String(prompt.to_string());
                }

                if let Some(instructions) = user_instructions {
                    wrapper["user_instructions"] =
                        serde_json::Value::String(instructions.to_string());
                }

                if let Some(input) = original_input {
                    wrapper["original_input"] = serde_json::Value::String(input.to_string());
                }

                if !issues.is_empty() {
                    wrapper["target_issues"] = serde_json::to_value(issues)?;
                }
                write!(output, "{}", serde_json::to_string_pretty(&wrapper)?)?;
            } else {
                // NON-DRY-RUN JSON structure
                #[derive(Serialize)]
                struct JsonResult<'a> {
                    file: &'a str,
                    #[serde(serialize_with = "serialize_lines_as_array")]
                    lines: (usize, usize),
                    node_type: &'a str,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    eof: Option<bool>,
                    code: &'a str,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    symbol_signature: Option<&'a String>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    original_input: Option<&'a str>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    lsp_info: Option<&'a serde_json::Value>,
                }

                // Helper function to serialize lines as an array
                fn serialize_lines_as_array<S>(
                    lines: &(usize, usize),
                    serializer: S,
                ) -> std::result::Result<S::Ok, S::Error>
                where
                    S: serde::Serializer,
                {
                    use serde::ser::SerializeSeq;
                    let mut seq = serializer.serialize_seq(Some(2))?;
                    seq.serialize_element(&lines.0)?;
                    seq.serialize_element(&lines.1)?;
                    seq.end()
                }

                let json_results: Vec<JsonResult> = results
                    .iter()
                    .enumerate()
                    .map(|(i, r)| JsonResult {
                        file: &r.file,
                        lines: r.lines,
                        node_type: &r.node_type,
                        eof: eof.get(i).copied(),
                        code: &r.code,
                        symbol_signature: r.symbol_signature.as_ref(),
                        // We no longer put original_input per result. If you truly need it,
                        // you can uncomment the line below, but it's typically at the root.
                        // original_input: r.original_input.as_deref(),
                        original_input: None,
                        lsp_info: r.lsp_info.as_ref(),
                    })
                    .collect();

                let (total_tokens, estimated) = extraction_tokens(results, symbols);

                // Create a wrapper object with results and summary
                let mut wrapper = serde_json::json!({
                    "results": json_results,
                    "summary": {
                        "count": results.len(),
                        "total_bytes": if symbols {
                            results.iter().map(|r| {
                                r.symbol_signature.as_ref().map(|s| s.len()).unwrap_or(0)
                            }).sum::<usize>()
                        } else {
                            results.iter().map(|r| r.code.len()).sum::<usize>()
                        },
                        "total_tokens": total_tokens,
                    },
                    "version": probe_code::version::get_version()
                });

                // Older CLIs also emitted signatures for references. An
                // editing client must be able to distinguish that contract.
                if !symbols && results.iter().any(|r| r.symbol_signature.is_some()) {
                    wrapper["symbol_selector_version"] = 1.into();
                }

                if estimated {
                    wrapper["summary"]["tokens_estimated"] = true.into();
                }

                // Add system prompt, user instructions, and original_input if provided
                if let Some(input) = original_input {
                    wrapper["original_input"] = serde_json::Value::String(input.to_string());
                }

                if let Some(prompt) = system_prompt {
                    wrapper["system_prompt"] = serde_json::Value::String(prompt.to_string());
                }

                if let Some(instructions) = user_instructions {
                    wrapper["user_instructions"] =
                        serde_json::Value::String(instructions.to_string());
                }

                if !issues.is_empty() {
                    wrapper["target_issues"] = serde_json::to_value(issues)?;
                }
                write!(output, "{}", serde_json::to_string_pretty(&wrapper)?)?;
            }
        }

        // ---------------------------------------
        // XML output
        // ---------------------------------------
        "xml" => {
            // XML declaration
            writeln!(output, "<?xml version=\"1.0\" encoding=\"UTF-8\"?>")?;
            // Open the root tag
            writeln!(output, "<probe_results>")?;
            for issue in issues {
                write!(
                    output,
                    "  <target_issue><file>{}</file>",
                    escape_xml(&issue.file)
                )?;
                if let Some(name) = issue.symbol {
                    write!(output, "<symbol>{}</symbol>", escape_xml(name))?;
                }
                if let Some(number) = issue.target_number {
                    write!(output, "<target_number>{number}</target_number>")?;
                }
                if let Some(start) = issue.start {
                    write!(output, "<start>{start}</start>")?;
                }
                if let Some(end) = issue.end {
                    write!(output, "<end>{end}</end>")?;
                }
                writeln!(
                    output,
                    "<kind>{}</kind><message>{}</message></target_issue>",
                    serde_json::to_value(issue.kind)?
                        .as_str()
                        .expect("issue kinds serialize as strings"),
                    escape_xml(&issue.message)
                )?;
            }

            if is_dry_run {
                // Show each selector with the range that it would extract.
                for (i, result) in results.iter().enumerate() {
                    writeln!(output, "  <result>")?;
                    writeln!(output, "    <file>{}</file>", escape_xml(&result.file))?;

                    if result.node_type != "file" {
                        writeln!(output, "    <lines>")?;
                        writeln!(output, "      <start>{}</start>", result.lines.0)?;
                        writeln!(output, "      <end>{}</end>", result.lines.1)?;
                        writeln!(output, "    </lines>")?;
                    }

                    if let Some(end) = eof.get(i) {
                        writeln!(output, "    <eof>{end}</eof>")?;
                    }
                    if result.node_type != "file" && result.node_type != "context" {
                        writeln!(
                            output,
                            "    <node_type>{}</node_type>",
                            escape_xml(&result.node_type)
                        )?;
                    }

                    if let Some(name) = &result.symbol_signature {
                        writeln!(
                            output,
                            "    <symbol_signature>{}</symbol_signature>",
                            escape_xml(name)
                        )?;
                    }
                    writeln!(output, "  </result>")?;
                }
                if let Some(advice) = disambiguation(results) {
                    writeln!(
                        output,
                        "  <disambiguation>{}</disambiguation>",
                        escape_xml(advice)
                    )?;
                }
                // Summary
                writeln!(output, "  <summary>")?;
                writeln!(output, "    <count>{}</count>", results.len())?;
                writeln!(output, "  </summary>")?;
                writeln!(
                    output,
                    "  <version>{}</version>",
                    probe_code::version::get_version()
                )?;
            } else {
                // NON-DRY-RUN: includes code
                for (i, result) in results.iter().enumerate() {
                    writeln!(output, "  <result>")?;
                    writeln!(output, "    <file>{}</file>", escape_xml(&result.file))?;

                    if result.node_type != "file" {
                        writeln!(output, "    <lines>")?;
                        writeln!(output, "      <start>{}</start>", result.lines.0)?;
                        writeln!(output, "      <end>{}</end>", result.lines.1)?;
                        writeln!(output, "    </lines>")?;
                    }

                    if let Some(end) = eof.get(i) {
                        writeln!(output, "    <eof>{end}</eof>")?;
                    }
                    if result.node_type != "file" && result.node_type != "context" {
                        writeln!(output, "    <node_type>{}</node_type>", &result.node_type)?;
                    }

                    // Include symbol signature if available
                    if let Some(symbol_signature) = &result.symbol_signature {
                        writeln!(
                            output,
                            "    <symbol_signature><![CDATA[{}]]></symbol_signature>",
                            cdata(symbol_signature)
                        )?;
                    }

                    // Use CDATA to preserve formatting and special characters
                    writeln!(
                        output,
                        "    <code><![CDATA[{}]]></code>",
                        cdata(&result.code)
                    )?;

                    writeln!(output, "  </result>")?;
                }

                // Summary
                writeln!(output, "  <summary>")?;
                writeln!(output, "    <count>{}</count>", results.len())?;
                writeln!(
                    output,
                    "    <total_bytes>{}</total_bytes>",
                    if symbols {
                        results
                            .iter()
                            .map(|r| r.symbol_signature.as_ref().map(|s| s.len()).unwrap_or(0))
                            .sum::<usize>()
                    } else {
                        results.iter().map(|r| r.code.len()).sum::<usize>()
                    }
                )?;
                let (total_tokens, estimated) = extraction_tokens(results, symbols);

                if estimated {
                    writeln!(output, "    <tokens_estimated>true</tokens_estimated>")?;
                }
                writeln!(output, "    <total_tokens>{total_tokens}</total_tokens>")?;
                writeln!(output, "  </summary>")?;
                writeln!(
                    output,
                    "  <version>{}</version>",
                    probe_code::version::get_version()
                )?;
            }

            // Add original_input, system_prompt, and user_instructions inside the root element
            if let Some(input) = original_input {
                writeln!(
                    output,
                    "  <original_input><![CDATA[{}]]></original_input>",
                    cdata(input)
                )?;
            }

            if let Some(prompt) = system_prompt {
                writeln!(
                    output,
                    "  <system_prompt><![CDATA[{}]]></system_prompt>",
                    cdata(prompt)
                )?;
            }

            if let Some(instructions) = user_instructions {
                writeln!(
                    output,
                    "  <user_instructions><![CDATA[{}]]></user_instructions>",
                    cdata(instructions)
                )?;
            }

            // Close the root tag
            writeln!(output, "</probe_results>")?;
        }

        // ---------------------------------------
        // All other formats (terminal, markdown, plain, color)
        // ---------------------------------------
        _ => {
            use colored::*;

            // Report omissions before a long response can be clipped by an agent.
            let skipped: Vec<_> = issues
                .iter()
                .filter_map(|i| i.target_number.map(|n| n.to_string()))
                .collect();
            if !skipped.is_empty() {
                writeln!(
                    output,
                    "Partial extract. Skipped targets (1-based): {}",
                    skipped.join(",")
                )?;
                for issue in issues.iter().filter(|i| i.target_number.is_some()) {
                    writeln!(output, "{}", issue.omission())?;
                }
            }
            for issue in issues
                .iter()
                .filter(|i| i.kind == Kind::MissingFile && i.target_number.is_none())
            {
                if let (Some(start), Some(end)) = (issue.start, issue.end) {
                    writeln!(
                        output,
                        "Skipped missing file {:?}:{start}-{end}",
                        issue.file
                    )?;
                }
            }

            // If there are no results
            if results.is_empty() {
                writeln!(output, "{}", "No results found.".yellow().bold())?;
            } else {
                let advice = disambiguation(results);
                let grouped = if advice.is_some() && !symbols && !is_dry_run {
                    let start = output.len();
                    write_symbol_hints(&mut output, results)?;
                    output.len() != start
                } else {
                    false
                };
                let show_owners = !grouped
                    && (advice.is_some()
                        || issues
                            .iter()
                            .any(|issue| issue.kind == Kind::MultipleDefinitions));
                if let Some(hint) = advice {
                    writeln!(output, "{}\n", hint.yellow().bold())?;
                }

                // For each result, we either skip the code if is_dry_run, or include it otherwise.
                for (i, result) in results.iter().enumerate() {
                    // Common: show file (with format-specific prefix)
                    if format == "markdown" {
                        writeln!(output, "## File: {}", result.file.yellow())?;
                    } else {
                        writeln!(output, "File: {}", result.file.yellow())?;
                    }

                    // Show lines if not a full file
                    if result.node_type != "file" {
                        if format == "markdown" {
                            writeln!(output, "### Lines: {}-{}", result.lines.0, result.lines.1)?;
                        } else {
                            writeln!(output, "Lines: {}-{}", result.lines.0, result.lines.1)?;
                        }
                    }

                    if eof.get(i) == Some(&true) {
                        writeln!(output, "EOF")?;
                    }

                    // Show node type if not file/context
                    if result.node_type != "file" && result.node_type != "context" {
                        if format == "markdown" {
                            writeln!(output, "### Type: {}", result.node_type.cyan())?;
                        } else {
                            writeln!(output, "Type: {}", result.node_type.cyan())?;
                        }
                    }

                    if is_dry_run || (show_owners && !symbols) {
                        if let Some(name) = &result.symbol_signature {
                            let prefix = if format == "markdown" { "### " } else { "" };
                            writeln!(output, "{prefix}Symbol: {name}")?;
                        }
                    }

                    // In dry-run, we do NOT print the code
                    if !is_dry_run {
                        // Check if we should display symbols instead of code
                        if symbols {
                            if let Some(symbol_signature) = &result.symbol_signature {
                                if format == "markdown" {
                                    writeln!(output, "### Symbol: {}", symbol_signature)?;
                                } else {
                                    writeln!(output, "Symbol: {}", symbol_signature)?;
                                }
                            } else if format == "markdown" {
                                writeln!(output, "### Symbol: *not available*")?;
                            } else {
                                writeln!(output, "Symbol: <not available>")?;
                            }
                        } else {
                            // Show full code (existing behavior)
                            // Attempt a basic "highlight" approach by checking file extension
                            let extension = Path::new(&result.file)
                                .extension()
                                .and_then(|ext| ext.to_str())
                                .unwrap_or("");
                            let language = get_language_from_extension(extension);

                            match format {
                                "markdown" => {
                                    // A closing fence inside the source would truncate the block.
                                    let longest = result
                                        .code
                                        .lines()
                                        .map(str::trim)
                                        .filter(|line| {
                                            line.starts_with("```")
                                                && line.bytes().all(|b| b == b'`')
                                        })
                                        .map(str::len)
                                        .max()
                                        .unwrap_or(2);
                                    let fence = "`".repeat(longest + 1);
                                    writeln!(output, "{fence}{language}")?;
                                    writeln!(output, "{}", result.code)?;
                                    writeln!(output, "{fence}")?;
                                }
                                "plain" => {
                                    writeln!(output)?;
                                    writeln!(output, "{}", result.code)?;
                                    writeln!(output)?;
                                    writeln!(output, "----------------------------------------")?;
                                    writeln!(output)?;
                                }
                                "color" => {
                                    if !language.is_empty() {
                                        writeln!(output, "```{language}")?;
                                    } else {
                                        writeln!(output, "```")?;
                                    }
                                    writeln!(output, "{}", result.code)?;
                                    writeln!(output, "```")?;
                                }
                                // "terminal" or anything else not covered
                                _ => {
                                    if !language.is_empty() {
                                        writeln!(output, "```{language}")?;
                                    } else {
                                        writeln!(output, "```")?;
                                    }
                                    writeln!(output, "{}", result.code)?;
                                    writeln!(output, "```")?;
                                }
                            }
                        }
                    }

                    if let Some(info) = &result.lsp_info {
                        lsp::render(&mut output, info, format == "markdown")?;
                    }

                    writeln!(output)?;
                }
            }

            // Now, print the root-level data (system prompt, user instructions, original input)
            if let Some(input) = original_input {
                writeln!(output, "{}", "Original Input:".yellow().bold())?;
                writeln!(output, "{input}")?;
            }
            if let Some(prompt) = system_prompt {
                writeln!(output)?;
                writeln!(output, "{}", "System Prompt:".yellow().bold())?;
                writeln!(output, "{prompt}")?;
            }
            if let Some(instructions) = user_instructions {
                writeln!(output)?;
                writeln!(output, "{}", "User Instructions:".yellow().bold())?;
                writeln!(output, "{instructions}")?;
            }

            // Summaries for non-JSON/XML:
            if !["json", "xml"].contains(&format) && !results.is_empty() {
                writeln!(output)?;
                if is_dry_run {
                    writeln!(
                        output,
                        "{} {} {}",
                        "Would extract".green().bold(),
                        results.len(),
                        if results.len() == 1 {
                            "result"
                        } else {
                            "results"
                        }
                    )?;
                } else {
                    writeln!(
                        output,
                        "{} {} {}",
                        "Extracted".green().bold(),
                        results.len(),
                        if results.len() == 1 {
                            "result"
                        } else {
                            "results"
                        }
                    )?;

                    let total_bytes: usize = if symbols {
                        results
                            .iter()
                            .map(|r| r.symbol_signature.as_ref().map(|s| s.len()).unwrap_or(0))
                            .sum()
                    } else {
                        results.iter().map(|r| r.code.len()).sum()
                    };

                    let (total_tokens, estimated) = extraction_tokens(results, symbols);
                    writeln!(output, "Total bytes returned: {total_bytes}")?;
                    let suffix = if estimated { " (estimated)" } else { "" };
                    let scope = if results.iter().any(|r| r.lsp_info.is_some()) {
                        " (excludes LSP information)"
                    } else {
                        ""
                    };
                    writeln!(
                        output,
                        "Total tokens returned: {total_tokens}{suffix}{scope}"
                    )?;
                }
            }
        }
    }

    Ok(output)
}

/// Preview extraction locations and available symbol names without source code.
///
/// # Arguments
///
/// * `results` - The search results to format
/// * `format` - The output format (terminal, markdown, plain, json, or color)
/// * `system_prompt` - Optional system prompt for LLM models
/// * `user_instructions` - Optional user instructions for LLM models
/// * `symbols` - Whether to show symbol signatures instead of full code
pub fn format_extraction_dry_run(
    results: &[SearchResult],
    format: &str,
    original_input: Option<&str>,
    system_prompt: Option<&str>,
    user_instructions: Option<&str>,
    symbols: bool,
) -> Result<String> {
    format_extraction_internal(
        results,
        format,
        original_input,
        system_prompt,
        user_instructions,
        true, // is_dry_run
        symbols,
        &[],
        &[],
    )
}

/// Format the extraction results in the specified format and return as a string
///
/// # Arguments
///
/// * `results` - The search results to format
/// * `format` - The output format (terminal, markdown, plain, json, or color)
/// * `system_prompt` - Optional system prompt for LLM models
/// * `user_instructions` - Optional user instructions for LLM models
/// * `symbols` - Whether to show symbol signatures instead of full code
pub fn format_extraction_results(
    results: &[SearchResult],
    format: &str,
    original_input: Option<&str>,
    system_prompt: Option<&str>,
    user_instructions: Option<&str>,
    symbols: bool,
) -> Result<String> {
    format_extraction_internal(
        results,
        format,
        original_input,
        system_prompt,
        user_instructions,
        false, // is_dry_run
        symbols,
        &[],
        &[],
    )
}

/// Format and print the extraction results in the specified format
///
/// # Arguments
///
/// * `results` - The search results to format and print
/// * `format` - The output format (terminal, markdown, plain, json, or color)
/// * `system_prompt` - Optional system prompt for LLM models
/// * `user_instructions` - Optional user instructions for LLM models
/// * `symbols` - Whether to show symbol signatures instead of full code
#[allow(dead_code)]
pub fn format_and_print_extraction_results(
    results: &[SearchResult],
    format: &str,
    original_input: Option<&str>,
    system_prompt: Option<&str>,
    user_instructions: Option<&str>,
    symbols: bool,
) -> Result<()> {
    let output = format_extraction_results(
        results,
        format,
        original_input,
        system_prompt,
        user_instructions,
        symbols,
    )?;
    println!("{output}");
    Ok(())
}

/// Helper function to escape XML special characters
fn escape_xml(s: &str) -> String {
    s.replace("&", "&amp;")
        .replace("<", "&lt;")
        .replace(">", "&gt;")
        .replace("\"", "&quot;")
        .replace("'", "&apos;")
}

/// Get the language name from a file extension for syntax highlighting
pub fn get_language_from_extension(extension: &str) -> &'static str {
    match extension {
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
        "md" => "markdown",
        "json" => "json",
        "yaml" | "yml" => "yaml",
        "html" => "html",
        "css" => "css",
        "sql" => "sql",
        "kt" | "kts" => "kotlin",
        "swift" => "swift",
        "cs" => "csharp",
        "sol" => "solidity",
        "cr" => "crystal",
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_no_zero_line_in_formatter() {
        let lsp_info = json!({
            "call_hierarchy": {
                "outgoing_calls": [ {"name":"f","file_path":"file://y.rs","line":0} ]
            },
            "references": [ {"file_path":"file://x.rs","line":0,"context":"ref"} ],
            "search_references": [ {"file_path":"file://z.rs","line":0,"context":"ref"} ]
        });
        let result = SearchResult {
            file: "src/main.rs".to_string(),
            lines: (1, 1),
            node_type: "function".to_string(),
            code: "fn main(){}".to_string(),
            symbol_signature: None,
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
            file_unique_terms: None,
            file_total_matches: None,
            file_match_rank: None,
            block_unique_terms: None,
            block_total_matches: None,
            parent_file_id: None,
            block_id: None,
            matched_keywords: None,
            matched_lines: None,
            tokenized_content: None,
            lsp_info: Some(lsp_info),
            context_role: None,
            owner_resolution: None,
            deferred_reads: Default::default(),
            call_site: None,
            parent_context: None,
        };
        for style in ["terminal", "color", "plain", "markdown"] {
            let out = format_extraction_results(
                std::slice::from_ref(&result),
                style,
                None,
                None,
                None,
                false,
            )
            .unwrap();
            assert_eq!(out.matches("LSP Information").count(), 1);
            assert!(out.contains("y.rs:1)"));
            assert!(out.contains("x.rs:1)"));
            assert!(!out.contains(":0"));
            assert!(!out.contains("Raw LSP Data"));
            assert!(!out.contains("No call hierarchy"));
        }
        let json = format_extraction_results(
            std::slice::from_ref(&result),
            "json",
            None,
            None,
            None,
            false,
        )
        .unwrap();
        let data: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(data["results"][0]["lsp_info"], result.lsp_info.unwrap());
    }
}
