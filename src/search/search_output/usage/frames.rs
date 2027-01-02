//! Lexical context for explicit named-caller previews.
use super::*;

pub(super) fn callable(node: Node) -> bool {
    is_function(node.kind()) || callback(node)
}

// Only walk through transparent parentheses. Binding the closure to
// a variable, even a local one, gives it a separate lexical owner.
fn inline(mut node: Node) -> bool {
    for _ in 0..8 {
        let Some(parent) = node.parent() else {
            return false;
        };
        match parent.kind() {
            "arguments" | "argument_list" | "argument" | "value_argument" | "call_suffix" => {
                return true
            }
            "call_expression" | "call" => {
                return parent.child_by_field_name("function") == Some(node)
            }
            "parenthesized_expression" => node = parent,
            _ => return false,
        }
    }
    false
}

// Callback context belongs to the enclosing source, not necessarily
// to the same execution. Declared functions and stored closures are
// separate scopes, even if they have no name in the tree.
pub(super) fn enclosing_owner(call: Node) -> Option<Node> {
    std::iter::successors(call.parent(), |n| n.parent())
        .take(64)
        .find(|n| boundary(*n))
}

fn callback(n: Node) -> bool {
    matches!(
        n.kind(),
        "arrow_function"
            | "func_literal"
            | "function_expression"
            | "closure_expression"
            | "lambda"
            | "lambda_expression"
            | "lambda_literal"
            | "anonymous_function"
    )
}

pub(super) fn boundary(n: Node) -> bool {
    callable(n) && !(callback(n) && n.child_by_field_name("name").is_none() && inline(n))
}

// Collect declared names, ignoring type annotations, default values
// and property keys in destructuring patterns.
pub(super) fn bound_names<'a>(pattern: Node, bytes: &'a [u8], names: &mut HashSet<&'a str>) {
    let mut todo = vec![pattern];
    for _ in 0..128 {
        let Some(n) = todo.pop() else { break };
        match n.kind() {
            "identifier"
            | "variable_name"
            | "simple_identifier"
            | "shorthand_property_identifier_pattern" => {
                if let Ok(name) = n.utf8_text(bytes) {
                    names.insert(name);
                }
            }
            "pair_pattern" => todo.extend(n.child_by_field_name("value")),
            "assignment_pattern" | "object_assignment_pattern" => {
                todo.extend(n.child_by_field_name("left"))
            }
            "type_annotation" | "type_identifier" | "default_value" => {}
            _ => {
                let mut cursor = n.walk();
                todo.extend(n.named_children(&mut cursor).take(64).filter(|child| {
                    Some(*child) != n.child_by_field_name("value")
                        && Some(*child) != n.child_by_field_name("type")
                }));
            }
        }
    }
}

// Look for an immediate effect or a guard that joins an earlier
// operation. A result declared by this statement or an intervening
// statement cannot be evidence for a previous binding of that name.
fn later_inputs<'a>(child: Node, bytes: &'a [u8], needed: &mut HashSet<&'a str>) {
    let mut local = HashSet::new();
    let mut before = child;
    for next in
        std::iter::successors(child.next_named_sibling(), |item| item.next_named_sibling()).take(4)
    {
        if let Some(id) = binding(before) {
            bound_names(id, bytes, &mut local);
        }
        before = next;
        let stmt = statement(next);
        if is_exit(stmt) {
            break;
        }
        let input = if is_guard(stmt.kind()) {
            guard_input(stmt)
        } else if matches!(
            stmt.kind(),
            "call_expression" | "call" | "method_invocation"
        ) {
            Some(stmt)
        } else {
            None
        };
        if let Some(test) = input.filter(|t| t.byte_range().len() <= 512) {
            let mut names = HashSet::new();
            local_reads(test, bytes, &mut names);
            needed.extend(names.difference(&local).copied());
        }
    }
}

// Walk outwards along the actual path to the call. Only inspect earlier
// statements in those blocks. Cross an inline callback at its parameter
// list, dropping shadowed locals before considering outer declarations.
pub(super) fn capture_inputs(
    owner: Node,
    call: Node,
    bytes: &[u8],
    rows: &mut HashSet<usize>,
) -> bool {
    let path = std::iter::successors(Some(call), |n| n.parent())
        .take(64)
        .take_while(|n| *n != owner);
    let mut needed = HashSet::new();
    let mut nested = false;
    for n in path.clone().filter(|n| callable(*n)) {
        nested = true;
        rows.extend([n.start_position().row + 1, end_line(n)]);
    }
    if !nested && end_line(owner) <= owner.start_position().row + 32 {
        return false;
    }
    let mut receivers = HashSet::new();
    // A declaration in a sibling branch or after the call can hide an
    // outer name. Seed from the call and its guards, not the whole body.
    local_reads(call, bytes, &mut needed);
    for guard in path
        .clone()
        .filter(|n| is_guard(n.kind()) || n.kind() == "if_expression")
    {
        if guard_input(guard).is_some_and(|test| test.byte_range().contains(&call.start_byte()))
            && end_line(guard) <= guard.start_position().row + 10
        {
            // A short alternative can consume a different capture. Only
            // follow a name out of it if no local write makes it ambiguous.
            let mut reads = HashSet::new();
            local_reads(guard, bytes, &mut reads);
            invalidate(guard, bytes, &mut reads);
            needed.extend(reads);
        } else if let Some(test) = guard_input(guard) {
            local_reads(test, bytes, &mut needed);
        }
    }
    let mut budget = 512;
    for child in path {
        let bound = links::scope_bindings(child, bytes);
        if !bound.is_empty() {
            needed.retain(|name| !bound.contains(name));
            receivers.retain(|name| !bound.contains(name));
            // The scrutinee is evaluated outside the pattern's scope,
            // including when a match arm reuses its name.
            let guard = if child.kind() == "match_arm" {
                child.parent().and_then(|block| block.parent())
            } else {
                Some(child)
            };
            if let Some(expr) = guard.and_then(guard_input) {
                let rhs = if expr.kind() == "let_condition" {
                    expr.child_by_field_name("value")
                } else {
                    Some(expr)
                };
                if let Some(input) = rhs {
                    local_reads(input, bytes, &mut needed);
                }
            }
        }
        if callable(child) {
            if let Some(params) = child
                .child_by_field_name("parameters")
                .or_else(|| child.child_by_field_name("parameter"))
            {
                let mut bound = HashSet::new();
                bound_names(params, bytes, &mut bound);
                needed.retain(|name| !bound.contains(name));
                receivers.retain(|name| !bound.contains(name));
            }
            // Track a local helper accepting this callback, stopping at
            // a nearer declaration. A method receiver is not a local.
            if let Some(host) = child
                .parent()
                .and_then(|args| args.parent())
                .and_then(|invocation| invocation.child_by_field_name("function"))
                .filter(|id| id.kind() == "identifier")
                .and_then(|id| id.utf8_text(bytes).ok())
            {
                needed.insert(host);
            }
        }
        if !child.parent().is_some_and(|block| {
            matches!(
                block.kind(),
                "block"
                    | "statement_block"
                    | "statement_list"
                    | "compound_statement"
                    | "body_statement"
            )
        }) {
            continue;
        }
        later_inputs(child, bytes, &mut needed);
        links::consumers(child, bytes, &mut receivers, rows);
        needed.extend(receivers.iter().copied());
        for item in std::iter::successors(child.prev_named_sibling(), |n| n.prev_named_sibling()) {
            if budget == 0 || needed.len() > 128 {
                return nested;
            }
            budget -= 1;
            let lo = item.start_position().row + 1;
            let hi = end_line(item);
            if callable(item) {
                if owner_label(item, bytes).is_some_and(|name| needed.remove(name)) && hi < lo + 16
                {
                    rows.extend(lo..=hi);
                }
                continue;
            }
            if nested && early_exit_guard(item) && hi < lo + 10 {
                rows.extend(lo..=hi);
                continue;
            }
            if is_guard(statement(item).kind()) {
                if hi > lo + 32 {
                    links::earlier_writes(statement(item), bytes, &mut needed, rows);
                    continue;
                }
                let mut branch = needed.clone();
                let mut group = HashSet::new();
                if branch_writes(item, bytes, &mut branch, &needed, &mut group, BRANCH_DEPTH)
                    && group.len() <= 16
                {
                    rows.extend(group);
                    needed.extend(branch);
                }
                continue;
            }
            let Some(id) = binding(item).or_else(|| mutation_target(item, bytes)) else {
                continue;
            };
            let mut bound = HashSet::new();
            if !matches!(
                id.kind(),
                "member_expression"
                    | "field_expression"
                    | "field_access"
                    | "selector_expression"
                    | "attribute"
            ) {
                bound_names(id, bytes, &mut bound);
            }
            if let Ok(name) = id.utf8_text(bytes) {
                bound.insert(name);
            }
            let guarded = item
                .child_by_field_name("value")
                .is_some_and(|n| is_guard(n.kind()) || n.kind() == "match_expression");
            if bound.is_disjoint(&needed) {
                continue;
            }
            if matches!(
                item.kind(),
                "lexical_declaration"
                    | "variable_declaration"
                    | "let_declaration"
                    | "short_var_declaration"
                    | "var_declaration"
                    | "local_variable_declaration"
                    | "declaration"
            ) {
                needed.retain(|name| !bound.contains(name));
                receivers.retain(|name| !bound.contains(name));
            }
            let limit = if guarded { 20 } else { 8 };
            if hi < lo + limit {
                rows.extend(lo..=hi);
                local_reads(item, bytes, &mut needed);
            }
        }
    }
    nested
}

// A nearby value selected by a branch can feed a later call through
// another local. Include a short initializer if the value is actually
// read before or at the call, stopping at a replacement.
pub(super) fn feeds_call(branch: Node, call: Node, bytes: &[u8]) -> bool {
    let Some(item) = branch
        .parent()
        .filter(|p| p.child_by_field_name("value") == Some(branch))
    else {
        return false;
    };
    let Some(name) = binding(item)
        .filter(|n| n.kind() == "identifier")
        .and_then(|n| n.utf8_text(bytes).ok())
    else {
        return false;
    };
    for next in std::iter::successors(item.next_named_sibling(), |n| n.next_named_sibling()).take(8)
    {
        if next.start_byte() > call.start_byte() || next.byte_range().len() > 4096 {
            break;
        }
        let mut reads = HashSet::new();
        local_reads(next, bytes, &mut reads);
        if reads.contains(name) {
            return true;
        }
        if binding(next).and_then(|id| id.utf8_text(bytes).ok()) == Some(name)
            || is_exit(statement(next))
        {
            break;
        }
    }
    false
}

// Recover the immediate use of a result that crosses a branch or a
// callback boundary. Restrict selection to syntax inside that statement.
pub(super) fn supplemental(scope: Node, call: Node, src: &OutlineSource) -> HashSet<usize> {
    let mut extra = HashSet::new();
    let bytes = src.text.as_bytes();
    let mut nested = false;
    let mut arm_seen = false;
    for n in std::iter::successors(call.parent(), |n| n.parent())
        .take(64)
        .take_while(|n| *n != scope)
    {
        // A short arm explains which invocation runs, including when
        // several calls belong to different arms of one large function.
        if !arm_seen
            && matches!(
                n.kind(),
                "match_arm"
                    | "switch_case"
                    | "switch_default"
                    | "case_clause"
                    | "case_statement"
                    | "expression_case"
            )
        {
            arm_seen = true;
            let lo = n.start_position().row + 1;
            let hi = end_line(n);
            if hi < lo + 28 && !n.has_error() {
                extra.extend(lo..=hi);
            }
        }
        if callable(n) {
            nested = true;
            // Keep a short callback together.
            let lo = n.start_position().row + 1;
            let hi = end_line(n);
            if hi < lo + 32 && n.byte_range().len() <= 4096 && !n.has_error() {
                extra.extend(lo..=hi);
            }
        }
        let Some(lhs) = binding(n).filter(|id| id.kind() == "identifier") else {
            continue;
        };
        let Ok(name) = lhs.utf8_text(bytes) else {
            continue;
        };
        let Some(next) =
            std::iter::successors(n.next_named_sibling(), |next| next.next_named_sibling())
                .take(4)
                .find(|item| !is_comment_node(item))
                .map(statement)
        else {
            continue;
        };
        if next.byte_range().len() > 12288
            || next.has_error()
            || (!nested && next.kind() != "match_expression")
        {
            continue;
        }
        let mut names = HashSet::new();
        local_reads(next, bytes, &mut names);
        if !names.contains(name) {
            continue;
        }
        let lo = next.start_position().row + 1;
        let hi = end_line(next);
        if nested && hi < lo + 24 {
            extra.extend(lo..=hi);
        } else if next.kind() == "match_expression"
            && next
                .child_by_field_name("value")
                .and_then(|id| id.utf8_text(bytes).ok())
                == Some(name)
        {
            let Some(body) = next.child_by_field_name("body") else {
                continue;
            };
            extra.insert(lo);
            let mut cursor = body.walk();
            for arm in body
                .named_children(&mut cursor)
                .take(8)
                .filter(|arm| arm.kind() == "match_arm")
            {
                extra.insert(arm.start_position().row + 1);
                let Some(block) = arm.child_by_field_name("value") else {
                    continue;
                };
                let mut child = block.walk();
                for item in block.named_children(&mut child).take(64) {
                    let row = item.start_position().row + 1;
                    if binding(item).is_some() && end_line(item) < row + 6 {
                        extra.extend(row..=end_line(item));
                    } else if item.kind() == "call_expression" {
                        extra.extend(row..=end_line(item).min(row + 5));
                    }
                }
            }
        }
    }
    extra
}
