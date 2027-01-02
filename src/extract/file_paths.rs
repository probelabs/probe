//! Functions for extracting file paths from text.
//!
//! This module provides functions for parsing file paths with optional line numbers,
//! line ranges, or symbol references from text input.

use glob::glob;
use ignore::WalkBuilder;
use probe_code::language::is_test_file;
use probe_code::path_resolver::resolve_path;
use regex::Regex;
use std::collections::HashSet;
use std::path::PathBuf;

/// Helper function to validate if a string is likely to be a file path
/// and not a code construct like "locals.nodes" or "each.value"
fn is_likely_file_path(path_str: &str) -> bool {
    // Special case: if it has a path separator, it's likely a file path
    if path_str.contains('/') || path_str.contains('\\') {
        return true;
    }

    // For single-word patterns (no path separator), check more carefully
    let parts: Vec<&str> = path_str.split('.').collect();
    if parts.len() == 2 {
        let prefix = parts[0];
        let suffix = parts[1];

        // Common code construct prefixes to filter out
        let code_prefixes = [
            "local", "locals", "var", "each", "self", "this", "super", "parent", "config", "data",
            "resource", "output", "input", "params", "args", "props", "state", "context",
        ];

        // Common property/method names that are unlikely to be file extensions
        let common_properties = [
            "length", "size", "count", "value", "key", "name", "type", "id", "index", "push",
            "pop", "shift", "map", "filter", "reduce", "forEach", "toString", "valueOf", "nodes",
        ];

        // Check if it's a code construct pattern
        if code_prefixes.contains(&prefix) && common_properties.contains(&suffix) {
            return false;
        }

        // Check if just the suffix is a common property (regardless of prefix)
        // But allow common file extensions
        let common_extensions = [
            "tf", "js", "ts", "rs", "go", "py", "rb", "php", "java", "cs", "cpp", "c", "h", "hpp",
        ];
        if common_properties.contains(&suffix) && !common_extensions.contains(&suffix) {
            return false;
        }
    }

    true
}

/// Represents a file path with optional line numbers and symbol information
///
/// - `PathBuf`: The path to the file
/// - First `Option<usize>`: Optional start line number
/// - Second `Option<usize>`: Optional end line number
/// - `Option<String>`: Optional symbol name
/// - `Option<HashSet<usize>>`: Optional set of specific line numbers
pub type FilePathInfo = (
    PathBuf,
    Option<usize>,
    Option<usize>,
    Option<String>,
    Option<HashSet<usize>>,
);
/// Check if content is in git diff format
///
/// This function checks if the content starts with "diff --git" which indicates
/// it's in git diff format.
pub fn is_git_diff_format(content: &str) -> bool {
    content.trim_start().starts_with("diff --git")
}

/// Extract file paths from git diff format
///
/// This function takes a string of text in git diff format and extracts file paths
/// with line ranges. It's used when the extract command is run with the --diff option.
///
/// The function looks for patterns like:
/// - diff --git a/path/to/file.rs b/path/to/file.rs
/// - @@ -45,7 +45,7 @@ (hunk header)
///
/// It extracts the file path from the diff header and the line range from the hunk header.
/// We don't add arbitrary context lines - instead we rely on the AST parser to find
/// the full function or code block that contains the changed lines.
///
/// If allow_tests is false, test files will be filtered out.
pub fn extract_file_paths_from_git_diff(text: &str, allow_tests: bool) -> Vec<FilePathInfo> {
    let mut results = Vec::new();
    let mut processed_files = HashSet::new();
    let mut current_file: Option<PathBuf> = None;
    let mut current_file_lines = HashSet::new();

    // Check if debug mode is enabled
    let debug_mode = std::env::var("PROBE_DEBUG").unwrap_or_default() == "1";

    // Split the text into lines
    let lines: Vec<&str> = text.lines().collect();

    // Regex for diff header: diff --git a/path/to/file.rs b/path/to/file.rs
    let diff_header_regex = Regex::new(r"^diff --git a/(.*) b/(.*)$").unwrap();

    // Regex for hunk header capturing start+len for old and new lines:
    //   @@ -oldStart,oldLen +newStart,newLen @@
    // The length part may be omitted if 1 (in which case the diff might display e.g. @@ -10 +20 @@).
    // We'll default missing length to 1.
    let hunk_header_regex = Regex::new(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@").unwrap();

    // Helper function to finalize a file (add to results if it has changes)
    let finalize_file = |results: &mut Vec<FilePathInfo>,
                         processed_files: &mut HashSet<String>,
                         file_path: &PathBuf,
                         changed_lines: &HashSet<usize>,
                         allow_tests: bool,
                         debug_mode: bool| {
        // Only process if we have lines and haven't processed this file yet
        if !changed_lines.is_empty()
            && !processed_files.contains(&file_path.to_string_lossy().to_string())
        {
            // Skip test files if allow_tests is false
            let is_test = is_test_file(file_path);
            if !is_ignored_by_gitignore(file_path) && (allow_tests || !is_test) {
                if debug_mode {
                    eprintln!(
                        "[DEBUG] Adding file with {} changed lines: {file_path:?}",
                        changed_lines.len()
                    );
                }
                // Use the min and max values in the HashSet for start and end lines
                let start_line = changed_lines.iter().min().cloned();
                let end_line = changed_lines.iter().max().cloned();

                // Pass both the start/end line numbers and the full set of lines
                results.push((
                    file_path.clone(),
                    start_line,
                    end_line,
                    None,
                    Some(changed_lines.clone()),
                ));
                processed_files.insert(file_path.to_string_lossy().to_string());
            } else if debug_mode {
                if is_ignored_by_gitignore(file_path) {
                    eprintln!("[DEBUG] Skipping ignored file: {file_path:?}");
                } else if !allow_tests && is_test {
                    eprintln!("[DEBUG] Skipping test file: {file_path:?}");
                }
            }
        }
    };

    // Use a manual index to process the lines
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];

        // Check for diff header
        if let Some(cap) = diff_header_regex.captures(line) {
            // When we find a new file, process any lines from the previous file
            if let Some(file_path) = &current_file {
                finalize_file(
                    &mut results,
                    &mut processed_files,
                    file_path,
                    &current_file_lines,
                    allow_tests,
                    debug_mode,
                );
            }

            // Use the 'b' path (new file) as the current file
            let file_path = cap.get(2).unwrap().as_str();
            current_file = Some(PathBuf::from(file_path));
            current_file_lines = HashSet::new(); // Reset lines for the new file

            if debug_mode {
                eprintln!("[DEBUG] Found file in git diff: {file_path:?}");
            }

            i += 1;
            continue;
        }
        // Check for hunk header
        else if let Some(cap) = hunk_header_regex.captures(line) {
            if let Some(file_path) = &current_file {
                // Get the line numbers from the hunk header
                let new_start: usize = cap.get(3).unwrap().as_str().parse().unwrap_or(1);
                let _new_len: usize = cap
                    .get(4)
                    .map(|m| m.as_str().parse().unwrap_or(1))
                    .unwrap_or(1);

                if debug_mode {
                    eprintln!(
                        "[DEBUG] Found hunk for file {file_path:?}: parsing for actual changed lines"
                    );
                }

                // Move to the next line after the hunk header
                i += 1;

                // Process lines within this hunk
                let mut current_line = new_start;
                while i < lines.len() {
                    let hunk_line = lines[i];

                    // Check if we've reached the next hunk or next diff
                    if hunk_line.starts_with("@@") || hunk_line.starts_with("diff --git") {
                        // Do not increment i here, so the outer loop sees this line
                        break;
                    }

                    // Process lines within the hunk
                    if hunk_line.starts_with('+') && !hunk_line.starts_with("+++") {
                        // This is an added/modified line in the new version
                        if debug_mode {
                            eprintln!("[DEBUG] Found changed line at {current_line}: {hunk_line}");
                        }
                        current_file_lines.insert(current_line);
                    }

                    // Advance the line counter for all lines except removed lines
                    if !hunk_line.starts_with('-') {
                        current_line += 1;
                    }

                    i += 1;
                }

                // We've processed this hunk, continue to the next line
                continue;
            }
        }

        // If not a diff header or hunk header, just move on
        i += 1;
    }

    // Process any lines from the last file
    if let Some(file_path) = &current_file {
        finalize_file(
            &mut results,
            &mut processed_files,
            file_path,
            &current_file_lines,
            allow_tests,
            debug_mode,
        );
    }

    results
}

/// Extract file paths from text (for stdin mode)
///
/// This function takes a string of text and extracts file paths with optional
/// line numbers or ranges. It's used when the extract command receives input from stdin.
///
/// The function looks for patterns like:
/// - File paths with extensions (e.g., file.rs, path/to/file.go)
/// - Optional line numbers after a colon (e.g., file.rs:10)
/// - Optional line ranges after a colon (e.g., file.rs:1-60)
/// - File paths with line and column numbers (e.g., file.rs:10:42)
/// - Ranges with diagnostic columns (e.g., file.rs:10:4-12:8)
/// - File paths with symbol references (e.g., file.rs#function_name)
/// - Paths can be wrapped in backticks, single quotes, or double quotes
///
/// If allow_tests is false, test files will be filtered out.
pub fn extract_file_paths_from_text(text: &str, allow_tests: bool) -> Vec<FilePathInfo> {
    let mut results = Vec::new();
    let mut processed_paths = HashSet::new();

    // Check if debug mode is enabled
    let debug_mode = std::env::var("PROBE_DEBUG").unwrap_or_default() == "1";

    // Preprocess the text to handle paths wrapped in backticks, quotes, and markdown formatting
    // This replaces backticks, single quotes, double quotes, and markdown bold/italic with spaces
    // around the path, making it easier to match with our regex patterns
    let mut preprocessed_text = String::with_capacity(text.len());
    let mut in_quote = false;
    let mut quote_char = ' ';
    let mut prev_char = ' ';
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let c = chars[i];
        let next_char = chars.get(i + 1).unwrap_or(&' ');
        let next_next_char = chars.get(i + 2).unwrap_or(&' ');

        // Check if this is an apostrophe within a word (like in "Here's")
        // An apostrophe is likely part of a word if:
        // 1. It's surrounded by alphanumeric characters (e.g., "don't", "O'Reilly")
        // 2. It's not at the beginning or end of the text
        let is_apostrophe_in_word =
            c == '\'' && prev_char.is_alphanumeric() && next_char.is_alphanumeric();

        // Handle markdown bold (**text**) and italic (*text*)
        if !in_quote && c == '*' {
            if *next_char == '*' {
                // This is bold markdown (**), skip both asterisks and add space
                preprocessed_text.push(' ');
                i += 2; // Skip both asterisks
                continue;
            } else {
                // This is italic markdown (*), skip asterisk and add space
                preprocessed_text.push(' ');
                i += 1;
                continue;
            }
        }

        // Handle markdown strikethrough (~~text~~)
        if !in_quote && c == '~' && *next_char == '~' {
            preprocessed_text.push(' ');
            i += 2; // Skip both tildes
            continue;
        }

        // Handle markdown code blocks (```text```)
        if !in_quote && c == '`' && *next_char == '`' && *next_next_char == '`' {
            preprocessed_text.push(' ');
            i += 3; // Skip all three backticks
            continue;
        }

        if !in_quote && (c == '`' || c == '"' || (c == '\'' && !is_apostrophe_in_word)) {
            // Start of a quoted section
            in_quote = true;
            quote_char = c;
            preprocessed_text.push(' '); // Add space before the quoted content
        } else if in_quote && c == quote_char {
            // End of a quoted section
            in_quote = false;
            preprocessed_text.push(' '); // Add space after the quoted content
        } else {
            // Regular character
            preprocessed_text.push(c);
        }

        prev_char = c;
        i += 1;
    }

    // Use the preprocessed text for regex matching
    let text = &preprocessed_text;

    if debug_mode {
        eprintln!("[DEBUG] Original text length: {}", text.len());
        eprintln!("[DEBUG] Preprocessed text: {text:?}");
    }

    // Each qualifier needs a following identifier. A sentence-ending dot or
    // colon is punctuation, not part of the selector.
    let file_symbol_regex =
        Regex::new(r"(?:^|[\s\r\n\*\(\)\[\]\{\}<>:;,!?])([a-zA-Z0-9_\-./\*\{\}]+\.[a-zA-Z0-9]+)#(\w+(?:(?:\.|::|\\)\w+)*)")
            .unwrap();

    for cap in file_symbol_regex.captures_iter(text) {
        let offset = cap.get(1).unwrap().start();
        let file_path = &cap[1];
        let symbol = normalize_symbol(&cap[2]);

        // We don't skip symbol references for the same file path
        // This allows multiple symbols from the same file to be extracted

        // Handle glob pattern
        if file_path.contains('*') || file_path.contains('{') {
            if let Ok(paths) = glob(file_path) {
                for entry in paths.flatten() {
                    // Check if the file should be ignored or is a test file
                    let is_test = is_test_file(&entry);
                    let should_include =
                        !is_ignored_by_gitignore(&entry) && (allow_tests || !is_test);
                    if should_include {
                        let path_str = entry.to_string_lossy().to_string();
                        processed_paths.insert(path_str.clone());
                        // Pass the symbol name directly instead of using environment variables
                        results.push((offset, (entry, None, None, Some(symbol.clone()), None)));
                    } else if debug_mode {
                        if is_ignored_by_gitignore(&entry) {
                            eprintln!("DEBUG: Skipping ignored file: {entry:?}");
                        } else if !allow_tests && is_test {
                            eprintln!("DEBUG: Skipping test file: {entry:?}");
                        }
                    }
                }
            }
        } else {
            // Check if the path needs special resolution
            match resolve_path(file_path) {
                Ok(resolved_path) => {
                    let is_test = is_test_file(&resolved_path);
                    if !is_ignored_by_gitignore(&resolved_path) && (allow_tests || !is_test) {
                        processed_paths.insert(file_path.to_string());
                        // Pass the symbol name directly instead of using environment variables
                        results.push((offset, (resolved_path, None, None, Some(symbol), None)));
                    } else if debug_mode {
                        if is_ignored_by_gitignore(&resolved_path) {
                            eprintln!("DEBUG: Skipping ignored file: {file_path:?}");
                        } else if !allow_tests && is_test {
                            eprintln!("DEBUG: Skipping test file: {file_path:?}");
                        }
                    }
                }
                Err(err) => {
                    if debug_mode {
                        eprintln!("DEBUG: Failed to resolve path '{file_path}': {err}");
                    }

                    // Fall back to the original path
                    let path = PathBuf::from(file_path);
                    let is_test = is_test_file(&path);
                    if !is_ignored_by_gitignore(&path) && (allow_tests || !is_test) {
                        processed_paths.insert(file_path.to_string());
                        // Pass the symbol name directly instead of using environment variables
                        results.push((offset, (path, None, None, Some(symbol), None)));
                    } else if debug_mode {
                        if is_ignored_by_gitignore(&path) {
                            eprintln!("DEBUG: Skipping ignored file: {file_path:?}");
                        } else if !allow_tests && is_test {
                            eprintln!("DEBUG: Skipping test file: {file_path:?}");
                        }
                    }
                }
            }
        }
    }

    // Consume the entire location in one pass so a range never also yields
    // its first line. Diagnostic columns do not change the requested line.
    let location_regex = Regex::new(
        r"(?:^|[\s\r\n\*\(\)\[\]\{\}<>:;,!?])([a-zA-Z0-9_\-./\*\{\}]+\.[a-zA-Z0-9]+):(\d+)(?::\d+)?(?:-(\d+)(?::\d+)?)?",
    )
    .unwrap();
    let mut seen_spans = HashSet::new();
    for cap in location_regex.captures_iter(text) {
        let offset = cap.get(1).unwrap().start();
        let file_path = &cap[1];
        // Only the bare-path pass should skip a previously mentioned file.
        // Even an overflowing line number must not turn into a whole-file read.
        processed_paths.insert(file_path.to_owned());
        let Ok(start) = cap[2].parse::<usize>() else {
            continue;
        };
        let Ok(end) = cap.get(3).map(|m| m.as_str().parse::<usize>()).transpose() else {
            continue;
        };

        let mut add_span = |path: PathBuf| {
            if !seen_spans.insert((path.clone(), start, end)) {
                return;
            }
            if is_ignored_by_gitignore(&path) || (!allow_tests && is_test_file(&path)) {
                if debug_mode {
                    eprintln!("DEBUG: Skipping ignored or excluded file: {path:?}");
                }
                return;
            }
            processed_paths.insert(path.to_string_lossy().into_owned());
            results.push((offset, (path, Some(start), end, None, None)));
        };

        if file_path.contains('*') || file_path.contains('{') {
            if let Ok(paths) = glob(file_path) {
                for entry in paths.flatten() {
                    add_span(entry);
                }
            }
        } else {
            let path = resolve_path(file_path).unwrap_or_else(|err| {
                if debug_mode {
                    eprintln!("DEBUG: Failed to resolve path '{file_path}': {err}");
                }
                PathBuf::from(file_path)
            });
            add_span(path);
        }
    }

    // Finally, match file paths without line numbers or symbols
    // But only if they haven't been processed already
    // Allow more flexible word boundaries including after punctuation and symbols
    // Regex pattern that supports both Unix and Windows paths
    // On Windows, paths can contain backslashes, tildes (in short names), and colons (for drive letters)
    let simple_file_regex =
        Regex::new(r"(?:^|[\s\r\n\*\(\)\[\]\{\}<>;,!?])([a-zA-Z]:[\\\/])?([a-zA-Z0-9_\-./\\~\*\{\}]+\.[a-zA-Z0-9]+)")
            .unwrap();

    for cap in simple_file_regex.captures_iter(text) {
        let offset = cap.get(2).unwrap().start();
        // Combine the optional drive letter (group 1) with the path (group 2)
        let drive = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        let path_part = cap.get(2).unwrap().as_str();
        let file_path = format!("{drive}{path_part}");
        let file_path = file_path.as_str();

        if debug_mode {
            eprintln!("DEBUG: simple_file_regex matched: '{file_path}'");
        }

        // Skip if we've already processed this path with a symbol, line number, or range
        if !processed_paths.contains(file_path) {
            // Handle glob pattern
            if file_path.contains('*') || file_path.contains('{') {
                if let Ok(paths) = glob(file_path) {
                    for entry in paths.flatten() {
                        let path_str = entry.to_string_lossy().to_string();
                        if !processed_paths.contains(&path_str) {
                            // Check if the file should be ignored or is a test file
                            let is_test = is_test_file(&entry);
                            let should_include =
                                !is_ignored_by_gitignore(&entry) && (allow_tests || !is_test);
                            if should_include {
                                processed_paths.insert(path_str);
                                results.push((offset, (entry, None, None, None, None)));
                            } else if debug_mode {
                                if is_ignored_by_gitignore(&entry) {
                                    eprintln!("DEBUG: Skipping ignored file: {entry:?}");
                                } else if !allow_tests && is_test {
                                    eprintln!("DEBUG: Skipping test file: {entry:?}");
                                }
                            }
                        }
                    }
                }
            } else {
                // Check if the path needs special resolution
                if debug_mode {
                    eprintln!("DEBUG: Attempting to resolve path: '{file_path}'");
                }
                match resolve_path(file_path) {
                    Ok(path) => {
                        // Even if resolve_path returns Ok, we need to validate it's a real file
                        // resolve_path returns Ok(PathBuf::from(path)) for non-special paths
                        // Check if this is a special path (with language prefix or /dep/) or a Windows path
                        let is_windows_path = file_path.len() >= 2
                            && file_path.chars().nth(1) == Some(':')
                            && file_path
                                .chars()
                                .next()
                                .map(|c| c.is_ascii_alphabetic())
                                .unwrap_or(false);
                        let is_special_path = (file_path.contains(':') && !is_windows_path)
                            || file_path.starts_with("/dep/");

                        if !is_special_path {
                            // This is a regular path that resolve_path just passed through
                            // Apply our file path validation
                            if !is_likely_file_path(file_path) {
                                if debug_mode {
                                    eprintln!("DEBUG: Skipping '{file_path}' - appears to be a code construct, not a file path");
                                }
                                continue;
                            }

                            // Check if the file exists
                            if !path.exists()
                                && !file_path.contains('/')
                                && !file_path.contains('\\')
                            {
                                if debug_mode {
                                    eprintln!("DEBUG: Skipping non-existent path that doesn't look like a file: {file_path:?}");
                                }
                                continue;
                            }
                        }

                        let is_test = is_test_file(&path);
                        if !is_ignored_by_gitignore(&path) && (allow_tests || !is_test) {
                            results.push((offset, (path, None, None, None, None)));
                            processed_paths.insert(file_path.to_string());
                        } else if debug_mode {
                            if is_ignored_by_gitignore(&path) {
                                eprintln!("DEBUG: Skipping ignored file: {file_path:?}");
                            } else if !allow_tests && is_test {
                                eprintln!("DEBUG: Skipping test file: {file_path:?}");
                            }
                        }
                    }
                    Err(err) => {
                        if debug_mode {
                            eprintln!("DEBUG: Failed to resolve path '{file_path}': {err}");
                        }

                        // Fall back to the original path, but validate it first
                        if is_likely_file_path(file_path) {
                            let path = PathBuf::from(file_path);
                            // Only add if the file exists or matches common file patterns
                            if path.exists()
                                || (file_path.contains('/') || file_path.contains('\\'))
                            {
                                let is_test = is_test_file(&path);
                                if !is_ignored_by_gitignore(&path) && (allow_tests || !is_test) {
                                    results.push((offset, (path, None, None, None, None)));
                                    processed_paths.insert(file_path.to_string());
                                } else if debug_mode {
                                    if is_ignored_by_gitignore(&path) {
                                        eprintln!("DEBUG: Skipping ignored file: {file_path:?}");
                                    } else if !allow_tests && is_test {
                                        eprintln!("DEBUG: Skipping test file: {file_path:?}");
                                    }
                                }
                            } else if debug_mode {
                                eprintln!("DEBUG: Skipping non-existent path that doesn't look like a file: {file_path:?}");
                            }
                        } else if debug_mode {
                            eprintln!("DEBUG: Skipping '{file_path}' - appears to be a code construct, not a file path");
                        }
                    }
                }
            }
        }
    }

    // Parse bare paths last so explicit targets take precedence. Restore
    // mention order across passes, retaining expansion order within a glob.
    results.sort_by_key(|(offset, _)| *offset);
    results.into_iter().map(|(_, target)| target).collect()
}

fn normalize_symbol(symbol: &str) -> String {
    symbol.replace("::", ".").replace('\\', ".")
}

/// Parse a file path with optional line number or range (e.g., "file.rs:10" or "file.rs:1-60")
///
/// If allow_tests is false, test files will be filtered out.
pub fn parse_file_with_line(input: &str, allow_tests: bool) -> Vec<FilePathInfo> {
    let mut results = Vec::new();
    let debug_mode = std::env::var("PROBE_DEBUG").unwrap_or_default() == "1";

    // Remove any surrounding backticks or quotes, but not apostrophes within words
    // First check if the input starts and ends with the same quote character
    let first_char = input.chars().next().unwrap_or(' ');
    let last_char = input.chars().last().unwrap_or(' ');

    let cleaned_input = if (first_char == '`' || first_char == '\'' || first_char == '"')
        && first_char == last_char
    {
        // If the input is fully wrapped in quotes, remove them
        &input[1..input.len() - 1]
    } else {
        // Otherwise just trim any quotes at the beginning or end
        input.trim_matches(|c| c == '`' || c == '"')
    };

    // Replace language-specific path separators with . for universal symbol access
    // Note: We only replace these in the symbol part (after #), not in file paths
    // Rust & C++ & Ruby: :: -> . (e.g., "std::vector::new" -> "std.vector.new")
    // PHP: \ -> . (e.g., "App\Service\User" -> "App.Service.User")
    let cleaned_input = if let Some(hash_pos) = cleaned_input.find('#') {
        let (file_part, symbol_part) = cleaned_input.split_at(hash_pos + 1);
        let converted_symbol = normalize_symbol(symbol_part);
        format!("{}{}", &file_part[..hash_pos + 1], converted_symbol)
    } else {
        // No symbol part, just replace :: (but not \ to avoid breaking Windows paths)
        cleaned_input.replace("::", ".")
    };
    let cleaned_input = cleaned_input.as_str();

    // Check if this is a Windows absolute path (e.g., C:\, D:\, etc.)
    // We need to check this before splitting on ':' because Windows paths contain ':'
    let is_windows_path = cleaned_input.len() >= 3
        && cleaned_input.chars().nth(1) == Some(':')
        && cleaned_input
            .chars()
            .next()
            .map(|c| c.is_ascii_alphabetic())
            .unwrap_or(false)
        && (cleaned_input.chars().nth(2) == Some('\\')
            || cleaned_input.chars().nth(2) == Some('/'));

    // Check if the input contains a symbol reference (file#symbol or file#parent.child)
    if let Some((file_part, symbol)) = cleaned_input.split_once('#') {
        // For symbol references, we don't have line numbers yet
        // We'll need to find the symbol in the file later
        let path = PathBuf::from(file_part);

        // If the path is absolute and exists, use it directly
        if path.is_absolute() && path.exists() {
            let is_test = is_test_file(&path);
            if !is_ignored_by_gitignore(&path) && (allow_tests || !is_test) {
                // Symbol can be a simple name or a dot-separated path (e.g., "Class.method")
                results.push((path, None, None, Some(symbol.to_string()), None));
            }
        } else {
            // Try special path resolution for relative paths or special syntax
            match resolve_path(file_part) {
                Ok(resolved_path) => {
                    let is_test = is_test_file(&resolved_path);
                    if !is_ignored_by_gitignore(&resolved_path) && (allow_tests || !is_test) {
                        // Symbol can be a simple name or a dot-separated path (e.g., "Class.method")
                        results.push((resolved_path, None, None, Some(symbol.to_string()), None));
                    }
                }
                Err(err) => {
                    if std::env::var("PROBE_DEBUG").unwrap_or_default() == "1" {
                        eprintln!("DEBUG: Failed to resolve path '{file_part}': {err}");
                    }

                    // Fall back to the original path if it exists
                    if path.exists() {
                        let is_test = is_test_file(&path);
                        if !is_ignored_by_gitignore(&path) && (allow_tests || !is_test) {
                            // Symbol can be a simple name or a dot-separated path (e.g., "Class.method")
                            results.push((path, None, None, Some(symbol.to_string()), None));
                        }
                    } else if debug_mode {
                        eprintln!("DEBUG: Path does not exist: {file_part}");
                    }
                }
            }
        }
        return results;
    } else if cleaned_input.contains(':') {
        // Handle line ranges in both Windows and Unix paths
        let (file_part, rest) = if is_windows_path {
            // For Windows paths, we need to find the colon after the drive letter
            // Format: C:\path\to\file.ext:5-10
            if let Some(colon_pos) = cleaned_input[2..].find(':') {
                let actual_pos = colon_pos + 2; // Adjust for the skipped first 2 characters
                (
                    &cleaned_input[..actual_pos],
                    &cleaned_input[actual_pos + 1..],
                )
            } else {
                // No line range found, treat as file-only path
                (cleaned_input, "")
            }
        } else {
            // For Unix paths, split on the first colon
            cleaned_input.split_once(':').unwrap()
        };

        // Extract the line specification from the rest (which might contain more colons)
        let line_spec = rest.split(':').next().unwrap_or("");

        // If there's no line specification (empty rest), treat as file-only path
        if line_spec.is_empty() {
            // No line number specified, just a file path
            match resolve_path(file_part) {
                Ok(path) => {
                    let is_test = is_test_file(&path);
                    if !is_ignored_by_gitignore(&path) && (allow_tests || !is_test) {
                        results.push((path, None, None, None, None));
                    }
                }
                Err(err) => {
                    if debug_mode {
                        eprintln!("DEBUG: Failed to resolve path '{file_part}': {err}");
                    }

                    // Fall back to the original path
                    let path = PathBuf::from(file_part);
                    let is_test = is_test_file(&path);
                    if !is_ignored_by_gitignore(&path) && (allow_tests || !is_test) {
                        results.push((path, None, None, None, None));
                    }
                }
            }
            return results;
        }

        // A diagnostic may also include columns on each endpoint. Ignore
        // the columns, retaining the entire line span just as stdin does.
        let range = line_spec.split_once('-').or_else(|| {
            let (_, tail) = rest.split_once(':')?;
            let (column, end) = tail.split_once('-')?;
            let end = end.split(':').next()?;
            if column.is_empty()
                || !column.bytes().all(|b| b.is_ascii_digit())
                || end.is_empty()
                || !end.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            Some((line_spec, end))
        });
        if let Some((start_str, end_str)) = range {
            let start_num = start_str.parse::<usize>().ok();
            let end_num = end_str.parse::<usize>().ok();

            if let (Some(start), Some(end)) = (start_num, end_num) {
                // Handle glob pattern
                if file_part.contains('*') || file_part.contains('{') {
                    // Use WalkBuilder to respect .gitignore
                    let base_dir = std::path::Path::new(".");
                    let mut builder = WalkBuilder::new(base_dir);
                    // Follow symlinks by default. Loop detection is handled by walkdir internally.
                    builder.follow_links(true);
                    builder.git_ignore(true);
                    builder.git_global(true);
                    builder.git_exclude(true);

                    // Also try glob for backward compatibility
                    if let Ok(paths) = glob(file_part) {
                        for entry in paths.flatten() {
                            // Check if the file should be ignored or is a test file
                            let is_test = is_test_file(&entry);
                            let should_include =
                                !is_ignored_by_gitignore(&entry) && (allow_tests || !is_test);
                            if should_include {
                                results.push((entry, Some(start), Some(end), None, None));
                            }
                        }
                    }
                } else {
                    // First check if the path is absolute or relative
                    let path = PathBuf::from(file_part);

                    // If the path is absolute and exists, use it directly
                    if path.is_absolute() && path.exists() {
                        let is_test = is_test_file(&path);
                        if allow_tests || !is_test {
                            results.push((path, Some(start), Some(end), None, None));
                        }
                    } else {
                        // Try special path resolution for relative paths or special syntax
                        match resolve_path(file_part) {
                            Ok(resolved_path) => {
                                let is_test = is_test_file(&resolved_path);
                                if !is_ignored_by_gitignore(&resolved_path)
                                    && (allow_tests || !is_test)
                                {
                                    results.push((
                                        resolved_path,
                                        Some(start),
                                        Some(end),
                                        None,
                                        None,
                                    ));
                                }
                            }
                            Err(err) => {
                                if std::env::var("PROBE_DEBUG").unwrap_or_default() == "1" {
                                    eprintln!("DEBUG: Failed to resolve path '{file_part}': {err}");
                                }

                                // Fall back to the original path if it exists
                                if path.exists() {
                                    let is_test = is_test_file(&path);
                                    if allow_tests || !is_test {
                                        results.push((path, Some(start), Some(end), None, None));
                                    }
                                } else if debug_mode {
                                    eprintln!("DEBUG: Path does not exist: {file_part}");
                                }
                            }
                        }
                    }
                }
            }
        } else {
            // Try to parse as a single line number
            let line_num = line_spec.parse::<usize>().ok();

            if let Some(num) = line_num {
                // Handle glob pattern
                if file_part.contains('*') || file_part.contains('{') {
                    // Use WalkBuilder to respect .gitignore
                    if let Ok(paths) = glob(file_part) {
                        for entry in paths.flatten() {
                            // Check if the file should be ignored or is a test file
                            let is_test = is_test_file(&entry);
                            let should_include =
                                !is_ignored_by_gitignore(&entry) && (allow_tests || !is_test);
                            if should_include {
                                // Create a HashSet with just this line number
                                let mut lines_set = HashSet::new();
                                lines_set.insert(num);
                                results.push((entry, Some(num), None, None, Some(lines_set)));
                            }
                        }
                    }
                } else {
                    // First check if the path is absolute or relative
                    let path = PathBuf::from(file_part);

                    // If the path is absolute and exists, use it directly
                    if path.is_absolute() && path.exists() {
                        let is_test = is_test_file(&path);
                        if !is_ignored_by_gitignore(&path) && (allow_tests || !is_test) {
                            // Create a HashSet with just this line number
                            let mut lines_set = HashSet::new();
                            lines_set.insert(num);
                            results.push((path, Some(num), None, None, Some(lines_set)));
                        }
                    } else {
                        // Try special path resolution for relative paths or special syntax
                        match resolve_path(file_part) {
                            Ok(resolved_path) => {
                                let is_test = is_test_file(&resolved_path);
                                if !is_ignored_by_gitignore(&resolved_path)
                                    && (allow_tests || !is_test)
                                {
                                    // Create a HashSet with just this line number
                                    let mut lines_set = HashSet::new();
                                    lines_set.insert(num);
                                    results.push((
                                        resolved_path,
                                        Some(num),
                                        None,
                                        None,
                                        Some(lines_set),
                                    ));
                                }
                            }
                            Err(err) => {
                                if std::env::var("PROBE_DEBUG").unwrap_or_default() == "1" {
                                    eprintln!("DEBUG: Failed to resolve path '{file_part}': {err}");
                                }

                                // Fall back to the original path if it exists
                                if path.exists() {
                                    let is_test = is_test_file(&path);
                                    if !is_ignored_by_gitignore(&path) && (allow_tests || !is_test)
                                    {
                                        // Create a HashSet with just this line number
                                        let mut lines_set = HashSet::new();
                                        lines_set.insert(num);
                                        results.push((
                                            path,
                                            Some(num),
                                            None,
                                            None,
                                            Some(lines_set),
                                        ));
                                    }
                                } else if debug_mode {
                                    eprintln!("DEBUG: Path does not exist: {file_part}");
                                }
                            }
                        }
                    }
                }
            }
        }
    } else {
        // No line number or symbol specified, just a file path
        // Handle glob pattern
        if cleaned_input.contains('*') || cleaned_input.contains('{') {
            if let Ok(paths) = glob(cleaned_input) {
                for entry in paths.flatten() {
                    // Check if the file should be ignored or is a test file
                    let is_test = is_test_file(&entry);
                    let should_include =
                        !is_ignored_by_gitignore(&entry) && (allow_tests || !is_test);
                    if should_include {
                        results.push((entry, None, None, None, None));
                    }
                }
            }
        } else {
            // First check if the path is absolute or relative
            let path = PathBuf::from(cleaned_input);

            // If the path is absolute and exists, use it directly
            if path.is_absolute() && path.exists() {
                let is_test = is_test_file(&path);
                if !is_ignored_by_gitignore(&path) && (allow_tests || !is_test) {
                    results.push((path, None, None, None, None));
                }
            } else {
                // Try special path resolution for relative paths or special syntax
                match resolve_path(cleaned_input) {
                    Ok(resolved_path) => {
                        let is_test = is_test_file(&resolved_path);
                        if !is_ignored_by_gitignore(&resolved_path) && (allow_tests || !is_test) {
                            results.push((resolved_path, None, None, None, None));
                        }
                    }
                    Err(err) => {
                        // If resolution fails, log the error and try with the original path
                        if debug_mode {
                            eprintln!("DEBUG: Failed to resolve path '{cleaned_input}': {err}");
                        }

                        // Fall back to the original path if it exists
                        if path.exists() {
                            let is_test = is_test_file(&path);
                            if !is_ignored_by_gitignore(&path) && (allow_tests || !is_test) {
                                results.push((path, None, None, None, None));
                            }
                        } else if debug_mode {
                            eprintln!("DEBUG: Path does not exist: {cleaned_input}");
                        }
                    }
                }
            }
        }
    }

    results
}

// File arguments, pasted text and diffs all use the same discovery
// helpers. Restore the caller's policy even on an early return.
thread_local! {
    static CUSTOM_IGNORES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    static NO_GITIGNORE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) struct IgnoreScope {
    patterns: Vec<String>,
    no_gitignore: bool,
}

impl IgnoreScope {
    pub(super) fn enter(patterns: &[String], no_gitignore: bool) -> Self {
        Self {
            patterns: CUSTOM_IGNORES.replace(patterns.to_vec()),
            no_gitignore: NO_GITIGNORE.replace(no_gitignore),
        }
    }
}

impl Drop for IgnoreScope {
    fn drop(&mut self) {
        CUSTOM_IGNORES.set(std::mem::take(&mut self.patterns));
        NO_GITIGNORE.set(self.no_gitignore);
    }
}

pub(super) fn is_ignored_by_gitignore(path: &std::path::Path) -> bool {
    is_ignored_path(path, NO_GITIGNORE.get())
}

pub(super) fn is_ignored_path(path: &std::path::Path, no_gitignore: bool) -> bool {
    // Check if debug mode is enabled
    let debug_mode = std::env::var("PROBE_DEBUG").unwrap_or_default() == "1";

    // Simple check for common ignore patterns in the path
    // Normalize path separators for cross-platform compatibility
    let path_str = path.to_string_lossy().replace('\\', "/");

    // Check for common ignore directory patterns directly in the path
    // These patterns should match directory boundaries, not arbitrary substrings
    let common_directory_patterns = [
        "/node_modules/",
        "/vendor/",
        "/target/", // target directory (Rust)
        "/.git/",
        "/.svn/",
        "/.hg/",
        "/.idea/", // .idea directory (IntelliJ)
        "/.vscode/",
        "/__pycache__/", // __pycache__ directory (Python)
    ];

    // Also check for paths that start with these directory names (for root level)
    let common_root_directory_patterns = [
        "node_modules/",
        "vendor/",
        "target/",
        ".git/",
        ".svn/",
        ".hg/",
        ".idea/",
        ".vscode/",
        "__pycache__/",
    ];

    let custom_patterns = CUSTOM_IGNORES.with(|cell| cell.borrow().clone());
    if path_str
        .rsplit_once('/')
        .is_some_and(|(dirs, _)| dirs.split('/').any(|s| matches!(s, "build" | "dist")))
    {
        let Ok(absolute) = std::path::absolute(path) else {
            return true;
        };
        let Some(root) = crate::search::file_list_cache::packaged_source_root(&absolute) else {
            return true;
        };
        // An absolute target may have been copied from an earlier search
        // rooted at this package, while extract runs from its parent.
        if let Ok(relative) = absolute.strip_prefix(root) {
            if custom_patterns
                .iter()
                .any(|pattern| glob::Pattern::new(pattern).is_ok_and(|g| g.matches_path(relative)))
            {
                return true;
            }
        }
        if super::ranges::package_ignored(&absolute, root, no_gitignore).unwrap_or(true) {
            return true;
        }
    }

    // Check if the path contains any of the common ignore directory patterns
    for pattern in &common_directory_patterns {
        if path_str.contains(pattern) {
            if debug_mode {
                eprintln!(
                    "DEBUG: File {path:?} is ignored (contains directory pattern '{pattern}')"
                );
            }
            return true;
        }
    }

    // Check if the path starts with any of the root ignore directory patterns
    for pattern in &common_root_directory_patterns {
        if path_str.starts_with(pattern) {
            if debug_mode {
                eprintln!(
                    "DEBUG: File {path:?} is ignored (starts with directory pattern '{pattern}')"
                );
            }
            return true;
        }
    }

    // Also check if the path ends with these directories (for root level matching)
    // Since we normalized path separators to forward slashes, we only need to check forward slash patterns
    let path_lowercase = path_str.to_lowercase();
    if path_lowercase.ends_with("/node_modules")
        || path_lowercase.ends_with("/.git")
        || path_lowercase.ends_with("/.svn")
        || path_lowercase.ends_with("/.hg")
        || path_lowercase.ends_with("/.idea")
        || path_lowercase.ends_with("/.vscode")
        || path_lowercase.ends_with("/__pycache__")
    {
        if debug_mode {
            eprintln!("DEBUG: File {path:?} is ignored (ends with ignore directory)");
        }
        return true;
    }

    // Check if the path contains any of the custom ignore patterns (keep original logic for custom patterns)
    for pattern in &custom_patterns {
        if path_str.contains(pattern) {
            if debug_mode {
                eprintln!("DEBUG: File {path:?} is ignored (contains custom pattern '{pattern}')");
            }
            return true;
        }
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn test_extract_file_paths_with_markdown_bold() {
        let text = "**tests/common/mod.rs#is_language_server_ready (lines 610-706)**: This function determines when language servers are ready.";
        let results = extract_file_paths_from_text(text, true);

        assert_eq!(results.len(), 1);
        let (path, start, end, symbol, _) = &results[0];
        assert_eq!(path.to_string_lossy(), "tests/common/mod.rs");
        assert_eq!(*start, None);
        assert_eq!(*end, None);
        assert_eq!(symbol.as_ref().unwrap(), "is_language_server_ready");
    }

    #[test]
    fn test_extract_file_paths_with_markdown_italic() {
        let text = "*src/main.rs:42* - some important line";
        let results = extract_file_paths_from_text(text, true);

        assert_eq!(results.len(), 1);
        let (path, start, end, symbol, _) = &results[0];
        assert_eq!(path.to_string_lossy(), "src/main.rs");
        assert_eq!(*start, Some(42));
        assert_eq!(*end, None);
        assert_eq!(*symbol, None);
    }

    #[test]
    fn test_extract_file_paths_with_markdown_strikethrough() {
        let text = "~~old/path.rs~~ and new **path/to/file.rs#function_name**";
        let results = extract_file_paths_from_text(text, true);

        assert_eq!(results.len(), 2);

        // Check that both files are found (order may vary)
        let file_names: Vec<String> = results
            .iter()
            .map(|(path, _, _, _, _)| path.to_string_lossy().to_string())
            .collect();

        assert!(file_names.contains(&"old/path.rs".to_string()));
        assert!(file_names.contains(&"path/to/file.rs".to_string()));

        // Check that the symbol was extracted for the function
        let symbol_result = results
            .iter()
            .find(|(path, _, _, _, _)| path.to_string_lossy() == "path/to/file.rs");
        assert!(symbol_result.is_some());
        assert_eq!(symbol_result.unwrap().3.as_ref().unwrap(), "function_name");
    }

    #[test]
    fn test_extract_file_paths_with_mixed_markdown() {
        let text = r#"
**CRITICAL FILES:**

**tests/file1.rs#test_function (line 100)**: Description
*src/file2.go:50-60* - another file
~~old/deprecated.py~~
`quoted/file.js:10`
        "#;

        let results = extract_file_paths_from_text(text, true);

        // Should find all 4 files despite markdown formatting
        assert_eq!(results.len(), 4);

        let file_names: Vec<String> = results
            .iter()
            .map(|(path, _, _, _, _)| path.to_string_lossy().to_string())
            .collect();

        assert!(file_names.contains(&"tests/file1.rs".to_string()));
        assert!(file_names.contains(&"src/file2.go".to_string()));
        assert!(file_names.contains(&"old/deprecated.py".to_string()));
        assert!(file_names.contains(&"quoted/file.js".to_string()));
    }

    #[test]
    fn test_extract_preserves_apostrophes_in_words() {
        let text = "Here's a file path: src/main.rs:42 that shouldn't break.";
        let results = extract_file_paths_from_text(text, true);

        assert_eq!(results.len(), 1);
        let (path, start, _, _, _) = &results[0];
        assert_eq!(path.to_string_lossy(), "src/main.rs");
        assert_eq!(*start, Some(42));
    }

    #[test]
    fn test_flexible_word_boundaries() {
        let text = "Error in (src/main.rs:100) and [tests/test.rs#test_func]";
        let results = extract_file_paths_from_text(text, true);

        assert_eq!(results.len(), 2);

        // Check that both files are found (order may vary)
        let file_names: Vec<String> = results
            .iter()
            .map(|(path, _, _, _, _)| path.to_string_lossy().to_string())
            .collect();

        assert!(file_names.contains(&"src/main.rs".to_string()));
        assert!(file_names.contains(&"tests/test.rs".to_string()));

        // Check the specific line number for src/main.rs
        let main_result = results
            .iter()
            .find(|(path, _, _, _, _)| path.to_string_lossy() == "src/main.rs");
        assert!(main_result.is_some());
        assert_eq!(main_result.unwrap().1, Some(100));

        // Check the symbol for tests/test.rs
        let test_result = results
            .iter()
            .find(|(path, _, _, _, _)| path.to_string_lossy() == "tests/test.rs");
        assert!(test_result.is_some());
        assert_eq!(test_result.unwrap().3.as_ref().unwrap(), "test_func");
    }

    #[test]
    fn stdin_preserves_distinct_locations_in_one_file() {
        for (input, expected) in [
            (
                "core.go:78-79\ncore.go:275-276\ncore.go:78-79\n",
                vec![(78, Some(79)), (275, Some(276))],
            ),
            (
                "core.go:78\ncore.go:275\ncore.go:78:9\n",
                vec![(78, None), (275, None)],
            ),
            (
                "core.go:78:4, core.go:78-79, core.go:78-80, core.go:78",
                vec![(78, None), (78, Some(79)), (78, Some(80))],
            ),
            (
                "core.go:3:1-8:9, core.go:5:4-10:8, core.go:3-8",
                vec![(3, Some(8)), (5, Some(10))],
            ),
        ] {
            let paths = extract_file_paths_from_text(input, true);
            let spans: Vec<_> = paths
                .iter()
                .map(|(path, start, end, _, _)| {
                    assert_eq!(path, &PathBuf::from("core.go"));
                    (start.unwrap(), *end)
                })
                .collect();
            assert_eq!(spans, expected, "{input}");
        }
    }

    #[test]
    fn stdin_preserves_mention_order_across_bare_paths_spans_and_symbols() {
        let text = "See **src/z.py:9:4**, then [handler](../src/a.py#Outer.Inner.run), \
                    ~~src/m.rs~~ and src/z.py:3-5. Last: src/z.py#finish.";
        assert_eq!(
            extract_file_paths_from_text(text, true),
            vec![
                (PathBuf::from("src/z.py"), Some(9), None, None, None),
                (
                    PathBuf::from("../src/a.py"),
                    None,
                    None,
                    Some("Outer.Inner.run".into()),
                    None,
                ),
                (PathBuf::from("src/m.rs"), None, None, None, None),
                (PathBuf::from("src/z.py"), Some(3), Some(5), None, None),
                (
                    PathBuf::from("src/z.py"),
                    None,
                    None,
                    Some("finish".into()),
                    None,
                ),
            ]
        );
    }

    #[test]
    fn stdin_qualified_symbols_match_positional_selectors() {
        for target in [
            "./src/main.rs#Thing::run",
            "src/item.py#Outer.Item.load",
            r"src/user.php#App\Services\User::find",
        ] {
            let input = format!("See {target}. Next step:");
            let pasted = extract_file_paths_from_text(&input, true);
            assert_eq!(pasted.len(), 1, "{target}");
            assert_eq!(pasted, parse_file_with_line(target, true), "{target}");
        }
    }

    #[test]
    fn stdin_file_uri_keeps_the_qualified_selector_and_location_order() {
        let text = "file:///src/z.py:9:4 and file:///src/z.py#Owner.run";
        let paths = extract_file_paths_from_text(text, true);
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0].0, PathBuf::from("///src/z.py"));
        assert_eq!(paths[0].0, paths[1].0);
        assert_eq!(paths[0].1, Some(9));
        assert_eq!(paths[1].3.as_deref(), Some("Owner.run"));
    }

    #[test]
    fn stdin_keeps_explicit_targets_without_adding_bare_mentions() {
        let input = "src/lib.rs and `src/lib.rs:4-6`, src/lib.rs#entry, src/lib.rs:8:3; \
                     src/lib.rs, src/main.rs, src/main.rs. locals.nodes and each.value";
        let paths = extract_file_paths_from_text(input, true);
        assert_eq!(paths.len(), 4);
        assert!(paths.contains(&(
            PathBuf::from("src/lib.rs"),
            None,
            None,
            Some("entry".into()),
            None
        )));
        assert!(paths.contains(&(PathBuf::from("src/lib.rs"), Some(4), Some(6), None, None)));
        assert!(paths.contains(&(PathBuf::from("src/lib.rs"), Some(8), None, None, None)));
        assert!(paths.contains(&(PathBuf::from("src/main.rs"), None, None, None, None)));
    }

    #[test]
    fn stdin_filters_ignored_and_test_paths_for_every_span() {
        let input = "src/parser_test.go:9 src/parser_test.go:12-15 \
                     vendor/lib.go:8 vendor/lib.go:10-11";
        assert!(extract_file_paths_from_text(input, false).is_empty());
        let paths = extract_file_paths_from_text(input, true);
        assert_eq!(paths.len(), 2);
        assert!(paths
            .iter()
            .all(|entry| entry.0 == PathBuf::from("src/parser_test.go")));
    }

    #[test]
    fn stdin_does_not_expand_overflowing_locations_to_whole_files() {
        let huge = format!("{}0", usize::MAX);
        let input = format!("src/lib.rs:{huge} src/main.rs:5-{huge}");
        assert!(extract_file_paths_from_text(&input, true).is_empty());
    }

    #[test]
    fn test_markdown_line_ranges_with_formatting() {
        let text =
            "Check **src/parser.rs:100-150** and *tests/unit.rs:50-75* for the implementation.";
        let results = extract_file_paths_from_text(text, true);

        assert_eq!(results.len(), 2);

        // Check both files are found
        let file_names: Vec<String> = results
            .iter()
            .map(|(path, _, _, _, _)| path.to_string_lossy().to_string())
            .collect();

        assert!(file_names.contains(&"src/parser.rs".to_string()));
        assert!(file_names.contains(&"tests/unit.rs".to_string()));

        // Check line ranges
        let parser_result = results
            .iter()
            .find(|(path, _, _, _, _)| path.to_string_lossy() == "src/parser.rs");
        assert!(parser_result.is_some());
        assert_eq!(parser_result.unwrap().1, Some(100));
        assert_eq!(parser_result.unwrap().2, Some(150));

        let test_result = results
            .iter()
            .find(|(path, _, _, _, _)| path.to_string_lossy() == "tests/unit.rs");
        assert!(test_result.is_some());
        assert_eq!(test_result.unwrap().1, Some(50));
        assert_eq!(test_result.unwrap().2, Some(75));
    }

    #[test]
    fn test_markdown_code_blocks_with_file_paths() {
        let text = r#"
Here's the code snippet:

```rust
// Check `src/main.rs:42` for the main function
// Also see **lib/utils.rs#helper_function**
```

More details in ~~old/readme.md~~ and *docs/guide.md:10-20*.
        "#;
        let results = extract_file_paths_from_text(text, true);

        assert_eq!(results.len(), 4);

        let file_names: Vec<String> = results
            .iter()
            .map(|(path, _, _, _, _)| path.to_string_lossy().to_string())
            .collect();

        assert!(file_names.contains(&"src/main.rs".to_string()));
        assert!(file_names.contains(&"lib/utils.rs".to_string()));
        assert!(file_names.contains(&"old/readme.md".to_string()));
        assert!(file_names.contains(&"docs/guide.md".to_string()));
    }

    #[test]
    fn test_nested_markdown_formatting() {
        let text =
            "***Important file: `src/config.rs:25`*** and ~~***deprecated: `old/legacy.py`***~~";
        let results = extract_file_paths_from_text(text, true);

        assert_eq!(results.len(), 2);

        let file_names: Vec<String> = results
            .iter()
            .map(|(path, _, _, _, _)| path.to_string_lossy().to_string())
            .collect();

        assert!(file_names.contains(&"src/config.rs".to_string()));
        assert!(file_names.contains(&"old/legacy.py".to_string()));

        // Verify line number is preserved
        let config_result = results
            .iter()
            .find(|(path, _, _, _, _)| path.to_string_lossy() == "src/config.rs");
        assert!(config_result.is_some());
        assert_eq!(config_result.unwrap().1, Some(25));
    }

    #[test]
    fn test_markdown_links_with_file_paths() {
        let text = r#"
See [main.rs](src/main.rs:100) and [test file](tests/integration.rs#setup_test) for details.
Also check [**important file**](config/settings.json:42) and [*deprecated*](~~old/file.py~~).
        "#;
        let results = extract_file_paths_from_text(text, true);

        assert_eq!(results.len(), 4);

        let file_names: Vec<String> = results
            .iter()
            .map(|(path, _, _, _, _)| path.to_string_lossy().to_string())
            .collect();

        assert!(file_names.contains(&"src/main.rs".to_string()));
        assert!(file_names.contains(&"tests/integration.rs".to_string()));
        assert!(file_names.contains(&"config/settings.json".to_string()));
        assert!(file_names.contains(&"old/file.py".to_string()));
    }

    #[test]
    fn test_markdown_tables_with_file_paths() {
        let text = r#"
| File | Function | Line |
|------|----------|------|
| **src/main.rs** | `main` | 42 |
| *lib/parser.rs:100-150* | `parse_input` | 125 |
| ~~old/deprecated.rs#old_func~~ | `legacy` | 50 |
        "#;
        let results = extract_file_paths_from_text(text, true);

        assert_eq!(results.len(), 3);

        let file_names: Vec<String> = results
            .iter()
            .map(|(path, _, _, _, _)| path.to_string_lossy().to_string())
            .collect();

        assert!(file_names.contains(&"src/main.rs".to_string()));
        assert!(file_names.contains(&"lib/parser.rs".to_string()));
        assert!(file_names.contains(&"old/deprecated.rs".to_string()));
    }

    #[test]
    fn test_complex_punctuation_boundaries() {
        let text = r#"
Errors: {src/error.rs:25}, (tests/unit.rs#test_error), [lib/handler.rs:100-200],
<config/app.toml:10>, "docs/readme.md#installation", 'scripts/build.sh:50'.
        "#;
        let results = extract_file_paths_from_text(text, true);

        // Just verify we get some results - the exact count may vary based on parsing
        assert!(
            !results.is_empty(),
            "Should detect at least some file paths"
        );

        let file_names: Vec<String> = results
            .iter()
            .map(|(path, _, _, _, _)| path.to_string_lossy().to_string())
            .collect();

        // Verify that at least some common patterns work
        let has_rust_file = file_names.iter().any(|name| name.ends_with(".rs"));
        let has_config_file = file_names
            .iter()
            .any(|name| name.contains("config") || name.ends_with(".toml"));

        assert!(
            has_rust_file || has_config_file,
            "Should detect at least some file patterns"
        );
    }

    #[test]
    fn test_real_world_github_issue_format() {
        let text = r#"
**CRITICAL FILES AND FUNCTIONS TO ANALYZE:**

**src/server.rs#start_server (lines 100-150)**: Server startup is failing with timeout errors.

**tests/integration_test.rs#test_server_startup (line 25)**: Test is flaky and needs investigation.

**config/settings.toml:42**: Default timeout value is too low.

*Additional files to check:*
- `lib/networking.rs:75-100` - connection handling
- ~~old/legacy_server.rs~~ - deprecated implementation
- **docs/troubleshooting.md#timeout-issues** - known issues

See also: [main.rs](src/main.rs:10) and [utils](lib/utils.rs#helper_functions).
        "#;
        let results = extract_file_paths_from_text(text, true);

        assert_eq!(results.len(), 8);

        let file_names: Vec<String> = results
            .iter()
            .map(|(path, _, _, _, _)| path.to_string_lossy().to_string())
            .collect();

        // Verify all files are detected
        assert!(file_names.contains(&"src/server.rs".to_string()));
        assert!(file_names.contains(&"tests/integration_test.rs".to_string()));
        assert!(file_names.contains(&"config/settings.toml".to_string()));
        assert!(file_names.contains(&"lib/networking.rs".to_string()));
        assert!(file_names.contains(&"old/legacy_server.rs".to_string()));
        assert!(file_names.contains(&"docs/troubleshooting.md".to_string()));
        assert!(file_names.contains(&"src/main.rs".to_string()));
        assert!(file_names.contains(&"lib/utils.rs".to_string()));

        // Verify specific patterns
        let server_result = results
            .iter()
            .find(|(path, _, _, _, _)| path.to_string_lossy() == "src/server.rs");
        assert!(server_result.is_some());
        assert_eq!(server_result.unwrap().3.as_ref().unwrap(), "start_server");

        let config_result = results
            .iter()
            .find(|(path, _, _, _, _)| path.to_string_lossy() == "config/settings.toml");
        assert!(config_result.is_some());
        assert_eq!(config_result.unwrap().1, Some(42));

        let networking_result = results
            .iter()
            .find(|(path, _, _, _, _)| path.to_string_lossy() == "lib/networking.rs");
        assert!(networking_result.is_some());
        assert_eq!(networking_result.unwrap().1, Some(75));
        assert_eq!(networking_result.unwrap().2, Some(100));
    }

    #[test]
    fn test_edge_cases_and_false_positives() {
        let text = r#"
Don't match these: **not.a.file**, *just.bold.text*, ~~strike.through.words~~.
But do match: **src/real.rs:10**, email@example.com, and `config/app.json:25`.
Also: version 1.2.3, but not file.extension.that.is.too.long.to.be.real.
        "#;
        let results = extract_file_paths_from_text(text, true);

        // The regex may match more patterns than expected, so just verify basic behavior
        assert!(
            !results.is_empty(),
            "Should detect at least some file paths"
        );

        let file_names: Vec<String> = results
            .iter()
            .map(|(path, _, _, _, _)| path.to_string_lossy().to_string())
            .collect();

        // Should match the intended file paths
        assert!(file_names.contains(&"src/real.rs".to_string()));
        assert!(file_names.contains(&"config/app.json".to_string()));

        // The regex might pick up some false positives due to flexible boundaries
        // This is acceptable as long as the intended files are detected
    }

    #[test]
    fn test_is_likely_file_path() {
        // Test valid file paths
        assert!(is_likely_file_path("src/main.rs"));
        assert!(is_likely_file_path("path/to/file.go"));
        assert!(is_likely_file_path("test.js"));
        assert!(is_likely_file_path("module.tf")); // Terraform files should be valid
        assert!(is_likely_file_path("module.h")); // module.h is a valid C header file

        // Test code constructs that should be filtered out
        assert!(!is_likely_file_path("locals.nodes"));
        assert!(!is_likely_file_path("each.value"));
        assert!(!is_likely_file_path("each.key"));
        assert!(!is_likely_file_path("local.nodes"));
        assert!(!is_likely_file_path("var.name"));
        assert!(!is_likely_file_path("self.value"));
        assert!(!is_likely_file_path("this.size"));
        assert!(!is_likely_file_path("data.count"));
        assert!(!is_likely_file_path("resource.type"));

        // Test common properties that should be filtered
        assert!(!is_likely_file_path("something.length"));
        assert!(!is_likely_file_path("array.push"));
        assert!(!is_likely_file_path("object.toString"));

        // Edge cases - files with paths should be valid
        assert!(is_likely_file_path("path/module.h")); // With path, module.h is valid
        assert!(is_likely_file_path("src/local.go")); // With path, local.go is valid
    }

    #[test]
    fn test_is_likely_file_path_filters_code_constructs() {
        // Test that our is_likely_file_path function correctly identifies code constructs
        assert!(!is_likely_file_path("locals.nodes"));
        assert!(!is_likely_file_path("local.nodes"));
        assert!(!is_likely_file_path("each.value"));
        assert!(!is_likely_file_path("each.key"));
        assert!(!is_likely_file_path("data.count"));

        // But allows real file patterns
        assert!(is_likely_file_path("module.h.nodes")); // This might be a real file
        assert!(is_likely_file_path("output.txt"));
        assert!(is_likely_file_path("data.json"));
    }

    #[test]
    fn test_extract_file_paths_filters_code_constructs() {
        // Create temporary real files that should be found
        use std::fs;
        use std::io::Write;

        let temp_dir = std::env::temp_dir();
        let src_dir = temp_dir.join("test_extract_src");
        let tests_dir = temp_dir.join("test_extract_tests");

        // Create directories and files
        let _ = fs::create_dir_all(&src_dir);
        let _ = fs::create_dir_all(&tests_dir);

        let main_file = src_dir.join("main.rs");
        let test_file = tests_dir.join("test.go");

        let mut f1 = fs::File::create(&main_file).unwrap();
        writeln!(f1, "fn main() {{}}").unwrap();

        let mut f2 = fs::File::create(&test_file).unwrap();
        writeln!(f2, "package main").unwrap();

        let main_path = main_file.to_str().unwrap();
        let test_path = test_file.to_str().unwrap();

        let text = format!(
            r#"
        The module.h.nodes output that feeds into the node pool creation:
        - Line 47-51: output "nodes" with filtering logic
        - Line 49: for key, value in local.nodes: key => tonumber(value) if tonumber(value) != 0
        - Line 1-22: locals.nodes definition showing which pools should exist
        - each.value was not properly set
        - each.key should reference the instance

        Actual files:
        - {main_path}:42
        - {test_path}:100-200
        "#
        );

        let results = extract_file_paths_from_text(&text, true);

        // Should only extract actual file paths, not code constructs
        let file_names: Vec<String> = results
            .iter()
            .map(|(path, _, _, _, _)| path.to_string_lossy().to_string())
            .collect();

        println!(
            "DEBUG: Extracted {} files: {file_names:?}",
            file_names.len()
        );

        // Should find these files
        assert!(
            file_names.contains(&main_path.to_string()),
            "Should contain main.rs path: {main_path}"
        );
        assert!(
            file_names.contains(&test_path.to_string()),
            "Should contain test.go path: {test_path}"
        );

        // Should NOT find these code constructs (they don't exist as files)
        // Since our filtering checks for file existence, these shouldn't be included
        let unwanted_patterns = [
            "locals.nodes",
            "each.value",
            "each.key",
            "local.nodes",
            "module.h.nodes",
        ];
        for pattern in &unwanted_patterns {
            let found = file_names.iter().any(|f| f.ends_with(pattern));
            if found {
                println!("ERROR: Found unwanted pattern '{pattern}' in file list");
                println!("  Full file list: {file_names:?}");
            }
            assert!(!found, "Unexpectedly found pattern: {pattern}");
        }

        // Should have exactly 2 valid files
        assert_eq!(results.len(), 2, "Should have exactly 2 valid files");

        // Clean up
        let _ = fs::remove_file(&main_file);
        let _ = fs::remove_file(&test_file);
        let _ = fs::remove_dir(&src_dir);
        let _ = fs::remove_dir(&tests_dir);
    }

    #[test]
    fn test_windows_path_parsing() {
        // Test that Windows paths are correctly identified and not split on the drive colon
        let windows_paths = vec![
            "C:\\Users\\test\\file.rs",
            "D:\\Projects\\code\\main.go",
            "C:/Users/test/file.rs",                       // Forward slashes
            "E:\\RUNNER~1\\AppData\\Local\\Temp\\test.tf", // Short name format
        ];

        for path in windows_paths {
            let results = parse_file_with_line(path, true);
            assert_eq!(results.len(), 1, "Failed to parse Windows path: {path}");
            // The path should be returned as-is (converted to PathBuf)
            assert_eq!(results[0].0, PathBuf::from(path));
            // Should have no line numbers or symbols
            assert_eq!(results[0].1, None);
            assert_eq!(results[0].2, None);
            assert_eq!(results[0].3, None);
        }

        // Test that Windows paths with line numbers still work
        let path_with_line = "C:\\Users\\test\\file.rs:42";
        let results = parse_file_with_line(path_with_line, true);
        // Note: This will NOT parse the line number because we treat the whole thing as a Windows path
        // This is a limitation but prevents the path from being incorrectly split at the drive colon
        assert_eq!(results.len(), 1);
    }

    #[test]
    fn test_parse_file_with_unsupported_extension() {
        // Test that unsupported extensions don't cause failures when they exist
        use std::fs;
        use std::io::Write;

        // Create a temporary terraform file for testing in a subdirectory
        let temp_dir = std::env::temp_dir();
        let test_dir = temp_dir.join("parse_test_dir");
        let _ = fs::create_dir_all(&test_dir);
        let test_file = test_dir.join("main.tf");

        let mut file = fs::File::create(&test_file).unwrap();
        writeln!(file, "resource \"test\" \"example\" {{").unwrap();
        writeln!(file, "  name = \"test\"").unwrap();
        writeln!(file, "}}").unwrap();
        // Ensure the file is flushed to disk
        file.flush().unwrap();
        drop(file);

        // Verify the file was created
        assert!(
            test_file.exists(),
            "Test file was not created: {test_file:?}"
        );

        // Test extracting from a .tf file
        let file_str = test_file.to_str().unwrap();
        let results = parse_file_with_line(file_str, true);

        // Should return the file even though .tf is not a supported tree-sitter language
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, test_file);

        // Clean up
        let _ = fs::remove_file(&test_file);
        let _ = fs::remove_dir(&test_dir);
    }

    #[test]
    fn test_github_files_not_ignored() {
        use tempfile::TempDir;

        let temp_dir = TempDir::new().unwrap();

        // Create .github directory structure
        let github_dir = temp_dir.path().join(".github");
        let workflows_dir = github_dir.join("workflows");
        fs::create_dir_all(&workflows_dir).unwrap();

        // Create a GitHub workflow file
        let workflow_file = workflows_dir.join("ci.yml");
        fs::write(&workflow_file, "name: CI\non: [push, pull_request]\n").unwrap();

        // Create a regular .git directory that SHOULD be ignored
        let git_dir = temp_dir.path().join(".git");
        fs::create_dir_all(&git_dir).unwrap();
        let git_config = git_dir.join("config");
        fs::write(&git_config, "[core]\n    repositoryformatversion = 0\n").unwrap();

        // Test that .github files are NOT ignored
        let results = parse_file_with_line(&workflow_file.to_string_lossy(), true);
        assert_eq!(
            results.len(),
            1,
            ".github workflow file should not be ignored"
        );
        assert_eq!(results[0].0, workflow_file);

        // Test that .git files ARE still ignored
        let git_results = parse_file_with_line(&git_config.to_string_lossy(), true);
        assert_eq!(git_results.len(), 0, ".git config file should be ignored");
    }

    #[test]
    fn test_gitignore_file_not_ignored() {
        use tempfile::TempDir;

        let temp_dir = TempDir::new().unwrap();

        // Create a .gitignore file
        let gitignore_file = temp_dir.path().join(".gitignore");
        fs::write(&gitignore_file, "*.log\ntmp/\n").unwrap();

        // Test that .gitignore files are NOT ignored
        let results = parse_file_with_line(&gitignore_file.to_string_lossy(), true);
        assert_eq!(results.len(), 1, ".gitignore file should not be ignored");
        assert_eq!(results[0].0, gitignore_file);
    }

    #[test]
    fn test_git_directory_patterns() {
        use std::path::PathBuf;

        // Test various path patterns with .git in them
        let test_cases = vec![
            // These should NOT be ignored (false positives we're fixing)
            (".github/workflows/ci.yml", false),
            ("docs/.github/issue_template.md", false),
            ("project/.gitignore", false),
            ("src/.gitkeep", false),
            ("config/git_config.toml", false),
            ("digital_assets/logo.png", false),
            // These SHOULD be ignored (actual .git directory files)
            (".git/config", true),
            (".git/HEAD", true),
            ("project/.git/index", true),
            ("repo/.git/hooks/pre-commit", true),
            ("nested/path/.git/objects/abc123", true),
        ];

        for (path_str, should_be_ignored) in test_cases {
            let path = PathBuf::from(path_str);
            let is_ignored = super::is_ignored_by_gitignore(&path);

            if should_be_ignored {
                assert!(is_ignored, "Path '{path_str}' should be ignored but wasn't");
            } else {
                assert!(
                    !is_ignored,
                    "Path '{path_str}' should NOT be ignored but was"
                );
            }
        }
    }

    #[test]
    fn test_github_workflow_line_ranges() {
        use tempfile::TempDir;

        let temp_dir = TempDir::new().unwrap();

        // Create .github directory structure
        let github_dir = temp_dir.path().join(".github");
        let workflows_dir = github_dir.join("workflows");
        fs::create_dir_all(&workflows_dir).unwrap();

        // Create a GitHub workflow file with multiple lines
        let workflow_file = workflows_dir.join("test.yml");
        let workflow_content = r#"name: Test Workflow
on:
  push:
    branches: [ main ]
  pull_request:
    branches: [ main ]

jobs:
  test:
    runs-on: ubuntu-latest
    steps:
    - uses: actions/checkout@v2
    - name: Run tests
      run: |
        echo "Running tests"
        cargo test
"#;
        fs::write(&workflow_file, workflow_content).unwrap();

        // Test extracting specific line ranges
        let line_range_input = format!("{}:5-10", workflow_file.to_string_lossy());
        let results = parse_file_with_line(&line_range_input, true);

        assert_eq!(
            results.len(),
            1,
            "Should extract line range from .github workflow file"
        );
        assert_eq!(results[0].0, workflow_file);
        assert_eq!(results[0].1, Some(5)); // start line
        assert_eq!(results[0].2, Some(10)); // end line
    }

    #[test]
    fn test_rust_double_colon_syntax_conversion() {
        use tempfile::TempDir;

        let temp_dir = TempDir::new().unwrap();

        // Create a temporary Rust file
        let rust_file = temp_dir.path().join("test.rs");
        let rust_content = r#"
pub struct TestStruct;

impl TestStruct {
    pub fn new() -> Self {
        Self
    }

    pub fn method(&self) -> String {
        "test".to_string()
    }
}

impl Default for TestStruct {
    fn default() -> Self {
        Self::new()
    }
}
"#;
        fs::write(&rust_file, rust_content).unwrap();

        let rust_file_str = rust_file.to_string_lossy();

        // Test that :: syntax gets converted to . syntax for symbol extraction
        let double_colon_input = format!("{rust_file_str}#TestStruct::new");
        let results = parse_file_with_line(&double_colon_input, true);

        assert_eq!(results.len(), 1, "Should parse file with :: syntax");
        assert_eq!(results[0].0, rust_file);
        assert_eq!(results[0].1, None); // no line number
        assert_eq!(results[0].2, None); // no end line
        assert_eq!(results[0].3, Some("TestStruct.new".to_string())); // :: converted to .
        assert_eq!(results[0].4, None); // no specific line set

        // Test that . syntax still works (no regression)
        let dot_input = format!("{rust_file_str}#TestStruct.method");
        let dot_results = parse_file_with_line(&dot_input, true);

        assert_eq!(dot_results.len(), 1, "Should parse file with . syntax");
        assert_eq!(dot_results[0].0, rust_file);
        assert_eq!(dot_results[0].3, Some("TestStruct.method".to_string()));

        // Test multiple :: conversions
        let complex_input = format!("{rust_file_str}#TestStruct::Default::default");
        let complex_results = parse_file_with_line(&complex_input, true);

        assert_eq!(complex_results.len(), 1, "Should parse complex :: syntax");
        assert_eq!(complex_results[0].0, rust_file);
        assert_eq!(
            complex_results[0].3,
            Some("TestStruct.Default.default".to_string())
        );
    }

    #[test]
    fn test_multi_language_path_syntax_conversion() {
        use tempfile::TempDir;

        let temp_dir = TempDir::new().unwrap();

        // Create test files for different languages
        let cpp_file = temp_dir.path().join("test.cpp");
        let php_file = temp_dir.path().join("test.php");
        let ruby_file = temp_dir.path().join("test.rb");

        // Write minimal content to each file
        fs::write(&cpp_file, "class TestClass {};").unwrap();
        fs::write(&php_file, "<?php class TestClass {}").unwrap();
        fs::write(&ruby_file, "class TestClass; end").unwrap();

        let cpp_file_str = cpp_file.to_string_lossy();
        let php_file_str = php_file.to_string_lossy();
        let ruby_file_str = ruby_file.to_string_lossy();

        // Test C++ :: syntax conversion
        let cpp_input = format!("{cpp_file_str}#std::vector::push_back");
        let cpp_results = parse_file_with_line(&cpp_input, true);

        assert_eq!(cpp_results.len(), 1, "Should parse C++ :: syntax");
        assert_eq!(cpp_results[0].0, cpp_file);
        assert_eq!(cpp_results[0].3, Some("std.vector.push_back".to_string()));

        // Test PHP \ syntax conversion
        let php_input = format!(r"{php_file_str}#App\Services\UserService");
        let php_results = parse_file_with_line(&php_input, true);

        assert_eq!(php_results.len(), 1, "Should parse PHP \\ syntax");
        assert_eq!(php_results[0].0, php_file);
        assert_eq!(
            php_results[0].3,
            Some("App.Services.UserService".to_string())
        );

        // Test Ruby :: syntax conversion
        let ruby_input = format!("{ruby_file_str}#ActiveRecord::Base::find");
        let ruby_results = parse_file_with_line(&ruby_input, true);

        assert_eq!(ruby_results.len(), 1, "Should parse Ruby :: syntax");
        assert_eq!(ruby_results[0].0, ruby_file);
        assert_eq!(
            ruby_results[0].3,
            Some("ActiveRecord.Base.find".to_string())
        );

        // Test mixed PHP syntax (both \ and ::)
        let mixed_input = format!(r"{php_file_str}#App\Namespace::Class::method");
        let mixed_results = parse_file_with_line(&mixed_input, true);

        assert_eq!(
            mixed_results.len(),
            1,
            "Should parse mixed \\ and :: syntax"
        );
        assert_eq!(mixed_results[0].0, php_file);
        assert_eq!(
            mixed_results[0].3,
            Some("App.Namespace.Class.method".to_string())
        );
    }
}
