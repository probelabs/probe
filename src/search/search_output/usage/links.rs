//! Supplement a named call with inputs built in an earlier loop and
//! outputs returned from a collection populated by the call.
use super::*;

// Names introduced by a control structure end at that boundary. For
// range loops the collection is an input, only the pattern is local.
pub(super) fn scope_bindings<'a>(node: Node, bytes: &'a [u8]) -> HashSet<&'a str> {
    let mut names = HashSet::new();
    let pattern = match node.kind() {
        "for_expression" | "match_arm" => node.child_by_field_name("pattern"),
        "for_statement" | "for_in_statement" | "foreach_statement" => {
            node.child_by_field_name("left").or_else(|| {
                node.named_child(0)
                    .filter(|c| c.kind() == "range_clause")?
                    .child_by_field_name("left")
            })
        }
        "catch_clause" => node.child_by_field_name("parameter"),
        "if_expression" | "while_expression" => node
            .child_by_field_name("condition")
            .filter(|c| c.kind() == "let_condition")
            .and_then(|n| n.child_by_field_name("pattern")),
        _ => None,
    };
    if let Some(node) = pattern {
        frames::bound_names(node, bytes, &mut names);
    }
    names
}

pub(super) fn earlier_writes<'a>(
    item: Node,
    bytes: &'a [u8],
    needed: &mut HashSet<&'a str>,
    rows: &mut HashSet<usize>,
) {
    if !matches!(
        item.kind(),
        "for_statement"
            | "for_in_statement"
            | "for_expression"
            | "while_statement"
            | "while_expression"
    ) {
        return;
    }
    let Some(body) = item
        .child_by_field_name("body")
        .filter(|n| n.named_child_count() <= 64)
    else {
        return;
    };
    let body = body
        .named_child(0)
        .filter(|n| n.kind() == "statement_list")
        .unwrap_or(body);
    if body.named_child_count() > 64 {
        return;
    }
    let mut cursor = body.walk();
    let mut hidden = scope_bindings(item, bytes);
    let children = body.named_children(&mut cursor).collect::<Vec<_>>();
    for prev in &children {
        if matches!(
            prev.kind(),
            "let_declaration"
                | "lexical_declaration"
                | "short_var_declaration"
                | "local_variable_declaration"
                | "declaration"
        ) {
            if let Some(id) = binding(*prev) {
                frames::bound_names(id, bytes, &mut hidden);
            }
        }
    }
    let mut reads = needed.difference(&hidden).copied().collect::<HashSet<_>>();
    if reads.is_empty() {
        return;
    }

    let mut group = HashSet::new();
    for prev in children.into_iter().rev() {
        branch_writes(prev, bytes, &mut reads, needed, &mut group, BRANCH_DEPTH);
    }
    if !group.is_empty() && group.len() <= 16 {
        group.insert(item.start_position().row + 1);
        rows.extend(group);
        needed.extend(reads.difference(&hidden).copied());
        if let Some(input) = guard_input(item) {
            local_reads(input, bytes, needed);
        }
    }
}

pub(super) fn consumers<'a>(
    item: Node,
    bytes: &'a [u8],
    receivers: &mut HashSet<&'a str>,
    rows: &mut HashSet<usize>,
) {
    let mut result = binding(item)
        .filter(|n| n.kind() == "identifier")
        .and_then(|n| n.utf8_text(bytes).ok());
    for next in std::iter::successors(item.next_named_sibling(), |n| n.next_named_sibling()).take(6)
    {
        if result.is_none() && receivers.is_empty() {
            break;
        }
        if let Some(lhs) = binding(next) {
            let mut shadowed = HashSet::new();
            frames::bound_names(lhs, bytes, &mut shadowed);
            result = result.filter(|name| !shadowed.contains(name));
            receivers.retain(|name| !shadowed.contains(name));
        }
        let lo = next.start_position().row + 1;
        let hi = end_line(next);
        if hi < lo + 6 {
            if let (Some(result), Some(id)) = (
                result,
                mutation_target(next, bytes).filter(|n| n.kind() == "identifier"),
            ) {
                let mut names = HashSet::new();
                local_reads(next, bytes, &mut names);
                if names.contains(result) {
                    if let Ok(name) = id.utf8_text(bytes) {
                        receivers.insert(name);
                        rows.extend(lo..=hi);
                    }
                }
            }
        }
        if is_exit(statement(next)) {
            let captured = std::mem::take(receivers);
            if captured.is_empty() || next.byte_range().len() > 8192 {
                break;
            }
            capture_reads(next, bytes, &captured, rows, false);
            break;
        }
    }
}

// Returned expressions can capture a collection. A later statement can
// also use one live result in a block callback after a rebinding check.
pub(super) fn capture_reads(
    next: Node,
    bytes: &[u8],
    captured: &HashSet<&str>,
    rows: &mut HashSet<usize>,
    blocks: bool,
) {
    let lo = next.start_position().row + 1;
    let mut todo = vec![next];
    for _ in 0..512 {
        let Some(n) = todo.pop() else { break };
        match n.kind() {
            // PHP closures explicitly list captured locals. A parameter
            // with the same spelling is a different binding.
            "anonymous_function" => {
                let mut cursor = n.walk();
                todo.extend(
                    n.named_children(&mut cursor)
                        .take(16)
                        .filter(|v| v.kind() == "anonymous_function_use_clause"),
                );
                continue;
            }
            "scoped_property_access_expression" => {
                todo.extend(n.child_by_field_name("scope"));
                continue;
            }
            "for_statement"
                if n.child_by_field_name("item").is_some_and(|item| {
                    let mut bound = HashSet::new();
                    frames::bound_names(item, bytes, &mut bound);
                    !bound.is_disjoint(captured)
                }) =>
            {
                continue
            }
            "navigation_suffix" | "value_argument_label" => continue,
            "keyword_argument" => {
                todo.extend(n.child_by_field_name("value"));
                continue;
            }
            "attribute"
            | "member_expression"
            | "field_expression"
            | "selector_expression"
            | "field_access" => {
                todo.extend(n.named_child(0));
                continue;
            }
            _ => {}
        }
        if matches!(
            n.kind(),
            "identifier" | "simple_identifier" | "variable_name"
        ) && n.utf8_text(bytes).is_ok_and(|s| captured.contains(s))
        {
            rows.insert(lo);
            rows.insert(n.start_position().row + 1);
        }
        let closure = n.kind() == "lambda_literal";
        if frames::callable(n) {
            // A parameter can shadow the result even in a one-line callback.
            let mut params = HashSet::new();
            if let Some(node) = n
                .child_by_field_name("parameters")
                .or_else(|| n.child_by_field_name("parameter"))
                .or_else(|| n.child_by_field_name("type").filter(|_| closure))
            {
                frames::bound_names(node, bytes, &mut params);
            }
            if params.is_disjoint(captured) {
                let body = n.child_by_field_name("body").or_else(|| {
                    let mut cursor = n.walk();
                    let child = n
                        .named_children(&mut cursor)
                        .take(16)
                        .find(|c| closure && c.kind() == "statements");
                    child
                });
                if let Some(body) = body {
                    if matches!(
                        body.kind(),
                        "block" | "statement_block" | "compound_statement" | "statements"
                    ) {
                        if !blocks || n.child_by_field_name("name").is_some() {
                            continue;
                        }
                        let mut visible = captured.clone();
                        invalidate_with_limit(body, bytes, &mut visible, 1024);
                        if visible != *captured {
                            continue;
                        }
                    }
                    todo.push(body);
                }
            }
            continue;
        }
        if n.named_child_count() > 64 {
            continue;
        }
        let mut cursor = n.walk();
        todo.extend(n.named_children(&mut cursor));
    }
}
