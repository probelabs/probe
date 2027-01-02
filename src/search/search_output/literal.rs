use super::{
    exact_name, file_outline, outline_cache, OutlineBudget, OutlineLineType, OutlineRow,
    OutlineSource, ParentContext, SearchResult,
};
use std::collections::{HashMap, HashSet};
use std::path::Path;

// A broad literal request needs the occurrences themselves first. Keep
// the enclosing function and the nearest decision, but omit sibling code,
// enclosing documentation and synthetic closing labels.
pub(super) fn sites(
    results: &[&SearchResult],
    source: &OutlineSource,
    exact: Option<&str>,
) -> super::OutlineLines {
    use OutlineLineType::*;
    let mut lines = std::collections::BTreeMap::new();
    for line in results.iter().flat_map(|r| super::matched_lines(r)) {
        if lines.insert(line, MatchedLine) == Some(MatchedLine) {
            continue;
        }
        let Some(node) = source.node_at(line) else {
            continue;
        };
        let arm = exact.and_then(|q| super::branch::invocation_label(node, source, line, q));
        if let Some((first, last)) = arm {
            for n in first..=last {
                lines.entry(n).or_insert(NestedContext);
            }
        }
        let mut decision = false;
        for n in std::iter::successors(Some(node), |n| n.parent()).take(32) {
            let start = n.start_position().row + 1;
            if super::is_function(n.kind()) {
                let row = super::function_name(n).map_or(start, |id| id.start_position().row + 1);
                if row <= line {
                    lines.entry(row).or_insert(FunctionSignature);
                }
                // A hit on the declaration of a short override often needs
                // its single return, delegation, or exception to be useful.
                let last = super::end_line(n);
                if row == line && last.saturating_sub(row) < 8 && n.byte_range().len() <= 512 {
                    for i in row..=last {
                        lines.entry(i).or_insert(NestedContext);
                    }
                }
                break;
            }
            // A matching case header can include its outcome. For a hit
            // inside an arm only use the validated label above, never an
            // arbitrary first statement sharing the arm's opening line.
            let case_header = line == start
                && matches!(
                    n.kind(),
                    "communication_case"
                        | "expression_case"
                        | "type_case"
                        | "switch_section"
                        | "switch_rule"
                        | "case_statement"
                        | "default_case"
                );
            if !decision && (super::is_guard(n.kind()) || case_header) {
                let end = super::header_end(n, source.text.as_bytes());
                if end.saturating_sub(start) < 3 {
                    for i in start..=end {
                        lines.entry(i).or_insert(NestedContext);
                    }
                }
                // Keep a short outcome with a matching condition. Do not
                // cross the end of the arm or include a sibling branch.
                let last = super::end_line(n);
                if line == start && last.saturating_sub(line) <= 3 && n.byte_range().len() <= 384 {
                    for i in line..=last {
                        lines.entry(i).or_insert(NestedContext);
                    }
                }
                decision = true;
            }
        }
    }
    (lines.into_iter().collect(), HashMap::new())
}

// Without an explicit cap the CLI normally streams. Check the actual
// ordinary outlines against its source ceiling before dropping context.
// No session entries are produced by this local budget.
pub(super) fn overflows(
    groups: &[(&str, Vec<&SearchResult>)],
    files: &HashMap<std::path::PathBuf, std::sync::Arc<String>>,
    exact: Option<&str>,
) -> bool {
    let mut budget = OutlineBudget {
        implicit_limit: true,
        ..Default::default()
    };
    let mut bytes = 8 * 1024 * 1024usize;
    for (path, hits) in groups {
        let Some(text) = files.get(Path::new(path)) else {
            return false;
        };
        let Some(left) = bytes.checked_sub(text.len()) else {
            return false;
        };
        bytes = left;
        let source = OutlineSource::new(path, text);
        let (mut lines, closings) = file_outline(hits, &source, exact);
        let render = |lines: Vec<_>| {
            super::outline_rows(lines.into_iter(), &source.lines, path, &closings, 0, false)
        };
        fit_parent_docs(hits, &source, &mut lines, &closings, &budget, &render);
        budget.render(&render(lines), false, false, false);
        if budget.truncated {
            return true;
        }
    }
    false
}

// A file shares a bounded context window between its calls. Admitting
// unrelated functions here could remove useful lines from an earlier hit.
// Use the same parsed source as the fit check, including multiline headers.
fn called_from(hit: &SearchResult, source: &OutlineSource, callee: &str, caller: &str) -> bool {
    super::matched_lines(hit)
        .into_iter()
        .take(16)
        .any(|line| super::usage::caller_owner(source, line, callee) == Some(caller))
}

const RICH_FILE_LIMIT: usize = 8;

// Price a bounded prefix of literal hits as outlines. Raw admission
// charges the whole enclosing function even for a single matching line.
// Stop before an unaffordable file and leave its matches for later pages.
pub(in crate::search) fn literal_page(
    primary: &[SearchResult],
    tail: &[SearchResult],
    options: &crate::search::SearchOptions<'_>,
    xml: bool,
    caller: Option<(&str, &str)>,
    sites_only: &mut bool,
) -> Option<Vec<SearchResult>> {
    let page = fit_page(primary, tail, options, xml, caller, false, *sites_only);
    // Filtering and grouping can shrink a large set of candidates. If the
    // ordinary outline can cover the same prefix, keep its richer context.
    if *sites_only && options.max_tokens.is_some() {
        let shown = page.as_deref().unwrap_or(primary);
        if shown.chunk_by(|a, b| a.file == b.file).count() <= RICH_FILE_LIMIT {
            if let Some(rich) = fit_page(primary, tail, options, xml, caller, false, false)
                .filter(|rich| rich.len() >= shown.len())
            {
                *sites_only = false;
                return Some(rich);
            }
        }
    }
    page
}

pub(in crate::search) fn type_page(
    primary: &[SearchResult],
    tail: &[SearchResult],
    options: &crate::search::SearchOptions<'_>,
    xml: bool,
) -> Option<Vec<SearchResult>> {
    fit_page(primary, tail, options, xml, None, true, false)
}

fn fit_page(
    primary: &[SearchResult],
    tail: &[SearchResult],
    options: &crate::search::SearchOptions<'_>,
    xml: bool,
    caller: Option<(&str, &str)>,
    type_uses: bool,
    sites_only: bool,
) -> Option<Vec<SearchResult>> {
    use crate::search::search_limiter::{EXACT_TAIL, SITE_TAIL};
    let cap = options.max_tokens?;
    let [query] = options.queries else {
        return None;
    };
    let slots = options
        .max_results
        .unwrap_or(usize::MAX)
        .saturating_sub(primary.len());
    let count = slots
        .min(tail.len())
        .min(if sites_only { SITE_TAIL } else { EXACT_TAIL });
    // A site outline can price a batch larger than the eight-file
    // prefix of ordinary rich outlines. Both have the same byte ceiling.
    let primary_limit = if sites_only { SITE_TAIL } else { EXACT_TAIL };
    let groups = if sites_only {
        primary.len().saturating_add(count)
    } else {
        RICH_FILE_LIMIT
    };
    if count == 0
        || cap == 0
        || options.max_bytes.is_some()
        || options.files_only
        || options.dry_run
        || options.lsp
        || primary.len() > primary_limit
    {
        return None;
    }
    let plan = crate::search::query::create_query_plan(query, true).ok()?;
    let name = if type_uses {
        None
    } else {
        exact_name(Some(&plan))
    };
    let mut remaining = cap;
    let mut source_left = 1024 * 1024u64;
    let mut code_left = 512 * 1024usize;
    let mut seen = HashSet::new();
    let all: Vec<_> = primary.iter().chain(&tail[..count]).collect();
    let mut admitted = 0;
    if type_uses {
        for result in primary.iter().take_while(|h| super::prepared(h)) {
            let mut trial = OutlineBudget {
                max_tokens: Some(remaining),
                ..Default::default()
            };
            trial.render(&super::selected_rows(result), xml, false, true);
            if !trial.dropped.is_empty() || trial.shown.is_empty() {
                return None;
            }
            remaining = remaining.checked_sub(trial.tokens)?;
            admitted += 1;
        }
    }
    // Preserve the limiter's order. A repeated non-adjacent file would
    // be regrouped by the renderer, so stop before that file.
    for hits in all[admitted..]
        .chunk_by(|a, b| a.file == b.file)
        .take(groups)
    {
        let path = hits[0].file.as_str();
        if !seen.insert(path) {
            break;
        }
        let eligible = hits
            .iter()
            .take_while(|hit| {
                let Some(left) = code_left.checked_sub(hit.code.len()) else {
                    return false;
                };
                code_left = left;
                hit.context_role.is_none()
                    && hit.matched_by_filename != Some(true)
                    && hit
                        .matched_lines
                        .as_ref()
                        .is_some_and(|lines| !lines.is_empty())
            })
            .count();
        if eligible == 0 {
            break;
        }
        let Some(left) = std::fs::metadata(path)
            .ok()
            .and_then(|m| source_left.checked_sub(m.len()))
        else {
            break;
        };
        source_left = left;
        let cache = outline_cache(hits, !options.allow_tests, &mut HashMap::new());
        let Some(text) = cache.get(Path::new(path)) else {
            break;
        };
        let source = OutlineSource::new(path, text);

        // One file can contain multiple oversized functions. Try the
        // complete group first, then a shorter prefix without reparsing.
        let mut count = eligible;
        if let Some((callee, owner)) = caller {
            // Keep every primary result. Stop at the first other owner so
            // continuation still starts at the first unshown ranked block.
            let primary_here = primary.len().saturating_sub(admitted);
            count = hits[..eligible]
                .iter()
                .enumerate()
                .take_while(|(i, hit)| {
                    *i < primary_here || called_from(hit, &source, callee, owner)
                })
                .count();
            if count == 0 {
                break;
            }
        }
        loop {
            let group = &hits[..count];
            let (mut lines, closings) = if sites_only {
                sites(group, &source, name)
            } else {
                file_outline(group, &source, name)
            };
            let mut trial = OutlineBudget {
                max_tokens: Some(remaining),
                ..Default::default()
            };
            let render = |lines: Vec<_>| {
                super::render_outline(
                    lines.into_iter(),
                    &source.lines,
                    path,
                    &closings,
                    0,
                    xml,
                    |_| !sites_only,
                )
            };
            if !sites_only {
                fit_parent_docs(group, &source, &mut lines, &closings, &trial, &render);
            }
            let rows = render(lines);
            // Closing labels are charged after numbered rows and can
            // otherwise displace the first match in the next file.
            trial.render(&rows, xml, false, false);
            if trial.dropped.is_empty() && !trial.shown.is_empty() {
                remaining = remaining.checked_sub(trial.tokens)?;
                admitted += count;
                break;
            }
            count /= 2;
            if count == 0 || admitted + count <= primary.len() {
                break;
            }
        }
        if count < hits.len() || remaining == 0 {
            break;
        }
    }
    // Instance searches already have a usable first page. Expand only if
    // the entire remaining set fits with room for labels and SDK metadata.
    if !options.exact
        && !type_uses
        && !primary.is_empty()
        && ((caller.is_none() && admitted != primary.len() + tail.len()) || remaining < cap / 4)
    {
        return None;
    }
    (admitted > primary.len()).then(|| all[..admitted].iter().copied().cloned().collect())
}

// Literal admission and final rendering must agree on the cost. Keep full
// documentation whenever it fits. On overflow, try the whole code outline
// without incidental documentation on enclosing declarations. If that still
// overflows, leave the normal compaction and paging policy in charge.
pub(super) fn fit_parent_docs(
    section: &[&SearchResult],
    source: &OutlineSource,
    lines: &mut Vec<(usize, OutlineLineType)>,
    closings: &HashMap<usize, ParentContext>,
    budget: &OutlineBudget,
    render: &impl Fn(Vec<(usize, OutlineLineType)>) -> Vec<OutlineRow>,
) {
    if !budget.reserve_tail() {
        return;
    }
    let mut omitted = HashSet::new();
    for parent in closings.values() {
        let comments = &parent.preceding_comments;
        let (Some(&(first, _, _)), Some(&(_, last, _))) = (comments.first(), comments.last())
        else {
            continue;
        };
        if first >= last
            || super::is_function(&parent.node_type)
            || super::is_guard(&parent.node_type)
            || section
                .iter()
                .any(|r| first <= r.lines.1 && r.lines.0 <= last)
        {
            continue;
        }
        // Only entire blocks of parent context are optional. The AST may
        // attach a trailing comment to the next declaration, so check that
        // its source lines contain no code on either side of the comment.
        let Ok(start) = lines.binary_search_by_key(&first, |r| r.0) else {
            continue;
        };
        let Some(block) = lines.get(start..=start + (last - first)) else {
            continue;
        };
        if block
            .iter()
            .enumerate()
            .all(|(i, &(n, kind))| n == first + i && kind == OutlineLineType::ParentContext)
            && comments.iter().all(|(lo, hi, text)| {
                source.lines.get(lo - 1..*hi).is_some_and(|rows| {
                    text.lines()
                        .map(str::trim)
                        .eq(rows.iter().map(|s| s.trim()))
                })
            })
        {
            omitted.extend(first..=last);
        }
    }
    if omitted.is_empty() {
        return;
    }
    // Price the actual rows including implicit gap fills, without mutating
    // the page ledger or recording a partial hit for an optional comment.
    let fits = |candidate| {
        let mut trial = OutlineBudget {
            max_tokens: budget.max_tokens,
            max_bytes: budget.max_bytes,
            bytes: budget.bytes,
            tokens: budget.tokens,
            implicit_limit: budget.implicit_limit,
            ..Default::default()
        };
        render(candidate)
            .iter()
            .all(|r| r.number.is_none() || trial.reserve(r))
    };
    if !fits(lines.clone()) {
        let compact: Vec<_> = lines
            .iter()
            .copied()
            .filter(|(n, _)| !omitted.contains(n))
            .collect();
        if fits(compact.clone()) {
            *lines = compact;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn documentation_is_optional_only_if_the_entire_code_outline_fits() {
        let text = "/**\n * General examples for the enclosing type.\n */\nclass Cart {\n  int total() {\n    return 42;\n  }\n}";
        let source = OutlineSource::new("Cart.java", text);
        let hit = SearchResult {
            file: "Cart.java".into(),
            lines: (5, 7),
            matched_lines: Some(vec![5]),
            ..Default::default()
        };
        let (lines, closings) = file_outline(&[&hit], &source, Some("return"));
        assert_eq!(lines[0], (1, OutlineLineType::ParentContext));
        let code: Vec<_> = lines.iter().copied().filter(|(n, _)| *n >= 4).collect();
        for xml in [false, true] {
            let render = |lines: Vec<_>| {
                super::super::outline_rows(
                    lines.into_iter(),
                    &source.lines,
                    "Cart.java",
                    &closings,
                    0,
                    xml,
                )
            };
            let rows = render(code.clone());
            let mut budget = OutlineBudget {
                bytes: 10,
                tokens: 4,
                ..Default::default()
            };
            let check = |budget: &OutlineBudget, expected: &[_]| {
                let mut chosen = lines.clone();
                fit_parent_docs(&[&hit], &source, &mut chosen, &closings, budget, &render);
                assert_eq!(chosen, expected);
                assert_eq!((budget.bytes, budget.tokens), (10, 4));
            };
            budget.max_bytes = Some(1000);
            check(&budget, &lines);
            let bytes = rows
                .iter()
                .filter(|r| r.number.is_some())
                .map(|r| r.text.len())
                .sum::<usize>();
            budget.max_bytes = Some(bytes + 10);
            check(&budget, &code);
            budget.max_bytes = Some(bytes + 9);
            check(&budget, &lines);
            budget.max_bytes = None;
            budget.max_tokens = Some(
                4 + rows
                    .iter()
                    .filter(|r| r.number.is_some())
                    .map(|r| super::super::count_tokens(&r.text))
                    .sum::<usize>(),
            );
            check(&budget, &code);
            let mut chosen = lines.clone();
            let comment = SearchResult {
                lines: (2, 2),
                ..Default::default()
            };
            fit_parent_docs(
                &[&hit, &comment],
                &source,
                &mut chosen,
                &closings,
                &budget,
                &render,
            );
            assert_eq!(chosen, lines);
        }
    }

    #[test]
    fn trailing_code_and_explicit_comment_matches_survive_pressure() {
        use OutlineLineType::*;
        for (start, kind, owner) in [
            ("init(); // note", ParentContext, "class_declaration"),
            ("// note", MatchedLine, "class_declaration"),
            ("// note", ParentContext, "method_declaration"),
            ("// note", ParentContext, "if_statement"),
        ] {
            let text = format!("{start}\n// more\nrun();");
            let source = OutlineSource::new("test.js", &text);
            let mut lines = vec![(1, kind), (2, ParentContext), (3, MatchedLine)];
            let before = lines.clone();
            let closings = HashMap::from([(
                3,
                crate::models::ParentContext {
                    node_type: owner.into(),
                    start_line: 3,
                    end_line: 3,
                    context_line: "run();".into(),
                    preceding_comments: vec![(1, 1, "// note".into()), (2, 2, "// more".into())],
                },
            )]);
            let render = |lines: Vec<_>| {
                super::super::outline_rows(
                    lines.into_iter(),
                    &source.lines,
                    "test.js",
                    &closings,
                    0,
                    false,
                )
            };
            let budget = OutlineBudget {
                max_bytes: Some(6),
                ..Default::default()
            };
            fit_parent_docs(&[], &source, &mut lines, &closings, &budget, &render);
            assert_eq!(lines, before);
        }
    }
}
