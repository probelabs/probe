//! Rust binding checks for calls a file-level link alone cannot represent.
use super::*;
use related::commonjs::{named, single};

fn named_type<'t>(root: Node<'t>, src: &str, name: &str) -> Option<Node<'t>> {
    let decl = single(named(root).filter(|n| {
        n.kind() == "struct_item"
            && n.child_by_field_name("name")
                .is_some_and(|id| text(id, src) == name)
    }))?;
    (!decl.has_error()).then_some(decl)
}

// Resolve self.field from its declaration. A same-spelled generic type
// parameter, type alias or wrapper is insufficient evidence of ownership.
fn field_type(root: Node, src: &str, owner: &str, field: &str, expected: &str) -> Option<()> {
    let decl = named_type(root, src, owner)?;
    if decl
        .child_by_field_name("type_parameters")
        .is_some_and(|p| {
            text(p, src)
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|s| s == expected)
        })
    {
        return None;
    }
    let fields = decl.child_by_field_name("body")?;
    let item = single(named(fields).filter(|n| {
        n.child_by_field_name("name")
            .is_some_and(|id| text(id, src) == field)
    }))?;
    let mut ty = item.child_by_field_name("type")?;
    while matches!(ty.kind(), "reference_type" | "generic_type") {
        ty = ty.child_by_field_name("type")?;
    }
    (text(ty, src) == expected).then_some(())
}

fn gates<'s>(n: Node, src: &'s str) -> Option<Vec<&'s str>> {
    let mut result = Vec::new();
    for attr in std::iter::successors(n.prev_named_sibling(), |n| n.prev_named_sibling())
        .take_while(|n| {
            matches!(
                n.kind(),
                "attribute_item" | "block_comment" | "line_comment"
            )
        })
        .filter(|n| n.kind() == "attribute_item")
    {
        match text(attr.named_child(0)?.named_child(0)?, src) {
            "cfg" => result.push(text(attr, src)),
            "cfg_attr" | "test" => return None,
            _ => {}
        }
    }
    Some(result)
}

pub(in crate::search::definitions) fn compatible_gates(a: &Candidate, b: &Candidate) -> bool {
    let conditions = |d: &Candidate| {
        d.with_body(|body, src| {
            let mut flags = Vec::new();
            for node in std::iter::successors(body.parent(), |n| n.parent()) {
                if matches!(node.kind(), "function_item" | "impl_item" | "mod_item") {
                    flags.extend(gates(node, src)?.into_iter().map(str::to_owned));
                }
            }
            Some(flags)
        })
    };
    conditions(a).is_some_and(|g| Some(g) == conditions(b))
}

// A same-file preview can show code behind a shared cfg gate. Require
// identical gates on both type declarations and impls, without changing
// the unconditional requirements for a link across files.
pub(in crate::search::definitions) fn local_field(
    caller: &Candidate,
    target: &Candidate,
    field: &str,
) -> Option<()> {
    let (src, tree) = caller.snapshot()?;
    let root = tree.root_node();
    let owner = qualified::owner(caller);
    let expected = qualified::owner(target);
    field_type(root, src, owner, field, expected)?;
    let required = gates(named_type(root, src, owner)?, src)?;
    for d in [caller, target] {
        let method = support::focus_node(root, d.lines)?;
        let block = method.parent()?.parent()?;
        let name = qualified::owner(d);
        unspecialized(block, src, name)?;
        if block.kind() != "impl_item"
            || block.parent()? != root
            || block.child_by_field_name("trait").is_some()
            || named(block).any(|p| p.kind() == "where_clause")
            || block
                .child_by_field_name("type_parameters")
                .is_some_and(|params| {
                    named(params).any(|p| p.child_by_field_name("bounds").is_some())
                })
            || !gates(method, src)?.is_empty()
            || gates(block, src)? != required
            || gates(named_type(root, src, name)?, src)? != required
            || !named(method.child_by_field_name("parameters")?)
                .any(|p| p.kind() == "self_parameter" && text(p, src) == "&self")
        {
            return None;
        }
    }
    Some(())
}

// Accept bare invocations, including one top-level inner function when
// the outer function visibly calls it. Any other use of the bare symbol
// can be a shadowing binding. Do not search closures or inline modules.
fn bare(focus: Node, src: &str, symbol: &str) -> Option<()> {
    let body = focus.child_by_field_name("body")?;
    let mut stack = vec![(focus, None)];
    let mut invoked = HashSet::new();
    let mut nested = HashSet::new();
    let mut other = HashSet::new();
    let mut direct = false;
    while let Some((node, parent)) = stack.pop() {
        let mut scope = parent;
        match node.kind() {
            "mod_item" | "use_declaration" | "impl_item" => return None,
            "closure_expression" => continue,
            "function_item" if node != focus => {
                if node.parent() != Some(body) {
                    return None;
                }
                let name = text(function_name(node)?, src);
                if name == symbol {
                    return None;
                }
                scope = Some(name);
            }
            "identifier" => {
                let name = text(node, src);
                let context = node.parent()?;
                if context.kind() == "call_expression"
                    && context.child_by_field_name("function") == Some(node)
                {
                    if let Some(inner) = scope {
                        if name == symbol {
                            nested.insert(inner);
                        }
                    } else {
                        invoked.insert(name);
                        direct |= name == symbol;
                    }
                } else if name == symbol {
                    return None;
                } else if context.kind() != "function_item" {
                    other.insert(name);
                }
            }
            _ => {}
        }
        stack.extend(named(node).map(|child| (child, scope)));
    }
    (direct
        || nested
            .iter()
            .any(|n| invoked.contains(n) && !other.contains(n)))
    .then_some(())
}

pub(super) fn matches(
    caller: &Candidate,
    imports: &OnceCell<Vec<related::Import>>,
    target: &Candidate,
    names: &[&str],
    allowed: &HashSet<PathBuf>,
) -> Option<()> {
    let owner = qualified::owner(target);
    let symbol = if owner.is_empty() {
        target.name.as_str()
    } else {
        owner
    };
    if !names.contains(&symbol) && !names.contains(&target.name.as_str())
        || caller.lexical_owner
        || target.lexical_owner
    {
        return None;
    }
    let (src, tree) = caller.snapshot()?;
    let root = tree.root_node();
    let focus = support::focus_node(root, caller.lines)?;
    if text(wrapper(focus), src) != caller.code
        || focus.has_error()
        || std::iter::successors(focus.parent(), |p| p.parent()).any(|n| n.kind() == "mod_item")
    {
        return None;
    }
    let bindings = imports.get_or_init(|| related::imports(&caller.path, allowed));
    let import = bindings
        .iter()
        .find(|i| i.local == symbol && i.symbol == symbol)?;
    if !owner.is_empty() && (!names.contains(&symbol) || import.file != *target.path) {
        // The method spelling alone cannot identify its owner. Match only
        // an inherent method on the concrete type of the receiver field.
        inherent(target)?;
        related::rust_type_import(root, src, symbol)?;
        related::unconditional(
            &caller.path,
            named_type(root, src, qualified::owner(caller))?,
            src,
        )
        .then_some(())?;
        if import.file != *target.path {
            related::rust_parent_type(&caller.path, &import.file, &target.path, symbol, allowed)?;
        }
    } else if import.file != *target.path
        && !related::rust_reexport(&import.file, &target.path, symbol, allowed)
    {
        return None;
    }
    if owner.is_empty() {
        return bare(focus, src, symbol);
    }
    let mut stack = vec![focus.child_by_field_name("body")?];
    while let Some(n) = stack.pop() {
        if skip(n.kind()) {
            continue;
        }
        if n.kind() == "call_expression" {
            let f = n.child_by_field_name("function")?;
            if f.kind() == "field_expression"
                && text(f.child_by_field_name("field")?, src) == target.name
            {
                let obj = f.child_by_field_name("value")?;
                if obj.kind() == "field_expression"
                    && obj.child_by_field_name("value")?.kind() == "self"
                {
                    let field = text(obj.child_by_field_name("field")?, src);
                    if field_type(root, src, qualified::owner(caller), field, owner).is_some() {
                        return Some(());
                    }
                }
            }
        }
        stack.extend(named(n));
    }
    None
}

// Owner names omit type arguments. Accept a generic receiver only when
// its arguments are distinct impl parameters, never concrete specializations
// such as impl Reader<u32> or impl<T> Reader<Option<T>>.
fn unspecialized(block: Node, src: &str, owner: &str) -> Option<()> {
    let ty = block.child_by_field_name("type")?;
    if ty.kind() == "type_identifier" {
        return (text(ty, src) == owner).then_some(());
    }
    if ty.kind() != "generic_type" || text(ty.child_by_field_name("type")?, src) != owner {
        return None;
    }
    let mut params = HashSet::new();
    for param in named(block.child_by_field_name("type_parameters")?) {
        if !matches!(param.kind(), "type_parameter" | "lifetime_parameter")
            || !params.insert(text(param.child_by_field_name("name")?, src))
        {
            return None;
        }
    }
    for arg in named(ty.child_by_field_name("type_arguments")?) {
        if !matches!(arg.kind(), "type_identifier" | "lifetime") || !params.remove(text(arg, src)) {
            return None;
        }
    }
    params.is_empty().then_some(())
}

pub(super) fn inherent(target: &Candidate) -> Option<()> {
    inherent_receiver(target, false)
}

// Mutable methods are eligible only for a directly constructed mutable
// local. A shared input may dispatch to a trait method instead.
pub(in crate::search::definitions) fn inherent_receiver(
    target: &Candidate,
    mutable: bool,
) -> Option<()> {
    inherent_method(target, |block, params, src| {
        let Some(decl) = block
            .parent()
            .and_then(|root| named_type(root, src, qualified::owner(target)))
        else {
            return false;
        };
        if !related::unconditional(&target.path, decl, src) {
            return false;
        }
        named(params).any(|p| {
            p.kind() == "self_parameter"
                && (text(p, src) == "&self" || mutable && text(p, src) == "&mut self")
        })
    })
}

pub(in crate::search::definitions) fn associated(target: &Candidate) -> Option<()> {
    // Type::method in the same module as impl Type needs no inference
    // about a receiver. The type itself can be declared in another file.
    inherent_method(target, |block, params, _| {
        block.child_by_field_name("type_parameters").is_none()
            && !named(params).any(|p| p.kind() == "self_parameter")
    })
}

fn inherent_method(target: &Candidate, check: impl FnOnce(Node, Node, &str) -> bool) -> Option<()> {
    target.with_body(|body, src| {
        let method = body.parent()?;
        let block = method.parent()?.parent()?;
        unspecialized(block, src, qualified::owner(target))?;
        (block.kind() == "impl_item"
            && block.child_by_field_name("trait").is_none()
            && block.parent()?.kind() == "source_file"
            && related::unconditional(&target.path, block, src)
            && related::unconditional(&target.path, method, src)
            && check(block, method.child_by_field_name("parameters")?, src))
        .then_some(())
    })
}

// Restrict prose expansion to direct uses of a concrete parameter. In
// particular, closure parameters and destructuring can rebind the name
// without any assignment to the original variable.
pub(super) fn typed_input(caller: &Candidate, receiver: &str, owner: &str) -> Option<()> {
    caller.with_body(|body, src| {
        let function = body.parent()?;
        if function.parent()?.kind() != "source_file"
            || function.child_by_field_name("type_parameters").is_some()
            || !related::unconditional(&caller.path, function, src)
        {
            return None;
        }
        let param = single(
            named(function.child_by_field_name("parameters")?).filter(|p| {
                p.child_by_field_name("pattern")
                    .is_some_and(|n| n.kind() == "identifier" && text(n, src) == receiver)
            }),
        )?;
        let mut ty = param.child_by_field_name("type")?;
        while ty.kind() == "reference_type" {
            ty = ty.child_by_field_name("type")?;
        }
        if ty.kind() != "type_identifier" || text(ty, src) != owner {
            return None;
        }
        let mut todo = vec![body];
        while let Some(n) = todo.pop() {
            if matches!(
                n.kind(),
                "function_item"
                    | "closure_expression"
                    | "shorthand_field_identifier"
                    | "use_declaration"
            ) {
                return None;
            }
            if n.kind() == "identifier" && text(n, src) == receiver {
                let parent = n.parent()?;
                if parent.kind() != "field_expression"
                    || parent.child_by_field_name("value") != Some(n)
                {
                    return None;
                }
            }
            todo.extend(named(n));
        }
        Some(())
    })
}
