//! A local quoted include can link a visible static guard to its out-of-line
//! definition. Require a matching declaration and a unique same-stem source
//! including the same header. Do not search include paths or other packages.
use super::*;

fn includes<'a>(root: Node<'_>, src: &'a str) -> Vec<&'a str> {
    let mut c = root.walk();
    root.named_children(&mut c)
        .filter(|n| n.kind() == "preproc_include")
        .filter_map(|n| n.child_by_field_name("path"))
        .filter(|p| p.kind() == "string_literal")
        .map(|n| text(n, src).trim_matches('"'))
        .filter(|s| {
            !s.contains(['/', '\\'])
                && matches!(
                    Path::new(s).extension().and_then(|e| e.to_str()),
                    Some("h" | "hpp" | "hh" | "hxx")
                )
        })
        .collect()
}

// Compare simple parameter types across the declaration and definition.
// Parameter names may differ or be omitted in a header. Leave complex
// declarators and default arguments to a language server.
fn signature<'a>(declarator: Node, src: &'a str, arity: usize) -> Option<Vec<&'a str>> {
    let params = declarator.child_by_field_name("parameters")?;
    if params.named_child_count() != arity || params.has_error() {
        return None;
    }
    let mut types = Vec::new();
    for param in params.named_children(&mut params.walk()) {
        if param.kind() != "parameter_declaration" {
            return None;
        }
        let end = match param.child_by_field_name("declarator") {
            Some(id) if id.kind() == "identifier" => id.start_byte(),
            Some(_) => return None,
            None => param.end_byte(),
        };
        types.push(src.get(param.start_byte()..end)?.trim());
    }
    Some(types)
}

fn declares<'a>(
    src: &'a str,
    path: &Path,
    owner: &str,
    name: &str,
    arity: usize,
) -> Option<Vec<&'a str>> {
    if !has_identifier(src, name) || !has_identifier(src, owner) {
        return None;
    }
    // A .h file may already have a C parse in the shared cache.
    let tree = get_or_parse_tree_pooled(&format!("{}_cpp", path.display()), src, "cpp").ok()?;
    let mut stack = vec![tree.root_node()];
    let mut found = None;
    while let Some(n) = stack.pop() {
        if matches!(n.kind(), "class_specifier" | "struct_specifier")
            && n.child_by_field_name("name")
                .is_some_and(|id| text(id, src) == owner)
        {
            let body = n.child_by_field_name("body")?;
            for member in body.named_children(&mut body.walk()) {
                let Some(d) = member
                    .child_by_field_name("declarator")
                    .filter(|d| d.kind() == "function_declarator")
                else {
                    continue;
                };
                if d.child_by_field_name("declarator")
                    .is_some_and(|id| text(id, src) == name)
                {
                    if found.is_some()
                        || member.kind() != "field_declaration"
                        || !member.named_children(&mut member.walk()).any(|n| {
                            n.kind() == "storage_class_specifier" && text(n, src) == "static"
                        })
                    {
                        return None;
                    }
                    found = Some(signature(d, src, arity)?);
                }
            }
        } else if matches!(n.kind(), "translation_unit" | "preproc_ifdef") {
            stack.extend(n.named_children(&mut n.walk()));
        }
    }
    found
}

fn target(scope: &Scope<'_>, owner: &str, name: &str, arity: usize) -> Option<SearchResult> {
    let allowed = |p: &Path| {
        scope.allowed.contains(p)
            && (scope.allow_tests || !is_test_file(p))
            && direct_path(scope.path, p)
    };
    let headers = includes(scope.root, scope.src);
    if headers.len() > MAX_IMPORT_FILES {
        return None;
    }
    let mut pair = None;
    for header in headers {
        let path = scope.path.with_file_name(header);
        if !allowed(&path) {
            continue;
        }
        let src = read_source(&path)?;
        let Some(types) = declares(&src, &path, owner, name, arity) else {
            continue;
        };
        if pair.is_some() {
            return None;
        }
        let file = unique(
            ["cc", "cpp", "cxx"].map(|ext| path.with_extension(ext)),
            scope.allowed,
        )?;
        if file == scope.path || !allowed(&file) {
            return None;
        }
        pair = Some((
            header,
            file,
            types.into_iter().map(str::to_owned).collect::<Vec<_>>(),
        ));
    }
    let (header, file, types) = pair?;
    let (src, tree) = parse(&file)?;
    let root = tree.root_node();
    if !includes(root, &src).contains(&header) {
        return None;
    }
    let qualified = format!("{owner}::{name}");
    let mut c = root.walk();
    let f = only(root.named_children(&mut c).filter(|f| {
        f.kind() == "function_definition"
            && f.child_by_field_name("declarator")
                .and_then(|d| d.child_by_field_name("declarator"))
                .is_some_and(|id| text(id, &src) == qualified)
    }))?;
    if signature(f.child_by_field_name("declarator")?, &src, arity)? != types
        || f.byte_range().len() > 2000
        || range(f).1 - range(f).0 >= 32
    {
        return None;
    }
    result(&file, f, &src, scope.allow_tests)
}

pub(super) fn resolve(scope: &Scope<'_>) -> Vec<SearchResult> {
    // The matching header and source are restricted to the global
    // namespace. Never bind an unqualified name from a nested namespace.
    // An out-of-line definition may be written at file scope, yet
    // unqualified lookup still starts in the owning class or namespace.
    if scope.focus.parent() != Some(scope.root)
        || !scope
            .focus
            .child_by_field_name("declarator")
            .filter(|d| d.kind() == "function_declarator")
            .and_then(|d| d.child_by_field_name("declarator"))
            .is_some_and(|id| id.kind() == "identifier")
    {
        return vec![];
    }
    let mut stack = vec![scope.focus];
    let mut calls = Vec::new();
    while let Some(n) = stack.pop() {
        if n.kind() == "lambda_expression" {
            continue;
        }
        // Local type declarations and aliases can shadow an included
        // class. Skip this function instead of guessing which type wins.
        if matches!(
            n.kind(),
            "class_specifier"
                | "struct_specifier"
                | "union_specifier"
                | "enum_specifier"
                | "alias_declaration"
                | "type_definition"
                | "using_declaration"
                | "namespace_alias_definition"
        ) {
            return vec![];
        }
        stack.extend(n.named_children(&mut n.walk()));
        if n.kind() != "call_expression" || n.has_error() {
            continue;
        }
        let Some(f) = n
            .child_by_field_name("function")
            .filter(|f| f.kind() == "qualified_identifier")
        else {
            continue;
        };
        let (Some(owner), Some(name), Some(args)) = (
            f.child_by_field_name("scope"),
            f.child_by_field_name("name"),
            n.child_by_field_name("arguments"),
        ) else {
            continue;
        };
        if scope
            .rows
            .as_ref()
            .is_some_and(|rows| !rows.contains(&name.start_position().row))
            || !text(owner, scope.src).starts_with(char::is_uppercase)
            || !mentioned(text(name, scope.src), scope.query, false)
            || priority(n, scope.focus, scope.src) != 3
        {
            continue;
        }
        calls.push((
            text(owner, scope.src),
            text(name, scope.src),
            args.named_child_count(),
            name.start_position().row + 1,
        ));
    }
    let mut seen = HashSet::new();
    calls
        .into_iter()
        .rev()
        .filter(|c| seen.insert((c.0, c.1, c.2)))
        .take(2)
        .find_map(|(owner, name, arity, line)| {
            let mut hit = target(scope, owner, name, arity)?;
            hit.call_site = Some(CallSite::at(scope.path, line));
            Some(hit)
        })
        .into_iter()
        .collect()
}
