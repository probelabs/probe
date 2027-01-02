//! A keyword query can describe an operation entirely through local names.
//! Look for the smallest executable region tying the terms together, before
//! falling back to independent matches for every token.
use super::*;
use crate::search::search_output::{compact_outline, is_guard};
use support::{range, text};

fn region(d: &Candidate, names: &[&str]) -> Option<Vec<usize>> {
    if d.code.len() > 32768
        || d.lines.1 - d.lines.0 > 512
        || !names.iter().all(|n| d.code.contains(n))
    {
        return None;
    }
    d.with_body(|body, src| {
        let mut last = vec![None; names.len()];
        let mut best = None;
        let mut stack = vec![body];
        let mut cursor = body.walk();
        let mut branches = Vec::new();
        let mut exits = Vec::new();
        let mut hits = Vec::new();
        let mut writes = Vec::new();
        while let Some(n) = stack.pop() {
            if n.kind().contains("comment")
                || n.kind().contains("string")
                || n != body && (within::nested_function(n) || n.kind().contains("class"))
            {
                continue;
            }
            if crate::search::search_output::binding(n).is_some()
                && n.kind() != "expression_statement"
            {
                writes.push(range(n));
            }
            if matches!(
                n.kind(),
                "return"
                    | "return_statement"
                    | "return_expression"
                    | "throw_statement"
                    | "raise_statement"
            ) {
                exits.push(range(n));
            }
            if is_guard(n.kind())
                || matches!(
                    n.kind(),
                    "for_statement"
                        | "for_expression"
                        | "while_statement"
                        | "match_arm"
                        | "switch_case"
                )
            {
                branches.push(range(n));
            }
            if n.named_child_count() > 0 {
                let start = stack.len();
                stack.extend(n.named_children(&mut cursor));
                stack[start..].reverse();
                continue;
            }
            let name = text(n, src)
                .trim_end_matches(['?', '!'])
                .trim_start_matches(['@', '$', ':']);
            if let Some(k) = names.iter().position(|t| *t == name) {
                let row = range(n).0;
                hits.push(row);
                last[k] = Some(row);
                if let Some(Some(lo)) = last.iter().min() {
                    let key = (row - lo, *lo, row);
                    if best.is_none_or(|v| key < v) {
                        best = Some(key);
                    }
                }
            }
        }
        let (width, lo, hi) = best?;
        if !writes
            .iter()
            .chain(&branches)
            .any(|&(a, b)| a <= hi && b >= lo)
        {
            return None;
        }
        // Prefer the outer bounded guard so prerequisite checks and
        // alternative outcomes remain visible. Keep effects consuming the
        // matching values when the complete branch is short.
        let mut rows = Vec::new();
        if let Some(&(a, b)) = branches
            .iter()
            .find(|&&(a, b)| a <= lo && b >= hi && b - a < 32)
        {
            rows.extend(a..=b);
        } else if width <= 24 {
            rows.extend(lo..=hi);
        } else {
            // A guard and its eventual effect can be separated by a long
            // run of unrelated statements. Keep them as separate anchors.
            rows.extend(hits.into_iter().filter(|&r| lo <= r && r <= hi));
            if rows.len() > 18 || !branches.iter().any(|&(a, b)| a <= lo && lo <= b) {
                return None;
            }
        }
        for (a, b) in exits {
            if lo <= a && a <= hi + 2 && b - a < 6 {
                rows.extend(a..=b);
            }
        }
        rows.sort_unstable();
        rows.dedup();
        (rows.len() <= 40).then_some(rows)
    })
}

// Field reads can depend on data declarations that never enter the
// callable ranking. Preserve a small group of literal values as a unit.
fn constants(
    pool: &[&EarlyRankResult],
    d: &Candidate,
    names: &[&str],
    allowed: &HashSet<PathBuf>,
) -> Option<Vec<SearchResult>> {
    let mut found = Vec::new();
    for (i, src) in retrieval::operation_sources(pool)? {
        let path = &pool[i].path;
        if path.extension() != d.path.extension()
            || !allowed.contains(path)
            || is_test_file(path)
            || names.iter().filter(|n| src.contains(**n)).count() < 2
        {
            continue;
        }
        let tree =
            get_or_parse_tree_pooled(&path.to_string_lossy(), &src, path.extension()?.to_str()?)
                .ok()?;
        let root = tree.root_node();
        let mut cursor = tree.walk();
        for stmt in root.named_children(&mut root.walk()) {
            let (a, b) = range(stmt);
            if b - a >= FULL_LINES
                || stmt.has_error()
                || stmt.byte_range().len() > FULL_BYTES
                || within::nested_function(stmt)
            {
                continue;
            }
            let mut fields = HashSet::new();
            let mut stack = vec![stmt];
            while let Some(n) = stack.pop() {
                if within::nested_function(n)
                    || n.kind().contains("string")
                    || n.kind().contains("comment")
                {
                    continue;
                }
                if matches!(
                    n.kind(),
                    "assignment"
                        | "pair"
                        | "field_initializer"
                        | "keyed_element"
                        | "variable_declarator"
                        | "const_item"
                        | "field_definition"
                ) {
                    if let (Some(key), Some(value)) = (
                        n.named_child(0),
                        n.named_child(n.named_child_count().saturating_sub(1)),
                    ) {
                        let k = text(key, &src).trim_matches([':', '\'', '"']);
                        let value = text(value, &src);
                        if names.contains(&k)
                            && (value.parse::<f64>().is_ok()
                                || matches!(value, "true" | "false" | "True" | "False")
                                || value.starts_with(['\'', '"']))
                        {
                            fields.insert(k);
                        }
                    }
                }
                stack.extend(n.named_children(&mut cursor));
            }
            if fields.len() >= 2 {
                found.push(SearchResult {
                    file: path.to_string_lossy().into_owned(),
                    lines: (a, b),
                    code: text(stmt, &src).to_owned(),
                    node_type: stmt.kind().to_owned(),
                    context_role: Some(ContextRole::Related),
                    ..Default::default()
                });
                if found.len() > 2 {
                    return None;
                }
            }
        }
    }
    Some(found)
}

pub(super) fn select(
    docs: &[Candidate],
    pool: &[&EarlyRankResult],
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) -> Option<Selection> {
    let names = roots::query_words(options)?;
    if names.len() > 10
        || !names.iter().any(|n| compound(n))
        || names.iter().any(|n| n.len() < 3)
        || names.iter().collect::<HashSet<_>>().len() != names.len()
        || options.queries[0]
            .split_whitespace()
            .ne(names.iter().copied())
    {
        return None;
    }
    let usable = |d: &Candidate| {
        d.eligible
            && !d.test
            && !d.ambiguous
            && !d.lexical_owner
            && allowed.contains(d.path.as_ref())
    };
    let mut candidates = docs
        .iter()
        .filter(|d| usable(d))
        .filter_map(|d| Some((d, region(d, &names)?)));
    let (d, anchors) = candidates.next()?;
    // Keep the lexical fallback for competing implementations, including
    // a callback that isn't represented by its own ranked candidate.
    if candidates.next().is_some()
        || docs.iter().any(|other| {
            !std::ptr::eq(d, other)
                && other.eligible
                && !other.test
                && allowed.contains(other.path.as_ref())
                && names.iter().all(|n| other.code.contains(n))
                && (other.lexical_owner
                    || other.ambiguous
                    || other.code.len() > 32768
                    || other
                        .with_body(|body, src| {
                            let mut todo = vec![body];
                            let mut cursor = body.walk();
                            while let Some(n) = todo.pop() {
                                if n != body
                                    && within::nested_function(n)
                                    && names.iter().all(|w| text(n, src).contains(w))
                                {
                                    return Some(());
                                }
                                todo.extend(n.named_children(&mut cursor));
                            }
                            None
                        })
                        .is_some())
        })
    {
        return None;
    }
    let mut hit = result(d, ContextRole::Primary, intent);
    if d.lines.1 - d.lines.0 >= FULL_LINES || d.code.len() > FULL_BYTES || !fits(&d.code, options) {
        hit.context_role = Some(ContextRole::Focused);
        hit.matched_lines = Some(anchors.into_iter().map(|r| r - d.lines.0).collect());
        hit.code = compact_outline(&hit, true);
        hit.matched_lines = None;
    }
    if !fits(&hit.code, options) || !names.iter().all(|n| hit.code.contains(n)) {
        return None;
    }
    let rows = within::visible(&hit, d)?;
    let calls = paths::calls(d, Some(&rows), intent);
    let mut out = vec![hit];
    for callee in docs
        .iter()
        .take(32)
        .filter(|other| usable(other) && other.path.extension() == d.path.extension())
    {
        if out.len() >= options.max_results.unwrap_or(3).min(3) {
            break;
        }
        if cooccurrence::overlap(callee, &out)
            || !calls.iter().any(|call| {
                call.name == callee.name
                    && (call.receiver.is_empty()
                        && (d.path == callee.path
                            || selector::connected::import_site(d, callee, allowed).is_some())
                        || !call.receiver.is_empty()
                            && (callee.owner.is_empty()
                                && d.path.parent() == callee.path.parent()
                                && d.snapshot().is_some_and(|(src, tree)| {
                                    matches!(
                                        support::module_bindings(tree.root_node(), src)
                                            .get(call.receiver),
                                        Some(support::Binding::Import)
                                    )
                                })
                                && callee.path.file_stem().is_some_and(|s| s == call.receiver)
                                || !callee.owner.is_empty()
                                    && (d.path == callee.path
                                        || d.code.contains(qualified::owner(callee)))
                                    && qualified::owner(callee)
                                        .eq_ignore_ascii_case(call.receiver)))
            })
        {
            continue;
        }
        if !names.contains(&callee.name.as_str())
            && names.iter().filter(|n| callee.code.contains(**n)).count() < 2
        {
            continue;
        }
        if docs
            .iter()
            .filter(|other| other.name == callee.name && !other.test)
            .count()
            != 1
        {
            continue;
        }
        if let Some((support, _)) = sections::prepare(callee, intent, 600, FULL_BYTES) {
            if fits_page(&out, None, &support.code, options) {
                out.push(support);
            }
        }
    }
    if out.len() < options.max_results.unwrap_or(usize::MAX) {
        for value in constants(pool, d, &names, allowed).unwrap_or_default() {
            if out.len() >= options.max_results.unwrap_or(usize::MAX)
                || !fits_page(&out, None, &value.code, options)
            {
                continue;
            }
            out.push(value);
        }
    }
    for (i, h) in out.iter_mut().enumerate() {
        h.rank = Some(i + 1);
    }
    if trace::enabled() {
        trace::results("selected", &out);
        trace::results("budget", &out);
    }
    Some(Selection::Ranked(out))
}
