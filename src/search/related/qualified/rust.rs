//! Resolve explicit Rust module paths. A bare prefix only binds when a
//! matching out-of-line module is declared locally or explicitly imported.
use super::*;

// Walk the entire stack, so doc or lint attributes cannot conceal a
// conditional binding or a module with a path override.
pub(in crate::search::related) fn unconditional(node: Node, src: &str) -> bool {
    let mut prev = node.prev_named_sibling();
    while let Some(item) = prev {
        match item.kind() {
            "line_comment" | "block_comment" => {}
            "attribute_item" => {
                let Some(attr) = item.named_child(0).and_then(|a| a.named_child(0)) else {
                    return false;
                };
                if !matches!(
                    text(attr, src),
                    "inline"
                        | "must_use"
                        | "cold"
                        | "deprecated"
                        | "doc"
                        | "allow"
                        | "warn"
                        | "deny"
                        | "forbid"
                ) {
                    return false;
                }
            }
            _ => break,
        }
        prev = item.prev_named_sibling();
    }
    !node.has_error()
}

// A bare selector must name the imported module itself. Resolve nested
// groups including `use crate::{codec::{self, Error}}` and `self as X`.
// Keep unrelated and conditional imports as blockers for duplicate aliases.
pub(in crate::search::related) fn imported_modules<'a>(
    root: Node,
    src: &'a str,
) -> HashMap<&'a str, Option<String>> {
    let mut imports = HashMap::new();
    let mut cursor = root.walk();
    for node in root.named_children(&mut cursor) {
        let mut bind = |name, path| {
            imports
                .entry(name)
                .and_modify(|old| *old = None)
                .or_insert(path);
        };
        if node.kind() != "use_declaration" {
            if matches!(
                node.kind(),
                "type_item"
                    | "struct_item"
                    | "enum_item"
                    | "trait_item"
                    | "union_item"
                    | "extern_crate_declaration"
            ) {
                if let Some(name) = node
                    .child_by_field_name("alias")
                    .or_else(|| node.child_by_field_name("name"))
                {
                    bind(text(name, src), None);
                }
            }
            continue;
        }
        let Some(arg) = node.child_by_field_name("argument") else {
            continue;
        };
        let ordinary = unconditional(node, src);
        for (path, name) in rust_use_paths(arg, src) {
            let valid = ordinary && matches!(path.as_slice(), ["crate" | "super" | "self", _]);
            bind(name, valid.then(|| path.join("::")));
        }
    }
    imports
}

// The filename alone cannot distinguish an out-of-line module from an
// inline one, a re-export or a type with associated functions.
fn declared(
    scope: &Scope<'_>,
    module: &str,
    files: &mut HashMap<PathBuf, Option<(String, Tree)>>,
) -> bool {
    let Some((root, name)) = module.split_once("::") else {
        return false;
    };
    let (tree, src) = if root == "self" {
        (scope.root, scope.src)
    } else {
        let Some(owner) = rust_path(scope.path, root, scope.allowed) else {
            return false;
        };
        if !direct_path(scope.path, &owner)
            || files.len() >= MAX_IMPORT_FILES && !files.contains_key(&owner)
        {
            return false;
        }
        let Some((src, tree)) = files.entry(owner.clone()).or_insert_with(|| parse(&owner)) else {
            return false;
        };
        (tree.root_node(), src.as_str())
    };
    let mut cursor = tree.walk();
    only(tree.named_children(&mut cursor).filter(|n| {
        n.kind() == "mod_item"
            && n.child_by_field_name("name")
                .is_some_and(|id| text(id, src) == name)
    }))
    .is_some_and(|decl| decl.child_by_field_name("body").is_none() && unconditional(decl, src))
}

fn ordinary_modules<'a>(root: Node, src: &'a str) -> HashMap<&'a str, bool> {
    let mut modules = HashMap::new();
    let mut cursor = root.walk();
    for node in root.named_children(&mut cursor) {
        if node.kind() != "mod_item" {
            continue;
        }
        let Some(id) = node.child_by_field_name("name") else {
            continue;
        };
        let ordinary = node.child_by_field_name("body").is_none() && unconditional(node, src);
        modules
            .entry(text(id, src))
            .and_modify(|ok| *ok = false)
            .or_insert(ordinary);
    }

    modules
}

// At a crate root an unqualified module prefix may be a local module.
// A matching file alone is insufficient because external crates and
// imported types share that namespace.
pub(in crate::search::related) fn root_modules<'a>(root: Node, src: &'a str) -> HashSet<&'a str> {
    let mut declared = ordinary_modules(root, src);
    for alias in imported_modules(root, src).keys() {
        declared.remove(alias);
    }
    declared
        .into_iter()
        .filter_map(|(name, ok)| ok.then_some(name))
        .collect()
}

pub(super) fn resolve_calls(scope: &Scope<'_>) -> Vec<SearchResult> {
    // The file's module table is not the namespace of an inline module.
    // Only crate-root paths are independent of that extra nesting.
    let mut ancestor = scope.focus.parent();
    let mut nested = false;
    while let Some(node) = ancestor {
        if node.kind() == "mod_item" {
            nested = true;
            break;
        }
        ancestor = node.parent();
    }
    let modules = ordinary_modules(scope.root, scope.src);
    let mut cursor = scope.root.walk();
    // A block-local use can shadow a top-level module even when its
    // declaration follows the call. Only explicit roots are safe then.
    let mut pending = vec![scope.focus];
    let mut shadows = false;
    while let Some(n) = pending.pop() {
        if matches!(
            n.kind(),
            "mod_item"
                | "use_declaration"
                | "type_item"
                | "struct_item"
                | "enum_item"
                | "trait_item"
                | "union_item"
                | "extern_crate_declaration"
        ) {
            shadows = true;
            break;
        }
        pending.extend(n.named_children(&mut cursor));
    }
    let mut imports = imported_modules(scope.root, scope.src);
    // A generic type can have associated functions with the same spelling.
    for owner in std::iter::successors(Some(scope.focus), |n| n.parent()) {
        if owner.kind() == "block" {
            shadows = true;
        }
        if let Some(generics) = owner.child_by_field_name("type_parameters") {
            for item in generics.named_children(&mut cursor) {
                if let Some(name) = item.child_by_field_name("name") {
                    imports.insert(text(name, scope.src), None);
                }
            }
        }
    }

    let mut stack = vec![scope.focus];
    let mut files = HashMap::new();
    let mut hits = Vec::new();
    let mut calls = vec![];
    while let Some(node) = stack.pop() {
        if node != scope.focus
            && matches!(
                node.kind(),
                "function_item" | "mod_item" | "closure_expression"
            )
        {
            continue;
        }
        stack.extend(node.named_children(&mut cursor));
        if node.kind() != "call_expression" || node.has_error() {
            continue;
        }
        let Some(f) = node
            .child_by_field_name("function")
            .filter(|f| f.kind() == "scoped_identifier")
        else {
            continue;
        };
        let (Some(path), Some(name)) =
            (f.child_by_field_name("path"), f.child_by_field_name("name"))
        else {
            continue;
        };
        if scope
            .rows
            .as_ref()
            .is_some_and(|r| !r.contains(&name.start_position().row))
        {
            continue;
        }
        let prefix = text(path, scope.src);
        if nested && !prefix.starts_with("crate::") && prefix != "crate" {
            continue;
        }
        let symbol = text(name, scope.src);
        if !prefix
            .split("::")
            .all(|s| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_'))
        {
            continue;
        }
        let mut imported = false;
        let module = match prefix.split("::").next() {
            Some("self")
                if prefix
                    .split("::")
                    .nth(1)
                    .is_some_and(|s| modules.get(s) == Some(&true)) =>
            {
                prefix.to_owned()
            }
            Some("crate")
                if scope
                    .path
                    .file_name()
                    .is_some_and(|s| s == "lib.rs" || s == "main.rs") =>
            {
                if !prefix
                    .split("::")
                    .nth(1)
                    .is_some_and(|s| modules.get(s) == Some(&true))
                {
                    continue;
                }
                prefix.to_owned()
            }
            Some("crate" | "super") => prefix.to_owned(),
            Some(s) if !shadows && modules.get(s) == Some(&true) && !imports.contains_key(s) => {
                format!("self::{prefix}")
            }
            Some(_) if !shadows && !nested && !modules.contains_key(prefix) => {
                let Some(Some(path)) = imports.get(prefix) else {
                    continue;
                };
                imported = true;
                path.clone()
            }
            _ => continue,
        };
        if !mentioned(symbol, scope.query, false)
            && priority(node, scope.focus, scope.src) == 0
            && !node
                .parent()
                .is_some_and(|n| n.kind() == "return_expression")
            && !node
                .parent()
                .is_some_and(|p| p.kind() == "block" && node.next_named_sibling().is_none())
            && !flow::consumed(node, scope.src, scope.rows.as_ref())
        {
            continue;
        }
        let arity = if imported {
            let Some(args) = node.child_by_field_name("arguments") else {
                continue;
            };
            Some(
                args.named_children(&mut cursor)
                    .filter(|a| !a.is_extra())
                    .count(),
            )
        } else {
            None
        };
        calls.push((
            mentioned(symbol, scope.query, false),
            (name.start_position().row + 1, node.start_byte()),
            module,
            symbol,
            arity,
        ));
    }
    // Prefer explicitly named operations, then source order. Duplicate
    // calls do not consume the second distinct body slot.
    calls.sort_by_key(|(named, start, ..)| (!named, *start));
    let mut seen = HashSet::new();
    for (_, (line, _), module, symbol, arity) in calls {
        if !seen.insert((module.clone(), symbol)) {
            continue;
        }
        if arity.is_some() && !declared(scope, &module, &mut files) {
            continue;
        }
        let Some(file) = rust_path(scope.path, &module, scope.allowed) else {
            continue;
        };
        if file == scope.path
            || !direct_path(scope.path, &file)
            || !scope.allow_tests && is_test_file(&file)
            || files.len() >= MAX_IMPORT_FILES && !files.contains_key(&file)
        {
            continue;
        }
        let Some((src, tree)) = files.entry(file.clone()).or_insert_with(|| parse(&file)) else {
            continue;
        };
        let root = tree.root_node();
        let mut c = root.walk();
        let Some(def) = only(root.named_children(&mut c).filter(|n| {
            n.kind() == "function_item"
                && n.child_by_field_name("name")
                    .is_some_and(|id| text(id, src) == symbol)
        })) else {
            continue;
        };
        if let Some(expected) = arity {
            // A conditional definition can disappear at build time. Nested
            // functions are separate evidence from the imported operation.
            if !unconditional(def, src)
                || def.child_by_field_name("body").is_some_and(|body| {
                    body.named_children(&mut body.walk())
                        .any(|x| x.kind() == "function_item")
                })
            {
                continue;
            }
            let Some(params) = def.child_by_field_name("parameters") else {
                continue;
            };
            if params
                .named_children(&mut c)
                .filter(|p| !p.is_extra())
                .count()
                != expected
            {
                continue;
            }
        }
        let mut prev = def.prev_named_sibling();
        let mut excluded = false;
        while let Some(attr) = prev {
            match attr.kind() {
                "line_comment" | "block_comment" => (),
                "attribute_item" => {
                    let a: String = text(attr, src).split_whitespace().collect();
                    excluded |= a.contains("cfg(test)") || a == "#[test]";
                }
                _ => break,
            }
            prev = attr.prev_named_sibling();
        }
        if excluded && !scope.allow_tests {
            continue;
        }
        if let Some(mut hit) = result(&file, def, src, scope.allow_tests) {
            hit.call_site = Some(CallSite::at(scope.path, line));
            hits.push(hit);
            if hits.len() == 2 {
                break;
            }
        }
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    fn linked(import: &str, owner: &str, function: &str, anchors: Option<&[usize]>) -> bool {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let api = root.join("api.rs");
        let lib = root.join("lib.rs");
        let codec = root.join("codec.rs");
        std::fs::write(&lib, format!("mod api;\n{owner}")).unwrap();
        std::fs::write(&api, format!("{import}\n{function}")).unwrap();
        std::fs::write(&codec, "pub fn split(x:i32)->(i32,i32){(x,1)}").unwrap();
        let allowed = HashSet::from([api.clone(), lib, codec.clone()]);
        let hit = SearchResult {
            file: api.to_string_lossy().into_owned(),
            lines: (2, function.lines().count() + 1),
            ..Default::default()
        };
        super::super::super::dependencies(&hit, anchors, &allowed, false, &[])
            .iter()
            .any(|r| r.file == codec.to_string_lossy() && r.call_site.is_some())
    }

    #[test]
    fn rooted_rust_module_import_tracks_checked_tuple_outputs() {
        let caller = "fn run(x:i32)->i32 {\n let (n, size) = part::split(x);\n if size == 0 { return 0; }\n n\n}";
        for import in [
            "use crate::{codec::{self as part}};",
            "use crate::codec as part;",
            "use super::codec as part;",
        ] {
            assert!(linked(import, "mod codec;", caller, None), "{import}");
            assert!(!linked(import, "mod codec;", caller, Some(&[0, 2, 3])));
        }
        assert!(linked(
            "use crate::{codec::{self, Other}};",
            "mod codec;",
            &caller.replace("part::", "codec::"),
            None
        ));
    }

    #[test]
    fn imported_module_must_be_unique_visible_and_ordinary() {
        let caller = "fn run(x:i32)->(i32,i32) { part::split(x) }";
        let import = "use crate::codec as part;";
        for invalid in [
            "use external::codec as part;",
            "#[cfg(test)] use crate::codec as part;",
            "use crate::codec as part; use other::part;",
            "use crate::codec as part; struct part;",
        ] {
            assert!(!linked(invalid, "mod codec;", caller, None), "{invalid}");
        }
        for owner in [
            "",
            "mod codec {}",
            "mod codec; mod codec;",
            "#[path=\"other.rs\"] mod codec;",
        ] {
            assert!(!linked(import, owner, caller, None), "{owner}");
        }
        for function in [
            "fn run() { use other::part; part::split(1) }",
            "fn run<part>() { part::split(1) }",
            "fn run() { part::split(1,2) }",
        ] {
            assert!(!linked(import, "mod codec;", function, None), "{function}");
        }
    }
}
