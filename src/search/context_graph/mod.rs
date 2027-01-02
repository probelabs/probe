//! Query-local declaration ranking for explicit linked-context requests.
//! Shared names are evidence of a possible connection, not proof of dispatch.
mod arguments;
mod bindings;
mod chains;
mod closures;
mod completion;
mod connections;
#[cfg(test)]
mod connections_tests;
mod constants;
mod delegates;
mod expansion;
mod file_view;
pub use file_view::file_view;
pub(super) mod forward;
pub(super) mod guards;
mod imports;
mod links;
#[cfg(test)]
mod links_tests;
mod members;
mod operators;
mod rank;
mod receivers;
mod repeated;
#[cfg(test)]
mod repeated_tests;
mod rust;
mod sibling;
#[cfg(test)]
mod sibling_tests;
mod source;
mod subscript;
mod values;
mod visible;
use anyhow::{ensure, Context, Result};
use source::{File, Names};
use std::{fmt::Write, path::Path};

pub(super) use super::search_tokens::packed::cl100k as tokenizer;

/// Rank local declarations without using the pagination cache. With prior
/// replies only return additional rows. Never use a receipt as a file selector
/// outside the ordinary filtered discovery set.
pub fn related(
    query: &str,
    path: &Path,
    cap: usize,
    prior: &[String],
    shared_only: bool,
) -> Result<String> {
    let page = related_page(query, path, cap, prior, shared_only)?;
    Ok(page.full())
}

/// Complete alternatives in increasing order of context. A client using
/// a different tokenizer can fall back without dropping a ranked row.
pub struct GraphPage {
    pub source: String,
    pub with_owners: Option<String>,
    pub with_calls: Option<String>,
}

impl GraphPage {
    pub fn full(self) -> String {
        self.with_calls.or(self.with_owners).unwrap_or(self.source)
    }

    fn plain(source: String) -> Self {
        Self {
            source,
            with_owners: None,
            with_calls: None,
        }
    }
}

// In standalone graph search a qualified operand is shorthand for its
// two identifiers. Render the expanded pattern so neither callers nor a
// file menu can mistake a lexical match for a receiver constraint.
fn graph_pattern(query: &str) -> Result<std::borrow::Cow<'_, str>> {
    ensure!(
        !query.contains('-'),
        "Use plain identifiers for graph search. For a hyphenated option, use ordinary search, e.g. probe search batch-size --exact."
    );
    if !query.contains(['.', ':']) {
        return Ok(query.into());
    }
    ensure!(
        query.len() <= 2048
            && !query
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')),
        "Use a single-line graph query up to 2048 bytes."
    );
    let mut operands = std::collections::BTreeSet::new();
    let mut names = Vec::new();
    for term in query.split_whitespace() {
        let (owner, name) = term
            .split_once('.')
            .or_else(|| term.split_once("::"))
            .map_or((None, term), |(owner, name)| (Some(owner), name));
        ensure!(
            operands.len() < 12 && operands.insert((owner, name)),
            "Use two to twelve distinct graph operands."
        );
        for part in owner.into_iter().chain([name]) {
            ensure!(
                part.starts_with(|c: char| c == '_' || c.is_alphabetic())
                    && source::words(part).eq([part])
                    && !matches!(part, "AND" | "OR" | "NOT"),
                "Use identifiers, Type.method or Type::method. Use ordinary search for filters or operators."
            );
            if !names.contains(&part) {
                names.push(part);
            }
        }
    }
    ensure!(
        operands.len() >= 2 && (2..=12).contains(&names.len()),
        "Use at least two operands and 2–12 distinct identifiers after expansion. For one method, use ordinary search."
    );
    Ok(names.join(" ").into())
}

pub fn related_page(
    query: &str,
    path: &Path,
    cap: usize,
    prior: &[String],
    shared_only: bool,
) -> Result<GraphPage> {
    let pattern = if prior.is_empty() {
        graph_pattern(query)?
    } else {
        query.into()
    };
    let query = pattern.as_ref();
    let keys: Names = query.split_whitespace().map(str::to_owned).collect();
    ensure!(
        query.len() <= 2048
            && !query.chars().any(char::is_control)
            && (2..=12).contains(&keys.len())
            && keys.len() == query.split_whitespace().count()
            && keys.iter().all(|k| source::words(k).eq([k.as_str()])),
        "Provide two to twelve distinct plain identifiers. For one name, use probe search NAME."
    );
    ensure!(
        (256..=20_000).contains(&cap),
        "Use --max-tokens between 256 and 20000"
    );

    // Single-file graphs bypass discovery. Check the supplied spelling
    // before canonicalizing, including directory names hidden by links.
    if super::file_list_cache::is_ignored_root(path) {
        return Ok(GraphPage::plain(String::new()));
    }
    let single = crate::path_safety::is_file_no_follow(path);
    ensure!(
        crate::path_safety::is_dir_no_follow(path) || single,
        "Expected a project directory or source file."
    );
    if single {
        ensure!(
            prior.is_empty(),
            "Graph history requires a project directory."
        );
        ensure!(
            !path
                .ancestors()
                .any(crate::path_safety::is_symlink_or_junction),
            "Graph mode cannot follow a linked file or directory."
        );
    }
    ensure!(
        !shared_only || !prior.is_empty(),
        "--shared-only requires prior replies"
    );
    let root = path.canonicalize()?;
    let shown = visible::Shown::parse(&root, prior)?;
    if !prior.is_empty() && shown.is_empty() {
        return Ok(GraphPage::plain(String::new()));
    }
    // A refinement may locate a helper in a different file. Add its
    // plain names to graph discovery only within files already displayed.
    let mut follow = Names::new();
    if let Some(pattern) = prior
        .last()
        .filter(|_| prior.len() > 1)
        .and_then(|s| s.lines().next())
        .and_then(|s| s.strip_prefix("Pattern: "))
    {
        for word in pattern.split_whitespace().take(2) {
            let name = word.trim_matches('"');
            if name.len() <= 128 && source::words(name).eq([name]) {
                follow.insert(name.to_owned());
            }
        }
    }
    let paths = if single {
        Vec::new()
    } else {
        crate::search::file_list_cache::list_files_without_symlinks(&root)?.files
    };
    let (mut files, idf) = if single {
        source::single(&root, &keys)?
    } else {
        source::shortlist(&paths, &root, &keys, &follow, &shown, shared_only)?
    };
    let original = &keys;
    let keys = keys.union(&follow).cloned().collect();
    let rank::Ranking {
        mut chunks,
        mut selected,
        anchors,
    } = rank::order(
        &files,
        &keys,
        &idf,
        &shown,
        if single {
            rank::Mode::SingleFile
        } else {
            rank::Mode::Graph
        },
    );
    if prior.is_empty() {
        let heading = if single {
            SINGLE_HEADING
        } else {
            GRAPH_HEADING
        };
        trim_detached(&mut selected, &files);
        let previous = selected.len();
        selected.extend(completion::missing(&files, &keys, &selected));
        let before_imports = selected.len();
        selected.extend(imports::missing(&files, &selected));
        // Optional context must fit in full. Drop imports first, then calls,
        // before trying the more expensive clipping pass on the original.
        let mut text = loop {
            let optional = selected.len() > previous;
            let mode = if optional { Fit::Full } else { Fit::Clip };
            let attempt = render(query, &files, &selected, &anchors, cap, mode, heading);
            if !optional || attempt.is_ok() {
                break attempt?;
            }
            selected.truncate(if selected.len() > before_imports {
                before_imports
            } else {
                previous
            });
        };
        if !text.ends_with("... (token limit)\n") {
            let boundary = text.len();
            let mut with_owners = None;
            let mut with_calls = None;
            if !single && keys.len() == 2 {
                sibling::append(&root, &paths, &files, &keys, &selected, &mut text, cap)?;
            }
            if !selected.is_empty() && !text.contains("\nNot shown: ") {
                links::append(&files, &selected, &mut text, cap)?;
                // Use only spare space. Keep all ranked rows, imports and
                // additional links, even at a tight response limit.
                let owners = completion::owners(&files, &selected);
                let primary = selected.len();
                selected.extend(owners);
                let owned = selected.len();
                selected.extend(constants::missing(&files, &keys, &selected));
                let data = selected.len();
                selected.extend(completion::interior(&files, &selected));
                for previous in [data, owned, primary] {
                    if selected.len() == previous {
                        continue;
                    }
                    if let Ok(grouped) = render(
                        query,
                        &files,
                        &selected,
                        &anchors,
                        cap,
                        Fit::Grouped(&text[boundary..]),
                        heading,
                    ) {
                        with_owners = Some(grouped);
                        break;
                    }
                    selected.truncate(previous);
                }
                // Resolve only from numbered rows in the chosen layout. A
                // separately rendered suffix may already include a target.
                if !single && keys.len() >= 3 && text.len() == boundary {
                    let extra = delegates::missing(&root, &paths, &mut files, &keys, &selected);
                    if !extra.is_empty() {
                        let before_calls = selected.len();
                        selected.extend(extra);
                        if let Ok(enriched) = render(
                            query,
                            &files,
                            &selected,
                            &anchors,
                            cap,
                            Fit::Grouped(""),
                            heading,
                        ) {
                            with_calls = Some(enriched);
                        } else {
                            selected.truncate(before_calls);
                        }
                    }
                }
            }
            // A separately rendered suffix or a resolved delegate already
            // occupies this alternative. Never displace it with ranked hints.
            if !single && text.len() == boundary && with_calls.is_none() && !selected.is_empty() {
                with_calls = expansion::page(
                    query,
                    &mut files,
                    &keys,
                    &mut selected,
                    with_owners.as_deref().unwrap_or(&text),
                    cap,
                    (&root, &paths),
                );
            }
            return Ok(GraphPage {
                source: text,
                with_owners,
                with_calls,
            });
        }
        return Ok(GraphPage::plain(text));
    }
    // Ordinary paging spans may cover a compacted body. Only actual
    // visible rows can consume a graph candidate. Keep related operations
    // together even when their primary declarations have already been shown.
    if !files.iter().any(|f| {
        f.hits
            .iter()
            .any(|(&n, hits)| !hits.is_disjoint(original) && f.visible[n] && shown.covers(f, n))
    }) {
        return Ok(GraphPage::plain(String::new()));
    }
    rust::prioritize(
        &root,
        &paths,
        &mut files,
        &keys,
        &shown,
        shared_only,
        &mut chunks,
    );
    for (file, f) in files
        .iter()
        .enumerate()
        .filter(|(_, f)| !f.paths.is_empty())
    {
        let used = chunks
            .iter()
            .filter(|c| c.file == file)
            .flat_map(|c| c.lines.iter().copied())
            .collect();
        for lines in f.paths.additions(f, &shown, used, None) {
            chunks.push(rank::Chunk {
                file,
                lines,
                anchored: true,
                primary: false,
                ambiguous: false,
                score: 0.,
            });
        }
    }
    shown.supplement(&files, chunks, cap).map(GraphPage::plain)
}

type Coordinate = (usize, usize);
fn select(
    terms: usize,
    files: &[File],
    chunks: &[rank::Chunk],
) -> (Vec<Coordinate>, Vec<Coordinate>) {
    let mut left = rank::allowance(files, terms);
    // Grow the shared reading allowance for large, uniquely identified
    // definitions. The hard token limit still applies to the entire reply.
    let primary = chunks
        .iter()
        .filter(|c| c.primary)
        .map(|c| c.lines.len())
        .sum::<usize>();
    if chunks.iter().all(|c| !c.ambiguous) {
        left = left.max((primary + 110).min(360));
    }
    let mut selected = Vec::new();
    let mut anchors = Vec::new();
    let mut seen = Names::new();
    let mut bytes = 0;
    for chunk in chunks {
        let f = &files[chunk.file];
        let mut wanted = false;
        for &n in &chunk.lines {
            if let Some(names) = f.hits.get(&n) {
                let prior = seen.len();
                seen.extend(names.iter().cloned());
                if prior != seen.len() {
                    wanted = true;
                    anchors.push((chunk.file, n));
                }
            }
        }
        if !wanted && (left < 12 || chunk.lines.len() > left + 8 || bytes > 128 * 1024) {
            continue;
        }
        // Retire the same reading allowance for incidental context.
        // Refilling from lower ranks could displace supporting evidence.
        if wanted || chunk.anchored {
            for &n in &chunk.lines {
                bytes += f.lines[n].len();
                selected.push((chunk.file, n));
            }
        }
        left = left.saturating_sub(chunk.lines.len());
        if left < 12 && seen.len() == terms {
            break;
        }
    }
    (selected, anchors)
}

// Rank order may place adjacent lines far apart. Only discard a whole
// isolated source run, never punctuation belonging to a selected statement.
fn trim_detached(selected: &mut Vec<Coordinate>, files: &[File]) {
    let mut sorted = selected.clone();
    sorted.sort_unstable();
    let mut skip = std::collections::HashSet::new();
    for run in sorted.chunk_by(|a, b| a.0 == b.0 && a.1 + 1 == b.1) {
        let file = &files[run[0].0];
        if run.iter().all(|&(_, n)| {
            let trimmed = file.lines[n].trim();
            let close = trimmed.strip_suffix([',', ';']).unwrap_or(trimmed);
            !file.hits.contains_key(&n)
                && !close.is_empty()
                && close.bytes().all(|b| matches!(b, b'}' | b')' | b']'))
        }) || (file.name.ends_with(".rs")
            && run.iter().all(|&(_, n)| {
                !file.hits.contains_key(&n)
                    && matches!(
                        file.lines[n].trim(),
                        "#[inline]" | "#[inline(always)]" | "#[inline(never)]"
                    )
            }))
        {
            skip.extend(run.iter().copied());
        }
    }
    selected.retain(|pair| !skip.contains(pair));
}

// Class ranking can put Python decorators well before their methods.
// Map selected annotation rows to the first selected row of the method.
// A decorator containing a search term is evidence in its own right.
fn decorator_targets(files: &[File], selected: &[Coordinate]) -> Vec<Option<usize>> {
    let mut targets = vec![None; selected.len()];
    if !files.iter().any(|f| f.name.ends_with(".py")) {
        return targets;
    }
    let positions: std::collections::BTreeMap<_, _> = selected
        .iter()
        .copied()
        .enumerate()
        .map(|(i, row)| (row, i))
        .collect();
    for (fi, f) in files.iter().enumerate() {
        for d in f.declarations.iter().filter(|d| d.scope_start < d.start) {
            if f.hits.range(d.scope_start..d.start).next().is_some() {
                continue;
            }
            let target = positions
                .range((fi, d.start)..(fi, d.end))
                .next()
                .map_or(selected.len(), |(_, &i)| i);
            for (_, &i) in positions.range((fi, d.scope_start)..(fi, d.start)) {
                targets[i] = Some(target);
            }
        }
    }
    targets
}

fn write_row(out: &mut String, files: &[File], (fi, n): Coordinate, last: &mut Option<Coordinate>) {
    let f = &files[fi];
    if last.is_none_or(|(prev, _)| prev != fi) {
        writeln!(out, "File: {}", f.name).unwrap();
    } else if let Some((_, next)) = *last {
        // Do not mark whitespace alone as missing source.
        if n < next || f.lines[next..n].iter().any(|line| !line.trim().is_empty()) {
            out.push_str("...\n");
        }
    }
    writeln!(out, "{} {}", n + 1, f.lines[n]).unwrap();
    *last = Some((fi, n + 1));
}

const GRAPH_HEADING: &str = "Ranked excerpts (root-relative). Use probe extract --bounded-lines file:start-end (max 400 lines each).";
const SINGLE_HEADING: &str =
    "One file. Use probe extract --bounded-lines file:start-end (400 lines max each).";
// alternatives-v1 clients compare the entire second line before decoding rows.
const V1_HEADING: &str = "Ranked excerpts, paths relative to the search root. Read gaps with probe extract --bounded-lines file:start-end.";
const V1_SINGLE_HEADING: &str =
    "Ranked excerpts from one file. Read gaps with probe extract --bounded-lines file:start-end.";

enum Fit<'a> {
    Clip,
    Full,
    Grouped(&'a str),
}

fn render(
    q: &str,
    files: &[File],
    selected: &[Coordinate],
    anchors: &[Coordinate],
    cap: usize,
    mode: Fit<'_>,
    heading: &str,
) -> Result<String> {
    let mut text = format!("Pattern: {q}\n");
    ensure!(
        text.len() + 64 <= cap || tokenizer()?.count(&text) + 64 <= cap,
        "Query too long for the response budget"
    );
    if selected.is_empty() {
        text.push_str(
            "No matching source rows to show. Check spelling, scope and ignored files.\n",
        );
        return Ok(text);
    }
    let heading = if std::env::var("PROBE_GRAPH_FORMAT").as_deref() == Ok("alternatives-v1") {
        match heading {
            GRAPH_HEADING => V1_HEADING,
            SINGLE_HEADING => V1_SINGLE_HEADING,
            other => other,
        }
    } else {
        heading
    };
    writeln!(text, "{heading}").unwrap();
    // Keep a real occurrence of each term even when the first match is
    // near the end of a large function. Count paths, gaps and the final
    // status in the same token budget as the source.
    // Check the actual prefix on every fit attempt. A selected method
    // can still be clipped by the hard limit. Do not refill from lower ranks.
    let guarded = guards::expand(files, selected);
    let selected = guarded.as_slice();
    let decorators = decorator_targets(files, selected);
    let output = |limit: usize, required: &[Coordinate], grouped: bool| {
        let mut rows = Vec::with_capacity(selected.len());
        let mut out = text.clone();
        let mut last = None;
        for (i, &(fi, n)) in selected.iter().enumerate() {
            if i >= limit && !required.contains(&(fi, n)) {
                continue;
            }
            if decorators[i].is_some_and(|j| {
                j >= limit && !selected.get(j).is_some_and(|pos| required.contains(pos))
            }) {
                continue;
            }
            if !guarded.skip(i, limit, required) {
                rows.push((fi, n));
            }
        }
        // Rank fixes the set of paid rows. Only then can we reconstruct
        // source order without letting a long preamble evict a match.
        if grouped {
            let mut first = vec![usize::MAX; files.len()];
            for (i, &(fi, _)) in rows.iter().enumerate() {
                first[fi] = first[fi].min(i);
            }
            rows.sort_unstable_by_key(|&(fi, n)| (first[fi], n));
        }
        for &row in &rows {
            write_row(&mut out, files, row, &mut last);
        }
        let absent: Vec<_> = q
            .split_whitespace()
            .filter(|word| {
                !rows.iter().any(|&(fi, n)| {
                    files[fi]
                        .hits
                        .get(&n)
                        .is_some_and(|hits| hits.contains(*word))
                })
            })
            .collect();
        if !absent.is_empty() {
            writeln!(
                out,
                "Not shown: {}. Search these names separately.",
                absent.join(" ")
            )
            .unwrap();
        }
        if limit < selected.len() {
            if guarded.incomplete(limit, required) {
                out.push_str("Build condition incomplete. Extract the preceding lines.\n");
            }
            out.push_str("... (token limit)\n");
        }
        out
    };
    let mut full = output(selected.len(), &[], true);
    if let Fit::Grouped(suffix) = mode {
        full.push_str(suffix);
    }
    // Each encoded token represents at least one byte.
    if full.len() <= cap {
        return Ok(full);
    }
    let bpe = tokenizer()?;
    let fits = |s: &str| bpe.count(s) <= cap;
    if fits(&full) {
        return Ok(full);
    }
    ensure!(
        !matches!(mode, Fit::Grouped(_)),
        "Optional owners exceed reply budget"
    );
    // Grouping often saves repeated paths but can also add gaps. Test
    // the actual text, including the fallback, before dropping evidence.
    let fit = |limit, required: &[Coordinate]| {
        let ordered = output(limit, required, true);
        if fits(&ordered) {
            return Some(ordered);
        }
        let ranked = output(limit, required, false);
        fits(&ranked).then_some(ranked)
    };
    let ranked = output(selected.len(), &[], false);
    if fits(&ranked) {
        return Ok(ranked);
    }
    ensure!(
        matches!(mode, Fit::Clip),
        "Optional rows exceed reply budget"
    );
    let mut required = Vec::new();
    for &anchor in anchors {
        required.push(anchor);
        if fit(0, &required).is_none() {
            required.pop();
        }
    }
    ensure!(
        !required.is_empty(),
        "No matched row fits. Increase --max-tokens."
    );
    // A call in the first method can be the first occurrence of the
    // second name. Reserve its declaration as well when the implementation
    // is unique and was selected. Never evict a term to fit this extra row.
    let mut definitions = std::collections::BTreeMap::new();
    for (fi, f) in files.iter().enumerate() {
        for d in f.declarations.iter().filter(|d| d.implementation) {
            definitions
                .entry(&d.name)
                .and_modify(|site| *site = None)
                .or_insert(Some((fi, d.start)));
        }
    }
    let previous = required.len();
    for site in definitions.into_values().flatten() {
        if selected.contains(&site) && !required.contains(&site) {
            required.push(site);
        }
    }
    if required.len() > previous && fit(0, &required).is_none() {
        required.truncate(previous);
    }
    guarded.reserve(&mut required, |rows| fit(0, rows).is_some());
    let mut best = fit(0, &required).context("No matched row fits")?;
    let (mut low, mut high) = (0, selected.len());
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        if let Some(reply) = fit(mid, &required) {
            best = reply;
            low = mid;
        } else {
            high = mid;
        }
    }
    Ok(best)
}

pub(super) struct LocalRun {
    pub anchored: bool,
    pub rows: Vec<usize>,
}

#[derive(Default)]
pub(super) struct Opening {
    pub both: bool,
    pub runs: Vec<LocalRun>,
    pub extra: Vec<Vec<usize>>,
    pub nested: usize,
    pub source: Option<File>,
}

// Return only coordinates from the caller's displayed source snapshot.
// All graph offsets are zero-based. Outline coordinates are one-based.
pub(super) fn opening(
    path: &Path,
    text: &str,
    pair: &[String; 2],
    printed: &std::collections::HashSet<usize>,
    verified: &std::collections::HashSet<usize>,
) -> Opening {
    let keys: Names = pair.iter().cloned().collect();
    let Some(file) = source::analyze(path, path.to_string_lossy().into_owned(), text, &keys, None)
    else {
        return Opening::default();
    };
    if !file
        .declarations
        .iter()
        .any(|d| keys.contains(&d.name) && verified.contains(&(d.start + 1)))
    {
        return Opening::default();
    }
    // A registry or re-export can mention both names before either
    // implementation. Keep looking in the other displayed snapshots
    // until both names have a visible declaration beyond an alias.
    let both = keys.iter().all(|name| {
        file.declarations
            .iter()
            .any(|d| !d.alias && &d.name == name && verified.contains(&(d.start + 1)))
    });
    let shown = visible::Shown::snapshot(&file, verified.iter().filter_map(|n| n.checked_sub(1)));
    let idf = keys.iter().map(|k| (k.clone(), 1.)).collect();
    let mut chunks = rank::order(
        std::slice::from_ref(&file),
        &keys,
        &idf,
        &shown,
        rank::Mode::Opening,
    )
    .chunks;
    let (local, _) = rust::local(&file, &keys, &shown, true);
    let mut reserved = std::collections::HashSet::new();
    let mut extra = Vec::new();
    for range in local {
        let lines: Vec<_> = range
            .filter(|&n| file.visible[n] && !shown.covers(&file, n) && !reserved.contains(&n))
            .collect();
        if !lines.is_empty() && reserved.len() + lines.len() <= 32 {
            reserved.extend(lines.iter().copied());
            extra.push(rank::Chunk {
                anchored: true,
                file: 0,
                primary: false,
                ambiguous: false,
                lines,
                score: 0.,
            });
        }
    }
    if !extra.is_empty() {
        for chunk in &mut chunks {
            chunk.lines.retain(|n| !reserved.contains(n));
        }
        chunks.splice(0..0, extra);
    }
    let mut runs: Vec<LocalRun> = chunks
        .into_iter()
        .filter_map(|chunk| {
            let rows: Vec<_> = chunk
                .lines
                .into_iter()
                .map(|n| n + 1)
                .filter(|n| !printed.contains(n) && !verified.contains(n))
                .collect();
            (!rows.is_empty()).then_some(LocalRun {
                anchored: chunk.anchored,
                rows,
            })
        })
        .collect();
    if let [(site, span)] = file.factories.as_slice() {
        if verified.contains(&(site + 1)) && span.end <= file.lines.len() {
            let rows: Vec<_> = span
                .clone()
                .filter(|&n| file.visible[n])
                .map(|n| n + 1)
                .filter(|n| {
                    !printed.contains(n)
                        && !verified.contains(n)
                        && !runs.iter().any(|r| r.rows.contains(n))
                })
                .collect();
            if !rows.is_empty() && rows.len() <= 36 {
                runs.push(LocalRun {
                    anchored: true,
                    rows,
                });
            }
        }
    }
    let mut extra = vec![];
    if !file.paths.is_empty() {
        let pending = runs
            .iter()
            .flat_map(|r| r.rows.iter())
            .filter_map(|n| n.checked_sub(1))
            .collect();
        let used = printed.iter().filter_map(|n| n.checked_sub(1)).collect();
        for lines in file.paths.additions(&file, &shown, used, Some(&pending)) {
            extra.push(lines.into_iter().map(|n| n + 1).collect());
        }
    }
    extra.extend(repeated::helpers(text, &file, &keys, verified, printed));
    extra.extend(arguments::helpers(text, &file, &keys, verified, printed));
    extra.extend(members::single_methods(
        text, &file, &keys, verified, printed,
    ));
    let inner = nested(text, &file, &keys, verified, printed);
    let nested = inner.len();
    extra.extend(inner);
    Opening {
        both,
        runs,
        extra,
        nested,
        source: Some(file),
    }
}

#[cfg(test)]
mod tests;

fn isolated_function<'a>(
    tree: &'a tree_sitter::Tree,
    f: &File,
    src: &str,
    d: &source::Declaration,
) -> Option<tree_sitter::Node<'a>> {
    // These shortcuts require a lexical binding. Recovering a C/C++
    // declarator does not resolve overloads or member lookup.
    if d.has_declarator {
        return None;
    }
    let root = tree.root_node();
    let col = f.lines[d.start].len() - f.lines[d.start].trim_start().len();
    let point = tree_sitter::Point::new(d.start, col);
    let n = root.named_descendant_for_point_range(point, point)?;
    std::iter::successors(Some(n), |p| p.parent())
        .take(8)
        .find(|n| {
            super::support::range(*n) == (d.start + 1, d.end)
                && super::definitions::function_name(*n).is_some()
                && super::search_output::completion::isolated(*n, src)
        })
}

// Keep the implementation inside the requested wrapper separate from
// namesakes inside other wrappers. Additional callers need their own
// visible unqualified call into that implementation.
fn nested(
    src: &str,
    f: &File,
    keys: &Names,
    verified: &std::collections::HashSet<usize>,
    printed: &std::collections::HashSet<usize>,
) -> Vec<Vec<usize>> {
    let mut result = Vec::new();
    let mut outer = f.declarations.iter().filter(|d| {
        d.function && d.top_level && keys.contains(&d.name) && verified.contains(&(d.start + 1))
    });
    let Some(outer) = outer.next().filter(|_| outer.next().is_none()) else {
        return result;
    };
    let Some(other) = keys.iter().find(|&k| k != &outer.name) else {
        return result;
    };
    let mut inner = f
        .declarations
        .iter()
        .filter(|d| d.function && d.start > outer.start && d.end < outer.end && &d.name == other);
    let Some(target) = inner
        .next()
        .filter(|d| verified.contains(&(d.start + 1)) && inner.next().is_none())
    else {
        return result;
    };
    // Only direct siblings inside the same function can share the binding.
    let Some(tree) = f.opening_tree.as_ref() else {
        return result;
    };
    let declaration = |d| isolated_function(tree, f, src, d);
    let Some(binding) = declaration(target) else {
        return result;
    };
    let Some(wrapper) = declaration(outer) else {
        return result;
    };
    if binding.parent().and_then(|n| n.parent()) != Some(wrapper)
        || super::support::possible_writes(wrapper, src)
            .0
            .contains(other.as_str())
        || f.declarations.iter().any(|d| {
            d.start > outer.start
                && d.end < outer.end
                && d.start != target.start
                && &d.name == other
        })
    {
        return result;
    }
    for d in f.declarations.iter().filter(|d| {
        d.function
            && d.start > outer.start
            && d.end < outer.end
            && d.end - d.start <= 48
            && verified.contains(&(d.start + 1))
    }) {
        if d.start != target.start
            && !f.calls.range(d.start..d.end).any(|(&row, sites)| {
                verified.contains(&(row + 1))
                    && matches!(sites.get(other), Some(source::Dispatch::Lexical))
            })
        {
            continue;
        }
        let Some(node) = declaration(d) else { continue };
        if node.parent() != binding.parent()
            || (node != binding
                && super::support::references(node, src, None).get(&(other.as_str(), false))
                    != Some(&true))
        {
            continue;
        }
        let rows: Vec<_> = (d.start..d.end)
            .filter(|&i| {
                f.visible[i] && !printed.contains(&(i + 1)) && !verified.contains(&(i + 1))
            })
            .map(|i| i + 1)
            .collect();
        if !rows.is_empty() {
            result.push(rows);
        }
        if result.len() > 2 {
            return Vec::new();
        }
    }
    result
}

#[cfg(test)]
mod ignored_root_tests {
    #[test]
    fn ignored_directories_and_single_files_are_not_graph_sources() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(".visor");
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("hidden.rs");
        std::fs::write(&file, "fn process() { consume(); }").unwrap();
        for root in [&dir, &file] {
            let page = super::related_page("process consume", root, 1024, &[], false).unwrap();
            assert!(page.full().is_empty());
        }
    }
}
