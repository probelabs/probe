//! Context for uses of a requested operation. A matching invocation is
//! lexical evidence only. It cannot establish receiver or import identity.
use super::*;
use crate::search::search_output::{
    binding, identifiers, is_function, is_guard, mutation_target, statement,
};
use support::{range, text};

fn callee(node: Node) -> Option<Node> {
    if !matches!(
        node.kind(),
        "call" | "call_expression" | "method_invocation"
    ) {
        return None;
    }
    let fun = node
        .child_by_field_name("function")
        .or_else(|| node.child_by_field_name("name"))?;
    Some(
        ["field", "attribute", "property", "name"]
            .into_iter()
            .find_map(|key| fun.child_by_field_name(key))
            .unwrap_or(fun),
    )
}

// Long definitions intentionally have no cached call list. Inspect the
// matching declarations only, and exclude nested functions and callbacks.
fn invokes(d: &Candidate, name: &str) -> Option<bool> {
    if !d.code.contains(name) {
        return Some(false);
    }
    d.with_body(|body, src| {
        let mut stack = vec![body];
        let mut cursor = body.walk();
        for _ in 0..4096 {
            let Some(n) = stack.pop() else {
                return Some(false);
            };
            if is_function(n.kind()) || n.kind().contains("string") || n.kind().contains("comment")
            {
                continue;
            }
            if callee(n).is_some_and(|id| text(id, src) == name) {
                return Some(true);
            }
            if n.named_child_count() > 512 {
                return None;
            }
            stack.extend(n.named_children(&mut cursor));
        }
        None
    })
}

pub(super) fn outer<'a>(names: [&'a str; 2], docs: &[Candidate]) -> Option<&'a str> {
    // Check both directions before applying the specificity requirement.
    // A generic spelling can still be the reverse edge of a cycle. Unknown
    // (including a traversal limit) must never be treated as a negative.
    let mut calls = [false; 2];
    for (i, name) in names.iter().enumerate() {
        let mut defs = docs.iter().filter(|d| !d.test && d.name == *name);
        let first = defs.next()?;
        if first.ambiguous || defs.next().is_some() {
            return None;
        }
        calls[i] = invokes(first, names[1 - i])?;
    }
    let name = match calls {
        [true, false] => names[0],
        [false, true] => names[1],
        _ => return None,
    };
    (distinctive(name)
        || (name.starts_with(char::is_uppercase) && name.chars().any(|c| c.is_ascii_digit())))
    .then_some(name)
}

// Only follow a sole assignment to an existing variable beyond a Go
// case. A short declaration is local. The grammar inlines the list of
// statements, with the case value as the preceding named sibling.
fn enclosing_switch(stmt: Node) -> Option<Node> {
    if stmt.kind() != "assignment_statement" || stmt.next_named_sibling().is_some() {
        return None;
    }
    let case = stmt
        .parent()
        .filter(|p| matches!(p.kind(), "expression_case" | "default_case"))?;
    let switch = case
        .parent()
        .filter(|p| p.kind() == "expression_switch_statement")?;
    if switch.child_by_field_name("initializer").is_some() {
        return None;
    }
    // Earlier declarations can shadow the outer variable. Select only
    // simple identifiers, never a field, subscript or dereference.
    let lhs = binding(stmt)?;
    if stmt.prev_named_sibling() != case.child_by_field_name("value")
        || lhs.kind() != "expression_list"
        || !lhs
            .named_children(&mut lhs.walk())
            .all(|n| n.kind() == "identifier")
    {
        return None;
    }
    Some(switch)
}

fn block(n: Node) -> bool {
    matches!(
        n.kind(),
        "block"
            | "compound_statement"
            | "statement_block"
            | "statement_list"
            | "body_statement"
            | "case_statement"
            | "switch_case"
            | "switch_default"
            | "default_case"
            | "expression_case"
            | "type_case"
    )
}

fn small(n: Node, max: usize) -> bool {
    let (lo, hi) = range(n);
    hi - lo < max && n.byte_range().len() <= 800 && !n.has_error()
}

fn include(n: Node, rows: &mut HashSet<usize>) {
    let (lo, hi) = range(n);
    rows.extend(lo..=hi);
}

fn assigned<'a>(n: Node, src: &'a str) -> HashSet<&'a str> {
    let mut names = HashSet::new();
    if let Some(lhs) = binding(n) {
        if matches!(
            lhs.kind(),
            "expression_list"
                | "pattern_list"
                | "tuple_pattern"
                | "array_pattern"
                | "identifier"
                | "variable_name"
        ) {
            identifiers(lhs, src.as_bytes(), &mut names);
            names.remove("_");
        }
    }
    names
}

// A guard can contain a large alternative or loop. Keep just its
// first complete statement if the full consequence exceeds the limit.
fn guarded_use<'a>(
    node: Node,
    src: &'a str,
    outputs: &HashSet<&'a str>,
) -> Option<std::ops::RangeInclusive<usize>> {
    let n = statement(node);
    let test = n
        .child_by_field_name("condition")
        .filter(|t| small(*t, 2))?;
    let mut used = HashSet::new();
    identifiers(test, src.as_bytes(), &mut used);
    if used.is_disjoint(outputs) {
        return None;
    }
    let body = n
        .child_by_field_name("consequence")
        .or_else(|| n.child_by_field_name("body"))?;
    let last = if small(body, 7) {
        body
    } else {
        body.named_child(0).filter(|n| small(*n, 3))?
    };
    let lo = range(n).0;
    let hi = range(last).1;
    (hi.saturating_sub(lo) < 8).then_some(lo..=hi)
}

fn consumer<'a>(
    stmt: Node,
    src: &'a str,
    mut outputs: HashSet<&'a str>,
    rows: &mut HashSet<usize>,
) {
    if outputs.is_empty() {
        return;
    }
    let mut next = stmt.next_named_sibling();
    for _ in 0..5 {
        let Some(n) = next else { break };
        next = n.next_named_sibling();
        if is_function(n.kind()) {
            break;
        }
        if !small(n, 7) {
            if let Some(span) = guarded_use(n, src, &outputs) {
                rows.extend(span);
            }
            break;
        }
        if n.kind().contains("comment") {
            continue;
        }
        let mut reads = HashSet::new();
        identifiers(n, src.as_bytes(), &mut reads);
        if !reads.is_disjoint(&outputs) {
            include(n, rows);
            // Keep paired updates to one destination together, e.g. a
            // key appended to a record immediately before its value.
            if let Some(prev) = n
                .prev_named_sibling()
                .filter(|p| *p != stmt && small(*p, 2))
            {
                let owner = |node| {
                    let id = mutation_target(node, src.as_bytes())?;
                    // For member writes the destination is the enclosing
                    // object. Keep the enclosing expression for indices.
                    let target = match id.kind() {
                        "attribute"
                        | "field_expression"
                        | "member_expression"
                        | "selector_expression"
                        | "field_access" => id.named_child(0)?,
                        _ => id,
                    };
                    Some(text(target, src))
                };
                if owner(n).is_some_and(|id| owner(prev) == Some(id)) {
                    include(prev, rows);
                }
            }
            outputs.retain(|name| !reads.contains(name));
        }
        for key in assigned(n, src) {
            outputs.remove(key);
        }
        if outputs.is_empty()
            || matches!(
                statement(n).kind(),
                "return_statement"
                    | "return_expression"
                    | "throw_statement"
                    | "break_statement"
                    | "continue_statement"
            )
        {
            break;
        }
    }
}

// Inspect lexical siblings along the path from a call to its function.
// Do not walk into other arms looking for a similarly named assignment.
fn context(call: Node, src: &str) -> Option<HashSet<usize>> {
    let mut rows = HashSet::new();
    let mut inputs = HashSet::new();
    let mut mutable = HashSet::new();
    if let Some(args) = call.child_by_field_name("arguments") {
        identifiers(args, src.as_bytes(), &mut inputs);
        for arg in args.named_children(&mut args.walk()) {
            if arg.kind() == "reference_expression"
                && arg.child_by_field_name("value").is_some()
                && arg
                    .children(&mut arg.walk())
                    .any(|n| n.kind() == "mutable_specifier")
            {
                identifiers(arg, src.as_bytes(), &mut mutable);
            }
        }
    }
    let mut anchored = false;
    let mut destination = None;
    let mut node = call;
    for _ in 0..20 {
        let parent = node.parent()?;
        if is_function(parent.kind()) {
            break;
        }
        if matches!(
            node.kind(),
            "for_statement"
                | "for_expression"
                | "for_in_statement"
                | "while_statement"
                | "while_expression"
                | "catch_clause"
                | "match_arm"
        ) {
            inputs.clear();
        }
        if matches!(
            node.kind(),
            "expression_case" | "default_case" | "switch_case" | "match_arm"
        ) {
            rows.insert(range(node).0);
        }
        if block(parent) {
            if !anchored && small(node, 7) {
                include(node, &mut rows);
                let mut outputs = assigned(node, src);
                destination = enclosing_switch(node).map(|switch| (switch, outputs.clone()));
                outputs.extend(mutable.drain());
                consumer(node, src, outputs, &mut rows);
                anchored = true;
            } else if node.kind() == "let_declaration" && small(node, 7) {
                include(node, &mut rows);
                consumer(node, src, assigned(node, src), &mut rows);
            } else if node.kind() == "expression_switch_statement" {
                rows.insert(range(node).0);
                if let Some((_, outputs)) = destination.take().filter(|(switch, _)| *switch == node)
                {
                    consumer(node, src, outputs, &mut rows);
                }
            } else if is_guard(node.kind())
                && call
                    .start_position()
                    .row
                    .saturating_sub(node.start_position().row)
                    < 16
            {
                rows.insert(range(node).0);
            }
            let mut prev = node.prev_named_sibling();
            for _ in 0..10 {
                if inputs.is_empty() {
                    break;
                }
                let Some(n) = prev else { break };
                prev = n.prev_named_sibling();
                if call
                    .start_position()
                    .row
                    .saturating_sub(n.start_position().row)
                    > 32
                {
                    break;
                }
                // Recover short conditional transforms of arguments. A
                // conditional write does not kill the preceding definition.
                if small(n, 4) && matches!(n.kind(), "if_statement" | "if_expression") {
                    if let Some(body) = n
                        .child_by_field_name("consequence")
                        .or_else(|| n.child_by_field_name("body"))
                    {
                        if body
                            .named_children(&mut body.walk())
                            .any(|item| !assigned(item, src).is_disjoint(&inputs))
                        {
                            include(n, &mut rows);
                        }
                    }
                }
                let writes = assigned(n, src);
                if !writes.is_disjoint(&inputs) {
                    if small(n, 4) {
                        include(n, &mut rows);
                    }
                    inputs.retain(|key| !writes.contains(key));
                }
            }
        }
        node = parent;
    }
    (anchored && rows.len() <= 16).then_some(rows)
}

pub(super) fn collect(
    node: Node,
    source: &str,
    name: &str,
    sites: &mut Vec<(usize, HashSet<usize>)>,
) {
    if sites.len() >= 8 {
        return;
    }
    let Some(id) = callee(node) else { return };
    if !small(node, 6) {
        return;
    }
    if text(id, source) != name {
        return;
    }
    if let Some(rows) = context(node, source) {
        sites.push((range(id).0, rows));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selected<'a>(lang: &str, source: &'a str, name: &str) -> Vec<&'a str> {
        let tree = get_or_parse_tree_pooled(&format!("case.{lang}"), source, lang).unwrap();
        let root = tree.root_node();
        assert!(!root.has_error(), "{}", root.to_sexp());
        let mut sites = Vec::new();
        let mut stack = vec![root];
        while let Some(n) = stack.pop() {
            collect(n, source, name, &mut sites);
            stack.extend(n.named_children(&mut n.walk()));
        }
        let [(_, rows)] = sites.as_slice() else {
            panic!("{sites:?}")
        };
        source
            .lines()
            .enumerate()
            .filter_map(|(i, row)| rows.contains(&(i + 1)).then_some(row.trim()))
            .collect()
    }

    #[test]
    fn follow_multiple_outputs_around_an_early_exit() {
        let src = r#"package demo
func save(r Record) error {
    raw := r.Text
    item, err := parseEntry(raw)
    if err != nil {
        return err
    }
    refresh()
    r.Data = item
    return nil
}"#;
        let lines = selected("go", src, "parseEntry");
        assert!(
            lines.contains(&"raw := r.Text")
                && lines.contains(&"return err")
                && lines.contains(&"r.Data = item"),
            "{lines:?}"
        );
        assert!(!lines.contains(&"refresh()"));
    }

    #[test]
    fn rust_mutable_argument_can_feed_the_return() {
        let src = "fn get() {\n let mut item = load();\n queue::update_entry(&mut item)?;\n return Some(item);\n}";
        let lines = selected("rs", src, "update_entry");
        assert!(
            lines.contains(&"let mut item = load();") && lines.contains(&"return Some(item);"),
            "{lines:?}"
        );
    }

    #[test]
    fn stop_at_loop_binding_and_oversized_assignment() {
        for body in ["for payload in batch:\n        send_packet(payload)", "payload = build(\n        one,\n        two,\n        three,\n        four,\n    )\n    send_packet(payload)"] {
            let src=format!("def emit(batch):\n    payload = stale()\n    {body}\n");
            let lines=selected("py",&src,"send_packet");
            assert!(!lines.contains(&"payload = stale()"),"{lines:?}");
        }
    }

    #[test]
    fn qualified_call_result_controls_a_larger_branch() {
        let src="fn collect() {\n let n = if ready {\n    ops::fill_entries()\n } else {\n    0\n };\n if n > 0 {\n    let item = first(n);\n    for i in 1..n {\n        handle(item, i);\n    }\n    finish();\n } else {\n    wait();\n }\n}";
        let rows = selected("rs", src, "fill_entries");
        assert!(
            rows.contains(&"let item = first(n);") && !rows.contains(&"wait();"),
            "{rows:?}"
        );
    }

    #[test]
    fn keep_paired_writes_to_a_single_object() {
        let src = "package demo\nfunc put(k string) {\n v := readRecord(k)\n row.Key = k\n row.Value = v\n}";
        let rows = selected("go", src, "readRecord");
        assert!(
            rows.contains(&"row.Key = k") && rows.contains(&"row.Value = v"),
            "{rows:?}"
        );
    }

    #[test]
    fn switch_branch_reaches_the_return_without_its_siblings() {
        let src="package demo\nfunc load(v int) int {\n switch typ {\n case Manual:\n    v = parseRecord(v)\n case Other:\n    v = fill(v)\n }\n return v\n}";
        let rows = selected("go", src, "parseRecord");
        assert!(
            rows.contains(&"case Manual:")
                && rows.contains(&"return v")
                && !rows.contains(&"v = fill(v)"),
            "{rows:?}"
        );
    }

    #[test]
    fn do_not_forward_overwritten_or_case_local_variables() {
        for body in [
            "v = parseRecord(v)\n    v = other()",
            "v := parseRecord(v)",
            "if ok { v = parseRecord(v) }",
            "var v int\n    v = parseRecord(v)",
        ] {
            let src = format!("package demo\nfunc load(v int) int {{\n switch typ {{\n case Manual:\n    {body}\n }}\n return v\n}}");
            let rows = selected("go", &src, "parseRecord");
            assert!(!rows.contains(&"return v"), "{body}: {rows:?}");
        }
    }

    #[test]
    fn result_reassignment_kills_later_uses() {
        let src="function dispatch(raw) {\n    let value = parseEntry(raw);\n    value = other();\n    emit(value);\n}";
        assert_eq!(
            selected("js", src, "parseEntry"),
            ["let value = parseEntry(raw);"]
        );
    }
}
