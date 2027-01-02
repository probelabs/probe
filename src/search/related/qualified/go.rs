//! Resolve package selectors only through a visible local go.mod. No
//! workspace traversal, package cache lookup or network dependency.
use super::*;

pub(super) fn parameters<'a>(
    focus: Node<'a>,
    src: &'a str,
) -> HashMap<&'a str, (&'a str, &'a str)> {
    let mut out = HashMap::new();
    if !matches!(focus.kind(), "function_declaration" | "method_declaration") {
        return out;
    }
    let Some(params) = focus.child_by_field_name("parameters") else {
        return out;
    };
    let mut c = params.walk();
    for param in params.named_children(&mut c) {
        if param.kind() != "parameter_declaration" {
            continue;
        }
        let Some(mut ty) = param.child_by_field_name("type") else {
            continue;
        };
        if ty.kind() == "pointer_type" {
            let Some(inner) = ty.named_child(0) else {
                continue;
            };
            ty = inner;
        }
        if ty.kind() != "qualified_type" {
            continue;
        }
        let (Some(pkg), Some(owner)) = (
            ty.child_by_field_name("package"),
            ty.child_by_field_name("name"),
        ) else {
            continue;
        };
        let mut cursor = param.walk();
        for name in param.children_by_field_name("name", &mut cursor) {
            out.insert(text(name, src), (text(pkg, src), text(owner, src)));
        }
    }
    out
}

/// Require a visible, adjacent, single-name short declaration. A branch,
/// assignment or nested block between definition and use invalidates it.
pub(super) fn constructed_receiver<'a>(
    call: Node,
    name: &str,
    src: &'a str,
    rows: Option<&HashSet<usize>>,
) -> Option<(&'a str, &'a str)> {
    let mut stmt = call;
    while !matches!(stmt.parent()?.kind(), "statement_list" | "block") {
        stmt = stmt.parent()?;
        if matches!(
            stmt.kind(),
            "if_statement" | "for_statement" | "func_literal"
        ) {
            return None;
        }
    }
    let mut binding = stmt.prev_named_sibling()?;
    while binding.kind() == "comment" {
        binding = binding.prev_named_sibling()?;
    }
    if binding.kind() != "short_var_declaration" || binding.has_error() {
        return None;
    }
    if text(binding.child_by_field_name("left")?, src) != name {
        return None;
    }
    let values = binding.child_by_field_name("right")?;
    if values.named_child_count() != 1 {
        return None;
    }
    let mut literal = values.named_child(0)?;
    if literal.kind() == "unary_expression"
        && text(literal.child_by_field_name("operator")?, src) == "&"
    {
        literal = literal.child_by_field_name("operand")?;
    }
    if literal.kind() != "composite_literal" {
        return None;
    }
    let ty = literal
        .child_by_field_name("type")
        .filter(|n| n.kind() == "qualified_type")?;
    if rows.is_some_and(|r| !r.contains(&ty.start_position().row)) {
        return None;
    }
    Some((
        text(ty.child_by_field_name("package")?, src),
        text(ty.child_by_field_name("name")?, src),
    ))
}

// A named output can be the only clue that a delegated call is relevant.
// Require a direct assignment to a named query concept or a relevant input.
pub(super) fn assigned_result(call: Node, src: &str, query: &[String]) -> bool {
    let Some(values) = call
        .parent()
        .filter(|v| v.kind() == "expression_list" && v.named_child_count() == 1)
    else {
        return false;
    };
    let Some(stmt) = values.parent().filter(|s| {
        matches!(
            s.kind(),
            "short_var_declaration" | "assignment_statement" | "var_spec"
        )
    }) else {
        return false;
    };
    let output = stmt
        .child_by_field_name("left")
        .or_else(|| stmt.child_by_field_name("name"));
    output.is_some_and(|n| term_mask(text(n, src), query) != 0)
        || call
            .child_by_field_name("arguments")
            .is_some_and(|n| n.named_child_count() == 1 && term_mask(text(n, src), query) != 0)
}

pub(in crate::search::related) fn module(
    source: &Path,
    allowed: &HashSet<PathBuf>,
) -> Option<(PathBuf, String)> {
    let path = source
        .parent()?
        .ancestors()
        .map(|p| p.join("go.mod"))
        .find(|p| allowed.contains(p))?;
    if !direct_path(source, &path) || !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let mut src = String::new();
    File::open(&path)
        .ok()?
        .take(64 * 1024 + 1)
        .read_to_string(&mut src)
        .ok()?;
    if src.len() > 64 * 1024 {
        return None;
    }
    let name = only(src.lines().filter_map(|line| {
        let mut words = line.split_whitespace();
        (words.next()? == "module").then(|| words.next())?
    }))?;
    Some((path.parent()?.to_owned(), name.trim_matches('"').to_owned()))
}

pub(in crate::search::related) fn specs<'a>(
    root: Node,
    src: &'a str,
) -> Vec<(&'a str, Option<&'a str>)> {
    let mut found = Vec::new();
    let mut c = root.walk();
    let mut stack: Vec<_> = root
        .named_children(&mut c)
        .filter(|n| n.kind() == "import_declaration")
        .collect();
    while let Some(node) = stack.pop() {
        if node.has_error() {
            continue;
        }
        if node.kind() != "import_spec" {
            stack.extend(node.named_children(&mut c));
            continue;
        }
        let Some(path) = node.child_by_field_name("path") else {
            continue;
        };
        let path = text(path, src).trim_matches(['"', '`']);
        let alias = node.child_by_field_name("name");
        found.push((path, alias.map(|n| text(n, src))));
    }
    found
}
fn imports<'a>(root: Node, src: &'a str) -> HashMap<&'a str, Option<(&'a str, bool)>> {
    let mut imports = HashMap::new();
    for (path, alias) in specs(root, src) {
        let Some(local) = alias.or_else(|| path.rsplit('/').next()) else {
            continue;
        };
        if !matches!(local, "." | "_") {
            imports
                .entry(local)
                .and_modify(|e| *e = None)
                .or_insert(Some((path, alias.is_some())));
        }
    }
    imports
}

// The contents of a literal table often decide a short predicate. Follow
// a single directly iterated table without traversing arbitrary initializers.
pub(super) fn range_table(scope: &Scope<'_>) -> Option<SearchResult> {
    if scope.query.is_empty() || scope.focus.byte_range().len() > 1200 {
        return None;
    }
    let refs = references(scope.focus, scope.src, scope.rows.as_ref());
    let mut stack = vec![scope.focus];
    let mut tables = HashSet::new();
    while let Some(n) = stack.pop() {
        if n.kind() == "func_literal" {
            continue;
        }
        if n.kind() == "range_clause" {
            if let Some(id) = n
                .child_by_field_name("right")
                .filter(|n| n.kind() == "identifier")
            {
                let name = text(id, scope.src);
                if refs.contains_key(&(name, false))
                    && scope
                        .rows
                        .as_ref()
                        .is_none_or(|r| r.contains(&id.start_position().row))
                {
                    tables.insert(name);
                }
            }
        }
        stack.extend(n.named_children(&mut n.walk()));
    }
    let name = only(tables.into_iter())?;
    if local_bindings(scope.focus, scope.src).contains(name) {
        return None;
    }
    for field in ["parameters", "receiver", "result"] {
        if let Some(params) = scope.focus.child_by_field_name(field) {
            for param in params.named_children(&mut params.walk()) {
                if param
                    .children_by_field_name("name", &mut param.walk())
                    .any(|id| text(id, scope.src) == name)
                {
                    return None;
                }
            }
        }
    }
    let mut c = scope.root.walk();
    let decl = only(scope.root.named_children(&mut c).filter(|n| {
        n.kind() == "var_declaration"
            && n.named_child_count() == 1
            && n.named_child(0)
                .and_then(|s| s.child_by_field_name("name"))
                .is_some_and(|id| text(id, scope.src) == name)
    }))?;
    let value = decl.named_child(0)?.child_by_field_name("value")?;
    if value.named_child_count() != 1
        || value.named_child(0)?.kind() != "composite_literal"
        || decl.byte_range().len() > 512
        || range(decl).1 - range(decl).0 >= 8
    {
        return None;
    }
    result(scope.path, decl, scope.src, scope.allow_tests)
}

pub(super) fn resolve(scope: &Scope<'_>, calls: &[Call<'_>]) -> Vec<SearchResult> {
    let imports = imports(scope.root, scope.src);
    if !calls.iter().any(|c| imports.contains_key(c.receiver)) {
        return vec![];
    }
    let Some((root, module)) = module(scope.path, scope.allowed) else {
        return vec![];
    };
    let mut groups: Vec<(PathBuf, Vec<usize>)> = vec![];
    for (i, call) in calls.iter().enumerate() {
        if !call.name.starts_with(char::is_uppercase) {
            continue;
        }
        let Some(Some((path, _))) = imports.get(call.receiver) else {
            continue;
        };
        let tail = if *path == module {
            ""
        } else if let Some(tail) = path.strip_prefix(&module).and_then(|p| p.strip_prefix('/')) {
            tail
        } else {
            continue;
        };
        if Path::new(tail)
            .components()
            .any(|p| !matches!(p, Component::Normal(_)))
        {
            continue;
        }
        let dir = root.join(tail);
        if dir
            .ancestors()
            .take_while(|d| *d != root)
            .any(|d| scope.allowed.contains(&d.join("go.mod")))
        {
            continue;
        }
        if let Some((_, indices)) = groups.iter_mut().find(|(p, _)| *p == dir) {
            indices.push(i);
        } else if groups.len() < MAX_IMPORT_FILES {
            groups.push((dir, vec![i]));
        }
    }
    let mut hits = vec![];
    let mut bytes = MAX_GO_BYTES;
    let mut scan_budget = MAX_GO_SCAN + MAX_GO_BYTES;
    let mut remaining = MAX_GO_SIBLINGS;
    let mut parses = MAX_IMPORT_FILES;
    'package: for (dir, indices) in groups {
        let mut candidates: Vec<_> = scope
            .allowed
            .iter()
            .filter(|path| {
                path.parent() == Some(dir.as_path())
                    && path.extension().is_some_and(|e| e == "go")
                    && !path
                        .file_name()
                        .is_some_and(|s| s.to_string_lossy().ends_with("_test.go"))
                    && (scope.allow_tests || !is_test_file(path))
            })
            .take(remaining + 1)
            .collect();
        if candidates.len() > remaining {
            continue;
        }
        candidates.sort();
        remaining -= candidates.len();
        let mut found = HashMap::new();
        let mut ambiguous = HashSet::new();
        let mut package = None;
        for path in candidates {
            if !direct_path(scope.path, path) {
                continue 'package;
            }
            let Ok(meta) = path.symlink_metadata() else {
                continue 'package;
            };
            if !meta.is_file() {
                continue 'package;
            }
            if meta.len() > MAX_BYTES {
                let Some(src) = scan_large_go(path, &mut scan_budget) else {
                    continue 'package;
                };
                for &i in &indices {
                    if has_identifier(&src, calls[i].name) {
                        ambiguous.insert(i);
                    }
                }
                continue;
            }
            if meta.len() > scan_budget {
                continue 'package;
            }
            scan_budget -= meta.len();
            let Some(src) = read_source(path) else {
                continue 'package;
            };
            if !indices.iter().any(|&i| has_identifier(&src, calls[i].name)) {
                continue;
            }
            if parses == 0 || src.len() as u64 > bytes {
                continue 'package;
            }
            bytes -= src.len() as u64;
            parses -= 1;
            let Ok(tree) = get_or_parse_tree_pooled(&path.to_string_lossy(), &src, "go") else {
                continue 'package;
            };
            let root = tree.root_node();
            let Some(pkg) = go_package(root, &src) else {
                continue 'package;
            };
            // An executable (often a build-ignored generator) cannot
            // contribute declarations to an imported package.
            if pkg == "main" {
                continue;
            }
            if package.as_ref().is_some_and(|p| p != pkg) {
                continue 'package;
            }
            package = Some(pkg.to_owned());
            let Some(lang) = get_language_impl("go") else {
                continue 'package;
            };
            let mut c = root.walk();
            for node in root.named_children(&mut c) {
                let indexed = node.kind() == "var_declaration";
                if !indexed && !matches!(node.kind(), "function_declaration" | "method_declaration")
                {
                    continue;
                }
                let decl = if indexed {
                    let Some(spec) = node
                        .named_child(0)
                        .filter(|s| node.named_child_count() == 1 && s.kind() == "var_spec")
                    else {
                        continue;
                    };
                    if !spec
                        .child_by_field_name("value")
                        .and_then(|v| v.named_child(0))
                        .is_some_and(|v| v.kind() == "composite_literal")
                    {
                        continue;
                    }
                    spec
                } else {
                    node
                };
                let Some(name) = decl.child_by_field_name("name") else {
                    continue;
                };
                let name = text(name, &src);
                for &i in &indices {
                    let call = &calls[i];
                    let Some(Some((_, aliased))) = imports.get(call.receiver) else {
                        continue;
                    };
                    if indexed != call.indexed
                        || name != call.name
                        || (!aliased && pkg != call.receiver)
                        || (node.kind() == "method_declaration") != call.owner.is_some()
                        || lang.get_receiver_type(&node, src.as_bytes()).as_deref() != call.owner
                    {
                        continue;
                    }
                    if found.contains_key(&i) {
                        ambiguous.insert(i);
                    }
                    if let Some(mut hit) = result(path, node, &src, scope.allow_tests) {
                        if !indexed {
                            hit.call_site = Some(CallSite::at(scope.path, call.line));
                        }
                        found.insert(i, hit);
                    } else {
                        ambiguous.insert(i);
                    }
                }
            }
        }
        hits.extend(found.into_iter().filter(|(i, _)| !ambiguous.contains(i)));
    }
    hits.sort_by_key(|(i, _)| *i);
    hits.into_iter()
        .filter_map(|(i, hit)| {
            let call = &calls[i];
            if call.indexed && (hit.lines.1 - hit.lines.0 >= 20 || hit.code.len() > 1200) {
                return None;
            }
            if call.priority == 1
                && !call.indexed
                && !mentioned(call.name, scope.query, false)
                && (hit.lines.1 - hit.lines.0 >= 24
                    || hit.code.len() > 1600
                    || term_mask(&hit.code, scope.query) == 0)
            {
                return None;
            }
            Some(hit)
        })
        .take(2)
        .collect()
}

#[test]
fn filtered_go_packages_do_not_consume_production_sibling_budget() {
    use std::fs;
    let temp = tempfile::tempdir().unwrap();
    let mut allowed = HashSet::new();
    let mut add = |name: &str, code: &str| {
        let path = temp.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, code).unwrap();
        allowed.insert(path.clone());
        path
    };
    add("go.mod", "module demo.local/module\n");
    let caller = add(
        "api.go",
        "package api\nimport \"demo.local/module/tests\"\nimport \"demo.local/module/checks\"\nfunc run() bool { return tests.Ready() && checks.Enabled() }",
    );
    for i in 0..MAX_GO_SIBLINGS {
        let path = add(&format!("tests/helper{i}.go"), "package tests\n");
        assert!(is_test_file(&path));
    }
    let production = add(
        "checks/checks.go",
        "package checks\nfunc Enabled() bool { return true }",
    );
    // Go's test suffix is _test.go. A test_ prefix alone is ordinary Go source.
    let helper = add("checks/test_helper.go", "package checks\n");
    assert!(!is_test_file(&helper));
    add(
        "checks/checks_test.go",
        "package checks\nfunc Enabled() bool { return false }",
    );
    let primary = SearchResult {
        file: caller.to_string_lossy().into_owned(),
        lines: (4, 4),
        ..Default::default()
    };
    let hits = super::super::dependencies(&primary, None, &allowed, false, &[]);
    assert_eq!(hits.len(), 1);
    assert_eq!(Path::new(&hits[0].file), production);
    fs::write(
        helper,
        "package checks\nfunc Enabled() bool { return false }",
    )
    .unwrap();
    assert!(super::super::dependencies(&primary, None, &allowed, false, &[]).is_empty());
}
