//! Explicit, numbered line matches. Keep the ordinary ranked search unchanged.
use super::{cli::LineArgs, SearchParams};
use anyhow::{ensure, Context, Result};
use probe_code::search::{
    file_list_cache::line_inventory, search_tokens::count_tokens, timeout::start_timeout_thread,
};
use rayon::prelude::*;
use regex::{Regex, RegexBuilder};
use std::{
    collections::BTreeSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

const FILE_LIMIT: u64 = 8 * 1024 * 1024;
// Keep the in-flight source budget at 16 × 8 MiB, even on a dense tree.
const NARROW: usize = 16;
const SMALL_FILE: u64 = 1024 * 1024;
const WIDE: usize = NARROW * (FILE_LIMIT / SMALL_FILE) as usize;
const SHORT: &str = "... omitted\n";

struct Page {
    text: String,
    bytes: usize,
    tokens: usize,
    left: usize,
    omitted: bool,
    cut: usize,
    counted: bool,
    full: bool,
    fallback: String,
}

impl Page {
    // Remember where a notice can fit. A complete reply needs no reserve.
    fn push(&mut self, prefix: &str, rows: &str) -> bool {
        let size = prefix.len() + rows.len();
        if size > self.bytes {
            return false;
        }
        // A byte-pair token represents at least one byte. Most narrow searches
        // finish without loading a vocabulary. Count the prefix once if needed.
        if !self.counted && self.text.len() + size + SHORT.len() <= self.tokens {
            self.text.push_str(prefix);
            self.text.push_str(rows);
            self.bytes -= size;
            if self.bytes >= SHORT.len() {
                self.cut = self.text.len();
            }
            return true;
        }
        if !self.counted {
            self.tokens -= count_tokens(&self.text);
            self.counted = true;
        }
        let cost = count_tokens(prefix) + count_tokens(rows);
        if cost > self.tokens {
            return false;
        }
        self.text.push_str(prefix);
        self.text.push_str(rows);
        self.tokens -= cost;
        self.bytes -= size;
        if self.bytes >= SHORT.len() && self.tokens >= count_tokens(SHORT) {
            self.cut = self.text.len();
        }
        true
    }

    // Keep the first useful address if adding an omission notice forces us
    // to roll back the very first group, e.g. a large -B on a tiny page.
    fn remember(&mut self, header: &str, n: usize, row: &str) {
        if !self.text.is_empty() || self.cut > 0 {
            return;
        }
        let location = format!("{header}Match at line {}\n", n + 1);
        let fits = |s: &str| {
            s.len() + SHORT.len() <= self.bytes
                && (s.len() + SHORT.len() <= self.tokens
                    || count_tokens(s) + count_tokens(SHORT) <= self.tokens)
        };
        if header.len() + row.len() + SHORT.len() <= self.bytes {
            let whole = format!("{header}{row}");
            if fits(&whole) {
                self.fallback = whole;
                return;
            }
        }
        if self.fallback.is_empty() && fits(&location) {
            self.fallback = location;
        }
    }

    fn render(&mut self, name: &str, src: &str, re: &Regex, options: &LineArgs) {
        use std::fmt::Write;
        let before = options.before_context.or(options.context).unwrap_or(0);
        let after = options.after_context.or(options.context).unwrap_or(0);
        let mut local = options.per_file.unwrap_or(usize::MAX);
        let header = format!("File: {name}\n");
        let mut printed = None;
        let mut cursor = src.lines().enumerate().peekable();
        let mut hits = src
            .lines()
            .enumerate()
            .filter_map(|(n, line)| re.is_match(line).then_some(n))
            .peekable();
        while let Some(hit) = hits.next() {
            if self.left == 0 || local == 0 {
                self.full = self.left == 0;
                self.omitted = true;
                break;
            }
            let prefix = |first| match printed {
                None => header.as_str(),
                Some(prev) if prev + 1 != first => "...\n",
                _ => "",
            };
            // Consume the leading context and hit atomically. Do not spend the
            // last tokens on a preamble that leaves the match itself invisible.
            let mut rows = String::new();
            let mut first = hit;
            let start = hit.saturating_sub(before);
            for (n, line) in cursor.by_ref() {
                if n == hit {
                    let row = format!("{}: {line}\n", n + 1);
                    self.remember(&header, n, &row);
                    rows.push_str(&row);
                    if !self.push(prefix(first), &rows) {
                        self.omitted = true;
                        if !self.push(prefix(hit), &row) {
                            // Preserve the address of an oversized first hit.
                            // Count it towards both caps even if a later row fits.
                            if !self.text.is_empty()
                                || !self.push(&header, &format!("Match at line {}\n", n + 1))
                            {
                                self.full = true;
                                return;
                            }
                        }
                    }
                    printed = Some(n);
                    self.left -= 1;
                    local -= 1;
                    break;
                }
                if n >= start && rows.len() <= self.bytes {
                    first = first.min(n);
                    writeln!(rows, "{}- {line}", n + 1).unwrap();
                }
            }
            // Stop before the next hit, so its label and limits are handled once.
            let until = hit.saturating_add(after);
            while let Some(&(n, line)) = cursor.peek() {
                if n > until || hits.peek() == Some(&n) {
                    break;
                }
                if !self.push("", &format!("{}- {line}\n", n + 1)) {
                    self.omitted = true;
                    self.full = true;
                    return;
                }
                cursor.next();
                printed = Some(n);
            }
            if self.tokens < 2 || self.bytes < 4 {
                self.full = hits.peek().is_some();
                self.omitted |= self.full;
                break;
            }
        }
    }
}

enum Scan {
    Miss,
    Hit(String),
    Deferred,
}

fn read(path: &Path, re: &Regex, limit: u64) -> Result<Scan> {
    ensure!(
        path.canonicalize()? == path && probe_code::path_safety::is_file_no_follow(path),
        "Source path changed"
    );
    let file = fs::File::open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= FILE_LIMIT,
        "Expected a regular source file up to 8 MiB"
    );
    scan_source(file, metadata.len(), re, limit)
}

fn scan_source(file: impl Read, size: u64, re: &Regex, limit: u64) -> Result<Scan> {
    if size > limit {
        return Ok(Scan::Deferred);
    }
    let mut src = String::with_capacity(size as usize + 1);
    let mut reader = file.take(limit + 1);
    let result = reader.read_to_string(&mut src);
    // A growing file can also cross the small-file cutoff mid-character.
    if limit < FILE_LIMIT && reader.limit() == 0 {
        return Ok(Scan::Deferred);
    }
    result?;
    ensure!(
        src.len() as u64 <= FILE_LIMIT && !src.contains('\0'),
        "Expected UTF-8 source up to 8 MiB"
    );
    Ok(if src.lines().any(|line| re.is_match(line)) {
        Scan::Hit(src)
    } else {
        Scan::Miss
    })
}

// Apply positive globs to the normal inventory. Passing them to the walker as
// overrides would also admit ignored files and could change directory traversal.
fn line_includes(patterns: &[String]) -> Result<Option<ignore::overrides::Override>> {
    if patterns.is_empty() {
        return Ok(None);
    }
    let mut builder = ignore::overrides::OverrideBuilder::new("");
    for pattern in patterns {
        // The ignore parser trims trailing spaces and consumes one leading slash.
        // Reject ambiguous suffixes and keep ./ anchored after redundant slashes.
        let glob = pattern.trim_start_matches("./").trim_start_matches('/');
        ensure!(
            glob == glob.trim_end() && !glob.contains("//") && !glob.split('/').any(|p| matches!(p, "." | "..")),
            "Use a relative --include glob with '/' separators, no trailing spaces or parent components."
        );
        ensure!(
            !glob.trim().is_empty() && !glob.starts_with(['!', '#']),
            "Expected a positive file glob for --include. Use --ignore for exclusions."
        );
        ensure!(
            !glob.ends_with('/'),
            "Expected a file glob for --include. For a directory, pass its path separately or use a glob such as 'src/**'."
        );
        if glob.len() < pattern.len() {
            // A leading slash anchors even a basename to the root of this inventory.
            builder.add(&format!("/{glob}"))
        } else {
            builder.add(glob)
        }
        .context("Invalid --include glob")?;
    }
    Ok(Some(builder.build().context("Invalid --include glob")?))
}

// Resolve every explicit root before walking the first one. A failed batch
// should tell the caller which inputs to fix without disclosing resolved paths.
fn line_roots(paths: &[PathBuf], cwd: &Path) -> Result<Vec<PathBuf>> {
    let mut roots = Vec::with_capacity(paths.len());
    let mut missing = Vec::new();
    let mut count = 0;
    let mut missing_glob = false;
    for (index, input) in paths.iter().enumerate() {
        if probe_code::search::file_list_cache::is_ignored_root(input) {
            continue;
        }
        let path = input.components().as_path();
        ensure!(
            !probe_code::path_safety::is_symlink_or_junction(path),
            "Choose a source file or directory directly."
        );
        match path.canonicalize() {
            Ok(root) => {
                ensure!(
                    root.is_file() || root.is_dir(),
                    "Expected a regular file or directory."
                );
                roots.push(root);
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                count += 1;
                let label = path.to_string_lossy();
                missing_glob |= label.contains(['*', '?', '['])
                    || (label.contains('{') && label.contains(',') && label.contains('}'));
                if missing.len() < 6 {
                    let name = path.strip_prefix(cwd).unwrap_or(path);
                    // Bound diagnostics even for very long or deeply nested paths.
                    let label = if name.as_os_str().len() <= 240 {
                        format!(" {name:?}")
                    } else {
                        String::new()
                    };
                    missing.push(format!("#{}{label}", index + 1));
                }
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("Cannot access search path #{}.", index + 1))
            }
        }
    }
    if count > 0 {
        if count > missing.len() {
            missing.push(format!("{} more", count - missing.len()));
        }
        let retry = if missing_glob {
            "Check literal paths. For relative globs, keep a common root and quote each pattern, e.g. . --include 'src/*.rs' --include 'lib/*.go'."
        } else {
            "Correct the paths and retry."
        };
        anyhow::bail!(
            "Missing or invalid line search paths: {}. No files searched. {retry}",
            missing.join(", ")
        );
    }
    Ok(roots)
}

fn line_excludes(patterns: &[String]) -> Result<ignore::overrides::Override> {
    let mut rules = ignore::overrides::OverrideBuilder::new("");
    for pattern in patterns {
        rules
            .add(&format!("!{pattern}"))
            .context("Invalid --ignore pattern")?;
    }
    Ok(rules.build()?)
}

fn scan(params: &SearchParams, options: &LineArgs) -> Result<String> {
    ensure!(
        !params.pattern.is_empty() && !params.pattern.contains(['\r', '\n']),
        "Use a nonempty, single-line pattern."
    );
    let pattern = if options.regex {
        params.pattern.clone()
    } else {
        regex::escape(&params.pattern)
    };
    let limit = params.max_tokens.unwrap_or(20000);
    let bytes = params.max_bytes.unwrap_or(usize::MAX);
    let results = params.max_results.unwrap_or(usize::MAX);
    ensure!(
        limit >= 32 && bytes >= 24 && results != 0 && options.per_file != Some(0),
        "Line search needs at least 32 tokens, {} bytes and positive match limits.",
        24
    );
    let mut page = Page {
        text: String::new(),
        tokens: limit,
        cut: 0,
        counted: false,
        full: false,
        fallback: String::new(),
        bytes,
        left: results,
        omitted: false,
    };
    let cwd = std::env::current_dir()?.canonicalize()?;
    // Report independent input mistakes together before walking any directories.
    let re = RegexBuilder::new(&pattern)
        .case_insensitive(!options.regex)
        .build()
        .context("Invalid line regex. Use Rust regex syntax without slash delimiters.");
    let roots = line_roots(&params.paths, &cwd);
    let includes = line_includes(&options.include);
    let excludes = line_excludes(&params.ignore);
    let errors = [
        re.as_ref().err(),
        roots.as_ref().err(),
        includes.as_ref().err(),
        excludes.as_ref().err(),
    ];
    if errors.iter().flatten().count() > 1 {
        let details = errors
            .into_iter()
            .flatten()
            .map(|err| format!("{err:#}"))
            .collect::<Vec<_>>();
        anyhow::bail!("{}", details.join("\n"));
    }
    let (re, roots, includes, excludes) = (re?, roots?, includes?, excludes?);

    if roots.is_empty() && !params.paths.is_empty() {
        return Ok(if params.files_only {
            String::new()
        } else {
            format!("{}\n", super::IGNORED_SEARCH)
        });
    }

    // A file may be reached from several roots. Apply each containing
    // directory's exclusions to the union, even for paths outside the cwd.
    let mut scopes = BTreeSet::from([cwd.clone()]);
    let mut all = BTreeSet::new();
    let mut explicit = BTreeSet::new();
    let mut skipped = 0;
    for root in &roots {
        if root.is_file() {
            explicit.insert(root.clone());
        } else {
            scopes.insert(root.clone());
        }
    }
    let included = |file: &Path| {
        params.ignore.is_empty()
            || !file
                .ancestors()
                .filter(|p| scopes.contains(*p))
                .any(|root| {
                    let relative = file.strip_prefix(root).unwrap();
                    relative
                        .ancestors()
                        .take_while(|p| !p.as_os_str().is_empty())
                        .any(|p| excludes.matched(p, p != relative).is_ignore())
                })
    };
    // Only explain a miss in a specifically named directory or file glob. A file
    // excluded for another reason must not trigger an ineffective retry.
    let excluded_test = AtomicBool::new(false);
    for root in &roots {
        let track = !params.allow_tests
            && !explicit.contains(root)
            && (includes.is_some() || (roots.len() == 1 && root != &cwd));
        // An explicit file is a one-file inventory in its parent directory.
        // Moving the caller's cwd must not change a filter on the same roots.
        let base = if explicit.contains(root) {
            root.parent().unwrap_or(root)
        } else {
            root
        };
        let selected = |file: &Path| {
            includes.as_ref().is_none_or(|globs| {
                let relative = file.strip_prefix(base).unwrap_or(file);
                globs.matched(relative, false).is_whitelist()
            })
        };
        let observe = |file: &Path| {
            if selected(file) && included(file) {
                excluded_test.store(true, Ordering::Relaxed);
            }
        };
        let mut files = line_inventory(
            root,
            params.allow_tests,
            &params.ignore,
            params.language.as_deref(),
            params.no_gitignore,
            if track { Some(&observe) } else { None },
        )?;
        if includes.is_some() {
            files.retain(|file| selected(file));
        }
        all.extend(files);
    }
    if !params.ignore.is_empty() {
        all.retain(|p| included(p));
    }
    let files: Vec<PathBuf> = all.into_iter().collect();
    let tests_filtered = excluded_test.into_inner();
    if files.is_empty() {
        if tests_filtered {
            anyhow::bail!("No searchable files. Test files excluded. Retry with --allow-tests.");
        }
        if includes.is_some() {
            let tests = if params.allow_tests {
                ""
            } else {
                " For test directories add --allow-tests."
            };
            anyhow::bail!("No searchable files. Check --include against each search directory, language and exclusions.{tests}");
        }
        anyhow::bail!("No searchable files. Check the paths, language and exclusions.");
    }
    // A short page can finish in the first batch. For longer scans, let
    // workers check more files before waiting for the slowest one.
    let mut remaining = files.as_slice();
    let mut allow_wide = true;
    let mut narrow_next = true;
    'scan: while !remaining.is_empty() {
        let had_room = page.left != 0;
        let wide = allow_wide && !narrow_next && remaining.len() > NARROW;
        let (width, limit) = if wide {
            (WIDE, SMALL_FILE)
        } else {
            (NARROW, FILE_LIMIT)
        };
        let batch = &remaining[..remaining.len().min(width)];
        // Indexed parallel iteration preserves sorted paths, even at the limit.
        let group: Vec<_> = batch
            .par_iter()
            .map_init(|| re.clone(), |matcher, path| read(path, matcher, limit))
            .collect();
        for (i, (path, result)) in batch.iter().zip(group).enumerate() {
            let src = match result {
                Ok(Scan::Deferred) => {
                    // Drop the rest of this batch. Restart at this path with
                    // the full limit and keep large file reads parallel.
                    remaining = &remaining[i..];
                    allow_wide = false;
                    continue 'scan;
                }
                Ok(Scan::Hit(src)) => src,
                Ok(Scan::Miss) => continue,
                Err(e) if explicit.contains(path) => {
                    return Err(e.context("Cannot read the requested source file."))
                }
                Err(_) => {
                    skipped += 1;
                    continue;
                }
            };
            let Some(name) = path
                .strip_prefix(&cwd)
                .unwrap_or(path)
                .to_str()
                .filter(|s| !s.chars().any(char::is_control))
            else {
                page.omitted = true;
                continue;
            };
            page.render(name, &src, &re, options);
            if page.full {
                break 'scan;
            }
        }
        // After the last allowed hit, probe a small batch for a possible
        // omission notice. Resume normal throughput if there are no hits.
        narrow_next = had_room && page.left == 0;
        remaining = &remaining[batch.len()..];
    }
    if skipped > 0 {
        // SDK clients receive stdout. Never trade a source row for a notice
        // or append a second notice to a page already marked incomplete.
        let notice =
            format!("Skipped {skipped} unreadable, non-text or oversized files (8 MiB limit).\n");
        if page.omitted || page.text.is_empty() || !page.push("", &notice) {
            eprint!("{notice}");
        }
    }
    if page.omitted {
        page.text.truncate(page.cut);
        if page.text.is_empty() {
            page.text = page.fallback;
        }
        page.text.push_str(SHORT);
    } else if page.text.is_empty() {
        // A partial scan cannot establish absence. The qualified result fits
        // even the smallest permitted byte budget, without relying on stderr.
        let miss = if skipped == 0 {
            "No matching lines.\n"
        } else {
            "No hits. Files skipped.\n"
        };
        const RETRY: &str = "Test files excluded. Retry with --allow-tests.\n";
        if !tests_filtered || !page.push(miss, RETRY) {
            page.text.push_str(miss);
        }
    }
    ensure!(
        page.text.len() <= bytes && (page.text.len() <= limit || count_tokens(&page.text) <= limit),
        "Try a higher line search budget."
    );
    Ok(page.text)
}

pub(super) fn run(params: &SearchParams, options: &LineArgs) -> Result<()> {
    let timer = start_timeout_thread(params.timeout);
    let result = scan(params, options);
    timer.store(true, Ordering::SeqCst);
    print!("{}", result?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn growth_across_a_utf8_boundary_retries_without_hiding_invalid_source() {
        let re = Regex::new("hit").unwrap();
        // Simulate a file growing after stat. The small read ends halfway
        // through the first multibyte character.
        let bytes = "hit!λ".as_bytes();
        assert!(matches!(
            scan_source(bytes, 4, &re, 4).unwrap(),
            Scan::Deferred
        ));
        assert!(matches!(
            scan_source(bytes, 4, &re, FILE_LIMIT).unwrap(),
            Scan::Hit(_)
        ));
        assert!(scan_source(&b"hit\xff"[..], 4, &re, 4).is_err());
    }
}
