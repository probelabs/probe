//! Follow a local value through repeated calls in the displayed source.
//! A second mention alone is weak evidence (formatters, loggers, etc.).
use super::source::{Dispatch, File, Names};
use crate::search::{
    related,
    search_output::completion::isolated,
    support::{range, references_with_sites, text},
};
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
};
use tree_sitter::Node;

fn bare(id: Node) -> Option<Node> {
    let mut target = id;
    if let Some(wrapper) = id
        .parent()
        .filter(|p| p.kind() == "generic_function" && p.child_by_field_name("function") == Some(id))
    {
        target = wrapper;
    }
    let call = target.parent()?;
    (matches!(call.kind(), "call" | "call_expression")
        && call.child_by_field_name("function") == Some(target))
    .then_some(call)
}

// Bind only the direct result, including a destructured return. Never
// infer flows through a selector, nested call or arbitrary expression.
fn output(call: Node) -> Option<Node> {
    let rhs = call
        .parent()
        .filter(|p| p.kind() == "expression_list" && p.named_child_count() == 1)
        .unwrap_or(call);
    let stmt = rhs.parent()?;
    let value = match stmt.kind() {
        "let_declaration" | "variable_declarator" => "value",
        "assignment"
        | "assignment_expression"
        | "assignment_statement"
        | "short_var_declaration" => "right",
        _ => return None,
    };
    (stmt.child_by_field_name(value) == Some(rhs))
        .then(|| crate::search::search_output::binding(stmt))?
}

fn contains(binding: Node, name: &str, src: &str) -> bool {
    if binding.kind() == "identifier" {
        return text(binding, src) == name;
    }
    matches!(
        binding.kind(),
        "tuple_pattern" | "array_pattern" | "expression_list" | "pattern_list"
    ) && binding
        .named_children(&mut binding.walk())
        .any(|n| n.kind() == "identifier" && text(n, src) == name)
}

fn shown(n: Node, visible: &HashSet<usize>) -> bool {
    let (a, b) = range(n);
    (a..=b).all(|i| visible.contains(&i))
}

// Match an input that is written back by the helper. Alternatively,
// require two distinct requested results consumed at separate call sites.
// In that case each binding must be in scope and cannot have been rebound.
fn transfers(
    caller: Node,
    calls: &[Node],
    keys: &Names,
    src: &str,
    visible: &HashSet<usize>,
    connected: bool,
) -> bool {
    let direct = references_with_sites(caller, src, None, |_, _| {}).1;
    let mut sources = Vec::new();
    let mut ids = Vec::new();
    let mut pending = vec![caller];
    while let Some(n) = pending.pop() {
        if n != caller && crate::search::search_output::continuity::callable(n.kind()) {
            continue;
        }
        if n.kind() == "identifier" {
            ids.push(n);
            if keys.contains(text(n, src)) && direct.contains_key(&(text(n, src), false)) {
                if let Some(call) = bare(n).filter(|&n| shown(n, visible)) {
                    if let Some(lhs) = output(call).filter(|&n| shown(n, visible)) {
                        sources.push((lhs, call));
                        if sources.len() > 8 {
                            return false;
                        }
                    }
                }
            }
        }
        pending.extend(n.named_children(&mut n.walk()));
    }
    let mut fed = HashSet::new();
    'site: for &call in calls {
        let Some(args) = call.child_by_field_name("arguments") else {
            continue;
        };
        for arg in args
            .named_children(&mut args.walk())
            .filter(|n| n.kind() == "identifier")
        {
            let name = text(arg, src);
            if name == "_" {
                continue;
            }
            if connected
                && shown(call, visible)
                && output(call).is_some_and(|b| shown(b, visible) && contains(b, name, src))
            {
                return true;
            }
            for &(b, producer) in &sources {
                if producer.end_byte() >= call.start_byte()
                    || !contains(b, name, src)
                    || fed.contains(&producer.id())
                {
                    continue;
                }
                let Some(block) =
                    b.parent()
                        .and_then(|p| p.parent())
                        .and_then(|p| match p.kind() {
                            "expression_statement"
                            | "lexical_declaration"
                            | "variable_declaration" => p.parent(),
                            _ => Some(p),
                        })
                else {
                    continue;
                };
                if !matches!(block.kind(), "block" | "statement_block")
                    || !block.byte_range().contains(&call.start_byte())
                {
                    continue;
                }
                // A comparison of a produced value is harmless. Reject any
                // other intervening use, including rebinding or mutation.
                if ids.iter().any(|id| {
                    id.start_byte() >= producer.end_byte()
                        && id.start_byte() < arg.start_byte()
                        && text(*id, src) == name
                        && !id.parent().is_some_and(|p| {
                            matches!(
                                p.kind(),
                                "binary_expression" | "comparison_operator" | "tuple_expression"
                            )
                        })
                }) {
                    continue;
                }
                fed.insert(producer.id());
                continue 'site;
            }
        }
    }
    fed.len() >= 2
}

fn resolve(
    f: &File,
    occurrences: &[Node],
    src: &str,
    start: usize,
    keys: &Names,
    visible: &HashSet<usize>,
) -> Option<usize> {
    let root = f.opening_tree.as_ref()?.root_node();
    let mut definition = None;
    let mut sites = BTreeMap::new();
    for &n in occurrences {
        let p = n.parent()?;
        if p.parent() == Some(root)
            && p.child_by_field_name("name") == Some(n)
            && matches!(
                p.kind(),
                "function_item" | "function_definition" | "function_declaration"
            )
            && p.start_position().row == start
            && isolated(p, src)
        {
            definition = Some(p);
        } else {
            // Decline any other binding of this spelling, even outside
            // the caller. A member selector cannot prove a local call.
            let call = bare(n)?;
            let scope = std::iter::successors(call.parent(), |p| p.parent())
                .find(|p| {
                    crate::search::search_output::is_function(p.kind())
                        || matches!(
                            p.kind(),
                            "generator_function" | "list_comprehension" | "generator_expression"
                        )
                })
                .unwrap_or(root);
            sites
                .entry(scope.id())
                .or_insert((scope, Vec::new()))
                .1
                .push(call);
        }
    }
    let target = definition?;
    let mut first = start;
    // Keep Rust attributes on the declaration they qualify. Never
    // infer that a configuration-dependent implementation is active.
    if !related::unconditional(Path::new(&f.name), target, src) {
        let attr = target.prev_named_sibling()?;
        if attr.kind() != "attribute_item"
            || !isolated(attr, src)
            || attr.end_position().row + 1 != start
            || !related::unconditional(Path::new(&f.name), attr, src)
            || attr
                .named_child(0)?
                .named_child(0)?
                .utf8_text(src.as_bytes())
                .ok()?
                != "cfg_attr"
            || super::source::words(text(attr, src))
                .any(|word| matches!(word, "cfg" | "test" | "path"))
        {
            return None;
        }
        first = attr.start_position().row;
    }
    for (caller, calls) in sites.values() {
        if *caller == target
            || calls.len() < 2
            || calls.len() > 32
            || !calls.iter().any(|&c| shown(c, visible))
            || calls.iter().all(|c| range(*c).0 == range(calls[0]).0)
        {
            continue;
        }
        if *caller == root {
            if calls
                .iter()
                .filter(|&&c| shown(c, visible) && output(c).is_some_and(|b| shown(b, visible)))
                .count()
                > 1
                && calls.iter().any(|&c| {
                    shown(c, visible)
                        && output(c)
                            .is_some_and(|b| shown(b, visible) && keys.contains(text(b, src)))
                })
            {
                return Some(first);
            }
        } else if visible.contains(&range(*caller).0) && caller.descendant_count() <= 4096 {
            let Some(id) = caller.child_by_field_name("name") else {
                continue;
            };
            let caller_name = text(id, src);
            let connected = keys.contains(caller_name)
                || (caller.parent() == Some(root)
                    && caller.child_by_field_name("receiver").is_none()
                    && f.declarations
                        .iter()
                        .filter(|d| d.name == caller_name)
                        .count()
                        == 1
                    && root.named_children(&mut root.walk()).any(|op| {
                        op.child_by_field_name("name")
                            .is_some_and(|id| keys.contains(text(id, src)))
                            && visible.contains(&range(op).0)
                            && op.descendant_count() <= 4096
                            && references_with_sites(op, src, None, |_, _| {})
                                .1
                                .get(&(caller_name, false))
                                .is_some_and(|row| visible.contains(row))
                    }));
            if transfers(*caller, calls, keys, src, visible, connected) {
                return Some(first);
            }
        }
    }
    None
}

pub(super) fn helpers(
    src: &str,
    f: &File,
    keys: &Names,
    visible: &HashSet<usize>,
    printed: &HashSet<usize>,
) -> Option<Vec<usize>> {
    let mut counts = BTreeMap::new();
    for (&line, calls) in &f.calls {
        for (name, dispatch) in calls {
            if matches!(dispatch, Dispatch::Lexical) && !keys.contains(name) {
                let e = counts.entry(name).or_insert((0, false));
                e.0 += 1;
                e.1 |= visible.contains(&(line + 1));
            }
        }
    }
    let candidates: Vec<_> = f
        .declarations
        .iter()
        .filter(|d| {
            d.function
                && d.top_level
                && d.receiver.is_empty()
                && d.end - d.start <= 48
                && counts.get(&d.name).is_some_and(|&(n, seen)| n >= 2 && seen)
                && (d.start..d.end)
                    .all(|i| !printed.contains(&(i + 1)) && !visible.contains(&(i + 1)))
        })
        .take(7)
        .collect();
    if candidates.is_empty() || candidates.len() > 6 {
        return None;
    }
    // Scan the tree once for all repeated targets. Include declarations
    // and hidden bindings to disqualify shadowed calls.
    let root = f.opening_tree.as_ref()?.root_node();
    let mut mentions: BTreeMap<_, Vec<_>> = candidates
        .iter()
        .map(|d| (d.name.as_str(), Vec::new()))
        .collect();
    let mut pending = vec![root];
    while let Some(n) = pending.pop() {
        if matches!(n.kind(), "wildcard_import" | "use_wildcard") {
            return None;
        }
        if matches!(
            n.kind(),
            "identifier" | "shorthand_property_identifier_pattern"
        ) {
            if let Some(nodes) = mentions.get_mut(text(n, src)) {
                if nodes.len() >= 64 {
                    return None;
                }
                nodes.push(n);
            }
        }
        pending.extend(n.named_children(&mut n.walk()));
    }
    let mut found = None;
    for target in candidates {
        if let Some(start) = resolve(
            f,
            &mentions[target.name.as_str()],
            src,
            target.start,
            keys,
            visible,
        ) {
            if (start..target.start)
                .any(|n| printed.contains(&(n + 1)) || visible.contains(&(n + 1)) || !f.visible[n])
            {
                continue;
            }
            if found.is_some() {
                return None;
            }
            found = Some(
                (start..target.end)
                    .filter(|&i| f.visible[i])
                    .map(|i| i + 1)
                    .collect(),
            );
        }
    }
    found
}
