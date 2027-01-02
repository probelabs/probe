//! A direct Rust declaration can be useful even when dispatch is unknown.
use super::super::{
    instantiation,
    related::{commonjs::named, unconditional},
    support::text,
};
use super::{owner_context, Candidate, HashSet};
use tree_sitter::Node;

fn declares(node: Node, src: &str, name: &str) -> bool {
    node.child_by_field_name("name")
        .is_some_and(|n| text(n, src).trim_start_matches("r#") == name)
}

pub(super) fn inherent<'a>(matches: &[&'a Candidate]) -> Option<&'a Candidate> {
    let first = *matches.first()?;
    if first.path.extension()? != "rs" || !(2..=4).contains(&matches.len()) {
        return None;
    }
    let (src, tree) = first.snapshot()?;
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }
    let mentions_owner = |n| {
        text(n, src)
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .any(|id| id == first.owner)
    };

    // Ranking can omit a test-only impl or one nested in another item.
    // Account for every declaration in the same tree, including raw names.
    let mut declared = false;
    let mut inherent = None;
    let mut receiver = None;
    let mut traits = HashSet::new();
    let mut pending = matches.to_vec();
    let mut todo = vec![root];
    let mut cursor = root.walk();
    while let Some(item) = todo.pop() {
        todo.extend(item.named_children(&mut cursor));
        if item.kind() == "inner_attribute_item" && text(item, src).contains("cfg")
            || item.kind() == "attribute_item" && text(item, src).contains("r#cfg")
            || matches!(item.kind(), "macro_invocation" | "expression_statement")
                && matches!(item.parent()?.kind(), "source_file" | "declaration_list")
            || matches!(item.kind(), "type_item" | "use_as_clause") && mentions_owner(item)
        {
            return None;
        }
        if matches!(
            item.kind(),
            "struct_item" | "enum_item" | "trait_item" | "union_item" | "mod_item"
        ) && declares(item, src, &first.owner)
        {
            if declared
                || item.parent()? != root
                || !matches!(item.kind(), "struct_item" | "enum_item")
                || item.child_by_field_name("type_parameters").is_some()
                || instantiation::conditional(item, src)
            {
                return None;
            }
            declared = true;
        }
        if item.kind() != "impl_item" {
            continue;
        }
        let ty = item.child_by_field_name("type")?;
        if !mentions_owner(ty) {
            continue;
        }
        for method in
            named(item.child_by_field_name("body")?).filter(|n| declares(*n, src, &first.name))
        {
            let index = pending.iter().position(|d| {
                d.path == first.path && owner_context::method(d).is_some_and(|(m, _)| m == method)
            })?;
            let d = pending.swap_remove(index);
            if item.parent()? != root
                || ty.kind() != "type_identifier"
                || text(ty, src) != first.owner
                || text(method, src) != d.code
                || item.child_by_field_name("type_parameters").is_some()
                || method.child_by_field_name("type_parameters").is_some()
                || !unconditional(&d.path, item, src)
                || !unconditional(&d.path, method, src)
            {
                return None;
            }
            let param = method.child_by_field_name("parameters")?.named_child(0)?;
            let borrow = text(param, src);
            if param.kind() != "self_parameter"
                || !matches!(borrow, "&self" | "&mut self")
                || receiver.replace(borrow).is_some_and(|prev| prev != borrow)
            {
                return None;
            }
            if let Some(tr) = item.child_by_field_name("trait") {
                if tr.kind() != "type_identifier" || !traits.insert(text(tr, src)) {
                    return None;
                }
            } else if inherent.replace(d).is_some() {
                return None;
            }
        }
    }
    (declared && pending.is_empty()).then_some(inherent)?
}
