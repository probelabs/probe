//! Recover small statement gaps and the outcomes of operations explicitly
//! requested together. Work inside the chosen file and its ranked spans.
use super::super::{definitions, support, SearchOptions};
use super::*;
use support::{range, text};

type Lines = Vec<(usize, OutlineLineType)>;

pub(in crate::search) struct Request {
    pub(in crate::search) names: HashSet<String>,
    question: bool,
    pair: bool,
}

/// Share the extra source allowance across lexical sections. Repeated
/// declarations in generated files should only earn extra rows once.
#[derive(Default)]
pub(super) struct Allowance {
    used: usize,
    expanded: HashSet<String>,
}

impl Request {
    pub(in crate::search) fn new(options: &SearchOptions<'_>) -> Option<Self> {
        let [q] = options.queries else { return None };
        let question = q.trim_end().ends_with('?');
        if options.session.is_none()
            || options.dry_run
            || options.exact
            || options.no_merge
            || options.reranker != "bm25"
            || options.max_bytes.is_some()
            || options.max_tokens.is_some_and(|n| n < 2000)
            || q.len() > 2048
            || !(3..=if question { 80 } else { 12 }).contains(&q.split_whitespace().count())
            || if question {
                definitions::asks_for_usage(q, true)
            } else {
                !plain_multiword(q)
            }
        {
            return None;
        }
        let names = q
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|s| s.len() >= 3)
            .map(str::to_owned)
            .collect();
        Some(Self {
            names,
            question,
            pair: false,
        })
    }

    // Use the existing first-page pair policy (including session and
    // budget checks). A pair only qualifies inside a shared lexical scope.
    pub(super) fn pair(names: &[String; 2]) -> Self {
        Self {
            names: names.iter().cloned().collect(),
            question: false,
            pair: true,
        }
    }

    pub(super) fn focused_gaps(
        &self,
        r: &SearchResult,
        src: &OutlineSource,
        lines: &[(usize, OutlineLineType)],
    ) -> Option<Lines> {
        if self.pair {
            return None;
        }
        let f = support::focus_node(src.tree.as_ref()?.root_node(), r.lines)?;
        if !is_function(f.kind())
            || !self.names.contains(text(function_name(f)?, src.text))
            || !invocation::covered(f, &[r], src)
        {
            return None;
        }
        let mut rows: BTreeMap<_, _> = lines.iter().copied().collect();
        let initial = rows.len();
        for n in bridge(f, src.text, |n| rows.contains_key(&n)) {
            rows.insert(n, OutlineLineType::NestedContext);
        }
        if self.names.len() == 1
            && !self.question
            && !f.has_error()
            && f.descendant_count() <= 4096
            && f.byte_range().len() <= 32768
        {
            close_exits(f, src, &mut rows);
        }
        (initial != rows.len()).then(|| rows.into_iter().collect())
    }

    pub(super) fn member(name: &str) -> Self {
        Self {
            names: HashSet::from([name.to_owned()]),
            question: false,
            pair: false,
        }
    }

    pub(super) fn operations(
        &self,
        section: &[&SearchResult],
        src: &OutlineSource,
        base: &[OutlineRow],
        budget: &mut OutlineBudget,
        render: impl Fn(Lines) -> Vec<OutlineRow>,
        fits: impl Fn(&[OutlineRow], &mut OutlineBudget) -> bool,
    ) -> Option<Vec<OutlineRow>> {
        let first_file = budget.bytes == 0;
        let mut room = 40usize.saturating_sub(budget.continuity.used);
        if room == 0
            || base.len() > 900
            || crate::language::is_test_file(Path::new(&section.first()?.file))
        {
            return None;
        }
        let mut checks = 0;
        let mut candidates = Vec::new();
        let mut rows = BTreeMap::new();
        for row in base {
            let Some(n) = row.number else { continue };
            rows.insert(n, row.kind);
            if !self.names.iter().any(|name| row.text.contains(name)) {
                continue;
            }
            let Some(f) = invocation::enclosing(src, n) else {
                continue;
            };
            if f.start_position().row + 1 != n {
                continue;
            }
            let Some(id) = function_name(f) else { continue };
            let name = text(id, src.text);
            if !self.names.contains(name) || f.byte_range().len() > 32768 {
                continue;
            }
            checks += 1;
            if checks > 16 {
                return None;
            }
            if invocation::covered(f, section, src) {
                candidates.push((name, f));
            }
        }
        let initial = room;
        let mut bodies = HashSet::new();
        for &(name, f) in &candidates {
            let together = candidates
                .iter()
                .any(|&(other, g)| other != name && same_scope(f, g, src));
            let (a, b) = range(f);
            let small =
                b - a <= 100 && f.byte_range().len() <= 8000 && (!self.question || first_file);
            // Both requested names must be covered. Larger bodies keep the
            // existing compact representation and its extract hint.
            if self.pair && (!together || !small) {
                continue;
            }
            if b - a > 256
                || f.byte_range().len() > 32768
                || src
                    .lines
                    .get(b - 1)?
                    .get(f.end_position().column..)
                    .is_none_or(|x| !matches!(x.trim(), "" | ";"))
            {
                continue;
            }
            let body = text(f, src.text);
            if bodies.contains(body) || budget.continuity.expanded.contains(body) {
                continue;
            }
            let mut selected = HashSet::new();
            // A single named operation can justify one missing step.
            // Keep the more expansive two-statement and exit rules
            // restricted to the original small, corroborated bodies.
            let paired = small && (together || definitions::compound(name));
            selected.extend(restore(f, src.text, |n| rows.contains_key(&n), paired));
            if small && together && !outcomes(f, src.text, &mut selected, self.pair) {
                continue;
            }
            selected.retain(|n| *n >= a && *n <= b && !rows.contains_key(n));
            if selected.is_empty()
                || selected.len() > room
                || selected.iter().any(|n| src.lines[*n - 1].len() > 240)
            {
                continue;
            }
            bodies.insert(body);
            room -= selected.len();
            for n in selected {
                rows.insert(n, OutlineLineType::NestedContext);
            }
        }
        if bodies.is_empty() {
            return None;
        }
        let next = render(rows.into_iter().collect());
        if !preserves(base, &next, src) || !fits(&next, budget) {
            return None;
        }
        budget.continuity.used += initial - room;
        budget
            .continuity
            .expanded
            .extend(bodies.into_iter().map(str::to_owned));
        Some(next)
    }
}

// An outline that skips a return can make the following mutations
// appear unconditional. Restore only small gaps bracketed by visible
// rows inside this function. Nested functions have their own exits.
fn close_exits(f: Node, src: &OutlineSource, rows: &mut BTreeMap<usize, OutlineLineType>) {
    // Check entire subtrees, including callbacks which begin midway through
    // an assignment or a return. The first token on a line is insufficient.
    let mut pending = vec![f];
    let mut cursor = f.walk();
    let mut exits = Vec::new();
    let mut writes = HashSet::new();
    let mut blocked = Vec::new();
    while let Some(n) = pending.pop() {
        let (first, last) = range(n);
        if n != f && (callable(n.kind()) || n.kind().contains("string") && first != last) {
            blocked.push((first, last));
            continue;
        }
        if !rows.contains_key(&first) {
            if is_exit(n) && !loop_jump(n) {
                exits.push((first, last));
            } else if single_binding(n).is_some()
                || mutation_target(n, src.text.as_bytes()).is_some()
            {
                writes.insert(first);
            }
        }
        pending.extend(n.named_children(&mut cursor));
    }

    let mut room = 16;
    for (a, b) in exits {
        let Some((&left, _)) = rows.range(..a).next_back() else {
            continue;
        };
        let Some((&right, _)) = rows.range(a..).next() else {
            continue;
        };
        let gap = left + 1..right;
        if b >= right
            || gap.len() > room
            || left < range(f).0
            || right > range(f).1
            || !gap.clone().any(|i| writes.contains(&i))
            || blocked
                .iter()
                .any(|&(start, end)| start < right && end > left)
            || gap.clone().any(|i| src.lines[i - 1].len() > 160)
        {
            continue;
        }
        room -= gap.len();
        for i in gap {
            rows.insert(i, OutlineLineType::NestedContext);
        }
        if room == 0 {
            break;
        }
    }
}

fn dispatch_root(kind: &str) -> bool {
    matches!(
        kind,
        "match_expression"
            | "match_statement"
            | "switch_statement"
            | "switch_expression"
            | "expression_switch_statement"
            | "type_switch_statement"
    )
}

// Java's switch_label is only a label. Its parent owns the statements.
fn alternative(kind: &str) -> bool {
    matches!(
        kind,
        "match_arm"
            | "case_clause"
            | "switch_case"
            | "switch_default"
            | "expression_case"
            | "type_case"
            | "default_case"
            | "case_statement"
            | "switch_block_statement_group"
            | "switch_rule"
    )
}

// A dense outline can silently lose an entire alternative while retaining
// all of its peers. Restore short, wholly absent arms of a visible dispatch.
// Include all such alternatives together (including grouped labels)
// or none. The ordinary budget check still reserves all later results.
pub(super) fn dispatch_gaps(
    name: &str,
    result: &SearchResult,
    src: &OutlineSource,
    lines: &[(usize, OutlineLineType)],
) -> Option<Lines> {
    let f = support::focus_node(src.tree.as_ref()?.root_node(), result.lines)?;
    if text(function_name(f)?, src.text) != name
        || f.has_error()
        || f.descendant_count() > 4096
        || f.byte_range().len() > 32768
        || !invocation::covered(f, &[result], src)
    {
        return None;
    }
    let mut rows: BTreeMap<_, _> = lines.iter().copied().collect();
    let initial = rows.len();
    const MAX_EXTRA: usize = 24;
    // A detached outcome without its label can make a switch read like a
    // single straight-line path. Recover visible arms' labels first, even
    // when the remaining unseen alternatives would be too large to show.
    let body: Vec<_> = src.text[f.byte_range()].lines().collect();
    let headers = dispatch_headers(f, &body, &|i| rows.contains_key(&i), 16);
    let labeled = !headers.is_empty();
    for i in headers {
        rows.insert(i, OutlineLineType::NestedContext);
    }
    // Preserve an isolated side effect between two visible steps. The
    // enclosing branch (including a callback body) must already be shown.
    for row in isolated_calls(f, src, &rows) {
        rows.insert(row, OutlineLineType::NestedContext);
    }
    let compound = definitions::bare_compound(name);
    if compound {
        close_exits(f, src, &mut rows);
    }
    let extended = labeled || rows.len() > initial;
    // A single word can name a common operation. Restore the conditions
    // on shown statements without pulling in any unseen alternatives.
    if !compound {
        return extended.then(|| rows.into_iter().collect());
    }
    let mut pending = vec![f];
    let mut cursor = f.walk();
    while let Some(n) = pending.pop() {
        if n != f && callable(n.kind()) {
            continue;
        }
        let start = pending.len();
        pending.extend(n.named_children(&mut cursor));
        pending[start..].reverse();
        if !dispatch_root(n.kind()) || !rows.contains_key(&range(n).0) {
            continue;
        }
        // Nested switches must not donate arms to their enclosing switch.
        pending.truncate(start);
        let (lo, hi) = range(n);
        if hi - lo > 160 || !rows.contains_key(&hi) {
            continue;
        }
        let mut missing = Vec::new();
        let mut stack = vec![n];
        let mut shown = false;
        let mut safe = true;
        while let Some(node) = stack.pop() {
            if node != n && dispatch_root(node.kind())
                || callable(node.kind())
                || is_comment_node(&node) && !rows.contains_key(&range(node).0)
            {
                safe = false;
                break;
            }
            if alternative(node.kind()) {
                let (a, b) = range(node);
                if rows.range(a..=b).next().is_none() {
                    missing.extend(a..=b);
                } else {
                    shown = true;
                }
            }
            stack.extend(node.named_children(&mut cursor));
        }
        if safe
            && shown
            && !missing.is_empty()
            && missing.len() + rows.len() - initial <= MAX_EXTRA
            && missing.len() * 3 <= hi - lo + 1
            && missing.iter().all(|i| src.lines[i - 1].len() <= 160)
        {
            for i in missing {
                rows.insert(i, OutlineLineType::NestedContext);
            }
            let joins = bridge(f, src.text, |i| rows.contains_key(&i));
            if rows.len() - initial + joins.len() <= MAX_EXTRA {
                for i in joins {
                    rows.insert(i, OutlineLineType::NestedContext);
                }
            }
            return Some(rows.into_iter().collect());
        }
    }
    if !extended {
        for n in sole_gap(f, result, src, &rows)? {
            rows.insert(n, OutlineLineType::NestedContext);
        }
    }
    Some(rows.into_iter().collect())
}

// Only finish the first named definition when its entire body is already
// visible except for a single short interval. This runs after the targeted
// repairs above so a larger proposal can never displace one of those repairs.
fn sole_gap(
    f: Node,
    result: &SearchResult,
    src: &OutlineSource,
    rows: &BTreeMap<usize, OutlineLineType>,
) -> Option<std::ops::RangeInclusive<usize>> {
    let (lo, hi) = range(f);
    if result.rank != Some(1)
        || result.context_role != Some(ContextRole::Focused)
        || prepared(result)
        || result.lines != (lo, hi)
        || hi - lo >= 64
        || result.code.len() > definitions::FULL_BYTES
        || !rows.contains_key(&lo)
        || !rows.contains_key(&hi)
    {
        return None;
    }

    let mut missing = (lo..=hi).filter(|n| !rows.contains_key(n));
    let first = missing.next()?;
    let last = missing.next_back().unwrap_or(first);
    let gap = first..=last;
    let lines = src.lines.get(first - 1..last)?;
    if lines.len() > 4
        || lines.len() * 8 > hi - lo + 1
        || rows.range(gap.clone()).next().is_some()
        || lines.iter().map(|s| s.len() + 1).sum::<usize>() > 256
        || crate::language::is_test_file(Path::new(&result.file))
        || !definitions::test_free(
            src.tree.as_ref()?,
            src.text,
            src.language.as_deref()?,
            result.lines,
        )
    {
        return None;
    }

    // The entire named definition is now visible. Even a short
    // literal or comment may explain the statements on either side.
    let (a, b) = range(f.child_by_field_name("body")?);
    if first < a || last > b {
        return None;
    }
    Some(gap)
}

fn isolated_calls(
    f: Node,
    src: &OutlineSource,
    rows: &BTreeMap<usize, OutlineLineType>,
) -> Vec<usize> {
    let mut added = Vec::new();
    let mut previous = None;
    for &right in rows.keys() {
        let Some(left) = previous.replace(right) else {
            continue;
        };
        if !(2..=5).contains(&(right - left)) || left < range(f).0 || right > range(f).1 {
            continue;
        }
        let mut candidate = None;
        let valid = (left + 1..right).all(|row| {
            let line = src.lines[row - 1];
            if line.trim().is_empty() {
                return true;
            }
            let Some(node) = line_node(f, row, line) else {
                return false;
            };
            if is_comment_node(&node) {
                return true;
            }
            if candidate.is_some() || line.len() > 160 || !isolated_step(f, node, row, line) {
                return false;
            }
            let statement = std::iter::successors(Some(node), |n| n.parent())
                .take_while(|n| *n != f && range(*n) == (row, row))
                .last();
            let Some(stmt) = statement else { return false };
            let Some(parent) = stmt.parent() else {
                return false;
            };
            // A gap inside an omitted callback or guard must not make the
            // recovered call appear unconditional.
            if std::iter::successors(Some(parent), |n| n.parent())
                .take_while(|n| *n != f)
                .any(|n| {
                    (callable(n.kind()) || is_guard(n.kind()) || alternative(n.kind()))
                        && !rows.contains_key(&range(n).0)
                })
            {
                return false;
            }
            let (a, b) = range(parent);
            if a > left
                || b < right
                || !matches!(
                    parent.kind(),
                    "statement_block" | "block" | "compound_statement"
                )
            {
                return false;
            }
            let expr = if stmt.kind() == "if_statement"
                && stmt.child_by_field_name("alternative").is_none()
            {
                stmt.child_by_field_name("consequence")
            } else {
                Some(stmt)
            };
            let call = expr.and_then(|e| {
                if e.kind() == "expression_statement" {
                    e.named_child(0)
                } else {
                    Some(e)
                }
            });
            if !call.is_some_and(|n| {
                matches!(
                    n.kind(),
                    "call" | "call_expression" | "method_invocation" | "invocation_expression"
                )
            }) {
                return false;
            }
            candidate = Some(row);
            true
        });
        if valid {
            added.extend(candidate);
            if added.len() == 4 {
                break;
            }
        }
    }
    added
}

// Two common verbs on unrelated classes do not corroborate one another.
// Go places methods of every receiver under the same file node.
pub(super) fn same_scope(a: Node, b: Node, src: &OutlineSource) -> bool {
    let Some(scope) = invocation::declaration_scope(a) else {
        return false;
    };
    if invocation::declaration_scope(b) != Some(scope) {
        return false;
    }
    if a.child_by_field_name("receiver").is_none() && b.child_by_field_name("receiver").is_none() {
        return true;
    }
    let Some(lang) = src.language.as_ref() else {
        return false;
    };
    let receiver = |n| lang.get_receiver_type(&n, src.text.as_bytes());
    receiver(a).is_some_and(|owner| receiver(b) == Some(owner))
}

// Several grammars represent callbacks separately from declarations.
pub(in crate::search) fn callable(kind: &str) -> bool {
    is_function(kind)
        || kind.contains("lambda")
        || kind.starts_with("anonymous_function")
        || matches!(
            kind,
            "anonymous_method_expression" | "generator_function" | "closure"
        )
}

// A signature can be the only match in a merged lexical hit. Trace
// exits and state changes back to the local inputs that produce them.
fn outcomes(f: Node, src: &str, selected: &mut HashSet<usize>, pair: bool) -> bool {
    if f.descendant_count() > 2048 {
        return false;
    }
    let mut stack = vec![f];
    let mut cursor = f.walk();
    while let Some(n) = stack.pop() {
        // A label alone can misrepresent an exit reached by fallthrough
        // or grouped cases. Keep the original outline for these pair hits.
        if pair
            && (dispatch(n.kind())
                || matches!(
                    n.kind(),
                    "select_statement" | "communication_case" | "match_statement"
                ))
        {
            return false;
        }
        if n != f && callable(n.kind()) {
            return false;
        }
        let (first, last) = range(n);
        if last.saturating_sub(first) < 6
            && (is_exit(n) || mutation_target(n, src.as_bytes()).is_some())
        {
            selected.extend(first..=last);
            local_dependencies(n, src.as_bytes(), selected, true, true);
            for p in std::iter::successors(n.parent(), |t| t.parent()).take_while(|p| *p != f) {
                if is_guard(p.kind()) {
                    let (i, j) = range(p);
                    selected.insert(i);
                    if j - i < 8 {
                        selected.extend(i..=j);
                    }
                }
            }
        }
        // Check descendants even of selected exits. An early return can
        // contain a callback that belongs to a different execution path.
        stack.extend(n.named_children(&mut cursor));
        if selected.len() > MAX_ADDED {
            return false;
        }
    }
    true
}

pub(super) fn preserves(before: &[OutlineRow], after: &[OutlineRow], src: &OutlineSource) -> bool {
    let mut kept = after.iter().filter_map(|r| r.number.map(|n| (n, &r.text)));
    before
        .iter()
        .filter_map(|r| r.number.map(|n| (n, &r.text)))
        .all(|(n, text)| {
            kept.find(|(m, _)| *m == n).is_some_and(|(_, current)| {
                current == text || src.lines[n - 1].trim() == current.trim()
            })
        })
}

// Recover the labels governing visible code, even when a large omitted
// branch separates them from the preceding match. A physically adjacent
// label might belong to an entirely different arm.
fn dispatch_headers(
    f: Node,
    lines: &[&str],
    seen: &impl Fn(usize) -> bool,
    limit: usize,
) -> Vec<usize> {
    let (a, b) = range(f);
    let mut headers = std::collections::BTreeSet::new();
    for n in (a + 1..=b).filter(|n| seen(*n)) {
        let Some(line) = lines.get(n - a) else {
            continue;
        };
        let Some(node) = line_node(f, n, line) else {
            continue;
        };
        let path = std::iter::successors(Some(node), |x| x.parent()).take_while(|x| *x != f);
        if path
            .clone()
            .any(|x| callable(x.kind()) || is_comment_node(&x))
        {
            continue;
        }
        for p in path.filter(|p| dispatch(p.kind()) || alternative(p.kind())) {
            let row = range(p).0;
            if row > a
                && row < n
                && !seen(row)
                && lines.get(row - a).is_some_and(|v| {
                    v.len() <= 160
                        && (v.trim_end().ends_with([':', '{']) || v.trim_end().ends_with("=>"))
                })
            {
                headers.insert(row);
                if headers.len() > limit {
                    return Vec::new();
                }
            }
        }
    }
    headers.into_iter().collect()
}

pub(super) fn dispatch(kind: &str) -> bool {
    matches!(
        kind,
        "expression_switch_statement"
            | "type_switch_statement"
            | "expression_case"
            | "type_case"
            | "default_case"
            | "switch_statement"
            | "switch_case"
            | "switch_default"
            | "case_statement"
            | "case_clause"
            | "match_arm"
            | "match_expression"
            | "switch_expression"
            | "switch_label"
    )
}

fn line_node<'a>(f: Node<'a>, row: usize, line: &str) -> Option<Node<'a>> {
    let col = line.len() - line.trim_start().len();
    if col == line.len() {
        return None;
    }
    f.named_descendant_for_point_range(Point::new(row - 1, col), Point::new(row - 1, col + 1))
}

// Do not treat two side effects or a closure on one physical row as
// one missing statement. Also permit an individual argument or field.
fn isolated_step(f: Node, node: Node, row: usize, line: &str) -> bool {
    let Some(root) = std::iter::successors(Some(node), |n| n.parent())
        .take_while(|x| *x != f && range(*x) == (row, row))
        .last()
    else {
        return false;
    };
    let start = root.start_position().column;
    let end = root.end_position().column;
    if start != line.len() - line.trim_start().len()
        || !line
            .get(end..)
            .is_some_and(|tail| matches!(tail.trim(), "" | "," | ";"))
    {
        return false;
    }
    let mut stack = vec![root];
    let mut cursor = root.walk();
    while let Some(n) = stack.pop() {
        if callable(n.kind()) {
            return false;
        }
        stack.extend(n.named_children(&mut cursor));
    }
    true
}

// Only join nearby statements with visible neighbors on both sides.
// Skip documentation and nested bodies even when their text matches.
pub(in crate::search) fn bridge(f: Node, src: &str, seen: impl Fn(usize) -> bool) -> Vec<usize> {
    restore(f, src, seen, true)
}
fn restore(f: Node, src: &str, seen: impl Fn(usize) -> bool, paired: bool) -> Vec<usize> {
    let (a, b) = range(f);
    if b.saturating_sub(a) > 256
        || f.byte_range().len() > 32768
        || f.descendant_count() > 4096
        || f.has_error()
    {
        return vec![];
    }
    let mut prev = None;
    let lines: Vec<_> = src[f.byte_range()].lines().collect();
    let header_visible = seen(a);
    let mut added = if header_visible {
        dispatch_headers(f, &lines, &seen, 8)
    } else {
        Vec::new()
    };
    // Walk backwards so a restored consumer can justify an earlier input.
    for left in (a..=b).rev().filter(|&n| seen(n)) {
        let Some(n) = prev.replace(left) else {
            continue;
        };
        if !(2..=7).contains(&(n - left)) || added.len() >= 10 {
            continue;
        }
        let mut code = 0;
        let mut step = None;
        let mut statements = 0;
        let mut contiguous = paired && n - left <= 5;
        let valid = (left + 1..n).all(|row| {
            let Some(line) = lines.get(row - a) else {
                return false;
            };
            let body = line.trim();
            if line.len() >= 180 {
                return false;
            }
            if body.is_empty() {
                return true;
            }
            let Some(node) = line_node(f, row, line) else {
                return false;
            };
            let ancestors =
                std::iter::successors(Some(node), |n| n.parent()).take_while(|x| *x != f);
            if ancestors
                .clone()
                .any(|x| callable(x.kind()) || x.kind().contains("string"))
            {
                return false;
            }
            if ancestors.clone().any(|x| is_comment_node(&x)) {
                contiguous = false;
                return true;
            }
            if ancestors
                .clone()
                .take_while(|x| range(*x).0 == row)
                .any(|x| dispatch(x.kind()))
            {
                return false;
            }
            code += 1;
            contiguous &= code <= 2;
            if body
                .chars()
                .all(|c| matches!(c, '{' | '}' | ';' | ',' | ')'))
            {
                return true;
            }
            statements += 1;
            if statements == 1 && header_visible && isolated_step(f, node, row, line) {
                step = Some(row);
            }
            if statements > 1 && !contiguous {
                return false;
            }
            // A nearby assignment is not evidence unless a later visible
            // statement mentions that local. Keep receiver writes separate.
            if let Some(id) = std::iter::successors(Some(node), |n| n.parent())
                .take_while(|x| *x != f && x.start_position().row + 1 == row)
                .find_map(single_binding)
                .filter(|id| id.kind() == "identifier")
            {
                let name = text(id, src);
                let mut pending = vec![f];
                let mut cursor = f.walk();
                let mut used = false;
                while let Some(next) = pending.pop() {
                    if next != f
                        && (callable(next.kind())
                            || next.kind().contains("comment")
                            || next.kind().contains("string"))
                    {
                        continue;
                    }
                    let (first, last) = range(next);
                    if last <= row {
                        continue;
                    }
                    if next.kind() == "identifier"
                        && text(next, src) == name
                        && (first < n || seen(first) || added.contains(&first))
                        && next.parent().and_then(single_binding) != Some(next)
                    {
                        used = true;
                        break;
                    }
                    pending.extend(next.named_children(&mut cursor));
                }
                if !used {
                    return false;
                }
            }
            contiguous || statements == 1 && step.is_some()
        });
        if !valid || code == 0 {
            continue;
        }
        if contiguous && added.len() + n - left - 1 <= 10 {
            added.extend(left + 1..n);
        } else if let Some(row) = step.filter(|_| statements == 1) {
            added.push(row);
        }
    }
    added.sort_unstable();
    added.dedup();
    added
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_gaps_require_a_write_and_exclude_nested_callbacks() {
        for (gap, expected) in [
            ("x = 7;\n return x;", true),
            ("x = 7;\n throw err;", true),
            ("log();\n return x;", false),
            ("x = values.map(v => v * 2);\n return x;", false),
            ("x = 7;\n return values.map(v => v * 2);", false),
            ("x = 7;\n values.forEach(v => { return v; });", false),
            ("x = 7;\n log();", false),
        ] {
            let code =
                format!("function updateItem(x) {{\n if (ready) {{\n {gap}\n }}\n submit(x);\n}}");
            let src = OutlineSource::new("items.js", &code);
            let f = src
                .tree
                .as_ref()
                .unwrap()
                .root_node()
                .named_child(0)
                .unwrap();
            let mut rows: BTreeMap<_, _> = [1, 2, 5, 6, 7]
                .into_iter()
                .map(|i| (i, OutlineLineType::NestedContext))
                .collect();
            if expected {
                let hit = SearchResult {
                    file: "items.js".into(),
                    lines: (1, 7),
                    code: code.clone(),
                    ..Default::default()
                };
                let before: Vec<_> = rows.iter().map(|(&i, &kind)| (i, kind)).collect();
                assert_eq!(
                    dispatch_gaps("updateItem", &hit, &src, &before)
                        .unwrap()
                        .len(),
                    7
                );
            }
            close_exits(f, &src, &mut rows);
            assert_eq!(rows.len(), if expected { 7 } else { 5 }, "{gap}");
        }
    }

    #[test]
    fn finish_only_a_single_short_gap_in_the_first_named_definition() {
        let code = "function resolvePrice(item) {
  const qty = item.qty;
  const rate = item.rate;
  const shipping = item.shipping;
  const total = qty * rate;
  const fee = item.fee;
  if (qty <= 0) {
    return 0;
  }
  // Fees are assessed before shipping.
  const subtotal = total + fee;
  const amount = subtotal + shipping;
  if (amount < 0) {
    return 0;
  }
  return amount;
}";
        let src = OutlineSource::new("prices.js", code);
        let mut hit = SearchResult {
            file: "prices.js".into(),
            lines: (1, 17),
            code: code.into(),
            rank: Some(1),
            context_role: Some(ContextRole::Focused),
            matched_lines: Some(vec![0]),
            ..Default::default()
        };
        let visible = |skip: &[usize]| {
            (1..=17)
                .filter(|i| !skip.contains(i))
                .map(|i| (i, OutlineLineType::NestedContext))
                .collect::<Vec<_>>()
        };
        let one = visible(&[10, 11]);
        let run = |hit: &SearchResult, rows: &[_]| dispatch_gaps("resolvePrice", hit, &src, rows);
        assert_eq!(run(&hit, &one), Some(visible(&[])));
        assert_eq!(run(&hit, &visible(&[10])), Some(visible(&[])));
        assert!(run(&hit, &visible(&[4, 10])).is_none());
        assert!(run(&hit, &visible(&[10, 11, 12])).is_none());
        hit.rank = Some(2);
        assert!(run(&hit, &one).is_none());
        hit.rank = Some(1);
        hit.file = "prices.test.js".into();
        assert!(run(&hit, &one).is_none());
        hit.file = "prices.js".into();
        hit.code.push(' ');
        assert!(run(&hit, &one).is_none());
    }

    #[test]
    fn complete_a_missing_alternative_only_inside_a_dense_named_dispatch() {
        let examples = [
            ("Rates.java", "class Rates {\nint computeRate(int n) {\n switch (n) {\n case 1: return 1;\n case 2: return 4;\n case 3: return 9;\n default: return 0;\n }\n}\n}",2),
            ("rates.js", "function computeRate(n) {\n switch (n) {\n case 1: return 1;\n case 2: return 4;\n case 3: return 9;\n default: return 0;\n }\n}",1),
            ("rates.go","package rates\nfunc computeRate(n int) int {\n switch n {\n case 1: return 1\n case 2: return 4\n case 3: return 9\n default: return 0\n }\n}",2),
            ("rates.rs", "fn computeRate(n: i32) -> i32 {\n match n {\n 1 => 1,\n 2 => 4,\n 3 => 9,\n _ => 0,\n }\n}",1),
        ];
        for (file, code, first) in examples {
            let src = OutlineSource::new(file, code);
            let mut hit = SearchResult {
                file: file.into(),
                lines: (first, first + 7),
                code: code
                    .lines()
                    .skip(first - 1)
                    .take(8)
                    .collect::<Vec<_>>()
                    .join("\n"),
                ..Default::default()
            };
            let view = |skip: std::ops::RangeInclusive<usize>| {
                (first..=first + 7)
                    .filter(|i| !skip.contains(i))
                    .map(|i| (i, OutlineLineType::NestedContext))
                    .collect::<Vec<_>>()
            };
            let missing = first + 3;
            let dense = view(missing..=missing);
            let restored = dispatch_gaps("computeRate", &hit, &src, &dense)
                .unwrap_or_else(|| panic!("{file}"));
            assert!(restored.iter().any(|v| v.0 == missing));
            assert!(dispatch_gaps("different", &hit, &src, &dense).is_none());
            assert!(
                dispatch_gaps("computeRate", &hit, &src, &view(first + 2..=first + 4)).is_none()
            );
            hit.code.push(' ');
            assert!(dispatch_gaps("computeRate", &hit, &src, &dense).is_none());
        }
    }

    #[test]
    fn recover_only_one_call_under_a_visible_callback_or_condition() {
        for (opening, closing) in [("xs.map(x => {", "});"), ("if (ready) {", "}")] {
            for (step, recover) in [
                ("emit(x);", true),
                ("emit(x); clear(x);", false),
                ("// emit(x);", false),
                ("handle(() => emit(x));", false),
            ] {
                let code = format!(
                    "function run(xs) {{\n  {opening}\n    first(x);\n    {step}\n    last(x);\n  {closing}\n}}"
                );
                let src = OutlineSource::new("events.js", &code);
                let f = invocation::enclosing(&src, 1).unwrap();
                let mut rows = [1, 3, 5, 6, 7]
                    .into_iter()
                    .map(|i| (i, OutlineLineType::NestedContext))
                    .collect::<BTreeMap<_, _>>();
                assert!(isolated_calls(f, &src, &rows).is_empty(), "{code}");
                rows.insert(2, OutlineLineType::NestedContext);
                let expected = if recover { vec![4] } else { vec![] };
                assert_eq!(isolated_calls(f, &src, &rows), expected, "{code}");
            }
        }
    }

    #[test]
    fn single_name_labels_do_not_pull_in_unseen_cases_or_callbacks() {
        let code = "function convert(n) {
  switch (n) {
    case 1:
      return 4;
    case 2:
      return 8;
    default:
      return [n].map(x => {
        return x + 1;
      });
  }
}";
        let src = OutlineSource::new("amount.js", code);
        let mut hit = SearchResult {
            file: "amount.js".into(),
            lines: (1, 12),
            code: code.into(),
            ..Default::default()
        };
        let rows = |nums: &[usize]| {
            nums.iter()
                .map(|&n| (n, OutlineLineType::NestedContext))
                .collect::<Vec<_>>()
        };
        let visible = rows(&[1, 6, 9, 11, 12]);
        assert_eq!(
            dispatch_gaps("convert", &hit, &src, &visible),
            Some(rows(&[1, 2, 5, 6, 9, 11, 12]))
        );
        assert!(dispatch_gaps("Convert", &hit, &src, &visible).is_none());
        hit.code.push(' ');
        assert!(dispatch_gaps("convert", &hit, &src, &visible).is_none());
    }

    #[test]
    fn recover_only_the_switch_and_case_that_govern_a_visible_statement() {
        for (path,code,row) in [
            ("parse.go", "package parser\nfunc parse(n int) int {\n switch n {\n case 1:\n return 2\n case 4:\n return 5\n }\n return 0\n}", 2),
            ("parse.js","function parse(n) {\n switch (n) {\n case 1:\n return 2;\n case 4:\n return 5;\n }\n return 0;\n}",1)
        ]{
            let src=OutlineSource::new(path,code);
            let f=invocation::enclosing(&src,row).unwrap();
            let rows=restore(f,code,|i| i==row || i==row+5,false);
            assert_eq!(rows,vec![row+1,row+4],"{path}");
        }
    }

    #[test]
    fn single_step_crosses_comments_but_cannot_introduce_dead_bindings() {
        for (line, expect) in [
            ("count = len(items)", true),
            ("other = len(items)", false),
            ("count = 0\n    notify()", false),
        ] {
            let code = format!(
                "def apply(items):\n    # hidden\n    {line}\n    # hidden\n    return count"
            );
            let src = OutlineSource::new("fees.py", &code);
            let f = invocation::enclosing(&src, 1).unwrap();
            let last = code.lines().count();
            let rows = restore(f, &code, |n| n == 1 || n == last, false);
            assert_eq!(rows, if expect { vec![3] } else { vec![] }, "{code}");
        }
    }

    #[test]
    fn a_gap_is_not_a_license_to_expand_a_callback_or_a_second_statement() {
        for line in ["xs.map(x => log(x));", "send(xs); debug(xs);"] {
            let code = format!("function submit(xs) {{\n  // notes\n  {line}\n  return xs;\n}}");
            let src = OutlineSource::new("send.js", &code);
            let f = invocation::enclosing(&src, 1).unwrap();
            assert!(
                restore(f, &code, |n| n == 1 || n >= 4, false).is_empty(),
                "{code}"
            );
        }
    }
    #[test]
    fn gap_requires_a_consumer_for_an_assignment() {
        for (line, kept) in [
            ("x = compute()", true),
            ("extra = 1", false),
            ("# x = 5", false),
            ("\"\"\"help\"\"\"", false),
        ] {
            let code = format!("def compute_total():\n    {line}\n    return x\n");
            let source = OutlineSource::new("total.py", &code);
            let f = source
                .tree
                .as_ref()
                .unwrap()
                .root_node()
                .named_child(0)
                .unwrap();
            let rows = bridge(f, &code, |n| n != 2);
            assert_eq!(rows.contains(&2), kept, "{line}");
        }
    }

    #[test]
    fn restored_consumers_count_but_quoted_names_do_not() {
        for (expression, expected) in [("value * 3", true), ("'value'", false)] {
            let code=format!("def compute_total():\n    value = price()\n    if active:\n        amount = {expression}\n    return amount");
            let source = OutlineSource::new("calculation.py", &code);
            let f = source
                .tree
                .as_ref()
                .unwrap()
                .root_node()
                .named_child(0)
                .unwrap();
            let rows = bridge(f, &code, |n| n % 2 == 1);
            assert_eq!(rows.contains(&2), expected);
            assert!(rows.contains(&4));
        }
    }

    #[test]
    fn a_callback_inside_a_short_branch_has_its_own_outcomes() {
        let code="function visit(items) {\n if (items.length) {\n  return items.map(x => x.secret);\n }\n return [];\n}";
        let src = OutlineSource::new("visit.js", code);
        let f = invocation::enclosing(&src, 1).unwrap();
        assert!(!outcomes(f, code, &mut HashSet::new(), false));
    }

    #[test]
    fn java_lambda_does_not_supply_returns_or_consume_outer_assignments() {
        let code = "class Cost {
 int total(int amount) {
  int secret = 1;
  java.util.function.IntUnaryOperator unrelated = x -> {
   return secret;
  };
  return amount;
 }
}";
        let src = OutlineSource::new("Cost.java", code);
        let f = invocation::enclosing(&src, 2).unwrap();
        assert!(!outcomes(f, code, &mut HashSet::new(), false));
        assert!(bridge(f, code, |n| n != 3 && n != 5).is_empty());
    }

    #[test]
    fn unrelated_types_cannot_supply_the_second_operation() {
        for (file,code,rows) in [
            ("open.js","class A {\n open(x) {return x;}\n close(x) {return x;}\n}\nclass B {\n close(x) {return x;}\n}",[2,3,6]),
            ("open.go","package p\nfunc (a *A) Open(x int) int {return x}\nfunc (a *A) Close(x int) int {return x}\nfunc (b *B) Close(x int) int {return x}",[2,3,4]),
        ] {
            let src=OutlineSource::new(file,code);
            let [a,b,c]=rows.map(|n|invocation::enclosing(&src,n).unwrap());
            assert!(same_scope(a,b,&src),"{file}");
            assert!(!same_scope(a,c,&src),"{file}");
        }
    }

    #[test]
    fn paired_outcomes_abstain_on_shared_case_bodies() {
        for (file, code) in [
            ("route.go", "package p\nfunc route(x int) int {\n switch x {\n case 1:\n fallthrough\n case 2:\n if x == 1 { return x }\n }\n return 0\n}"),
            ("select.go", "package p\nfunc route(ch chan int) int {\n select {\n case x := <-ch:\n return x\n case <-done:\n return 0\n }\n}"),
            ("route.js", "// route\nfunction route(x) {\n switch (x) {\n case 1:\n case 2:\n if (x === 1) return x;\n }\n return 0;\n}"),
        ] {
            let src = OutlineSource::new(file, code);
            let f = invocation::enclosing(&src, 2).unwrap();
            assert!(!outcomes(f, code, &mut HashSet::new(), true), "{file}");
            assert!(outcomes(f, code, &mut HashSet::new(), false), "{file}");
        }
    }

    #[test]
    fn pair_expansion_requires_two_covered_operations_in_one_scope() {
        let pair = Request::pair(&["open".into(), "close".into()]);
        for (middle, expected) in [("", true), ("}\nclass Sink {", false)] {
            let code = format!(
                "class Source {{
 open(x) {{
   if (x) {{
     return notify(x);
   }}
   return false;
 }}
 {middle}
 close(x) {{
   return clear(x);
 }}
}}"
            );
            let src = OutlineSource::new("stream.js", &code);
            let make = |snapshot: &str| SearchResult {
                file: "stream.js".to_owned(),
                lines: (1, code.lines().count()),
                code: snapshot.to_owned(),
                ..Default::default()
            };
            let open = 2;
            let close = code.lines().position(|s| s.contains("close(")).unwrap() + 1;
            let render = |lines: Lines| {
                lines
                    .into_iter()
                    .map(|(n, kind)| OutlineRow {
                        number: Some(n),
                        kind,
                        text: src.lines[n - 1].into(),
                    })
                    .collect::<Vec<_>>()
            };
            let try_pair = |snapshot: &str, visible: Vec<usize>| {
                let base = render(
                    visible
                        .into_iter()
                        .map(|n| (n, OutlineLineType::MatchedLine))
                        .collect(),
                );
                pair.operations(
                    &[&make(snapshot)],
                    &src,
                    &base,
                    &mut OutlineBudget::default(),
                    render,
                    |_, _| true,
                )
            };
            let result = try_pair(&code, vec![open, close]);
            assert_eq!(result.is_some(), expected);
            if let Some(rows) = result {
                assert!(rows.iter().any(|r| r.text.contains("notify(x)")));
            }
            assert!(try_pair(&code, vec![open]).is_none());
            assert!(try_pair(&code.replace("notify", "other"), vec![open, close]).is_none());
            assert!(pair.focused_gaps(&make(&code), &src, &[]).is_none());
        }
    }

    #[test]
    fn implicit_cli_limit_includes_new_rows() {
        let rows = [OutlineRow {
            number: Some(9),
            text: "return value".into(),
            kind: OutlineLineType::NestedContext,
        }];
        let mut budget = OutlineBudget {
            implicit_limit: true,
            tokens: DEFAULT_OUTLINE_TOKENS,
            ..Default::default()
        };
        assert!(!invocation::fits(
            &rows,
            &mut budget,
            &[],
            &HashMap::new(),
            false
        ));
    }
}
