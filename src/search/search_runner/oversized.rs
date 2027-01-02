use super::{LimitedSearchResults, SearchOptions};
use crate::search::search_tokens::{count_block_tokens, count_tokens};

// Bound the extra work on an otherwise empty page, including files with
// thousands of small matches. Leave room for meaningful context on small pages.
const MIN_PAGE_TOKENS: usize = 512;
pub(in crate::search) const SCAN_BYTES: usize = 512 * 1024;
pub(in crate::search) const SCAN_BLOCKS: usize = 32;

/// Return just the names that can independently justify a match.
fn focus(query: &str) -> Option<(Vec<&str>, bool)> {
    let words: Vec<_> = query.split_whitespace().collect();
    let alternatives = words.contains(&"OR");
    let mut names = Vec::new();
    for (i, word) in words.iter().copied().enumerate() {
        if alternatives && i % 2 == 1 {
            if word != "OR" || i + 1 == words.len() {
                return None;
            }
            continue;
        }
        let name = if alternatives || words.len() == 1 {
            word.strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(word)
        } else {
            word
        };
        if name.is_empty()
            || names.len() >= 12
            || !name.chars().all(|c| c.is_alphanumeric() || c == '_')
            || matches!(name.to_ascii_lowercase().as_str(), "and" | "or" | "not")
        {
            return None;
        }
        names.push(name);
    }
    (!names.is_empty()).then_some((names, alternatives))
}

fn outline_query<'a>(options: &'a SearchOptions<'_>) -> Option<&'a str> {
    let [query] = options.queries else {
        return None;
    };
    if options.max_results == Some(0)
        || options.max_bytes.is_some()
        || options.lsp
        || options.dry_run
        || options.files_only
        || options.exact
        || options.reranker != "bm25"
        || query.len() > 2048
    {
        return None;
    }
    Some(query)
}

/// Only a single explicit caller name can justify admitting its compact
/// outline. Multiple hints still use ordinary relevance ranking.
pub(super) fn caller_hint<'a>(options: &'a SearchOptions<'a>) -> Option<(&'a str, &'a str)> {
    if options.no_merge || options.max_tokens.is_none_or(|cap| cap < MIN_PAGE_TOKENS) {
        return None;
    }
    let body = outline_query(options)?.trim().strip_prefix("caller:")?;
    let mut words = body.split_whitespace();
    let callee = words.next()?;
    let name = words.next()?;
    (words.next().is_none() && crate::search::definitions::bare_name(name))
        .then_some((callee, name))
}

/// A quoted expression may match a small part of an oversized function.
/// Require the parsed literal to be the entire request. A quoted phrase
/// can contain punctuation or spaces without becoming a list of names.
pub(super) fn quoted_expression(options: &SearchOptions<'_>, plan: &super::QueryPlan) -> bool {
    let Some(query) = outline_query(options) else {
        return false;
    };
    if options.no_merge || options.max_tokens.is_none_or(|cap| cap < MIN_PAGE_TOKENS) {
        return false;
    }
    let Some(body) = query
        .trim()
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
    else {
        return false;
    };
    // Identifier-only queries already have their own focus and ordering.
    !body.trim().is_empty()
        && body.chars().any(|c| !c.is_alphanumeric() && c != '_')
        && matches!(&plan.ast, crate::search::elastic_query::Expr::Term {
            keywords, exact: true, field: None, excluded: false, ..
        } if matches!(keywords.as_slice(), [word] if word == body))
}

pub(in crate::search) fn compound_alternatives<'a>(
    options: &'a SearchOptions<'_>,
) -> Option<Vec<&'a str>> {
    if options.no_merge || options.question.is_some() {
        return None;
    }
    let (names, alternatives) = focus(outline_query(options)?)?;
    (alternatives
        && names
            .iter()
            .all(|name| super::super::definitions::bare_compound(name)))
    .then_some(names)
}

// A bare identifier and an explicit list of alternatives have independent
// spellings. A multiword question can be satisfied by split terms instead.
pub(in crate::search) fn direct_names(options: &SearchOptions<'_>) -> Option<Vec<String>> {
    let query = outline_query(options)?;
    if options.no_merge || options.max_tokens? < MIN_PAGE_TOKENS {
        return None;
    }
    let (names, alternatives) = focus(query)?;
    if !alternatives && !(names.len() == 1 && super::super::definitions::bare_compound(names[0])) {
        return None;
    }
    Some(names.into_iter().map(str::to_owned).collect())
}

// In a mixed disjunction BM25 can score just the bare terms. If only
// the quoted branch matched, retain the unscored hits for an empty
// outline page so a caller can retry even below MIN_PAGE_TOKENS.
pub(super) fn unscored_alternatives(options: &SearchOptions<'_>) -> bool {
    options.max_tokens.is_some()
        && outline_query(options)
            .is_some_and(|query| query.contains('"') && matches!(focus(query), Some((_, true))))
}

// A one-result page can otherwise be pinned forever to a declaration
// whose only matching line is larger than an empty outline. Prefer a
// compact match already in the same ranked batch. Keep the giant hit.
pub(super) fn prefer_readable(hits: &mut [super::SearchResult], cap: usize) {
    let Some(first) = hits.first() else { return };
    // Empty code can represent a deferred oversized row whose bytes
    // are fetched only by the outline renderer.
    if !first.code.is_empty() {
        if first.code.len() <= cap || first.code.len() > SCAN_BYTES {
            return;
        }
        let Some([offset]) = first.matched_lines.as_deref() else {
            return;
        };
        let Some(line) = first.code.lines().nth(*offset) else {
            return;
        };
        if line.len() <= cap || count_tokens(line) <= cap {
            return;
        }
    }
    if let Some(i) = hits.iter().take(SCAN_BLOCKS).position(|hit| {
        !hit.code.is_empty()
            && hit.code.len() <= cap
            && hit.matched_lines.as_ref().is_some_and(|m| !m.is_empty())
    }) {
        hits[..=i].rotate_right(1);
    }
}

/// A ranked block that failed admission can still have a small AST outline.
/// Only offer it to the budgeted renderer, never to raw result consumers.
pub(super) fn prioritize(
    page: &mut LimitedSearchResults,
    options: &SearchOptions<'_>,
) -> Option<String> {
    let ([], [hit, ..], Some(cap)) = (
        page.results.as_slice(),
        page.skipped_files.as_slice(),
        options.max_tokens,
    ) else {
        return None;
    };
    let query = outline_query(options)?;
    if cap < MIN_PAGE_TOKENS
        || hit.context_role.is_some()
        || hit.code.len() > SCAN_BYTES
        || hit.code.len() <= cap
        || count_block_tokens(&hit.code) <= cap
    {
        return None;
    }

    // A split word can rank above the full identifier. Only inspect matched
    // rows in a bounded prefix. Leave every other block in ranked order.
    let mut remaining = SCAN_BYTES;
    let (names, alternatives) = focus(query)?;
    // Prefer a block connecting more alternatives on individually affordable
    // lines. The renderer still checks the combined cost. Preserve rank order
    // on ties and for plain queries.
    let mut best = (0, 0);
    for (index, candidate) in page.skipped_files.iter().take(SCAN_BLOCKS).enumerate() {
        let Some(left) = remaining.checked_sub(candidate.code.len()) else {
            break;
        };
        remaining = left;
        let Some(matches) = candidate.matched_lines.as_deref() else {
            continue;
        };
        if candidate.context_role.is_some() || candidate.matched_by_filename == Some(true) {
            continue;
        }
        let lines: Vec<_> = candidate.code.lines().collect();
        let mut found = 0u16;
        for line in matches.iter().filter_map(|&i| lines.get(i)) {
            let mut mask = 0;
            for word in line.split(|c: char| !c.is_alphanumeric() && c != '_') {
                if let Some(i) = names.iter().position(|&name| name == word) {
                    mask |= 1 << i;
                }
            }
            if mask & !found != 0 && count_tokens(line) <= cap {
                found |= mask;
                if !alternatives || found.count_ones() as usize == names.len() {
                    break;
                }
            }
        }
        let coverage = found.count_ones() as usize;
        if coverage > best.0 {
            best = (coverage, index);
            if !alternatives || coverage == names.len() {
                break;
            }
        }
    }
    if best.0 == 0 {
        return None;
    }
    page.skipped_files[..=best.1].rotate_right(1);
    Some(names.join(" "))
}
