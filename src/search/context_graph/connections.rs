//! Complete one missing local step between visible operations. A bare
//! reference, a second method with the same name, or a shared field does
//! not establish a call.
use super::{isolated_function, source::Declaration, File};
use crate::search::support::{
    module_bindings, range, references_with_sites, text, uncertain_callable,
};
use std::collections::HashSet;
use tree_sitter::Node;

fn bare<'a>(call: Node, src: &'a str) -> Option<&'a str> {
    if !matches!(call.kind(), "call" | "call_expression")
        || call.child_by_field_name("receiver").is_some()
    {
        return None;
    }
    let id = call
        .child_by_field_name("function")
        .or_else(|| call.child_by_field_name("method"))?;
    (id.kind() == "identifier").then(|| text(id, src))
}

// A requested operation supplies an actual argument to the unseen
// helper. Require the entire expression to be visible, including the
// boundaries, and do not cross a nested function or another invocation.
fn supplied(call: Node, src: &str, name: &str, visible: &HashSet<usize>) -> Option<usize> {
    let (a, b) = range(call);
    if !(a..=b).all(|n| visible.contains(&n)) {
        return None;
    }
    let args = call.child_by_field_name("arguments")?;

    args.named_children(&mut args.walk()).find_map(|arg| {
        let value = if matches!(arg.kind(), "pair" | "keyword_argument") {
            arg.child_by_field_name("value").unwrap_or(arg)
        } else {
            arg
        };
        (bare(value, src) == Some(name)
            && value
                .child_by_field_name("arguments")
                .is_some_and(|a| text(a, src).starts_with('(')))
        .then(|| range(value).0)
    })
}

impl File {
    pub(in crate::search) fn requested_call(
        &self,
        src: &str,
        pair: &[String; 2],
        visible: &HashSet<usize>,
        line: usize,
    ) -> Option<(usize, String)> {
        let row = line.checked_sub(1)?;
        let calls = self.calls.get(&row)?;
        if calls.len() != 1 {
            return None;
        }
        let (name, dispatch) = calls.first_key_value()?;
        if !matches!(dispatch, super::source::Dispatch::Lexical) {
            return None;
        }
        let d = self
            .declarations
            .iter()
            .filter(|d| d.function && d.start <= row && row < d.end)
            .min_by_key(|d| d.end - d.start)?;
        let index = pair.iter().position(|k| k == &d.name)?;
        let tree = self.opening_tree.as_ref()?;
        if !visible.contains(&(d.start + 1))
            || tree.root_node().has_error()
            || tree.root_node().descendant_count() > 40000
        {
            return None;
        }
        let node = isolated_function(tree, self, src, d)?;
        let sites = references_with_sites(node, src, None, |_, _| {}).1;
        (sites.get(&(name.as_str(), false)) == Some(&line)).then(|| (index, name.clone()))
    }

    pub(in crate::search) fn connection(
        &self,
        src: &str,
        pair: &[String; 2],
        visible: &HashSet<usize>,
        printed: &HashSet<usize>,
        delegate: impl Fn(usize, usize, &str) -> bool,
    ) -> Option<Vec<usize>> {
        let tree = self.opening_tree.as_ref()?;
        let root = tree.root_node();
        if root.has_error() || root.descendant_count() > 40000 {
            return None;
        }
        let mut bindings = None;
        let resolve = |name: &str| {
            let mut ds = self.declarations.iter().filter(|d| d.name == name);
            let d = ds.next()?;
            (d.function && ds.next().is_none() && !d.alias).then_some(d)
        };
        let function = |d: &Declaration| isolated_function(tree, self, src, d);
        let shown = |d: &Declaration| visible.contains(&(d.start + 1));
        let mut candidate: Option<&Declaration> = None;
        for (i, name) in pair.iter().enumerate() {
            let Some(from) = resolve(name).filter(|d| shown(d)) else {
                continue;
            };
            let Some(caller) = function(from) else {
                continue;
            };
            let peer = &pair[1 - i];
            let Some(body) = caller.child_by_field_name("body") else {
                continue;
            };
            if body.descendant_count() > 8192 {
                continue;
            }
            let mut pending = vec![body];
            let mut attempts = 0;
            let mut sites = None;
            let mut stable = |id: &str| {
                !bindings
                    .get_or_insert_with(|| module_bindings(root, src))
                    .contains_key(id)
                    && !uncertain_callable(root, src, id)
            };
            while let Some(call) = pending.pop() {
                if crate::search::search_output::continuity::callable(call.kind()) {
                    continue;
                }
                pending.extend(call.named_children(&mut call.walk()));
                let Some(h) = bare(call, src) else {
                    continue;
                };
                let line = range(call).0;
                if !visible.contains(&line)
                    || pair.iter().any(|n| n == h)
                    || !self
                        .calls
                        .get(&(line - 1))
                        .is_some_and(|m| m.contains_key(h))
                {
                    continue;
                }
                attempts += 1;
                if attempts > 32 {
                    return None;
                }
                let Some(d) = resolve(h)
                    .filter(|d| d.end - d.start <= 64 && !shown(d) && d.receiver.is_empty())
                else {
                    continue;
                };

                let Some(helper) = function(d) else {
                    continue;
                };
                if helper.parent() != caller.parent()
                    || helper.child_by_field_name("body").is_none()
                {
                    continue;
                }
                // Ruby methods without explicit receivers must have
                // parentheses and be in the same method table. Other
                // grammars require an unshadowed lexical call at this row.
                let ruby = caller.kind() == "method" && helper.kind() == "method";
                if !stable(h) {
                    continue;
                }
                if ruby {
                    if !call
                        .child_by_field_name("arguments")
                        .is_some_and(|a| text(a, src).starts_with('('))
                    {
                        continue;
                    }
                } else if !d.top_level
                    || sites
                        .get_or_insert_with(|| {
                            references_with_sites(caller, src, None, |_, _| {}).1
                        })
                        .get(&(h, false))
                        != Some(&line)
                {
                    continue;
                }
                let nested = supplied(call, src, peer, visible).is_some_and(|row| {
                    let Some(b) = resolve(peer).filter(|b| shown(b) && b.receiver.is_empty())
                    else {
                        return false;
                    };
                    let Some(target) = function(b) else {
                        return false;
                    };
                    target.parent() == caller.parent()
                        && stable(peer)
                        && if ruby {
                            target.kind() == "method"
                        } else {
                            b.top_level
                                && sites.as_ref().and_then(|s| s.get(&(peer.as_str(), false)))
                                    == Some(&row)
                        }
                });
                if !nested {
                    if !d.top_level {
                        continue;
                    }
                    // Only the opposite requested operation can supply
                    // the other end of this two-hop path.
                    let mut calls = None;
                    let connects = self.declarations.iter().any(|x| {
                        if !x.top_level
                            || !x.function
                            || !x.receiver.is_empty()
                            || pair.contains(&x.name)
                            || !shown(x)
                            || !delegate(x.start + 1, 1 - i, &x.name)
                            || resolve(&x.name).is_none()
                            || !stable(&x.name)
                        {
                            return false;
                        }
                        let sites = calls.get_or_insert_with(|| {
                            references_with_sites(helper, src, None, |_, _| {}).1
                        });
                        sites.get(&(x.name.as_str(), false)).is_some_and(|&line| {
                            matches!(
                                self.calls.get(&(line - 1)).and_then(|m| m.get(&x.name)),
                                Some(super::source::Dispatch::Lexical)
                            )
                        })
                    });
                    if !connects {
                        continue;
                    }
                }
                if candidate.is_some_and(|n| n.start != d.start) {
                    return None;
                }
                candidate = Some(d);
            }
        }
        let d = candidate?;
        if (d.start..d.end).any(|n| !self.visible[n] && !self.lines[n].trim().is_empty()) {
            return None;
        }
        let rows: Vec<_> = (d.start..d.end)
            .filter(|&i| {
                self.visible[i] && !printed.contains(&(i + 1)) && !visible.contains(&(i + 1))
            })
            .map(|i| i + 1)
            .collect();
        (!rows.is_empty()).then_some(rows)
    }

    // In a nearly complete requested definition a small omission may
    // contain the final write or a return. Require isolated whole
    // statements, both visible boundaries and no large omitted regions.
    pub(in crate::search) fn statement_gaps(
        &self,
        src: &str,
        pair: &[String; 2],
        visible: &HashSet<usize>,
        printed: &HashSet<usize>,
        selected: &[usize],
    ) -> Vec<usize> {
        let Some(tree) = self.opening_tree.as_ref() else {
            return vec![];
        };
        if tree.root_node().has_error() || tree.root_node().descendant_count() > 40000 {
            return vec![];
        }
        let mut result = vec![];
        for d in self
            .declarations
            .iter()
            .filter(|d| {
                d.function
                    && pair.contains(&d.name)
                    && visible.contains(&(d.start + 1))
                    && printed.contains(&d.end)
                    && d.end - d.start <= 256
            })
            .take(8)
        {
            let missing: Vec<_> = (d.start..d.end)
                .map(|n| n + 1)
                .filter(|n| {
                    !visible.contains(n)
                        && !printed.contains(n)
                        && !selected.contains(n)
                        && !self.lines[n - 1].trim().is_empty()
                })
                .collect();
            if missing.is_empty()
                || missing.len() + result.len() > 6
                || missing.len() * 2 >= d.end - d.start
            {
                continue;
            }
            let Some(node) = isolated_function(tree, self, src, d) else {
                continue;
            };
            let Some(mut body) = node.child_by_field_name("body") else {
                continue;
            };
            if let Some(list) = body.named_child(0).filter(|n| n.kind() == "statement_list") {
                body = list;
            }
            let mut rows = vec![];
            for stmt in body.named_children(&mut body.walk()) {
                let (a, b) = range(stmt);
                if a == b
                    && missing.contains(&a)
                    && self.visible[a - 1]
                    && crate::search::search_output::completion::isolated(stmt, src)
                    && matches!(
                        stmt.kind(),
                        "assignment_statement"
                            | "assignment"
                            | "return_statement"
                            | "return"
                            | "if_modifier"
                            | "unless_modifier"
                            | "binary"
                            | "identifier"
                            | "short_var_declaration"
                            | "let_declaration"
                            | "variable_declaration"
                            | "lexical_declaration"
                    )
                {
                    rows.push(a);
                }
            }
            if rows == missing && rows.iter().all(|n| !result.contains(n)) {
                result.extend(rows);
            }
        }
        result
    }
}
