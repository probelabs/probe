//! Recover a missing condition when a displayed operation sets a flag and
//! another method already on the page shows the effects of that condition.
use super::*;
use support::{range, text};

struct Method<'t, 's> {
    node: Node<'t>,
    body: Node<'t>,
    owner: &'s str,
    receiver: &'s str,
    name: &'s str,
}

fn method<'t, 's>(node: Node<'t>, src: &'s str) -> Option<Method<'t, 's>> {
    let (owner, receiver) = if let Some(list) = node.child_by_field_name("receiver") {
        // A Go value receiver changes only a copy. Do not resolve aliases,
        // embedded receivers or generic type arguments.
        let param = list.named_child(0)?;
        let pointer = param.child_by_field_name("type")?;
        let ty = pointer.named_child(0)?;
        if pointer.kind() != "pointer_type" || ty.kind() != "type_identifier" {
            return None;
        }
        (ty, text(param.child_by_field_name("name")?, src))
    } else {
        // Only inspect methods directly inside a top-level Java class.
        let class = node.parent()?.parent()?;
        if class.kind() != "class_declaration" || class.parent()?.kind() != "program" {
            return None;
        }
        (class.child_by_field_name("name")?, "this")
    };
    Some(Method {
        node,
        body: node.child_by_field_name("body")?,
        name: text(node.child_by_field_name("name")?, src),
        owner: text(owner, src),
        receiver,
    })
}

fn field<'s>(n: Node, receiver: &str, src: &'s str) -> Option<&'s str> {
    if !matches!(n.kind(), "selector_expression" | "field_access")
        || n.named_child_count() != 2
        || text(n.named_child(0)?, src) != receiver
    {
        return None;
    }
    Some(text(n.child_by_field_name("field")?, src))
}

fn write<'s>(n: Node, receiver: &str, src: &'s str) -> Option<&'s str> {
    if !matches!(n.kind(), "assignment_statement" | "assignment_expression") {
        return None;
    }
    let lhs = n.child_by_field_name("left")?;
    let rhs = n.child_by_field_name("right")?;
    if lhs.next_sibling()?.kind() != "=" || !matches!(text(rhs, src), "true" | "false") {
        return None;
    }
    let target = if lhs.kind() == "expression_list" && lhs.named_child_count() == 1 {
        lhs.named_child(0)?
    } else {
        lhs
    };
    field(target, receiver, src)
}

// The field itself must control the branch. A method argument, a property
// with a similar spelling or a reference in the body is insufficient.
fn reads(condition: Node, receiver: &str, key: &str, src: &str) -> bool {
    let mut stack = vec![condition];
    while let Some(n) = stack.pop() {
        match n.kind() {
            "parenthesized_expression" | "unary_expression" | "binary_expression" => {
                stack.extend(n.named_children(&mut n.walk()));
            }
            _ if field(n, receiver, src) == Some(key) => return true,
            _ => {}
        }
    }
    false
}

// A callback can capture a Go receiver. Reject all other uses of its name
// except a direct return, including rebinding and shadowing parameters.
fn stable(m: &Method, src: &str) -> bool {
    if m.receiver == "this" && m.node.child_by_field_name("receiver").is_none() {
        // Java marker annotations can identify tests or generated methods.
        return !text(m.node, src).contains('@');
    }
    let mut stack = vec![m.body];
    while let Some(n) = stack.pop() {
        if n.kind() == "identifier"
            && text(n, src) == m.receiver
            && !n.parent().is_some_and(|p| {
                p.child_by_field_name("operand") == Some(n) && p.kind() == "selector_expression"
                    || p.kind() == "expression_list"
                        && p.parent()
                            .is_some_and(|parent| parent.kind() == "return_statement")
            })
        {
            return false;
        }
        stack.extend(n.named_children(&mut n.walk()));
    }
    true
}

pub(super) fn missing(
    path: &str,
    src: &str,
    pair: &[String; 2],
    visible: &HashSet<usize>,
    printed: &HashSet<usize>,
) -> Option<Vec<usize>> {
    let ext = file_extension(Path::new(path));
    if !matches!(ext, "go" | "java") || !src.contains("if") {
        return None;
    }
    let tree = get_or_parse_tree_pooled(path, src, ext).ok()?;
    let root = tree.root_node();
    if root.has_error() || root.descendant_count() > 24000 {
        return None;
    }
    let lang = get_language_impl(ext)?;
    let mut stack = vec![root];
    let mut methods = Vec::new();
    while let Some(n) = stack.pop() {
        if n.kind() == "method_declaration" {
            if let Some(m) = method(n, src) {
                methods.push(m);
            }
        } else if matches!(
            n.kind(),
            "source_file" | "program" | "class_declaration" | "class_body"
        ) {
            stack.extend(n.named_children(&mut n.walk()));
        }
    }
    let mut writes = HashSet::new();
    for m in &methods {
        if !pair.iter().any(|s| s == m.name)
            || !visible.contains(&range(m.node).0)
            || !stable(m, src)
        {
            continue;
        }
        // Accept only a direct assignment in the method's outer block.
        let mut stack = vec![m.body];
        while let Some(n) = stack.pop() {
            if matches!(
                n.kind(),
                "block" | "statement_list" | "expression_statement"
            ) {
                if n == m.body || n.kind() != "block" {
                    stack.extend(n.named_children(&mut n.walk()));
                }
            } else if let Some(key) = write(n, m.receiver, src) {
                let (a, b) = range(n);
                if (a..=b).all(|i| visible.contains(&i))
                    && definitions::test_free(&tree, src, lang.as_ref(), range(m.node))
                {
                    writes.insert((m.owner, key));
                }
            }
        }
    }
    if writes.len() != 1 {
        return None;
    }
    let (owner, key) = writes.into_iter().next()?;
    let mut result = None;
    for m in methods {
        let (a, b) = range(m.node);
        if m.owner != owner
            || pair.iter().any(|s| s == m.name)
            || b - a >= 32
            || m.node.byte_range().len() > 2300
            || !(a..=b).any(|i| visible.contains(&i))
            || !isolated(m.node, src)
            || !stable(&m, src)
        {
            continue;
        }
        let mut linked = false;
        let mut stack = vec![m.body];
        while let Some(n) = stack.pop() {
            if n.kind() == "class_body" {
                continue;
            }
            if n.kind() == "if_statement" {
                let condition = n.child_by_field_name("condition")?;
                let (lo, hi) = range(n.child_by_field_name("consequence")?);
                if !printed.contains(&range(condition).0)
                    && !visible.contains(&range(condition).0)
                    && (lo + 1..hi).any(|i| visible.contains(&i))
                    && reads(condition, m.receiver, key, src)
                {
                    linked = true;
                }
            }
            stack.extend(n.named_children(&mut n.walk()));
        }
        if linked {
            if result.is_some()
                || text(m.node, src)
                    .chars()
                    .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
                || !definitions::test_free(&tree, src, lang.as_ref(), (a, b))
            {
                return None;
            }
            let missing = (a..=b)
                .filter(|n| !visible.contains(n) && !printed.contains(n))
                .collect();
            result = Some(missing);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    const GO: &str = r#"package jobs
type Queue struct{ active bool }
func (q *Queue) Enable() *Queue {
    q.active = true
    return q
}
func (r *Queue) Submit() {
    enqueue(func(){
        if ready() && r.active {
            flush()
        }
    })
}"#;

    fn repair(src: &str) -> Option<Vec<usize>> {
        missing(
            "jobs.go",
            src,
            &["Enable".into(), "Check".into()],
            &HashSet::from([3, 4, 10]),
            &HashSet::from([3, 4, 10, 11]),
        )
    }

    #[test]
    fn visible_effect_in_a_callback_links_only_to_the_captured_receiver() {
        assert_eq!(repair(GO), Some(vec![7, 8, 9, 12, 13]));
        for source in [
            GO.replace("func()", "func(r *Queue)"),
            GO.replace("(r *Queue)", "(r *Other)"),
            GO.replace("(q *Queue)", "(q Queue)"),
            GO.replace("r.active", "r.other"),
            GO.replace("r.active", "probe(r.active)"),
            GO.replace("q.active = true", "q = other; q.active = true"),
            GO.replace(
                "ready()",
                &format!("{}ready()", "predicate() && ".repeat(200)),
            ),
        ] {
            assert!(repair(&source).is_none(), "{source}");
        }
    }

    #[test]
    fn java_requires_explicit_this_and_a_visible_effect() {
        let src = r#"class Queue {
    boolean active;
    void enable() {
        this.active = true;
    }
    void submit() {
        if (this.active) {
            flush();
        }
    }
}"#;
        let check = |s: &str, n| {
            let seen = HashSet::from([3, 4, n]);
            missing(
                "Queue.java",
                s,
                &["enable".into(), "check".into()],
                &seen,
                &seen,
            )
        };
        assert_eq!(check(src, 8), Some(vec![6, 7, 9, 10]));
        assert!(check(src, 6).is_none());
        assert!(check(&src.replace("if (this.", "if (other."), 8).is_none());
        assert!(check(&src.replace("void submit()", "@Test void submit()"), 8).is_none());
    }
}
