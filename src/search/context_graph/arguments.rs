//! A visible invocation can hide all the behavior supplied by its caller.
//! Follow a direct local callback argument only across one statement boundary.
use super::source::{words, Dispatch, File, Names};
use crate::search::{
    search_output::{binding, completion::isolated, continuity::callable},
    support::{range, references, text},
};
use std::collections::HashSet;
use tree_sitter::Node;

// Only accept callbacks passed directly or stored in a literal. A callback
// somewhere in a factory call says nothing about what the factory returns.
fn callback(value: Node) -> bool {
    if value.kind() == "expression_list" {
        return value.named_child_count() == 1 && value.named_child(0).is_some_and(callback);
    }
    if callable(value.kind()) {
        return true;
    }
    let fields = value.child_by_field_name("body").unwrap_or(value);
    matches!(
        fields.kind(),
        "object" | "dictionary" | "literal_value" | "field_initializer_list"
    ) && fields.named_children(&mut fields.walk()).any(|field| {
        field.kind() == "method_definition"
            || field.child_by_field_name("value").is_some_and(|v| {
                callable(v.kind())
                    || v.kind() == "literal_element"
                        && v.named_child(0).is_some_and(|n| callable(n.kind()))
            })
    })
}

fn declaration<'t>(call: Node<'t>, src: &str, visible: &HashSet<usize>) -> Option<Node<'t>> {
    let target = call.child_by_field_name("function")?;
    let args = call.child_by_field_name("arguments")?;
    let mut stmt = call;
    while let Some(parent) = stmt.parent().filter(|p| {
        matches!(
            p.kind(),
            "arguments"
                | "argument_list"
                | "call_expression"
                | "call"
                | "expression_list"
                | "expression_statement"
                | "return_statement"
                | "return_expression"
        )
    }) {
        stmt = parent;
    }
    let body = stmt.parent()?;
    let caller = body.parent()?;
    if !matches!(body.kind(), "statement_block" | "block")
        || !callable(caller.kind())
        || !visible.contains(&range(caller).0)
        || caller.descendant_count() > 4096
        || !(range(stmt).0..=range(stmt).1).all(|i| visible.contains(&i))
    {
        return None;
    }
    let decl = stmt.prev_named_sibling()?;
    let (lo, hi) = range(decl);
    if hi - lo >= 48 || !isolated(decl, src) {
        return None;
    }
    let mut pending = vec![decl];
    let mut found = None;
    let mut siblings = Vec::new();
    while let Some(n) = pending.pop() {
        match n.kind() {
            "var_declaration"
            | "var_spec_list"
            | "lexical_declaration"
            | "variable_declaration"
            | "expression_statement" => {
                pending.extend(n.named_children(&mut n.walk()));
                continue;
            }
            "var_spec"
            | "variable_declarator"
            | "short_var_declaration"
            | "let_declaration"
            | "assignment" => {}
            _ => return None,
        }
        let mut id = binding(n)?;
        if id.kind() == "expression_list" && id.named_child_count() == 1 {
            id = id.named_child(0)?;
        }
        if id.kind() != "identifier" || n.children_by_field_name("name", &mut n.walk()).count() > 1
        {
            return None;
        }
        let name = text(id, src);
        if !args
            .named_children(&mut args.walk())
            .any(|a| a.kind() == "identifier" && text(a, src) == name)
        {
            let (a, b) = range(n);
            if !(a..=b).all(|i| visible.contains(&i)) {
                // Do not buy an unrelated initializer with the callback.
                if siblings.len() >= 4 || n.child_by_field_name("value").is_some() {
                    return None;
                }
                siblings.push(name);
            }
            continue;
        }
        let value = n
            .child_by_field_name("value")
            .or_else(|| n.child_by_field_name("right"))?;
        if !callback(value) || found.replace((name, value)).is_some() {
            return None;
        }
    }
    // Two occurrences must be the declaration and its argument. Decline
    // aliases, earlier uses, other initializers and captured assignments.
    let (name, value) = found?;
    if name == "_"
        || words(text(caller, src)).filter(|&s| s == name).count() != 2
        || siblings
            .iter()
            .any(|&id| !words(text(value, src)).any(|s| s == id))
        || references(caller, src, None).get(&(text(target, src), false)) != Some(&true)
    {
        return None;
    }
    Some(decl)
}

pub(super) fn helpers(
    src: &str,
    f: &File,
    keys: &Names,
    visible: &HashSet<usize>,
    printed: &HashSet<usize>,
) -> Option<Vec<usize>> {
    if !f.calls.iter().any(|(line, calls)| {
        visible.contains(&(line + 1))
            && calls
                .iter()
                .any(|(name, d)| keys.contains(name) && matches!(d, Dispatch::Lexical))
    }) {
        return None;
    }
    let root = f.opening_tree.as_ref()?.root_node();
    let mut found = None;
    let mut pending = vec![root];
    let mut remaining = 8usize;
    while let Some(n) = pending.pop() {
        if matches!(n.kind(), "call" | "call_expression")
            && visible.contains(&range(n).0)
            && n.child_by_field_name("function")
                .is_some_and(|id| id.kind() == "identifier" && keys.contains(text(id, src)))
        {
            remaining = remaining.checked_sub(1)?;
            if let Some(decl) = declaration(n, src, visible) {
                if found.replace(decl).is_some() {
                    return None;
                }
            }
        }
        pending.extend(n.named_children(&mut n.walk()));
    }
    let (lo, hi) = range(found?);
    let rows: Vec<_> = (lo..=hi)
        .filter(|i| f.visible[i - 1] && !visible.contains(i) && !printed.contains(i))
        .collect();
    (!rows.is_empty()).then_some(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn extra(file: &str, src: &str, rows: &[usize]) -> Option<Vec<usize>> {
        let path = Path::new(file);
        let keys = Names::from(["collect".into(), "publish".into()]);
        let file = super::super::source::analyze(path, file.into(), src, &keys, None)?;
        let visible = rows.iter().copied().collect();
        helpers(src, &file, &keys, &visible, &visible)
    }

    #[test]
    fn grouped_callbacks_keep_their_declaration_and_skip_displayed_rows() {
        let src = "package records
func collect() {
    var (
        total int
        hooks = Hooks{
            Write: func(n int) { total += n },
        }
    )
    send(publish(hooks))
}";
        assert_eq!(
            extra("records.go", src, &[2, 4, 9]),
            Some(vec![3, 5, 6, 7, 8])
        );
        assert_eq!(extra("records.go", src, &[2, 4]), None);
    }

    #[test]
    fn require_a_direct_callback_argument_and_a_stable_local_binding() {
        let src = "function collect() {
    const config = {read: () => 1};
    return publish(config);
}";
        assert_eq!(extra("events.js", src, &[1, 3]), Some(vec![2]));
        for other in [
            src.replace("publish(config)", "other.publish(config)"),
            src.replace("publish(config)", "publish(config.read)"),
            src.replace("collect()", "collect(publish)"),
            src.replace("{read: () => 1}", "wrap(() => 1)"),
            src.replace("return publish", "config = other; return publish"),
            src.replace("config =", "unrelated ="),
        ] {
            assert_eq!(extra("events.js", &other, &[1, 3]), None, "{other}");
        }
    }
}
