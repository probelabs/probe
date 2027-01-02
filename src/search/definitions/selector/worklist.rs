//! A popped element can determine which entries a traversal will visit next.
//! Follow only the visible pop-to-extend path as related source.
use super::*;
use crate::search::search_output::statement;
use related::commonjs::{named, single};

fn declares(n: Node, src: &str, name: &str) -> bool {
    n.child_by_field_name("name")
        .is_some_and(|id| text(id, src) == name)
}

// Only the caller module may be feature gated. Never follow a path override.
fn plain(n: Node, src: &str, module: bool) -> bool {
    std::iter::successors(n.prev_named_sibling(), |p| p.prev_named_sibling())
        .filter(|p| !p.is_extra())
        .take_while(|p| p.kind() == "attribute_item")
        .all(|p| {
            let attr = p.named_child(0).and_then(|a| a.named_child(0));
            let key = attr.map(|id| text(id, src));
            let ordinary = ["derive", "doc", "allow", "inline", "must_use"];
            let gate = text(p, src).split_once('=').map(|(k, _)| k.trim_end());
            key.is_some_and(|id| ordinary.contains(&id)) || module && gate == Some("#[cfg(feature")
        })
}

// Lifetimes do not choose an implementation. Type and const arguments can.
fn nominal<'a>(mut ty: Node, src: &'a str) -> Option<&'a str> {
    if ty.kind() == "reference_type" {
        ty = ty.child_by_field_name("type")?;
    }
    if ty.kind() == "generic_type" {
        if !named(ty.child_by_field_name("type_arguments")?).all(|n| n.kind() == "lifetime") {
            return None;
        }
        ty = ty.child_by_field_name("type")?;
    }
    (ty.kind() == "type_identifier").then(|| text(ty, src))
}

fn declaration<'t>(root: Node<'t>, src: &str, name: &str) -> Option<Node<'t>> {
    let decl = single(named(root).filter(|n| {
        matches!(n.kind(), "enum_item" | "struct_item" | "type_item") && declares(*n, src, name)
    }))?;
    (decl.kind() != "type_item"
        && plain(decl, src, false)
        && decl
            .child_by_field_name("type_parameters")
            .is_none_or(|p| named(p).all(|n| n.kind() == "lifetime_parameter")))
    .then_some(decl)
}

fn invocation<'t, 'a>(call: Node<'t>, src: &'a str) -> Option<(Node<'t>, &'a str, Node<'t>)> {
    let f = call.child_by_field_name("function")?;
    Some((
        f.child_by_field_name("value")?,
        text(f.child_by_field_name("field")?, src),
        call.child_by_field_name("arguments")?,
    ))
}

fn edge<'a>(body: Node, src: &'a str, rows: &HashSet<usize>) -> Option<(&'a str, &'a str)> {
    let statements = named(body).map(statement);
    let cycle = single(statements.filter(|n| n.kind() == "while_expression"))?;
    let cond = cycle.child_by_field_name("condition")?;
    let pat = cond.child_by_field_name("pattern")?;
    let item = pat.named_child(1)?;
    let (stack, pop, args) = invocation(cond.child_by_field_name("value")?, src)?;
    // Require the first statement, so a new binding cannot hide the popped value.
    let push = statement(cycle.child_by_field_name("body")?.named_child(0)?);
    let (dest, op, values) = invocation(push, src)?;
    let (recv, method, params) = invocation(single(named(values))?, src)?;
    if pat.kind() != "tuple_struct_pattern"
        || pat.named_child_count() != 2
        || text(pat.named_child(0)?, src) != "Some"
        || item.kind() != "identifier"
        || !matches!(pop, "pop" | "pop_front" | "pop_back")
        || args.named_child_count() != 0
        || stack.kind() != "field_expression"
        || stack.child_by_field_name("value")?.kind() != "self"
        || op != "extend"
        || text(dest, src) != text(stack, src)
        || recv.kind() != "identifier"
        || text(recv, src) != text(item, src)
        || params.named_child_count() != 0
        || !(range(cycle).0..=range(push).1).all(|n| rows.contains(&n))
    {
        return None;
    }
    Some((text(stack.child_by_field_name("field")?, src), method))
}

fn element<'a>(root: Node, src: &'a str, owner: &str, field: &str) -> Option<&'a str> {
    let record = declaration(root, src, owner)?;
    let fields = named(record.child_by_field_name("body")?);
    let slot = single(fields.filter(|n| declares(*n, src, field)))?;
    let ty = slot.child_by_field_name("type")?;
    let collection = text(ty.child_by_field_name("type")?, src);
    if !plain(slot, src, false) || !matches!(collection, "Vec" | "VecDeque") {
        return None;
    }
    for n in named(root) {
        if declares(n, src, collection) {
            return None;
        }
        if n.kind() != "use_declaration" {
            continue;
        }
        let arg = text(n.child_by_field_name("argument")?, src);
        let mut ids = arg.split(|c: char| !c.is_alphanumeric() && c != '_');
        if arg.contains('*')
            || ids.any(|s| s == collection)
                && !matches!(arg, "std::vec::Vec" | "std::collections::VecDeque")
        {
            return None;
        }
    }
    let args = ty.child_by_field_name("type_arguments")?;
    nominal(single(named(args))?, src)
}

// Resolve explicit imports between root-level siblings, optionally via a
// crate-root re-export. Inspect at most the root and one implementation file.
fn source(
    caller: &Path,
    root: Node,
    src: &str,
    name: &str,
    allowed: &HashSet<PathBuf>,
) -> Option<PathBuf> {
    if declaration(root, src, name).is_some() {
        return Some(caller.to_owned());
    }
    related::rust_type_import(root, src, name)?;
    let origin = related::rust_owner_path(caller, allowed, root, src, name)?;
    let dir = caller.parent()?;
    let roots = ["lib.rs", "main.rs"].map(|f| dir.join(f));
    let parent = single(roots.into_iter().filter(|p| allowed.contains(p)))?;
    if allowed.contains(&caller.with_extension("").join("mod.rs")) {
        return None;
    }
    if !related::direct_path(caller, &parent) {
        return None;
    }
    let (code, tree) = related::parse(&parent)?;
    let scope = tree.root_node();
    let stem = caller.file_stem()?.to_str()?;
    let module =
        single(named(scope).filter(|n| n.kind() == "mod_item" && declares(*n, &code, stem)))?;
    let inline = module.child_by_field_name("body").is_some();
    if scope.has_error() || inline || !plain(module, &code, true) {
        return None;
    }
    let target = if origin == parent {
        related::rust_type_import(scope, &code, name)?;
        related::rust_owner_path(&parent, allowed, scope, &code, name)?
    } else {
        origin
    };
    let stem = target.file_stem()?.to_str()?;
    let key = format!("{stem}::{name}");
    (target.parent() == Some(dir)
        && related::rust_owner_path(&parent, allowed, scope, &code, &key)? == target)
        .then_some(target)
}

pub(super) fn follow(
    caller: &Candidate,
    rows: &HashSet<usize>,
    intent: &Intent,
    allowed: &HashSet<PathBuf>,
) -> Option<SearchResult> {
    if caller.path.extension()?.to_str()? != "rs"
        || !caller.code.contains(".extend")
        || !allowed.contains(caller.path.as_path())
    {
        return None;
    }
    let (src, tree) = caller.snapshot()?;
    let root = tree.root_node();
    let decl = support::focus_node(root, caller.lines)?;
    let block = decl.parent()?.parent()?;
    if root.has_error()
        || block.kind() != "impl_item"
        || block.parent()? != root
        || !plain(block, src, false)
        || !plain(decl, src, false)
    {
        return None;
    }
    let (field, method) = edge(decl.child_by_field_name("body")?, src, rows)?;
    let owner = nominal(block.child_by_field_name("type")?, src)?;
    let ty = element(root, src, owner, field)?;
    let path = source(&caller.path, root, src, ty, allowed)?;
    if !safe_target(&path) || !related::direct_path(&caller.path, &path) {
        return None;
    }
    let (code, parsed) = related::parse(&path)?;
    let scope = parsed.root_node();
    declaration(scope, &code, ty)?;
    if scope.has_error() {
        return None;
    }
    let docs = collect_definitions(&path, &code, intent, false, None);
    let d = single(
        docs.iter()
            .filter(|d| d.name == method && qualified::owner(d) == ty),
    )?;
    if !d.eligible
        || d.test
        || d.ambiguous
        || d.lexical_owner
        || d.lines.1 - d.lines.0 >= FULL_LINES
    {
        return None;
    }
    let fun = support::focus_node(scope, d.lines)?;
    let imp = fun.parent()?.parent()?;
    let params = fun.child_by_field_name("parameters")?;
    if imp.kind() != "impl_item"
        || imp.parent()? != scope
        || imp.child_by_field_name("trait").is_some()
        || nominal(imp.child_by_field_name("type")?, &code)? != ty
        || !plain(imp, &code, false)
        || !plain(fun, &code, false)
        || text(single(named(params))?, &code) != "&self"
    {
        return None;
    }
    sections::prepare(d, intent, 420, 2400).map(|(hit, _)| hit)
}
