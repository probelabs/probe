//! Preserve a short sequence of writes on the successful path. A compact
//! excerpt that shows the rejected path and a bare success return can
//! otherwise hide the entire state change.
use super::super::support::{range, text};
use super::*;

type Lines = BTreeMap<usize, OutlineLineType>;

fn receiver(unit: Node<'_>) -> Option<Node<'_>> {
    let op = statement(unit);
    let op = if matches!(op.kind(), "if_modifier" | "unless_modifier") {
        op.child_by_field_name("body")?
    } else {
        op
    };
    let mut target = if let Some(place) = single_binding(op) {
        place
    } else if matches!(op.kind(), "call" | "call_expression" | "method_invocation") {
        op.child_by_field_name("receiver")
            .or_else(|| op.child_by_field_name("object"))
            .or_else(|| {
                let callee = op.child_by_field_name("function")?;
                callee
                    .child_by_field_name("object")
                    .or_else(|| callee.child_by_field_name("value"))
                    .or_else(|| callee.child_by_field_name("operand"))
            })?
    } else {
        return None;
    };
    while matches!(
        target.kind(),
        "attribute"
            | "field_expression"
            | "member_expression"
            | "selector_expression"
            | "field_access"
            | "subscript"
            | "subscript_expression"
            | "index_expression"
    ) {
        target = target.named_child(0)?;
    }
    matches!(target.kind(), "identifier" | "self" | "this").then_some(target)
}

fn last_statement(f: Node) -> Option<Node> {
    let body = f.child_by_field_name("body")?;
    let mut end = body.named_child(body.named_child_count().checked_sub(1)?)?;
    if end.kind() == "statement_list" {
        end = end.named_child(end.named_child_count().checked_sub(1)?)?;
    }
    Some(end)
}

// A one-line gap can be the operation that keeps a function alive. Only
// keep the final direct statement, never the body of an unbraced branch.
pub(super) fn isolated_statement(src: &OutlineSource, close: &ParentContext) -> bool {
    let Some(f) = invocation::enclosing(src, close.end_line) else {
        return false;
    };
    let row = close.end_line - 1;
    range(f) == (close.start_line, close.end_line)
        && f.kind() == close.node_type
        && last_statement(f).is_some_and(|last| {
            let kind = last.kind();
            range(last) == (row, row)
                && kind.ends_with("_statement")
                && !is_function(kind)
                && !kind.contains("declaration")
                && kind != "empty_statement"
                && completion::isolated(last, src.text)
        })
}

fn tail(f: Node, src: &OutlineSource, shown: &Lines) -> Option<(usize, usize)> {
    let end = last_statement(f)?;
    let (first, last) = range(end);
    let visible = shown.contains_key(&first);
    let ret = statement(end);
    let local = match ret.kind() {
        "return_statement" | "return_expression" | "return" => {
            let value = ret.named_child(0).and_then(|n| {
                if matches!(n.kind(), "expression_list" | "argument_list")
                    && n.named_child_count() == 1
                {
                    n.named_child(0)
                } else {
                    Some(n)
                }
            });
            value.filter(|n| matches!(n.kind(), "identifier" | "self" | "this"))
        }
        "identifier" if matches!(f.kind(), "method" | "singleton_method" | "function_item") => {
            Some(ret)
        }
        _ => return None,
    };
    if first != last || !completion::isolated(end, src.text) {
        return None;
    }
    let mut start = first;
    let mut prev = end.prev_named_sibling()?;
    let mut target = None;
    let mut writes = false;
    let mut has_input = false;
    for _ in 0..4 {
        let (a, b) = range(prev);
        if first - a > 6 || b - a > 1 || !completion::isolated(prev, src.text) {
            break;
        }
        let Some(id) = receiver(prev) else { break };
        let name = text(id, src.text);
        let op = statement(prev);
        writes |= single_binding(op).is_some()
            || mutation_target(op, src.text.as_bytes()).is_some()
            || op
                .child_by_field_name("method")
                .is_some_and(|m| text(m, src.text).ends_with('!'))
            || op
                .child_by_field_name("function")
                .and_then(|n| n.child_by_field_name("field"))
                .is_some_and(|m| {
                    matches!(text(m, src.text), "dedup" | "sort_unstable" | "reverse")
                });
        has_input |= op
            .child_by_field_name("arguments")
            .is_some_and(|a| a.named_child_count() > 0);
        if target.replace(name).is_some_and(|old| old != name) {
            return None;
        }
        start = a;
        prev = prev.prev_named_sibling()?;
    }
    let name = target?;
    if (start..=last).all(|n| shown.contains_key(&n)) {
        return None;
    }
    if src.lines[start - 1..last]
        .iter()
        .any(|line| line.len() > 160)
    {
        return None;
    }
    let (lo, hi) = range(prev);
    if hi >= start {
        return None;
    }
    if !shown.contains_key(&lo)
        || hi + 3 < start
        || !src.lines[hi..start - 1].iter().all(|s| s.trim().is_empty())
    {
        return None;
    }
    let returned = local.is_some_and(|id| text(id, src.text) == name);
    let checked = guard_exit(prev).is_some_and(|exit| shown.contains_key(&range(exit).0))
        && guard_input(statement(prev)).is_some_and(|cond| {
            let mut reads = HashSet::new();
            local_reads(cond, src.text.as_bytes(), &mut reads);
            reads.contains(name)
        });
    // Avoid printing gap markers around a single blank separator.
    let witnessed = visible || (start..first).any(|n| shown.contains_key(&n));
    // A discarded call alone is not proof of a mutation. If the receiver is
    // checked before a rejecting branch, also accept a sequence where the
    // same receiver consumes input on success.
    (returned && writes || checked && (writes || witnessed && has_input && first - start >= 2))
        .then_some((hi + 1, last))
}

pub(super) fn complete(hit: &SearchResult, src: &OutlineSource, shown: &mut Lines) {
    let (start, end) = hit.lines;
    if start == 0
        || end <= start
        || end - start > 400
        || shown.len() < 3
        || shown.len() > 100
        || end > src.lines.len()
    {
        return;
    }
    let Some(f) = invocation::enclosing(src, start) else {
        return;
    };
    if range(f) != (start, end) || !invocation::covered(f, &[hit], src) {
        return;
    }
    if let Some((first, last)) = tail(f, src, shown) {
        for n in first..=last {
            shown.entry(n).or_insert(OutlineLineType::NestedContext);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(file: &str, header: &str, prev: &str, gap: &str, rank: Option<usize>) -> bool {
        // Keep the function above the short-body completion threshold.
        let code = format!("{header} {{\n{}{prev}\n{gap}\n}}\n", "step();\n".repeat(32));
        let end = code.lines().count();
        let hit = SearchResult {
            file: file.into(),
            lines: (1, end),
            code,
            rank,
            matched_lines: Some(vec![end - 3]),
            ..Default::default()
        };
        let source = OutlineSource::new(file, &hit.code);
        let (lines, closings) = collect_at_depth(&hit, &source, None, Depth::Anchors);
        assert!(closings.contains_key(&end));
        assert!(lines.contains(&(end - 2, OutlineLineType::MatchedLine)));
        lines.iter().any(|&(row, _)| row == end - 1)
    }

    #[test]
    fn ranked_gap_keeps_an_isolated_final_statement() {
        let show =
            |gap: &str, rank| shown("worker.go", "package job\nfunc run()", "start()", gap, rank);
        for gap in ["select {}", "<-done", "out.Flush()"] {
            assert!(show(gap, Some(1)), "{gap}");
        }
        assert!(!show("select {}", None));
        assert!(!show("select {}", Some(SHORT_BODY_RANK + 1)));
        assert!(show(&format!("{}()", "x".repeat(118)), Some(1)));
        assert!(!show(&format!("{}()", "x".repeat(119)), Some(1)));
    }

    #[test]
    fn ranked_gap_excludes_unrelated_or_partial_statements() {
        let show = |prev, gap| shown("writer.js", "function run()", prev, gap, Some(1));
        for gap in ["// flush()", "const x = flush();", "log(); flush();", ";"] {
            assert!(!show("start();", gap), "{gap}");
        }
        assert!(!show("if (ready)", "    flush();"));
        assert!(!show("flush(", "    value);"));
        // C# labels a local function declaration as a statement.
        assert!(!shown(
            "worker.cs",
            "void Run()",
            "start();",
            "void DebugOnly() { unrelated(); }",
            Some(1)
        ));
    }
}
