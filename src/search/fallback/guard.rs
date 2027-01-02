//! A lexical hit can show the condition guarding a state transition but
//! leave out the method that updates that state and requests the transition.
use super::{get_language_impl, is_test_file, with_callable, SearchResult};
use crate::models::ContextRole;
use crate::search::{
    definitions::{fits_page, function_name, local_ops::invoked_name},
    search_output::{
        early_exit_guard, focused_rows, guard_input, is_function, mutation_target, statement,
    },
    support::{
        member_writes, range, receiver_binding, references, static_method, text, unwrap_declaration,
    },
    SearchOptions,
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use tree_sitter::Node;

// Require a direct member of the current instance. A nested receiver such
// as self.peer.items must not match self.items even if their names agree.
fn field<'a>(node: Node, method: Node, src: &'a str) -> Option<&'a str> {
    let object = node
        .child_by_field_name("object")
        .or_else(|| node.child_by_field_name("value"))?;
    if !matches!(object.kind(), "this" | "self")
        && !receiver_binding(method, src).is_some_and(|id| text(id, src) == text(object, src))
    {
        return None;
    }
    let name = ["property", "attribute", "field", "name"]
        .iter()
        .find_map(|key| node.child_by_field_name(key))?;
    Some(text(name, src))
}

fn writes_then_calls(method: Node, src: &str, name: &str, fields: &HashSet<&str>) -> bool {
    let Some(body) = method.child_by_field_name("body") else {
        return false;
    };
    if !text(body, src).contains(name)
        || references(method, src, None).get(&(name, true)) != Some(&true)
    {
        return false;
    }
    let mut pending = vec![body];
    let mut cursor = body.walk();
    while let Some(node) = pending.pop() {
        // An arrow captures the enclosing instance. An ordinary nested
        // function or class can bind its own receiver.
        if (is_function(node.kind()) && node.kind() != "arrow_function")
            || node.kind().contains("class")
        {
            continue;
        }
        pending.extend(node.named_children(&mut cursor));
        if !matches!(node.kind(), "block" | "statement_block" | "statement_list") {
            continue;
        }
        for stmt in node.named_children(&mut cursor) {
            let call = statement(stmt);
            let callee = call.child_by_field_name("function").unwrap_or(call);
            if invoked_name(call).is_some_and(|id| text(id, src) == name)
                && field(callee, method, src) == Some(name)
                && stmt
                    .prev_named_sibling()
                    .and_then(|prev| mutation_target(prev, src.as_bytes()))
                    .and_then(|target| field(target, method, src))
                    .is_some_and(|id| fields.contains(id))
            {
                return true;
            }
        }
    }
    false
}

fn caller(hit: &SearchResult, guard: Node, src: &str) -> Option<SearchResult> {
    let owner = guard.parent()?;
    if !matches!(
        owner.parent()?.kind(),
        "class" | "class_definition" | "class_declaration" | "impl_item"
    ) || owner.descendant_count() > 6000
        || owner.has_error()
        || static_method(guard)
        || text(guard, src).trim() != hit.code.trim()
    {
        return None;
    }
    // A single impl cannot prove uniqueness when the same type has
    // another impl in this module. Do not attempt type resolution here.
    let item = owner.parent()?;
    if item.kind() == "impl_item" {
        let ty = item.child_by_field_name("type")?;
        let module = item.parent()?;
        if ty.kind() != "type_identifier"
            || item.child_by_field_name("trait").is_some()
            || module.named_child_count() > 256
            || module.named_children(&mut module.walk()).any(|peer| {
                peer != item
                    && peer.kind() == "impl_item"
                    && peer.child_by_field_name("type").is_some_and(|other| {
                        crate::search::support::occurrences(other, src, text(ty, src))
                            .next()
                            .is_some()
                    })
            })
        {
            return None;
        }
    }
    let body = guard.child_by_field_name("body")?;
    let exit = body
        .named_children(&mut body.walk())
        .find(|n| early_exit_guard(*n))?;
    let rows = focused_rows(hit, src);
    let mut fields = HashSet::new();
    let mut pending = vec![guard_input(statement(exit))?];
    let mut cursor = body.walk();
    while let Some(node) = pending.pop() {
        if is_function(node.kind()) {
            continue;
        }
        if rows.contains(&range(node).0) {
            if let Some(id) = field(node, guard, src) {
                fields.insert(id);
            }
        }
        pending.extend(node.named_children(&mut cursor));
    }
    if fields.is_empty() {
        return None;
    }
    let name = text(function_name(guard)?, src);
    let mut found = None;
    let mut names = HashSet::new();
    let mut duplicates = HashSet::new();
    for child in owner.named_children(&mut cursor) {
        // A field initializer capturing the same receiver can be another
        // writer. Never promote it as a standalone method.
        if matches!(child.kind(), "public_field_definition" | "field_definition")
            && child.child_by_field_name("value").is_some_and(|value| {
                value.kind() == "arrow_function" && writes_then_calls(value, src, name, &fields)
            })
        {
            return None;
        }
        // Decorated methods still compete by name and by behavior. Do
        // not present their bodies without the wrapping decorators.
        let method = unwrap_declaration(child);
        let Some(id) = method.child_by_field_name("name") else {
            continue;
        };
        let id = text(id, src);
        if !names.insert(id) {
            duplicates.insert(id);
        }
        if method != guard
            && is_function(method.kind())
            && !static_method(method)
            && writes_then_calls(method, src, name, &fields)
        {
            if method != child || found.is_some() {
                return None;
            }
            found = Some((method, id));
        }
    }
    let (writer, id) = found?;
    let writes = member_writes(owner, src);
    let lines = range(writer);
    let code = text(writer, src);
    let lang = get_language_impl(Path::new(&hit.file).extension()?.to_str()?)?;
    if [name, id]
        .iter()
        .any(|key| duplicates.contains(key) || writes.contains(key))
        || lines.1 - lines.0 >= 12
        || code.len() > 1024
        || std::iter::successors(Some(guard), |n| n.parent())
            .chain(std::iter::once(writer))
            .any(|n| lang.is_test_node(&n, src.as_bytes()))
    {
        return None;
    }
    Some(SearchResult {
        file: hit.file.clone(),
        lines,
        code: code.to_owned(),
        node_type: writer.kind().to_owned(),
        context_role: Some(ContextRole::Support),
        ..Default::default()
    })
}

// Called only for a fresh, unfiltered lexical question after ordinary
// support selection. Never displace a selected hit or repeat an overlap.
pub(in crate::search) fn guard_caller(
    out: &mut Vec<SearchResult>,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) {
    if options.files_only
        || options.dry_run
        || out.len() >= options.max_results.unwrap_or(usize::MAX)
    {
        return;
    }
    let mut found = None;
    for hit in out.iter().take(4).filter(|h| h.context_role.is_none()) {
        let path = Path::new(&hit.file);
        if hit.lines.1.saturating_sub(hit.lines.0) >= 20
            || !allowed.contains(path)
            || is_test_file(path)
        {
            continue;
        }
        let Some(extra) = with_callable(hit, |guard, src| caller(hit, guard, src)).flatten() else {
            continue;
        };
        if found.is_some()
            || out.iter().any(|h| {
                h.file == extra.file && h.lines.0 <= extra.lines.1 && extra.lines.0 <= h.lines.1
            })
        {
            return;
        }
        found = Some(extra);
    }
    if let Some(extra) = found.filter(|h| fits_page(out, None, &h.code, options)) {
        out.push(extra);
    }
}

#[cfg(test)]
mod tests;
