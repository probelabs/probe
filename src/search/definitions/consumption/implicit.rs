//! Receiver and argument checks for guarded calls with no function field.
//! These spellings are evidence for a small preview in the same scope.
//! They do not establish runtime dispatch or file dependencies.
use super::*;

fn class_method(func: Node, src: &str) -> Option<bool> {
    if func.kind() == "singleton_method" {
        return (func.child_by_field_name("object")?.kind() == "self").then_some(true);
    }
    if func.kind() == "method" {
        let singleton = std::iter::successors(func.parent(), |n| n.parent())
            .take_while(|n| !matches!(n.kind(), "class" | "module"))
            .find(|n| n.kind() == "singleton_class");
        return match singleton {
            Some(scope) => (scope.child_by_field_name("value")?.kind() == "self").then_some(true),
            None => Some(false),
        };
    }
    if func.kind() != "function_declaration" {
        return None;
    }
    let mut cursor = func.walk();
    let class = func
        .children(&mut cursor)
        .take_while(|n| n.kind() != "func")
        .any(|n| {
            n.kind() == "class"
                || n.kind() == "modifiers"
                    && related::commonjs::named(n).any(|m| {
                        m.kind() == "property_modifier"
                            && matches!(text(m, src), "class" | "static")
                    })
        });
    Some(class)
}

// Swift captures a method value with foo(_:), which has the same tree
// shape as a call but no argument value. Require matching external labels.
fn swift_labels(call: Node, function: Node, src: &str) -> Option<()> {
    // Optional invocation can call a closure property. Trailing closures
    // supply additional arguments outside the parentheses.
    let suffix = call.named_child(1)?;
    if call.child_count() != 2 || suffix.named_child_count() != 1 {
        return None;
    }
    let arguments = suffix.named_child(0)?;
    if arguments.kind() != "value_arguments" {
        return None;
    }
    let mut params = related::commonjs::named(function).filter(|n| n.kind() == "parameter");
    for arg in related::commonjs::named(arguments).filter(|n| n.kind() == "value_argument") {
        arg.child_by_field_name("value")?;
        let param = params.next()?;
        let label = param
            .child_by_field_name("external_name")
            .or_else(|| param.child_by_field_name("name"))?;
        let supplied = arg
            .child_by_field_name("name")
            .map_or("_", |n| text(n, src));
        if text(label, src) != supplied {
            return None;
        }
    }
    // Conservatively allow omitted trailing defaults only.
    params
        .all(|p| p.next_sibling().is_some_and(|n| n.kind() == "="))
        .then_some(())
}

pub(super) fn effect(
    d: &Candidate,
    best: &Candidate,
    body: Node,
    src: &str,
) -> Option<(u8, usize, usize)> {
    let func = body.parent()?;
    let ruby = match (func.kind(), func.child_by_field_name("name")?.kind()) {
        ("method" | "singleton_method", "identifier") => true,
        ("function_declaration", "simple_identifier") => false,
        _ => return None,
    };
    if !d.can_call(best, false) {
        return None;
    }
    let root = std::iter::successors(Some(func), |n| n.parent()).last()?;
    let target = support::focus_node(root, best.lines)?;
    if text(wrapper(target), src) != best.code
        || class_method(func, src)? != class_method(target, src)?
    {
        return None;
    }
    let mut span = None;
    // Visit the bounded function including its parameters. A cap on raw
    // text matches could hide a later binding or call behind comments.
    let no_params = target
        .child_by_field_name("parameters")
        .is_none_or(|n| n.named_child_count() == 0);
    // Without parentheses Ruby can use a zero-argument method as a
    // statement or a predicate. Reject other slots such as setter targets.
    let bare_slot = |p: Node| {
        ruby && no_params
            && matches!(
                p.kind(),
                "then" | "else" | "if" | "unless" | "elsif" | "if_modifier" | "unless_modifier"
            )
    };
    let mut pending = vec![func];
    while let Some(id) = pending.pop() {
        if !matches!(id.kind(), "identifier" | "simple_identifier") {
            pending.extend(related::commonjs::named(id));
            continue;
        }
        if text(id, src).trim_matches('`') != best.name {
            continue;
        }
        let p = id.parent()?;
        let call = match p.kind() {
            "call" if p.child_by_field_name("method") == Some(id) => {
                if p.child_by_field_name("receiver")
                    .is_some_and(|r| r.kind() != "self")
                {
                    continue;
                }
                if p.child_by_field_name("arguments").is_none() && !bare_slot(p.parent()?) {
                    return None;
                }
                p
            }
            // A local binding elsewhere in this function will fail the
            // same occurrence check.
            _ if bare_slot(p) => id,
            "call_expression" if p.named_child(0) == Some(id) => p,
            "navigation_suffix" => {
                let access = p.parent()?;
                if access
                    .child_by_field_name("target")
                    .is_none_or(|n| n.kind() != "self_expression")
                {
                    continue;
                }
                access.parent()?
            }
            "value_argument_label" => continue,
            "prefix_expression" if text(p, src).starts_with('.') => continue,
            _ => return None,
        };
        if !ruby {
            if local_ops::swift_target(call) != Some(id) {
                return None;
            }
            swift_labels(call, target, src)?;
        }
        if std::iter::successors(call.parent(), |n| n.parent())
            .take_while(|n| *n != body)
            .any(|n| {
                matches!(
                    n.kind(),
                    "do_block" | "block" | "singleton_class" | "selector_expression"
                ) || n.kind() == "unary" && text(n, src).starts_with("defined?")
            })
        {
            continue;
        }
        let effect = guarded_effect(id, body, src)?;
        if span.is_some() && span != Some(effect) {
            return None;
        }
        span = Some(effect);
    }
    span
}
