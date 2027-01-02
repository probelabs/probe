//! Additional veto for an already resolved, same-file direct call. Only
//! promote simple bindings. Unknown uses can replace or shadow the callee.
use super::*;

fn invoked(id: Node<'_>) -> bool {
    let Some(parent) = id.parent() else {
        return false;
    };
    let callee = if ["attribute", "property", "field", "name"]
        .iter()
        .any(|key| parent.child_by_field_name(key) == Some(id))
        && matches!(
            parent.kind(),
            "attribute"
                | "member_expression"
                | "field_expression"
                | "selector_expression"
                | "scoped_identifier"
        ) {
        parent
    } else {
        id
    };
    callee
        .parent()
        .is_some_and(|p| p.child_by_field_name("function") == Some(callee))
}

pub(super) fn certain(a: &Candidate, b: &Candidate, member: bool) -> bool {
    let Some((src, tree)) = a.snapshot() else {
        return false;
    };
    let root = tree.root_node();
    if root.has_error() || root.descendant_count() > 24_000 || src.len() > 256 * 1024 {
        return false;
    }
    let (Some(caller), Some(target)) = (
        support::focus_node(root, a.lines),
        support::focus_node(root, b.lines),
    ) else {
        return false;
    };
    let Some(declaration) = function_name(target) else {
        return false;
    };
    if support::text(wrapper(caller), src) != a.code
        || support::text(wrapper(target), src) != b.code
        || support::text(declaration, src) != b.name
        || [caller, target].iter().any(|n| {
            n.parent()
                .is_some_and(|p| p.kind() == "decorated_definition")
        })
    {
        return false;
    }
    let ext = a.path.extension().and_then(|s| s.to_str());
    let dynamic = matches!(
        ext,
        Some("py" | "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs")
    );
    // In Go a short declaration can bind a different receiver inside a
    // branch. Python allows rebinding the first parameter outright.
    let receiver = if member && matches!(ext, Some("go" | "py")) {
        let Some(id) = support::receiver_binding(caller, src) else {
            return false;
        };
        Some((id, support::text(id, src)))
    } else {
        None
    };
    let mut pending = vec![root];
    let mut cursor = root.walk();
    while let Some(node) = pending.pop() {
        if matches!(node.kind(), "wildcard_import" | "use_wildcard") {
            return false;
        }
        // Bracket writes, setattr and defineProperty can name the method
        // with a string instead of an identifier.
        if dynamic && node.kind() == "string" && support::text(node, src).contains(&b.name) {
            return false;
        }
        pending.extend(node.named_children(&mut cursor));
        if node.named_child_count() != 0 || node == declaration || node.kind().contains("comment") {
            continue;
        }
        let name = support::text(node, src);
        let Some(parent) = node.parent() else {
            continue;
        };
        if let Some((id, receiver)) = receiver {
            if name == receiver
                && node != id
                && caller.start_byte() <= node.start_byte()
                && node.end_byte() <= caller.end_byte()
                && parent.child_by_field_name("operand") != Some(node)
                && parent.child_by_field_name("object") != Some(node)
            {
                return false;
            }
        }
        if name != b.name || invoked(node) {
            continue;
        }
        // A method of another type cannot rebind this declaration.
        if function_name(parent) == Some(node) {
            let (owner, _, local) = evidence::owner(parent, src);
            if !local && !owner.is_empty() && owner != b.owner {
                continue;
            }
        }
        return false;
    }
    true
}
