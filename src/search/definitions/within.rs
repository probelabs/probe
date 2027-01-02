//! Fill a small omitted decision inside an already selected implementation.
//! An alternative stays an alternative, even when its body is now visible.
use super::super::search_output::{compact_rows, focused_rows, prepared_lines};
use super::*;
use support::{range, text};

const WINDOW: usize = 12;

// A function below the selected declaration has its own evidence unless
// the enclosing code invokes it immediately (for example go func() {...}()).
pub(super) fn nested_function(node: Node<'_>) -> bool {
    super::super::search_output::is_function(node.kind())
        && !node
            .parent()
            .is_some_and(|p| p.child_by_field_name("function") == Some(node))
}

fn proposal(
    hit: &SearchResult,
    d: &Candidate,
    names: &[&str],
    primary: Option<&Candidate>,
) -> Option<(usize, usize, HashSet<usize>)> {
    let path = d.path.as_path();
    let (lo, hi) = d.lines;
    let named = names.contains(&d.name.as_str());
    let owner = names.contains(&qualified::owner(d));
    let alt = hit.context_role == Some(ContextRole::Alternative);
    if (!named && !(alt && owner))
        || hi - lo > 256
        || d.code.len() > 32768
        || d.test
        || is_test_file(path)
    {
        return None;
    }
    let shown = visible(hit, d)?;
    let (start, end) = d.with_body(|body, src| {
        let node = body.parent()?;
        let mut identifiers = vec![HashSet::new(); hi - lo + 1];
        let mut guards = Vec::new();
        let mut label = None;
        let mut member_calls = Vec::new();
        let mut actions = Vec::new();
        let mut pending = vec![node];
        while let Some(n) = pending.pop() {
            if n != node && nested_function(n) {
                continue;
            }
            let (start, end) = range(n);
            if start < lo || end > hi {
                let mut cursor = n.walk();
                pending.extend(n.named_children(&mut cursor));
                continue;
            }
            if alt {
                if let Some(fun) = n.child_by_field_name("function") {
                    if let Some(id) = ["attribute", "field", "property"]
                        .iter()
                        .find_map(|field| fun.child_by_field_name(field))
                    {
                        member_calls.push((text(id, src), start));
                    }
                }
            }
            if !alt
                && start == end
                && start > lo
                && end < hi
                && !shown.contains(&start)
                && shown.contains(&(start - 1))
                && shown.contains(&(start + 1))
                && matches!(
                    n.kind(),
                    "call" | "call_expression" | "method_invocation" | "invocation_expression"
                )
            {
                if let Some(args) = n.child_by_field_name("arguments") {
                    actions.push((start, args));
                }
            }
            match n.kind() {
                "identifier" | "field_identifier" | "property_identifier" => {
                    identifiers[start - lo].insert(text(n, src));
                }
                "if_statement" | "if_expression" | "try_statement" => guards.push((start, end)),
                // A compact switch can expose the assignment while hiding
                // the exact literal that selects the branch.
                "expression_case" | "switch_case" | "match_arm" | "case_statement" if !alt => {
                    let row = range(n).0;
                    if !shown.contains(&row) && shown.contains(&(row + 1)) {
                        if let Some(value) = n
                            .child_by_field_name("value")
                            .or_else(|| n.child_by_field_name("pattern"))
                        {
                            let literal = text(value, src).trim_matches(['\'', '"', '`']);
                            if range(value) == (row, row) && names.contains(&literal) {
                                let last = range(n).1;
                                if last >= row && last - row < WINDOW {
                                    label = Some((row, last));
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
            let mut cursor = n.walk();
            pending.extend(n.named_children(&mut cursor));
        }
        let explicit = |id: &str| names.contains(&id);
        let from = hit.lines.1 + 1;
        guards.sort_unstable_by_key(|&(start, end)| (start, std::cmp::Reverse(end)));
        if alt {
            // A module, owner and name together can distinguish two short
            // implementations. Otherwise require independent body evidence.
            let scoped = owner && named && explicit(path.file_stem()?.to_str()?);
            let (signature, implementation) =
                identifiers.split_at_checked(from.checked_sub(lo)?)?;
            let header: HashSet<_> = signature.iter().flatten().copied().collect();
            let params = header
                .iter()
                .filter(|&&id| id != d.name && explicit(id))
                .count();
            let hidden = implementation
                .iter()
                .flatten()
                .any(|&id| explicit(id) && !header.contains(id));
            if from <= hi
                && hi - lo < WINDOW
                && (scoped || named && params >= 2 && hidden && !guards.is_empty())
            {
                return Some((lo, hi));
            }
            // When a named alternative calls a member matching the
            // requested primary operation, retain its conditional use.
            // A member name alone does not prove receiver identity.
            if let Some(target) = primary.filter(|target| {
                named
                    && compound(&d.name)
                    && target.name.len() >= 4
                    && !target.owner.is_empty()
                    && explicit(qualified::owner(target))
            }) {
                let mut uses = member_calls
                    .iter()
                    .filter_map(|&(id, row)| (id == target.name).then_some(row));
                if let (Some(row), None) = (uses.next(), uses.next()) {
                    if let Some(span) = edges::branch(body, row, row) {
                        return Some((*span.start(), *span.end()));
                    }
                }
            }
            // On a large alternative only expose a directly named entry guard.
            return guards.into_iter().find(|&(a, b)| {
                owner
                    && a == from
                    && b - a < WINDOW
                    && identifiers[a - lo]
                        .iter()
                        .any(|&id| explicit(id) && compound(id))
            });
        }
        if let Some(row) = label {
            return Some(row);
        }
        let hidden = |n: usize| !shown.contains(&n);
        // Complete short named branches when another operation requested
        // by the agent is hidden inside them. Keep parallel guards together.
        let mut span: Option<(usize, usize)> = None;
        for &(start, end) in &guards {
            if end - start >= WINDOW || !shown.contains(&start) || !shown.contains(&end) {
                continue;
            }
            let head = &identifiers[start - lo];
            if !head.iter().any(|w| compound(w) && explicit(w)) {
                continue;
            }
            if (start + 1..end).any(|n| {
                hidden(n)
                    && identifiers[n - lo]
                        .iter()
                        .any(|&w| explicit(w) && !head.contains(w))
            }) {
                // A nested guard cannot shorten its parent's span. Only
                // join siblings separated by at most one blank line.
                let first = if let Some((first, previous)) = span {
                    if end <= previous {
                        continue;
                    }
                    if start > previous + 1
                        && !(start == previous + 2
                            && d.code
                                .lines()
                                .nth(previous + 1 - lo)
                                .is_some_and(|line| line.trim().is_empty()))
                    {
                        break;
                    }
                    first
                } else {
                    start
                };
                if end - first < 2 * WINDOW {
                    span = Some((first, end));
                }
            }
        }
        if span.is_some() {
            return span;
        }
        // The action between a guard and the next state update can be
        // the only hidden row. Require a call using an operand also used
        // by the visible update, which must mention a requested identifier.
        for (row, args) in actions {
            let after = &identifiers[row + 1 - lo];
            let mut cursor = args.walk();
            if after.iter().any(|id| explicit(id))
                && args.named_children(&mut cursor).any(|n| {
                    n.kind() == "identifier"
                        && !matches!(text(n, src), "this" | "self")
                        && after.contains(text(n, src))
                })
            {
                return Some((row, row));
            }
        }
        // A hidden field can be both a predicate and an argument in a second
        // gap. Preserve the two complete statements when they are close.
        for &id in names.iter().filter(|id| compound(id)) {
            let positions: Vec<_> = identifiers
                .iter()
                .enumerate()
                .filter_map(|(i, set)| set.contains(id).then_some(lo + i))
                .collect();
            let [a, b] = positions.as_slice() else {
                continue;
            };
            if !hidden(*a) || !hidden(*b) || b - a >= WINDOW {
                continue;
            }
            let statement = |row: usize| {
                let line = src.lines().nth(row - 1)?;
                let col = line.len() - line.trim_start().len();
                let point = tree_sitter::Point::new(row - 1, col);
                let leaf = node.named_descendant_for_point_range(point, point)?;
                std::iter::successors(Some(leaf), |n| n.parent())
                    .take_while(|n| *n != node)
                    .find(|n| {
                        matches!(
                            n.kind(),
                            "assignment"
                                | "assignment_statement"
                                | "return_statement"
                                | "return_expression"
                                | "let_declaration"
                                | "lexical_declaration"
                        )
                    })
                    .map(range)
            };
            if let (Some((start, _)), Some((_, end))) = (statement(*a), statement(*b)) {
                if start >= lo && start <= *a && end >= *b && end <= hi && end - start < WINDOW {
                    return Some((start, end));
                }
            }
        }
        // A one-line gap after an early exit can hide the actual state
        // change, including inside a callback. Only recover an assignment
        // to the exact query name tested in the preceding guard.
        for (i, line) in d.code.lines().enumerate() {
            let row = lo + i;
            if row <= lo
                || !hidden(row)
                || !shown.contains(&(row - 1))
                || !shown.contains(&(row + 1))
            {
                continue;
            }
            let point = tree_sitter::Point::new(row - 1, line.len() - line.trim_start().len());
            let Some(leaf) = node.named_descendant_for_point_range(point, point) else {
                continue;
            };
            let Some(write) = std::iter::successors(Some(leaf), |n| n.parent())
                .take_while(|n| range(*n) == (row, row))
                .find(|n| {
                    super::super::search_output::binding(*n).is_some()
                        && n.prev_named_sibling().is_some()
                })
            else {
                continue;
            };
            let left = super::super::search_output::binding(write)?;
            let guard = write.prev_named_sibling()?;
            let id = text(left, src);
            if explicit(id)
                && matches!(guard.kind(), "if_statement" | "if_expression")
                && shown.contains(&range(guard).0)
                && guard.child_by_field_name("condition").is_some_and(|cond| {
                    let mut inputs = HashSet::new();
                    super::super::search_output::identifiers(cond, src.as_bytes(), &mut inputs);
                    inputs.contains(id)
                })
            {
                return Some((row, row));
            }
        }
        // The immediately preceding line must be visible, contain a specific
        // query identifier and share a value with the hidden condition.
        guards.iter().copied().find(|&(a, b)| {
            if a <= lo || b - a >= WINDOW || !shown.contains(&(a - 1)) || !(a..=b).all(hidden) {
                return false;
            }
            let before = &identifiers[a - lo - 1];
            before.iter().any(|&id| {
                compound(id) && (explicit(id) || id.split('_').any(|s| s.len() >= 4 && explicit(s)))
            }) && guards.iter().any(|&(n, _)| {
                a <= n
                    && n <= b
                    && identifiers[n - lo]
                        .intersection(before)
                        .any(|&id| !matches!(id, "self" | "this"))
            })
        })
    })?;
    Some((start, end, shown))
}

pub(super) fn visible(hit: &SearchResult, d: &Candidate) -> Option<HashSet<usize>> {
    if hit.context_role == Some(ContextRole::Alternative) {
        // A file and starting row can identify several declarations. Require
        // the exact signature that the ranker put on this alternative.
        if hit.code.strip_suffix(" …")? != d.signature
            || hit.lines.1 != d.lines.0 + d.signature.lines().count().saturating_sub(1)
        {
            return None;
        }
        return Some((hit.lines.0..=hit.lines.1).collect());
    }
    if hit.lines != d.lines {
        return None;
    }
    if hit.context_role == Some(ContextRole::Focused) && hit.matched_lines.is_some() {
        // Anchors omit guards, bindings and any inlined decision. Use the
        // normal renderer on the same source snapshot as the syntax check.
        let (src, _) = d.snapshot()?;
        let rows = focused_rows(hit, src);
        return (!rows.is_empty()).then_some(rows);
    }
    let lines: Vec<_> = d.code.lines().collect();
    let mut shown = HashSet::new();
    for (n, s) in prepared_lines(hit) {
        if let Some(n) = n {
            if lines.get(n.checked_sub(d.lines.0)?)?.trim() != s.trim() {
                return None;
            }
            shown.insert(n);
        }
    }
    Some(shown)
}

pub(super) fn restore(out: &mut [SearchResult], docs: &[Candidate], options: &SearchOptions<'_>) {
    let [query] = options.queries else { return };
    let names: Vec<_> = query.split_whitespace().collect();
    if !(3..=10).contains(&names.len()) {
        return;
    }
    let limit = options.max_results.unwrap_or(usize::MAX);
    for d in docs.iter().take(3).filter(|d| d.eligible) {
        let Some(index) = out.iter().take(limit).position(|r| {
            Path::new(&r.file) == d.path.as_path()
                && r.lines.0 == d.lines.0
                && match r.context_role {
                    Some(ContextRole::Alternative) => r.code.ends_with(" …"),
                    Some(ContextRole::Support | ContextRole::Focused) => {
                        r.code.contains(" omitted ...") || r.matched_lines.is_some()
                    }
                    _ => false,
                }
        }) else {
            continue;
        };
        let hit = &out[index];
        let Some((a, b, mut shown)) = proposal(hit, d, &names, docs.first()) else {
            continue;
        };
        if b < a
            || a < d.lines.0
            || b > d.lines.1
            || d.code
                .lines()
                .skip(a - d.lines.0)
                .take(b - a + 1)
                .map(str::len)
                .sum::<usize>()
                > 1500
        {
            continue;
        }
        let alt = hit.context_role == Some(ContextRole::Alternative);
        let from = if alt { d.lines.0 } else { a };
        if out
            .iter()
            .enumerate()
            .any(|(i, r)| i != index && r.file == hit.file && r.lines.0 <= b && from <= r.lines.1)
        {
            continue;
        }
        shown.extend(a..=b);
        let span = if alt { (d.lines.0, b) } else { d.lines };
        // Report the hidden tail, but only advance the cache through
        // the alternative's displayed prefix. The rest is extractable.
        let code = compact_rows(
            d.lines,
            d.code.lines().enumerate().filter_map(|(i, text)| {
                let n = i + d.lines.0;
                shown.contains(&n).then_some((n, text))
            }),
        );
        if code.len() > FULL_BYTES || code.len() > hit.code.len() + 1500 {
            continue;
        }
        if !fits_page(out, Some(index), &code, options) {
            continue;
        }
        let hit = &mut out[index];
        hit.lines = span;
        hit.code = code;
        if hit.context_role == Some(ContextRole::Focused) {
            // The union was budgeted above. Never re-outline it from the
            // new anchors, which might evict existing dependencies.
            hit.matched_lines = None;
        } else if alt && b == d.lines.1 {
            hit.matched_lines = Some(Vec::new());
        }
        return;
    }
}

// Prepared bodies have already passed through the ranker's compactor.
// Use its source snapshot and retain the exact set of previously shown rows.
pub(super) fn bridge(out: &mut [SearchResult], docs: &[Candidate], options: &SearchOptions<'_>) {
    use super::super::search_output::continuity;
    let Some(request) = continuity::Request::new(options) else {
        return;
    };
    let mut left = 10;
    for i in 0..out.len().min(12) {
        let r = &out[i];
        if !matches!(
            r.context_role,
            Some(ContextRole::Focused | ContextRole::Support | ContextRole::Related)
        ) || !r.code.contains(" omitted ...")
            || !super::super::search_output::prepared(r)
            || (i != 0 && r.call_site.is_none())
        {
            continue;
        }
        let Some(d) = docs.iter().find(|d| {
            d.lines == r.lines
                && d.path.as_path() == Path::new(&r.file)
                && request.names.contains(&d.name)
        }) else {
            continue;
        };
        if d.test || is_test_file(&d.path) || d.code.len() > 32768 || d.lines.1 - d.lines.0 > 256 {
            continue;
        }
        let Some(mut shown) = visible(r, d) else {
            continue;
        };
        let Some(extra) = d.with_body(|body, src| {
            Some(continuity::bridge(body.parent()?, src, |n| {
                shown.contains(&n)
            }))
        }) else {
            continue;
        };
        if extra.is_empty() || extra.len() > left {
            continue;
        }
        shown.extend(extra.iter().copied());
        let code = compact_rows(
            d.lines,
            d.code.lines().enumerate().filter_map(|(j, t)| {
                let n = j + d.lines.0;
                shown.contains(&n).then_some((n, t))
            }),
        );
        if code.len() > FULL_BYTES || !fits_page(out, Some(i), &code, options) {
            continue;
        }
        left -= extra.len();
        if let Some(site) = out[i].call_site.as_mut() {
            // A restored label can leave its branch body hidden. Keep
            // the extract target until every line in it is accounted for.
            if let Some((a, b)) = site.omitted_decision {
                if extra.iter().any(|n| (a..=b).contains(n)) {
                    let mut missing = (a..=b).filter(|n| !shown.contains(n));
                    site.omitted_decision = missing
                        .next()
                        .map(|start| (start, missing.next_back().unwrap_or(start)));
                }
            }
        }
        out[i].code = code;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::early_ranker::FileMatchInfo;

    fn fixture(source: &str, role: ContextRole) -> (Candidate, SearchResult) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.js");
        std::fs::write(&path, source).unwrap();
        let rows = source.lines().count();
        let file = EarlyRankResult {
            match_info: FileMatchInfo {
                path: path.clone(),
                content_matches: HashMap::from([(0, (1..=rows).collect())]),
                filename_matched_terms: HashSet::new(),
                estimated_lines: rows,
            },
            path,
            score: 1.,
        };
        let intent = Intent {
            terms: vec![term("flush")],
            related: HashMap::new(),
            identifier: None,
            forced: false,
            question: false,
            plain_name: false,
            actions: HashSet::new(),
        };
        let doc = candidates_in_source(&file, source, &intent, false)
            .pop()
            .unwrap();
        doc.snapshot().unwrap();
        let hit = result(&doc, role, &intent);
        (doc, hit)
    }

    #[test]
    fn alternative_distinguishes_multiline_parameters_from_body_evidence() {
        let source = "function flush(
    queue,
    batch,
    mode
) {
    if (mode) ship(queue, batch);
}";
        let (doc, hit) = fixture(source, ContextRole::Alternative);
        assert!(proposal(&hit, &doc, &["flush", "queue", "batch", "mode"], None).is_none());
        let (first, last, _) =
            proposal(&hit, &doc, &["flush", "queue", "batch", "ship"], None).unwrap();
        assert_eq!((first, last), (1, 7));
    }

    #[test]
    fn nested_guard_keeps_outer_effects_and_stops_before_unrelated_code() {
        for (separator, expected) in [("audit();", 7), ("", 11)] {
            let source = format!(
                "function flush(queue) {{
    if (canSend) {{
        if (hasItems) {{
            ship(queue);
        }}
        advance();
    }}
    {separator}
    if (canSend) {{
        ship(queue);
    }}
}}"
            );
            let (doc, mut hit) = fixture(&source, ContextRole::Support);
            hit.code = compact_rows(
                doc.lines,
                source.lines().enumerate().filter_map(|(i, s)| {
                    let n = i + 1;
                    (!matches!(n, 4 | 6 | 8 | 10)).then_some((n, s))
                }),
            );
            let (first, last, _) =
                proposal(&hit, &doc, &["flush", "canSend", "hasItems", "ship"], None).unwrap();
            assert_eq!((first, last), (2, expected));
        }
    }

    #[test]
    fn a_partial_alternative_marks_its_hidden_tail() {
        let source = format!(
            "function flush(queue) {{\n    if (canSend) return false;\n{}}}",
            "    send(queue);\n".repeat(14)
        );
        let (mut doc, hit) = fixture(&source, ContextRole::Alternative);
        doc.owner = "Store".into();
        let options = crate::search::SearchOptions {
            path: doc.path.parent().unwrap(),
            queries: &["Store flush canSend".into()],
            files_only: false,
            custom_ignores: &[],
            exclude_filenames: false,
            reranker: "bm25",
            frequency_search: true,
            exact: false,
            language: None,
            max_results: Some(1),
            max_bytes: None,
            max_tokens: None,
            allow_tests: true,
            no_merge: false,
            merge_threshold: None,
            dry_run: false,
            session: None,
            timeout: 30,
            question: None,
            no_gitignore: false,
            lsp: false,
        };
        let mut hits = [hit];
        restore(&mut hits, std::slice::from_ref(&doc), &options);
        let hit = &hits[0];
        assert!(hit.code.contains("if (canSend)"), "{}", hit.code);
        assert!(
            hit.code.ends_with("... 15 lines omitted ..."),
            "{}",
            hit.code
        );
        assert_eq!(hit.lines, (1, 2));
    }

    #[test]
    fn a_hidden_assignment_must_change_the_tested_identifier() {
        for (predicate, expected) in [("sent", true), ("log('sent')", false)] {
            let src=format!("function flush(items) {{\n  items.forEach(item => {{\n    if ({predicate})\n      return;\n    sent = true;\n    deliver(item);\n  }});\n}}");
            let (d, mut hit) = fixture(&src, ContextRole::Support);
            hit.code = compact_rows(
                d.lines,
                src.lines()
                    .enumerate()
                    .filter_map(|(i, line)| (i != 4).then_some((i + 1, line))),
            );
            let got =
                proposal(&hit, &d, &["flush", "sent", "deliver"], None).map(|(a, b, _)| (a, b));
            assert_eq!(got, expected.then_some((5, 5)), "{predicate}");
        }
    }
}
