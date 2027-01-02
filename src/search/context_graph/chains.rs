//! Recover short, unambiguous method chains and distinguish owners of
//! identically named operations. All paths stay inside one lexical scope.
use super::{
    source::{File, Names},
    visible::Shown,
};
use crate::search::{search_output::completion::isolated, support};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};
use tree_sitter::Node;

#[derive(Default)]
pub(super) struct Paths {
    chains: Vec<Chain>,
    owners: Vec<Owner>,
}

struct Chain {
    linked: Vec<usize>,
    sites: Vec<usize>,
    middle: Range<usize>,
    calls: Vec<usize>,
    leaf: Range<usize>,
}

struct Owner {
    row: usize,
    name: String,
    namespace: Option<usize>,
    methods: Vec<Range<usize>>,
}

fn instance(method: Node, src: &str) -> bool {
    if method
        .parent()
        .is_some_and(|n| n.kind() == "decorated_definition")
        || method.child_by_field_name("body").is_none()
        || support::static_method(method)
    {
        return false;
    }
    match method.kind() {
        "function_item" => method
            .child_by_field_name("parameters")
            .and_then(|p| p.named_child(0))
            .is_some_and(|n| n.kind() == "self_parameter"),
        "function_definition" => support::receiver_binding(method, src).is_some(),
        "method_definition" | "method_declaration" => {
            let mut cursor = method.walk();
            let invalid = method.children(&mut cursor).any(|n| {
                matches!(n.kind(), "get" | "set")
                    || n.kind() == "modifiers"
                        && src[n.byte_range()]
                            .split_whitespace()
                            .any(|s| s == "static")
            });
            !invalid
        }
        _ => false,
    }
}

fn span(node: Node) -> Range<usize> {
    let end = node.end_position();
    node.start_position().row..end.row + usize::from(end.column > 0)
}

// A header must not include a statement in the body or a preceding declaration.
fn header(node: Node, src: &str) -> Option<usize> {
    let body = node.child_by_field_name("body")?;
    let row = node.start_position().row;
    let start = src[..node.start_byte()].rsplit('\n').next()?;
    let end = src[node.start_byte()..].split('\n').next()?;
    (start.trim().is_empty()
        && end.len() <= 160
        && end.trim_end().ends_with(['{', ':'])
        && body
            .named_child(0)
            .is_some_and(|n| n.start_position().row > row))
    .then_some(row)
}

type Methods<'s, 't> = BTreeMap<&'s str, Option<Node<'t>>>;

// A name repeated across several branches is one destination with several
// independent call sites. A second destination makes the choice ambiguous.
fn single_target<'s, 't>(
    method: Node<'t>,
    src: &'s str,
    targets: &Methods<'s, 't>,
    keys: &Names,
) -> Option<(Node<'t>, Vec<usize>)> {
    let body = method.child_by_field_name("body")?;
    let mut calls = BTreeMap::<_, BTreeSet<_>>::new();
    let refs = support::visit_references(method, src, None, |(name, member), n, invoked| {
        if invoked
            && member
            && !keys.contains(name)
            && targets.contains_key(name)
            && n.start_byte() >= body.start_byte()
            && n.parent()
                .is_some_and(|p| p.start_position().row == n.start_position().row)
        {
            calls
                .entry(name)
                .or_default()
                .insert(n.start_position().row);
        }
    });
    if calls.len() != 1 {
        return None;
    }
    let (name, sites) = calls.into_iter().next()?;
    if refs.get(&(name, true)) != Some(&true) {
        return None;
    }
    let target = targets[name]?;
    (method != target && span(target).len() <= 32 && isolated(target, src))
        .then(|| (target, sites.into_iter().collect()))
}

pub(super) fn discover(methods: &[Node], src: &str, keys: &Names) -> Paths {
    let mut paths = Paths::default();
    if keys.len() != 2 {
        return paths;
    }
    let mut groups = BTreeMap::new();
    for &m in methods {
        let Some(scope) = m.parent().map(|n| {
            if n.kind() == "decorated_definition" {
                n.parent().unwrap_or(n)
            } else {
                n
            }
        }) else {
            continue;
        };
        let Some(owner) = scope.parent() else {
            continue;
        };
        if !matches!(
            (scope.kind(), owner.kind()),
            ("block", "class_definition")
                | ("class_body", "class" | "class_declaration")
                | ("declaration_list", "impl_item")
        ) || owner.child_by_field_name("trait").is_some()
        {
            continue;
        }
        let Some(id) = m.child_by_field_name("name") else {
            continue;
        };
        // Count all definitions before checking receiver kind. A static method
        // or decorated replacement can shadow an otherwise unique sibling.
        let (_, targets) = groups
            .entry(owner.start_byte())
            .or_insert_with(|| (owner, BTreeMap::new()));
        targets
            .entry(&src[id.byte_range()])
            .and_modify(|t| *t = None)
            .or_insert(Some(m));
    }
    for (owner, mut targets) in groups
        .into_values()
        .filter(|(_, t)| keys.iter().all(|k| t.contains_key(k.as_str())))
        .take(8)
    {
        let Some(body) = owner.child_by_field_name("body") else {
            continue;
        };
        // A computed key or quoted replacement can override a plain
        // method without introducing a second identifier of that spelling.
        if body.kind() == "class_body"
            && body.named_children(&mut body.walk()).any(|m| {
                ["name", "property"]
                    .into_iter()
                    .filter_map(|k| m.child_by_field_name(k))
                    .any(|n| matches!(n.kind(), "computed_property_name" | "string"))
            })
        {
            continue;
        }
        let writes = support::member_writes(body, src);
        for (&name, m) in &mut targets {
            *m = m.filter(|&n| !writes.contains(name) && instance(n, src));
        }
        let roots: Vec<_> = keys.iter().filter_map(|k| targets[k.as_str()]).collect();
        if roots.len() != 2 {
            continue;
        }
        if let (Some(row), Some(id)) = (
            header(owner, src),
            owner
                .child_by_field_name("name")
                .or_else(|| owner.child_by_field_name("type")),
        ) {
            let namespace = owner
                .parent()
                .and_then(|n| n.parent())
                .filter(|n| {
                    matches!(
                        n.kind(),
                        "mod_item" | "class_definition" | "class_declaration"
                    )
                })
                .and_then(|n| header(n, src));
            paths.owners.push(Owner {
                row,
                name: src[id.byte_range()].to_owned(),
                namespace,
                methods: roots.iter().copied().map(span).collect(),
            });
        }
        for (idx, &method) in roots.iter().enumerate() {
            let Some((middle, sites)) = single_target(method, src, &targets, keys) else {
                continue;
            };
            let Some((leaf, calls)) = single_target(middle, src, &targets, keys) else {
                continue;
            };
            if span(middle).len() + span(leaf).len() <= 32 {
                // Both requested methods support the same path when the other
                // has exactly one local destination and it is this method.
                let linked = single_target(roots[1 - idx], src, &targets, &Names::new())
                    .filter(|(target, _)| *target == method)
                    .map(|(_, sites)| sites)
                    .unwrap_or_default();
                paths.chains.push(Chain {
                    linked,
                    sites,
                    middle: span(middle),
                    calls,
                    leaf: span(leaf),
                });
            }
        }
    }
    paths
}

impl Paths {
    pub(super) fn is_empty(&self) -> bool {
        self.owners.len() < 2 && self.chains.is_empty()
    }
    pub(super) fn qualifier(&self, n: usize) -> bool {
        self.owners.len() >= 2 && self.owners.iter().any(|owner| owner.row == n)
    }
    pub(super) fn additions(
        &self,
        f: &File,
        shown: &Shown,
        mut used: BTreeSet<usize>,
        pending: Option<&BTreeSet<usize>>,
    ) -> Vec<Vec<usize>> {
        let seen = |n: usize| f.visible.get(n) == Some(&true) && shown.covers(f, n);
        // The related renderer emits a prefix, while the opening can skip
        // a whole run on cost. Deduplicate opening alternatives only once
        // the renderer accepts them, so a skipped run cannot orphan a leaf.
        let mut available = |&n: &usize| {
            f.visible.get(n) == Some(&true)
                && !seen(n)
                && if pending.is_some() {
                    !used.contains(&n)
                } else {
                    used.insert(n)
                }
        };
        let mut result = vec![];
        let owners: Vec<_> = self
            .owners
            .iter()
            .filter(|owner| {
                owner.methods.iter().all(|m| {
                    m.clone()
                        .take(16)
                        .any(|n| seen(n) && f.lines[n].chars().any(char::is_alphanumeric))
                })
            })
            .collect();
        if (2..=4).contains(&owners.len()) {
            for owner in &owners {
                let mut rows = vec![];
                if owners
                    .iter()
                    .any(|other| owner.row != other.row && owner.name == other.name)
                {
                    rows.extend(owner.namespace);
                }
                rows.push(owner.row);
                rows.retain(&mut available);
                if !rows.is_empty() {
                    result.push(rows);
                }
            }
        }

        for path in &self.chains {
            if !path.sites.iter().copied().any(seen) {
                continue;
            }
            // Avoid routinely expanding beyond a visible or already proposed
            // helper. Require repeated calls or a visible chain from both roots.
            // Any missing intermediate rows travel with it as one candidate.
            if path.calls.len() < 2
                && !path.linked.iter().copied().any(seen)
                && path
                    .middle
                    .clone()
                    .any(|n| seen(n) || pending.is_some_and(|rows| rows.contains(&n)))
            {
                continue;
            }
            if path.calls.iter().any(|&n| f.visible.get(n) != Some(&true)) {
                continue;
            }
            let rows: Vec<_> = path
                .middle
                .clone()
                .chain(path.leaf.clone())
                .filter(&mut available)
                .collect();
            if !rows.is_empty() {
                result.push(rows);
            }
        }
        result
    }
}
