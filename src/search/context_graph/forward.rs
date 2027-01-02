//! Direct pair forwarding. Resolve only simple same-package fields from the
//! supplied syntax trees. Neither query names nor nearby text prove an edge.
use crate::language::get_or_parse_tree_pooled;
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};
use tree_sitter::{Node, Tree};

fn parse(path: &Path, src: &str) -> Option<Tree> {
    let ext = path.extension()?.to_str()?;
    if !matches!(ext, "go" | "java") {
        return None;
    }
    let tree = get_or_parse_tree_pooled(path.to_str()?, src, ext).ok()?;
    (!tree.root_node().has_error()).then_some(tree)
}

fn token<'s>(n: Node, field: &str, src: &'s str) -> Option<&'s str> {
    n.child_by_field_name(field)?.utf8_text(src.as_bytes()).ok()
}

fn simple_type<'s>(n: Node, src: &'s str) -> Option<&'s str> {
    let mut ty = n.child_by_field_name("type")?;
    if ty.kind() == "pointer_type" {
        ty = ty.named_child(0)?;
    }
    (ty.kind() == "type_identifier")
        .then(|| ty.utf8_text(src.as_bytes()).ok())
        .flatten()
}

struct Owner<'t, 's> {
    name: &'s str,
    fields: Node<'t>,
    methods: [(&'s str, Node<'t>); 2],
    declared: HashMap<&'s str, Node<'t>>,
}

// Walk only top-level declarations. Decline overloads, generic owners,
// nested classes and imports that could introduce unqualified type names.
fn owner<'t, 's>(
    root: Node<'t>,
    src: &'s str,
    pair: &[String; 2],
    verified: &HashSet<usize>,
) -> Option<Owner<'t, 's>> {
    let mut declared = HashMap::new();
    let mut methods = [None; 2];
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        match n.kind() {
            "source_file" | "program" | "type_declaration" | "class_body" | "import_spec_list" => {}
            "import_declaration" if root.kind() == "source_file" => {}
            "import_declaration"
            | "interface_declaration"
            | "enum_declaration"
            | "record_declaration" => return None,
            "import_spec"
                if n.child_by_field_name("name")
                    .is_some_and(|id| id.kind() == "dot") =>
            {
                return None
            }
            "type_spec" | "type_alias" | "class_declaration" => {
                if declared.insert(token(n, "name", src)?, n).is_some() {
                    return None;
                }
                if n.kind() != "class_declaration" {
                    continue;
                }
                if n.parent()? != root
                    || n.child_by_field_name("superclass").is_some()
                    || n.child_by_field_name("interfaces").is_some()
                {
                    return None;
                }
            }
            "method_declaration" => {
                let key = token(n, "name", src)?;
                let Some(i) = pair.iter().position(|s| s == key) else {
                    continue;
                };
                let start = n.start_position().row + 1;
                let end = n.child_by_field_name("name")?.end_position().row + 1;
                if methods[i].is_some() || !(start..=end).all(|line| verified.contains(&line)) {
                    return None;
                }
                let (ty, receiver) = if let Some(list) = n.child_by_field_name("receiver") {
                    let param = list.named_child(0)?;
                    (simple_type(param, src)?, token(param, "name", src)?)
                } else {
                    (token(n.parent()?.parent()?, "name", src)?, "this")
                };
                methods[i] = Some((ty, (receiver, n.child_by_field_name("body")?)));
                continue;
            }
            _ => continue,
        }
        stack.extend(n.named_children(&mut n.walk()));
    }
    let (ty, first) = methods[0]?;
    let (other, second) = methods[1]?;
    let declaration = *declared.get(ty)?;
    if ty != other || declaration.child_by_field_name("type_parameters").is_some() {
        return None;
    }
    let fields = match declaration.kind() {
        "class_declaration" => declaration.child_by_field_name("body")?,
        "type_spec" => declaration
            .child_by_field_name("type")?
            .named_child(0)
            .filter(|n| n.kind() == "field_declaration_list")?,
        _ => return None,
    };
    Some(Owner {
        name: ty,
        fields,
        methods: [first, second],
        declared,
    })
}

pub(in crate::search) fn target(
    path: &Path,
    text: &str,
    pair: &[String; 2],
    verified: &HashSet<usize>,
) -> Option<String> {
    let tree = parse(path, text)?;
    let caller = owner(tree.root_node(), text, pair, verified)?;
    let mut fields = HashMap::new();
    for field in caller
        .fields
        .named_children(&mut caller.fields.walk())
        .filter(|n| n.kind() == "field_declaration")
    {
        let java = caller.fields.kind() == "class_body";
        let property = if java { "declarator" } else { "name" };
        let mut cursor = field.walk();
        let ty = simple_type(field, text);
        field.child_by_field_name(property)?; // No embedded Go fields.
        for id in field.children_by_field_name(property, &mut cursor) {
            let key = if java {
                token(id, "name", text)?
            } else {
                id.utf8_text(text.as_bytes()).ok()?
            };
            if id.child_by_field_name("dimensions").is_some() || fields.insert(key, ty).is_some() {
                return None;
            }
        }
    }
    let mut target = None;
    for ((receiver, body), key) in caller.methods.into_iter().zip(pair) {
        let mut found = false;
        let mut stack = vec![body];
        while let Some(n) = stack.pop() {
            stack.extend(n.named_children(&mut n.walk()));
            let (selector, op, base) = match n.kind() {
                "call_expression" => (n.child_by_field_name("function")?, "field", "operand"),
                "method_invocation" => (n, "name", "object"),
                _ => continue,
            };
            if token(selector, op, text) != Some(key.as_str()) {
                continue;
            }
            let object = selector.child_by_field_name(base)?;
            // A direct statement cannot capture a shadowing receiver from a
            // nested block, closure, loop, or conditional initializer.
            let mut statement = n.parent()?;
            if statement.kind() == "expression_list" {
                statement = statement.parent()?;
            }
            if statement.parent()? != body
                || !matches!(
                    statement.kind(),
                    "expression_statement"
                        | "short_var_declaration"
                        | "assignment_statement"
                        | "return_statement"
                )
                || !(n.start_position().row + 1..=n.end_position().row + 1)
                    .all(|line| verified.contains(&line))
                || !matches!(object.kind(), "selector_expression" | "field_access")
                || token(object, base, text)? != receiver
            {
                return None;
            }
            let field = token(object, "field", text)?;
            let ty = (*fields.get(field)?)?;
            if caller.declared.contains_key(ty) || target.replace(ty).is_some_and(|old| old != ty) {
                return None;
            }
            found = true;
        }
        if !found {
            return None;
        }
    }
    target.map(str::to_owned)
}

fn package<'s>(root: Node, src: &'s str) -> Option<&'s str> {
    let mut cursor = root.walk();
    let mut items = root
        .named_children(&mut cursor)
        .filter(|n| matches!(n.kind(), "package_clause" | "package_declaration"));
    let Some(pkg) = items.next() else {
        return (root.kind() == "program").then_some("");
    };
    if items.next().is_some() || pkg.named_child_count() != 1 {
        return None;
    }
    pkg.named_child(0)?.utf8_text(src.as_bytes()).ok()
}

pub(in crate::search) fn matches(
    path: &Path,
    text: &str,
    from: &Path,
    src: &str,
    pair: &[String; 2],
    verified: &HashSet<usize>,
    expected: &str,
) -> bool {
    if path == from || path.parent() != from.parent() || path.extension() != from.extension() {
        return false;
    }
    let (Some(tree), Some(source)) = (parse(path, text), parse(from, src)) else {
        return false;
    };
    let Some(pkg) = package(tree.root_node(), text) else {
        return false;
    };
    package(source.root_node(), src) == Some(pkg)
        && owner(tree.root_node(), text, pair, verified).is_some_and(|dest| dest.name == expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn go_calls_need_both_visible_unshadowed_selectors() {
        let path = Path::new("gate.go");
        let src = "package queue\ntype Gate struct { inner *Worker }\nfunc (a *Gate) Run() {\n a.inner.Run()\n}\nfunc (a *Gate) Stop() {\n a.inner.Stop()\n}\n";
        let pair = ["Run".into(), "Stop".into()];
        let visible = HashSet::from([3, 4, 6, 7]);
        let resolve = |s: &str, rows: &HashSet<usize>| target(path, s, &pair, rows);
        assert_eq!(resolve(src, &visible).as_deref(), Some("Worker"));
        for line in &visible {
            let mut incomplete = visible.clone();
            incomplete.remove(line);
            assert_eq!(resolve(src, &incomplete), None);
        }
        for fake in [
            src.replace("a.inner.Run()", "{ a := other; a.inner.Run() }"),
            src.replace(
                "a.inner.Stop()",
                "go func(a *Other){ a.inner.Stop() }(other)",
            ),
            src.replace("*Worker", "*external.Worker"),
            src.replace("inner *Worker", "value int /* inner *Worker */"),
            src.replace("inner *Worker", "inner *Worker; inner *Other"),
            format!("{src}type Worker = Other\n"),
        ] {
            assert_eq!(resolve(&fake, &visible), None, "{fake}");
        }
    }

    #[test]
    fn java_requires_an_explicit_field_and_one_concrete_destination_in_the_same_package() {
        let (a, b) = (Path::new("Gate.java"), Path::new("Worker.java"));
        let caller = "package queue;\nclass Gate { Worker inner;\nvoid run() { this.inner.run(); }\nvoid stop() { this.inner.stop(); }\n}";
        let dest = "package queue;\nclass Worker {\nvoid run() {}\nvoid stop() {}\n}";
        let pair = ["run".into(), "stop".into()];
        let visible = HashSet::from([3, 4]);
        let ty = target(a, caller, &pair, &visible).unwrap();
        assert_eq!(ty, "Worker");
        assert_eq!(
            target(a, &caller.replace("this.", ""), &pair, &visible),
            None
        );
        let valid = |src: &str, rows: &HashSet<usize>| matches(b, src, a, caller, &pair, rows, &ty);
        assert!(valid(dest, &visible));
        assert!(!valid(dest, &HashSet::from([3])));
        for fake in [
            dest.replace("queue", "unrelated"),
            dest.replace("Worker", "Other"),
            dest.replace("void run()", "void run(int k) {} void run()"),
            dest.replace("void stop() {}", "void stop();"),
        ] {
            assert!(!valid(&fake, &visible), "{fake}");
        }
    }
}
