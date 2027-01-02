//! A literal alias next to its target can explain how two displayed
//! methods connect. Show source evidence without claiming runtime dispatch.
use super::*;
use support::{range, text};

fn field<'a>(node: Node<'_>, key: &str, src: &'a str) -> Option<&'a str> {
    Some(text(node.child_by_field_name(key)?, src))
}

// Only count a receiverless invocation in this method, never in a block
// with a potentially rebound self, a nested method or a string.
fn invokes(method: Node<'_>, src: &str, id: &str) -> bool {
    let mut todo = vec![method];
    while let Some(node) = todo.pop() {
        if node.kind() == "call"
            && node.child_by_field_name("receiver").is_none()
            && field(node, "method", src) == Some(id)
        {
            return true;
        }
        let scope = matches!(
            node.kind(),
            "method" | "singleton_method" | "class" | "module"
        );
        if node != method && (scope || matches!(node.kind(), "block" | "do_block" | "lambda")) {
            continue;
        }
        let mut cursor = node.walk();
        todo.extend(node.named_children(&mut cursor));
    }
    false
}

fn conflicts(scope: Node<'_>, alias: Node<'_>, src: &str, id: &str) -> bool {
    let mut todo = vec![scope];
    while let Some(node) = todo.pop() {
        if node == alias {
            continue;
        }
        if node.kind() == "undef"
            && node
                .named_children(&mut node.walk())
                .any(|n| text(n, src).trim_start_matches(':') == id)
        {
            return true;
        }
        if matches!(node.kind(), "alias" | "method" | "singleton_method")
            && field(node, "name", src).is_some_and(|n| {
                matches!(n.trim_start_matches(':'), "alias_method")
                    || n.trim_start_matches(':') == id
            })
        {
            return true;
        }
        if node.kind() == "call"
            && matches!(
                field(node, "method", src),
                Some("alias_method" | "define_method" | "remove_method" | "undef_method")
            )
        {
            let name = node
                .child_by_field_name("arguments")
                .and_then(|a| a.named_child(0));
            if name.is_none_or(|n| {
                text(n, src).trim_matches([':', '"', '\'']) == id
                    || (node.parent() == Some(scope) && n.kind() != "simple_symbol")
            }) {
                return true;
            }
        }
        let mut cursor = node.walk();
        todo.extend(node.named_children(&mut cursor));
    }
    false
}

fn find(out: &[SearchResult], docs: &[Candidate], intent: &Intent) -> Option<SearchResult> {
    let first = docs.first()?;
    if first.path.extension()? != "rb" || first.owner.is_empty() || first.test {
        return None;
    }
    let (src, tree) = first.snapshot()?;
    if !src.contains("alias_method") {
        return None;
    }
    let method = |d: &Candidate| {
        let n = support::focus_node(tree.root_node(), d.lines)?;
        (n.kind() == "method" && !n.has_error() && text(n, src) == d.code).then_some(n)
    };
    let visible = docs
        .iter()
        .filter(|d| {
            d.path == first.path
                && d.owner == first.owner
                && !d.ambiguous
                && term_mask(&d.name, &intent.terms) != 0
                && out.iter().any(|h| {
                    h.lines == d.lines
                        && h.code == d.code
                        && Path::new(&h.file) == d.path.as_path()
                        && matches!(
                            h.context_role,
                            Some(ContextRole::Primary | ContextRole::Support)
                        )
                })
        })
        .filter_map(method)
        .collect::<Vec<_>>();
    if visible.len() < 2 {
        return None;
    }
    let mut found = None;
    for d in docs.iter().take(64) {
        if d.path != first.path
            || d.owner != first.owner
            || d.ambiguous
            || d.test
            || d.lines.1 - d.lines.0 >= 19
            || d.code.len() > 2000
            || out.iter().any(|h| {
                Path::new(&h.file) == d.path.as_path()
                    && h.lines.0 <= d.lines.1 + 1
                    && h.lines.1 >= d.lines.0
            })
        {
            continue;
        }
        let Some(n) = method(d) else { continue };
        let Some(alias) = n.next_named_sibling() else {
            continue;
        };
        let scope = n.parent()?;
        let row = d.lines.1 + 1;
        if scope.kind() != "body_statement"
            || !matches!(scope.parent()?.kind(), "class" | "module")
            || alias.kind() != "call"
            || range(alias) != (row, row)
            || field(alias, "method", src) != Some("alias_method")
            || alias.child_by_field_name("receiver").is_some()
            || alias.child_by_field_name("block").is_some()
            || alias.has_error()
        {
            continue;
        }
        let args = alias.child_by_field_name("arguments")?;
        let (a, b) = (args.named_child(0)?, args.named_child(1)?);
        if args.named_child_count() != 2
            || a.kind() != "simple_symbol"
            || b.kind() != "simple_symbol"
            || text(b, src).strip_prefix(':')? != d.name
        {
            continue;
        }
        let id = text(a, src).strip_prefix(':')?;
        let line = src.lines().nth(row - 1)?;
        if line.trim() != text(alias, src) || conflicts(scope, alias, src, id) {
            continue;
        }
        let local = |v: Node<'_>| {
            let Some(parent) = v.parent() else {
                return false;
            };
            parent == scope
                || (parent.kind() == "argument_list"
                    && parent.parent().is_some_and(|call| {
                        call.parent() == Some(scope)
                            && call.child_by_field_name("receiver").is_none()
                            && matches!(
                                field(call, "method", src),
                                Some("public" | "private" | "protected")
                            )
                    }))
        };
        if visible.iter().any(|&caller| {
            local(caller)
                && invokes(caller, src, id)
                && visible.iter().any(|&dest| {
                    dest != caller
                        && local(dest)
                        && field(dest, "name", src).is_some_and(|name| invokes(n, src, name))
                })
        }) {
            if found.is_some() {
                return None;
            }
            let mut hit = result(d, ContextRole::Support, intent);
            hit.lines.1 = row;
            hit.code.push('\n');
            hit.code.push_str(line);
            found = Some(hit);
        }
    }
    found
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
) {
    if out.len() < 2 || out.len() >= options.max_results.unwrap_or(usize::MAX) {
        return;
    }
    if let Some(hit) = find(out, docs, intent).filter(|h| fits_page(out, None, &h.code, options)) {
        out.push(hit);
    }
}
