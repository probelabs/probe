//! Lexical fallback for explicit identifiers when no structural result
//! survived. Splitting and stemming can leave only a common verb per name.
use super::super::definitions::words;
use super::SearchResult;
use crate::language::{factory::get_language_impl, get_or_parse_tree_pooled, is_test_file};
use std::{collections::BTreeMap, io::Read, path::Path};

fn compound(name: &str) -> bool {
    let mut count = 0;
    words(name, |_| count += 1);
    count >= 2
}

fn spelling(name: &str) -> impl Iterator<Item = char> + '_ {
    name.chars()
        .filter(|c| *c != '_')
        .flat_map(char::to_lowercase)
}

// Text in a comment or string can contain both names. Verify the actual
// matched lines before suppressing any other results, using the pooled AST.
fn confirmed(
    anchors: BTreeMap<&str, BTreeMap<usize, &str>>,
    names: [&str; 2],
    allow_tests: bool,
) -> Option<()> {
    const MAX_FILE: u64 = 512 * 1024;
    let mut found = [false; 2];
    let mut remaining = 100_000usize;
    for (file, lines) in anchors.into_iter().take(12) {
        let path = Path::new(file);
        if !allow_tests && is_test_file(path) {
            continue;
        }
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_file() || meta.len() > MAX_FILE {
            continue;
        }
        let ext = path.extension()?.to_str()?;
        let lang = get_language_impl(ext)?;
        let mut source = String::new();
        std::fs::File::open(path)
            .ok()?
            .take(MAX_FILE + 1)
            .read_to_string(&mut source)
            .ok()?;
        if source.len() as u64 > MAX_FILE {
            return None;
        }
        let tree = get_or_parse_tree_pooled(file, &source, ext).ok()?;
        let root = tree.root_node();
        if root.has_error() {
            continue;
        }
        // Verify each source line only once, even on a dense line containing
        // many identifiers. Changed files cannot authorize pruning.
        let rows: Vec<_> = source.lines().collect();
        for (&line, expected) in &lines {
            if expected.trim() != rows.get(line.checked_sub(1)?)?.trim() {
                return None;
            }
        }
        let mut stack = vec![root];
        let mut cursor = tree.walk();
        while let Some(node) = stack.pop() {
            remaining = remaining.checked_sub(1)?;
            let kind = node.kind();
            if kind.contains("comment")
                || kind.contains("string")
                || (!allow_tests && lang.is_test_node(&node, source.as_bytes()))
            {
                continue;
            }
            if kind.ends_with("identifier") || kind == "name" {
                let row = node.start_position().row;
                if !lines.contains_key(&(row + 1)) {
                    continue;
                }
                let token = node.utf8_text(source.as_bytes()).ok()?;
                for (i, name) in names.iter().enumerate() {
                    found[i] |= token.eq_ignore_ascii_case(name);
                }
                if found == [true, true] {
                    return Some(());
                }
            } else {
                stack.extend(node.named_children(&mut cursor));
            }
        }
    }
    None
}

pub(super) fn focus(results: &mut Vec<SearchResult>, query: &str, allow_tests: bool) {
    // Only the bare-pair classifier calls this. Keep open-ended contextual
    // words and alternative spellings of a single concept exploratory.
    let mut names = query.split_whitespace();
    let (Some(a), Some(b)) = (names.next(), names.next()) else {
        return;
    };
    if a.len() > 256 || b.len() > 256 || !compound(a) || !compound(b) || spelling(a).eq(spelling(b))
    {
        return;
    }
    // Inspect existing offsets only. Abstain on large or ungrounded pools
    // rather than deciding from a prefix and dropping later matches.
    let mut budget = 4 * 1024 * 1024usize;
    let mut remaining_offsets = 16_384usize;
    if results.len() > remaining_offsets {
        return;
    }
    let mut anchors = BTreeMap::<&str, BTreeMap<usize, &str>>::new();
    let mut changed = false;
    let mut selected = Vec::with_capacity(results.len());
    let mut found = [false; 2];
    for hit in results.iter() {
        let Some(offsets) = hit.matched_lines.as_ref() else {
            return;
        };
        if offsets.is_empty() || offsets.len() > remaining_offsets || hit.code.len() > budget {
            return;
        }
        remaining_offsets -= offsets.len();
        budget -= hit.code.len();
        let mut keep = Vec::new();
        for (i, line) in hit.code.lines().enumerate() {
            if offsets.binary_search(&i).is_err() {
                continue;
            }
            let mut direct = false;
            for token in line
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .filter(|s| !s.is_empty())
            {
                for (index, name) in [a, b].iter().enumerate() {
                    if token.eq_ignore_ascii_case(name) {
                        found[index] = true;
                        anchors
                            .entry(&hit.file)
                            .or_default()
                            .insert(hit.lines.0 + i, line);
                    }
                    direct |= spelling(token).eq(spelling(name));
                }
            }
            if direct {
                keep.push(i);
            }
        }
        changed |= keep.len() < offsets.len();
        selected.push(keep);
    }
    // Activate only when both literal spellings are present. A call in a
    // different file or a camel/snake variant remains a useful anchor.
    if changed && found == [true, true] && confirmed(anchors, [a, b], allow_tests).is_some() {
        let mut selected = selected.into_iter();
        results.retain_mut(|hit| {
            let offsets = selected.next().unwrap();
            if offsets.is_empty() {
                return false;
            }
            hit.matched_lines = Some(offsets);
            true
        });
    }
}

// Keep the declaration and all matches in files that use the identifier.
// Partial matches there can explain the rest of the computation, even
// across function boundaries. Preserve offsets for compaction and paging.
pub(super) fn single(
    results: &mut [SearchResult],
    query: &str,
    binding: &super::super::definitions::ValueBinding,
) -> Option<std::collections::HashSet<String>> {
    let mut budget = 4 * 1024 * 1024usize;
    if results.len() > 16_384 {
        return None;
    }
    let mut keep = std::collections::HashSet::new();
    let normalized: Vec<_> = spelling(query).collect();
    let mut declaration = None;
    let mut priorities = Vec::with_capacity(results.len());
    for (index, hit) in results.iter().enumerate() {
        if hit.code.len() > budget {
            return None;
        }
        budget -= hit.code.len();
        if Path::new(&hit.file) == binding.file
            && hit.lines.0 <= binding.line
            && binding.line <= hit.lines.1
            && hit
                .code
                .lines()
                .nth(binding.line - hit.lines.0)
                .is_some_and(|s| s.trim() == binding.source)
        {
            declaration.get_or_insert(index);
        }
        // Preserve lexical rank inside each tier. A fragment that will
        // be removed after limiting must never displace a direct use.
        let mut priority = 3;
        for token in hit
            .code
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|s| !s.is_empty())
        {
            if token == query || binding.dependencies.contains(token) {
                priority = 1;
                break;
            }
            if priority == 3 && spelling(token).eq(normalized.iter().copied()) {
                priority = 2;
            }
        }
        if priority < 3 {
            keep.insert(hit.file.clone());
        }
        priorities.push(priority);
    }
    // Do not suppress other files if the binding was skipped or changed.
    let index = declaration?;
    if !keep.contains(&results[index].file) {
        return None;
    }
    priorities[index] = 0;
    apply_priorities(results, priorities);
    Some(keep)
}

fn apply_priorities(results: &mut [SearchResult], priorities: Vec<usize>) {
    for (hit, priority) in results.iter_mut().zip(priorities) {
        hit.rank = Some(priority);
    }
    results.sort_by_key(|hit| hit.rank);
    for (i, hit) in results.iter_mut().enumerate() {
        hit.rank = Some(i + 1);
    }
}

// Rank intact names ahead of blocks matching only a stem. This is a
// lexical signal, never proof of a declaration. Keep spelling variants
// and longer names in the same tier so a quoted API string cannot jump
// ahead of a higher-ranked implementation. Never filter matches here.
pub(super) fn prioritize(
    results: &mut [SearchResult],
    query: &str,
    options: &super::super::SearchOptions<'_>,
    documentation: impl Fn(&Path) -> bool,
) {
    // This pass only reads in-memory blocks. Bound its work even for
    // queries whose entire lexical pool is much larger than the page.
    if !(2..=16_384).contains(&results.len())
        || results.iter().map(|r| r.code.len()).sum::<usize>() > 16 * 1024 * 1024
    {
        return;
    }
    let normalized: String = spelling(query).collect();
    let min_len = normalized.chars().count();
    let mut candidate = String::new();
    let mut exact = false;
    let mut priorities = Vec::with_capacity(results.len());
    for hit in results.iter() {
        // The file can own the name even when its methods use only pieces
        // of it. The implicit file pager also keeps the leading lexical hit.
        let mut related = (priorities.is_empty() && options.max_results.is_none())
            || (!options.exclude_filenames
                && Path::new(&hit.file)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| super::super::definitions::lexical::mentions(s, query)));
        for (i, line) in hit.code.lines().enumerate() {
            if hit
                .matched_lines
                .as_ref()
                .is_some_and(|offsets| offsets.binary_search(&i).is_err())
            {
                continue;
            }
            for token in line.split(|c: char| !c.is_alphanumeric() && c != '_') {
                if token == query {
                    exact = true;
                    related = true;
                    break;
                }
                if !related && token.len() >= min_len {
                    candidate.clear();
                    candidate.extend(spelling(token));
                    related = candidate.contains(&normalized);
                }
            }
            if related && exact {
                break;
            }
        }
        // A long document can consume the page before a higher value
        // use in source. Keep docs before fragments and retain the lead.
        priorities.push(if !related {
            2
        } else {
            usize::from(!priorities.is_empty() && documentation(Path::new(&hit.file)))
        });
    }
    if exact && !priorities.is_sorted() {
        apply_priorities(results, priorities);
    }
}
