//! Close short statement gaps without following names into another branch.
use super::super::support::{range, text};
use super::*;
type Lines = BTreeMap<usize, OutlineLineType>;

fn uses(n: Node, src: &str, id: &str) -> bool {
    let mut ids = HashSet::new();
    local_reads(n, src.as_bytes(), &mut ids);
    ids.contains(id)
}

fn block(n: Node) -> bool {
    matches!(
        n.kind(),
        "block" | "statement_list" | "statement_block" | "compound_statement"
    )
}

fn passes(call: Node, src: &str, id: &str) -> bool {
    let call = statement(call);
    matches!(call.kind(), "call" | "call_expression")
        && call.child_by_field_name("arguments").is_some_and(|args| {
            // Stop before a side-effectful earlier argument can rebind the local.
            args.named_children(&mut args.walk())
                .take_while(|arg| arg.kind() == "identifier")
                .any(|arg| text(arg, src) == id)
        })
}

fn outcome<'t>(stmt: Node<'t>, src: &str, id: &str) -> Option<Vec<Node<'t>>> {
    let mut next = stmt.next_named_sibling()?;
    if is_comment_node(&next) {
        next = next.next_named_sibling()?;
    }
    let mut units = Vec::new();
    if early_exit_guard(next) && guard_input(next).is_some_and(|n| uses(n, src, id)) {
        units.push(next);
        next = next.next_named_sibling()?;
    }
    for _ in 0..3 {
        if matches!(
            statement(next).kind(),
            "return_statement" | "return_expression"
        ) && uses(next, src, id)
        {
            units.push(next);
            return Some(units);
        }
        if !matches!(statement(next).kind(), "call" | "call_expression") {
            break;
        }
        if passes(next, src, id) {
            units.push(next);
        } else if uses(next, src, id) || range(next).0 != range(next).1 {
            break;
        }
        let Some(later) = next.next_named_sibling() else {
            break;
        };
        next = later;
    }
    (!units.is_empty()).then_some(units)
}

pub(super) fn close(hit: &SearchResult, src: &OutlineSource, shown: &mut Lines) {
    let (Some(tree), Some(lang)) = (&src.tree, &src.language) else {
        return;
    };
    let (start, end) = hit.lines;
    if start == 0
        || end <= start
        || end - start > 400
        || shown.len() > 100
        || !src
            .lines
            .get(start - 1..end)
            .is_some_and(|s| hit.code.lines().eq(s.iter().copied()))
    {
        return;
    }
    let mut extra = HashSet::new();
    for (&line, &kind) in shown.range(start..=end) {
        let Some(first) = src.node_at(line) else {
            continue;
        };
        let Some(stmt) = std::iter::successors(Some(first), |n| n.parent())
            .find(|n| n.parent().is_some_and(block))
        else {
            continue;
        };
        if range(stmt).0 != line || stmt.has_error() || stmt.descendant_count() > 300 {
            continue;
        }
        let direct = kind == OutlineLineType::MatchedLine;
        let mut groups = Vec::new();
        if let Some(lhs) = single_binding(stmt).filter(|n| n.kind() == "identifier") {
            if range(stmt).1 > line + 5 || !(line..=range(stmt).1).all(|n| shown.contains_key(&n)) {
                continue;
            }
            let id = text(lhs, src.text);
            if let Some(units) = outcome(stmt, src.text, id) {
                // For a context-only binding require corroboration from
                // a visible return or multiple uses in consecutive calls.
                if direct
                    || units
                        .last()
                        .is_some_and(|n| shown.contains_key(&range(*n).0))
                    || units.len() >= 2 && units.iter().all(|&n| passes(n, src.text, id))
                {
                    groups = units;
                }
            }
        } else if is_guard(stmt.kind()) && direct {
            if let Some(body) = stmt.child_by_field_name("consequence") {
                if body.named_child_count() == 1
                    && stmt.child_by_field_name("alternative").is_none()
                {
                    if let Some(id) = body
                        .named_child(0)
                        .and_then(single_binding)
                        .filter(|n| n.kind() == "identifier")
                    {
                        if let Some(units) = outcome(stmt, src.text, text(id, src.text)) {
                            groups.push(stmt);
                            groups.extend(units);
                        }
                    }
                }
            }
        }
        if groups.is_empty() {
            continue;
        }
        let mut batch = Vec::new();
        for n in groups {
            let (a, b) = range(n);
            if b > end
                || b > line + 12
                || n.has_error()
                || n.byte_range().len() > 400
                || !completion::isolated(n, src.text)
            {
                batch.clear();
                break;
            }
            if !(a..=b).all(|i| shown.contains_key(&i)) {
                if !super::super::definitions::test_free(tree, src.text, lang.as_ref(), (a, b)) {
                    batch.clear();
                    break;
                }
                batch.extend((a..=b).filter(|i| !shown.contains_key(i)));
            }
        }
        if extra.len() + batch.len() <= 6 {
            extra.extend(batch);
        }
    }
    for i in extra {
        shown.insert(i, OutlineLineType::NestedContext);
    }
}
