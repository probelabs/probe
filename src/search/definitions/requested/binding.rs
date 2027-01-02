//! Recover a short, named method from a receiver bound in a displayed caller.
//! Keep unknown or competing bindings as read options.
use super::*;
use related::commonjs::{named, single};

// Require one direct invocation and a single initialization. Every other
// occurrence must be a selector read, including in scopes after the call.
// This excludes rebinding, escaping locals and destructuring.
fn origin<'a>(
    function: Node<'a>,
    src: &str,
    method: &str,
    owner: &str,
) -> Option<(Node<'a>, usize)> {
    let body = function.child_by_field_name("body")?;
    // Resolve a method call only in the body that owns the binding.
    let mut todo = vec![body];
    let mut receiver = None;
    while let Some(n) = todo.pop() {
        if matches!(
            n.kind(),
            "lambda_expression" | "closure_expression" | "func_literal" | "function_item"
        ) {
            continue;
        }
        if matches!(
            n.kind(),
            "class_declaration"
                | "type_declaration"
                | "type_item"
                | "enum_item"
                | "struct_item"
                | "impl_item"
                | "mod_item"
                | "use_declaration"
        ) {
            return None;
        }
        if matches!(
            n.kind(),
            "field_expression" | "selector_expression" | "method_invocation"
        ) {
            let field = n
                .child_by_field_name("field")
                .or_else(|| n.child_by_field_name("name"))?;
            if text(field, src) == method {
                let call = if n.kind() == "method_invocation" {
                    n
                } else {
                    let parent = n.parent()?;
                    if parent.child_by_field_name("function") != Some(n) {
                        return None;
                    }
                    parent
                };
                let obj = n
                    .child_by_field_name("value")
                    .or_else(|| n.child_by_field_name("operand"))
                    .or_else(|| n.child_by_field_name("object"))?;
                if obj.kind() != "identifier"
                    || receiver
                        .replace((
                            obj,
                            call.child_by_field_name("arguments")?.named_child_count(),
                        ))
                        .is_some()
                {
                    return None;
                }
            }
        }
        todo.extend(named(n));
    }
    let (object, arity) = receiver?;
    let key = text(object, src);
    let mut todo = vec![function];
    let mut binding = None;
    while let Some(n) = todo.pop() {
        if n.kind() == "identifier"
            && (text(n, src) == owner || text(n, src) == "new")
            && n.parent()?.child_by_field_name("function") != Some(n)
            && !matches!(
                n.parent()?.kind(),
                "argument_list" | "type_arguments" | "scoped_identifier" | "let_declaration"
            )
        {
            return None;
        }
        if matches!(n.kind(), "identifier" | "shorthand_field_identifier") && text(n, src) == key {
            let p = n.parent()?;
            if matches!(
                p.kind(),
                "field_expression" | "selector_expression" | "method_invocation"
            ) && ["value", "operand", "object"]
                .iter()
                .any(|f| p.child_by_field_name(f) == Some(n))
            {
                continue;
            }
            let decl = match p.kind() {
                "let_declaration"
                    if p.parent() == Some(body) && p.child_by_field_name("pattern") == Some(n) =>
                {
                    p
                }
                "parameter_declaration" if p.parent()?.parent() == Some(function) => p,
                "variable_declarator"
                    if p.parent()?.parent() == Some(body)
                        && p.child_by_field_name("name") == Some(n) =>
                {
                    p
                }
                "expression_list"
                    if p.named_child_count() == 1
                        && p.parent()?.kind() == "short_var_declaration"
                        && p.parent()?.parent().is_some_and(|n| {
                            n == body || n.kind() == "statement_list" && n.parent() == Some(body)
                        })
                        && p.parent()?.child_by_field_name("left") == Some(p) =>
                {
                    p.parent()?
                }
                _ => return None,
            };
            if decl.end_byte() >= object.start_byte() || binding.replace(decl).is_some() {
                return None;
            }
        }
        todo.extend(named(n));
    }
    Some((binding?, arity))
}

fn simple_type<'a>(node: Node, src: &'a str) -> Option<&'a str> {
    let ty = node.child_by_field_name("type")?;
    let ty = if ty.kind() == "pointer_type" {
        ty.named_child(0)?
    } else {
        ty
    };
    (ty.kind() == "type_identifier").then(|| text(ty, src))
}

fn go(decl: Node, src: &str, owner: &str, caller: &Candidate, target: &Candidate) -> Option<()> {
    if decl.kind() == "parameter_declaration" {
        return (simple_type(decl, src)? == owner).then_some(());
    }
    let value = single(named(decl.child_by_field_name("right")?))?;
    // A conversion and a factory have identical syntax. Verify that the
    // name is a type in the admitted package, not merely a capitalized call.
    let mut types = 0;
    for d in [caller, target] {
        let (source, tree) = d.snapshot()?;
        if named(tree.root_node()).any(|n| {
            n.kind() == "function_declaration"
                && n.child_by_field_name("name")
                    .is_some_and(|id| text(id, source) == "new")
        }) {
            return None;
        }
        for node in named(tree.root_node()).filter(|n| n.kind() == "type_declaration") {
            types += named(node)
                .filter(|spec| {
                    spec.kind() == "type_spec"
                        && spec
                            .child_by_field_name("name")
                            .is_some_and(|id| text(id, source) == owner)
                })
                .count();
        }
        if caller.path == target.path {
            break;
        }
    }
    if types != 1 {
        return None;
    }
    let ty = match value.kind() {
        "composite_literal" => simple_type(value, src)?,
        "call_expression" => {
            let function = value.child_by_field_name("function")?;
            let arg = single(named(value.child_by_field_name("arguments")?))?;
            if text(function, src) == "new" {
                text(arg, src)
            } else {
                text(function, src)
            }
        }
        _ => return None,
    };
    (ty == owner).then_some(())
}

fn rust(
    decl: Node,
    src: &str,
    caller: &Candidate,
    target: &Candidate,
    allowed: &HashSet<PathBuf>,
) -> Option<()> {
    let owner = qualified::owner(target);
    let root = caller.snapshot()?.1.root_node();
    if caller.path != target.path {
        related::rust_type_import(root, src, owner)?;
        if related::rust_owner_path(&caller.path, allowed, root, src, owner)?.as_path()
            != target.path.as_path()
        {
            return None;
        }
    }
    let init = decl.child_by_field_name("value")?;
    let mutable = named(decl).any(|n| n.kind() == "mutable_specifier");
    edges::inherent_receiver(target, mutable)?;
    target.with_body(|body, code| {
        let method = body.parent()?;
        let block = method.parent()?.parent()?;
        let ty = block.child_by_field_name("type")?;
        if init.kind() == "identifier" {
            let def = single(named(block.parent()?).filter(|n| {
                n.kind() == "struct_item"
                    && n.child_by_field_name("name")
                        .is_some_and(|n| text(n, code) == owner)
            }))?;
            return (text(init, src) == owner
                && text(ty, code) == owner
                && def.child_by_field_name("body").is_none())
            .then_some(());
        }
        let f = init.child_by_field_name("function")?;
        if f.kind() != "scoped_identifier" || text(f.child_by_field_name("path")?, src) != owner {
            return None;
        }
        let factory = text(f.child_by_field_name("name")?, src);
        // A named factory may return something entirely different. Check
        // its own impl and the full return type, including type arguments.
        let maker = single(named(method.parent()?).filter(|n| {
            n.kind() == "function_item"
                && n.child_by_field_name("name")
                    .is_some_and(|n| text(n, code) == factory)
        }))?;
        if named(maker).any(|n| {
            n.kind() == "function_modifiers"
                && text(n, code).split_whitespace().any(|w| w == "async")
        }) {
            return None;
        }
        let result = text(maker.child_by_field_name("return_type")?, code);
        (related::unconditional(&target.path, maker, code)
            && (result == "Self"
                || result == text(ty, code)
                    && !selector::connected::shadowed(
                        maker.child_by_field_name("body")?,
                        code,
                        owner,
                    )))
        .then_some(())
    })
}

pub(super) fn matches(
    caller: &Candidate,
    target: &Candidate,
    allowed: &HashSet<PathBuf>,
) -> Option<()> {
    let owner = qualified::owner(target);
    if owner.is_empty()
        || target.lexical_owner
        || caller.lexical_owner
        || !caller.code.contains(&target.name)
        || !allowed.contains(&*caller.path)
        || !allowed.contains(&*target.path)
        || caller.path.extension() != target.path.extension()
    {
        return None;
    }
    let ext = caller.path.extension()?.to_str()?;
    if !matches!(ext, "rs" | "go" | "java") {
        return None;
    }
    caller.with_body(|body, src| {
        if selector::connected::shadowed(body, src, owner) {
            return None;
        }
        let (decl, arity) = origin(body.parent()?, src, &target.name, owner)?;
        let count = target.with_body(|body, _| {
            let params = body.parent()?.child_by_field_name("parameters")?;
            Some(
                named(params)
                    .filter(|n| !n.is_extra())
                    .map(|p| {
                        if p.kind() == "parameter_declaration" {
                            p.children_by_field_name("name", &mut p.walk())
                                .count()
                                .max(1)
                        } else {
                            1
                        }
                    })
                    .sum::<usize>(),
            )
        })?;
        if arity + usize::from(ext == "rs") != count {
            return None;
        }
        match ext {
            "rs" => rust(decl, src, caller, target, allowed),
            "go" if selector::connected::local(caller, target) => {
                go(decl, src, owner, caller, target)
            }
            "java" if selector::connected::local(caller, target) => {
                let package = |d: &Candidate| {
                    let (source, tree) = d.snapshot()?;
                    let mut package = String::new();
                    for n in named(tree.root_node()) {
                        match n.kind() {
                            "package_declaration" => package = text(n, source).to_owned(),
                            "import_declaration"
                                if text(n, source)
                                    .split(|c: char| !c.is_alphanumeric())
                                    .any(|s| s == owner) =>
                            {
                                return None
                            }
                            _ => {}
                        }
                    }
                    Some(package)
                };
                if package(caller)? != package(target)? {
                    return None;
                }
                let value = decl.child_by_field_name("value")?;
                (value.kind() == "object_creation_expression"
                    && value.child(0)?.kind() == "new"
                    && !named(value).any(|n| n.kind() == "class_body")
                    && simple_type(value, src)? == owner)
                    .then_some(())
            }
            _ => None,
        }
    })
}
