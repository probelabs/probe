//! An inventory is a stable prefix of paths. It has no source blocks to
//! rank, charge or acknowledge in a session.
use super::{context_graph::tokenizer, search_runner::SearchPage, SearchOptions};
use crate::models::{LimitedSearchResults, SearchLimits, SearchResult};
use anyhow::Result;

pub(super) fn limit(
    mut paths: Vec<String>,
    options: &SearchOptions<'_>,
) -> Result<LimitedSearchResults> {
    paths.sort_unstable();
    paths.dedup();
    let cap = options.max_results.unwrap_or(paths.len()).min(paths.len());
    let mut shown = 0;
    let mut bytes = 0;
    let mut tokens = 0;
    let bpe = options.max_tokens.map(|_| tokenizer()).transpose()?;
    for path in &paths[..cap] {
        let next_bytes = bytes + path.len();
        if options.max_bytes.is_some_and(|limit| next_bytes > limit) {
            break;
        }
        let next_tokens = tokens + bpe.map_or(0, |bpe| bpe.count(path));
        if options.max_tokens.is_some_and(|limit| next_tokens > limit) {
            break;
        }
        shown += 1;
        bytes = next_bytes;
        tokens = next_tokens;
    }
    let mut entries = paths.into_iter().map(|file| SearchResult {
        file,
        lines: (1, 1),
        node_type: "file".into(),
        ..Default::default()
    });
    let limited = options.max_results.is_some() || options.max_bytes.is_some() || bpe.is_some();
    Ok(LimitedSearchResults {
        results: entries.by_ref().take(shown).collect(),
        skipped_files: entries.collect(),
        // The structured totals describe source. Paths are metadata.
        limits_applied: limited.then_some(SearchLimits {
            max_results: options.max_results,
            max_bytes: options.max_bytes,
            max_tokens: options.max_tokens,
            total_bytes: 0,
            total_tokens: 0,
        }),
        cached_blocks_skipped: None,
        files_skipped_early_termination: None,
    })
}

impl SearchPage<'_> {
    /// Print one line per path without opening files or treating the
    /// unshown paths as a source continuation.
    pub fn print_file_list(&self, heading: &str) -> Result<()> {
        let paths = &self.results.results;
        let total = paths.len() + self.results.skipped_files.len();
        let mut header = heading.to_owned();
        if let Some(session) = self.options.session {
            header.push_str(&format!("Session ID: {session}\n"));
        }
        // Limits can be combined. Identify the first constraint that
        // excluded a real path rather than just listing configured flags.
        let byte_stop = self.options.max_bytes.is_some_and(|limit| {
            self.results.skipped_files.first().is_some_and(|next| {
                paths.iter().map(|p| p.file.len()).sum::<usize>() + next.file.len() > limit
            })
        });
        let label = |count| if count == 1 { "file" } else { "files" };
        let summary = |n: usize| {
            let mut text = format!("Found {total} matching {}.\n", label(total));
            if n < total {
                let flag = if self.options.max_results == Some(n) {
                    "--max-results"
                } else if n == paths.len() && byte_stop {
                    "--max-bytes"
                } else {
                    "--max-tokens"
                };
                text.push_str(&format!(
                    "{} {} omitted. Increase {flag} or narrow the search path. File lists do not page.\n",
                    total - n, label(total - n)
                ));
            }
            if let Some(unchecked) = self.results.files_skipped_early_termination {
                text.push_str(&format!(
                    "{unchecked} {} unchecked. Narrow the search path.\n",
                    label(unchecked)
                ));
            }
            text
        };
        let mut n = paths.len();
        if let Some(limit) = self.options.max_tokens.filter(|&max| max >= 1024) {
            let bpe = tokenizer()?;
            let mut cost = bpe.count(&header);
            let first = paths
                .first()
                .map_or(0, |hit| bpe.count(&format!("File: {}\n", hit.file)));
            if cost + first + bpe.count(&summary(0)) > limit {
                // Prefer the first useful path and session over an echo of
                // a long query or a list of input directories.
                header.drain(..heading.len());
                cost = bpe.count(&header);
                anyhow::ensure!(
                    cost + bpe.count(&summary(0)) <= limit,
                    "Use a shorter session ID or increase --max-tokens."
                );
            }
            // File lines start with a letter after a newline, a cl100k
            // boundary. Only the last admitted lines need rechecking.
            let mut costs = Vec::new();
            for hit in paths {
                let line = bpe.count(&format!("File: {}\n", hit.file));
                if cost + line > limit {
                    break;
                }
                cost += line;
                costs.push(line);
            }
            while cost + bpe.count(&summary(costs.len())) > limit {
                let Some(last) = costs.pop() else { break };
                cost -= last;
            }
            n = costs.len();
        }
        print!("{header}");
        for hit in &paths[..n] {
            println!("File: {}", hit.file);
        }
        print!("{}", summary(n));
        Ok(())
    }
}
