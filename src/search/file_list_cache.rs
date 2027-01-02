use anyhow::Result;
use ignore::WalkBuilder;
use lazy_static::lazy_static;
use probe_code::file_guard;
use probe_code::search::tokenization;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Instant;

/// A struct to hold the cached file list for a specific directory
#[derive(Debug, Clone)]
pub struct FileList {
    /// The list of files in the directory (respecting ignore patterns)
    pub files: Vec<PathBuf>,
    /// When this cache was created
    #[allow(dead_code)]
    pub created_at: Instant,
}

// Global in-memory cache for file lists
lazy_static! {
    static ref FILE_LIST_CACHE: RwLock<HashMap<String, Arc<FileList>>> =
        RwLock::new(HashMap::new());
}

/// Helper function to format duration in a human-readable way
fn format_duration(duration: std::time::Duration) -> String {
    if duration.as_millis() < 1000 {
        let duration_millis = duration.as_millis();
        format!("{duration_millis}ms")
    } else {
        let duration_secs = duration.as_secs_f64();
        format!("{duration_secs:.2}s")
    }
}

/// Generate a cache key for a specific directory and options
fn generate_cache_key(
    path: &Path,
    allow_tests: bool,
    custom_ignores: &[String],
    no_gitignore: bool,
) -> String {
    // Create a unique identifier for this cache based on the path and options
    let path_str = path.to_string_lossy();
    let allow_tests_str = if allow_tests {
        "with_tests"
    } else {
        "no_tests"
    };

    let gitignore_str = if no_gitignore {
        "no_gitignore"
    } else {
        "with_gitignore"
    };

    // Create a hash of the custom ignores to include in the cache key
    let ignores_hash = if custom_ignores.is_empty() {
        "no_ignores".to_string()
    } else {
        // Simple hash function for the custom ignores
        let mut hash = 0u64;
        for ignore in custom_ignores {
            for byte in ignore.bytes() {
                hash = hash.wrapping_mul(31).wrapping_add(byte as u64);
            }
        }
        format!("ignores_{hash:x}")
    };

    format!("{path_str}_{allow_tests_str}_{ignores_hash}_{gitignore_str}")
}

// Match the CLI and config loader. A false, empty or unrecognized value
// must not disable ignore files just because the variable is present.
fn no_gitignore_from_env() -> bool {
    std::env::var("PROBE_NO_GITIGNORE").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

/// Get a list of files in a directory, respecting ignore patterns and test file exclusions.
/// This function will use a cached list if available, or build and cache a new list if not.
pub fn get_file_list(
    path: &Path,
    allow_tests: bool,
    custom_ignores: &[String],
    no_gitignore: bool,
) -> Result<Arc<FileList>> {
    if is_ignored_root(path) {
        return Ok(Arc::new(empty_list()));
    }
    let debug_mode = std::env::var("PROBE_DEBUG").unwrap_or_default() == "1";
    let start_time = Instant::now();

    // Resolve this once so the cache key and the walk use the same rules.
    let no_gitignore = no_gitignore || no_gitignore_from_env();
    if debug_mode {
        eprintln!("DEBUG: Getting file list for path: {path:?}");
        eprintln!("DEBUG: allow_tests: {allow_tests}");
        eprintln!("DEBUG: custom_ignores: {custom_ignores:?}");
        eprintln!("DEBUG: no_gitignore: {no_gitignore}");
    }

    // Folder-restricted SDK searches validate each explicit root and must
    // never reuse an unrestricted inventory or descend into linked folders.
    if std::env::var_os("PROBE_SEARCH_NO_FOLLOW").is_some() {
        return walk_files(
            path,
            allow_tests,
            custom_ignores,
            no_gitignore,
            WalkMode::Restricted,
        )
        .map(Arc::new);
    }

    // Create a cache key for this request
    let cache_key = generate_cache_key(path, allow_tests, custom_ignores, no_gitignore);

    // Check if we have this file list in the cache
    {
        let cache = FILE_LIST_CACHE.read().unwrap();
        if let Some(file_list) = cache.get(&cache_key) {
            let elapsed = start_time.elapsed();
            if debug_mode {
                eprintln!(
                    "DEBUG: Found file list in cache with {} files (retrieved in {})",
                    file_list.files.len(),
                    format_duration(elapsed)
                );
            }
            return Ok(Arc::clone(file_list));
        }
    }

    // If not in cache, build the file list
    if debug_mode {
        eprintln!("DEBUG: File list not found in cache, building new list");
    }

    let file_list = walk_files(
        path,
        allow_tests,
        custom_ignores,
        no_gitignore,
        WalkMode::FollowLinks,
    )?;
    let file_count = file_list.files.len();

    // Cache the file list
    let file_list = Arc::new(file_list);
    {
        let mut cache = FILE_LIST_CACHE.write().unwrap();
        cache.insert(cache_key, Arc::clone(&file_list));
    }

    let elapsed = start_time.elapsed();
    if debug_mode {
        eprintln!(
            "DEBUG: Built and cached new file list with {} files in {}",
            file_count,
            format_duration(elapsed)
        );
    }

    Ok(file_list)
}

/// Directory names that should never be searched, even when targeted directly.
pub const IGNORED_DIR_NAMES: &[&str] = &[
    "node_modules",
    ".git",
    ".svn",
    ".hg",
    ".visor",
    "__pycache__",
];

// macOS and Windows commonly resolve these ASCII names without regard to
// case. Apply the same policy to raw paths, link targets and directory walks.
const IGNORE_CASE: bool = cfg!(any(target_os = "macos", windows));

fn ignored_name(name: &std::ffi::OsStr) -> bool {
    IGNORED_DIR_NAMES.iter().any(|ignored| {
        if IGNORE_CASE {
            name.eq_ignore_ascii_case(ignored)
        } else {
            name == *ignored
        }
    })
}

/// Returns `true` if any component of `path` is a directory name that should
/// never be searched (e.g. `.visor`, `node_modules`, `.git`).
pub fn path_contains_ignored_component(path: &Path) -> bool {
    path.components().any(
        |component| matches!(component, std::path::Component::Normal(name) if ignored_name(name)),
    )
}

/// Respect both the spelling of a requested root and its destination.
/// A link can hide an ignored component on either side of the resolution.
pub fn is_ignored_root(path: &Path) -> bool {
    if path_contains_ignored_component(path) {
        return true;
    }
    #[cfg(target_os = "windows")]
    if crate::path_safety::is_ci_environment() {
        return ignored_link_chain(path);
    }
    path.canonicalize()
        .is_ok_and(|p| path_contains_ignored_component(&p))
}

// Windows CI workspaces can contain cyclic junctions. Resolve one component
// at a time without canonicalizing the entire path, retaining any suffix
// below the link. Exercise the same resolution logic with Unix symlinks.
#[cfg(any(windows, all(test, unix)))]
fn ignored_link_chain(path: &Path) -> bool {
    let Ok(mut path) = std::path::absolute(path) else {
        return false;
    };
    'resolve: for _ in 0..32 {
        if path_contains_ignored_component(&path) {
            return true;
        }
        let mut prefix = PathBuf::new();
        let mut parts = path.components();
        while let Some(part) = parts.next() {
            prefix.push(part);
            if !matches!(part, std::path::Component::Normal(_))
                || !crate::path_safety::is_symlink_or_junction(&prefix)
            {
                continue;
            }
            // Some Windows reparse points are not links.
            let Ok(target) = std::fs::read_link(&prefix) else {
                continue;
            };
            prefix.pop();
            prefix.push(target);
            prefix.push(parts.as_path());
            path = prefix;
            continue 'resolve;
        }
        return false;
    }
    // Never admit an unresolved cycle or excessively long chain.
    true
}

fn empty_list() -> FileList {
    FileList {
        files: Vec::new(),
        created_at: Instant::now(),
    }
}

// A published JS package can ship its implementation exclusively under a
// normally generated directory. Only consider the explicit search root,
// never nested dependencies or a build sitting alongside a source checkout.
fn packaged_runtime(root: &Path) -> Option<&'static str> {
    use std::io::Read;
    const LIMIT: u64 = 256 * 1024;
    // A package root alias must not make a hidden build tree eligible.
    if !root.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    let manifest = root.join("package.json");
    let meta = manifest.symlink_metadata().ok()?;
    if !meta.is_file()
        || meta.len() > LIMIT
        || [".git", "src", "source", "lib"]
            .iter()
            .any(|p| root.join(p).symlink_metadata().is_ok())
    {
        return None;
    }
    let mut data = String::new();
    std::fs::File::open(manifest)
        .ok()?
        .take(LIMIT + 1)
        .read_to_string(&mut data)
        .ok()?;
    if data.len() as u64 > LIMIT {
        return None;
    }
    let package: serde_json::Value = serde_json::from_str(&data).ok()?;
    // Preserve main's precedence. A partial distribution may omit the
    // CommonJS entry while retaining an ESM export under the same tree.
    let main = &package["main"];
    let expected = if main.is_null() {
        None
    } else {
        let main = main.as_str()?;
        let entry = main.strip_prefix("./").unwrap_or(main);
        if let Some(directory) = runtime_directory(root, entry) {
            return Some(directory);
        }
        Some(entry.split('/').next()?)
    };
    // Only an explicit root export qualifies. A subpath or type declaration
    // must not opt an entire generated directory into search and extract.
    let exports = package.get("exports")?;
    let target = exports.get(".").unwrap_or(exports);
    exported_runtime(root, target, 3).filter(|d| expected.is_none_or(|m| m == *d))
}

// This is a bounded eligibility check, not a Node module resolver. Require
// recognized runtime conditions with real files to agree on one directory.
fn exported_runtime(root: &Path, target: &serde_json::Value, depth: u8) -> Option<&'static str> {
    if let Some(path) = target.as_str() {
        let entry = path.strip_prefix("./")?;
        if entry.contains('\\') || entry.split('/').any(|part| matches!(part, "" | "." | "..")) {
            return None;
        }
        return runtime_directory(root, entry);
    }
    let conditions = target.as_object()?;
    if depth == 0 || conditions.keys().any(|key| key.starts_with('.')) {
        return None;
    }
    let mut dirs = ["node", "import", "require", "default"]
        .iter()
        .filter_map(|key| exported_runtime(root, conditions.get(*key)?, depth - 1));
    let first = dirs.next()?;
    dirs.all(|dir| dir == first).then_some(first)
}

fn runtime_directory(root: &Path, entry: &str) -> Option<&'static str> {
    let mut parts = Path::new(entry).components();
    let directory = match parts.next()?.as_os_str().to_str()? {
        "build" => "build",
        "dist" => "dist",
        _ => return None,
    };
    let mut path = root.join(directory);
    if !path.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    for part in parts {
        let std::path::Component::Normal(part) = part else {
            return None;
        };
        // An entry beneath another generated or dependency directory is
        // itself unsearchable. Do not let it enable unrelated siblings.
        if matches!(
            part.to_str()?,
            "build" | "dist" | "node_modules" | "vendor" | "target"
        ) {
            return None;
        }
        path.push(part);
        if path.symlink_metadata().ok()?.is_symlink() {
            return None;
        }
    }
    (path.is_file() && runtime_script(&path)).then_some(directory)
}

fn runtime_script(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("js" | "mjs" | "cjs" | "jsx")
    )
}

// Extraction accepts explicit paths, which can be absolute or relative
// to a package's parent. Require a single, real runtime subtree.
pub(crate) fn packaged_source_root(path: &Path) -> Option<&Path> {
    if !runtime_script(path) {
        return None;
    }
    let mut dirs = path.ancestors().skip(1).filter(|d| {
        matches!(
            d.file_name().and_then(|s| s.to_str()),
            Some("dist" | "build")
        )
    });
    let directory = dirs.next()?;
    // A CI workspace above the package may itself be named build.
    // Reject nesting inside another published runtime, independently of
    // whether the caller used an absolute path or changed directories.
    if dirs.any(|dir| dir.parent().and_then(packaged_runtime).is_some()) {
        return None;
    }
    let root = directory.parent()?;
    if directory.file_name()? != packaged_runtime(root)? {
        return None;
    }
    for entry in path.ancestors().take_while(|p| *p != root) {
        if entry.symlink_metadata().ok()?.is_symlink() || entry.file_name().is_none() {
            return None;
        }
    }
    path.is_file().then_some(root)
}

/// Uncached source discovery for tools restricted to a single workspace.
/// Use the same package, ignore and test rules as search, but never descend
/// through a symlink. Keep these results out of the ordinary search cache.
pub fn list_files_without_symlinks(root: &Path) -> Result<FileList> {
    anyhow::ensure!(
        root.symlink_metadata()?.is_dir(),
        "Expected a directory, not a symlink"
    );
    walk_files(root, false, &[], no_gitignore_from_env(), WalkMode::Graph)
}

#[derive(Clone, Copy)]
enum WalkMode<'a> {
    FollowLinks,
    Restricted,
    Graph,
    // Observe only regular files rejected by the test policy, never a pruned subtree.
    Lines(&'a (dyn Fn(&Path) + Sync)),
}

#[cfg(test)]
mod test_basename_tests;

// The walk's built-in filename globs are case-sensitive ASCII prefix and
// suffix checks. Avoid compiling dozens of regular expressions per root.
// Explicit files bypass this filter. Custom globs and directory patterns
// still use the ignore crate with their original base directory.
fn test_basename(name: &std::ffi::OsStr) -> bool {
    use crate::language::extensions::{JAVASCRIPT, PYTHON, TYPESCRIPT};
    let name = name.to_string_lossy();
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    let prefix = stem.starts_with("test_");
    let suffix = stem.ends_with("_test");
    match ext {
        "rs" => prefix || suffix || stem == "tests" || stem.ends_with("_tests"),
        "go" | "cc" | "cpp" | "cxx" => suffix,
        "sh" => prefix || suffix,
        "bats" => true,
        "qml" => stem.starts_with("tst_"),
        "cr" => stem.ends_with("_spec"),
        "c" => prefix || suffix,
        "rb" => prefix || suffix || stem.ends_with("_spec"),
        "java" => stem.ends_with("Test"),
        "php" => prefix || stem.ends_with("Test"),
        _ if PYTHON.contains(&ext) => prefix || suffix,
        _ if JAVASCRIPT.contains(&ext) || TYPESCRIPT.contains(&ext) => {
            let stem = if TYPESCRIPT.contains(&ext) {
                stem.strip_suffix(".d").unwrap_or(stem)
            } else {
                stem
            };
            stem.ends_with(".spec") || stem.ends_with(".test")
        }
        _ => false,
    }
}

/// Build a list of files in a directory, respecting ignore patterns and test file exclusions.
fn walk_files(
    path: &Path,
    allow_tests: bool,
    custom_ignores: &[String],
    no_gitignore: bool,
    mode: WalkMode<'_>,
) -> Result<FileList> {
    let debug_mode = std::env::var("PROBE_DEBUG").unwrap_or_default() == "1";
    let start_time = Instant::now();

    if debug_mode {
        eprintln!("DEBUG: Building file list for path: {path:?}");
    }

    if is_ignored_root(path) || file_guard::is_hard_denied_path(path) && path.is_file() {
        return Ok(empty_list());
    }

    // A literal file is the entire inventory. Walking it would compile all
    // directory rules per argument, only to skip them at depth zero. Preserve
    // explicit selection, but honor basename and cwd-relative exclusions.
    if path.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
        let mut excluded = false;
        if !custom_ignores.is_empty() {
            let mut builder = ignore::overrides::OverrideBuilder::new("");
            for pattern in custom_ignores {
                if let Err(err) = builder.add(&format!("!{pattern}")) {
                    eprintln!("Error adding ignore pattern {pattern:?}: {err}");
                }
            }
            let rules = builder.build()?;
            excluded = path
                .file_name()
                .is_some_and(|name| rules.matched(name, false).is_ignore());
            if let Ok(cwd) = std::env::current_dir() {
                let relative = if path.is_absolute() {
                    path.strip_prefix(cwd).ok()
                } else {
                    Some(path)
                };
                if let Some(file) = relative {
                    excluded |= file
                        .ancestors()
                        .take_while(|p| !p.as_os_str().is_empty())
                        .any(|p| rules.matched(p, p != file).is_ignore());
                }
            }
        }
        return Ok(FileList {
            files: if excluded {
                Vec::new()
            } else {
                vec![path.to_owned()]
            },
            created_at: Instant::now(),
        });
    }

    let builder_start = Instant::now();
    let mut builder = WalkBuilder::new(path);

    // Follow symlinks so that symlinked subdirectories are searched (#532).
    // Both ignore walkers have built-in loop detection,
    // and `same_file_system(true)` below prevents crossing mount points.
    builder.follow_links(matches!(mode, WalkMode::FollowLinks));

    // Stay on the same file system to avoid traversing mount points
    builder.same_file_system(true);

    // CRITICAL: Disable parent directory discovery to prevent climbing into junction cycles
    // This is THE KEY fix for Windows CI where temp dirs under D:\a\... have junction cycles
    builder.parents(false);

    // Configure the builder to conditionally respect gitignore files
    if !no_gitignore {
        builder.git_ignore(true);
        builder.git_global(true);
        builder.git_exclude(true);
        // IMPORTANT: Allow .gitignore files to work even outside git repositories
        // This makes the ignore crate work consistently regardless of whether
        // the directory is a git repository or not
        builder.require_git(false);
    } else {
        builder.git_ignore(false);
        builder.git_global(false);
        builder.git_exclude(false);
        if debug_mode {
            eprintln!("DEBUG: Gitignore disabled - will not respect .gitignore files");
        }
    }

    // Add common directories to ignore
    let mut common_ignores: Vec<String> = vec![
        "node_modules",
        "vendor",
        "target",
        "dist",
        "build",
        ".git",
        ".svn",
        ".hg",
        ".visor",
        ".idea",
        ".vscode",
        "__pycache__",
        "*.pyc",
        "*.pyo",
        "*.class",
        "*.o",
        "*.obj",
        "*.a",
        "*.lib",
        "*.so",
        "*.dylib",
        "*.dll",
        "*.exe",
        "*.out",
        "*.app",
        "*.jar",
        "*.war",
        "*.ear",
        "*.zip",
        "*.tar.gz",
        "*.rar",
        "*.log",
        "*.tmp",
        "*.temp",
        "*.swp",
        "*.swo",
        "*.bak",
        "*.orig",
        "*.DS_Store",
        "Thumbs.db",
        "go.sum",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    common_ignores.extend(file_guard::hard_deny_globs());

    let package = packaged_runtime(path).map(|runtime| {
        // Relax only our built-in default. Git, user and test ignores still
        // run normally, and other directories of the same name stay hidden.
        common_ignores.retain(|s| s != runtime);
        (runtime, path.join(runtime))
    });

    if !allow_tests {
        common_ignores.extend(
            [
                "**/tests/**",
                "**/test/**",
                "**/__tests__/**",
                "**/__test__/**",
                "**/spec/**",
                "**/specs/**",
            ]
            .map(String::from),
        );
    }

    let follow_links = matches!(mode, WalkMode::FollowLinks);
    if !allow_tests || package.is_some() || follow_links || IGNORE_CASE {
        // WalkBuilder accepts a single entry filter. Apply all policies
        // before descending so even a directory with a test suffix is skipped.
        let observe = matches!(mode, WalkMode::Lines(_));
        builder.filter_entry(move |entry| {
            // The built-in override globs are case-sensitive. Do not change
            // that for user globs just to prune an alias like NODE_MODULES.
            if IGNORE_CASE && ignored_name(entry.file_name()) {
                return false;
            }
            // Directory junctions can appear as ordinary directories on Windows.
            let linked = entry.path_is_symlink();
            #[cfg(windows)]
            let linked = linked
                || (entry.file_type().is_some_and(|t| t.is_dir())
                    && crate::path_safety::is_symlink_or_junction(entry.path()));
            if linked && (!follow_links || is_ignored_root(entry.path())) {
                return false;
            }
            // Defer regular file decisions for observers until after link and
            // package checks. Directory pruning must stay exactly the same.
            if !allow_tests
                && (!observe || !entry.file_type().is_some_and(|ty| ty.is_file()))
                && test_basename(entry.file_name())
            {
                return false;
            }
            let Some((runtime, directory)) = &package else {
                return true;
            };
            let p = entry.path();
            if p != directory && entry.file_name() == *runtime {
                return false;
            }
            !p.starts_with(directory)
                || !linked && (entry.file_type().is_some_and(|t| t.is_dir()) || runtime_script(p))
        });
    }

    // Add custom ignore patterns to the common ignores
    for pattern in custom_ignores {
        common_ignores.push(pattern.clone());
    }

    // Create a single override builder for all ignore patterns
    let mut override_builder = ignore::overrides::OverrideBuilder::new(path);

    // Add all ignore patterns to the override builder
    for pattern in &common_ignores {
        if let Err(err) = override_builder.add(&format!("!{pattern}")) {
            eprintln!("Error adding ignore pattern {pattern:?}: {err}");
        }
    }

    // Build and apply the overrides
    match override_builder.build() {
        Ok(overrides) => {
            builder.overrides(overrides);
        }
        Err(err) => {
            eprintln!("Error building ignore overrides: {err}");
        }
    }

    let builder_duration = builder_start.elapsed();

    if debug_mode {
        eprintln!(
            "DEBUG: Builder configuration completed in {}",
            format_duration(builder_duration)
        );
    }

    // Collect files
    let walk_start = Instant::now();
    let mut files = Vec::new();
    let mut total_files = 0;

    let csharp_test = crate::language::test_detection::csharp_test_filter(path);
    let admitted = |result: Result<ignore::DirEntry, ignore::Error>| {
        let entry = result
            .map_err(|err| eprintln!("Error walking directory: {err}"))
            .ok()?;
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            return None;
        }
        // Following directory links also makes file_type() report the target
        // type. Use the original entry to keep file links out of filename hits.
        if entry.path_is_symlink() {
            if debug_mode {
                eprintln!("DEBUG: Skipping symlink file: {:?}", entry.path());
            }
            return None;
        }
        if !allow_tests
            && (is_test_path(path, entry.path())
                || csharp_test(entry.path())
                || matches!(mode, WalkMode::Lines(_)) && test_basename(entry.file_name()))
        {
            if let WalkMode::Lines(on_test) = mode {
                on_test(entry.path());
            }
            return None;
        }
        if file_guard::is_hard_denied_path(entry.path()) {
            return None;
        }
        Some(entry.into_path())
    };
    // Share graph's parallel walk for ordinary Unix directories. Keep the
    // serial walker for restricted SDK scopes, linked roots and Windows junctions.
    // Ignore creates its own workers. Respect the Rayon limit and avoid
    // starting another pool for ordinary walks from inside a Rayon worker.
    let workers = rayon::current_num_threads().min(8);
    let parallel = matches!(mode, WalkMode::Graph | WalkMode::Lines(_))
        || (matches!(mode, WalkMode::FollowLinks)
            && cfg!(unix)
            && workers > 1
            && rayon::current_thread_index().is_none()
            // A trailing separator makes symlink_metadata follow a link.
            && path.components().as_path().symlink_metadata().is_ok_and(|meta| meta.is_dir()));
    if !parallel {
        for result in builder.build() {
            total_files += 1;
            files.extend(admitted(result));
        }
    } else {
        // Walk independent directories concurrently before the deterministic sort.
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Mutex,
        };
        let seen = AtomicUsize::new(0);
        let paths = Mutex::new(Vec::new());
        builder.threads(workers).build_parallel().run(|| {
            Box::new(|result| {
                seen.fetch_add(1, Ordering::Relaxed);
                if let Some(path) = admitted(result) {
                    paths.lock().unwrap().push(path);
                }
                ignore::WalkState::Continue
            })
        });
        files = paths.into_inner().unwrap();
        total_files = seen.into_inner();
    }

    // Sort files for deterministic ordering to fix non-deterministic behavior
    // This ensures that file discovery is consistent across runs
    files.sort();

    let walk_duration = walk_start.elapsed();

    if debug_mode {
        eprintln!(
            "DEBUG: Directory walk completed in {} - Found {} files out of {} entries (sorted for determinism)",
            format_duration(walk_duration),
            files.len(),
            total_files
        );
    }

    let total_duration = start_time.elapsed();

    if debug_mode {
        eprintln!(
            "DEBUG: Total file list building completed in {}",
            format_duration(total_duration)
        );
    }

    Ok(FileList {
        files,
        created_at: Instant::now(),
    })
}

/// Check if a path looks like a test file relative to the search root.
///
/// Needed because glob-based test exclusions do not fire when the search root
/// itself is a test directory (e.g. searching a `tests/` or `spec/` directory
/// directly).
fn is_test_path(search_root: &Path, file_path: &Path) -> bool {
    if search_root
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(is_test_dir_name)
    {
        return true;
    }

    let path_to_check = file_path
        .strip_prefix(search_root)
        .ok()
        .filter(|relative| !relative.as_os_str().is_empty())
        .unwrap_or(file_path);

    let has_test_dir = path_to_check.components().any(|component| {
        let name = component.as_os_str().to_string_lossy();
        is_test_dir_name(&name)
    });

    if has_test_dir {
        return true;
    }

    let Some(file_name) = path_to_check.file_name().and_then(|name| name.to_str()) else {
        return false;
    };

    file_name.starts_with("test_")
        || file_name.contains("_test.")
        || file_name.contains("_spec.")
        || file_name.contains(".test.")
        || file_name.contains(".spec.")
        || file_name.ends_with("Test.java")
        || file_name.ends_with("Test.php")
        // Bash: Bats test files
        || file_name.ends_with(".bats")
        // QML: Qt Test convention
        || (file_name.starts_with("tst_") && file_name.ends_with(".qml"))
}

fn is_test_dir_name(name: &str) -> bool {
    matches!(
        name,
        "test" | "tests" | "__test__" | "__tests__" | "spec" | "specs"
    )
}

/// Find files whose names match query words
/// Returns a map of file paths to the term indices that matched the filename
#[allow(clippy::too_many_arguments)]
pub fn find_matching_filenames(
    path: &Path,
    queries: &[String],
    already_found_files: &HashSet<PathBuf>,
    custom_ignores: &[String],
    allow_tests: bool,
    term_indices: &HashMap<String, usize>,
    language: Option<&str>,
    no_gitignore: bool,
) -> Result<HashMap<PathBuf, HashSet<usize>>> {
    let debug_mode = std::env::var("PROBE_DEBUG").unwrap_or_default() == "1";
    let start_time = Instant::now();

    if debug_mode {
        eprintln!("DEBUG: Finding files with matching filenames");
        eprintln!("DEBUG: Queries: {queries:?}");
        eprintln!(
            "DEBUG: Already found files count: {}",
            already_found_files.len()
        );
        eprintln!("DEBUG: Term indices: {term_indices:?}");
    }

    // Get the cached file list, with language filtering if specified
    let file_list =
        get_file_list_by_language(path, allow_tests, custom_ignores, language, no_gitignore)?;

    if debug_mode {
        eprintln!(
            "DEBUG: Searching through {} files from cache",
            file_list.files.len()
        );
    }

    // Tokenize once per query, not once for every filename we visit.
    let terms: Vec<_> = term_indices
        .iter()
        .map(|(term, &idx)| (term, idx, tokenization::tokenize(term)))
        .collect();

    // Search each file for matching filenames
    let mut matching_files = HashMap::new();

    for file_path in &file_list.files {
        // A path can supply a required term even when the contents matched
        // a different term. The caller merges both sets of term indices.

        // The walker returns paths rooted at `path`, often absolute. A checkout
        // name or temp-directory suffix must never match all of its children.
        // For a single-file search, strip_prefix yields the empty path.
        let relative_path = file_path
            .strip_prefix(path)
            .ok()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new(file_path.file_name().unwrap_or_default()))
            .to_string_lossy();
        let filename_tokens = tokenization::tokenize(&relative_path);

        if debug_mode && !filename_tokens.is_empty() {
            eprintln!("DEBUG: Path '{relative_path}' tokenized as: {filename_tokens:?}");
        }
        let mut matched_terms = HashSet::new();

        for (term, idx, term_tokens) in &terms {
            // Match in the query -> filename direction only. E.g. a directory
            // called "c" is not a match for every word containing that letter.
            let matched = term_tokens.iter().any(|token| {
                filename_tokens.iter().any(|name| {
                    name == token || (token.chars().count() > 1 && name.contains(token))
                })
            });

            if matched {
                matched_terms.insert(*idx);
                if debug_mode {
                    eprintln!(
                        "DEBUG: Term '{term}' matched path '{relative_path}', adding index {idx}"
                    );
                }
            }
        }

        // Only add the file if we found at least one matching term
        if !matched_terms.is_empty() {
            matching_files.insert(file_path.clone(), matched_terms);
        }
    }

    let elapsed = start_time.elapsed();

    if debug_mode {
        eprintln!(
            "DEBUG: Found {} files with matching filenames in {}",
            matching_files.len(),
            format_duration(elapsed)
        );
    }

    Ok(matching_files)
}

/// Get a list of file extensions for a specific programming language
fn get_language_extensions(language: &str) -> Vec<String> {
    use crate::language::extensions::{JAVASCRIPT, PYTHON, TYPESCRIPT};
    let dotted = |exts: &[&str]| exts.iter().map(|e| format!(".{e}")).collect();
    match language.to_lowercase().as_str() {
        "rust" => vec![".rs".to_string()],
        "javascript" => dotted(JAVASCRIPT),
        "typescript" => dotted(TYPESCRIPT),
        "python" => dotted(PYTHON),
        "go" => vec![".go".to_string()],
        "c" => vec![".c".to_string(), ".h".to_string()],
        "cpp" => vec![
            ".cpp".to_string(),
            ".cc".to_string(),
            ".cxx".to_string(),
            ".hpp".to_string(),
            ".hxx".to_string(),
            ".h".to_string(),
        ],
        "java" => vec![".java".to_string()],
        "ruby" => vec![".rb".to_string(), ".rake".to_string()],
        "php" => vec![".php".to_string()],
        "swift" => vec![".swift".to_string()],
        "solidity" => vec![".sol".to_string()],
        "crystal" => vec![".cr".to_string()],
        "haskell" => vec![".hs".to_string(), ".lhs".to_string()],
        "csharp" => vec![".cs".to_string()],
        "markdown" => vec![".md".to_string(), ".markdown".to_string()],
        "bash" | "sh" => vec![".sh".to_string(), ".bash".to_string()],
        "qml" => vec![".qml".to_string()],
        "yaml" | "yml" => vec![".yaml".to_string(), ".yml".to_string()],
        _ => vec![], // Return empty vector for unknown languages
    }
}

/// Uncached inventory for explicit line searches. Preserve the search walk's
/// ignore rules and language aliases without following linked directories.
pub fn list_line_files(
    path: &Path,
    allow_tests: bool,
    custom_ignores: &[String],
    language: Option<&str>,
    no_gitignore: bool,
) -> Result<Vec<PathBuf>> {
    line_inventory(
        path,
        allow_tests,
        custom_ignores,
        language,
        no_gitignore,
        None,
    )
}

/// Like list_line_files, with optional observation of filtered test files
/// matching the requested language. This does not inspect their contents.
pub fn line_inventory(
    path: &Path,
    allow_tests: bool,
    custom_ignores: &[String],
    language: Option<&str>,
    no_gitignore: bool,
    on_test: Option<&(dyn Fn(&Path) + Sync)>,
) -> Result<Vec<PathBuf>> {
    let extensions = language
        .map(super::search_runner::normalize_language_alias)
        .map(get_language_extensions)
        .unwrap_or_default();
    anyhow::ensure!(
        language.is_none() || !extensions.is_empty(),
        "Unknown --language for line search. Check the language name or pass a file path without --language."
    );
    let matches_language = |p: &Path| {
        extensions.is_empty()
            || p.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| extensions.iter().any(|e| ext.eq_ignore_ascii_case(&e[1..])))
    };
    let observe = |p: &Path| {
        if let Some(callback) = on_test {
            if matches_language(p) {
                callback(p);
            }
        }
    };
    let mode = if on_test.is_some() {
        WalkMode::Lines(&observe)
    } else {
        WalkMode::Graph
    };
    let mut files = walk_files(
        path,
        allow_tests,
        custom_ignores,
        no_gitignore || no_gitignore_from_env(),
        mode,
    )?
    .files;
    if !extensions.is_empty() {
        // Sniff extensionless scripts only after exclusions. Observing a
        // skipped test file must not cause us to read its contents.
        let shell = extensions.iter().any(|e| e == ".sh");
        files.retain(|p| {
            matches_language(p)
                || shell
                    && p.extension().is_none()
                    && crate::language::factory::shebang_extension_for_path(p).is_some()
        });
    }
    Ok(files)
}

/// Get a list of files in a directory, filtered by language if specified
pub fn get_file_list_by_language(
    path: &Path,
    allow_tests: bool,
    custom_ignores: &[String],
    language: Option<&str>,
    no_gitignore: bool,
) -> Result<Arc<FileList>> {
    // If no language is specified, use the regular get_file_list function
    if language.is_none() {
        return get_file_list(path, allow_tests, custom_ignores, no_gitignore);
    }

    let debug_mode = std::env::var("PROBE_DEBUG").unwrap_or_default() == "1";
    let start_time = Instant::now();

    if debug_mode {
        eprintln!("DEBUG: Getting file list for path: {path:?} with language filter: {language:?}");
    }

    let extensions = get_language_extensions(language.unwrap());
    let full_file_list = get_file_list(path, allow_tests, custom_ignores, no_gitignore)?;

    if debug_mode {
        eprintln!("DEBUG: Filtering files by extensions: {extensions:?}");
    }

    // Filter the files by extension
    let filtered_files = if extensions.is_empty() {
        // If no extensions are defined for this language, return the full list
        full_file_list.files.clone()
    } else {
        full_file_list
            .files
            .iter()
            .filter(|file| {
                if let Some(ext) = file.extension() {
                    let ext_lossy = ext.to_string_lossy();
                    let ext_str = format!(".{ext_lossy}");
                    extensions.iter().any(|e| e == &ext_str)
                } else {
                    // Extensionless shell scripts still match a bash language
                    // filter via first-line shebang sniffing.
                    matches!(language.unwrap().to_lowercase().as_str(), "bash" | "sh")
                        && crate::language::factory::shebang_extension_for_path(file).is_some()
                }
            })
            .cloned()
            .collect()
    };

    let elapsed = start_time.elapsed();
    if debug_mode {
        eprintln!(
            "DEBUG: Filtered file list by language in {} - Found {} files out of {}",
            format_duration(elapsed),
            filtered_files.len(),
            full_file_list.files.len()
        );
    }

    // Create a new FileList with the filtered files
    Ok(Arc::new(FileList {
        files: filtered_files,
        created_at: Instant::now(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[cfg(any(unix, windows))]
    #[test]
    fn ci_link_chains_check_intermediate_directories_and_files() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        for folder in ["node_modules", "normal"] {
            fs::create_dir(root.join(folder)).unwrap();
            fs::write(root.join(folder).join("hit.rs"), "").unwrap();
        }
        let link = |name: &str, target: &str| {
            #[cfg(unix)]
            std::os::unix::fs::symlink(target, root.join(name)).unwrap();
            #[cfg(windows)]
            assert!(std::process::Command::new("cmd.exe")
                .current_dir(root)
                .args(["/D", "/C", "mklink", "/J", name, target])
                .status()
                .unwrap()
                .success());
        };
        link("inner", "node_modules");
        link("outer", "inner");
        link("first", "normal");
        link("second", "first");
        for suffix in ["", "hit.rs"] {
            assert!(ignored_link_chain(&root.join("outer").join(suffix)));
            assert!(!ignored_link_chain(&root.join("second").join(suffix)));
        }
        #[cfg(unix)]
        {
            link("normal/nested", "../inner");
            assert!(ignored_link_chain(&root.join("second/nested/hit.rs")));
            link("cycle_a", "cycle_b");
            link("cycle_b", "cycle_a");
            assert!(ignored_link_chain(&root.join("cycle_a")));
        }
    }

    #[cfg(unix)]
    #[test]
    fn allow_tests_walks_skip_file_links_into_ignored_directories() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("node_modules")).unwrap();
        fs::write(root.join("node_modules/source.rs"), "").unwrap();
        std::os::unix::fs::symlink("node_modules/source.rs", root.join("alias.rs")).unwrap();
        let control = root.join("control_test.rs");
        fs::write(&control, "").unwrap();
        for mode in [
            WalkMode::Restricted,
            WalkMode::Lines(&|_| {}),
            WalkMode::FollowLinks,
        ] {
            let listing = walk_files(root, true, &[], true, mode).unwrap();
            assert_eq!(listing.files.as_slice(), std::slice::from_ref(&control));
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn ignored_directory_case_matches_explicit_and_parent_scopes() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let normal = root.join("node_modules_backup.rs");
        fs::write(&normal, "").unwrap();
        for name in IGNORED_DIR_NAMES {
            let parent = root.join(name.to_ascii_uppercase());
            fs::create_dir(&parent).unwrap();
            let file = parent.join("hit.rs");
            fs::write(&file, "").unwrap();
            assert!(is_ignored_root(&parent), "{parent:?}");
            assert!(is_ignored_root(&file), "{file:?}");
        }
        for mode in [WalkMode::FollowLinks, WalkMode::Restricted, WalkMode::Graph] {
            let listing = walk_files(root, true, &[], true, mode).unwrap();
            assert_eq!(listing.files.as_slice(), std::slice::from_ref(&normal));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn ignored_names_are_checked_on_both_sides_of_a_mixed_case_alias() {
        use std::os::unix::fs::symlink;
        let dir = TempDir::new().unwrap();
        let workspace = dir.path().join("workspace");
        let destination = dir.path().join("Node_Modules");
        fs::create_dir(&workspace).unwrap();
        fs::create_dir(&destination).unwrap();
        fs::write(destination.join("hit.rs"), "").unwrap();
        let ordinary = dir.path().join("ordinary");
        fs::create_dir(&ordinary).unwrap();
        fs::write(ordinary.join("hit.rs"), "").unwrap();
        symlink(&destination, workspace.join("alias")).unwrap();
        symlink(&ordinary, workspace.join("NODE_MODULES")).unwrap();
        assert!(is_ignored_root(&workspace.join("alias")));
        assert!(is_ignored_root(&workspace.join("NODE_MODULES")));
        for allow_tests in [true, false] {
            let list =
                walk_files(&workspace, allow_tests, &[], true, WalkMode::FollowLinks).unwrap();
            assert!(list.files.is_empty(), "{:?}", list.files);
        }
    }

    #[test]
    fn test_filename_matching_does_not_match_query_terms_from_unrelated_path_tokens() {
        let temp_dir = TempDir::new().unwrap();
        let root = temp_dir.path();

        let file1 = root.join("file1.rs");
        let file2 = root.join("file2.rs");
        fs::write(&file1, "fn one() {}").unwrap();
        fs::write(&file2, "fn two() {}").unwrap();

        let mut term_indices = HashMap::new();
        term_indices.insert("keywordalpha".to_string(), 0);
        term_indices.insert("keywordgamma".to_string(), 1);

        let matches = find_matching_filenames(
            root,
            &["\"keywordAlpha\" -keywordGamma".to_string()],
            &HashSet::new(),
            &[],
            true,
            &term_indices,
            None,
            false,
        )
        .unwrap();

        assert!(
            matches.is_empty(),
            "unrelated file names must not inherit query terms from short path tokens: {matches:?}"
        );
    }

    #[test]
    fn test_file_list_skips_hard_denied_extensions() {
        let temp_dir = TempDir::new().unwrap();
        let root = temp_dir.path();

        let source_file = root.join("main.rs");
        let binary_file = root.join("image.png");
        fs::write(&source_file, "fn main() {}").unwrap();
        fs::write(&binary_file, "not really an image").unwrap();

        let file_list = get_file_list(root, true, &[], false).unwrap();

        assert!(file_list.files.iter().any(|f| f == &source_file));
        assert!(
            !file_list.files.iter().any(|f| f == &binary_file),
            "hard-denied extensions must not enter the searchable file list"
        );
    }

    #[test]
    fn test_file_list_keeps_standard_text_config_extensions() {
        let temp_dir = TempDir::new().unwrap();
        let root = temp_dir.path();

        let json_file = root.join("settings.json");
        let conf_file = root.join("probe.conf");
        let yaml_file = root.join("workflow.yaml");
        fs::write(&json_file, r#"{"needle": true}"#).unwrap();
        fs::write(&conf_file, "needle=true").unwrap();
        fs::write(&yaml_file, "needle: true").unwrap();

        let file_list = get_file_list(root, true, &[], false).unwrap();

        assert!(file_list.files.iter().any(|f| f == &json_file));
        assert!(file_list.files.iter().any(|f| f == &conf_file));
        assert!(file_list.files.iter().any(|f| f == &yaml_file));
    }

    #[test]
    fn yaml_aliases_filter_the_standard_config_inventory_in_either_cache_order() {
        for yaml_first in [false, true] {
            let tmp = TempDir::new().unwrap();
            let root = tmp.path();
            for name in [
                "a.yaml", "b.yml", "c.rs", "d.md", "e.json", "f.conf", "g.tconf",
            ] {
                fs::write(root.join(name), "").unwrap();
            }
            let list = |lang| get_file_list_by_language(root, false, &[], lang, false).unwrap();
            let ordinary = [
                "a.yaml", "b.yml", "c.rs", "d.md", "e.json", "f.conf", "g.tconf",
            ]
            .map(|name| root.join(name));
            let yaml = [root.join("a.yaml"), root.join("b.yml")];
            if yaml_first {
                assert_eq!(list(Some("yml")).files, yaml);
            }
            assert_eq!(list(None).files, ordinary);
            assert_eq!(list(Some("yaml")).files, yaml);
            assert_eq!(list(Some("yml")).files, yaml);
            assert_eq!(list(Some("rust")).files, [root.join("c.rs")]);
            assert_eq!(list(None).files, ordinary);
            assert_eq!(list_files_without_symlinks(root).unwrap().files, ordinary);
        }
    }

    #[test]
    fn explicit_yaml_preserves_user_ignores_test_rules_and_excluded_directories() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        for name in [
            "a.yaml",
            "pkg/b.yml",
            "pkg/ignored.yaml",
            "private.yml",
            "custom.yaml",
            "tests/sample.yaml",
            "vendor/generated.yml",
        ] {
            let file = root.join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "").unwrap();
        }
        fs::write(root.join("pkg/.gitignore"), "ignored.yaml\n").unwrap();
        fs::write(root.join(".ignore"), "private.yml\n").unwrap();
        let list = |tests, no_gitignore, ignore: &str| {
            get_file_list_by_language(
                root,
                tests,
                &[ignore.to_owned()],
                Some("yaml"),
                no_gitignore,
            )
            .unwrap()
        };
        assert_eq!(
            list(false, false, "custom.yaml").files,
            [root.join("a.yaml"), root.join("pkg/b.yml")]
        );
        assert_eq!(
            list(true, true, "custom.yaml").files,
            [
                root.join("a.yaml"),
                root.join("pkg/b.yml"),
                root.join("pkg/ignored.yaml"),
                root.join("tests/sample.yaml"),
            ]
        );
        assert_eq!(list(false, false, "*.yaml").files, [root.join("pkg/b.yml")]);
    }

    #[test]
    fn graph_discovery_matches_restricted_walk_and_reflects_edits() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join(".git")).unwrap();
        fs::create_dir_all(root.join("pkg/sub")).unwrap();
        fs::write(root.join("pkg/.gitignore"), "hidden.py\n").unwrap();
        for path in [
            "live.py",
            "pkg/sub/hidden.py",
            "pkg/sub/ok.rs",
            "pkg/test_example.py",
        ] {
            fs::write(root.join(path), "").unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("pkg"), root.join("link")).unwrap();
        for file in ["new.py", "second.rs"] {
            fs::write(root.join(file), "").unwrap();
            let expected = walk_files(root, false, &[], false, WalkMode::Restricted)
                .unwrap()
                .files;
            let actual = list_files_without_symlinks(root).unwrap().files;
            assert_eq!(actual, expected);
            assert!(actual.contains(&root.join(file)));
            assert!(!actual.contains(&root.join("pkg/sub/hidden.py")));
        }
    }

    #[test]
    fn package_entry_supports_esm_and_nested_root_conditions() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join("dist")).unwrap();
        fs::create_dir(root.join("build")).unwrap();
        fs::write(root.join("dist/index.mjs"), "export {};").unwrap();
        fs::write(root.join("build/index.cjs"), "module.exports = {};").unwrap();
        for (manifest, expected) in [
            (r#"{"module":"dist/index.mjs"}"#, None),
            (
                r#"{"main":null,"exports":"./dist/index.mjs"}"#,
                Some("dist"),
            ),
            (
                r#"{"main":"build/missing.js","exports":"./dist/index.mjs"}"#,
                None,
            ),
            (r#"{"main":"index.js","exports":"./dist/index.mjs"}"#, None),
            (
                r#"{"exports":{"import":"./dist/index.mjs","require":"./build/index.cjs"}}"#,
                None,
            ),
            (r#"{"exports":null,"module":"dist/index.mjs"}"#, None),
            (r#"{"exports":["./dist/index.mjs"]}"#, None),
            (r#"{"exports":"./dist/./index.mjs"}"#, None),
            (r#"{"exports":"./dist/index.mjs"}"#, Some("dist")),
            (
                r#"{"exports":{"types":"./dist/index.d.ts","default":"./dist/index.mjs"}}"#,
                Some("dist"),
            ),
            (
                r#"{"exports":{".":{"node":{"require":"./build/index.cjs"}}}}"#,
                Some("build"),
            ),
            (
                r#"{"main":"build/index.cjs","module":"dist/index.mjs"}"#,
                Some("build"),
            ),
            (r#"{"exports":{".":{"types":"./dist/index.mjs"}}}"#, None),
            (r#"{"exports":{"./cli":"./dist/index.mjs"}}"#, None),
            (r#"{"exports":"dist/index.mjs"}"#, None),
            (r#"{"exports":"./dist/../dist/index.mjs"}"#, None),
            (r#"{"main":"index.js","module":"dist/index.mjs"}"#, None),
            (r#"{"module":"./dist/missing.js"}"#, None),
        ] {
            fs::write(root.join("package.json"), manifest).unwrap();
            assert_eq!(packaged_runtime(root), expected, "{manifest}");
        }
    }

    #[test]
    fn filename_matches_ignore_checkout_location_and_short_substrings() {
        let temp = TempDir::new().unwrap();
        let terms = HashMap::from([("copper".to_owned(), 0)]);
        for name in ["neutral", "copper", "sandbox_c"] {
            let root = temp.path().join(name);
            for relative in ["c/empty.py", "copper/empty.py", "src/copper.py"] {
                let file = root.join(relative);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, "").unwrap();
            }
            let matches = find_matching_filenames(
                &root,
                &["copper".to_owned()],
                &HashSet::new(),
                &[],
                true,
                &terms,
                None,
                false,
            )
            .unwrap();
            assert_eq!(matches.len(), 2, "{matches:?}");
            assert!(matches.contains_key(&root.join("copper/empty.py")));
            assert!(matches.contains_key(&root.join("src/copper.py")));
        }
    }

    #[test]
    fn test_underscore_directory_traversal_unix_paths() {
        let temp_dir = TempDir::new().unwrap();

        // Create directory structure with underscores (Unix-style paths)
        let underscore_dir = temp_dir.path().join("docs_packages").join("hello_kitty");
        fs::create_dir_all(&underscore_dir).unwrap();

        let test_file = underscore_dir.join("test.txt");
        fs::write(&test_file, "test content with search term").unwrap();

        // Also create a file in the parent underscore directory
        let parent_file = temp_dir.path().join("docs_packages").join("parent.txt");
        fs::write(&parent_file, "parent content").unwrap();

        let file_list = get_file_list(temp_dir.path(), true, &[], false).unwrap();

        assert!(
            file_list.files.iter().any(|f| f == &test_file),
            "File in nested underscore directory should be found: {test_file:?}"
        );
        assert!(
            file_list.files.iter().any(|f| f == &parent_file),
            "File in underscore directory should be found: {parent_file:?}"
        );
    }

    #[test]
    fn test_underscore_directory_traversal_windows_style_paths() {
        let temp_dir = TempDir::new().unwrap();

        // Create directory structure similar to Windows paths with underscores
        let underscore_dir = temp_dir
            .path()
            .join("C_drive")
            .join("_ai")
            .join("docs")
            .join("docs_packages")
            .join("helloKitty");
        fs::create_dir_all(&underscore_dir).unwrap();

        let test_file = underscore_dir.join("dog.txt");
        fs::write(&test_file, "bad kitty > dog.txt").unwrap();

        // Create additional test files in various underscore directories
        let ai_dir_file = temp_dir
            .path()
            .join("C_drive")
            .join("_ai")
            .join("config.txt");
        fs::create_dir_all(ai_dir_file.parent().unwrap()).unwrap();
        fs::write(&ai_dir_file, "ai configuration").unwrap();

        let docs_packages_file = temp_dir
            .path()
            .join("C_drive")
            .join("_ai")
            .join("docs")
            .join("docs_packages")
            .join("readme.md");
        fs::create_dir_all(docs_packages_file.parent().unwrap()).unwrap();
        fs::write(&docs_packages_file, "documentation packages").unwrap();

        let file_list = get_file_list(temp_dir.path(), true, &[], false).unwrap();

        assert!(
            file_list.files.iter().any(|f| f == &test_file),
            "File in deeply nested underscore directory should be found: {test_file:?}"
        );
        assert!(
            file_list.files.iter().any(|f| f == &ai_dir_file),
            "File in _ai directory should be found: {ai_dir_file:?}"
        );
        assert!(
            file_list.files.iter().any(|f| f == &docs_packages_file),
            "File in docs_packages directory should be found: {docs_packages_file:?}"
        );
    }

    #[test]
    fn test_underscore_directory_with_custom_ignores() {
        let temp_dir = TempDir::new().unwrap();

        // Create directory structure with underscores
        let underscore_dir = temp_dir.path().join("test_packages").join("sub_dir");
        fs::create_dir_all(&underscore_dir).unwrap();

        let test_file = underscore_dir.join("test.rs");
        fs::write(&test_file, "fn test() {}").unwrap();

        let ignored_file = underscore_dir.join("ignored.tmp");
        fs::write(&ignored_file, "temporary content").unwrap();

        // Test with custom ignore patterns
        let custom_ignores = vec!["*.tmp".to_string()];
        let file_list = get_file_list(temp_dir.path(), true, &custom_ignores, false).unwrap();

        assert!(
            file_list.files.iter().any(|f| f == &test_file),
            "Rust file in underscore directory should be found: {test_file:?}"
        );
        assert!(
            !file_list.files.iter().any(|f| f == &ignored_file),
            "Ignored file should not be found: {ignored_file:?}"
        );
    }

    #[test]
    fn test_multiple_underscore_patterns() {
        let temp_dir = TempDir::new().unwrap();

        // Create various underscore directory patterns
        let patterns = vec![
            "single_underscore",
            "multiple_under_scores",
            "_leading_underscore",
            "trailing_underscore_",
            "__double__underscore__",
            "mixed-dash_underscore",
        ];

        let mut expected_files = Vec::new();

        for pattern in patterns {
            let dir = temp_dir.path().join(pattern);
            fs::create_dir_all(&dir).unwrap();

            let file = dir.join("content.txt");
            fs::write(&file, format!("content in {pattern}")).unwrap();
            expected_files.push(file);
        }

        let file_list = get_file_list(temp_dir.path(), true, &[], false).unwrap();

        for expected_file in &expected_files {
            assert!(
                file_list.files.iter().any(|f| f == expected_file),
                "File in underscore directory should be found: {expected_file:?}"
            );
        }
    }

    #[test]
    fn test_underscore_directories_respect_gitignore_patterns() {
        let temp_dir = TempDir::new().unwrap();

        // Create underscore directories that should be ignored by common patterns
        let node_modules_dir = temp_dir.path().join("project_dir").join("node_modules");
        fs::create_dir_all(&node_modules_dir).unwrap();
        let node_file = node_modules_dir.join("package.js");
        fs::write(&node_file, "module content").unwrap();

        let target_dir = temp_dir.path().join("rust_project").join("target");
        fs::create_dir_all(&target_dir).unwrap();
        let target_file = target_dir.join("binary");
        fs::write(&target_file, "binary content").unwrap();

        // Create underscore directories that should NOT be ignored
        let valid_dir = temp_dir.path().join("valid_project").join("src_files");
        fs::create_dir_all(&valid_dir).unwrap();
        let valid_file = valid_dir.join("main.rs");
        fs::write(&valid_file, "fn main() {}").unwrap();

        let file_list = get_file_list(temp_dir.path(), true, &[], false).unwrap();

        assert!(
            !file_list.files.iter().any(|f| f == &node_file),
            "Files in node_modules should be ignored: {node_file:?}"
        );
        assert!(
            !file_list.files.iter().any(|f| f == &target_file),
            "Files in target directory should be ignored: {target_file:?}"
        );

        assert!(
            file_list.files.iter().any(|f| f == &valid_file),
            "Files in valid underscore directories should be found: {valid_file:?}"
        );
    }

    #[test]
    fn test_no_gitignore_parameter() {
        let temp_dir = TempDir::new().unwrap();

        // Create a .gitignore file - no git repository needed!
        // The ignore crate will respect .gitignore files even without a git repo
        // when builder.require_git(false) is set
        let gitignore_content = "*.ignored\nignored_dir/\n";
        let gitignore_path = temp_dir.path().join(".gitignore");
        fs::write(&gitignore_path, gitignore_content).unwrap();

        // Create files that would normally be ignored by .gitignore
        let ignored_file = temp_dir.path().join("test.ignored");
        fs::write(&ignored_file, "ignored content").unwrap();

        let ignored_dir = temp_dir.path().join("ignored_dir");
        fs::create_dir_all(&ignored_dir).unwrap();
        let ignored_dir_file = ignored_dir.join("file.txt");
        fs::write(&ignored_dir_file, "file in ignored directory").unwrap();

        // Create a regular file that should always be found
        let regular_file = temp_dir.path().join("regular.txt");
        fs::write(&regular_file, "regular content").unwrap();

        // Test with gitignore enabled (default behavior)
        let file_list_with_gitignore = get_file_list(temp_dir.path(), true, &[], false).unwrap();

        assert!(
            file_list_with_gitignore
                .files
                .iter()
                .any(|f| f == &regular_file),
            "Regular file should be found with gitignore enabled: {regular_file:?}"
        );
        assert!(
            !file_list_with_gitignore
                .files
                .iter()
                .any(|f| f == &ignored_file),
            "Ignored file should not be found with gitignore enabled: {ignored_file:?}"
        );
        assert!(
            !file_list_with_gitignore.files.iter().any(|f| f == &ignored_dir_file),
            "File in ignored directory should not be found with gitignore enabled: {ignored_dir_file:?}"
        );

        // Test with gitignore disabled (no_gitignore = true)
        let file_list_no_gitignore = get_file_list(temp_dir.path(), true, &[], true).unwrap();

        assert!(
            file_list_no_gitignore
                .files
                .iter()
                .any(|f| f == &regular_file),
            "Regular file should be found with gitignore disabled: {regular_file:?}"
        );
        assert!(
            file_list_no_gitignore
                .files
                .iter()
                .any(|f| f == &ignored_file),
            "Ignored file should be found with gitignore disabled: {ignored_file:?}"
        );
        assert!(
            file_list_no_gitignore.files.iter().any(|f| f == &ignored_dir_file),
            "File in ignored directory should be found with gitignore disabled: {ignored_dir_file:?}"
        );
    }

    #[test]
    fn gitignore_environment_and_cache() {
        // Each child runs only this test. Never change the environment of
        // concurrent filesystem tests or rely on the invoking shell's flags.
        const EXPECT: &str = "PROBE_TEST_EXPECT_IGNORED_VISIBLE";
        if let Ok(expected) = std::env::var(EXPECT) {
            let tmp = TempDir::new().unwrap();
            let root = tmp.path();
            let ignored = root.join("ignored.rs");
            fs::write(root.join(".gitignore"), "ignored.rs\n").unwrap();
            fs::write(&ignored, "").unwrap();
            let normal = root.join("normal.rs");
            let excluded = root.join("excluded.rs");
            fs::write(&normal, "").unwrap();
            fs::write(&excluded, "").unwrap();
            fs::write(root.join(".ignore"), "excluded.rs\n").unwrap();
            let visible = expected == "yes";
            let ordinary = get_file_list(root, false, &[], false).unwrap();
            let graph = list_files_without_symlinks(root).unwrap();
            assert_eq!(ordinary.files.contains(&ignored), visible);
            assert_eq!(graph.files.contains(&ignored), visible);

            // An explicit opt-out still wins. The cache may share it only
            // when the environment already requested the same inventory.
            let explicit = get_file_list(root, false, &[], true).unwrap();
            assert!(explicit.files.contains(&ignored));
            for list in [&*ordinary, &graph, &*explicit] {
                assert!(list.files.contains(&normal));
                assert!(!list.files.contains(&excluded));
            }
            let cached = std::env::var_os("PROBE_SEARCH_NO_FOLLOW").is_none();
            assert_eq!(Arc::ptr_eq(&ordinary, &explicit), cached && visible);
            #[cfg(unix)]
            {
                let outside = TempDir::new().unwrap();
                fs::write(outside.path().join("config.yml"), "").unwrap();
                std::os::unix::fs::symlink(outside.path(), root.join("link")).unwrap();
                fs::write(root.join("local.yaml"), "").unwrap();
                // Use a fresh inventory after editing the fixture.
                let ignores = ["unrelated.tmp".to_string()];
                let yaml =
                    get_file_list_by_language(root, false, &ignores, Some("yml"), false).unwrap();
                assert!(yaml.files.contains(&root.join("local.yaml")));
                assert_eq!(yaml.files.contains(&root.join("link/config.yml")), cached);
            }
            return;
        }

        let module = module_path!().split_once("::").unwrap().1;
        let test = format!("{module}::gitignore_environment_and_cache");
        for (value, visible, restricted) in [
            (None, false, false),
            (Some("0"), false, false),
            (Some("false"), false, true),
            (Some(""), false, false),
            (Some("other"), false, true),
            (Some("1"), true, true),
            (Some("TrUe"), true, false),
        ] {
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", &test])
                .env(EXPECT, if visible { "yes" } else { "no" })
                .env_remove("PROBE_NO_GITIGNORE")
                .env_remove("PROBE_SEARCH_NO_FOLLOW");
            if let Some(value) = value {
                cmd.env("PROBE_NO_GITIGNORE", value);
            }
            if restricted {
                cmd.env("PROBE_SEARCH_NO_FOLLOW", "1");
            }
            let out = cmd.output().unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && stdout.contains("1 passed"),
                "PROBE_NO_GITIGNORE={value:?}: {stdout} {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    #[test]
    fn test_cache_key_includes_no_gitignore() {
        let temp_dir = TempDir::new().unwrap();
        let test_path = temp_dir.path();

        // Generate cache keys with different no_gitignore values
        let key_with_gitignore = generate_cache_key(test_path, true, &[], false);
        let key_without_gitignore = generate_cache_key(test_path, true, &[], true);

        // The keys should be different
        assert_ne!(
            key_with_gitignore, key_without_gitignore,
            "Cache keys should differ when no_gitignore parameter differs"
        );

        // Both keys should contain the appropriate gitignore string
        assert!(
            key_with_gitignore.contains("with_gitignore"),
            "Cache key should contain 'with_gitignore' when no_gitignore is false"
        );
        assert!(
            key_without_gitignore.contains("no_gitignore"),
            "Cache key should contain 'no_gitignore' when no_gitignore is true"
        );
    }

    #[test]
    fn test_ruby_test_files_respect_allow_tests() {
        let temp_dir = TempDir::new().unwrap();
        let root = temp_dir.path();

        let app_file = root.join("user_service.rb");
        let test_file = root.join("user_service_test.rb");
        let spec_file = root.join("user_service_spec.rb");

        std::fs::write(&app_file, "class UserService; end").unwrap();
        std::fs::write(&test_file, "class UserServiceTest; end").unwrap();
        std::fs::write(&spec_file, "RSpec.describe UserService; end").unwrap();

        let without_tests = get_file_list(root, false, &[], false).unwrap();
        assert!(
            without_tests.files.iter().any(|f| f == &app_file),
            "non-test Ruby file should be included"
        );
        assert!(
            !without_tests.files.iter().any(|f| f == &test_file),
            "_test.rb Ruby file should be excluded without allow_tests"
        );
        assert!(
            !without_tests.files.iter().any(|f| f == &spec_file),
            "_spec.rb Ruby file should be excluded without allow_tests"
        );

        let with_tests = get_file_list(root, true, &[], false).unwrap();
        assert!(
            with_tests.files.iter().any(|f| f == &app_file),
            "non-test Ruby file should still be included"
        );
        assert!(
            with_tests.files.iter().any(|f| f == &test_file),
            "_test.rb Ruby file should be included with allow_tests"
        );
        assert!(
            with_tests.files.iter().any(|f| f == &spec_file),
            "_spec.rb Ruby file should be included with allow_tests"
        );
    }

    #[cfg(unix)]
    #[test]
    fn discovery_agrees_across_thread_counts_and_linked_roots() {
        use std::os::unix::fs::symlink;

        // Pool::install always runs on a worker, where ordinary discovery
        // deliberately stays serial. Set the global limit in a fresh process
        // so even single-core CI exercises both branches outside Rayon.
        const CHILD: &str = "PROBE_TEST_DISCOVERY_THREADS";
        let Ok(threads) = std::env::var(CHILD) else {
            let module = module_path!().split_once("::").unwrap().1;
            let name = format!("{module}::discovery_agrees_across_thread_counts_and_linked_roots");
            for limit in ["1", "4"] {
                let child = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", &name])
                    .env(CHILD, limit)
                    .env("RAYON_NUM_THREADS", limit)
                    .output()
                    .unwrap();
                assert!(child.status.success(), "{child:?}");
                assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
            }
            return;
        };
        assert_eq!(
            rayon::current_num_threads(),
            threads.parse::<usize>().unwrap()
        );
        assert!(rayon::current_thread_index().is_none());
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("repo");
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir_all(root.join("pkg/src")).unwrap();
        fs::write(root.join("pkg/.gitignore"), "skip.rs\n").unwrap();
        for name in ["ok.rs", "skip.rs", "excluded.rs"] {
            fs::write(root.join("pkg/src").join(name), "").unwrap();
        }
        let alias = tmp.path().join("alias");
        symlink(&root, &alias).unwrap();
        symlink("pkg", root.join("linked")).unwrap();
        let file_alias = root.join("file.rs");
        symlink("pkg/src/ok.rs", &file_alias).unwrap();
        symlink("../..", root.join("pkg/src/back")).unwrap();

        let trailing = alias.join("");
        assert!(trailing.components().as_path().is_symlink());
        let list = |base: &Path, mode| {
            walk_files(base, true, &["excluded.rs".into()], false, mode)
                .unwrap()
                .files
        };
        assert!(list(&file_alias, WalkMode::FollowLinks).is_empty());
        for base in [&root, &alias, &trailing] {
            let file = base.join("pkg/src/ok.rs");
            assert_eq!(
                list(base, WalkMode::FollowLinks),
                [base.join("linked/src/ok.rs"), file.clone()]
            );
            assert_eq!(list(base, WalkMode::Restricted), [file]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn test_file_list_follows_symlinked_directories() {
        use std::os::unix::fs::symlink;

        let temp_dir = TempDir::new().unwrap();
        let root = temp_dir.path();

        // Create a real directory with a source file outside the root
        let real_dir = root.join("real_subdir");
        std::fs::create_dir_all(&real_dir).unwrap();
        let real_file = real_dir.join("hello.rs");
        std::fs::write(&real_file, "fn hello() {}").unwrap();

        // Create a workspace directory and symlink the real directory into it
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let linked = workspace.join("linked");
        symlink(&real_dir, &linked).unwrap();

        // Also add a regular file in the workspace
        let regular = workspace.join("main.rs");
        std::fs::write(&regular, "fn main() {}").unwrap();

        // Build file list from workspace — should find files in the symlinked dir
        let file_list = walk_files(&workspace, true, &[], false, WalkMode::FollowLinks).unwrap();

        assert!(
            file_list.files.iter().any(|f| f.ends_with("main.rs")),
            "Regular file should be found"
        );
        assert!(
            file_list
                .files
                .iter()
                .any(|f| { f.to_string_lossy().contains("linked") && f.ends_with("hello.rs") }),
            "File inside symlinked directory should be found, got: {:?}",
            file_list.files
        );
    }
}
