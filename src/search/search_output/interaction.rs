//! A displayed local operation can be less useful than its calling branch.
//! Look for a second named operation whose result controls that call.
//! These are source ranges, not resolved dispatch edges.
use super::*;
use support::{range, text};

fn guarded(
    stmt: Node,
    src: &str,
    requested: &HashSet<String>,
    helper: &str,
) -> Option<(usize, (usize, usize))> {
    let lhs = single_binding(stmt)?;
    let key = text(lhs, src);
    if lhs.kind() != "identifier" || !requested.contains(key) || key == helper {
        return None;
    }
    let parent = lhs.parent()?;
    let value = parent
        .child_by_field_name("value")
        .or_else(|| parent.child_by_field_name("right"))?;
    if !matches!(value.kind(), "call_expression" | "call") {
        return None;
    }
    let f = value.child_by_field_name("function")?;
    if f.kind() != "identifier"
        && !f
            .child_by_field_name("object")
            .is_some_and(|obj| matches!(text(obj, src), "self" | "this"))
    {
        return None;
    }
    let callee = f
        .child_by_field_name("property")
        .or_else(|| f.child_by_field_name("attribute"))
        .unwrap_or(f);
    let name = text(callee, src);
    if name == key || name == helper || !requested.contains(name) {
        return None;
    }
    // Prefer a guarded operation that also has its own preceding
    // rejection check. Repeated uses with the same evidence are a tie.
    let mut count = 0;
    let mut end = 0;
    for guard in
        std::iter::successors(stmt.next_named_sibling(), |n| n.next_named_sibling()).take(3)
    {
        if !matches!(guard.kind(), "if_statement" | "if_expression")
            || guard.descendant_count() > 500
        {
            break;
        }
        let mut ids = HashSet::new();
        local_reads(
            guard.child_by_field_name("condition")?,
            src.as_bytes(),
            &mut ids,
        );
        if !ids.contains(key) {
            break;
        }
        count += 1;
        let mut stack = vec![guard];
        while let Some(n) = stack.pop() {
            if is_function(n.kind()) {
                continue;
            }
            if binding(n).is_some_and(|lhs| [key, helper].contains(&text(lhs, src))) {
                return None;
            }
            if matches!(n.kind(), "call" | "call_expression")
                && n.child_by_field_name("function")
                    .is_some_and(|id| id.kind() == "identifier" && text(id, src) == helper)
            {
                end = range(guard).1;
            }
            stack.extend(n.named_children(&mut n.walk()));
        }
        if end != 0 {
            break;
        }
        if !early_exit_guard(guard) {
            return None;
        }
    }
    if end == 0 {
        return None;
    }
    let mut lo = range(stmt).0;
    for block in std::iter::successors(stmt.parent(), |n| n.parent()).take(8) {
        if is_function(block.kind()) {
            break;
        }
        if let Some(test) = block
            .parent()
            .filter(|p| p.child_by_field_name("consequence") == Some(block))
        {
            let (a, b) = range(block);
            let first = range(test).0;
            if a >= first && b - first < 40 && b >= end {
                lo = first;
                // Some grammars share a closing delimiter with the
                // next branch. Never include that unrelated header.
                let suffix = src[block.end_byte()..].split('\n').next()?.trim();
                let limit = if suffix.is_empty() || suffix == ";" {
                    b
                } else {
                    b.checked_sub(1)?
                };
                if limit < end {
                    return None;
                }
                end = limit;
            }
        }
    }
    (end.checked_sub(lo)? < 40).then_some((count, (lo, end)))
}

pub(super) fn spans(
    q: &supplement::Query,
    src: &OutlineSource,
    shown: &HashSet<usize>,
) -> Option<Vec<(usize, usize)>> {
    if q.names.len() < 3 || shown.len() > 150 {
        return None;
    }
    let tree = src.tree.as_ref()?;
    let root = tree.root_node();
    if root.has_error() || root.descendant_count() > 40000 {
        return None;
    }
    let mut hosts = Vec::new();
    for &line in shown {
        let Some(n) = src.node_at(line) else { continue };
        let Some(local) =
            std::iter::successors(Some(n), |n| n.parent()).find(|n| is_function(n.kind()))
        else {
            continue;
        };
        let (a, b) = range(local);
        if a != line || b == a || !shown.contains(&b) {
            continue;
        }
        let Some(helper) = function_name(local)
            .map(|n| text(n, src.text))
            .filter(|id| q.names.contains(*id))
        else {
            continue;
        };
        let Some(host) =
            std::iter::successors(local.parent(), |n| n.parent()).find(|n| is_function(n.kind()))
        else {
            continue;
        };
        if shown.contains(&range(host).0) || host.descendant_count() > 5000 {
            continue;
        }
        if hosts.len() >= 3 || hosts.iter().any(|(h, _, _)| *h == host) {
            return None;
        }
        hosts.push((host, helper, local));
    }
    let lang = src.language.as_deref()?;
    let mut matches = Vec::new();
    for (host, helper, local) in hosts {
        let mut nodes = vec![host.child_by_field_name("body")?];
        while let Some(node) = nodes.pop() {
            if matches!(
                node.kind(),
                "identifier" | "shorthand_property_identifier_pattern"
            ) && text(node, src.text) == helper
                && !node.parent().is_some_and(|n| {
                    matches!(n.kind(), "call_expression" | "call")
                        && n.child_by_field_name("function") == Some(node)
                })
            {
                return None;
            }
            if node != local
                && (node
                    .child_by_field_name("name")
                    .is_some_and(|n| text(n, src.text) == helper)
                    || binding(node).is_some_and(|lhs| {
                        support::assignment_targets(lhs).any(|n| text(n, src.text) == helper)
                    }))
            {
                return None;
            }
            if is_function(node.kind()) {
                continue;
            }
            if node.parent().is_some_and(|p| {
                matches!(
                    p.kind(),
                    "block" | "statement_block" | "statement_list" | "compound_statement"
                )
            }) {
                if let Some((strength, (lo, hi))) = guarded(node, src.text, &q.names, helper) {
                    let head = range(host).0;
                    let tail = header_end(host, src.text.as_bytes());
                    if tail.saturating_sub(head) < 5
                        && tail < lo
                        && !(lo..=hi).any(|i| shown.contains(&i))
                    {
                        let ranges = vec![(head, tail), (lo, hi)];
                        if ranges
                            .iter()
                            .all(|&r| definitions::test_free(tree, src.text, lang, r))
                        {
                            matches.push((strength, ranges));
                        }
                    }
                }
            }
            nodes.extend(node.named_children(&mut node.walk()));
        }
    }
    matches.sort_by_key(|v| std::cmp::Reverse(v.0));
    let (score, ranges) = matches.first()?;
    if matches.get(1).is_some_and(|m| m.0 == *score) {
        return None;
    }
    Some(ranges.clone())
}
