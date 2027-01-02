use probe_code::models::SearchResult;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

/// A comment and its attached declaration can describe the same source.
/// Collapse only the already ranked page, so a later, larger block cannot
/// replace an earlier hit from outside the page. Leave byte- or token-bound
/// pages alone unless even one token per byte would fit the whole prefix.
pub(super) fn reclaim_contained(
    hits: &mut Vec<SearchResult>,
    count: usize,
    bytes: Option<usize>,
    tokens: Option<usize>,
    gap: Option<usize>,
) {
    if count < 2 || hits.len() <= count {
        return;
    }
    let page = &hits[..count];
    let ceiling = bytes
        .unwrap_or(usize::MAX)
        .min(tokens.unwrap_or(usize::MAX));
    if page.iter().map(|h| h.code.len()).sum::<usize>() > ceiling
        || page.iter().any(|h| {
            h.context_role.is_some() || h.call_site.is_some() || super::search_output::prepared(h)
        })
        || !page
            .windows(2)
            .all(|w| w[0].rank.unwrap_or(usize::MAX) <= w[1].rank.unwrap_or(usize::MAX))
    {
        return;
    }
    // Avoid touching the unbounded tail on ordinary pages.
    let mut spans: Vec<_> = page
        .iter()
        .map(|h| (&h.file, h.lines.0, std::cmp::Reverse(h.lines.1)))
        .collect();
    spans.sort_unstable();
    if spans
        .windows(2)
        .any(|w| w[0].0 == w[1].0 && w[0].2 <= w[1].2)
    {
        let mut tail = hits.split_off(count);
        let mut unique = deduplicate_contained_blocks(std::mem::take(hits));
        if let Some(gap) = gap {
            fill_window(&mut unique, &mut tail, count, ceiling, gap);
        }
        unique.append(&mut tail);
        *hits = unique;
    }
}

// Several hits inside one small region can use a page while leaving
// holes in the implementation. Prefer an already matched fragment in
// those holes over a different file when nested hits free a slot.
fn fill_window(
    page: &mut Vec<SearchResult>,
    tail: &mut Vec<SearchResult>,
    count: usize,
    ceiling: usize,
    gap: usize,
) {
    // Only a single, dense group of first-page hits can claim a
    // continuation. Keep ordinary cross-file and unranked ordering.
    if page.len() < 2
        || !page
            .iter()
            .all(|h| h.file == page[0].file && h.rank.is_some_and(|r| r != usize::MAX))
        || tail
            .first()
            .is_none_or(|h| h.rank.is_none_or(|r| r <= count))
    {
        return;
    }
    let lo = page.iter().map(|h| h.lines.0).min().unwrap();
    let hi = page.iter().map(|h| h.lines.1).max().unwrap();
    let mut spans: Vec<_> = page.iter().map(|h| h.lines).collect();
    spans.sort_unstable();
    let mut end = 0;
    let mut covered = 0usize;
    for (a, b) in spans {
        covered += b.saturating_sub(end.max(a.saturating_sub(1)));
        end = end.max(b);
    }
    if hi.saturating_sub(lo) > covered.saturating_mul(2) {
        return;
    }

    // A match must add new rows without displacing any surviving hit.
    // A partial overlap can complete one fragment in place. Never use a
    // larger enclosing match, or let a merge free unrelated tail slots.
    let mut remaining = ceiling.saturating_sub(page.iter().map(|h| h.code.len()).sum());
    let mut filled = false;
    tail.retain_mut(|h| {
        if page.len() >= count
            || h.file != page[0].file
            || h.lines.1 < lo
            || h.lines.0 > hi
            || h.lines.0 < lo.saturating_sub(gap)
            || h.lines.1 > hi.saturating_add(gap)
            || h.rank
                .is_none_or(|rank| rank <= count || rank == usize::MAX)
            || h.context_role.is_some()
            || h.call_site.is_some()
            || super::search_output::prepared(h)
            || h.code.len() > remaining
            || !page.iter().any(|a| should_merge_blocks(a, h, gap))
        {
            return true;
        }
        let cost = h.code.len();
        let mut overlaps = page
            .iter_mut()
            .filter(|a| a.lines.0 <= h.lines.1 && h.lines.0 <= a.lines.1);
        if let Some(old) = overlaps.next() {
            if overlaps.next().is_some()
                || (old.lines.0 <= h.lines.0 && h.lines.1 <= old.lines.1)
                || (h.lines.0 <= old.lines.0 && old.lines.1 <= h.lines.1)
                || !should_merge_blocks(old, h, 0)
            {
                return true;
            }
            let mut merged = merge_with_policy(
                vec![std::mem::take(old), std::mem::take(h)],
                Some(0),
                true,
                None,
            );
            // Both hits passed the same merge predicate. The extra
            // function boundary in merge_with_policy requires disjoint spans.
            debug_assert_eq!(merged.len(), 1);
            *old = merged.remove(0);
        } else {
            page.push(std::mem::take(h));
        }
        filled = true;
        remaining -= cost;
        false
    });
    if filled {
        // The limiter reorders by rank. Only the selected prefix changes.
        for (i, h) in page.iter_mut().enumerate() {
            h.rank = Some(i + 1);
        }
    }
}

/// Deduplicates overlapping search results where one block fully contains another.
///
/// When multiple search hits land in the same file, the parser may emit both a
/// comment node (with its attached declaration) and the declaration itself as
/// separate results with overlapping line ranges. This function keeps only the
/// larger (containing) block and drops the contained one, preserving matched
/// keywords from both.
///
/// This should run regardless of the `--no-merge` flag — it is deduplication,
/// not merging of adjacent blocks.
pub fn deduplicate_contained_blocks(results: Vec<SearchResult>) -> Vec<SearchResult> {
    if results.len() <= 1 {
        return results;
    }

    // Keep original admission order, including prepared excerpts and call
    // windows whose displayed lines may not cover the whole source range.
    let (mut kept, mut lexical): (Vec<_>, Vec<_>) =
        results.into_iter().enumerate().partition(|(_, hit)| {
            hit.context_role.is_some()
                || hit.call_site.is_some()
                || super::search_output::prepared(hit)
        });
    lexical.sort_by(|(_, a), (_, b)| {
        a.file
            .cmp(&b.file)
            .then(a.lines.0.cmp(&b.lines.0))
            .then(b.lines.1.cmp(&a.lines.1))
    });

    // Once sorted by start and descending end, only the latest outer
    // range can extend far enough to contain a new hit. Accumulate offsets
    // in bulk and deduplicate once per container, even for dense matches.
    let mut lexical = lexical.into_iter().peekable();
    while let Some((mut order, mut outer)) = lexical.next() {
        let mut changed = false;
        while let Some((i, inner)) =
            lexical.next_if(|(_, hit)| hit.file == outer.file && hit.lines.1 <= outer.lines.1)
        {
            changed = true;
            order = order.min(i);
            if let Some(words) = inner.matched_keywords {
                outer
                    .matched_keywords
                    .get_or_insert_with(Vec::new)
                    .extend(words);
            }
            if let Some(rows) = inner.matched_lines {
                let offset = inner.lines.0 - outer.lines.0;
                outer
                    .matched_lines
                    .get_or_insert_with(Vec::new)
                    .extend(rows.into_iter().map(|n| n + offset));
            }
            if inner.rank.unwrap_or(usize::MAX) < outer.rank.unwrap_or(usize::MAX) {
                outer.rank = inner.rank;
                outer.bm25_rank = inner.bm25_rank;
                outer.tfidf_rank = inner.tfidf_rank;
                outer.combined_score_rank = inner.combined_score_rank;
                outer.hybrid2_rank = inner.hybrid2_rank;
                outer.new_score = inner.new_score;
                outer.score = inner.score;
                outer.bm25_score = inner.bm25_score;
                outer.tfidf_score = inner.tfidf_score;
            }
            if outer.symbol_signature.is_none() {
                outer.symbol_signature = inner.symbol_signature;
            }
        }
        if changed {
            if let Some(rows) = &mut outer.matched_lines {
                rows.sort_unstable();
                rows.dedup();
            }
            if let Some(words) = &mut outer.matched_keywords {
                words.sort_unstable();
                words.dedup();
            }
        }
        kept.push((order, outer));
    }
    kept.sort_unstable_by_key(|(order, _)| *order);
    kept.into_iter().map(|(_, hit)| hit).collect()
}

/// Merges ranked search results that are adjacent or overlapping
///
/// This function should be called AFTER ranking and limiting to merge blocks
/// that come from the same file and are adjacent or overlapping.
///
/// # Arguments
/// * `results` - A vector of already ranked and limited SearchResult objects
/// * `threshold` - Maximum number of lines between blocks to consider them adjacent (default: 5)
///
/// # Returns
/// A new vector of SearchResult objects with adjacent blocks merged
pub fn merge_ranked_blocks(
    results: Vec<SearchResult>,
    threshold: Option<usize>,
) -> Vec<SearchResult> {
    merge_with_policy(results, threshold, false, None)
}

// A gap in a merged block can contain matches deferred by the limiter.
// Its outer coordinates alone cannot establish what the caller has seen.
pub(super) type DisjointBlocks =
    std::collections::HashMap<String, std::collections::HashSet<(usize, usize)>>;

// An adjacent large function can force an independently useful small
// function through compaction. Keep the two source spans separate.
pub(super) fn merge_with_policy(
    results: Vec<SearchResult>,
    threshold: Option<usize>,
    preserve_functions: bool,
    mut disjoint: Option<&mut DisjointBlocks>,
) -> Vec<SearchResult> {
    let debug_mode = std::env::var("DEBUG").unwrap_or_default() == "1";
    let threshold = threshold.unwrap_or(5); // Default to 5 lines if not specified

    if results.is_empty() {
        return results;
    }

    if debug_mode {
        eprintln!(
            "DEBUG: Starting post-rank merging of {} results with threshold {}",
            results.len(),
            threshold
        );
    }

    // Store the original count before we move results
    let original_count = results.len();

    // Group results by file - use BTreeMap for deterministic iteration order
    let mut file_blocks: BTreeMap<String, Vec<SearchResult>> = BTreeMap::new();

    for result in results {
        file_blocks
            .entry(result.file.clone())
            .or_default()
            .push(result);
    }

    let mut merged_results = Vec::new();

    // Process each file's blocks
    for (file_path, mut blocks) in file_blocks {
        if debug_mode {
            eprintln!(
                "DEBUG: Processing {} blocks from file: {}",
                blocks.len(),
                file_path
            );
        }

        // If file only has one block, no need to merge
        if blocks.len() == 1 {
            merged_results.push(blocks.remove(0));
            continue;
        }

        // Sort blocks by start line for merging
        blocks.sort_by_key(|block| block.lines.0);

        // Compute boundaries before merging. An overlapping expression can
        // otherwise change the winning node type and join both functions.
        let mut boundaries = Vec::new();
        if preserve_functions {
            let mut previous = None;
            for block in blocks.iter().filter(|b| is_function_like(&b.node_type)) {
                if let Some(prev) = previous {
                    if separate_evidence(prev, block) {
                        boundaries.push(block.lines.0);
                    }
                }
                previous = Some(block);
            }
        }

        // Keep track of blocks we've already processed
        let mut processed = vec![false; blocks.len()];
        let mut merged_blocks = Vec::new();

        // Process each block
        for i in 0..blocks.len() {
            if processed[i] {
                continue;
            }

            // Start with the current block
            let mut current_block = blocks[i].clone();
            let mut crosses_gap = false;
            processed[i] = true;

            let mut changed = true;

            // Keep trying to merge blocks until no more merges are possible
            while changed {
                changed = false;

                // Starts are sorted. Even a comment paired with a function
                // cannot bridge more than twice the normal gap. Recompute
                // the bound after each merge, and revisit nearby blocks if
                // the range or winning node type changed.
                for (j, next_block) in blocks.iter().enumerate().skip(i + 1) {
                    if next_block.lines.0
                        > current_block
                            .lines
                            .1
                            .saturating_add(threshold.saturating_mul(2))
                            .saturating_add(1)
                    {
                        break;
                    }
                    if processed[j] {
                        continue;
                    }

                    if should_merge_blocks(&current_block, next_block, threshold)
                        && boundaries.partition_point(|&cut| cut <= current_block.lines.0)
                            == boundaries.partition_point(|&cut| cut <= next_block.lines.0)
                    {
                        if debug_mode {
                            eprintln!(
                                "DEBUG: Merging blocks - current: {}-{}, next: {}-{}",
                                current_block.lines.0,
                                current_block.lines.1,
                                next_block.lines.0,
                                next_block.lines.1
                            );
                        }

                        // Blocks are sorted by source position.
                        crosses_gap |= next_block.lines.0 > current_block.lines.1.saturating_add(1);
                        // Merge the blocks
                        let merged_start = current_block.lines.0.min(next_block.lines.0);
                        let merged_end = current_block.lines.1.max(next_block.lines.1);
                        let merged_code = merge_block_content(&current_block, next_block);

                        // Retain the best member's rank and metadata even when
                        // the winning block comes later in source order.
                        if next_block.rank.unwrap_or(usize::MAX)
                            < current_block.rank.unwrap_or(usize::MAX)
                        {
                            current_block.rank = next_block.rank;
                            current_block.bm25_rank = next_block.bm25_rank;
                            current_block.tfidf_rank = next_block.tfidf_rank;
                            current_block.hybrid2_rank = next_block.hybrid2_rank;
                            current_block.combined_score_rank = next_block.combined_score_rank;
                            current_block.node_type.clone_from(&next_block.node_type);
                            current_block
                                .symbol_signature
                                .clone_from(&next_block.symbol_signature);
                            current_block
                                .parent_context
                                .clone_from(&next_block.parent_context);
                            current_block.lsp_info.clone_from(&next_block.lsp_info);
                        }

                        // Combine scores and term statistics
                        let merged_score = merge_scores(&current_block, next_block);
                        let merged_term_stats = merge_term_statistics(&current_block, next_block);

                        // Merge matched_lines - adjust line numbers relative to new merged block
                        let merged_matched_lines =
                            merge_matched_lines(&current_block, next_block, merged_start);

                        // Merge matched_keywords - combine and deduplicate
                        let merged_matched_keywords =
                            merge_matched_keywords(&current_block, next_block);

                        // Update the current block
                        current_block.lines = (merged_start, merged_end);
                        current_block.code = merged_code;
                        current_block.score = merged_score.0;
                        current_block.tfidf_score = merged_score.1;
                        current_block.bm25_score = merged_score.2;
                        current_block.new_score = merged_score.3;
                        current_block.block_unique_terms = merged_term_stats.0;
                        current_block.block_total_matches = merged_term_stats.1;
                        current_block.matched_lines = merged_matched_lines;
                        current_block.matched_keywords = merged_matched_keywords;

                        // Adopt a symbol signature from the merged-in block when
                        // the current block has none (e.g. its byte range spanned
                        // multiple top-level AST nodes and could not be resolved)
                        if current_block.symbol_signature.is_none() {
                            current_block.symbol_signature = next_block.symbol_signature.clone();
                        }

                        // Mark this block as processed
                        processed[j] = true;
                        changed = true;
                    }
                }
            }

            if crosses_gap {
                if let Some(map) = disjoint.as_deref_mut() {
                    map.entry(file_path.clone())
                        .or_default()
                        .insert(current_block.lines);
                }
            }
            // Add the merged block to results
            merged_blocks.push(current_block);
        }

        // Add the merged blocks to the final results
        merged_results.extend(merged_blocks);
    }

    if debug_mode {
        eprintln!(
            "DEBUG: Post-rank merging complete. Merged {} blocks into {} blocks",
            original_count,
            merged_results.len()
        );
    }

    // File grouping and source order are only needed while computing unions.
    // Stable sorting leaves ties in deterministic file/line order.
    merged_results.sort_by_key(|block| block.rank.unwrap_or(usize::MAX));
    merged_results
}

/// Helper function to determine if two blocks should be merged
///
/// # Arguments
/// * `block1` - First search result
/// * `block2` - Second search result
/// * `threshold` - Maximum number of lines between blocks to consider them adjacent
///
/// # Returns
/// `true` if blocks should be merged, `false` otherwise
pub fn should_merge_blocks(block1: &SearchResult, block2: &SearchResult, threshold: usize) -> bool {
    let debug_mode = std::env::var("DEBUG").unwrap_or_default() == "1";

    // Context blocks are intentionally scoped AST ranges. Joining even
    // adjacent ranges can reintroduce unrelated code or lose a support role.
    if block1.context_role.is_some() || block2.context_role.is_some() {
        return false;
    }

    // Check if both blocks have parent_file_id, and if they match
    if let (Some(file_id1), Some(file_id2)) = (&block1.parent_file_id, &block2.parent_file_id) {
        if file_id1 != file_id2 {
            if debug_mode {
                eprintln!("DEBUG: Blocks not merged - different parent file IDs");
            }
            return false;
        }
    } else {
        // If blocks don't have parent_file_id, check if they're from the same file
        if block1.file != block2.file {
            if debug_mode {
                eprintln!("DEBUG: Blocks not merged - different files");
            }
            return false;
        }
    }

    // Get line ranges
    let (start1, end1) = block1.lines;
    let (start2, end2) = block2.lines;

    // Blocks should be merged if:
    // 1. They overlap
    // 2. Or they are within the threshold distance
    // 3. Or one is a comment and is adjacent to a function

    // Check for overlap first
    let overlapping = start1 <= end2 && start2 <= end1;

    // If not overlapping, check the gap size
    let distance = if overlapping {
        0
    } else if start2 > end1 {
        start2 - end1 - 1 // Subtract 1 because we want the gap size
    } else {
        start1 - end2 - 1
    };

    let comment_with_function = (block1.node_type.contains("comment")
        && is_function_like(&block2.node_type))
        || (block2.node_type.contains("comment") && is_function_like(&block1.node_type));

    let should_merge = overlapping
        || distance <= threshold
        || (comment_with_function && distance <= threshold.saturating_mul(2));

    if debug_mode {
        eprintln!("DEBUG: Considering merging blocks - Block1: type='{}' lines {}-{}, Block2: type='{}' lines {}-{}, threshold: {}",
                 block1.node_type, start1, end1, block2.node_type, start2, end2, threshold);
        eprintln!(
            "DEBUG: Should merge: {should_merge} (distance: {distance}, threshold: {threshold})"
        );
    }

    should_merge
}

// Compaction of a large function can hide a different operand in its
// short neighbor. Only separate the two when that neighbor contributes
// a query term of its own. Repeated hits can still share context.
fn separate_evidence(a: &SearchResult, b: &SearchResult) -> bool {
    let size = |r: &SearchResult| r.lines.1.saturating_sub(r.lines.0);
    let (small, large) = if size(a) <= size(b) { (a, b) } else { (b, a) };
    let (Some(terms), Some(other)) = (&small.matched_keywords, &large.matched_keywords) else {
        return false;
    };
    size(large) >= super::definitions::FULL_LINES
        && size(small) < super::definitions::FULL_LINES
        && (a.lines.1 < b.lines.0 || b.lines.1 < a.lines.0)
        && is_function_like(&a.node_type)
        && is_function_like(&b.node_type)
        && terms.iter().any(|t| !other.contains(t))
}

/// Helper function to check if a node type represents a function-like construct
fn is_function_like(node_type: &str) -> bool {
    node_type.contains("function")
        || node_type.contains("method")
        || node_type.contains("fn")
        || node_type.contains("func")
}

/// Helper function to merge the content of two blocks
///
/// # Arguments
/// * `block1` - First search result
/// * `block2` - Second search result
///
/// # Returns
/// The merged code content
fn merge_block_content(block1: &SearchResult, block2: &SearchResult) -> String {
    // Extract line ranges
    let (start1, end1) = block1.lines;
    let (start2, end2) = block2.lines;

    // Calculate the merged range
    let merged_start = start1.min(start2);
    let merged_end = end1.max(end2);

    // If the blocks are already complete, we can use simpler logic
    if start1 == merged_start && end1 == merged_end {
        return block1.code.clone();
    }

    if start2 == merged_start && end2 == merged_end {
        return block2.code.clone();
    }

    // We need to extract the merged content from the file
    // For simplicity, we'll use the content from the blocks we have
    // This is not perfect, as we might be missing some lines in between,
    // but it's a reasonable approximation without loading the file again

    // Convert content to lines
    let lines1: Vec<&str> = block1.code.lines().collect();
    let lines2: Vec<&str> = block2.code.lines().collect();

    // Map lines to their absolute positions in the file
    // Use BTreeMap for deterministic iteration order to fix non-deterministic merging behavior
    let mut line_map: BTreeMap<usize, String> = BTreeMap::new();

    for (i, line) in lines1.iter().enumerate() {
        let abs_pos = start1 + i;
        line_map.insert(abs_pos, line.to_string());
    }

    for (i, line) in lines2.iter().enumerate() {
        let abs_pos = start2 + i;
        line_map.entry(abs_pos).or_insert_with(|| line.to_string());
    }

    // Build the merged content from the line map
    let mut merged_lines = Vec::new();
    let mut current_line = merged_start;
    let debug_mode = std::env::var("DEBUG").unwrap_or_default() == "1";

    // Try to open the file to fill small gaps
    let file_path = Path::new(&block1.file);
    let file_result = File::open(file_path);
    let file_content_available = file_result.is_ok();
    let _reader = file_result.map(BufReader::new).ok(); // Used for debugging purposes only

    if debug_mode {
        eprintln!(
            "DEBUG: Current working directory: {:?}",
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("unknown"))
        );
        eprintln!(
            "DEBUG: Attempting to read file: {:?}",
            file_path
                .canonicalize()
                .unwrap_or_else(|_| PathBuf::from(file_path))
        );
        eprintln!("DEBUG: File exists: {}", file_path.exists());
        eprintln!("DEBUG: File can be opened: {file_content_available}");
    }

    while current_line <= merged_end {
        if let Some(line_content) = line_map.get(&current_line) {
            merged_lines.push(line_content.clone());
            current_line += 1;
        } else {
            // This is a gap in our knowledge - find the entire gap range
            let gap_start = current_line;
            let mut gap_end = current_line;

            // Find the end of the gap
            while gap_end < merged_end && !line_map.contains_key(&(gap_end + 1)) {
                gap_end += 1;
            }

            let gap_size = gap_end - gap_start + 1;

            // For small gaps (less than 10 lines), try to read the actual content
            if gap_size < 10 {
                if file_content_available {
                    if debug_mode {
                        eprintln!(
                            "DEBUG: Attempting to fill small gap from line {} to {} from file {}",
                            gap_start, gap_end, block1.file
                        );
                    }

                    // Read the file content directly instead of using a reader clone
                    // which might have its position already moved forward
                    let file_result = File::open(Path::new(&block1.file));

                    if let Ok(file) = file_result {
                        let reader = BufReader::new(file);

                        if debug_mode {
                            eprintln!("DEBUG: Created fresh file reader for gap");
                        }

                        // Read the file line by line
                        let mut lines_read = Vec::new();
                        let mut current_line_in_file = 1;

                        for line_content in reader.lines().map_while(Result::ok) {
                            if current_line_in_file >= gap_start && current_line_in_file <= gap_end
                            {
                                lines_read.push(line_content);
                            }

                            current_line_in_file += 1;

                            if current_line_in_file > gap_end {
                                break;
                            }
                        }

                        // Add the actual content for the gap
                        if !lines_read.is_empty() {
                            if debug_mode {
                                eprintln!(
                                    "DEBUG: Successfully read {} lines for gap",
                                    lines_read.len()
                                );
                            }
                            merged_lines.extend(lines_read);
                            current_line = gap_end + 1;
                            continue;
                        } else if debug_mode {
                            eprintln!("DEBUG: No lines were read for the gap (empty lines)");
                        }
                    } else if debug_mode {
                        eprintln!("DEBUG: Could not create fresh file reader");
                    }
                } else if debug_mode {
                    eprintln!("DEBUG: File content not available for {}", block1.file);
                }

                // For small gaps where we couldn't read the file or no lines were read,
                // include a special placeholder indicating we want to include these lines
                merged_lines.push(format!(
                    "... lines {gap_start}-{gap_end} should be included ..."
                ));
            } else {
                // Add a more informative placeholder showing how many lines were skipped for larger gaps
                merged_lines.push(format!("... lines {gap_start}-{gap_end} skipped..."));
            }

            // Move past the gap
            current_line = gap_end + 1;
        }
    }

    merged_lines.join("\n")
}

/// Helper function to merge scores from two blocks
///
/// # Arguments
/// * `block1` - First search result
/// * `block2` - Second search result
///
/// # Returns
/// Tuple of (score, tfidf_score, bm25_score, new_score) for the merged block
fn merge_scores(
    block1: &SearchResult,
    block2: &SearchResult,
) -> (Option<f64>, Option<f64>, Option<f64>, Option<f64>) {
    // For each score, take the maximum of the two blocks' scores
    let score = match (block1.score, block2.score) {
        (Some(s1), Some(s2)) => Some(s1.max(s2)),
        (Some(s), None) | (None, Some(s)) => Some(s),
        _ => None,
    };

    let tfidf_score = match (block1.tfidf_score, block2.tfidf_score) {
        (Some(s1), Some(s2)) => Some(s1.max(s2)),
        (Some(s), None) | (None, Some(s)) => Some(s),
        _ => None,
    };

    let bm25_score = match (block1.bm25_score, block2.bm25_score) {
        (Some(s1), Some(s2)) => Some(s1.max(s2)),
        (Some(s), None) | (None, Some(s)) => Some(s),
        _ => None,
    };

    let new_score = match (block1.new_score, block2.new_score) {
        (Some(s1), Some(s2)) => Some(s1.max(s2)),
        (Some(s), None) | (None, Some(s)) => Some(s),
        _ => None,
    };

    (score, tfidf_score, bm25_score, new_score)
}

/// Helper function to merge term statistics from two blocks
///
/// # Arguments
/// * `block1` - First search result
/// * `block2` - Second search result
///
/// # Returns
/// Tuple of (block_unique_terms, block_total_matches) for the merged block
fn merge_term_statistics(
    block1: &SearchResult,
    block2: &SearchResult,
) -> (Option<usize>, Option<usize>) {
    // For unique terms, we take the maximum (since merging blocks shouldn't reduce matched terms)
    let unique_terms = match (block1.block_unique_terms, block2.block_unique_terms) {
        (Some(t1), Some(t2)) => Some(t1.max(t2)),
        (Some(t), None) | (None, Some(t)) => Some(t),
        _ => None,
    };

    // For total matches, we sum them (this might overcount if same terms appear in both blocks)
    // A more accurate approach would require re-processing the merged content
    let total_matches = match (block1.block_total_matches, block2.block_total_matches) {
        (Some(t1), Some(t2)) => Some(t1 + t2),
        (Some(t), None) | (None, Some(t)) => Some(t),
        _ => None,
    };

    (unique_terms, total_matches)
}

/// Merge matched_lines from two blocks, adjusting line numbers for the merged block
fn merge_matched_lines(
    block1: &SearchResult,
    block2: &SearchResult,
    merged_start: usize,
) -> Option<Vec<usize>> {
    let mut merged_lines = Vec::new();

    // Add lines from block1, adjusting relative to merged block start
    if let Some(ref lines) = block1.matched_lines {
        for &line in lines {
            // Convert from block1-relative to absolute, then to merged-block-relative
            let absolute_line = block1.lines.0 + line;
            let merged_relative = absolute_line - merged_start;
            merged_lines.push(merged_relative);
        }
    }

    // Add lines from block2, adjusting relative to merged block start
    if let Some(ref lines) = block2.matched_lines {
        for &line in lines {
            // Convert from block2-relative to absolute, then to merged-block-relative
            let absolute_line = block2.lines.0 + line;
            let merged_relative = absolute_line - merged_start;
            merged_lines.push(merged_relative);
        }
    }

    if merged_lines.is_empty() {
        None
    } else {
        // Sort the lines for consistent output
        merged_lines.sort_unstable();
        merged_lines.dedup();
        Some(merged_lines)
    }
}

/// Merge matched_keywords from two blocks, combining and deduplicating
fn merge_matched_keywords(block1: &SearchResult, block2: &SearchResult) -> Option<Vec<String>> {
    let mut keywords = std::collections::HashSet::new();

    // Add keywords from block1
    if let Some(ref kw) = block1.matched_keywords {
        for keyword in kw {
            keywords.insert(keyword.clone());
        }
    }

    // Add keywords from block2
    if let Some(ref kw) = block2.matched_keywords {
        for keyword in kw {
            keywords.insert(keyword.clone());
        }
    }

    if keywords.is_empty() {
        None
    } else {
        // Convert to sorted Vec for consistent output
        let mut keyword_vec: Vec<String> = keywords.into_iter().collect();
        keyword_vec.sort();
        Some(keyword_vec)
    }
}

#[cfg(test)]
mod dedup_tests {
    use super::*;

    fn make_result(file: &str, start: usize, end: usize, node_type: &str) -> SearchResult {
        SearchResult {
            file: file.to_string(),
            lines: (start, end),
            node_type: node_type.to_string(),
            code: format!("code lines {start}-{end}"),
            ..Default::default()
        }
    }

    fn window_fixture() -> Vec<SearchResult> {
        [
            ("a", 3, 7),
            ("a", 5, 5),
            ("a", 10, 15),
            ("b", 2, 5),
            ("a", 1, 55),
            ("a", 8, 9),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (path, start, end))| {
            let mut h = make_result(path, start, end, "decl");
            h.rank = Some(i + 1);
            h
        })
        .collect()
    }

    #[test]
    fn a_slot_freed_by_a_nested_hit_can_close_a_small_local_gap() {
        let mut hits = window_fixture();
        reclaim_contained(&mut hits, 3, None, Some(5000), Some(2));
        assert_eq!(
            hits.iter().map(|h| h.lines).collect::<Vec<_>>(),
            [(3, 7), (10, 15), (8, 9), (2, 5), (1, 55)]
        );
        assert_eq!(
            hits.iter().map(|h| h.rank.unwrap()).collect::<Vec<_>>(),
            [1, 2, 3, 4, 5]
        );
    }

    #[test]
    fn a_window_cannot_promote_an_unscored_sentinel() {
        let mut hits = window_fixture();
        hits[2].rank = Some(usize::MAX);
        reclaim_contained(&mut hits, 3, None, Some(5000), Some(2));
        assert_eq!(hits[1].rank, Some(usize::MAX));
        assert_eq!(hits[2].file, "b");
    }

    #[test]
    fn a_partial_overlap_extends_only_its_own_slot() {
        let mut hits = window_fixture();
        hits[4] = make_result("a", 2, 8, "decl");
        hits[4].rank = Some(5);
        hits[5] = make_result("a", 6, 8, "decl");
        hits[5].rank = Some(6);
        reclaim_contained(&mut hits, 3, None, Some(5000), Some(2));
        assert_eq!(
            hits.iter().map(|h| h.lines).collect::<Vec<_>>(),
            [(3, 8), (10, 15), (2, 5), (2, 8)]
        );
        assert_eq!(hits[2].rank, Some(4));
    }

    #[test]
    fn a_window_never_imports_a_huge_outer_or_an_over_budget_hit() {
        let mut hits = window_fixture();
        hits[5].code = "x".repeat(5001);
        reclaim_contained(&mut hits, 3, None, Some(5000), Some(2));
        assert_eq!(hits[2].file, "b");
        assert_eq!(hits[2].rank, Some(4));
        let mut unmerged = window_fixture();
        reclaim_contained(&mut unmerged, 3, None, None, None);
        assert_eq!(unmerged[2].file, "b");
        let mut mixed = window_fixture();
        mixed[2].file = "other".into();
        reclaim_contained(&mut mixed, 3, None, None, Some(2));
        assert_eq!(mixed[2].file, "b");
    }

    #[test]
    fn count_distinct_source_without_pulling_in_an_outer_from_the_tail() {
        let mut hits = vec![
            make_result("a", 2, 6, "decl"),
            make_result("a", 3, 3, "comment"),
            make_result("b", 3, 8, "decl"),
            make_result("a", 1, 80, "class"),
        ];
        hits[1].matched_lines = Some(vec![1]);
        reclaim_contained(&mut hits, 2, Some(2), None, None);
        reclaim_contained(&mut hits, 2, None, Some(2), None);
        assert_eq!(hits.len(), 4);
        reclaim_contained(&mut hits, 2, None, Some(5000), None);
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].lines, (2, 6));
        assert_eq!(hits[0].matched_lines, Some(vec![2]));
        assert_eq!(hits[1].file, "b");
        assert_eq!(hits[2].lines, (1, 80));
    }

    #[test]
    fn test_dedup_removes_contained_block() {
        // Simulates the issue: comment block (1-4) contains function block (2-4)
        let results = vec![
            make_result("example.py", 1, 4, "comment"),
            make_result("example.py", 2, 4, "function_definition"),
        ];

        let deduped = deduplicate_contained_blocks(results);
        assert_eq!(deduped.len(), 1);
        assert_eq!(deduped[0].lines, (1, 4));
        assert_eq!(deduped[0].node_type, "comment");
    }

    #[test]
    fn test_dedup_preserves_non_overlapping() {
        let results = vec![
            make_result("example.py", 1, 4, "function_definition"),
            make_result("example.py", 10, 15, "function_definition"),
        ];

        let deduped = deduplicate_contained_blocks(results);
        assert_eq!(deduped.len(), 2);
    }

    #[test]
    fn test_dedup_different_files_not_deduped() {
        // Same line ranges but different files should not be deduped
        let results = vec![
            make_result("a.py", 1, 4, "comment"),
            make_result("b.py", 1, 4, "comment"),
        ];

        let deduped = deduplicate_contained_blocks(results);
        assert_eq!(deduped.len(), 2);
    }

    #[test]
    fn test_dedup_merges_keywords_from_contained_block() {
        let mut outer = make_result("example.py", 1, 4, "comment");
        outer.matched_keywords = Some(vec!["REQ-001".to_string()]);

        let mut inner = make_result("example.py", 2, 4, "function_definition");
        inner.matched_keywords = Some(vec!["REQ-002".to_string()]);

        let deduped = deduplicate_contained_blocks(vec![outer, inner]);
        assert_eq!(deduped.len(), 1);
        let kw = deduped[0].matched_keywords.as_ref().unwrap();
        assert!(kw.contains(&"REQ-001".to_string()));
        assert!(kw.contains(&"REQ-002".to_string()));
    }

    #[test]
    fn test_dedup_keeps_larger_block_when_inner_comes_first() {
        // Inner block sorted first but outer should win
        let results = vec![
            make_result("example.ts", 2, 3, "arrow_function"),
            make_result("example.ts", 1, 3, "comment"),
        ];

        let deduped = deduplicate_contained_blocks(results);
        assert_eq!(deduped.len(), 1);
        assert_eq!(deduped[0].lines, (1, 3));
    }

    #[test]
    fn dedup_preserves_the_best_rank_offsets_and_independent_context() {
        let mut inner = make_result("z.rs", 4, 5, "function_item");
        inner.rank = Some(1);
        inner.matched_lines = Some(vec![0, 1]);
        let mut other = make_result("a.rs", 1, 2, "function_item");
        other.rank = Some(2);
        let mut outer = make_result("z.rs", 2, 7, "comment");
        outer.rank = Some(3);
        outer.matched_lines = Some(vec![0, 2]);
        let mut context = make_result("z.rs", 4, 4, "let_declaration");
        context.context_role = Some(probe_code::models::ContextRole::Support);
        let results = deduplicate_contained_blocks(vec![inner, other, outer, context]);
        assert_eq!(results.len(), 3);
        assert_eq!(results[0].rank, Some(1));
        assert_eq!(results[0].lines, (2, 7));
        assert_eq!(results[0].matched_lines, Some(vec![0, 2, 3]));
        assert_eq!(results[1].file, "a.rs");
        assert_eq!(results[2].lines, (4, 4));
    }

    #[test]
    fn test_dedup_single_result_passthrough() {
        let results = vec![make_result("a.py", 1, 10, "function_definition")];
        let deduped = deduplicate_contained_blocks(results);
        assert_eq!(deduped.len(), 1);
    }

    #[test]
    fn test_dedup_empty_passthrough() {
        let results: Vec<SearchResult> = vec![];
        let deduped = deduplicate_contained_blocks(results);
        assert!(deduped.is_empty());
    }

    #[test]
    fn test_dedup_partially_overlapping_not_deduped() {
        // Blocks that overlap but neither fully contains the other
        let results = vec![
            make_result("example.py", 1, 5, "function_definition"),
            make_result("example.py", 3, 8, "function_definition"),
        ];

        let deduped = deduplicate_contained_blocks(results);
        assert_eq!(deduped.len(), 2);
    }

    #[test]
    fn test_dedup_exact_same_range() {
        // Two blocks with identical ranges — one should be removed
        let results = vec![
            make_result("example.py", 1, 4, "comment"),
            make_result("example.py", 1, 4, "function_definition"),
        ];

        let deduped = deduplicate_contained_blocks(results);
        assert_eq!(deduped.len(), 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use probe_code::models::ContextRole;

    fn block(file: &str, line: usize, rank: usize) -> SearchResult {
        SearchResult {
            file: file.to_owned(),
            lines: (line, line),
            rank: Some(rank),
            bm25_rank: Some(rank),
            code: format!("line {line}"),
            node_type: format!("node {rank}"),
            ..Default::default()
        }
    }

    #[test]
    fn separate_short_functions_only_for_independent_evidence() {
        let mut large = block("x.rs", 1, 2);
        large.lines = (1, 80);
        large.node_type = "function_item".into();
        large.matched_keywords = Some(vec!["write".into()]);
        let mut small = block("x.rs", 82, 1);
        small.node_type = "function_item".into();
        small.matched_keywords = Some(vec!["read".into(), "write".into()]);
        assert!(separate_evidence(&large, &small));
        assert!(separate_evidence(&small, &large));
        assert!(should_merge_blocks(&large, &small, 5));
        let expression = block("x.rs", 83, 3);
        let merged = merge_with_policy(
            vec![large.clone(), small.clone(), expression],
            None,
            true,
            None,
        );
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].lines, (82, 83));
        small.lines = (75, 82);
        assert!(!separate_evidence(&small, &large));
        small.lines = (82, 82);
        small.matched_keywords = large.matched_keywords.clone();
        assert!(!separate_evidence(&small, &large));
    }

    #[test]
    fn merging_tracks_only_final_ranges_that_span_a_gap() {
        let mut disjoint = DisjointBlocks::default();
        let blocks = vec![
            block("a.rs", 11, 1),
            block("a.rs", 10, 2),
            block("a.rs", 4, 3),
            block("b.rs", 11, 4),
            block("b.rs", 10, 5),
        ];
        let merged = merge_with_policy(blocks, Some(5), false, Some(&mut disjoint));
        assert_eq!(merged.len(), 2);
        assert_eq!(disjoint.len(), 1);
        assert_eq!(disjoint["a.rs"], [(4, 11)].into_iter().collect());
    }

    #[test]
    fn merging_preserves_best_rank_across_files_and_source_lines() {
        let blocks = vec![
            block("z.rs", 4, 1),
            block("a.rs", 9, 2),
            block("z.rs", 1, 3),
            block("z.rs", 3, 4),
            block("z.rs", 5, 5),
        ];
        let merged = merge_ranked_blocks(blocks, Some(0));
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].lines, (3, 5));
        assert_eq!(merged[0].node_type, "node 1");
        assert_eq!(merged[0].rank, Some(1));
        assert_eq!(merged[0].bm25_rank, Some(1));
        assert_eq!(merged[1].file, "a.rs");
        assert_eq!(merged[2].lines, (1, 1));
    }

    #[test]
    fn merging_keeps_context_roles_separate() {
        let mut primary = block("z.rs", 2, 1);
        primary.context_role = Some(ContextRole::Primary);
        let mut support = block("z.rs", 1, 2);
        support.context_role = Some(ContextRole::Support);
        let merged = merge_ranked_blocks(vec![support, primary], None);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].context_role, Some(ContextRole::Primary));
        assert_eq!(merged[1].context_role, Some(ContextRole::Support));
    }
}

#[cfg(test)]
mod merge_bounds_tests {
    use super::*;

    fn at(line: usize, kind: &str, rank: usize) -> SearchResult {
        SearchResult {
            file: "__probe_merge_bounds_missing.rs".into(),
            lines: (line, line),
            node_type: kind.into(),
            code: format!("line {line}"),
            rank: Some(rank),
            ..Default::default()
        }
    }

    #[test]
    fn comment_gap_limit_is_inclusive_in_both_orders() {
        for (first, second) in [("function_item", "comment"), ("comment", "method")] {
            for (start, count) in [(6, 1), (7, 2)] {
                let blocks = vec![at(1, first, 1), at(start, second, 2)];
                assert_eq!(merge_ranked_blocks(blocks, Some(2)).len(), count);
            }
        }
    }

    #[test]
    fn winning_rank_can_extend_the_reachable_gap_twice() {
        // The initially adjacent comment wins, so line 7 becomes reachable.
        // Its function then wins, so the comment on line 12 can also join.
        let blocks = vec![
            at(1, "expression", 4),
            at(2, "comment", 3),
            at(7, "method", 2),
            at(12, "comment", 1),
        ];
        let merged = merge_ranked_blocks(blocks, Some(2));
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].lines, (1, 12));
        assert_eq!(merged[0].rank, Some(1));
    }

    #[test]
    fn later_comment_bridge_reopens_an_earlier_skipped_expression() {
        // Line 5 exceeds the ordinary gap. Joining line 6 through the
        // comment rule puts line 5 inside the new range on the next pass.
        let blocks = vec![
            at(1, "function_item", 3),
            at(5, "expression", 1),
            at(6, "comment", 2),
        ];
        let merged = merge_ranked_blocks(blocks, Some(2));
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].lines, (1, 6));
        assert_eq!(merged[0].node_type, "expression");
    }

    #[test]
    fn adjacency_survives_large_coordinates_and_thresholds() {
        let end = usize::MAX - 1;
        for threshold in [0, 5, usize::MAX] {
            let blocks = vec![at(end - 1, "expression", 1), at(end, "expression", 2)];
            let merged = merge_ranked_blocks(blocks, Some(threshold));
            assert_eq!(merged.len(), 1);
            assert_eq!(merged[0].lines, (end - 1, end));
        }
    }
}
