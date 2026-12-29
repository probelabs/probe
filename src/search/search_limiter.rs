use probe_code::models::{LimitedSearchResults, SearchLimits, SearchResult};
use probe_code::search::search_tokens::count_block_tokens;

/// Keep the highest-ranked prefix that fits every budget. A block that does
/// not fit ends the page, so later results cannot displace a better match.
pub fn apply_limits(
    mut results: Vec<SearchResult>,
    max_results: Option<usize>,
    max_bytes: Option<usize>,
    max_tokens: Option<usize>,
) -> LimitedSearchResults {
    if max_results.is_none() && max_bytes.is_none() && max_tokens.is_none() {
        return LimitedSearchResults {
            results,
            skipped_files: Vec::new(),
            limits_applied: None,
            cached_blocks_skipped: None,
            files_skipped_early_termination: None,
        };
    }

    // Only sort the candidates that could be on this page, unranked last.
    let candidates = max_results.unwrap_or(1000).min(results.len());
    let rank = |r: &SearchResult| (r.rank.is_none(), r.rank);
    if candidates > 0 && candidates < results.len() {
        results.select_nth_unstable_by_key(candidates - 1, rank);
    }
    results[..candidates].sort_by_key(rank);

    let mut accepted = 0;
    let mut total_bytes = 0;
    let mut total_tokens = 0;
    for result in &results[..candidates] {
        let bytes = result.code.len();
        if max_bytes.is_some_and(|limit| bytes > limit - total_bytes) {
            break;
        }

        // Bytes are not a reliable token estimate for dense code or Unicode.
        // Count once before admission, and skip tokenization without a budget.
        if let Some(limit) = max_tokens {
            let tokens = count_block_tokens(&result.code);
            if tokens > limit - total_tokens {
                break;
            }
            total_tokens += tokens;
        }
        total_bytes += bytes;
        accepted += 1;
    }

    let skipped_files = results
        .drain(accepted..)
        .filter(|r| {
            r.rank.is_some()
                && (r.tfidf_score.unwrap_or(0.0) > 0.0 || r.bm25_score.unwrap_or(0.0) > 0.0)
        })
        .collect();

    LimitedSearchResults {
        results,
        skipped_files,
        limits_applied: Some(SearchLimits {
            max_results,
            max_bytes,
            max_tokens,
            total_bytes,
            total_tokens,
        }),
        cached_blocks_skipped: None,
        files_skipped_early_termination: None,
    }
}
