//! Recover short JS/TS module initializers read by a shown function.
//! A conditional store in that function need not introduce a local binding.
use super::*;
use support::{range, text, unwrap_declaration};

fn scalar(n: Node) -> bool {
    matches!(n.kind(), "true" | "false" | "null" | "number" | "string")
}

// Each arm of this one adjacent if/else chain must do exactly one thing:
// assign a literal to the declared variable. Keep its conditions intact.
fn stores<'t>(guard: Node<'t>, name: &str, src: &str, known: &mut Vec<Node<'t>>) -> Option<()> {
    let mut arms = vec![guard];
    while let Some(n) = arms.pop() {
        match n.kind() {
            "if_statement" => {
                arms.push(n.child_by_field_name("consequence")?);
                arms.extend(n.child_by_field_name("alternative"));
            }
            "else_clause" | "statement_block" if n.named_child_count() == 1 => {
                arms.push(n.named_child(0)?);
            }
            "expression_statement" => {
                let write = unwrap_declaration(n);
                let lhs = write.child_by_field_name("left")?;
                if write.kind() != "assignment_expression"
                    || text(lhs, src) != name
                    || !scalar(write.child_by_field_name("right")?)
                {
                    return None;
                }
                known.push(lhs);
            }
            _ => return None,
        }
    }
    Some(())
}

fn reader(n: Node) -> Option<Node> {
    std::iter::successors(n.parent(), |p| p.parent()).find(|p| is_function(p.kind()))
}

pub(super) fn spans(src: &OutlineSource<'_>, shown: &HashSet<usize>) -> Vec<(usize, usize)> {
    let root = src.tree.as_ref().unwrap().root_node();
    if root.kind() != "program" {
        return vec![];
    }
    let s = src.text;
    let mut funcs = HashMap::new();
    let mut cursor = root.walk();
    for stmt in root.named_children(&mut cursor) {
        let item = unwrap_declaration(stmt);
        let f = item.child_by_field_name("value").unwrap_or(item);
        if is_function(f.kind()) && shown.contains(&range(f).0) {
            if let Some(id) = function_name(f) {
                funcs.insert(text(id, s), f);
            }
        }
    }
    if funcs.is_empty() {
        return vec![];
    }
    let mut uses = HashMap::<_, Vec<_>>::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if matches!(
            n.kind(),
            "identifier"
                | "shorthand_property_identifier_pattern"
                | "shorthand_property_identifier"
        ) {
            uses.entry(text(n, s)).or_default().push(n);
        }
        stack.extend(n.named_children(&mut cursor));
    }
    let candidate = |stmt: Node| {
        let item = unwrap_declaration(stmt);
        let mut known = Vec::new();
        if item.kind() != "variable_declarator" || stmt.child(0)?.kind() != "let" {
            return None;
        }
        let id = item.child_by_field_name("name")?;
        let end = stmt.next_named_sibling()?;
        if id.kind() != "identifier"
            || end.kind() != "if_statement"
            || item
                .child_by_field_name("value")
                .is_some_and(|v| !scalar(v))
            || !isolated(end, s)
        {
            return None;
        }
        stores(end, text(id, s), s, &mut known)?;
        let span = (range(stmt).0, range(end).1);
        if span.1 - span.0 >= 18
            || !isolated(stmt, s)
            || (span.0..=span.1).all(|i| shown.contains(&i))
            || end.end_byte() - stmt.start_byte() > 800
            || src
                .lines
                .get(span.0 - 1..span.1)?
                .iter()
                .any(|l| l.len() > 260)
        {
            return None;
        }
        // Require every other occurrence to be explained. A second binding,
        // destructuring or hidden store leaves the history uncertain.
        let name = text(id, s);
        let mut owner = None;
        let mut read = false;
        for &site in uses.get(name)? {
            if site == id || known.contains(&site) {
                continue;
            }
            let f = reader(site)?;
            if owner.replace(f).is_some_and(|old| old != f)
                || funcs.get(text(function_name(f)?, s)) != Some(&f)
                || !(range(site).0..=range(site).1).all(|i| shown.contains(&i))
            {
                return None;
            }
            let p = site.parent()?;
            match p.kind() {
                "arguments" | "binary_expression" | "ternary_expression" | "return_statement" => {
                    read = true
                }
                "variable_declarator" if p.child_by_field_name("value") == Some(site) => {
                    read = true
                }
                "assignment_expression" if p.child_by_field_name("left") == Some(site) => {
                    let statement = p.parent()?;
                    let block = statement.parent()?;
                    let guard = block.parent()?;
                    if statement.kind() != "expression_statement"
                        || block.kind() != "statement_block"
                        || guard.kind() != "if_statement"
                        || !shown.contains(&range(guard).0)
                    {
                        return None;
                    }
                }
                _ => return None,
            }
        }
        read.then_some(span)
    };
    // Leave multiple independent initializers to explicit follow-up reads.
    let mut c = root.walk();
    let mut matches = root.named_children(&mut c).filter_map(candidate);
    let first = matches.next();
    first
        .filter(|_| matches.next().is_none())
        .into_iter()
        .collect()
}
