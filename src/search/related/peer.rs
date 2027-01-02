//! Verify a call on the current Go receiver across two files in one package.
//! Used in both directions, with the caller always passed first.
use super::*;
pub(in crate::search) mod field;

fn calls_receiver(method: Node, src: &str, name: &str) -> Option<bool> {
    let receiver = method
        .child_by_field_name("receiver")?
        .named_child(0)?
        .child_by_field_name("name")?;
    let receiver = text(receiver, src);
    if receiver == "_" {
        return None;
    }
    let mut stack = vec![method.child_by_field_name("body")?];
    let mut cursor = method.walk();
    let mut called = false;
    while let Some(n) = stack.pop() {
        // A closure has a separate binding environment.
        if n.kind() == "func_literal" {
            continue;
        }
        // Conservatively decline if a local can shadow the receiver, even
        // in another branch. Ordinary assignment preserves receiver type.
        let field = match n.kind() {
            "var_spec" | "const_spec" | "type_spec" | "type_alias" => Some("name"),
            "short_var_declaration" | "range_clause" | "receive_statement" => Some("left"),
            "type_switch_statement" => Some("alias"),
            _ => None,
        };
        if let Some(field) = field {
            if n.children_by_field_name(field, &mut cursor)
                .any(|binding| has_identifier(text(binding, src), receiver))
            {
                return None;
            }
        }
        if n.kind() == "call_expression" {
            let f = n.child_by_field_name("function")?;
            if f.kind() == "selector_expression"
                && text(f.child_by_field_name("operand")?, src) == receiver
                && text(f.child_by_field_name("field")?, src) == name
            {
                called = true;
            }
        }
        stack.extend(n.named_children(&mut cursor));
    }
    Some(called)
}

pub(in crate::search) fn go_method(
    caller: &Path,
    caller_lines: (usize, usize),
    callee: &Path,
    callee_lines: (usize, usize),
    allowed: &HashSet<PathBuf>,
    allow_tests: bool,
) -> bool {
    let in_scope = |p: &Path| {
        p.parent() == caller.parent()
            && p.extension().is_some_and(|s| s == "go")
            && (allow_tests || !is_test_file(p))
    };
    if caller == callee
        || ![caller, callee]
            .iter()
            .all(|&p| allowed.contains(p) && in_scope(p))
    {
        return false;
    }
    let verify = || -> Option<bool> {
        let (source, tree) = parse(caller)?;
        let (target, target_tree) = parse(callee)?;
        let from = focus_node(tree.root_node(), caller_lines)?;
        let to = focus_node(target_tree.root_node(), callee_lines)?;
        let lang = get_language_impl("go")?;
        let package = go_package(tree.root_node(), &source)?;
        let owner = lang.get_receiver_type(&from, source.as_bytes())?;
        let name = text(to.child_by_field_name("name")?, &target);
        if go_package(target_tree.root_node(), &target)? != package
            || lang.get_receiver_type(&to, target.as_bytes())? != owner
            || !allow_tests
                && (lang.is_test_node(&from, source.as_bytes())
                    || lang.is_test_node(&to, target.as_bytes()))
            || !calls_receiver(from, &source, name)?
        {
            return None;
        }

        // A matching method in another build variant makes the edge
        // ambiguous. Check the full admitted package, including both endpoints.
        let mut matches = 0;
        let mut check = |root: Node, src: &str| -> Option<()> {
            if root.has_error() {
                return None;
            }
            if go_package(root, src)? == package {
                let mut cursor = root.walk();
                for n in root.named_children(&mut cursor) {
                    if n.kind() == "method_declaration"
                        && text(n.child_by_field_name("name")?, src) == name
                        && lang.get_receiver_type(&n, src.as_bytes())? == owner
                    {
                        matches += 1;
                    }
                }
            }
            Some(())
        };
        check(tree.root_node(), &source)?;
        check(target_tree.root_node(), &target)?;
        let mut bytes = MAX_GO_BYTES.checked_sub((source.len() + target.len()) as u64)?;
        let mut scan = MAX_GO_SCAN;
        for (i, p) in allowed
            .iter()
            .filter(|p| in_scope(p) && p.as_path() != caller && p.as_path() != callee)
            .enumerate()
        {
            if i >= MAX_GO_SIBLINGS || !p.symlink_metadata().ok()?.is_file() {
                return None;
            }
            let src = scan_large_go(p, &mut scan)?;
            if !has_identifier(&src, name) {
                continue;
            }
            if src.len() as u64 > MAX_BYTES {
                return None;
            }
            bytes = bytes.checked_sub(src.len() as u64)?;
            let t = get_or_parse_tree_pooled(&p.to_string_lossy(), &src, "go").ok()?;
            check(t.root_node(), &src)?;
        }
        Some(matches == 1)
    };
    verify().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn peer_receiver_requires_unique_package_binding() {
        let temp = tempfile::tempdir().unwrap();
        let a = temp.path().join("caller.go");
        let b = temp.path().join("callee.go");
        let c = temp.path().join("other.go");
        let files = HashSet::from([a.clone(), b.clone(), c.clone()]);
        let matches = || go_method(&a, (2, 2), &b, (2, 2), &files, false);
        let method = "package app\nfunc (q Queue) push() {}\n";
        fs::write(&b, method).unwrap();
        fs::write(&c, "package app\nfunc (o Other) push() {}\n").unwrap();
        for body in [
            "other.push()",
            "if ok { q := other; q.push() }",
            "f := func() { q.push() }",
        ] {
            fs::write(
                &a,
                format!("package app\nfunc (q *Queue) run() {{ {body} }}\n"),
            )
            .unwrap();
            assert!(!matches(), "{body}");
        }
        fs::write(&a, "package app\nfunc (q *Queue) run() { q.push() }\n").unwrap();
        assert!(matches());
        assert!(!go_method(
            &a,
            (2, 2),
            &b,
            (2, 2),
            &HashSet::from([a.clone()]),
            false
        ));
        fs::write(&b, method.replace("package app", "package other")).unwrap();
        assert!(!matches());
        fs::write(&b, method).unwrap();
        fs::write(&c, method).unwrap();
        assert!(!matches());
    }
}
