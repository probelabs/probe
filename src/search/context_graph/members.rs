//! Small operations justified by a displayed owner or a visible call chain.
use super::{
    isolated_function,
    source::{words, File, Names},
};
use crate::search::{
    related::unconditional,
    support::{self, range, text},
};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::Path,
};
use tree_sitter::Node;

// A displayed class or implementation header can be the only evidence for
// an entire query term. Include its sole small operation, provided the AST
// puts it directly in this block and there is no competing definition.
pub(super) fn single_methods(
    src: &str,
    f: &File,
    keys: &Names,
    verified: &HashSet<usize>,
    printed: &HashSet<usize>,
) -> Vec<Vec<usize>> {
    let Some(tree) = f.opening_tree.as_ref() else {
        return vec![];
    };
    let owners: Vec<_> = f
        .declarations
        .iter()
        .filter(|d| d.owner && keys.contains(&d.name) && verified.contains(&(d.start + 1)))
        .take(9)
        .collect();
    if owners.len() > 8 {
        return vec![];
    }
    let mut result = vec![];
    for owner in &owners {
        let mut methods = f
            .declarations
            .iter()
            .filter(|d| d.function && d.start > owner.start && d.start < owner.end);
        let (Some(method), None) = (methods.next(), methods.next()) else {
            continue;
        };
        if method.end - method.start > 18
            || verified.contains(&(method.start + 1))
            || method.name.is_empty()
            || f.declarations
                .iter()
                .any(|d| d.name == method.name && d.start != method.start)
        {
            continue;
        }
        let Some(node) = isolated_function(tree, f, src, method) else {
            continue;
        };
        let Some(parent) = node.parent().and_then(|b| b.parent()) else {
            continue;
        };
        // If the owner is already explained by the other operation's
        // return type, don't add a trait reader just because it is the
        // only method in its impl. A mutable receiver supplies an
        // additional clue about how the returned state can change.
        if parent.kind() == "impl_item"
            && parent.child_by_field_name("trait").is_some()
            && f.declarations.iter().any(|d| {
                d.function
                    && keys.contains(&d.name)
                    && verified.contains(&(d.start + 1))
                    && isolated_function(tree, f, src, d)
                        .and_then(|n| n.child_by_field_name("return_type"))
                        .is_some_and(|ty| ty.utf8_text(src.as_bytes()) == Ok(owner.name.as_str()))
            })
        {
            let receiver = node
                .child_by_field_name("parameters")
                .and_then(|p| p.named_child(0));
            if !receiver.is_some_and(|r| {
                r.kind() == "self_parameter"
                    && (0..r.named_child_count()).any(|i| {
                        r.named_child(i)
                            .is_some_and(|c| c.kind() == "mutable_specifier")
                    })
            }) {
                continue;
            }
        }
        if range(parent) != (owner.start + 1, owner.end)
            || node.kind() == "singleton_method"
            || parent
                .parent()
                .is_some_and(|n| n.kind() == "decorated_definition")
            || parent.kind() != "impl_item"
                && f.declarations
                    .iter()
                    .any(|o| o.owner && o.name == owner.name && o.start != owner.start)
            || !matches!(
                parent.kind(),
                "class_definition"
                    | "class_declaration"
                    | "class"
                    | "impl_item"
                    | "class_specifier"
                    | "struct_specifier"
            )
            || !std::iter::successors(Some(parent), |n| n.parent())
                .all(|n| unconditional(Path::new(&f.name), n, src))
            || !unconditional(Path::new(&f.name), node, src)
            || !(method.start..method.end).all(|n| f.visible[n] || f.lines[n].trim().is_empty())
        {
            continue;
        }
        let rows: Vec<_> = (method.start..method.end)
            .filter(|&n| f.visible[n])
            .map(|n| n + 1)
            .filter(|n| !printed.contains(n) && !verified.contains(n))
            .collect();
        if !rows.is_empty() {
            result.push(rows);
        }
    }
    result
}

// Restrict the second step to property reads and composed predicates.
// A normal call to another helper is too weak to justify expanding it.
impl File {
    pub(in crate::search) fn members(
        &self,
        src: &str,
        pair: &[String; 2],
        visible: &HashSet<usize>,
        printed: &HashSet<usize>,
        selected: &[usize],
    ) -> Vec<Vec<usize>> {
        let Some(tree) = &self.opening_tree else {
            return vec![];
        };
        let python = self.name.ends_with(".py");
        if !python && !self.name.ends_with(".rb") {
            return vec![];
        }
        let anchors: HashSet<_> = visible
            .iter()
            .chain(selected)
            .filter_map(|n| n.checked_sub(1))
            .collect();
        let seen = |row| anchors.contains(&row);
        let mut methods = BTreeMap::new();
        for d in self.declarations.iter().filter(|d| d.function) {
            methods
                .entry(d.name.as_str())
                .and_modify(|v| *v = None)
                .or_insert(Some(d));
        }
        let method = |name: &str| {
            let d = methods.get(name).copied().flatten()?;
            let n = isolated_function(tree, self, src, d)?;
            if python {
                support::receiver_binding(n, src)?;
            } else if n.kind() != "method" {
                return None;
            }
            let body = n.parent()?;
            let (block, owner) = if body.kind() == "decorated_definition" {
                (body, body.parent()?)
            } else {
                (n, body)
            };
            if !matches!(owner.parent()?.kind(), "class_definition" | "class") {
                return None;
            }
            Some((d, n, block, owner))
        };
        let mut found = BTreeSet::new();
        for key in pair {
            let Some((d, root, def, owner)) = method(key) else {
                continue;
            };
            if !visible.contains(&(d.start + 1)) || def.kind() == "decorated_definition" {
                continue;
            }
            // Qualify both edges against the same class body. A bare
            // function, a write or an unshown use cannot justify a read.
            let writes = support::member_writes(owner, src);
            let calls = if python {
                let mut direct = BTreeSet::new();
                let refs = support::visit_references(
                    root,
                    src,
                    Some(&anchors),
                    |(name, member), site, called| {
                        if called
                            && member
                            && site.parent().is_some_and(|n| {
                                n.start_position().row == site.start_position().row
                            })
                        {
                            direct.insert(name);
                        }
                    },
                );
                direct.retain(|&name| refs.get(&(name, true)) == Some(&true));
                direct
            } else {
                predicates(root, src, &anchors)
            };
            for name in calls.into_iter().take(24) {
                let Some((via, n, block, parent)) = method(name) else {
                    continue;
                };
                if parent != owner
                    || n != block
                    // Discovery indexes the word without punctuation. Ruby
                    // keeps the predicate and the plain method distinct.
                    || (!python && !n.child_by_field_name("name").is_some_and(|id|text(id,src).ends_with('?')))
                    || via.end - via.start > 24
                    || !seen(via.start)
                    || pair.contains(&via.name)
                    || writes.contains(name)
                {
                    continue;
                }
                let wanted: BTreeSet<_> = if python {
                    support::references(n, src, Some(&anchors))
                        .into_iter()
                        .filter_map(|((name, member), called)| {
                            (member && !called && !writes.contains(name)).then_some(name)
                        })
                        .collect()
                } else {
                    predicates(n, src, &anchors)
                };
                for name in wanted.into_iter().take(8) {
                    let Some((target, node, block, scope)) = method(name) else {
                        continue;
                    };
                    let (start, end) = range(block);
                    if scope != owner
                        || printed.contains(&(target.start + 1))
                        || seen(target.start)
                        || end - start >= if python { 12 } else { 6 }
                    {
                        continue;
                    }
                    if python {
                        if block.kind() != "decorated_definition"
                            || block.named_child_count() != 2
                            || !block
                                .named_child(0)
                                .is_some_and(|v| text(v, src) == "@property")
                        {
                            continue;
                        }
                    } else if !node
                        .child_by_field_name("name")
                        .is_some_and(|v| text(v, src).ends_with('?'))
                    {
                        continue;
                    }
                    if (start..=end)
                        .all(|i| self.visible[i - 1] || self.lines[i - 1].trim().is_empty())
                    {
                        found.insert((start, end));
                    }
                }
            }
        }
        found
            .into_iter()
            .map(|(a, b)| {
                (a..=b)
                    .filter(|n| self.visible[n - 1] && !seen(n - 1) && !printed.contains(n))
                    .collect()
            })
            .collect()
    }
}

fn predicates<'a>(method: Node, src: &'a str, anchors: &HashSet<usize>) -> BTreeSet<&'a str> {
    let mut out = BTreeSet::new();
    let (start, end) = range(method);
    if end - start >= 6 || !(start - 1..end).all(|i| anchors.contains(&i)) {
        return out;
    }
    let Some(expr) = method
        .child_by_field_name("body")
        .filter(|b| b.named_child_count() == 1)
        .and_then(|b| b.named_child(0))
    else {
        return out;
    };
    let mut stack = vec![expr];
    while let Some(n) = stack.pop() {
        if n.kind() == "binary"
            && n.child_by_field_name("operator")
                .is_some_and(|v| matches!(text(v, src), "&&" | "||"))
        {
            stack.extend(
                [
                    n.child_by_field_name("left"),
                    n.child_by_field_name("right"),
                ]
                .into_iter()
                .flatten(),
            );
        } else if n != expr
            && n.kind() == "call"
            && n.child_by_field_name("receiver").is_none()
            && n.child_by_field_name("arguments").is_none()
        {
            if let Some(word) = text(n, src).strip_suffix('?').filter(|s| words(s).eq([*s])) {
                out.insert(word);
            }
        }
    }
    out
}
