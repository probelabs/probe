//! Literal, inclusive source reads. Neither mode can move the first line.
use super::{file_paths, ExtractOptions, Issue, Kind, SearchResult};
use anyhow::{bail, ensure, Context, Result};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtractMode {
    Syntax,
    Exact,
    Bounded,
}

#[derive(Debug, thiserror::Error)]
#[error("File not found. Search again for a current location.")]
struct MissingFile;

/// Only bounded reads can omit targets. Budget errors always fail the batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    Strict,
    SkipMissing,
    KeepGoing,
}

pub(super) const MAX_LINES: usize = 400;

#[derive(Debug, thiserror::Error)]
#[error("Line range {start}-{end} exceeds the file (last line {last}). Search again for a current location.")]
struct OutsideFile {
    start: usize,
    end: usize,
    last: usize,
}

#[derive(Debug, thiserror::Error)]
#[error("Range exceeds {MAX_LINES} lines")]
struct TooLong;

pub(super) struct Batch<'a> {
    pub results: Vec<SearchResult>,
    pub eof: Vec<bool>,
    pub issues: Vec<Issue<'a>>,
}

pub(super) fn read(
    options: &ExtractOptions,
    mode: ExtractMode,
    policy: Policy,
) -> Result<Batch<'_>> {
    let flag = match mode {
        ExtractMode::Bounded => "--bounded-lines",
        ExtractMode::Exact => "--exact-lines",
        ExtractMode::Syntax => unreachable!(),
    };
    ensure!(
        !options.files.is_empty()
            && !options.diff
            && !options.from_clipboard
            && options.input_file.is_none()
            && options.format != "outline-diff",
        "{flag} requires explicit file:start-end targets without diff or input modes"
    );
    let mut results = Vec::with_capacity(options.files.len());
    let mut eof = Vec::new();
    let mut issues = Vec::new();
    let keep_going = policy == Policy::KeepGoing;
    let mut rules = RuleCache::for_batch(options.files.len());
    for (index, target) in options.files.iter().enumerate() {
        let (path, start, end) = parse(target)
            .with_context(|| format!("{flag} requires file:start-end targets, got {target:?}"))?;
        ensure!(
            start > 0 && start <= end,
            "Invalid line range {start}-{end}"
        );
        if !keep_going && end - start >= MAX_LINES {
            // The first chunk necessarily fits in usize because it ends
            // before the supplied end. Never inspect or echo the path here.
            let next = start + MAX_LINES;
            let last = end.min(next.saturating_add(MAX_LINES - 1));
            let first_end = next - 1;
            let mut plan = if mode == ExtractMode::Bounded {
                format!(
                    "Read {start}-{first_end} first. Unless at EOF, continue with {next}-{last}."
                )
            } else {
                format!("Use {start}-{first_end} and {next}-{last}.")
            };
            if last < end {
                if mode == ExtractMode::Bounded {
                    plan.push_str(&format!(" Repeat one span at a time until EOF or {end}."));
                } else {
                    plan.push_str(&format!(
                        " Repeat in spans of up to {MAX_LINES} lines until {end}."
                    ));
                }
            }
            if options.files.len() > 1 {
                plan.push_str(" Check all targets before retrying.");
            }
            bail!(
                "{flag} accepts up to {MAX_LINES} lines per target. No ranges returned. \
                 Target {} requested {start}-{end}. Repeat file:start-end per span. {plan}",
                index + 1
            );
        }
        let (hit, at_end) = match read_one(path, start, end, options, mode, &mut rules) {
            Ok(result) => result,
            Err(e) => {
                let kind = if policy != Policy::Strict && e.is::<MissingFile>() && absent(path) {
                    Kind::MissingFile
                } else if keep_going && e.is::<OutsideFile>() {
                    Kind::OutsideFile
                } else if keep_going && e.is::<TooLong>() {
                    Kind::RangeTooLong
                } else {
                    bail!("Error processing file {path:?}: {e}");
                };
                issues.push(Issue {
                    target_number: keep_going.then_some(index + 1),
                    file: path.to_string_lossy(),
                    symbol: None,
                    start: Some(start),
                    end: Some(end),
                    kind,
                    message: if let Some(stale) = e.downcast_ref::<OutsideFile>() {
                        format!("Start exceeds the file (last line {}). Search again for a current location.", stale.last).into()
                    } else {
                        kind.message().into()
                    },
                });
                continue;
            }
        };
        results.push(hit);
        if mode == ExtractMode::Bounded {
            eof.push(at_end);
        }
    }
    if results.is_empty() && keep_going {
        let details = issues
            .iter()
            .map(Issue::omission)
            .collect::<Vec<_>>()
            .join("\n");
        bail!("No ranges returned.\n{details}");
    }
    ensure!(
        !results.is_empty(),
        "All requested files are missing. Search again for current locations."
    );
    Ok(Batch {
        results,
        eof,
        issues,
    })
}

// Canonicalization also reports NotFound for a dangling link. Only skip a
// missing entry under an existing directory, never a broken link or I/O error.
fn absent(path: &Path) -> bool {
    // Strip trailing separators before checking a link at the leaf.
    let path: std::path::PathBuf = path.components().collect();
    for entry in path.ancestors() {
        if entry.as_os_str().is_empty() {
            return true;
        }
        match entry.symlink_metadata() {
            Ok(stat) => {
                return entry != path && (stat.is_dir() || (stat.is_symlink() && entry.is_dir()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return false,
        }
    }
    false
}

fn parse(target: &str) -> Option<(&Path, usize, usize)> {
    // Split from the right so a Windows drive or colon in a path is literal.
    let (path, lines) = target.rsplit_once(':')?;
    let (start, end) = lines.split_once('-')?;
    if path.is_empty() || !start.bytes().chain(end.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((Path::new(path), start.parse().ok()?, end.parse().ok()?))
}

#[derive(Clone, Copy)]
enum RuleSource {
    Global,
    LocalExclude,
    RepoRoot,
    Other,
}

// Reuse only the compiled globs, never a decision about a path. Each
// target still gets its own ancestor walk, source labels and rule reads.
#[derive(Default)]
pub(super) struct RuleCache {
    enabled: bool,
    files: Vec<CompiledRules>,
}

struct CompiledRules {
    base: OsString,
    file: OsString,
    bytes: Vec<u8>,
    matcher: Rc<Gitignore>,
}

impl RuleCache {
    pub(super) fn for_batch(targets: usize) -> Self {
        Self {
            enabled: targets > 1,
            ..Self::default()
        }
    }

    fn load(&mut self, base: &Path, file: &Path, len: u64) -> Result<Rc<Gitignore>> {
        // Bound retained matchers and bytes even for a batch spanning
        // unrelated trees. Stream large files without first reading a prefix.
        const MAX_FILES: usize = 8;
        const MAX_BYTES: u64 = 64 * 1024;
        if !self.enabled || len > MAX_BYTES {
            return compile_rules(base, file);
        }
        // Anchored globs use the raw prefix. Path equality merges extra separators.
        let previous = self
            .files
            .iter()
            .position(|entry| entry.base == base.as_os_str() && entry.file == file.as_os_str());
        if previous.is_none() && self.files.len() == MAX_FILES {
            return compile_rules(base, file);
        }
        let mut bytes = Vec::with_capacity(len as usize);
        fs::File::open(file)
            .and_then(|reader| reader.take(MAX_BYTES + 1).read_to_end(&mut bytes))
            .map_err(|e| anyhow::anyhow!("{}: {e}", file.display()))?;
        if let Some(i) = previous {
            if self.files[i].bytes == bytes {
                return Ok(Rc::clone(&self.files[i].matcher));
            }
            self.files.swap_remove(i);
        }
        // Keep the crate's tagged errors for invalid UTF-8 or a file
        // which grew beyond the limit after stat.
        let Ok(text) = std::str::from_utf8(&bytes) else {
            return compile_rules(base, file);
        };
        if bytes.len() as u64 > MAX_BYTES {
            return compile_rules(base, file);
        }
        // Compile precisely the bytes being cached. Like GitignoreBuilder::add,
        // strip the initial BOM, accept CRLF and retain valid globs after errors.
        let mut builder = GitignoreBuilder::new(base);
        for line in text.trim_start_matches('\u{feff}').lines() {
            let _ = builder.add_line(Some(file.to_owned()), line);
        }
        let matcher = Rc::new(builder.build()?);
        self.files.push(CompiledRules {
            base: base.as_os_str().to_owned(),
            file: file.as_os_str().to_owned(),
            bytes,
            matcher: Rc::clone(&matcher),
        });
        Ok(matcher)
    }
}

fn compile_rules(base: &Path, file: &Path) -> Result<Rc<Gitignore>> {
    let mut builder = GitignoreBuilder::new(base);
    if let Some(error) = builder.add(file) {
        if error.is_io() {
            return Err(error.into());
        }
    }
    Ok(Rc::new(builder.build()?))
}

fn add_rules(
    cache: &mut RuleCache,
    matchers: &mut Vec<(Rc<Gitignore>, RuleSource)>,
    base: &Path,
    file: &Path,
    source: RuleSource,
) -> Result<()> {
    if let Ok(meta) = file.symlink_metadata() {
        if meta.is_file() {
            matchers.push((cache.load(base, file, meta.len())?, source));
        }
    }
    Ok(())
}

// Explicit paths bypass directory traversal. Check each parent before
// reading its ignore rules: a child cannot re-include an excluded directory.
pub(super) fn package_ignored(path: &Path, root: &Path, no_gitignore: bool) -> Result<bool> {
    // .ignore is independent of --no-gitignore in the search walker.
    Ok(ignored_from(path, root, ".ignore", false)?
        || (!no_gitignore && git_exclusion(path, root, &mut RuleCache::default())?.is_some()))
}

fn git_exclusion<'a>(
    path: &'a Path,
    cwd: &Path,
    cache: &mut RuleCache,
) -> Result<Option<(RuleSource, &'a Path)>> {
    let directories = || path.ancestors().skip(1);
    let repo = directories().find(|dir| dir.join(".git").exists());
    let root = repo
        .or_else(|| directories().find(|dir| *dir == cwd))
        .or_else(|| path.parent())
        .context("Missing parent directory")?;
    exclusion_from(path, root, ".gitignore", repo.is_some(), cache)
}

pub(super) fn ignored_from(path: &Path, root: &Path, rules: &str, global: bool) -> Result<bool> {
    Ok(exclusion_from(path, root, rules, global, &mut RuleCache::default())?.is_some())
}

// Retain the rule source and the first blocked component in the same
// pass. An ignored directory prevents later file-level exceptions.
fn exclusion_from<'a>(
    path: &'a Path,
    root: &Path,
    rules: &str,
    global: bool,
    cache: &mut RuleCache,
) -> Result<Option<(RuleSource, &'a Path)>> {
    let mut matchers = Vec::new();
    if global {
        let (global, _) = GitignoreBuilder::new(root).build_global();
        matchers.push((Rc::new(global), RuleSource::Global));
        add_rules(
            cache,
            &mut matchers,
            root,
            &root.join(".git/info/exclude"),
            RuleSource::LocalExclude,
        )?;
    }
    let mut children: Vec<_> = path.ancestors().take_while(|p| *p != root).collect();
    children.reverse();
    for item in children {
        let parent = item.parent().context("Missing parent directory")?;
        let source = if global && parent == root && rules == ".gitignore" {
            RuleSource::RepoRoot
        } else {
            RuleSource::Other
        };
        add_rules(cache, &mut matchers, parent, &parent.join(rules), source)?;
        let directory = item != path;
        for (matcher, source) in matchers.iter().rev() {
            let matched = matcher.matched(item, directory);
            if matched.is_ignore() {
                return Ok(Some((*source, item)));
            }
            if matched.is_whitelist() {
                break;
            }
        }
    }
    Ok(None)
}

/// Apply the same file rules when proposing a literal read and executing it.
pub(crate) fn can_suggest(path: &Path) -> bool {
    suggested_path(path, &[]).is_some()
}

/// A copied extract action does not include ignore or test overrides.
pub(crate) fn suggested_path(path: &Path, ignores: &[String]) -> Option<std::path::PathBuf> {
    checked_path(path, false, false, ignores).ok()
}

pub(super) fn checked_path(
    path: &Path,
    allow_tests: bool,
    no_gitignore: bool,
    custom_ignores: &[String],
) -> Result<std::path::PathBuf> {
    checked_path_in_batch(
        path,
        allow_tests,
        no_gitignore,
        custom_ignores,
        &mut RuleCache::default(),
    )
}

pub(super) fn checked_path_in_batch(
    path: &Path,
    allow_tests: bool,
    no_gitignore: bool,
    custom_ignores: &[String],
    cache: &mut RuleCache,
) -> Result<PathBuf> {
    let real = path.canonicalize().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            anyhow::Error::new(MissingFile)
        } else {
            e.into()
        }
    })?;
    let absolute = std::path::absolute(path)?;
    // Preserve the final symlink name for ignore matching. A path such as
    // sub/../generated/link can otherwise evade a project-relative glob.
    // Only the canonical path is opened, never this lexical spelling.
    // Resolve directory aliases as well, even when the link's final target
    // is outside the repository and has no applicable ignore rules there.
    let entry = match (absolute.parent(), absolute.file_name()) {
        (Some(dir), Some(name)) => dir.canonicalize()?.join(name),
        _ => absolute.clone(),
    };
    let cwd = std::env::current_dir()?;
    for candidate in [&absolute, &real, &entry] {
        ensure!(
            allow_tests || !crate::language::is_test_file(candidate),
            "Use --allow-tests for a test file"
        );
        let excluded = custom_ignores.iter().any(|pattern| {
            glob::Pattern::new(pattern).is_ok_and(|glob| {
                glob.matches_path(candidate)
                    || glob.matches_path(path)
                    || candidate
                        .strip_prefix(&cwd)
                        .is_ok_and(|relative| glob.matches_path(relative))
            })
        });
        ensure!(
            !excluded && !file_paths::is_ignored_path(candidate, no_gitignore),
            "File excluded by an ignore pattern"
        );
    }
    if !no_gitignore {
        // A resolved alias may belong to a different repository. Never
        // attribute its rules to the caller or reveal its destination.
        if real != absolute || entry != real {
            ensure!(
                git_exclusion(&real, &cwd, cache)?.is_none()
                    && (real == absolute || git_exclusion(&absolute, &cwd, cache)?.is_none())
                    && (entry == real
                        || entry == absolute
                        || git_exclusion(&entry, &cwd, cache)?.is_none()),
                "File excluded by .gitignore"
            );
        } else if let Some((source, excluded)) = git_exclusion(&real, &cwd, cache)? {
            match source {
                RuleSource::RepoRoot if excluded != real && cwd.starts_with(excluded) =>
                    bail!("File excluded by .gitignore at the repository root. Check the rule that excludes this working directory or a parent directory."),
                RuleSource::LocalExclude => bail!("File excluded by .git/info/exclude"),
                RuleSource::Global => bail!("File excluded by global Git excludes"),
                _ => bail!("File excluded by .gitignore"),
            }
        }
    }
    ensure!(real.is_file(), "Expected a regular file");
    Ok(real)
}

fn read_one(
    path: &Path,
    start: usize,
    end: usize,
    options: &ExtractOptions,
    mode: ExtractMode,
    cache: &mut RuleCache,
) -> Result<(SearchResult, bool)> {
    let real = checked_path_in_batch(
        path,
        options.allow_tests,
        options.no_gitignore,
        &options.custom_ignores,
        cache,
    )?;
    let file = fs::File::open(&real)?;
    ensure!(file.metadata()?.is_file(), "Expected a regular file");
    // A recoverable length error must not mask a denied or non-file target.
    // Check the limit before reading any bytes.
    ensure!(end - start < MAX_LINES, TooLong);
    let mut reader = BufReader::new(file);
    // Bound the skipped prefix as well as the returned rows. Never treat
    // exhaustion of either work limit as the end of the source.
    let mut prefix = (&mut reader).take(16 * 1024 * 1024 + 1);
    let stale = |last: usize| anyhow::Error::new(OutsideFile { start, end, last });
    for n in 1..start {
        if prefix.skip_until(b'\n')? == 0 {
            return Err(stale(n - 1));
        }
        ensure!(prefix.limit() > 0, "Range starts beyond 16 MiB");
    }
    const LIMIT: usize = 256 * 1024;
    let mut code = Vec::new();
    let mut last = start - 1;
    for n in start..=end {
        let bytes = (&mut reader)
            .take((LIMIT + 1 - code.len()) as u64)
            .read_until(b'\n', &mut code)?;
        ensure!(code.len() <= LIMIT, "Range exceeds 256 KiB");
        if bytes == 0 {
            if n == start {
                return Err(stale(last));
            }
            if mode == ExtractMode::Exact {
                bail!("Line range {start}-{end} exceeds the file (last line {last}). Retry with {}:{start}-{last}", path.display());
            }
            break;
        }
        last = n;
    }
    let code = std::str::from_utf8(&code).context("Invalid UTF-8 in requested source lines")?;
    let eof = mode == ExtractMode::Bounded && reader.fill_buf()?.is_empty();
    Ok((
        SearchResult {
            file: path.to_string_lossy().into_owned(),
            lines: (start, last),
            code: code.lines().collect::<Vec<_>>().join("\n"),
            node_type: "range".to_owned(),
            ..Default::default()
        },
        eof,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn anchored_rules_preserve_the_raw_directory_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join(".gitignore"), "/masked.rs\n").unwrap();
        let mut alias = OsString::from("/");
        alias.push(root);
        let alias = Path::new(&alias);
        assert_eq!(root, alias);
        assert_ne!(root.as_os_str(), alias.as_os_str());
        let mut cache = RuleCache::for_batch(2);
        for base in [root, alias] {
            let rules = cache.load(base, &base.join(".gitignore"), 11).unwrap();
            assert!(rules.matched(base.join("masked.rs"), false).is_ignore());
        }
    }

    #[test]
    fn oversized_rules_use_the_streaming_parser_and_keep_the_last_rule() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join(".gitignore");
        fs::write(&path, format!("{}blocked.rs\n", "#\n".repeat(32768))).unwrap();
        let mut cache = RuleCache::for_batch(2);
        let mut rules = Vec::new();
        add_rules(&mut cache, &mut rules, root, &path, RuleSource::RepoRoot).unwrap();
        assert!(cache.files.is_empty());
        assert!(rules[0]
            .0
            .matched(root.join("blocked.rs"), false)
            .is_ignore());
    }

    #[test]
    fn full_cache_and_growth_after_stat_still_apply_rules() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut cache = RuleCache::for_batch(10);
        let file = root.join("growing");
        fs::write(&file, format!("{}last.rs\n", "#\n".repeat(32768))).unwrap();
        let rules = cache.load(root, &file, 4).unwrap();
        assert!(rules.matched(root.join("last.rs"), false).is_ignore());
        assert!(cache.files.is_empty());

        for i in 0..9 {
            let file = root.join(i.to_string());
            fs::write(&file, "private.rs\n").unwrap();
            let rules = cache.load(root, &file, 11).unwrap();
            assert!(rules.matched(root.join("private.rs"), false).is_ignore());
        }
        assert_eq!(cache.files.len(), 8);
    }

    #[test]
    fn batch_rules_reuse_exact_bytes_and_recheck_read_errors() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let file = root.join(".gitignore");
        let mut cache = RuleCache::for_batch(3);
        let rules = "\u{feff}/α.rs\r\n[z-a]\r\n/after.rs\r\n";
        fs::write(&file, rules).unwrap();
        let first = cache.load(root, &file, rules.len() as u64).unwrap();
        assert!(Rc::ptr_eq(
            &first,
            &cache.load(root, &file, rules.len() as u64).unwrap()
        ));
        assert!(first.matched(root.join("α.rs"), false).is_ignore());
        assert!(first.matched(root.join("after.rs"), false).is_ignore());

        // Same length, possibly the same timestamp.
        fs::write(&file, rules.replace('α', "β")).unwrap();
        let edited = cache.load(root, &file, rules.len() as u64).unwrap();
        assert!(edited.matched(root.join("α.rs"), false).is_none());
        assert!(edited.matched(root.join("β.rs"), false).is_ignore());

        fs::write(&file, b"ok.rs\n\xff\n").unwrap();
        let expected = RuleCache::default()
            .load(root, &file, rules.len() as u64)
            .unwrap_err();
        assert_eq!(
            cache
                .load(root, &file, rules.len() as u64)
                .unwrap_err()
                .to_string(),
            expected.to_string()
        );
        fs::remove_file(&file).unwrap();
        assert!(cache.load(root, &file, rules.len() as u64).is_err());
    }

    #[test]
    fn batch_rules_keep_anchored_patterns_and_exclude_sources_local() {
        let dir = tempfile::tempdir().unwrap();
        let mut cache = RuleCache::for_batch(4);
        for name in ["first", "second"] {
            let root = dir.path().join(name);
            fs::create_dir_all(root.join(".git/info")).unwrap();
            fs::write(root.join(".gitignore"), "/masked.rs\n").unwrap();
            let path = root.join("masked.rs");
            assert!(matches!(
                git_exclusion(&path, dir.path(), &mut cache).unwrap(),
                Some((RuleSource::RepoRoot, _))
            ));
            let local = root.join(".git/info/exclude");
            fs::write(&local, "/private.rs\n").unwrap();
            let private = root.join("private.rs");
            assert!(matches!(
                git_exclusion(&private, dir.path(), &mut cache).unwrap(),
                Some((RuleSource::LocalExclude, _))
            ));
            fs::write(local, "!/private.rs\n").unwrap();
            assert!(git_exclusion(&private, dir.path(), &mut cache)
                .unwrap()
                .is_none());
        }
    }

    #[cfg(unix)]
    #[test]
    fn batch_rules_check_both_ends_of_a_cross_repo_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        let dst = dir.path().join("dst");
        for repo in [&src, &dst] {
            fs::create_dir_all(repo.join(".git")).unwrap();
            fs::write(repo.join(".gitignore"), "!/*.rs\n").unwrap();
        }
        let file = dst.join("data.rs");
        fs::write(&file, "fn data() {}").unwrap();
        let alias = src.join("alias.rs");
        std::os::unix::fs::symlink(&file, &alias).unwrap();

        let mut cache = RuleCache::for_batch(4);
        let mut check = || checked_path_in_batch(&alias, true, false, &[], &mut cache);
        assert_eq!(check().unwrap(), file.canonicalize().unwrap());
        fs::write(src.join(".gitignore"), "/alias.rs\n").unwrap();
        assert!(check().is_err());
        fs::write(src.join(".gitignore"), "!/*.rs\n").unwrap();
        fs::write(dst.join(".gitignore"), "/data.rs\n").unwrap();
        assert!(check().is_err());
        fs::write(dst.join(".gitignore"), "!/*.rs\n").unwrap();
        assert_eq!(check().unwrap(), file.canonicalize().unwrap());
    }
}
