//! Keep files that mention an entire alternative together on a bounded
//! outline. The existing page boundary defers weaker files before
//! they enter the session, so a continuation can still read their hits.
use super::SearchResult;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

fn normalize(text: &str) -> String {
    let mut s = text.to_lowercase();
    s.retain(|c| c != '_');
    s
}

// An identifier occurring before '(' on both sides is only a hint. It can
// protect a file from deferral but cannot establish a call graph or add hits.
fn calls(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices('(').filter_map(|(index, _)| {
        let prefix = &text[..index];
        prefix
            .trim_end()
            .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
            .next()
            .filter(|s| s.len() >= 6)
    })
}

pub(super) fn prioritize(
    groups: &mut [(&str, Vec<&SearchResult>)],
    names: &[String],
    files: &HashMap<PathBuf, Arc<String>>,
    previous: &crate::search::cache::Printed,
) -> usize {
    let names: Vec<_> = names.iter().map(|n| normalize(n)).collect();
    let mut direct = HashSet::new();
    let mut anchors = HashSet::new();
    // Work only with the existing file cache. For very large inputs
    // leave the original ranking and paging intact.
    let mut remaining = 16 * 1024 * 1024usize;
    for (path, hits) in groups.iter() {
        let Some(body) = files.get(Path::new(path)) else {
            direct.insert(*path);
            continue;
        };
        let Some(left) = hits
            .iter()
            .try_fold(remaining, |n, h| n.checked_sub(h.code.len()))
            .and_then(|n| n.checked_sub(body.len()))
        else {
            return groups.len();
        };
        remaining = left;
        let text = normalize(body);
        if names.iter().any(|name| text.contains(name)) {
            direct.insert(*path);
            anchors.extend(hits.iter().flat_map(|r| calls(&r.code)));
        }
    }
    if anchors.is_empty() || groups.len() == direct.len() {
        return groups.len();
    }
    // A shared call that occurs throughout the project is weak evidence.
    // Reserve one slot for the top related file and another for a
    // file with a unique link, falling back to the next ranked caller.
    let mut owners = HashMap::<&str, Option<&str>>::new();
    let mut related = Vec::new();
    for (path, hits) in groups.iter() {
        if direct.contains(path) {
            continue;
        }
        let mut linked = false;
        for name in hits
            .iter()
            .flat_map(|r| calls(&r.code))
            .filter(|name| anchors.contains(name))
        {
            let owner = owners.entry(name).or_insert(Some(*path));
            if *owner != Some(*path) {
                *owner = None;
            }
            linked = true;
        }
        if linked {
            related.push(*path);
        }
    }
    if let Some((first, tail)) = related.split_first() {
        direct.insert(*first);
        let unique: HashSet<_> = owners.into_values().flatten().collect();
        if let Some(next) = tail
            .iter()
            .find(|p| unique.contains(**p))
            .or_else(|| tail.first())
        {
            direct.insert(*next);
        }
    }
    // A definition and its uses can span pages. Keep the remaining
    // matching blocks in previously visited files ahead of weaker hits.
    for (path, _) in groups.iter() {
        if previous.contains_key(*path) {
            direct.insert(*path);
        }
    }
    direct.insert(groups[0].0);
    // Rank intact names ahead of split-word matches even when the tail
    // is too short for enough_files to pause. Preserve the order of ties.
    groups.sort_by_key(|(path, _)| !direct.contains(path));
    direct.len()
}
