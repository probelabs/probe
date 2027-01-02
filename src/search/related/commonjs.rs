//! Recover local CommonJS initializers and decisions behind visible calls.
//! No package resolution or execution. A related definition never claims
//! that another caller uses this particular instance.
use super::*;

// All uses of a reserved binding must have the expected role. This also
// rejects assignments, parameter shadowing and mixed ES modules.
pub(crate) fn unambiguous<'a>(
    root: Node<'a>,
    src: &str,
    mut accept: impl FnMut(Node<'a>, &str) -> bool,
) -> bool {
    if root.has_error() {
        return false;
    }
    let mut todo = vec![root];
    while let Some(n) = todo.pop() {
        match n.kind() {
            "import" | "import_statement" | "export_statement" | "with_statement" => return false,
            "identifier"
            | "shorthand_property_identifier"
            | "shorthand_property_identifier_pattern" => {
                if !accept(n, text(n, src)) {
                    return false;
                }
            }
            _ => {}
        }
        let mut cursor = n.walk();
        todo.extend(n.named_children(&mut cursor));
    }
    true
}

pub(crate) fn named<'t>(n: Node<'t>) -> impl Iterator<Item = Node<'t>> {
    (0..n.named_child_count()).filter_map(move |i| n.named_child(i))
}

pub(crate) fn single<T>(mut it: impl Iterator<Item = T>) -> Option<T> {
    let n = it.next()?;
    it.next().is_none().then_some(n)
}

pub(crate) fn constant(n: Node<'_>) -> Option<Node<'_>> {
    (n.kind() == "lexical_declaration"
        && n.child(0)?.kind() == "const"
        && n.named_child_count() == 1)
        .then(|| unwrap_declaration(n))
}

// Accept a single top-level const, optionally a shorthand destructure.
// Every other use must be a call. A shadowing parameter, import, local
// assignment or dynamic module binding therefore invalidates the match.
pub(crate) fn binding(
    root: Node<'_>,
    src: &str,
    id: &str,
    path: &Path,
    allowed: &HashSet<PathBuf>,
    construct: bool,
) -> Option<(PathBuf, bool)> {
    let (name, call) = named(root).filter_map(constant).find_map(|decl| {
        let pat = decl.child_by_field_name("name")?;
        let name = match pat.kind() {
            "identifier" if text(pat, src) == id => pat,
            "object_pattern" => named(pat).find(|n| {
                n.kind() == "shorthand_property_identifier_pattern" && text(*n, src) == id
            })?,
            _ => return None,
        };
        Some((name, decl.child_by_field_name("value")?))
    })?;
    resolve_binding(root, src, name, call, path, allowed, construct)
}

// A grouped import may use var or let. Require a single binding and
// check every other use, including writes and shadowing, before following it.
pub(crate) fn imported_call(
    root: Node<'_>,
    src: &str,
    id: &str,
    path: &Path,
    allowed: &HashSet<PathBuf>,
) -> Option<PathBuf> {
    let (name, call) = single(
        named(root)
            .filter(|n| matches!(n.kind(), "variable_declaration" | "lexical_declaration"))
            .flat_map(named)
            .filter_map(|decl| {
                let name = decl.child_by_field_name("name")?;
                (name.kind() == "identifier" && text(name, src) == id)
                    .then_some((name, decl.child_by_field_name("value")?))
            }),
    )?;
    Some(resolve_binding(root, src, name, call, path, allowed, false)?.0)
}

// Reject dynamic and package imports before spending a local lookup.
pub(crate) fn relative_require<'a>(call: Node<'_>, src: &'a str) -> Option<&'a str> {
    if call.kind() != "call_expression"
        || text(call.child_by_field_name("function")?, src) != "require"
    {
        return None;
    }
    let arg = single(named(call.child_by_field_name("arguments")?))?;
    if arg.kind() != "string" || text(arg, src).contains('\\') {
        return None;
    }
    let literal = text(arg, src);
    let spec = literal.get(1..literal.len().checked_sub(1)?)?;
    (spec.starts_with("./") || spec.starts_with("../")).then_some(spec)
}

fn resolve_binding(
    root: Node<'_>,
    src: &str,
    name: Node<'_>,
    call: Node<'_>,
    path: &Path,
    allowed: &HashSet<PathBuf>,
    construct: bool,
) -> Option<(PathBuf, bool)> {
    let id = text(name, src);
    let spec = relative_require(call, src)?;
    if !unambiguous(root, src, |n, token| {
        if n == name || token != "require" && token != id {
            return true;
        }
        n.parent().is_some_and(|p| {
            if construct && token == id {
                p.kind() == "new_expression" && p.child_by_field_name("constructor") == Some(n)
            } else {
                p.kind() == "call_expression" && p.child_by_field_name("function") == Some(n)
            }
        })
    }) {
        return None;
    }
    let file = direct_module(path, spec, allowed)?;
    (file != path && !is_test_file(&file)).then_some((file, name.kind() == "identifier"))
}

// An extensionless file wins over .js. Directory imports may select a
// package entry point other than index.js, even if only index.js is visible.
fn direct_module(caller: &Path, spec: &str, allowed: &HashSet<PathBuf>) -> Option<PathBuf> {
    let base = relative_module(caller, spec)?;
    if matches!(spec.rsplit('/').next()?, "" | "." | "..") {
        return None;
    }
    let file = match base.extension() {
        Some(ext) if ext == "js" => base.clone(),
        None => base.with_extension("js"),
        _ => return None,
    };
    if !allowed.contains(&file) || !direct_path(caller, &file) {
        return None;
    }
    if base != file {
        match base.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Ok(m) if m.is_dir() => {}
            _ => return None,
        }
    }
    Some(file)
}

// Resolve only a direct namespace.property in an extends clause. Accept
// transpiled var declarations only when the namespace is never rebound,
// passed elsewhere, or used outside this one heritage expression.
pub(crate) fn base_import(
    path: &Path,
    allowed: &HashSet<PathBuf>,
    root: Node,
    src: &str,
    expr: Node,
) -> Option<Import> {
    let object = expr.child_by_field_name("object")?;
    let key = expr.child_by_field_name("property")?;
    if object.kind() != "identifier" || key.kind() != "property_identifier" {
        return None;
    }
    let id = text(object, src);
    let decl = single(named(root).filter_map(|n| {
        let d = unwrap_declaration(n);
        (d.kind() == "variable_declarator"
            && d.start_byte() < expr.start_byte()
            && text(d.child_by_field_name("name")?, src) == id)
            .then_some(d)
    }))?;
    let name = decl.child_by_field_name("name")?;
    let (callee, args) = direct_call(decl.child_by_field_name("value")?)?;
    let literal = single(named(args))?;
    if text(callee, src) != "require"
        || literal.kind() != "string"
        || text(literal, src).contains('\\')
        || !unambiguous(root, src, |node, token| {
            if token == id {
                return node == object || node == name;
            }
            token != "require"
                || node.parent().is_some_and(|n| {
                    n.kind() == "call_expression" && n.child_by_field_name("function") == Some(node)
                })
        })
    {
        return None;
    }
    let spec = text(literal, src).get(1..literal.byte_range().len() - 1)?;
    let file = direct_module(path, spec, allowed)?;
    (file != path).then(|| Import {
        file,
        symbol: text(key, src).to_owned(),
        local: id.to_owned(),
    })
}

// A matching name in the module is insufficient. Verify one top-level
// exports.Name = Name and reject indirect writes to the exports object.
pub(crate) fn exports_class(root: Node, src: &str, symbol: &str) -> bool {
    exported_member(root, src, symbol)
        .is_some_and(|n| n.kind() == "identifier" && text(n, src) == symbol)
}

pub(crate) fn exported_member<'a>(root: Node<'a>, src: &str, symbol: &str) -> Option<Node<'a>> {
    let mut found = None;
    let valid = unambiguous(root, src, |node, token| {
        if token == "module" {
            return false;
        }
        if token != "exports" {
            return true;
        }
        let Some(member) = node.parent().filter(|n| {
            n.kind() == "member_expression" && n.child_by_field_name("object") == Some(node)
        }) else {
            return false;
        };
        let Some(assignment) = member.parent().filter(|n| {
            n.kind() == "assignment_expression"
                && n.child_by_field_name("left") == Some(member)
                && n.parent()
                    .is_some_and(|p| p.kind() == "expression_statement" && p.parent() == Some(root))
        }) else {
            return false;
        };
        if member
            .child_by_field_name("property")
            .is_some_and(|p| text(p, src) == symbol)
        {
            if found.is_some() || assignment.child(1).is_none_or(|op| op.kind() != "=") {
                return false;
            }
            found = assignment.child_by_field_name("right");
        }
        true
    });
    found.filter(|_| valid)
}

pub(crate) fn export_value<'t>(root: Node<'t>, src: &str) -> Option<Node<'t>> {
    let mut c = root.walk();
    let export = root.named_children(&mut c).find_map(|n| {
        let a = unwrap_declaration(n);
        if a.kind() != "assignment_expression" {
            return None;
        }
        let lhs = a.child_by_field_name("left")?;
        (text(lhs, src) == "module.exports").then_some((lhs, a))
    })?;
    let (lhs, a) = export;
    if !unambiguous(root, src, |n, id| {
        id != "exports" && (id != "module" || n.parent() == Some(lhs))
    }) {
        return None;
    }
    a.child_by_field_name("right")
}

fn initializer<'t>(root: Node<'t>, src: &str) -> Option<Node<'t>> {
    let class = export_value(root, src)?;
    let mut c = class.walk();
    if class.kind() != "class" {
        return None;
    }
    let body = class.child_by_field_name("body")?;
    let mut methods = body.named_children(&mut c).filter(|n| {
        n.kind() == "method_definition"
            && n.child_by_field_name("name")
                .is_some_and(|id| text(id, src) == "constructor")
    });
    let constructor = methods.next()?;
    if (0..constructor.child_count()).any(|i| {
        constructor
            .child(i)
            .is_some_and(|child| child.kind() == "static")
    }) || methods.next().is_some()
        || text(constructor, src).len() > 1500
        || range(constructor).1 - range(constructor).0 >= 24
    {
        return None;
    }
    Some(constructor)
}

// A construction alone is weak evidence. Keep the initializer only when
// user-visible code touches this value, and another visible function reads
// an initialized member whose assignment the displayed source omits.
// Matching receiver names provide relevance, not proof of runtime identity.
fn needs_value(
    out: &[SearchResult],
    caller: &SearchResult,
    name: &str,
    fields: &HashSet<&str>,
    allowed: &HashSet<PathBuf>,
) -> bool {
    let mut reads = HashSet::new();
    let mut writes = HashSet::new();
    let mut touched = false;
    let needle = format!("{name}.");
    for hit in out
        .iter()
        .filter(|r| r.file.ends_with(".js") && r.code.contains(&needle) && r.code.len() < 4096)
        .take(5)
    {
        let path = Path::new(&hit.file);
        if !allowed.contains(path) || is_test_file(path) {
            continue;
        }
        let Some((src, tree)) = parse(path) else {
            continue;
        };
        let Some(focus) = focus_node(tree.root_node(), hit.lines) else {
            continue;
        };
        if focus.has_error() || text(focus, &src).trim() != hit.code.trim() {
            continue;
        }
        let mut todo = vec![focus];
        while let Some(n) = todo.pop() {
            if n != focus
                && std::ptr::eq(caller, hit)
                && matches!(
                    n.kind(),
                    "method_definition"
                        | "arrow_function"
                        | "function_declaration"
                        | "function_expression"
                )
            {
                continue;
            }
            todo.extend(named(n));
            if n.kind() != "member_expression" {
                continue;
            }
            let Some(field) = text(n, &src)
                .strip_prefix(&needle)
                .and_then(|key| fields.get(key))
            else {
                continue;
            };
            let same = std::ptr::eq(caller, hit);
            touched |= same;
            if n.parent().is_some_and(|p| {
                p.kind() == "update_expression"
                    || p.child_by_field_name("left") == Some(n)
                        && p.kind().ends_with("assignment_expression")
            }) {
                writes.insert(*field);
            } else if !same {
                reads.insert(*field);
            }
        }
    }
    touched && !reads.is_subset(&writes)
}

fn resolve(
    hit: &SearchResult,
    out: &[SearchResult],
    allowed: &HashSet<PathBuf>,
    query: &[String],
) -> Option<SearchResult> {
    let path = Path::new(&hit.file);
    if !path.extension().is_some_and(|ext| ext == "js")
        || !allowed.contains(path)
        || is_test_file(path)
    {
        return None;
    }
    let (src, tree) = parse(path)?;
    let root = tree.root_node();
    let focus = focus_node(root, hit.lines)?;
    if text(focus, &src).trim() != hit.code.trim() {
        return None;
    }
    let mut todo = vec![focus];
    let mut attempts = 0;
    while let Some(n) = todo.pop() {
        let mut c = n.walk();
        if n != focus
            && matches!(
                n.kind(),
                "method_definition"
                    | "arrow_function"
                    | "function_declaration"
                    | "function_expression"
            )
        {
            continue;
        }
        todo.extend(n.named_children(&mut c));
        if n.kind() != "variable_declarator" {
            continue;
        }
        let Some(value) = n
            .child_by_field_name("value")
            .filter(|v| v.kind() == "new_expression")
        else {
            continue;
        };
        let id = value.child_by_field_name("constructor")?;
        let name = n.child_by_field_name("name")?;
        if id.kind() != "identifier"
            || name.kind() != "identifier"
            || !mentioned(text(id, &src), query, false)
        {
            continue;
        }
        attempts += 1;
        if attempts > 3 {
            break;
        }
        let found = (|| {
            let (file, default) = binding(root, &src, text(id, &src), path, allowed, true)?;
            if !default {
                return None;
            }
            let (source, tree) = parse(&file)?;
            let init = initializer(tree.root_node(), &source)?;
            let lines = range(init);
            if out
                .iter()
                .any(|r| Path::new(&r.file) == file && r.lines.0 <= lines.1 && lines.0 <= r.lines.1)
            {
                return None;
            }
            let body = init.child_by_field_name("body")?;
            let initialized: HashSet<_> = named(body)
                .filter_map(|stmt| {
                    let write = unwrap_declaration(stmt);
                    if write.kind() != "assignment_expression" {
                        return None;
                    }
                    text(write.child_by_field_name("left")?, &source).strip_prefix("this.")
                })
                .collect();
            if !needs_value(out, hit, text(name, &src), &initialized, allowed) {
                return None;
            }
            Some(SearchResult {
                file: file.to_string_lossy().into_owned(),
                lines,
                code: text(init, &source).to_owned(),
                context_role: Some(ContextRole::Related),
                node_type: init.kind().to_owned(),
                ..Default::default()
            })
        })();
        if found.is_some() {
            return found;
        }
    }
    None
}

pub(crate) fn constructor(
    out: &[SearchResult],
    allowed: &HashSet<PathBuf>,
    query: &[String],
) -> Option<SearchResult> {
    out.iter()
        .filter(|r| {
            matches!(
                r.context_role,
                Some(ContextRole::Support | ContextRole::Related | ContextRole::Primary)
            ) && r.code.len() <= 4096
                && r.code.contains("new ")
        })
        .take(3)
        .find_map(|r| resolve(r, out, allowed, query))
}

fn direct_call<'t>(call: Node<'t>) -> Option<(Node<'t>, Node<'t>)> {
    let id = call.child_by_field_name("function")?;
    let args = call.child_by_field_name("arguments")?;
    (call.kind() == "call_expression"
        && id.kind() == "identifier"
        && args.kind() == "arguments"
        && call.child_by_field_name("optional_chain").is_none()
        && !named(args).any(|a| matches!(a.kind(), "spread_element" | "comment")))
    .then_some((id, args))
}

// A const chosen by a predicate and immediately passed to another call
// explains the transformation without expanding the rest of the export.
fn decision_pair<'t>(
    stmt: Node<'t>,
    src: &str,
    query: &[String],
    covered: u16,
) -> Option<Node<'t>> {
    let decl = constant(stmt)?;
    let key = decl.child_by_field_name("name")?;
    let value = decl.child_by_field_name("value")?;
    if key.kind() != "identifier" || value.kind() != "ternary_expression" {
        return None;
    }
    let (helper, _) = direct_call(value.child_by_field_name("condition")?)?;
    if term_mask(text(helper, src), query) & !covered == 0 {
        return None;
    }
    let mut next = stmt.next_named_sibling()?;
    while next.kind() == "comment" {
        next = next.next_named_sibling()?;
    }
    let (_, args) = direct_call(constant(next)?.child_by_field_name("value")?)?;
    named(args)
        .any(|a| a.kind() == "identifier" && text(a, src) == text(key, src))
        .then_some(next)
}

// Does a direct module binding account for the visible selector? This is
// only relevance evidence: a module can export an object with many members.
pub(crate) fn namespace(path: &Path, id: &str, target: &Path, allowed: &HashSet<PathBuf>) -> bool {
    if !path.extension().is_some_and(|ext| ext == "js") || !allowed.contains(path) {
        return false;
    }
    let Some((src, tree)) = parse(path) else {
        return false;
    };
    let root = tree.root_node();
    let Some(decl) = single(named(root).filter_map(constant).filter(|n| {
        n.child_by_field_name("name")
            .is_some_and(|key| text(key, &src) == id)
    })) else {
        return false;
    };
    let Some((callee, args)) = decl.child_by_field_name("value").and_then(direct_call) else {
        return false;
    };
    let Some(spec) = single(named(args)) else {
        return false;
    };
    text(callee, &src) == "require"
        && spec.kind() == "string"
        && text(spec, &src)
            .get(1..spec.byte_range().len() - 1)
            .and_then(|spec| direct_module(path, spec, allowed))
            .as_deref()
            == Some(target)
}

// A conditional require identifies two possible implementations. Preserve
// the actual selection expression instead of resolving either branch.
pub(crate) fn conditional(
    path: &Path,
    id: &str,
    target: &Path,
    allowed: &HashSet<PathBuf>,
) -> Option<SearchResult> {
    if !allowed.contains(path) || !path.extension().is_some_and(|ext| ext == "js") {
        return None;
    }
    let (src, tree) = parse(path)?;
    let root = tree.root_node();
    let statement = single(named(root).filter(|&n| {
        constant(n)
            .and_then(|d| d.child_by_field_name("name"))
            .is_some_and(|name| text(name, &src) == id)
    }))?;
    let decl = constant(statement)?;
    let name = decl.child_by_field_name("name")?;
    let value = decl.child_by_field_name("value")?;
    let lines = range(statement);
    if value.kind() != "ternary_expression"
        || lines.0 != lines.1
        || statement.byte_range().len() > 320
        || !unambiguous(root, &src, |n, token| {
            n == name
                || token != "require" && token != id
                || n.parent().is_some_and(|p| {
                    p.kind() == "call_expression" && p.child_by_field_name("function") == Some(n)
                })
        })
    {
        return None;
    }
    let load = |key| {
        let (callee, args) = direct_call(value.child_by_field_name(key)?)?;
        let spec = single(named(args))?;
        if text(callee, &src) != "require"
            || spec.kind() != "string"
            || text(spec, &src).contains('\\')
        {
            return None;
        }
        direct_module(
            path,
            text(spec, &src).get(1..spec.byte_range().len() - 1)?,
            allowed,
        )
    };
    let a = load("consequence")?;
    let b = load("alternative")?;
    if a == b || !(a == target || b == target) {
        return None;
    }
    Some(SearchResult {
        file: path.to_string_lossy().into_owned(),
        lines,
        code: text(statement, &src).to_owned(),
        node_type: statement.kind().into(),
        context_role: Some(ContextRole::Support),
        ..Default::default()
    })
}

/// A direct require can bind an anonymous arrow absent from the definition
/// index. Only use a short, fully shown caller and an unambiguous import.
pub(crate) fn decision(
    out: &[SearchResult],
    allowed: &HashSet<PathBuf>,
    query: &[String],
) -> Option<SearchResult> {
    let caller = out.first()?;
    let path = Path::new(&caller.file);
    if caller.context_role != Some(ContextRole::Primary)
        || !caller.file.ends_with(".js")
        || caller.code.len() > 4096
        || !allowed.contains(path)
        || is_test_file(path)
        || !out.iter().any(|r| {
            r.file == caller.file
                && r.context_role == Some(ContextRole::Support)
                && r.code.contains("require(")
        })
    {
        return None;
    }
    let (src, tree) = parse(path)?;
    let root = tree.root_node();
    let method = focus_node(root, caller.lines)?;
    if method.kind() != "method_definition" || text(method, &src).trim() != caller.code.trim() {
        return None;
    }
    let mut call = None;
    let mut pending = vec![method.child_by_field_name("body")?];
    while let Some(node) = pending.pop() {
        if node.child_by_field_name("parameters").is_some()
            || matches!(
                node.kind(),
                "arrow_function" | "class" | "class_declaration"
            )
        {
            continue;
        }
        pending.extend(named(node));
        let Some((id, args)) = direct_call(node) else {
            continue;
        };
        if !mentioned(text(id, &src), query, false) {
            continue;
        }
        if call.replace((id, args)).is_some() {
            return None;
        }
    }
    let (id, args) = call?;
    // The first result can show more than one import. Verify this one
    // specifically rather than following a dependency hidden by compaction.
    let import = named(root).find(|stmt| {
        constant(*stmt)
            .and_then(|decl| decl.child_by_field_name("name"))
            .is_some_and(|n| text(n, &src) == text(id, &src))
    })?;
    if !out.iter().any(|r| {
        r.file == caller.file
            && r.lines == range(import)
            && r.code.trim() == text(import, &src).trim()
            && r.context_role == Some(ContextRole::Support)
    }) {
        return None;
    }
    let (file, true) = binding(root, &src, text(id, &src), path, allowed, false)? else {
        return None;
    };
    let (source, tree) = parse(&file)?;
    let export = export_value(tree.root_node(), &source)?;
    let arity = if let Some(params) = export.child_by_field_name("parameters") {
        if named(params)
            .any(|p| !matches!(p.kind(), "identifier" | "object_pattern" | "array_pattern"))
        {
            return None;
        }
        params.named_child_count()
    } else if export.child_by_field_name("parameter")?.kind() == "identifier" {
        1
    } else {
        return None;
    };
    let body = export.child_by_field_name("body")?;
    if export.kind() != "arrow_function"
        || body.kind() != "statement_block"
        || arity != args.named_child_count()
    {
        return None;
    }
    let covered = term_mask(&caller.code, query);
    let (start, end) =
        single(named(body).filter_map(|stmt| {
            decision_pair(stmt, &source, query, covered).map(|next| (stmt, next))
        }))?;
    let lines = (range(start).0, range(end).1);
    let code = &source[start.start_byte()..end.end_byte()];
    if lines.1 - lines.0 >= 8
        || code.len() > 768
        || !source[..start.start_byte()]
            .rsplit('\n')
            .next()?
            .trim()
            .is_empty()
        || !source[end.end_byte()..]
            .split('\n')
            .next()?
            .trim()
            .is_empty()
        || out
            .iter()
            .any(|r| Path::new(&r.file) == file && r.lines.0 <= lines.1 && lines.0 <= r.lines.1)
    {
        return None;
    }
    Some(SearchResult {
        file: file.to_string_lossy().into_owned(),
        lines,
        code: code.to_owned(),
        node_type: start.kind().to_owned(),
        context_role: Some(ContextRole::Related),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requested_predicate_and_consumer_in_a_direct_arrow_export() {
        let dir = tempfile::tempdir().unwrap();
        let entry = dir.path().join("entry.js");
        let target = dir.path().join("route.js");
        let allowed = HashSet::from([entry.clone(), target.clone()]);
        let import = "const route = require('./route')";
        let method = "static route(item) { return route(item, {mode: 1}) }";
        let source = "module.exports = (item, {mode}) => {\n  const key = isLegacy(item) ? item.id : item.key\n  const row = read(key, mode)\n  return row\n}";
        let run = |method: &str, source: &str, query: &[String], hidden: bool, duplicate: bool| {
            std::fs::write(&entry, format!("{import}\nclass Table {{\n  {method}\n}}")).unwrap();
            std::fs::write(&target, source).unwrap();
            let mut out = vec![SearchResult {
                file: entry.to_string_lossy().into_owned(),
                lines: (3, 3),
                code: method.into(),
                context_role: Some(ContextRole::Primary),
                ..Default::default()
            }];
            if !hidden {
                out.push(SearchResult {
                    file: entry.to_string_lossy().into_owned(),
                    lines: (1, 1),
                    code: import.into(),
                    context_role: Some(ContextRole::Support),
                    ..Default::default()
                });
            }
            if duplicate {
                out.push(SearchResult {
                    file: target.to_string_lossy().into_owned(),
                    lines: (3, 3),
                    ..Default::default()
                });
            }
            decision(&out, &allowed, query)
        };
        let query = [term("route"), term("legacy")];
        let hit = run(method, source, &query, false, false).unwrap();
        assert_eq!(hit.lines, (2, 3));
        assert_eq!(
            hit.code,
            source
                .lines()
                .skip(1)
                .take(2)
                .collect::<Vec<_>>()
                .join("\n")
                .trim()
        );
        assert_eq!(hit.context_role, Some(ContextRole::Related));
        assert!(hit.call_site.is_none());
        let unary = source
            .replace("(item, {mode}) =>", "item =>")
            .replace("const row", "// use the key\n  const row");
        let one = run(
            &method.replace(", {mode: 1}", ""),
            &unary,
            &query,
            false,
            false,
        )
        .unwrap();
        assert_eq!(one.lines, (2, 4));
        assert!(run(method, source, &query, true, false).is_none());
        assert!(run(method, source, &query, false, true).is_none());
        assert!(run(method, source, &query[..1], false, false).is_none());
        for m in [
            "static route(item, route) { return route(item, {}) }",
            "static route(item) { return route(item) }",
            "static route(item) { return route(...item, {}) }",
            "static route(item) { return route?.(item, {}) }",
            "static route(item) { return () => route(item, {}) }",
            "static route(item) { return this.route(item, {}) }",
        ] {
            assert!(run(m, source, &query, false, false).is_none(), "{m}");
        }
        for s in [
            source.replace("read(key", "read(other"),
            source.replace("{mode}", "...args"),
            source.replace("isLegacy(item)", "isModern(item)"),
            format!("{source}\nmodule.exports = other"),
        ] {
            assert!(run(method, &s, &query, false, false).is_none(), "{s}");
        }
    }

    const DIRECT: &str = "const BatchRow = require('./model')";
    const BODY: &str = "function readBatch(value) {\n    const row = new BatchRow(value)\n    if (value.skip) row.active = false\n    return row\n}";
    const TARGET: &str = "module.exports = class BatchRow {\n  constructor(data) {\n    this.count = 1\n    this.active = true\n  }\n}";
    fn lookup(
        prefix: &str,
        body: &str,
        target: &str,
        allow: bool,
        keyword: &str,
    ) -> Option<SearchResult> {
        let dir = tempfile::tempdir().unwrap();
        let entry = dir.path().join("read.js");
        let model = dir.path().join("model.js");
        std::fs::write(&entry, format!("{prefix}\n{body}")).unwrap();
        std::fs::write(&model, target).unwrap();
        let mut paths = HashSet::from([entry.clone()]);
        if allow {
            paths.insert(model);
        }
        let consumer = dir.path().join("consume.js");
        let code = "function consume(row) { return row.active ? row.count : 0 }";
        std::fs::write(&consumer, code).unwrap();
        paths.insert(consumer.clone());
        let read = SearchResult {
            file: consumer.to_string_lossy().into_owned(),
            lines: (1, 1),
            code: code.to_owned(),
            context_role: Some(ContextRole::Support),
            ..Default::default()
        };
        let hit = SearchResult {
            file: entry.to_string_lossy().into_owned(),
            lines: (2, 1 + body.lines().count()),
            code: body.to_owned(),
            context_role: Some(ContextRole::Related),
            ..Default::default()
        };
        constructor(&[hit, read], &paths, &[term(keyword)])
    }

    #[test]
    fn visible_related_construction_preserves_the_short_initializer() {
        let r = lookup(DIRECT, BODY, TARGET, true, "rows").unwrap();
        assert_eq!(r.lines, (2, 5));
        assert_eq!(r.context_role, Some(ContextRole::Related));
        assert!(r.call_site.is_none());
        assert!(r.code.contains("this.count = 1"));
        assert!(!r.code.contains("module.exports"));
        assert!(lookup(DIRECT, BODY, TARGET, false, "row").is_none());
        assert!(lookup(DIRECT, BODY, TARGET, true, "value").is_none());
        assert!(lookup(
            DIRECT,
            BODY,
            &TARGET.replace("active", "status"),
            true,
            "row"
        )
        .is_none());
    }

    #[test]
    fn a_shadowed_callback_does_not_show_the_outer_initializer() {
        let nested = BODY.replace(
            "row.active = false",
            "list.forEach(row => row.active = false)",
        );
        assert!(lookup(DIRECT, &nested, TARGET, true, "row").is_none());
    }

    #[test]
    fn an_unrelated_constructor_does_not_stop_the_scan() {
        let other = BODY.replace("return row", "const other = new OtherRow(); return row");
        assert!(lookup(DIRECT, &other, TARGET, true, "row").is_some());
    }

    #[test]
    fn reject_ambiguous_or_unverified_commonjs_bindings() {
        for prefix in [
            "const BatchRow = require('model')",
            "const BatchRow = require(variable)",
            "const BatchRow = require('./model'); BatchRow = other",
            "const require = custom; const BatchRow = require('./model')",
            "const BatchRow = require('./model'); const BatchRow = require('./other')",
            "import BatchRow from './model'",
        ] {
            assert!(
                lookup(prefix, BODY, TARGET, true, "row").is_none(),
                "{prefix}"
            );
        }
        for target in [
            format!("{TARGET}\nmodule.exports = Other"),
            format!("const module = fake;\n{TARGET}"),
            TARGET.replace("module.exports =", "export default"),
            TARGET.replace("constructor(", "static constructor("),
        ] {
            assert!(
                lookup(DIRECT, BODY, &target, true, "row").is_none(),
                "{target}"
            );
        }
        for body in [
            BODY.replace("return row", "row.count = 12; return row"),
            BODY.replace("(value) {", "(value, BatchRow) {"),
            BODY.replace("new BatchRow(value)", "BatchRow(value)"),
            BODY.replace("new BatchRow(value)", "'new BatchRow(value)'"),
        ] {
            assert!(
                lookup(DIRECT, &body, TARGET, true, "row").is_none(),
                "{body}"
            );
        }
    }

    #[test]
    fn respect_extensionless_files_and_decline_package_entry_points() {
        let d = tempfile::tempdir().unwrap();
        let caller = d.path().join("entry.js");
        let model = d.path().join("model");
        let file = model.with_extension("js");
        std::fs::write(&file, TARGET).unwrap();
        std::fs::write(&model, "module.exports = null").unwrap();
        let allowed = HashSet::from([file.clone()]);
        assert_eq!(direct_module(&caller, "./model", &allowed), None);
        assert_eq!(direct_module(&caller, "./model.js", &allowed), Some(file));
        let package = d.path().join("pkg");
        std::fs::create_dir(&package).unwrap();
        std::fs::write(package.join("package.json"), r#"{"main":"other.js"}"#).unwrap();
        let index = package.join("index.js");
        std::fs::write(&index, TARGET).unwrap();
        let allowed = HashSet::from([index.clone()]);
        assert_eq!(direct_module(&caller, "./pkg", &allowed), None);
        assert_eq!(direct_module(&caller, "./pkg/", &allowed), None);
        assert_eq!(direct_module(&caller, "./pkg/index", &allowed), Some(index));
    }

    #[cfg(unix)]
    #[test]
    fn reject_linked_imports() {
        let d = tempfile::tempdir().unwrap();
        let entry = d.path().join("entry.js");
        std::fs::write(&entry, DIRECT).unwrap();
        let m = d.path().join("model.js");
        std::os::unix::fs::symlink(&entry, &m).unwrap();
        let (src, tree) = parse(&entry).unwrap();
        assert!(binding(
            tree.root_node(),
            &src,
            "BatchRow",
            &entry,
            &HashSet::from([m]),
            true
        )
        .is_none());
    }
}
