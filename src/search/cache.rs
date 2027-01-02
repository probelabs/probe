use anyhow::Result;
// Removed unused random imports - now using deterministic session ID generation
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{create_dir_all, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use probe_code::models::SearchResult;

/// Generate a deterministic hash for a query string
/// This is used to create a unique identifier for each query
/// Uses ahash with a fixed seed for consistent, fast cache keys across program runs
pub fn hash_query(query: &str) -> String {
    format!("{:x}", cache_hash(query))
}

fn cache_hash(value: impl std::hash::Hash) -> u64 {
    use ahash::RandomState;

    // Use ahash with fixed seed for deterministic, fast hashing
    // This provides 15-20x performance improvement over SHA-256 while maintaining determinism
    let build_hasher = RandomState::with_seeds(
        0x123456789abcdef,
        0xfedcba9876543210,
        0x1111111111111111,
        0x2222222222222222,
    );
    build_hasher.hash_one(value)
}

/// Keep the public session ID stable. A change to the eligible files or
/// matching mode starts its own cursor, even where two scopes share hits.
/// Limits and presentation options can change while reading the same query.
#[derive(Clone, Copy)]
pub(super) struct SearchScope(u64);

impl SearchScope {
    /// One cursor per union. Order and repeated arguments must not change it.
    pub fn for_roots(options: &super::SearchOptions<'_>, roots: &[PathBuf]) -> Self {
        if roots.len() <= 1 {
            return Self::new(options);
        }
        let mut keys: Vec<_> = roots
            .iter()
            .map(|path| Self::new(&super::SearchOptions { path, ..*options }).0)
            .collect();
        keys.sort_unstable();
        keys.dedup();
        match keys.as_slice() {
            [single] => Self(*single),
            _ => Self(cache_hash(("multi-root", keys))),
        }
    }

    pub fn new(options: &super::SearchOptions<'_>) -> Self {
        let path = options.path;
        // Match the CLI's Windows CI precaution for junctions.
        let root = if cfg!(windows) && crate::path_safety::is_ci_environment() {
            std::path::absolute(path)
        } else {
            path.canonicalize().or_else(|_| std::path::absolute(path))
        };
        Self(cache_hash((
            root.as_deref().unwrap_or(path),
            options.language,
            options.allow_tests,
            options.custom_ignores,
            options.no_gitignore,
            options.exclude_filenames,
            options.exact,
            options.lsp,
            options.files_only,
            options.dry_run,
        )))
    }

    pub fn session(self, id: &str) -> String {
        format!("root-{:x}", cache_hash((self.0, id)))
    }
}

/// Numbered lines actually delivered by an implementation outline. This
/// supplements pagination keys, which intentionally consume the entire hit.
/// No source text is persisted. Only the previous page can seed a continuation.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Coverage {
    /// True if the body was shown as a helper without expanding its edges.
    /// Invalidating the primary can shift a helper to the first slot.
    #[serde(default)]
    pub supporting: bool,
    /// A newly promoted, call-linked result can replace a later primary.
    #[serde(default)]
    pub linked: bool,
    pub file: String,
    pub span: (usize, usize),
    pub shown: Vec<usize>,
}

// A deferred helper is only a preference among newly authorized, ranked
// declarations. Do not persist its path or body, or mark it as delivered.
pub(super) fn support_key(file: &str, lines: (usize, usize), body: &str) -> Option<u64> {
    (lines.0 > 0 && lines.1 >= lines.0 && lines.1 - lines.0 < 32 && body.len() <= 2400)
        .then(|| cache_hash((file, lines, body)))
}

// Originless hints from earlier sessions cannot be validated. Keep the
// rest of the session readable, including its cursor and printed ranges.
#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub(super) struct CallCue(u64, u64); // normalized caller path hash, spelling hash

/// Structure to hold cache data for a session
#[derive(Debug, Serialize, Deserialize)]
pub struct SessionCache {
    /// Session identifier
    pub session_id: String,
    /// Query hash for this cache
    pub query_hash: String,
    /// Set of block identifiers that have been seen in this session
    /// Format: "file.rs:23-45" (file path with start-end line numbers)
    pub block_identifiers: HashSet<String>,
    /// Map of file paths to their MD5 hashes for cache invalidation
    /// Key: normalized file path, Value: MD5 hash of file contents
    #[serde(default)]
    pub file_md5_hashes: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) coverage: Vec<Coverage>,
    // Cumulative exact source rows for display only. A pagination key may
    // span hidden code, and definition coverage only describes one page.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    printed: HashMap<String, Spans>,
    // Set only on the first successful definition page. Older cache files
    // have no such evidence and use ordinary pagination.
    #[serde(default)]
    pub(super) first_definition_page: bool,
    // Some paths can also name modules. Remember a successful member
    // lookup so its next page cannot switch to general keyword results.
    #[serde(default)]
    pub(super) member_lookup: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) pending_support: Option<u64>,
    // Soft ranking hints only. Never consume them as evidence of delivery.
    // Old readers must never mistake (caller, spelling) pairs for u64s.
    #[serde(rename = "caller_cues", default, skip_serializing_if = "Vec::is_empty")]
    pub(super) cues: Vec<CallCue>,
}

/// Calculate MD5 hash of a file's contents
pub fn calculate_file_md5(file_path: &Path) -> Result<String> {
    let mut file = File::open(file_path)?;
    let mut contents = Vec::new();
    file.read_to_end(&mut contents)?;

    let digest = md5::compute(&contents);
    Ok(format!("{digest:x}"))
}

// Test comment to trigger MD5 change

impl SessionCache {
    /// Create a new session cache with the given ID and query hash
    pub fn new(session_id: String, query_hash: String) -> Self {
        Self {
            session_id,
            query_hash,
            block_identifiers: HashSet::new(),
            file_md5_hashes: HashMap::new(),
            coverage: Vec::new(),
            printed: HashMap::new(),
            first_definition_page: false,
            member_lookup: false,
            pending_support: None,
            cues: Vec::new(),
        }
    }

    /// Load a session cache from disk and validate file MD5 hashes
    pub fn load(session_id: &str, query_hash: &str) -> Result<Self> {
        let debug_mode = std::env::var("PROBE_DEBUG").unwrap_or_default() == "1";
        let cache_path = Self::get_cache_path(session_id, query_hash);

        // If the cache file doesn't exist, create a new empty cache
        if !cache_path.exists() {
            if debug_mode {
                eprintln!("DEBUG: Cache file does not exist at {cache_path:?}, creating new cache");
            }
            return Ok(Self::new(session_id.to_string(), query_hash.to_string()));
        }

        if debug_mode {
            eprintln!("DEBUG: Loading cache from {cache_path:?}");
        }

        // Read the cache file
        let mut file = match File::open(&cache_path) {
            Ok(f) => f,
            Err(e) => {
                if debug_mode {
                    eprintln!("DEBUG: Error opening cache file: {e}");
                }
                return Ok(Self::new(session_id.to_string(), query_hash.to_string()));
            }
        };

        let mut contents = String::new();
        if let Err(e) = file.read_to_string(&mut contents) {
            if debug_mode {
                eprintln!("DEBUG: Error reading cache file: {e}");
            }
            return Ok(Self::new(session_id.to_string(), query_hash.to_string()));
        }

        // Parse the JSON
        let mut cache: SessionCache = match serde_json::from_str(&contents) {
            Ok(cache) => cache,
            Err(e) => {
                if debug_mode {
                    eprintln!("DEBUG: Error parsing cache JSON: {e}");
                }
                return Ok(Self::new(session_id.to_string(), query_hash.to_string()));
            }
        };

        if debug_mode {
            eprintln!(
                "DEBUG: Successfully loaded cache with {} entries and {} file hashes",
                cache.block_identifiers.len(),
                cache.file_md5_hashes.len()
            );
        }

        // Validate and invalidate cache entries based on file MD5 changes
        cache.validate_and_invalidate_cache(debug_mode)?;

        Ok(cache)
    }

    /// Save the session cache to disk
    pub fn save(&self) -> Result<()> {
        let debug_mode = std::env::var("PROBE_DEBUG").unwrap_or_default() == "1";
        let cache_path = Self::get_cache_path(&self.session_id, &self.query_hash);

        if debug_mode {
            eprintln!(
                "DEBUG: Saving cache with {} entries to {:?}",
                self.block_identifiers.len(),
                cache_path
            );
        }

        // Ensure the cache directory exists
        if let Some(parent) = cache_path.parent() {
            if let Err(e) = create_dir_all(parent) {
                if debug_mode {
                    eprintln!("DEBUG: Error creating cache directory: {e}");
                }
                return Err(e.into());
            }
        }

        // Serialize the cache to JSON
        let json = match serde_json::to_string_pretty(self) {
            Ok(j) => j,
            Err(e) => {
                if debug_mode {
                    eprintln!("DEBUG: Error serializing cache to JSON: {e}");
                }
                return Err(e.into());
            }
        };

        // Write to the cache file
        match File::create(&cache_path) {
            Ok(mut file) => {
                if let Err(e) = file.write_all(json.as_bytes()) {
                    if debug_mode {
                        eprintln!("DEBUG: Error writing to cache file: {e}");
                    }
                    return Err(e.into());
                }
            }
            Err(e) => {
                if debug_mode {
                    eprintln!("DEBUG: Error creating cache file: {e}");
                }
                return Err(e.into());
            }
        }

        if debug_mode {
            eprintln!("DEBUG: Successfully saved cache to disk");
        }

        Ok(())
    }

    pub(super) fn unprinted(&self, file: &str, span: (usize, usize)) -> bool {
        !self.is_cached(&range_key(file, span))
            && self
                .printed
                .get(&normalize_path(file))
                .is_none_or(|seen| !(span.0..=span.1).any(|n| seen.contains(n)))
    }

    /// Check if a block identifier is in the cache
    pub fn is_cached(&self, block_id: &str) -> bool {
        self.block_identifiers.contains(block_id)
    }

    /// Add a block identifier to the cache
    pub fn add_to_cache(&mut self, block_id: String) {
        self.block_identifiers.insert(block_id);
    }

    /// Validate cache entries against current file MD5 hashes and invalidate if changed
    pub fn validate_and_invalidate_cache(&mut self, debug_mode: bool) -> Result<()> {
        let mut invalidated_files = HashSet::new();
        let mut blocks_to_remove = HashSet::new();

        // Reuse the existing file checks. No extra reads, even for calls
        // whose declaration lives in a different file. An absent digest
        // cannot vouch for a caller, even if its path still exists.
        let mut unverified: HashSet<_> = self.cues.iter().map(|cue| cue.0).collect();

        // Check each cached file's MD5 hash
        for (file_path, cached_md5) in &self.file_md5_hashes {
            let current_path = Path::new(file_path);

            // Skip if file no longer exists
            if !current_path.exists() {
                if debug_mode {
                    eprintln!("DEBUG: File no longer exists, invalidating cache: {file_path}");
                }
                invalidated_files.insert(file_path.clone());
                continue;
            }

            // Calculate current MD5
            match calculate_file_md5(current_path) {
                Ok(current_md5) => {
                    if &current_md5 != cached_md5 {
                        if debug_mode {
                            eprintln!("DEBUG: File MD5 changed, invalidating cache: {file_path} (was: {cached_md5}, now: {current_md5})");
                        }
                        invalidated_files.insert(file_path.clone());
                    } else if !unverified.is_empty() {
                        unverified.remove(&cache_hash(file_path));
                    }
                }
                Err(e) => {
                    if debug_mode {
                        eprintln!(
                            "DEBUG: Error calculating MD5 for {file_path}, invalidating cache: {e}"
                        );
                    }
                    invalidated_files.insert(file_path.clone());
                }
            }
        }

        self.cues.retain(|cue| !unverified.contains(&cue.0));

        // Remove block identifiers from invalidated files
        for file_path in &invalidated_files {
            let normalized_path = normalize_path(file_path);

            // Find all block identifiers that belong to this file
            for block_id in &self.block_identifiers {
                if let Some((block_file_part, _)) = block_id.rsplit_once(':') {
                    let normalized_block_file = normalize_path(block_file_part);

                    if normalized_block_file == normalized_path {
                        blocks_to_remove.insert(block_id.clone());
                    }
                }
            }
        }

        self.coverage.retain(|c| {
            self.file_md5_hashes.contains_key(&normalize_path(&c.file))
                && !invalidated_files.contains(&normalize_path(&c.file))
        });

        // Remove invalidated blocks from cache
        for block_id in &blocks_to_remove {
            self.block_identifiers.remove(block_id);
        }

        // Remove invalidated file hashes
        for file_path in &invalidated_files {
            self.file_md5_hashes.remove(file_path);
        }
        self.printed.retain(|file, spans| {
            self.file_md5_hashes.contains_key(file)
                && spans.0.iter().all(|&(lo, hi)| lo > 0 && lo <= hi)
                && spans.0.windows(2).all(|w| w[0].1 < w[1].0)
        });

        if debug_mode && (!invalidated_files.is_empty() || !blocks_to_remove.is_empty()) {
            eprintln!(
                "DEBUG: Invalidated {} files and removed {} cached blocks due to MD5 changes",
                invalidated_files.len(),
                blocks_to_remove.len()
            );
        }

        Ok(())
    }

    /// Update the MD5 hash for a file
    pub fn update_file_md5(&mut self, file_path: &str) -> Result<()> {
        let normalized_path = normalize_path(file_path);
        let path = Path::new(&normalized_path);

        if path.exists() || self.file_md5_hashes.contains_key(&normalized_path) {
            let md5_hash = calculate_file_md5(path)?;
            if self
                .file_md5_hashes
                .get(&normalized_path)
                .is_some_and(|old| old != &md5_hash)
            {
                self.printed.remove(&normalized_path);
            }
            self.file_md5_hashes.insert(normalized_path, md5_hash);
        }

        Ok(())
    }

    /// Get the path to the cache file
    pub fn get_cache_path(session_id: &str, query_hash: &str) -> PathBuf {
        let home_dir = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        home_dir
            .join(".cache")
            .join("probe")
            .join("sessions")
            .join(format!("{session_id}_{query_hash}.json"))
    }
}
/// Normalize a file path for consistent cache keys
/// Removes leading "./" and ensures consistent format
fn normalize_path(path: &str) -> String {
    // Remove leading "./"
    let normalized = if let Some(stripped) = path.strip_prefix("./") {
        stripped
    } else {
        path
    };

    normalized.to_string()
}

/// Generate a cache key for a search result
/// Format: "file.rs:23-45" (file path with start-end line numbers)
pub fn generate_cache_key(result: &SearchResult) -> String {
    range_key(&result.file, result.lines)
}

pub(super) fn range_key(file: &str, lines: (usize, usize)) -> String {
    format!("{}:{}-{}", normalize_path(file), lines.0, lines.1)
}

/// Filter search results using the cache without adding to the cache
pub fn filter_results_with_cache(
    results: &[SearchResult],
    session_id: &str,
    query: &str,
) -> Result<(Vec<SearchResult>, usize)> {
    let query_hash = hash_query(query);
    let debug_mode = std::env::var("PROBE_DEBUG").unwrap_or_default() == "1";

    // Check if this is a new session by looking for the cache file
    let cache_path = SessionCache::get_cache_path(session_id, &query_hash);
    let is_new_session = !cache_path.exists();

    // For a new session, don't skip any results
    if is_new_session {
        if debug_mode {
            eprintln!("DEBUG: New session, not filtering results");
        }
        // Return all results with no skipped blocks
        return Ok((results.to_vec(), 0));
    }

    // Load the cache
    let cache = SessionCache::load(session_id, &query_hash)?;

    // If the cache is empty, don't skip any results
    if cache.block_identifiers.is_empty() {
        if debug_mode {
            eprintln!("DEBUG: Cache is empty, not filtering results");
        }
        return Ok((results.to_vec(), 0));
    }

    if debug_mode {
        eprintln!(
            "DEBUG: Filtering {} results against {} cached blocks",
            results.len(),
            cache.block_identifiers.len()
        );
    }

    // Count of skipped blocks
    let mut skipped_count = 0;

    // For existing sessions, filter the results
    let filtered_results: Vec<SearchResult> = results
        .iter()
        .filter(|result| {
            let cache_key = generate_cache_key(result);
            let is_cached = cache.is_cached(&cache_key);

            if is_cached {
                if debug_mode && skipped_count < 5 {
                    eprintln!("DEBUG: Skipping cached block: {cache_key}");
                }
                skipped_count += 1;
                false
            } else {
                true
            }
        })
        .cloned()
        .collect();

    if debug_mode {
        eprintln!(
            "DEBUG: Filtered out {} cached blocks, returning {} results",
            skipped_count,
            filtered_results.len()
        );
    }

    Ok((filtered_results, skipped_count))
}

/// Filter matched lines using the cache to skip already cached blocks
/// This is applied early in the search process, right after ripgrep results
pub fn filter_matched_lines_with_cache(
    file_term_map: &mut HashMap<PathBuf, HashMap<usize, HashSet<usize>>>,
    session_id: &str,
    query: &str,
) -> Result<usize> {
    filter_matched_lines(file_term_map, session_id, query, None, None)
}

pub(super) type ShownRanges = HashMap<String, std::sync::Arc<Spans>>;
// Validation happens before rendering. Compare the digest once more with
// the renderer's snapshot in case the source changed in the meantime.
pub(super) type Printed = HashMap<String, (String, std::sync::Arc<Spans>)>;

// Bound the extra session data even for sparse outlines and many long paths.
// Exhaustion can only cause repeated output. Never bridge a gap to save space.
const MAX_PRINTED_RUNS: usize = 8192;
const MAX_PRINTED_PATH_BYTES: usize = 128 * 1024;

impl SessionCache {
    // A changed file may have the same line numbers. A stale block key
    // would hide the edit even if we dropped only the printed rows.
    fn reject_stale_ranges(
        &mut self,
        printed: &[(String, String, Vec<usize>)],
        mut failed: HashSet<String>,
    ) {
        for (file, snapshot, _) in printed {
            let path = normalize_path(file);
            if self.file_md5_hashes.get(&path) != Some(snapshot) {
                failed.insert(path);
            }
        }
        if failed.is_empty() {
            return;
        }
        self.block_identifiers.retain(|key| {
            !key.rsplit_once(':')
                .is_some_and(|(path, _)| failed.contains(path))
        });
        self.coverage
            .retain(|c| !failed.contains(&normalize_path(&c.file)));
        for file in failed {
            self.printed.remove(&file);
            self.file_md5_hashes.remove(&file);
        }
        self.first_definition_page &= !self.coverage.is_empty();
    }

    fn record_printed(&mut self, printed: &[(String, String, Vec<usize>)]) {
        if printed.is_empty() {
            return;
        }
        let mut room =
            MAX_PRINTED_RUNS.saturating_sub(self.printed.values().map(|s| s.0.len()).sum());
        let mut bytes =
            MAX_PRINTED_PATH_BYTES.saturating_sub(self.printed.keys().map(String::len).sum());
        for (file, snapshot, rows) in printed {
            if room == 0 {
                break;
            }
            if rows.is_empty() {
                continue;
            }
            let path = normalize_path(file);
            let new_file = !self.printed.contains_key(&path);
            if new_file && path.len() > bytes {
                continue;
            }
            // Files contributing pagination keys have already been hashed.
            // Check any additional context file before remembering it too.
            if let Some(hash) = self.file_md5_hashes.get(&path) {
                if hash != snapshot {
                    continue;
                }
            } else {
                if calculate_file_md5(Path::new(&path)).as_ref().ok() != Some(snapshot) {
                    continue;
                }
                self.file_md5_hashes.insert(path.clone(), snapshot.clone());
            }
            if new_file {
                bytes -= path.len();
            }
            let spans = self.printed.entry(path).or_default();
            for run in rows
                .chunk_by(|a, b| a.checked_add(1) == Some(*b))
                .take(room)
            {
                spans.0.push((run[0], run[run.len() - 1]));
                room -= 1;
            }
        }
        // One file can appear in several sections, in any order.
        for spans in self.printed.values_mut() {
            spans.normalize();
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct Spans(Vec<(usize, usize)>);

impl Spans {
    // Session entries may overlap or arrive in either order. Preserve gaps.
    fn normalize(&mut self) {
        self.0.sort_unstable();
        self.0.dedup_by(|next, current| {
            if next.0 > current.1.saturating_add(1) {
                return false;
            }
            current.1 = current.1.max(next.1);
            true
        });
    }

    pub(super) fn contains(&self, line: usize) -> bool {
        let i = self.0.partition_point(|&(_, end)| end < line);
        self.0.get(i).is_some_and(|&(start, _)| start <= line)
    }
}

pub(super) fn filter_matched_lines(
    file_term_map: &mut HashMap<PathBuf, HashMap<usize, HashSet<usize>>>,
    session_id: &str,
    query: &str,
    mut shown: Option<&mut ShownRanges>,
    printed: Option<&mut Printed>,
) -> Result<usize> {
    let query_hash = hash_query(query);
    let debug_mode = std::env::var("PROBE_DEBUG").unwrap_or_default() == "1";

    // Check if this is a new session by looking for the cache file
    let cache_path = SessionCache::get_cache_path(session_id, &query_hash);
    let is_new_session = !cache_path.exists();

    // For a new session, don't skip any lines
    if is_new_session {
        if let Some(previous) = printed {
            previous.clear();
        }
        if debug_mode {
            eprintln!("DEBUG: New session, not filtering matched lines");
        }
        return Ok(0);
    }

    // Load the cache
    let cache = SessionCache::load(session_id, &query_hash)?;

    // A helper can reappear as context even when this file has no
    // remaining lexical hits. Never use these rows to filter matches.
    if let Some(previous) = printed {
        *previous = cache
            .printed
            .into_iter()
            .filter_map(|(file, spans)| {
                let hash = cache.file_md5_hashes.get(&file)?.clone();
                Some((file, (hash, std::sync::Arc::new(spans))))
            })
            .collect();
    }

    // If the cache is empty, don't skip any lines
    if cache.block_identifiers.is_empty() {
        if debug_mode {
            eprintln!("DEBUG: Cache is empty, not filtering matched lines");
        }
        return Ok(0);
    }

    if debug_mode {
        eprintln!(
            "DEBUG: Early filtering of matched lines against {} cached blocks",
            cache.block_identifiers.len()
        );
    }

    // Parse once per page. A path may contain colons, including a Windows
    // drive prefix. Older or malformed entries without a range are ignored.
    let mut ranges = HashMap::<String, Spans>::new();
    for id in &cache.block_identifiers {
        let Some((file, span)) = id.rsplit_once(':') else {
            continue;
        };
        let Some((start, end)) = span.split_once('-') else {
            continue;
        };
        if let (Ok(lo), Ok(hi)) = (start.parse(), end.parse()) {
            if lo <= hi {
                ranges
                    .entry(normalize_path(file))
                    .or_default()
                    .0
                    .push((lo, hi));
            }
        }
    }
    let ranges: ShownRanges = ranges
        .into_iter()
        .map(|(file, mut spans)| {
            spans.normalize();
            (file, std::sync::Arc::new(spans))
        })
        .collect();
    // Count of skipped lines
    let mut skipped_count = 0;
    let mut files_to_remove = Vec::new();

    // For each file in the map
    for (file_path, term_map) in file_term_map.iter_mut() {
        if term_map.is_empty() {
            continue;
        }

        let path_str = file_path.to_string_lossy();
        let normalized_path = normalize_path(&path_str);
        let Some(previous) = ranges.get(&normalized_path) else {
            term_map.retain(|_, lines| !lines.is_empty());
            if term_map.is_empty() {
                files_to_remove.push(file_path.clone());
            }
            continue;
        };
        // Get all matched lines for this file
        let mut all_lines = HashSet::new();
        for lineset in term_map.values() {
            all_lines.extend(lineset.iter());
        }

        if debug_mode {
            eprintln!(
                "DEBUG: File {:?} has {} matched lines before filtering",
                file_path,
                all_lines.len()
            );
        }

        // Check each line against the cache
        let mut lines_to_remove = HashSet::new();
        for &line_num in &all_lines {
            if previous.contains(line_num) {
                if debug_mode && skipped_count < 5 {
                    eprintln!("DEBUG: Skipping cached line: {normalized_path}:{line_num}");
                }
                lines_to_remove.insert(line_num);
                skipped_count += 1;
            }
        }

        // Remove cached lines from each term's line set
        for term_lines in term_map.values_mut() {
            for line in &lines_to_remove {
                term_lines.remove(line);
            }
        }

        // Remove terms with empty line sets
        term_map.retain(|_, lines| !lines.is_empty());

        // Mark file for removal if all terms have been removed
        if term_map.is_empty() {
            files_to_remove.push(file_path.clone());
        } else if !lines_to_remove.is_empty() {
            // A remaining prefix match can cause the renderer to expand a
            // previously delivered body, even if no lookup runs this time.
            if let Some(shown) = shown.as_deref_mut() {
                shown.insert(path_str.into_owned(), previous.clone());
            }
        }

        if debug_mode {
            let remaining_lines: HashSet<_> =
                term_map.values().flat_map(|lines| lines.iter()).collect();
            eprintln!(
                "DEBUG: File {:?} has {} matched lines after filtering",
                file_path,
                remaining_lines.len()
            );
        }
    }

    // Remove files with no remaining terms
    for file in files_to_remove {
        file_term_map.remove(&file);
    }

    if debug_mode {
        eprintln!(
            "DEBUG: Early filtering removed {} cached lines, {} files remain",
            skipped_count,
            file_term_map.len()
        );
    }

    Ok(skipped_count)
}

/// A navigation signature or a compacted helper may be the best full
/// implementation on the next page. Do not suppress its declaration.
pub(super) fn cacheable(result: &SearchResult) -> bool {
    use crate::models::ContextRole;
    match result.context_role {
        Some(ContextRole::Alternative) => false,
        Some(ContextRole::Support | ContextRole::Related) => {
            !result.code.ends_with(" ...") && !result.code.contains(" omitted ...")
        }
        _ => true,
    }
}

pub fn add_results_to_cache(results: &[SearchResult], session_id: &str, query: &str) -> Result<()> {
    add_ranges_to_cache(
        results
            .iter()
            .filter(|r| cacheable(r))
            .map(|r| (r.file.as_str(), r.lines)),
        session_id,
        query,
    )
}

pub(super) fn add_ranges_to_cache<'a>(
    ranges: impl Iterator<Item = (&'a str, (usize, usize))>,
    session_id: &str,
    query: &str,
) -> Result<()> {
    add_rendered_to_cache(ranges, session_id, query, vec![], false, &[], None, vec![])
}

pub(super) fn add_rendered_to_cache<'a>(
    ranges: impl Iterator<Item = (&'a str, (usize, usize))>,
    session_id: &str,
    query: &str,
    coverage: Vec<Coverage>,
    member_lookup: bool,
    printed: &[(String, String, Vec<usize>)],
    pending_support: Option<u64>,
    cues: Vec<CallCue>,
) -> Result<()> {
    let debug_mode = std::env::var("PROBE_DEBUG").unwrap_or_default() == "1";
    let query_hash = hash_query(query);

    // Load or create the cache
    let mut cache = SessionCache::load(session_id, &query_hash)?;

    if debug_mode {
        eprintln!("DEBUG: Adding results to cache for session {session_id}");
        eprintln!(
            "DEBUG: Cache had {} entries before update",
            cache.block_identifiers.len()
        );
    }

    cache.first_definition_page = cache.block_identifiers.is_empty() && !coverage.is_empty();

    // Track unique files to update MD5 hashes
    let mut unique_files = HashSet::new();

    // Add all results to the cache
    let mut new_entries = 0;
    for (file, lines) in ranges {
        let cache_key = range_key(file, lines);
        if !cache.is_cached(&cache_key) {
            new_entries += 1;
            if debug_mode && new_entries <= 5 {
                eprintln!("DEBUG: Adding new cache entry: {cache_key}");
            }
        }
        cache.add_to_cache(cache_key);

        // Track this file for MD5 update
        unique_files.insert(normalize_path(file));
    }

    // A failed refresh cannot vouch for new rows using an older digest.
    let mut failed = HashSet::new();
    for file_path in &unique_files {
        if let Err(e) = cache.update_file_md5(file_path) {
            failed.insert(file_path.clone());
            if debug_mode {
                eprintln!("DEBUG: Failed to update MD5 for {file_path}: {e}");
            }
        }
    }

    cache.record_printed(printed);
    cache.coverage = coverage;
    cache.cues = cues;
    cache.reject_stale_ranges(printed, failed);

    if debug_mode {
        eprintln!("DEBUG: Added {new_entries} new entries to cache");
        eprintln!("DEBUG: Updated MD5 hashes for {} files", unique_files.len());
        eprintln!(
            "DEBUG: Cache now has {} entries and {} file hashes",
            cache.block_identifiers.len(),
            cache.file_md5_hashes.len()
        );
    }

    cache.member_lookup = member_lookup;
    cache.pending_support = pending_support;
    // Save the updated cache
    cache.save()?;

    Ok(())
}

/// Debug function to print cache contents (only used when DEBUG=1)
pub fn debug_print_cache(session_id: &str, query: &str) -> Result<()> {
    let debug_mode = std::env::var("PROBE_DEBUG").unwrap_or_default() == "1";
    if !debug_mode {
        return Ok(());
    }

    let query_hash = hash_query(query);
    let cache = SessionCache::load(session_id, &query_hash)?;

    eprintln!("DEBUG: Cache for session {session_id} with query hash {query_hash}");
    eprintln!(
        "DEBUG: Contains {} cached blocks",
        cache.block_identifiers.len()
    );

    for (i, block_id) in cache.block_identifiers.iter().enumerate().take(10) {
        eprintln!("DEBUG: Cached block {i}: {block_id}");
    }

    if cache.block_identifiers.len() > 10 {
        let _remaining = cache.block_identifiers.len() - 10;
        eprintln!("DEBUG: ... and {} more", cache.block_identifiers.len() - 10);
    }

    Ok(())
}

/// Generate a unique 4-character alphanumeric session ID
/// Returns a tuple of (session_id, is_new) where is_new indicates if this is a newly generated ID
pub fn generate_session_id() -> Result<(&'static str, bool)> {
    let debug_mode = std::env::var("PROBE_DEBUG").unwrap_or_default() == "1";

    // Generate a single session ID instead of looping
    if (0..10).next().is_some() {
        // Generate a deterministic 4-character session ID based on process info
        use ahash::RandomState;
        use std::hash::{BuildHasher, Hash, Hasher};

        let build_hasher = RandomState::with_seeds(12345, 67890, 11111, 22222);
        let mut hasher = build_hasher.build_hasher();
        std::process::id().hash(&mut hasher);
        "PROBE_SESSION_SALT_2024".hash(&mut hasher);

        // Use day-level timestamp for cache invalidation while maintaining determinism within the day
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let day_timestamp = now.as_secs() / 86400; // Day-level granularity
        day_timestamp.hash(&mut hasher);

        let session_id = format!("{:04x}", hasher.finish() & 0xFFFF);

        // Convert to lowercase for consistency
        let session_id = session_id.to_lowercase();

        if debug_mode {
            eprintln!("DEBUG: Generated session ID: {session_id}");
        }

        // We don't check for existing cache files here since we're just generating a session ID
        // The actual cache file will be created with both session ID and query hash
        if debug_mode {
            eprintln!("DEBUG: Generated new session ID: {session_id}");
        }
        // Convert to a static string (this leaks memory, but it's a small amount and only happens once per session)
        let static_id: &'static str = Box::leak(session_id.into_boxed_str());
        return Ok((static_id, true));
    }

    // If we couldn't generate a unique ID after 10 attempts, return an error
    Err(anyhow::anyhow!(
        "Failed to generate a unique session ID after multiple attempts"
    ))
}

#[cfg(test)]
mod tests {
    #[test]
    fn pending_support_is_only_a_hint_and_accepts_legacy_sessions() {
        let mut c = super::SessionCache::new("s".into(), "q".into());
        let old = serde_json::to_string(&c).unwrap();
        assert!(!old.contains("pending_support"));
        c = serde_json::from_str(&old).unwrap();
        assert_eq!(c.pending_support, None);
        c.pending_support = super::support_key("impl.rs", (4, 6), "fn decode() {}");
        let encoded = serde_json::to_string(&c).unwrap();
        assert!(!encoded.contains("decode") && !encoded.contains("impl.rs"));
        c = serde_json::from_str(&encoded).unwrap();
        assert!(c.pending_support.is_some());
        assert!(c.block_identifiers.is_empty() && c.unprinted("impl.rs", (4, 6)));
        c.printed
            .insert("impl.rs".into(), super::Spans(vec![(5, 5)]));
        assert!(!c.unprinted("./impl.rs", (4, 6)));
        assert!(c.unprinted("impl.rs", (6, 8)));
        c.add_to_cache(super::range_key("impl.rs", (6, 8)));
        assert!(!c.unprinted("impl.rs", (6, 8)));
    }

    #[test]
    fn pending_support_revalidates_span_path_content_and_size() {
        use super::support_key;
        let key = support_key("b.py", (1, 32), "def set_flag(): pass");
        assert!(key.is_some());
        assert_ne!(key, support_key("c.py", (1, 32), "def set_flag(): pass"));
        assert_ne!(key, support_key("b.py", (2, 33), "def set_flag(): pass"));
        assert_ne!(key, support_key("b.py", (1, 32), "def get_flag(): pass"));
        assert_eq!(support_key("b.py", (1, 33), "x"), None);
        assert_eq!(support_key("b.py", (3, 2), "x"), None);
        assert_eq!(support_key("b.py", (1, 2), &"x".repeat(2401)), None);
    }

    #[test]
    fn cached_ranges_keep_gaps_and_merge_overlapping_fragments_in_any_order() {
        let spans = [(12, 15), (2, 3), (2, 2), (6, 9), (3, 4), (8, 10), (4, 4)];
        for mut entries in [spans.to_vec(), spans.into_iter().rev().collect()] {
            for _ in 0..entries.len() {
                entries.rotate_left(1);
                let mut ranges = super::Spans(entries.clone());
                ranges.normalize();
                for line in 0..20 {
                    assert_eq!(
                        ranges.contains(line),
                        spans.iter().any(|&(a, b)| (a..=b).contains(&line))
                    );
                }
            }
        }
    }
    use super::*;
    use probe_code::models::SearchResult;

    #[test]
    fn printed_rows_merge_across_pages_without_claiming_hidden_source() {
        let mut cache = SessionCache::new("test".into(), "query".into());
        cache.add_to_cache(range_key("a.rs", (2, 40)));
        cache.file_md5_hashes.insert("a.rs".into(), "v1".into());
        cache.record_printed(&[
            ("./a.rs".into(), "v1".into(), vec![12, 13, 16]),
            ("a.rs".into(), "v1".into(), vec![1, 2, 3]),
        ]);
        assert_eq!(cache.printed.len(), 1);
        let json = serde_json::to_string(&cache).unwrap();
        let mut restored: SessionCache = serde_json::from_str(&json).unwrap();
        restored.record_printed(&[("a.rs".into(), "v1".into(), vec![13, 14, 15])]);
        assert_eq!(restored.printed["a.rs"].0, [(1, 3), (12, 16)]);
        assert!(!restored.printed["a.rs"].contains(4));
        assert!(restored.is_cached("a.rs:2-40"));
        // A legacy or incomplete record cannot establish visibility.
        restored.file_md5_hashes.clear();
        restored.validate_and_invalidate_cache(false).unwrap();
        assert!(restored.printed.is_empty());
    }

    #[test]
    fn edits_between_render_and_commit_cannot_claim_the_new_source() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let path = file.path().to_string_lossy().into_owned();
        let mut cache = SessionCache::new("test".into(), "query".into());
        std::fs::write(file.path(), "first\nsecond\n").unwrap();
        let old = calculate_file_md5(file.path()).unwrap();
        // A context-only file may not have contributed any pagination keys.
        cache.record_printed(&[(path.clone(), old.clone(), vec![1])]);
        assert!(cache.printed[&path].contains(1));
        std::fs::write(file.path(), "changed\nsecond\n").unwrap();
        cache.update_file_md5(&path).unwrap();
        cache.record_printed(&[(path.clone(), old.clone(), vec![1, 2])]);
        assert!(cache.printed.is_empty());
        let current = calculate_file_md5(file.path()).unwrap();
        cache.record_printed(&[
            (path.clone(), current, vec![2]),
            (path.clone(), old, vec![1]),
        ]);
        assert_eq!(cache.printed[&path].0, [(2, 2)]);
    }

    #[test]
    fn stale_render_cannot_hide_new_matches_under_a_refreshed_digest() {
        let mut cache = SessionCache::new("test".into(), "query".into());
        for path in ["./changed.rs", "stable.rs", "gone.rs"] {
            cache.add_to_cache(range_key(path, (1, 3)));
            cache.coverage.push(Coverage {
                supporting: false,
                linked: false,
                file: path.into(),
                span: (1, 3),
                shown: vec![1],
            });
        }
        cache
            .file_md5_hashes
            .insert("changed.rs".into(), "new".into());
        cache
            .file_md5_hashes
            .insert("stable.rs".into(), "ok".into());
        let rendered = [
            ("./changed.rs".into(), "old".into(), vec![1]),
            ("stable.rs".into(), "ok".into(), vec![1]),
            ("gone.rs".into(), "old".into(), vec![1]),
        ];
        cache.reject_stale_ranges(&rendered, HashSet::new());
        assert_eq!(cache.block_identifiers.len(), 1);
        assert!(cache.is_cached("stable.rs:1-3"));
        assert_eq!(cache.coverage.len(), 1);
        assert_eq!(cache.coverage[0].file, "stable.rs");
    }

    #[test]
    fn printed_history_limits_never_hide_gaps_or_change_pagination() {
        let mut cache = SessionCache::new("test".into(), "query".into());
        cache.add_to_cache(range_key("a.rs", (1, 30)));
        cache.file_md5_hashes.insert("a.rs".into(), "v1".into());
        cache.file_md5_hashes.insert("b.rs".into(), "v1".into());
        let sparse = (1..=2 * MAX_PRINTED_RUNS + 1).step_by(2).collect();
        cache.record_printed(&[
            ("x".repeat(MAX_PRINTED_PATH_BYTES + 1), "v1".into(), vec![1]),
            ("a.rs".into(), "v1".into(), sparse),
        ]);
        cache.record_printed(&[("b.rs".into(), "v1".into(), vec![3])]);
        assert_eq!(cache.printed.len(), 1);
        let spans = &cache.printed["a.rs"];
        assert_eq!(spans.0.len(), MAX_PRINTED_RUNS);
        assert!(spans.contains(1));
        assert!(!spans.contains(2));
        assert!(!spans.contains(2 * MAX_PRINTED_RUNS + 1));
        assert_eq!(cache.block_identifiers.len(), 1);
        assert!(cache.is_cached("a.rs:1-30"));
    }

    #[test]
    fn edited_files_invalidate_outline_coverage_and_old_cache_still_loads() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let path = file.path().to_string_lossy().to_string();
        let mut cache = SessionCache::new("test".into(), "query".into());
        let legacy = serde_json::to_string(&cache).unwrap();
        assert!(!legacy.contains("coverage"));
        assert!(!legacy.contains("printed"));
        cache = serde_json::from_str(&legacy).unwrap();
        assert!(cache.printed.is_empty());
        cache.update_file_md5(&path).unwrap();
        let digest = calculate_file_md5(file.path()).unwrap();
        cache.record_printed(&[(path.clone(), digest, vec![1, 12])]);
        cache.coverage.push(Coverage {
            supporting: false,
            linked: false,
            file: path.clone(),
            span: (1, 12),
            shown: vec![1, 12],
        });
        cache.add_to_cache(range_key(&path, (1, 12)));
        cache.validate_and_invalidate_cache(false).unwrap();
        assert_eq!(cache.coverage.len(), 1);
        assert!(cache.printed[&path].contains(12));
        std::fs::write(file.path(), "new version").unwrap();
        cache.validate_and_invalidate_cache(false).unwrap();
        assert!(cache.printed.is_empty());
        assert!(cache.coverage.is_empty() && cache.block_identifiers.is_empty());
    }

    #[test]
    fn test_path_normalization() {
        // Test that normalize_path removes leading "./"
        assert_eq!(normalize_path("./path/to/file.rs"), "path/to/file.rs");
        assert_eq!(normalize_path("path/to/file.rs"), "path/to/file.rs");
    }

    #[test]
    fn test_query_hashing() {
        // Test that different queries produce different hashes
        let hash1 = hash_query("query1");
        let hash2 = hash_query("query2");
        assert_ne!(hash1, hash2);

        // Test that the same query produces the same hash
        let hash3 = hash_query("query1");
        assert_eq!(hash1, hash3);
    }

    #[test]
    fn test_cache_key_generation_with_different_path_formats() {
        // Create two search results with the same path but different formats
        let result1 = SearchResult {
            file: "./path/to/file.rs".to_string(),
            lines: (10, 20),
            node_type: "function".to_string(),
            code: "".to_string(),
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
            lsp_info: None,
            context_role: None,
            owner_resolution: None,
            deferred_reads: Default::default(),
            call_site: None,
            parent_context: None,
        };

        let result2 = SearchResult {
            file: "path/to/file.rs".to_string(),
            lines: (10, 20),
            node_type: "function".to_string(),
            code: "".to_string(),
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
            lsp_info: None,
            context_role: None,
            owner_resolution: None,
            deferred_reads: Default::default(),
            call_site: None,
            parent_context: None,
        };

        // Generate cache keys for both results
        let key1 = generate_cache_key(&result1);
        let key2 = generate_cache_key(&result2);

        // The cache keys should be identical
        assert_eq!(key1, key2);
        assert_eq!(key1, "path/to/file.rs:10-20");
    }

    #[test]
    fn test_session_cache_with_query_hash() {
        // Test that different queries for the same session have different cache paths
        let session_id = "test_session";
        let query1 = "query1";
        let query2 = "query2";

        let hash1 = hash_query(query1);
        let hash2 = hash_query(query2);

        let path1 = SessionCache::get_cache_path(session_id, &hash1);
        let path2 = SessionCache::get_cache_path(session_id, &hash2);

        // Paths should be different for different queries
        assert_ne!(path1, path2);

        // Create caches with different queries
        let cache1 = SessionCache::new(session_id.to_string(), hash1);
        let cache2 = SessionCache::new(session_id.to_string(), hash2);

        // Caches should have different query hashes
        assert_ne!(cache1.query_hash, cache2.query_hash);
    }
}

// A call spelling can suggest a definition on another page. It never
// establishes a resolved edge. Keep at most one page of hints, no source.
pub(super) fn observe(cues: &mut Vec<CallCue>, path: &str, text: &str) {
    let line = text.trim_start();
    if line.starts_with("//") || line.starts_with('#') || line.starts_with('*') || line.len() > 2048
    {
        return;
    }
    for (offset, ch) in text.char_indices() {
        if !matches!(ch, '(' | '<') {
            continue;
        }
        if cues.len() >= 128 {
            break;
        }
        let prefix = text[..offset].trim_end();
        let name = prefix
            .rsplit(|c: char| c != '_' && !c.is_alphanumeric())
            .next()
            .unwrap_or_default();
        if !(4..=100).contains(&name.len()) || !name.chars().any(char::is_alphabetic) {
            continue;
        }
        if ch == '<' && !text[offset..].contains('>') {
            continue;
        }
        let origin = cache_hash(path.strip_prefix("./").unwrap_or(path));
        let key = CallCue(origin, cache_hash(name));
        if !cues.contains(&key) {
            cues.push(key);
        }
        if let Some((stem, _)) = name
            .rsplit_once('_')
            .filter(|(stem, _)| stem.len() >= 6 && stem.contains('_'))
        {
            let sibling = CallCue(origin, cache_hash((normalize_path(path), stem)));
            if cues.len() < 128 && !cues.contains(&sibling) {
                cues.push(sibling);
            }
        }
    }
}
pub(super) fn cue(cues: &[CallCue], path: &Path, name: &str) -> u8 {
    let contains = |key| cues.iter().any(|cue| cue.1 == key);
    if contains(cache_hash(name)) {
        if path.file_stem().is_some_and(|s| s == name) {
            4
        } else if name.len() >= 8 {
            3
        } else if name.len() >= 5 {
            1
        } else {
            0
        }
    } else if name.contains('_')
        && contains(cache_hash((normalize_path(&path.to_string_lossy()), name)))
    {
        2
    } else {
        0
    }
}

#[cfg(test)]
mod cue_tests {
    use super::*;
    #[test]
    fn allow_calls_generics_and_local_sibling_hints_only() {
        let mut hints = Vec::new();
        let path = Path::new("src/net.rs");
        observe(
            &mut hints,
            "./src/net.rs",
            "let result = task.process_entry_async(x); parseItems<T>(y)",
        );
        assert!(cue(&hints, path, "process_entry_async") > 0);
        assert!(cue(&hints, path, "parseItems") > 0);
        assert!(cue(&hints, path, "process_entry") > 0);
        assert_eq!(cue(&hints, Path::new("src/other.rs"), "process_entry"), 0);
        assert_eq!(cue(&hints, path, "result"), 0);
    }
    #[test]
    fn only_an_unchanged_caller_can_suggest_a_helper() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        let helper = dir.path().join("helper");
        let mut cache = SessionCache::new("s".into(), "q".into());
        for (file, text) in [
            (&a, "firstHelper(); sharedHelper(); local_item_async()"),
            (&b, "secondHelper(); sharedHelper()"),
        ] {
            std::fs::write(file, text).unwrap();
            let path = file.to_str().unwrap();
            cache.update_file_md5(path).unwrap();
            observe(&mut cache.cues, path, text);
        }
        observe(&mut cache.cues, "no-digest", "unknownHelper()");
        let saved = serde_json::to_string(&cache).unwrap();
        assert!(!saved.contains("\"cues\":"));
        assert!(saved.contains("\"caller_cues\":"));
        let mut cache: SessionCache = serde_json::from_str(&saved).unwrap();
        cache.validate_and_invalidate_cache(false).unwrap();
        assert!(cue(&cache.cues, &helper, "firstHelper") > 0);
        assert!(cue(&cache.cues, &a, "local_item") > 0);
        assert_eq!(cue(&cache.cues, &helper, "unknownHelper"), 0);

        std::fs::write(&a, "otherWrapper()").unwrap();
        cache.validate_and_invalidate_cache(false).unwrap();
        assert_eq!(cue(&cache.cues, &helper, "firstHelper"), 0);
        assert_eq!(cue(&cache.cues, &a, "local_item"), 0);
        assert!(cue(&cache.cues, &helper, "secondHelper") > 0);
        assert!(cue(&cache.cues, &helper, "sharedHelper") > 0);
        std::fs::remove_file(&b).unwrap();
        cache.validate_and_invalidate_cache(false).unwrap();
        assert!(cache.cues.is_empty());
    }

    #[test]
    fn legacy_spellings_do_not_reset_the_cursor() {
        let mut cache = SessionCache::new("s".into(), "q".into());
        cache.add_to_cache("a:1-5".into());
        let mut obj = serde_json::to_value(cache).unwrap();
        obj["cues"] = serde_json::json!([cache_hash("firstHelper")]);
        let mut cache: SessionCache = serde_json::from_value(obj).unwrap();
        cache.validate_and_invalidate_cache(false).unwrap();
        assert!(cache.cues.is_empty());
        assert!(cache.is_cached("a:1-5"));
    }

    #[test]
    fn one_page_cannot_grow_state_without_bound() {
        let mut hints = Vec::new();
        for n in 0..200 {
            observe(&mut hints, "a", "fn copy_items(t)");
            observe(&mut hints, "a", &format!("fn copy_items_{n}(t)"));
        }
        assert!(hints.len() <= 128);
        let mut cache = SessionCache::new("s".into(), "q".into());
        cache.cues = hints;
        let serialized = serde_json::to_string(&cache).unwrap();
        assert!(!serialized.contains("copy_items"));
        assert!(cache.block_identifiers.is_empty());
    }
}
