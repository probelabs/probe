//! Identify locals introduced by iterating directly over a matched call.
use super::*;

/// The iterable must be the call itself. A call used in a filter, argument,
/// receiver or loop body does not establish what is being iterated.
pub(super) fn iteration<'a>(call: Node<'a>) -> Option<(Node<'a>, Vec<Node<'a>>, Node<'a>)> {
    if !matches!(
        call.kind(),
        "call" | "call_expression" | "method_invocation" | "invocation_expression"
    ) {
        return None;
    }
    let clause = call.parent()?;
    let (loop_node, binding, iterable) = match clause.kind() {
        "range_clause" => {
            // Go also allows assigning to existing targets with '='.
            if !clause
                .children(&mut clause.walk())
                .any(|n| n.kind() == ":=")
            {
                return None;
            }
            (clause.parent()?, "left", "right")
        }
        "for_in_statement" => {
            // JS for-in enumerates keys. Avoid writes to an outer variable.
            if clause.child_by_field_name("operator")?.kind() != "of"
                || !matches!(clause.child_by_field_name("kind")?.kind(), "const" | "let")
            {
                return None;
            }
            (clause, "left", "right")
        }
        "for_statement" | "foreach_statement" => (clause, "left", "right"),
        "enhanced_for_statement" => (clause, "name", "value"),
        "for_expression" => (clause, "pattern", "value"),
        _ => return None,
    };
    if loop_node.has_error() || clause.child_by_field_name(iterable)? != call {
        return None;
    }
    let left = clause.child_by_field_name(binding)?;
    let names = match left.kind() {
        "identifier" => vec![left],
        "expression_list" | "pattern_list" | "tuple_pattern" | "array_pattern"
        | "tuple_expression" => {
            if !(1..=4).contains(&left.named_child_count()) {
                return None;
            }
            let mut names = Vec::new();
            for part in left.named_children(&mut left.walk()) {
                // Typed C# deconstruction has an argument around each
                // declaration. Reject tuples of expressions and nested patterns.
                let name = if left.kind() == "tuple_expression" {
                    if part.kind() != "argument" || part.child_count() != 1 {
                        return None;
                    }
                    let decl = part.named_child(0)?;
                    if decl.kind() != "declaration_expression" {
                        return None;
                    }
                    decl.child_by_field_name("name")?
                } else {
                    part
                };
                if !matches!(name.kind(), "identifier" | "_") {
                    return None;
                }
                names.push(name);
            }
            names
        }
        _ => return None,
    };
    Some((loop_node, names, loop_node.child_by_field_name("body")?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(path: &str, code: &str, expected: &[&str]) {
        let src = OutlineSource::new(path, code);
        let root = src.tree.as_ref().unwrap().root_node();
        assert!(!root.has_error(), "{path}: {code}");
        let start = code.find("items(").unwrap();
        let call = root
            .named_descendant_for_byte_range(start, start + "items(".len())
            .unwrap();
        if expected.is_empty() {
            assert!(iteration(call).is_none(), "{path}: {code}");
            return;
        }
        let (owner, names, body) = iteration(call).unwrap_or_else(|| panic!("{path}: {code}"));
        assert_eq!(body.parent(), Some(owner));
        assert!(text(body, code).contains("consume"));
        assert_eq!(
            names.into_iter().map(|n| text(n, code)).collect::<Vec<_>>(),
            expected
        );
    }

    #[test]
    fn direct_iterables_select_simple_loop_bindings() {
        check("read.js", "for (const x of items()) consume(x);", &["x"]);
        check(
            "read.py",
            "for key, x in items():\n    consume(x)",
            &["key", "x"],
        );
        check(
            "read.go",
            "package files\nfunc run(){ for i,x := range items() { consume(x) } }\n",
            &["i", "x"],
        );
        check(
            "read.rs",
            "fn run(){ for x in items() { consume(x); } }",
            &["x"],
        );
        check(
            "Read.java",
            "class Read { void run(){ for (Item x : items()) consume(x); } }",
            &["x"],
        );
        check(
            "Read.cs",
            "class Read { async Task Run(){ await foreach (var x in items()) consume(x); } }",
            &["x"],
        );
        check("Read.cs", "class Read { async Task Run(){ await foreach ((bool ok, Item x) in items()) consume(x); } }", &["ok","x"]);
    }

    #[test]
    fn other_calls_and_ambiguous_targets_do_not_bind() {
        for code in [
            "for (const x of wrap(items())) consume(x);",
            "for (const x of items().filter(fn)) consume(x);",
            "for (const x of xs) items(x);",
            "for (const x in items()) consume(x);",
            "for (x of items()) consume(x);",
            "for (const {x} of items()) consume(x);",
        ] {
            check("read.js", code, &[]);
        }
        check(
            "read.go",
            "package files\nfunc run(){ for i,x = range items() { consume(x) } }\n",
            &[],
        );
        check(
            "read.py",
            "for key, (x, y) in items():\n    consume(x)",
            &[],
        );
    }
}
