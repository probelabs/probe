//! A qualified caller preview contains invocation lines only. Charge the
//! printed addresses, never the hidden source blocks. Keep the original
//! hit spans so preview sessions acknowledge exactly the locations shown.
use super::{display, SearchResult};
use crate::models::{LimitedSearchResults, SearchLimits};
use crate::search::SearchOptions;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;
use std::path::Path;

pub(in crate::search) struct Preview {
    pub(in crate::search) body: String,
    pub(in crate::search) total: usize,
    pub(in crate::search) tokens: usize,
}

fn render<'a>(hits: impl Iterator<Item = &'a SearchResult>, cwd: Option<&Path>) -> String {
    let mut grouped = BTreeMap::<_, Vec<_>>::new();
    for hit in hits {
        grouped
            .entry(display(cwd, &hit.file))
            .or_default()
            .push(hit.lines.0);
    }
    let mut text = String::new();
    for (path, lines) in grouped {
        text.push_str(path);
        let mut separator = ':';
        let mut numbers = lines.into_iter().peekable();
        while let Some(start) = numbers.next() {
            let mut end = start;
            while numbers
                .peek()
                .is_some_and(|&n| end.checked_add(1) == Some(n))
            {
                end = numbers.next().unwrap();
            }
            let _ = write!(text, "{separator}{start}");
            if end > start {
                let _ = write!(text, "-{end}");
            }
            separator = ',';
        }
        text.push('\n');
    }
    text
}

pub(in crate::search) fn fit(
    mut hits: Vec<SearchResult>,
    options: &SearchOptions<'_>,
    cap: Option<usize>,
) -> anyhow::Result<(Preview, LimitedSearchResults)> {
    // A location is the line where an invocation starts, even when its
    // argument list continues or several calls share that line.
    hits.sort_by(|a, b| a.file.cmp(&b.file).then(a.lines.cmp(&b.lines)));
    hits.dedup_by(|a, b| a.file == b.file && a.lines.0 == b.lines.0);
    let total = hits.len();
    let cwd = std::env::current_dir().ok();
    let encoder = crate::search::context_graph::tokenizer()?;
    let limit = options
        .max_tokens
        .unwrap_or(crate::search::search_output::DEFAULT_OUTLINE_TOKENS);
    // Reserve room for the CLI header, result count and continuation hint.
    // As in source mode, the reported counts cover the rendered payload.
    let allowance = limit.saturating_sub(160.min(limit / 3));
    let mut rounds = HashMap::new();
    let mut order = Vec::with_capacity(total);
    for (index, hit) in hits.iter().enumerate() {
        anyhow::ensure!(
            !hit.file.contains(['\r', '\n']),
            "A caller path contains a line break. Use --format json."
        );
        let next = rounds.entry(hit.file.as_str()).or_insert(0usize);
        order.push((*next, index));
        *next += 1;
    }
    order.sort_unstable();
    let candidate = |slice: &[(usize, usize)]| {
        let body = render(slice.iter().map(|&(_, i)| &hits[i]), cwd.as_deref());
        if options.max_bytes.is_some_and(|m| body.len() > m) {
            return None;
        }
        let tokens = encoder.encode_ordinary(&body).len();
        (tokens <= allowance).then_some(Preview {
            body,
            total,
            tokens,
        })
    };
    // Start at the token allowance to avoid encoding the entire tree
    // for a tiny page. A consecutive run can contain many more calls.
    let max = cap.unwrap_or(total).min(total);
    // A long first path must not block shorter files. In the rare case
    // that the first header cannot fit by itself, try the other headers
    // before declaring the page empty. Keep skipped hits for later pages.
    if max > 0 && allowance > 0 && candidate(&order[..1]).is_none() {
        if let Some(i) = order
            .iter()
            .take_while(|(round, _)| *round == 0)
            .position(|entry| candidate(std::slice::from_ref(entry)).is_some())
        {
            order[..=i].rotate_right(1);
        }
    }
    let mut hi = max.min(allowance.max(1));
    let mut lo = 0;
    let mut preview = Preview {
        body: String::new(),
        total,
        tokens: 0,
    };
    while let Some(page) = candidate(&order[..hi]) {
        lo = hi;
        preview = page;
        if hi == max {
            break;
        }
        hi = max.min(hi.saturating_mul(2));
    }
    // Each extension appends a number or increases a range endpoint.
    // Split only at complete invocation lines, including in a dense file.
    while lo + 1 < hi {
        let mid = lo + (hi - lo) / 2;
        if let Some(page) = candidate(&order[..mid]) {
            lo = mid;
            preview = page;
        } else {
            hi = mid;
        }
    }
    let hits = order
        .into_iter()
        .take(lo)
        .map(|(_, i)| std::mem::take(&mut hits[i]))
        .collect();
    let limits = SearchLimits {
        max_results: options.max_results,
        max_tokens: options.max_tokens,
        max_bytes: options.max_bytes,
        total_bytes: preview.body.len(),
        total_tokens: preview.tokens,
    };
    Ok((
        preview,
        LimitedSearchResults {
            results: hits,
            skipped_files: Vec::new(),
            limits_applied: Some(limits),
            cached_blocks_skipped: None,
            files_skipped_early_termination: None,
        },
    ))
}
