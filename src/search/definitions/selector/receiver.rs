//! Local receiver evidence. A single write or shadowing declaration is
//! enough to make a spelling ambiguous. Never follow dynamic dispatch.
use super::*;

fn field<'s>(n: Node<'_>, key: &str, src: &'s str) -> Option<&'s str> {
    Some(text(n.child_by_field_name(key)?, src))
}

fn children(n: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    (0..n.named_child_count()).filter_map(move |i| n.named_child(i))
}

fn unique<'a>(mut iter: impl Iterator<Item = Node<'a>>) -> Option<Node<'a>> {
    let n = iter.next()?;
    iter.next().is_none().then_some(n)
}

// Follow destructuring targets and member writes, but stop at calls.
// A use in an initializer's right-hand side does not replace the binding.
fn overwritten(mut n: Node<'_>) -> bool {
    while let Some(p) = n.parent() {
        match p.kind() {
            "member_expression"
            | "attribute"
            | "subscript"
            | "subscript_expression"
            | "object_pattern"
            | "array_pattern"
            | "pattern_list"
            | "tuple_pattern"
            | "parenthesized_expression"
            | "pair_pattern"
            | "as_pattern_target" => n = p,
            "delete_statement" | "update_expression" | "as_pattern" => return true,
            "unary_expression" => return p.child(0).is_some_and(|op| op.kind() == "delete"),
            _ => return p.child_by_field_name("left") == Some(n),
        }
    }
    false
}

// The only other local occurrences allowed are unmodified selector bases.
// For fields, reject writes anywhere in the enclosing class.
fn stable(scope: Node<'_>, src: &str, id: &str, decl: Node<'_>) -> bool {
    let member = id.split_once('.');
    let mut stack = vec![scope];
    let mut cursor = scope.walk();
    while let Some(n) = stack.pop() {
        let relevant = if let Some((base, key)) = member {
            // Dynamic writes can replace even a single unconditional initializer.
            if n.kind() == "call"
                && matches!(field(n, "function", src), Some("setattr" | "delattr"))
            {
                return false;
            }
            // Computed writes, aliases and calls like Object.assign(this, ...)
            // can replace a field without mentioning its declared name.
            if matches!(n.kind(), "identifier" | "this")
                && text(n, src) == base
                && !n.parent().is_some_and(|p| {
                    p.kind() == "parameters"
                        || (matches!(p.kind(), "attribute" | "member_expression")
                            && p.child_by_field_name("object") == Some(n)
                            && field(p, "attribute", src) != Some("__dict__"))
                })
            {
                return false;
            }
            matches!(n.kind(), "attribute" | "member_expression")
                && field(n, "object", src) == Some(base)
                && field(n, "property", src).or_else(|| field(n, "attribute", src)) == Some(key)
        } else {
            matches!(
                n.kind(),
                "identifier" | "shorthand_property_identifier_pattern"
            ) && text(n, src) == id
        };
        if n != decl && relevant {
            let base = n.parent().is_some_and(|p| {
                matches!(
                    p.kind(),
                    "selector_expression" | "field_expression" | "member_expression" | "attribute"
                ) && ["operand", "object", "value"]
                    .iter()
                    .any(|f| p.child_by_field_name(f) == Some(n))
            });
            if (member.is_none() && !base) || overwritten(n) {
                return false;
            }
        }
        stack.extend(n.named_children(&mut cursor));
    }
    true
}

fn constructs(scope: Node<'_>, value: Node<'_>, src: &str, owner: &str) -> bool {
    let name = match value.kind() {
        "new_expression" => value.child_by_field_name("constructor"),
        "call" => value.child_by_field_name("function"),
        _ => None,
    };
    name.is_some_and(|id| {
        id.kind() == "identifier" && text(id, src) == owner && stable(scope, src, owner, id)
    })
}

fn owner_matches(
    caller: &Candidate,
    body: Node<'_>,
    src: &str,
    receiver: &str,
    owner: &str,
) -> Option<()> {
    let decl = body.parent()?;
    if shadowed(body, src, owner) {
        return None;
    }
    if let Some((base, member)) = receiver.split_once('.') {
        if !matches!(base, "self" | "this") || member.contains('.') || caller.owner.is_empty() {
            return None;
        }
        let method = if decl.parent()?.kind() == "decorated_definition" {
            decl.parent()?
        } else {
            decl
        };
        let class = method.parent()?.parent()?;
        match class.kind() {
            "impl_item" => {
                let scope = class.parent()?;
                let ty = unique(children(scope).filter(|n| {
                    n.kind() == "struct_item"
                        && field(*n, "name", src) == Some(qualified::owner(caller))
                }))?;
                let data = unique(
                    children(ty.child_by_field_name("body")?)
                        .filter(|n| field(*n, "name", src) == Some(member)),
                )?;
                // The field declaration has its own generic parameter scope,
                // separate from the impl that reads it.
                let base_owner = owner.split('<').next()?;
                (base == "self"
                    && !shadowed(data, src, base_owner)
                    && field(data, "type", src) == Some(owner))
                .then_some(())
            }
            "class_declaration" => {
                let data = unique(
                    children(method.parent()?).filter(|n| field(*n, "name", src) == Some(member)),
                )?;
                let ty = data
                    .child_by_field_name("type")
                    .and_then(|v| v.named_child(0));
                (base == "this"
                    && data.kind() == "public_field_definition"
                    && ty.is_none_or(|n| text(n, src) == owner)
                    && constructs(data, data.child_by_field_name("value")?, src, owner)
                    && stable(class, src, receiver, data))
                .then_some(())
            }
            "class_definition" => {
                let init = unique(
                    children(method.parent()?)
                        .filter(|n| field(*n, "name", src) == Some("__init__")),
                )?;
                let assign = unique(
                    children(init.child_by_field_name("body")?)
                        .filter_map(|n| n.named_child(0))
                        .filter(|n| {
                            n.kind() == "assignment" && field(*n, "left", src) == Some(receiver)
                        }),
                )?;
                (base == "self"
                    && constructs(init, assign.child_by_field_name("right")?, src, owner)
                    && stable(class, src, receiver, assign.child_by_field_name("left")?))
                .then_some(())
            }
            _ => None,
        }
    } else {
        let params = decl.child_by_field_name("parameters")?;
        for p in children(params) {
            let Some(id) = p
                .child_by_field_name("name")
                .or_else(|| p.child_by_field_name("pattern"))
                .or_else(|| {
                    (p.kind() == "typed_parameter")
                        .then(|| p.named_child(0))
                        .flatten()
                })
            else {
                continue;
            };
            if text(id, src) != receiver {
                continue;
            }
            let ty = field(p, "type", src)?
                .trim_start_matches(':')
                .trim_start()
                .trim_start_matches(['&', '*'])
                .trim_start_matches("mut ");
            return (ty == owner && stable(decl, src, receiver, id)).then_some(());
        }
        let local = unique(
            children(body)
                .filter(|n| {
                    n.kind() == "lexical_declaration"
                        && n.child(0).is_some_and(|c| c.kind() == "const")
                })
                .flat_map(children)
                .filter(|n| field(*n, "name", src) == Some(receiver)),
        )?;
        (constructs(decl, local.child_by_field_name("value")?, src, owner)
            && stable(decl, src, receiver, local.child_by_field_name("name")?))
        .then_some(())
    }
}

pub(super) fn matches(caller: &NodeInfo<'_>, target: &Candidate) -> bool {
    let owner = qualified::owner(target);
    if owner.is_empty()
        || caller.def.path != target.path
        || !caller
            .facts
            .receivers
            .iter()
            .any(|&(n, _)| n == target.name)
        || !caller.def.same_scope(target)
    {
        return false;
    }
    caller.facts.receivers.iter().any(|&(name, receiver)| {
        name == target.name
            && caller
                .def
                .with_body(|body, src| owner_matches(caller.def, body, src, receiver, owner))
                .is_some()
    })
}

// A reverse lookup must identify both ends. For cross-module Rust methods,
// require a root-level struct, an unambiguous import and an inherent impl.
// Keep the full type arguments when comparing the field and target.
pub(super) fn state_field(
    caller: &Candidate,
    receiver: &str,
    target: &Candidate,
    allowed: &HashSet<PathBuf>,
) -> Option<()> {
    let owner = qualified::owner(target);
    let rust = caller.kind == "function_item";
    if !receiver.starts_with("self.") && !receiver.starts_with("this.") {
        return None;
    }
    if rust {
        let (src, tree) = target.snapshot()?;
        let root = tree.root_node();
        let item = support::focus_node(root, target.lines)?
            .parent()?
            .parent()?;
        if item.kind() != "impl_item"
            || item.parent()? != root
            || item.child_by_field_name("trait").is_some()
        {
            return None;
        }
        unique(
            children(root)
                .filter(|n| n.kind() == "struct_item" && field(*n, "name", src) == Some(owner)),
        )?;
    }
    if caller.path != target.path {
        let (src, tree) = caller.snapshot()?;
        let root = tree.root_node();
        // A trait implementation may legitimately delegate to its own
        // struct's field. The target, in contrast, must be inherent.
        let item = support::focus_node(root, caller.lines)?
            .parent()?
            .parent()?;
        if !rust
            || item.kind() != "impl_item"
            || item.parent()? != root
            || children(root).any(|n| field(n, "name", src) == Some(owner))
        {
            return None;
        }
        // resolve drops ambiguous bindings, including competing imports.
        if !related::resolve(&caller.path, allowed, root, src)
            .iter()
            .any(|i| i.file == *target.path && i.local == owner && i.symbol == owner)
        {
            return None;
        }
    } else if !caller.same_scope(target) {
        return None;
    }
    caller.with_body(|body, src| {
        if shadowed(body, src, owner) {
            return None;
        }
        owner_matches(caller, body, src, receiver, &target.owner)
    })
}

// Accept a tail struct literal only when the exact field is initialized
// by the requested call at the already resolved source coordinate.
pub(super) fn initializes(
    factory: &Candidate,
    receiver: &str,
    target: &Candidate,
    names: &[&str],
) -> Option<()> {
    let member = receiver.strip_prefix("self.")?;
    factory.with_body(|body, src| {
        let expr = unique(children(body))?;
        if expr.kind() != "struct_expression" {
            return None;
        }
        let init = unique(
            children(expr.child_by_field_name("body")?)
                .filter(|n| field(*n, "field", src) == Some(member)),
        )?;
        let call = init.child_by_field_name("value")?;
        let name = field(call, "function", src)?;
        let line = call.start_position().row + 1;
        (names.contains(&name)
            && factory.links.iter().any(|(path, _, offset)| {
                *path == target.path
                    && factory.lines.0 + offset == line
                    && factory
                        .calls
                        .iter()
                        .filter(|(_, _, at)| at == offset)
                        .count()
                        == 1
            }))
        .then_some(())
    })
}
