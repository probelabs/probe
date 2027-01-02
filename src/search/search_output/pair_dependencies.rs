//! Bounded local edges for operations the user named. These rows show
//! source evidence, and do not make claims about dynamic dispatch.
use super::*;

// A returned call can delegate its decision to a function argument.
// Show only the returned expression as a unit. Leave
// arbitrarily large callbacks and unrelated nested functions compact.
pub(super) fn returned(
    f: Node,
    src: &OutlineSource,
    shown: &HashSet<usize>,
) -> Option<(usize, usize)> {
    let body = f.child_by_field_name("body")?;
    let ret = body
        .named_children(&mut body.walk())
        .filter(|n| !is_comment_node(n))
        .last()?;
    let (a, b) = range(ret);
    if ret.kind() != "return_statement" || !shown.contains(&a) || b - a > LIMIT {
        return None;
    }
    let call = ret.named_child(0)?;
    let args = call.child_by_field_name("arguments")?;
    if !matches!(call.kind(), "call" | "call_expression") || !isolated(ret, src.text) {
        return None;
    }
    for arg in args.named_children(&mut args.walk()) {
        if !continuity::callable(arg.kind()) {
            continue;
        }
        let Some(body) = arg.child_by_field_name("body") else {
            continue;
        };
        let mut pending = vec![body];
        while let Some(n) = pending.pop() {
            if continuity::callable(n.kind()) {
                continue;
            }
            if is_guard(n.kind()) && !shown.contains(&range(n).0) {
                return Some((a + 1, b));
            }
            pending.extend(n.named_children(&mut n.walk()));
        }
    }
    None
}

// The receiver may have a different local name in each method.
pub(super) fn field<'s>(n: Node, owner: Node, src: &'s str) -> Option<&'s str> {
    let obj = n
        .child_by_field_name("operand")
        .or_else(|| n.child_by_field_name("object"))?;
    let attr = n
        .child_by_field_name("field")
        .or_else(|| n.child_by_field_name("attribute"))?;
    (text(obj, src) == text(owner, src)).then(|| text(attr, src))
}

fn guarded_change(
    f: Node,
    caller: Node,
    site: usize,
    src: &OutlineSource,
    shown: &HashSet<usize>,
) -> Option<bool> {
    let owner = support::receiver_binding(f, src.text)?;
    let other = support::receiver_binding(caller, src.text)?;
    let mut body = f.child_by_field_name("body")?;
    if body.named_child_count() == 1 && body.named_child(0)?.kind() == "statement_list" {
        body = body.named_child(0)?;
    }
    if body.named_child_count() != 1 {
        return None;
    }
    let left = single_binding(body.named_child(0)?)?;
    let changed = field(left, owner, src.text)?;
    let at = src.node_at(site)?;
    for ancestor in std::iter::successors(Some(at), |n| n.parent()).take_while(|&n| n != caller) {
        if continuity::callable(ancestor.kind()) {
            return None;
        }
        let Some(test) = ancestor.child_by_field_name("condition") else {
            continue;
        };
        let (a, b) = range(test);
        if !is_guard(ancestor.kind()) || !(a..=b).all(|i| shown.contains(&i)) {
            continue;
        }
        let mut fields = vec![test];
        while let Some(expr) = fields.pop() {
            if continuity::callable(expr.kind()) {
                continue;
            }
            fields.extend(expr.named_children(&mut expr.walk()));
            if field(expr, other, src.text) == Some(changed) {
                return Some(true);
            }
        }
    }
    None
}

pub(super) fn support_spans(
    ops: [Node; 2],
    src: &OutlineSource,
    shown: &HashSet<usize>,
) -> Option<Vec<(usize, usize)>> {
    let scope = invocation::declaration_scope(ops[0])?;
    if scope != invocation::declaration_scope(ops[1])?
        || scope.has_error()
        || scope.descendant_count() > 40000
    {
        return None;
    }
    let zero: HashSet<_> = shown.iter().filter_map(|i| i.checked_sub(1)).collect();
    let links = ops.map(|f| {
        let mut args = HashSet::new();
        let (refs, sites) =
            support::references_with_sites(f, src.text, Some(&zero), |key, node| {
                if node
                    .parent()
                    .is_some_and(|p| p.kind() == "arguments" && range(p).0 == range(p).1)
                {
                    args.insert(key);
                }
            });
        args.retain(|key| refs.get(key) == Some(&true));
        (args, sites)
    });
    let mut choices = Vec::new();
    let mut left = LIMIT;
    let mut inspected = 0;
    for child in scope.named_children(&mut scope.walk()) {
        let target = support::unwrap_declaration(child);
        if ops.contains(&target) || !is_function(target.kind()) {
            continue;
        }
        let Some(id) = function_name(target) else {
            continue;
        };
        let name = text(id, src.text);
        let (a, b) = range(target);
        if b - a >= LIMIT || (a..=b).any(|i| shown.contains(&i)) || !isolated(target, src.text) {
            continue;
        }
        for member in [false, true] {
            let key = (name, member);
            if !links
                .iter()
                .any(|(args, sites)| args.contains(&key) || sites.contains_key(&key))
            {
                continue;
            }
            inspected += 1;
            if inspected > 12 {
                return None;
            }
            let sites =
                [0, 1].map(|i| {
                    links[i].1.get(&key).copied().filter(|_| {
                        invocation::same_owner(target, ops[i], member, src) == Some(true)
                    })
                });
            // A named callback is relevant source, not a direct call edge.
            let Some(body) = target.child_by_field_name("body") else {
                continue;
            };
            let callback = !member
                && body.named_child_count() == 1
                && body.named_child(0)?.kind() == "return_statement"
                && (0..2).any(|i| {
                    links[i].0.contains(&key)
                        && invocation::same_owner(target, ops[i], false, src) == Some(true)
                });
            if !callback && sites.iter().all(Option::is_none) {
                continue;
            }
            let mut pending = vec![body];
            let mut branch = false;
            let mut result = false;
            while let Some(n) = pending.pop() {
                if continuity::callable(n.kind()) {
                    continue;
                }
                branch |= is_guard(n.kind());
                result |= is_exit(n);
                pending.extend(n.named_children(&mut n.walk()));
            }
            // Only expand a decision needed by both operations, or
            // a guarded update to the very field being tested.
            let relevant = callback
                || branch && result && sites.iter().all(Option::is_some)
                || member
                    && b - a <= 4
                    && sites.into_iter().enumerate().any(|(i, site)| {
                        site.and_then(|s| guarded_change(target, ops[i], s, src, shown))
                            == Some(true)
                    });
            if relevant
                && invocation::unique(target, name, src.text)
                && definitions::test_free(
                    src.tree.as_ref()?,
                    src.text,
                    src.language.as_deref()?,
                    (a, b),
                )
            {
                left = left.checked_sub(b - a + 1)?;
                choices.push((a, b));
                break;
            }
        }
    }
    (!choices.is_empty()).then_some(choices)
}
