//! Choose a first sweep across files before revisiting the same caller file.
//! A list of deferred line numbers is navigation, never a session receipt.
pub(in crate::search) mod preview;
use super::*;

use std::fmt::Write;

fn display<'a>(cwd: Option<&Path>, path: &'a str) -> &'a str {
    cwd.and_then(|d| Path::new(path).strip_prefix(d).ok())
        .and_then(Path::to_str)
        .unwrap_or(path)
}

// Price both file headers and line numbers. Otherwise many small files
// can exhaust the reader's allowance before it reaches the next-page hint.
pub(in crate::search) fn fit(
    hits: &mut Vec<SearchResult>,
    limit: usize,
    original: &HashMap<PathBuf, usize>,
    deferred: &mut HashMap<String, String>,
) -> Option<String> {
    deferred.clear();
    if hits.len() < 2 {
        return None;
    }
    let cwd = std::env::current_dir().ok();
    let cwd = cwd.as_deref();
    let budget = limit.saturating_sub(192);
    // Small answers fit even at one token per byte. Only consult the
    // graph outline encoder when the whole reply could overflow.
    if hits
        .iter()
        .map(|h| h.file.len() + h.code.len() + 48)
        .sum::<usize>()
        <= budget
    {
        return None;
    }
    let encoder = crate::search::context_graph::tokenizer().ok()?;
    let count_tokens = |s: &str| encoder.count(s);
    // The scoped scan still knows how many rows belonged to each file
    // before the session cache removed previously delivered calls.
    let mut counts = HashMap::<&str, usize>::new();
    for hit in hits.iter() {
        *counts.entry(&hit.file).or_default() += 1;
    }
    // A previously delivered file may no longer have any remaining
    // calls, or its first remaining call can fall beyond this page.
    let first = original.len() == counts.len()
        && counts
            .iter()
            .all(|(file, total)| original.get(Path::new(file)) == Some(total));
    let mut rounds = counts
        .iter()
        .map(|(&file, &total)| {
            let already = original
                .get(Path::new(file))
                .copied()
                .unwrap_or(total)
                .saturating_sub(total);
            (file, already)
        })
        .collect::<HashMap<_, _>>();
    let mut order = Vec::with_capacity(hits.len());
    for (i, h) in hits.iter().enumerate() {
        let round = rounds.get_mut(h.file.as_str())?;
        order.push((*round, i));
        *round += 1;
    }
    order.sort_unstable();
    let mut headers = HashSet::new();
    // The limiter prices whole blocks, and the renderer reserves individual
    // source rows. Neither uses the display encoder above. A dropped excerpt
    // would otherwise be missing from both the source and the line index.
    use crate::search::search_tokens::{count_block_tokens, count_tokens as row_tokens};
    let mut blocks = 0usize;
    let mut rows = 0usize;
    let mut cost = vec![0usize];
    for (offset, &(_, i)) in order.iter().enumerate() {
        if cost[offset] > budget {
            break;
        }
        let h = &hits[i];
        let mut value = String::new();
        if headers.insert(h.file.as_str()) {
            let _ = write!(value, "---\nFile: {}\n\n", display(cwd, &h.file));
        }
        for (k, row) in h.code.lines().enumerate() {
            rows = rows.saturating_add(row_tokens(row));
            let _ = writeln!(value, "{} {}", h.lines.0 + k, row);
        }
        blocks = blocks.saturating_add(count_block_tokens(&h.code));
        if rows > limit || blocks > limit {
            break;
        }
        cost.push(cost[offset].saturating_add(count_tokens(&value)));
    }
    let mut keep = cost.partition_point(|n| *n <= budget).saturating_sub(1);
    // This is only a layout preference. If no first excerpt fits,
    // limit_ranked below the call site can still skip an oversized hit
    // or report that no source fits. Leave order and ranks intact.
    if keep == 0 || keep == hits.len() {
        return None;
    }
    let files = counts.len();
    if first && files <= keep {
        let ranked: Vec<_> = order.iter().map(|&(_, i)| &hits[i]).collect();
        if let Some((cut, lines)) = locations(&ranked, files, &cost[..=keep], budget, count_tokens)
        {
            *deferred = lines;
            keep = cut;
        }
    }
    let summary = format!(
        "{} call lines across {} {} in this scan. At least {} more excerpts available.",
        hits.len(),
        files,
        if files == 1 { "file" } else { "files" },
        hits.len() - keep
    );
    let selected = order
        .into_iter()
        .take(keep)
        .enumerate()
        .map(|(r, (_, i))| {
            let mut hit = std::mem::take(&mut hits[i]);
            hit.rank = Some(r + 1);
            hit
        })
        .collect();
    *hits = selected;
    if first && deferred.is_empty() {
        Some(format!(
            "{summary} For locations only, repeat with --dry-run (SDK dryRun=true)."
        ))
    } else {
        Some(summary)
    }
}

// Each file already has a header and at least one excerpt. Walk the
// remaining calls backwards in file order, pricing only the endpoints of
// consecutive runs. The first affordable cut keeps the most source.
fn locations(
    ranked: &[&SearchResult],
    files: usize,
    cost: &[usize],
    budget: usize,
    count_tokens: impl Fn(&str) -> usize,
) -> Option<(usize, HashMap<String, String>)> {
    let keep = cost.len() - 1;
    let mut index = HashMap::<&str, Vec<(usize, usize)>>::new();
    let mut total = 0usize;
    let header = count_tokens("More calls: 1\n") - 1;
    // cl100k splits decimal numbers into groups of up to three digits.
    let digits = |n: usize| n.max(1).ilog10() as usize / 3 + 1;
    // With many file headers even an inexpensive address list can
    // displace most of the source. Protect both tokens and examples.
    let floor = files.max(keep - keep / 3);
    for cut in (floor..ranked.len()).rev() {
        let h = ranked[cut];
        let n = h.lines.0;
        let runs = index.entry(&h.file).or_default();
        match runs.last_mut() {
            Some((start, end)) if n.checked_add(1) == Some(*start) => {
                // Only the first extension adds a dash and a second
                // number. Longer runs just replace the lower endpoint.
                if *start == *end {
                    total += 1 + digits(n);
                } else {
                    total = total - digits(*start) + digits(n);
                }
                *start = n;
            }
            _ => {
                total += if runs.is_empty() { header } else { 1 };
                total += digits(n);
                runs.push((n, n));
            }
        }
        // Reserve at least two thirds of the page for real excerpts.
        // A run can get cheaper when its first line crosses 1000,
        // so use the complete estimate at each eligible cut.
        if cut <= keep && total <= budget / 3 && cost[cut] + total <= budget {
            let mut deferred = HashMap::new();
            for (path, runs) in index {
                let mut row = String::from("More calls: ");
                for (i, (start, end)) in runs.into_iter().rev().enumerate() {
                    if i != 0 {
                        row.push(',');
                    }
                    let _ = write!(row, "{start}");
                    if end == start.saturating_add(1) {
                        let _ = write!(row, ",{end}");
                    } else if start != end {
                        let _ = write!(row, "-{end}");
                    }
                }
                deferred.insert(path.to_owned(), row);
            }

            let actual: usize = deferred
                .values()
                .map(|row| count_tokens(&format!("{row}\n")))
                .sum();
            return (actual <= budget / 3 && cost[cut] + actual <= budget)
                .then_some((cut, deferred));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_sparse_index_cannot_displace_most_of_the_source() {
        let hits: Vec<_> = (1..=100)
            .map(|i| SearchResult {
                file: "shop.rs".into(),
                lines: (i * 3, i * 3),
                ..Default::default()
            })
            .collect();
        let cost: Vec<_> = (0..=30).map(|i| i * 10).collect();
        let encoder = crate::search::context_graph::tokenizer().unwrap();
        assert!(
            locations(&hits.iter().collect::<Vec<_>>(), 1, &cost, 300, |s| encoder
                .encode_ordinary(s)
                .len())
            .is_none()
        );
    }

    #[test]
    fn wide_pages_show_distinct_files_and_defer_only_unprinted_coordinates() {
        let mut hits = Vec::new();
        for file in ["a.rs", "b.rs", "c.rs", "d.rs"] {
            for n in 1..=100 {
                hits.push(SearchResult {
                    file: file.to_owned(),
                    lines: (n, n),
                    code: format!("let name=load(configuration, env, {n});"),
                    ..Default::default()
                });
            }
        }
        let mut exhausted = hits.clone();
        let mut next = hits.clone();
        let mut original: HashMap<PathBuf, usize> = ["a.rs", "b.rs", "c.rs", "d.rs"]
            .into_iter()
            .map(|p| (PathBuf::from(p), 100))
            .collect();
        let mut deferred = HashMap::new();
        fit(&mut hits, 3000, &original, &mut deferred).unwrap();
        assert!(hits.len() < 400);
        assert!(!deferred.is_empty());
        let mut seen = HashSet::new();
        for h in &hits {
            assert!(seen.insert((h.file.as_str(), h.lines.0)));
        }
        for file in ["a.rs", "b.rs", "c.rs", "d.rs"] {
            assert!(seen.contains(&(file, 1)));
        }
        for (path, line) in &deferred {
            let file = path.as_str();
            let ids = line.strip_prefix("More calls: ").unwrap();
            for id in ids.split(",") {
                let (start, end) = id.split_once('-').unwrap_or((id, id));
                for n in start.parse::<usize>().unwrap()..=end.parse::<usize>().unwrap() {
                    assert!(seen.insert((file, n)));
                }
            }
        }
        assert_eq!(seen.len(), 400);
        original.insert("prior.rs".into(), 2);
        fit(&mut exhausted, 3000, &original, &mut deferred).unwrap();
        assert!(deferred.is_empty());
        original.remove(Path::new("prior.rs"));
        original.insert("a.rs".into(), 101);
        fit(&mut next, 3000, &original, &mut deferred).unwrap();
        assert!(deferred.is_empty());
        assert!(next.len() > hits.len());
        assert_eq!(next[0].file, "b.rs");
        let prior = next
            .iter()
            .map(|r| (r.file.clone(), r.lines, r.rank))
            .collect::<Vec<_>>();
        assert!(fit(&mut next, 1, &original, &mut deferred).is_none());
        assert_eq!(
            prior,
            next.iter()
                .map(|r| (r.file.clone(), r.lines, r.rank))
                .collect::<Vec<_>>()
        );
    }
}
