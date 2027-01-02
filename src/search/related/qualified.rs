//! Cross-file calls where both sides of the selector have a static binding.
//! Never look up a method by its name alone. The receiver must be an import,
//! a same-package class, or a parameter annotated with an imported Go type.
use super::*;
mod cpp;
pub(super) mod flow;
pub(super) mod go;
pub(super) mod rust;

#[derive(Debug)]
struct Call<'a> {
    line: usize,
    receiver: &'a str,
    name: &'a str,
    owner: Option<&'a str>,
    arity: usize,
    indexed: bool,
    inherited: bool,
    priority: u8,
}

fn only<T>(mut matches: impl Iterator<Item = T>) -> Option<T> {
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

fn result(path: &Path, node: Node, src: &str, allow_tests: bool) -> Option<SearchResult> {
    let inner = unwrap_declaration(node);
    if node.has_error()
        || node.byte_range().len() > 16 * 1024
        || range(node).1 - range(node).0 > 120
    {
        return None;
    }
    if !allow_tests {
        let lang = get_language_impl(path.extension()?.to_str()?)?;
        if lang.is_test_node(&inner, src.as_bytes()) {
            return None;
        }
    }
    Some(SearchResult {
        file: path.to_string_lossy().into_owned(),
        lines: range(node),
        code: text(node, src).to_owned(),
        node_type: inner.kind().to_owned(),
        context_role: Some(ContextRole::Support),
        ..Default::default()
    })
}

// Skip selectors shadowed by local bindings, including those outside the
// visible anchors. A nested function has its own bindings and call path.
fn local_bindings<'a>(focus: Node<'a>, src: &'a str) -> HashSet<&'a str> {
    let mut names = HashSet::new();
    let mut stack = vec![focus];
    // Include parameters captured from enclosing JS functions. Do not walk
    // their bodies or infer types from unrelated declarations.
    let mut ancestor = focus.parent();
    while let Some(n) = ancestor {
        ancestor = n.parent();
        if let Some(params) = n.child_by_field_name("parameters") {
            stack.push(params);
        }
        if let Some(param) = n.child_by_field_name("parameter") {
            names.insert(text(param, src));
        }
    }
    let mut c = focus.walk();
    while let Some(n) = stack.pop() {
        if n != focus
            && matches!(
                n.kind(),
                "function_declaration"
                    | "function_expression"
                    | "arrow_function"
                    | "method_definition"
                    | "method_declaration"
                    | "func_literal"
                    | "lambda_expression"
                    | "class_declaration"
            )
        {
            if let Some(name) = n.child_by_field_name("name") {
                names.insert(text(name, src));
            }
            continue;
        }
        if n.kind() == "formal_parameters" {
            for param in n.named_children(&mut c) {
                if param.kind() == "identifier" {
                    names.insert(text(param, src));
                }
            }
        }
        let pattern = match n.kind() {
            "required_parameter" | "optional_parameter" => n.child_by_field_name("pattern"),
            "arrow_function" => n.child_by_field_name("parameter"),
            "assignment_pattern" => n.child_by_field_name("left"),
            "object_pattern" | "array_pattern" | "rest_pattern" => Some(n),
            "formal_parameter"
            | "spread_parameter"
            | "variable_declarator"
            | "var_spec"
            | "const_spec"
            | "catch_formal_parameter"
            | "enhanced_for_statement" => n.child_by_field_name("name"),
            "catch_clause" => n.child_by_field_name("parameter"),
            // Go assignment (=) preserves a parameter's declared type. A
            // short declaration (:=) may instead introduce a shadow.
            "short_var_declaration" | "range_clause" | "assignment_expression" => {
                n.child_by_field_name("left")
            }
            _ => None,
        };
        if let Some(pat) = pattern {
            let mut parts = vec![pat];
            while let Some(p) = parts.pop() {
                if matches!(
                    p.kind(),
                    "identifier" | "shorthand_property_identifier_pattern"
                ) {
                    names.insert(text(p, src));
                } else {
                    parts.extend(p.named_children(&mut c));
                }
            }
        }
        stack.extend(n.named_children(&mut c));
    }
    names
}

// A direct return or a guard is stronger than a query-word overlap. A
// collection read immediately consumed by iteration also affects the result.
fn priority(call: Node, focus: Node, src: &str) -> u8 {
    let mut n = call;
    while let Some(parent) = n.parent() {
        if parent.kind() == "return_statement" || parent.child_by_field_name("condition") == Some(n)
        {
            return 3;
        }
        if parent == focus {
            return if focus.kind() == "arrow_function" && n.kind() != "statement_block" {
                3
            } else {
                0
            };
        }
        if parent.kind() == "variable_declarator" {
            if let (Some(name), Some(next)) = (
                parent.child_by_field_name("name"),
                parent.parent().and_then(|p| p.next_named_sibling()),
            ) {
                let mut stack = vec![next];
                let mut c = next.walk();
                while let Some(item) = stack.pop() {
                    if item.kind() == "member_expression"
                        && item
                            .child_by_field_name("object")
                            .is_some_and(|o| text(o, src) == text(name, src))
                        && item.child_by_field_name("property").is_some_and(|p| {
                            matches!(text(p, src), "map" | "forEach" | "filter" | "reduce")
                        })
                        && item
                            .parent()
                            .is_some_and(|p| p.child_by_field_name("function") == Some(item))
                    {
                        return 2;
                    }
                    stack.extend(item.named_children(&mut c));
                }
            }
        }
        n = parent;
    }
    0
}

fn calls<'a>(scope: &Scope<'a>, focus: Node<'a>, rows: Option<&HashSet<usize>>) -> Vec<Call<'a>> {
    let src = scope.src;
    let refs = references(focus, src, rows);
    let bindings = local_bindings(focus, src);
    let typed = go::parameters(focus, src);
    let mut stack = vec![focus];
    let mut c = focus.walk();
    let mut calls = Vec::new();
    while let Some(node) = stack.pop() {
        if node != focus
            && matches!(
                node.kind(),
                "function_declaration"
                    | "function_expression"
                    | "arrow_function"
                    | "method_definition"
                    | "method_declaration"
                    | "lambda_expression"
                    | "func_literal"
                    | "class_declaration"
            )
        {
            continue;
        }
        stack.extend(node.named_children(&mut c));
        // Method calls on this class may resolve to a same-package base.
        // Require a single direct base, no local override and a visible call.
        if node.kind() == "method_invocation"
            && !node.has_error()
            && node
                .child_by_field_name("object")
                .is_none_or(|o| matches!(o.kind(), "this" | "super"))
        {
            if let Some(call) = inherited_method(scope, focus, node, rows) {
                calls.push(call);
            }
            continue;
        }
        let indexed =
            node.kind() == "index_expression" && scope.path.extension().is_some_and(|e| e == "go");
        let (obj, name) = match node.kind() {
            "index_expression" if indexed => {
                let Some(table) = node
                    .child_by_field_name("operand")
                    .filter(|n| n.kind() == "selector_expression")
                else {
                    continue;
                };
                (
                    table.child_by_field_name("operand"),
                    table.child_by_field_name("field"),
                )
            }
            "method_invocation" => (
                node.child_by_field_name("object"),
                node.child_by_field_name("name"),
            ),
            "call_expression" => {
                let Some(f) = node.child_by_field_name("function") else {
                    continue;
                };
                match f.kind() {
                    "member_expression" => (
                        f.child_by_field_name("object"),
                        f.child_by_field_name("property"),
                    ),
                    "selector_expression" => (
                        f.child_by_field_name("operand"),
                        f.child_by_field_name("field"),
                    ),
                    _ => continue,
                }
            }
            _ => continue,
        };
        let (Some(obj), Some(name), Some(args)) = (
            obj,
            name,
            if indexed {
                Some(node)
            } else {
                node.child_by_field_name("arguments")
            },
        ) else {
            continue;
        };
        if obj.kind() != "identifier"
            || node.has_error()
            || rows.is_some_and(|r| !r.contains(&name.start_position().row))
        {
            continue;
        }
        let line = name.start_position().row + 1;
        let (receiver, name) = (text(obj, src), text(name, src));
        let (receiver, owner) = if bindings.contains(receiver) {
            // A concrete imported composite literal supplies the receiver
            // type, but only at its immediately following use in this block.
            if indexed || !scope.path.extension().is_some_and(|e| e == "go") {
                continue;
            }
            let Some((pkg, owner)) = go::constructed_receiver(node, receiver, src, rows) else {
                continue;
            };
            if bindings.contains(pkg) || typed.contains_key(pkg) {
                continue;
            }
            (pkg, Some(owner))
        } else if let Some(&(pkg, owner)) = typed.get(receiver) {
            (pkg, Some(owner))
        } else if refs.contains_key(&(receiver, false)) {
            (receiver, None)
        } else {
            continue;
        };
        let mut score = priority(node, focus, src);
        if score == 0 && flow::consumed(node, src, rows) {
            score = 2;
        }
        if score == 0 && mentioned(name, scope.query, false) {
            score = 1;
        }
        if score == 0 && scope.path.extension().is_some_and(|e| e == "go") {
            if indexed || go::assigned_result(node, src, scope.query) {
                score = 1;
            }
        }
        // A final standalone call can be the observable side effect of
        // a void method. Verify that its implementation adds query evidence.
        let terminal = node.parent().is_some_and(|s| {
            s.kind() == "expression_statement"
                && s.next_named_sibling().is_none()
                && s.parent() == focus.child_by_field_name("body")
        });
        if score > 0
            || terminal
                && !scope.query.is_empty()
                && matches!(
                    scope.path.extension().and_then(|e| e.to_str()),
                    Some("ts" | "tsx" | "js" | "jsx")
                )
        {
            calls.push(Call {
                line,
                receiver,
                name,
                owner,
                arity: args.named_child_count(),
                indexed,
                inherited: false,
                priority: score,
            });
        }
    }
    // Traversal used a stack. Restore source order for tied decisions.
    calls.reverse();
    calls
}

fn inherited_method<'a>(
    scope: &Scope<'a>,
    focus: Node<'a>,
    node: Node<'a>,
    rows: Option<&HashSet<usize>>,
) -> Option<Call<'a>> {
    let id = node.child_by_field_name("name")?;
    let name = text(id, scope.src);
    if !mentioned(name, scope.query, false)
        || rows.is_some_and(|r| !r.contains(&id.start_position().row))
    {
        return None;
    }
    let body = focus.parent().filter(|n| n.kind() == "class_body")?;
    let class = body.parent().filter(|n| n.kind() == "class_declaration")?;
    let base = class.child_by_field_name("superclass")?.named_child(0)?;
    if base.kind() != "type_identifier" || class.parent()? != scope.root {
        return None;
    }
    let mut c = body.walk();
    if !node
        .child_by_field_name("object")
        .is_some_and(|o| o.kind() == "super")
        && body.named_children(&mut c).any(|n| {
            n.kind() == "method_declaration"
                && n.child_by_field_name("name")
                    .is_some_and(|id| text(id, scope.src) == name)
        })
    {
        return None;
    }
    Some(Call {
        line: id.start_position().row + 1,
        receiver: text(base, scope.src),
        name,
        owner: None,
        arity: node.child_by_field_name("arguments")?.named_child_count(),
        indexed: false,
        inherited: true,
        priority: 2,
    })
}

fn java_package<'a>(root: Node, src: &'a str) -> Option<&'a str> {
    let mut c = root.walk();
    let p = only(
        root.named_children(&mut c)
            .filter(|n| n.kind() == "package_declaration"),
    )?;
    Some(text(p.named_child(0)?, src))
}

fn java_path(scope: &Scope<'_>, receiver: &str) -> Option<PathBuf> {
    if !receiver.starts_with(char::is_uppercase) {
        return None;
    }
    let mut c = scope.root.walk();
    for n in scope.root.named_children(&mut c) {
        if n.kind() == "import_declaration" {
            // Import names may contain whitespace and comments around
            // separators. A conflicting explicit import wins over a peer.
            if n.has_error() {
                return None;
            }
            for part in n.named_children(&mut n.walk()) {
                let id = match part.kind() {
                    "asterisk" => return None,
                    "identifier" => part,
                    "scoped_identifier" => part.child_by_field_name("name")?,
                    _ => continue,
                };
                if text(id, scope.src) == receiver {
                    return None;
                }
            }
        }
        if n.kind() == "class_declaration" {
            let mut fields = vec![n.child_by_field_name("body")?];
            while let Some(item) = fields.pop() {
                if item
                    .child_by_field_name("name")
                    .is_some_and(|name| text(name, scope.src) == receiver)
                {
                    return None;
                }
                if matches!(item.kind(), "class_body" | "field_declaration") {
                    fields.extend(item.named_children(&mut item.walk()));
                }
            }
        }
    }
    let file = scope.path.with_file_name(format!("{receiver}.java"));
    scope.allowed.contains(&file).then_some(file)
}

fn java_method<'a>(
    scope: &Scope<'_>,
    call: &Call<'_>,
    root: Node<'a>,
    src: &str,
) -> Option<Node<'a>> {
    if java_package(scope.root, scope.src)? != java_package(root, src)? {
        return None;
    }
    let mut c = root.walk();
    let class = only(root.named_children(&mut c).filter(|n| {
        n.kind() == "class_declaration"
            && n.child_by_field_name("name")
                .is_some_and(|id| text(id, src) == call.receiver)
    }))?;
    let body = class.child_by_field_name("body")?;
    let method = only(body.named_children(&mut c).filter(|m| {
        m.kind() == "method_declaration"
            && m.child_by_field_name("name")
                .is_some_and(|id| text(id, src) == call.name)
            && m.child_by_field_name("parameters")
                .is_some_and(|p| p.named_child_count() == call.arity)
    }))?;
    let mods = method.named_child(0).filter(|m| m.kind() == "modifiers")?;
    method.child_by_field_name("body")?;
    let mut flags = mods.children(&mut c);
    ((call.inherited || flags.any(|n| n.kind() == "static"))
        && !mods
            .children(&mut mods.walk())
            .any(|n| n.kind() == "private"))
    .then_some(method)
}

fn js_export<'a>(
    call: &Call<'_>,
    root: Node<'a>,
    src: &'a str,
    ext: &str,
    symbol: &str,
) -> Option<Node<'a>> {
    let mut c = root.walk();
    let body = if symbol == "*" {
        root
    } else {
        // Only direct exports count. A same-named declaration behind a
        // re-export, an instance method or a computed key has no static link.
        let binding = only(
            root.named_children(&mut c)
                .filter(|n| {
                    n.kind() == "export_statement"
                        && !n.has_error()
                        && n.child_by_field_name("source").is_none()
                })
                .filter_map(|export| {
                    let default = export
                        .children(&mut export.walk())
                        .any(|n| n.kind() == "default");
                    if default != (symbol == "default") {
                        return None;
                    }
                    let n = export
                        .child_by_field_name("value")
                        .unwrap_or_else(|| unwrap_declaration(export));
                    if !matches!(
                        n.kind(),
                        "internal_module"
                            | "class_declaration"
                            | "class"
                            | "variable_declarator"
                            | "object"
                    ) {
                        return None;
                    }
                    if !default && text(n.child_by_field_name("name")?, src) != symbol {
                        return None;
                    }
                    Some(n)
                }),
        )?;
        if binding.kind() != "internal_module" {
            let class = matches!(binding.kind(), "class_declaration" | "class");
            let members = match binding.kind() {
                "class_declaration" | "class" => binding.child_by_field_name("body")?,
                "variable_declarator" if binding.parent()?.child(0)?.kind() == "const" => binding
                    .child_by_field_name("value")
                    .filter(|n| n.kind() == "object")?,
                "object" => binding,
                _ => return None,
            };
            let mut matched = None;
            for item in members.named_children(&mut c) {
                if matches!(item.kind(), "spread_element" | "class_static_block") {
                    return None;
                }
                let Some(key) = item
                    .child_by_field_name("name")
                    .or_else(|| item.child_by_field_name("key"))
                else {
                    if item.kind() == "shorthand_property_identifier"
                        && text(item, src) == call.name
                    {
                        return None;
                    }
                    continue;
                };
                if key.kind() == "computed_property_name" {
                    return None;
                }
                if text(key, src).trim_matches(['"', '\'']) != call.name {
                    continue;
                }
                if matched.is_some()
                    || item.kind() != "method_definition"
                    || key.kind() != "property_identifier"
                    || item.has_error()
                {
                    return None;
                }
                let mut is_static = false;
                for token in item.children(&mut item.walk()) {
                    match token.kind() {
                        "static" => is_static = true,
                        "get" | "set" => return None,
                        "accessibility_modifier" if text(token, src) != "public" => return None,
                        _ => {}
                    }
                }
                if class != is_static {
                    return None;
                }
                item.child_by_field_name("body")?;
                matched = Some(item);
            }
            return matched;
        }
        binding.child_by_field_name("body")?
    };
    only(
        declarations(body, src, ext)
            .into_iter()
            .filter(|(_, name, _, kind)| *name == call.name && *kind == Kind::Delegate)
            .map(|(node, _, _, _)| node),
    )
}

// A dispatcher can be the only reason for a terminal call in a
// notification path. Require invocation of the iteration variable itself,
// not an arbitrary loop in a utility or a mention in a string.
fn invokes_recipient(node: Node, src: &str) -> bool {
    let mut stack = vec![node];
    let mut cursor = node.walk();
    while let Some(item) = stack.pop() {
        if item.kind() == "for_in_statement" {
            if let (Some(left), Some(body)) = (
                item.child_by_field_name("left"),
                item.child_by_field_name("body"),
            ) {
                if left.kind() == "identifier" {
                    let mut inner = vec![body];
                    while let Some(n) = inner.pop() {
                        if matches!(
                            n.kind(),
                            "function_declaration"
                                | "function_expression"
                                | "arrow_function"
                                | "for_in_statement"
                        ) {
                            continue;
                        }
                        if n.kind() == "call_expression"
                            && n.child_by_field_name("function").is_some_and(|id| {
                                id.kind() == "identifier" && text(id, src) == text(left, src)
                            })
                        {
                            return true;
                        }
                        inner.extend(n.named_children(&mut cursor));
                    }
                }
            }
        }
        stack.extend(item.named_children(&mut cursor));
    }
    false
}

pub(super) fn dependencies(scope: &Scope<'_>, local: &[SearchResult]) -> Vec<SearchResult> {
    let Some(ext) = scope.path.extension().and_then(|s| s.to_str()) else {
        return vec![];
    };
    if matches!(ext, "cc" | "cpp" | "cxx") {
        return cpp::resolve(scope);
    }
    if ext == "rs" {
        return rust::resolve_calls(scope);
    }
    if !matches!(ext, "go" | "java" | "ts" | "tsx" | "js" | "jsx") {
        return vec![];
    }
    let mut found = calls(scope, scope.focus, scope.rows.as_ref());
    // Only follow small, already selected local delegates on an actual call
    // from a visible return/guard. Do not recursively expand imported results.
    if !local.is_empty() && matches!(ext, "go" | "java") {
        let decisions = decision_names(scope.focus, scope.src, scope.rows.as_ref(), scope.query);
        let refs = references(scope.focus, scope.src, scope.rows.as_ref());
        for hit in local
            .iter()
            .filter(|hit| {
                Path::new(&hit.file) == scope.path
                    && hit.context_role == Some(ContextRole::Support)
                    && hit.lines.1.saturating_sub(hit.lines.0) < 24
                    && hit.code.lines().count() == hit.lines.1 - hit.lines.0 + 1
            })
            .take(4)
        {
            let Some(f) = focus_node(scope.root, hit.lines) else {
                continue;
            };
            let Some(id) = f.child_by_field_name("name") else {
                continue;
            };
            let name = text(id, scope.src);
            if !decisions.contains(name) || refs.get(&(name, false)) != Some(&true) {
                continue;
            }
            found.extend(
                calls(scope, f, None)
                    .into_iter()
                    .filter(|c| c.priority == 3),
            );
        }
    }
    if found.is_empty() && ext != "go" {
        return vec![];
    }
    found.sort_by_cached_key(|c| {
        std::cmp::Reverse((
            c.priority,
            (term_mask(c.name, scope.query) & scope.missing).count_ones(),
        ))
    });
    let mut dedup = HashSet::new();
    found.retain(|c| dedup.insert((c.receiver, c.name, c.owner, c.arity, c.indexed, c.inherited)));
    found.truncate(12);
    if ext == "go" {
        let mut hits = if found.is_empty() {
            vec![]
        } else {
            go::resolve(scope, &found)
        };
        if hits.is_empty() {
            hits.extend(go::range_table(scope));
        }
        return hits;
    }
    let imports = if ext == "java" {
        Vec::new()
    } else {
        resolve(scope.path, scope.allowed, scope.root, scope.src)
    };
    let mut files = HashMap::new();
    let mut out = vec![];
    for call in found {
        let (path, symbol) = if ext == "java" {
            let Some(file) = java_path(scope, call.receiver) else {
                continue;
            };
            (file, "")
        } else {
            let Some(i) = imports.iter().find(|i| i.local == call.receiver) else {
                continue;
            };
            (i.file.clone(), i.symbol.as_str())
        };
        if path == scope.path
            || (!scope.allow_tests && is_test_file(&path))
            || !direct_path(scope.path, &path)
        {
            continue;
        }
        if files.len() >= 4 && !files.contains_key(&path) {
            continue;
        }
        let Some((src, tree)) = files.entry(path.clone()).or_insert_with(|| parse(&path)) else {
            continue;
        };
        let node = if ext == "java" {
            java_method(scope, &call, tree.root_node(), src)
        } else {
            js_export(&call, tree.root_node(), src, ext, symbol)
        };
        if let Some(mut hit) = node.and_then(|n| result(&path, n, src, scope.allow_tests)) {
            if call.priority == 0 && term_mask(&hit.code, scope.query) & scope.missing == 0 {
                // With no extra lexical match, keep only a short dispatcher
                // whose terminal operation iterates over its recipients.
                if hit.lines.1 - hit.lines.0 >= 24
                    || !node.is_some_and(|n| invokes_recipient(n, src))
                {
                    continue;
                }
            }
            hit.call_site = Some(CallSite::at(scope.path, call.line));
            out.push(hit);
            if out.len() == 2 {
                break;
            }
        }
    }
    out
}
