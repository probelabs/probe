//! Project a single, already budgeted graph reply. Neither mode resolves a
//! user-supplied path or adds source the original search would not show.
use super::{source::words, tokenizer, Names};
use anyhow::{ensure, Result};
use std::collections::{BTreeMap, BTreeSet};

const MARKER: &str = "... (token limit)\n";

/// Empty paths list the files. Explicit choices must all be represented
/// on this invocation's page, including any independently appended files.
pub fn file_view(query: &str, page: &str, cap: usize, paths: &[String]) -> Result<String> {
    let requested: BTreeSet<_> = paths.iter().map(String::as_str).collect();
    ensure!(
        paths.len() <= 32 && requested.len() == paths.len(),
        "Choose at most 32 distinct graph paths."
    );
    let pattern = super::graph_pattern(query)?;
    let query = pattern.as_ref();
    let keys: Vec<_> = query.split_whitespace().collect();
    let mut matches = BTreeMap::<&str, Names>::new();
    let mut order = Vec::new();
    let mut filtered = String::new();
    let mut current = None;
    // The graph renderer always numbers source rows. A source string
    // beginning with "File: " cannot change the active section.
    for line in page.split_inclusive('\n') {
        if let Some(path) = line.strip_prefix("File: ") {
            let path = path.trim_end_matches('\n');
            if !matches.contains_key(path) {
                matches.insert(path, Names::new());
                order.push(path);
            }
            current = Some(path);
        }
        if requested.is_empty() {
            if let Some(path) = current {
                if let Some((number, text)) = line
                    .split_once(' ')
                    .filter(|(n, _)| n.as_bytes().first().is_some_and(u8::is_ascii_digit))
                {
                    if number.parse::<usize>().is_ok() {
                        matches
                            .get_mut(path)
                            .unwrap()
                            .extend(words(text).filter(|w| keys.contains(w)).map(str::to_owned));
                    }
                }
            }
        } else if current.is_none_or(|p| requested.contains(p))
            || line.starts_with("Not shown: ")
            || line.starts_with("Build condition incomplete.")
            || line == MARKER
        {
            filtered.push_str(line);
        }
    }
    let fits = |s: &str| -> Result<bool> { Ok(s.len() <= cap || tokenizer()?.count(s) <= cap) };
    if !requested.is_empty() {
        // Report only original argument positions. A path absent from this
        // page can still exist. Never resolve it or return a partial selection.
        let absent: Vec<_> = paths
            .iter()
            .enumerate()
            .filter(|(_, path)| !matches.contains_key(path.as_str()))
            .map(|(i, _)| format!("#{}", i + 1))
            .collect();
        ensure!(
            absent.is_empty(),
            "No excerpts on this graph page for --graph-file positions {} (1-based). Use --graph-files with the same query, root and budget or search those paths directly.",
            absent.join(", ")
        );
        ensure!(
            fits(&filtered)?,
            "Selected graph excerpts exceed the budget. Increase --max-tokens."
        );
        return Ok(filtered);
    }
    if order.is_empty() {
        return Ok(page.to_owned());
    }
    let mut list = if order.iter().any(|p| std::path::Path::new(p).is_absolute()) {
        format!("Pattern: {query}\nGraph files (paths and matching names)\n")
    } else {
        format!("Pattern: {query}\nGraph files (relative paths and matching names)\n")
    };
    let mut starts = Vec::new();
    for path in order {
        let names: Vec<_> = keys
            .iter()
            .filter(|k| matches[path].contains(**k))
            .collect();
        starts.push(list.len());
        list.push_str(&serde_json::json!({"path":path,"names":names}).to_string());
        list.push('\n');
    }
    // A short list can still come from a clipped graph. Reserve room for
    // the same status as a selected read, even if every path would fit.
    if page.lines().next_back() == Some(MARKER.trim_end()) {
        list.push_str(MARKER);
    }
    while !fits(&list)? {
        let Some(start) = starts.pop() else {
            anyhow::bail!("Graph file list header exceeds the budget.");
        };
        list.truncate(start);
        list.push_str(MARKER);
    }
    Ok(list)
}
