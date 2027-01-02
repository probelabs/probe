//! Functions for finding symbols in files.
//!
//! This module provides functions for finding symbols (functions, structs, classes, etc.)
//! in files using tree-sitter.
//! Supports returning ALL matching symbols for disambiguation when names are ambiguous.

mod go;
mod script;
use crate::language::typescript;
use anyhow::Result;
use probe_code::models::SearchResult;
use std::path::Path;

pub(crate) use crate::language::cpp::declarator_name;

/// A C++ method may be declared in its class or defined separately as
/// Owner<T>::method. Follow the declarator, never the return type or args.
pub(crate) fn method_name<'a>(
    node: tree_sitter::Node<'_>,
    source: &'a [u8],
) -> Option<(Option<&'a str>, &'a str)> {
    if node.kind() != "function_definition" {
        return None;
    }
    let mut name = declarator_name(node)?;
    let mut owner = None;
    while name.kind() == "qualified_identifier" {
        let scope = name.child_by_field_name("scope")?;
        let id = scope.child_by_field_name("name").unwrap_or(scope);
        owner = Some(id.utf8_text(source).ok()?);
        name = name.child_by_field_name("name")?;
    }
    let id = name.utf8_text(source).ok()?;
    matches!(name.kind(), "identifier" | "field_identifier").then_some((owner, id))
}

// Name-based reads can navigate constants without promising an editable
// replacement span. Ruby heredocs, for example, extend past the assignment.
fn read_only_constant(node: tree_sitter::Node<'_>, selector: Selector<'_>) -> bool {
    matches!(
        (selector, node.kind()),
        (Selector::Rust, "const_item" | "static_item")
            | (Selector::Ruby, "assignment")
            | (Selector::Go, "var_spec" | "const_spec")
    )
}

// Ruby places heredoc bodies after the statement, sometimes after a
// trailing comment. Two statements can open different bodies on one line.
// A contiguous read can't represent either declaration alone in that case.
fn ruby_assignment_end(node: tree_sitter::Node<'_>) -> Option<tree_sitter::Node<'_>> {
    let mut pending = vec![node];
    let mut opens = 0usize;
    let mut bodies = 0usize;
    while let Some(n) = pending.pop() {
        match n.kind() {
            "heredoc_beginning" => opens += 1,
            "heredoc_body" => bodies += 1,
            _ => {}
        }
        pending.extend(n.named_children(&mut n.walk()));
    }
    let external = opens.checked_sub(bodies)?;
    if external == 0 {
        return Some(node);
    }
    if node
        .prev_named_sibling()
        .is_some_and(|n| n.end_position().row == node.start_position().row)
    {
        return None;
    }
    let mut next = std::iter::successors(node.next_named_sibling(), |n| n.next_named_sibling())
        .skip_while(|n| n.kind() == "comment");
    let mut end = node;
    for _ in 0..external {
        end = next
            .next()
            .filter(|n| n.kind() == "heredoc_body" && !n.has_error())?;
    }
    Some(end)
}

// Operator names are not necessarily identifiers. Only accept them from a
// declaration's name field. In particular, a singleton receiver and the old
// name on the right of a Ruby alias are references.
fn declaration_field<'a>(
    node: tree_sitter::Node<'a>,
    language: Selector<'_>,
) -> Option<tree_sitter::Node<'a>> {
    match node.kind() {
        // Use only direct item declarations. A block-local const must
        // never resolve as a member of the surrounding impl.
        "const_item" | "static_item" if matches!(language, Selector::Rust) => {
            let parent = node.parent()?;
            let owner = match parent.kind() {
                "source_file" => parent,
                "declaration_list" => parent.parent()?,
                _ => return None,
            };
            if !matches!(
                owner.kind(),
                "source_file" | "mod_item" | "impl_item" | "trait_item"
            ) {
                return None;
            }
            let name = node.child_by_field_name("name")?;
            (name.kind() == "identifier"
                && !name.is_missing()
                && !node.has_error()
                && owner.child_by_field_name("trait").is_none())
            .then_some(name)
        }
        "assignment" if matches!(language, Selector::Ruby) => {
            let parent = node.parent()?;
            if !(parent.kind() == "program"
                || parent.kind() == "body_statement"
                    && matches!(parent.parent()?.kind(), "module" | "class"))
            {
                return None;
            }
            let name = node.child_by_field_name("left")?;
            (name.kind() == "constant"
                && !name.is_missing()
                && !node.has_error()
                && standalone_binding(node))
            .then_some(name)
        }
        "method" | "singleton_method" | "alias" | "class" | "module"
            if matches!(language, Selector::Ruby) =>
        {
            let name = node.child_by_field_name("name")?;
            let valid = match node.kind() {
                "class" | "module" => matches!(name.kind(), "constant" | "scope_resolution"),
                "alias" if node.has_error() => false,
                "alias" if name.kind() == "simple_symbol" => true,
                _ => matches!(
                    name.kind(),
                    "identifier" | "operator" | "setter" | "constant"
                ),
            };
            (valid && !name.is_missing() && !name.has_error()).then_some(name)
        }
        "function_declaration" if matches!(language, Selector::Swift) => {
            // Swift's first name field holds the callable, later fields may
            // describe its return type. Built-in operators are anonymous.
            let name = node.child_by_field_name("name")?;
            (!name.is_missing()
                && (!name.is_named() || matches!(name.kind(), "custom_operator" | "bang")))
            .then_some(name)
        }
        _ => None,
    }
}

// A direct identifier can be a return type, initializer or other use.
// Only a binding field may act as an owner or supply a definition signature.
fn binding_key<'a>(
    node: tree_sitter::Node<'a>,
    selector: Selector<'_>,
) -> Option<tree_sitter::Node<'a>> {
    if matches!(selector, Selector::JavaScript | Selector::TypeScript(_)) {
        if script::reference(node) || node.kind() == "arrow_function" {
            return None;
        }
        if let Some(name) = script::declaration_key(node) {
            return Some(name);
        }
    }
    if let Some(name) = declaration_field(node, selector) {
        return Some(name);
    }
    let field = match node.kind() {
        "assignment" => "left",
        "ui_object_definition" => "type_name",
        "let_declaration" => "pattern",
        "declaration" | "field_declaration" => "declarator",
        _ => "name",
    };
    node.child_by_field_name(field)
}

// An impl owns methods but is not itself the type definition.
fn owner_key<'a>(
    node: tree_sitter::Node<'a>,
    selector: Selector<'_>,
) -> Option<tree_sitter::Node<'a>> {
    if node.kind() == "impl_item" {
        return node.child_by_field_name("type");
    }
    binding_key(node, selector)
}

fn declares(node: tree_sitter::Node<'_>, selector: Selector<'_>, src: &[u8], leaf: &str) -> bool {
    if matches!(selector, Selector::Go) && go::is_value_spec(node) {
        return go::package_name(node, src, leaf).is_some();
    }
    if matches!(selector, Selector::CFamily(_)) {
        if let Some(declared) = function_declarator_path(node, src) {
            return declared.last() == Some(&leaf);
        }
    }
    if let Some((_, id)) = method_name(node, src) {
        return id == leaf;
    }
    if node.kind() == "singleton_method"
        && node
            .child_by_field_name("object")
            .is_some_and(|obj| obj.kind() != "self")
    {
        // An explicit, possibly dynamic receiver is not the enclosing class.
        return false;
    }
    let Some(mut key) = binding_key(node, selector) else {
        return false;
    };
    if key.kind() == "function_declarator" {
        let Some(name) = key.child_by_field_name("declarator") else {
            return false;
        };
        key = name;
    }
    key.utf8_text(src).is_ok_and(|name| {
        name == leaf || (node.kind() == "alias" && name.strip_prefix(':') == Some(leaf))
    })
}

/// Chained assignments and comma-separated declarations also own other
/// bindings. A read may show them together, but a named replacement
/// cannot safely take ownership of the siblings.
fn standalone_binding(node: tree_sitter::Node<'_>) -> bool {
    match node.kind() {
        "assignment" => {
            !node.parent().is_some_and(|p| p.kind() == "assignment")
                && !node
                    .child_by_field_name("right")
                    .is_some_and(|rhs| rhs.kind() == "assignment")
        }
        "declaration" | "field_declaration" | "var_spec" | "const_spec" => {
            let mut cursor = node.walk();
            let grouped = node.children(&mut cursor).any(|c| c.kind() == ",");
            !grouped
        }
        _ => true,
    }
}

/// Walk up the AST parent chain to find the enclosing class/struct/namespace name.
/// Returns "ClassName.symbolName" for methods, or just "symbolName" for top-level symbols.
fn get_qualified_name<'a>(
    node: tree_sitter::Node<'a>,
    symbol_name: &str,
    selector: Selector<'_>,
    language_impl: &dyn crate::language::language_trait::LanguageImpl,
    content: &[u8],
) -> String {
    if let Some(owner) = language_impl.get_receiver_type(&node, content) {
        return format!("{owner}.{symbol_name}");
    }
    if matches!(selector, Selector::CFamily(_)) {
        // Use the same declarators for replayable names as for selection.
        let mut names =
            function_declarator_path(node, content).unwrap_or_else(|| vec![symbol_name]);
        names.reverse();
        for parent in std::iter::successors(node.parent(), |n| n.parent()) {
            if let Some(path) = function_declarator_path(parent, content) {
                names.extend(path.into_iter().rev());
            } else if matches!(
                parent.kind(),
                "namespace_definition" | "class_specifier" | "struct_specifier" | "union_specifier"
            ) {
                if let Some(key) = parent.child_by_field_name("name") {
                    let mut parts = Vec::new();
                    if scope_parts(key, content, false, &mut parts).is_some() {
                        names.extend(parts.into_iter().rev().map(|(name, _)| name));
                    }
                }
            }
        }
        names.reverse();
        return names.join(".");
    }
    let mut names = vec![symbol_name];
    // An out-of-line C++ definition can still be inside a namespace.
    if let Some((Some(owner), _)) = method_name(node, content) {
        names.push(owner);
    }
    let mut current = node.parent();
    while let Some(parent) = current {
        if language_impl.is_acceptable_parent(&parent) {
            if let Some(key) = owner_key(parent, selector) {
                if let Ok(name) = key.utf8_text(content) {
                    names.push(name);
                }
            }
        }
        current = parent.parent();
    }
    names.reverse();
    names.join(".")
}

// A selector may omit outer scopes, but never skip an intervening owner.
fn matches_path(name: &str, query: &str) -> bool {
    name.strip_suffix(query)
        .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('.'))
}

// `Stack.size` can select `Stack<T>.size`. Shorten only the direct impl's
// type, keeping any enclosing modules and the reported specialization.
fn rust_method_shorthand(node: tree_sitter::Node<'_>, name: &str, src: &[u8]) -> Option<String> {
    let owner = node.parent()?.parent()?;
    if node.kind() != "function_item" || owner.kind() != "impl_item" {
        return None;
    }
    let ty = owner.child_by_field_name("type")?;
    if ty.kind() != "generic_type" {
        return None;
    }
    let base = ty.child_by_field_name("type")?.utf8_text(src).ok()?;
    let (owners, method) = name.rsplit_once('.')?;
    let prefix = owners.strip_suffix(ty.utf8_text(src).ok()?)?;
    Some(format!("{prefix}{base}.{method}"))
}

#[derive(Clone, Copy)]
enum Selector<'a> {
    Other,
    CFamily(&'a [&'a str]),
    Go,
    Haskell,
    JavaScript,
    Rust,
    Ruby,
    Swift,
    TypeScript(&'a str),
}

/// Match C-family definitions by the *declared* name. Following only the
/// declarator avoids mistaking return types, parameters or calls for names.
fn function_declarator_path<'s>(
    node: tree_sitter::Node<'_>,
    source: &'s [u8],
) -> Option<Vec<&'s str>> {
    if node.kind() != "function_definition" {
        return None;
    }
    let mut name = node.child_by_field_name("declarator")?;
    let mut function = false;
    loop {
        name = match name.kind() {
            "function_declarator" => {
                function = true;
                name.child_by_field_name("declarator")?
            }
            "pointer_declarator" => name.child_by_field_name("declarator")?,
            "reference_declarator" | "parenthesized_declarator" => name.named_child(0)?,
            _ => break,
        };
    }
    if !function {
        return None;
    }
    let mut owners = Vec::new();
    while name.kind() == "qualified_identifier" {
        if let Some(scope) = name.child_by_field_name("scope") {
            let owner = scope.child_by_field_name("name").unwrap_or(scope);
            owners.push(owner.utf8_text(source).ok()?);
        }
        name = name.child_by_field_name("name")?;
    }
    if !matches!(
        name.kind(),
        "identifier" | "field_identifier" | "destructor_name"
    ) {
        return None;
    }
    owners.push(name.utf8_text(source).ok()?);
    Some(owners)
}

/// Read owner segments from the grammar. Colons inside a template argument
/// belong to its type, and only individual namespace segments may be inline.
fn scope_parts<'s>(
    node: tree_sitter::Node<'_>,
    source: &'s [u8],
    inline: bool,
    parts: &mut Vec<(&'s str, bool)>,
) -> Option<()> {
    match node.kind() {
        "nested_namespace_specifier" => {
            let mut next_inline = inline;
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if child.kind() == "inline" {
                    next_inline = true;
                } else if child.is_named() && !child.is_extra() {
                    scope_parts(child, source, next_inline, parts)?;
                    next_inline = false;
                }
            }
        }
        "qualified_identifier" => {
            if let Some(owner) = node.child_by_field_name("scope") {
                scope_parts(owner, source, false, parts)?;
            }
            scope_parts(node.child_by_field_name("name")?, source, false, parts)?;
        }
        "template_type" => scope_parts(node.child_by_field_name("name")?, source, false, parts)?,
        _ => parts.push((node.utf8_text(source).ok()?, inline)),
    }
    Some(())
}

/// Match a suffix of the declared name and its lexical owners. Inline
/// namespaces are optional, even when they repeat a neighboring name.
fn matches_declaration_path(
    node: tree_sitter::Node<'_>,
    source: &[u8],
    declared: &[&str],
    wanted: &[&str],
) -> bool {
    if wanted.len() <= declared.len() {
        return declared.ends_with(wanted);
    }
    if !wanted.ends_with(declared) {
        return false;
    }
    let wanted = &wanted[..wanted.len() - declared.len()];
    // pending[i] means we still need the first i components of the selector.
    // Keep both possibilities at an inline boundary, without backtracking.
    let mut pending = vec![false; wanted.len() + 1];
    pending[wanted.len()] = true;
    let mut parent = node.parent();
    let mut parts = Vec::new();
    while let Some(scope) = parent {
        parent = scope.parent();
        parts.clear();
        match scope.kind() {
            "function_definition" => {
                let Some(names) = function_declarator_path(scope, source) else {
                    return false;
                };
                parts.extend(names.into_iter().map(|name| (name, false)));
            }
            "namespace_definition" | "class_specifier" | "struct_specifier" | "union_specifier" => {
                let Some(id) = scope.child_by_field_name("name") else {
                    continue;
                };
                let inline = scope.child(0).is_some_and(|child| child.kind() == "inline");
                if scope_parts(id, source, inline, &mut parts).is_none() {
                    return false;
                }
            }
            _ => continue,
        }
        for &(part, inline) in parts.iter().rev() {
            for (i, &name) in wanted.iter().enumerate() {
                pending[i] = (inline && pending[i]) || (pending[i + 1] && name == part);
            }
            pending[wanted.len()] &= inline;
            if pending[0] {
                return true;
            }
            if !pending.contains(&true) {
                return false;
            }
        }
    }
    false
}

/// Recursively collect ALL AST nodes matching the given symbol name.
/// Unlike `find_symbol_node` which early-returns on the first match,
/// this function pushes every match into the `matches` vector.
///
/// For nested symbols (e.g., "Class.method"), the search is scoped to
/// within the parent node, which typically yields a single result.
fn find_all_symbol_nodes<'a>(
    node: tree_sitter::Node<'a>,
    symbol_parts: &[&str],
    selector: Selector<'_>,
    language_impl: &dyn crate::language::language_trait::LanguageImpl,
    content: &'a [u8],
    debug_mode: bool,
    matches: &mut Vec<tree_sitter::Node<'a>>,
) {
    let current_symbol = symbol_parts[0];
    let is_nested = symbol_parts.len() > 1;
    let mut found_here = false;

    // Keep walking unmatched initializers, which may contain local types.
    if matches!(selector, Selector::Go)
        && go::is_value_spec(node)
        && !is_nested
        && go::package_name(node, content, current_symbol).is_some()
    {
        matches.push(node);
        return;
    }

    // Check the full selector even when the generic traversal has already
    // consumed an outer scope. An inner namespace may shadow its methods.
    if let Selector::TypeScript(query) = selector {
        if typescript::is_signature(node.kind())
            && node
                .child_by_field_name("name")
                .is_some_and(|key| key.utf8_text(content).ok() == query.rsplit('.').next())
            && typescript::signature_name(node, content)
                .is_some_and(|name| matches_path(&name, query))
        {
            matches.push(node);
            return;
        }
    }

    if let Selector::CFamily(full) = selector {
        if let Some(declared) = function_declarator_path(node, content) {
            if matches_declaration_path(node, content, &declared, full) {
                matches.push(node);
                return;
            }
            // A function can contain local types or define its own return type.
            // Consume its longest matching prefix before looking for locals.
            let mut remaining = symbol_parts;
            for i in (1..symbol_parts.len()).rev() {
                if declared.last() == Some(&symbol_parts[i - 1])
                    && matches_declaration_path(
                        node,
                        content,
                        &declared,
                        &full[..full.len() - symbol_parts.len() + i],
                    )
                {
                    remaining = &symbol_parts[i..];
                    break;
                }
            }
            for child in node.named_children(&mut node.walk()) {
                find_all_symbol_nodes(
                    child,
                    remaining,
                    selector,
                    language_impl,
                    content,
                    debug_mode,
                    matches,
                );
            }
            return;
        }
    }
    if let Some((owner, name)) = method_name(node, content) {
        if symbol_parts == [name] || owner.is_some_and(|id| symbol_parts == [id, name]) {
            matches.push(node);
        }
        return;
    }

    // Check if this node is an acceptable parent (function, struct, class, etc.)
    let js = matches!(selector, Selector::JavaScript | Selector::TypeScript(_));
    let key = if js {
        script::declaration_key(node)
    } else {
        declaration_field(node, selector)
    };
    // The immediate identifiers of an arrow are its parameter and/or body.
    // Neither declares the function. Still visit nested declarations below.
    // Haskell operators may have a signature without an implementation.
    if key.is_some()
        || (matches!(selector, Selector::Haskell) && language_impl.is_symbol_node(&node))
        || (language_impl.is_acceptable_parent(&node) && !(js && node.kind() == "arrow_function"))
    {
        if debug_mode {
            eprintln!(
                "[DEBUG] [find_all] Checking node type '{}' at {}:{} for symbol '{}'",
                node.kind(),
                node.start_position().row + 1,
                node.start_position().column + 1,
                current_symbol
            );
        }

        // Try to extract the name of this node
        let mut cursor = node.walk();
        for (child_index, child) in node.children(&mut cursor).enumerate() {
            if key.is_some_and(|key| key != child)
                || (is_nested && owner_key(node, selector) != Some(child))
            {
                continue;
            }
            // Bash exposes the function name as a word in the name field.
            if node.field_name_for_child(child_index as u32) == Some("name")
                || child.kind() == "identifier"
                || key == Some(child)
                || (is_nested && owner_key(node, selector) == Some(child))
                || child.kind() == "field_identifier"
                || child.kind() == "type_identifier"
                || child.kind() == "property_identifier"
                || child.kind() == "constant"
                || child.kind() == "name"
                || child.kind() == "variable"
                || child.kind() == "constructor"
                || child.kind() == "module_id"
                || child.kind() == "field_name"
                || child.kind() == "prefix_id"
            // PHP uses "name" for identifiers
            {
                if let Ok(name) = child.utf8_text(content) {
                    let name = if child.kind() == "simple_symbol" && node.kind() == "alias" {
                        name.strip_prefix(':').unwrap_or(name)
                    } else {
                        name
                    };
                    if debug_mode {
                        eprintln!(
                            "[DEBUG] [find_all] Found identifier: '{name}' (looking for '{current_symbol}')"
                        );
                    }

                    // The impl's type may be a generic_type. Match the
                    // actual type name, never its arguments or a trait.
                    // Keep the full name when displaying specializations.
                    let generic_owner = is_nested
                        && matches!(selector, Selector::Rust)
                        && node.kind() == "impl_item"
                        && child.kind() == "generic_type"
                        && child
                            .child_by_field_name("type")
                            .and_then(|n| n.utf8_text(content).ok())
                            == Some(current_symbol);
                    if generic_owner {
                        // Only methods declared by this impl may be accessed
                        // via the shorthand. A local function has another owner.
                        if symbol_parts.len() == 2 {
                            if let Some(body) = node.child_by_field_name("body") {
                                let mut items = body.walk();
                                matches.extend(body.named_children(&mut items).filter(|&item| {
                                    item.kind() == "function_item"
                                        && declares(item, selector, content, symbol_parts[1])
                                }));
                            }
                        }
                        found_here = true;
                        break;
                    }
                    if name == current_symbol {
                        if is_nested {
                            // Found the parent container — search within it for the child symbol
                            if debug_mode {
                                eprintln!(
                                    "[DEBUG] [find_all] Found parent '{}', searching for child '{}'",
                                    current_symbol,
                                    symbol_parts[1]
                                );
                            }
                            let mut inner_cursor = node.walk();
                            for inner_child in node.children(&mut inner_cursor) {
                                find_all_symbol_nodes(
                                    inner_child,
                                    &symbol_parts[1..],
                                    selector,
                                    language_impl,
                                    content,
                                    debug_mode,
                                    matches,
                                );
                            }
                            found_here = true;
                        } else {
                            // Simple match — this node IS the symbol
                            if debug_mode {
                                eprintln!(
                                    "[DEBUG] [find_all] Found symbol '{}' in {} at {}:{}-{}:{}",
                                    current_symbol,
                                    node.kind(),
                                    node.start_position().row + 1,
                                    node.start_position().column + 1,
                                    node.end_position().row + 1,
                                    node.end_position().column + 1
                                );
                            }
                            matches.push(node);
                            found_here = true;
                        }
                        break; // Don't check more identifiers of the same node
                    }
                }
            }

            // For function_declarator, we need to look one level deeper
            if child.kind() == "function_declarator" {
                let mut subcursor = child.walk();
                for subchild in child.children(&mut subcursor) {
                    if subchild.kind() == "identifier" {
                        if let Ok(name) = subchild.utf8_text(content) {
                            if name == current_symbol {
                                if is_nested {
                                    let mut inner_cursor = node.walk();
                                    for inner_child in node.children(&mut inner_cursor) {
                                        find_all_symbol_nodes(
                                            inner_child,
                                            &symbol_parts[1..],
                                            selector,
                                            language_impl,
                                            content,
                                            debug_mode,
                                            matches,
                                        );
                                    }
                                    found_here = true;
                                } else {
                                    matches.push(node);
                                    found_here = true;
                                }
                                break;
                            }
                        }
                    }
                }
                if found_here {
                    break;
                }
            }
        }
    }

    // Only recurse into children if the current node wasn't matched.
    // If matched, the node IS the result; its children are the body, not siblings.
    if !found_here {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            find_all_symbol_nodes(
                child,
                symbol_parts,
                selector,
                language_impl,
                content,
                debug_mode,
                matches,
            );
        }
    }
}

/// Text search fallback when AST-based symbol search fails.
/// Searches for lines containing the symbol name and returns a single result with context.
fn text_search_fallback(
    path: &Path,
    symbol: &str,
    content: &str,
    context_lines: usize,
    debug_mode: bool,
) -> Result<Vec<SearchResult>> {
    let symbol_parts: Vec<&str> = symbol.split('.').collect();
    let is_nested_symbol = symbol_parts.len() > 1;

    if debug_mode {
        eprintln!("\n[DEBUG] ===== Symbol Not Found in AST =====");
        eprintln!("[DEBUG] Symbol '{symbol}' not found in AST");
        eprintln!("[DEBUG] Trying text search fallback");
    }

    let lines: Vec<&str> = content.lines().collect();
    let mut found_line = None;

    let search_terms = if is_nested_symbol {
        if debug_mode {
            eprintln!(
                "[DEBUG] Using fallback search for nested symbol: looking for lines containing all parts"
            );
        }
        symbol_parts.to_vec()
    } else {
        vec![symbol]
    };

    if debug_mode {
        eprintln!(
            "[DEBUG] Performing text search for '{:?}' across {} lines",
            search_terms,
            lines.len()
        );
    }

    for (i, line) in lines.iter().enumerate() {
        let found = search_terms.iter().all(|term| line.contains(term));
        if found {
            found_line = Some(i + 1);
            if debug_mode {
                eprintln!(
                    "[DEBUG] Found symbol '{}' in line {}: '{}'",
                    symbol,
                    i + 1,
                    line.trim()
                );
            }
            break;
        }
    }

    if let Some(line_num) = found_line {
        if debug_mode {
            eprintln!("\n[DEBUG] ===== Symbol Found via Text Search =====");
            eprintln!("[DEBUG] Found symbol '{symbol}' using text search at line {line_num}");
        }

        let start_line = line_num.saturating_sub(context_lines).max(1);
        let end_line = line_num.saturating_add(context_lines).min(lines.len());
        let context = lines[start_line - 1..end_line].join("\n");

        let filename = path
            .file_name()
            .map(|f| f.to_string_lossy().to_string())
            .unwrap_or_default();
        let tokenized_content = crate::ranking::preprocess_text_with_filename(&context, &filename);

        return Ok(vec![SearchResult {
            file: path.to_string_lossy().to_string(),
            lines: (start_line, end_line),
            node_type: "text_search".to_string(),
            code: context,
            symbol_signature: None,
            matched_by_filename: None,
            rank: None,
            score: None,
            tfidf_score: None,
            bm25_score: None,
            tfidf_rank: None,
            bm25_rank: None,
            new_score: None,
            hybrid2_rank: None,
            combined_score_rank: None,
            file_unique_terms: None,
            file_total_matches: None,
            file_match_rank: None,
            block_unique_terms: None,
            block_total_matches: None,
            parent_file_id: None,
            block_id: None,
            matched_keywords: None,
            matched_lines: None,
            tokenized_content: Some(tokenized_content),
            lsp_info: None,
            context_role: None,
            owner_resolution: None,
            deferred_reads: Default::default(),
            call_site: None,
            parent_context: None,
        }]);
    }

    // Nothing found
    Ok(vec![])
}

/// Find ALL symbols matching the given name in a file.
///
/// Returns a Vec of SearchResults — one for each match. When a bare symbol name
/// like "process" matches multiple definitions (e.g., a top-level function AND class methods),
/// all matches are returned with `symbol_signature` set to qualified names for disambiguation
/// (e.g., "process", "DataProcessor.process", "StreamProcessor.process").
///
/// For dotted (nested) symbols like "DataProcessor.process", the search is scoped to
/// within the parent node, typically returning a single result.
///
/// # Arguments
///
/// * `path` - The path to the file to search in
/// * `symbol` - The name of the symbol to find (may include dots for nested symbols)
/// * `content` - The content of the file
/// * `_allow_tests` - Whether to include test files and test code blocks
/// * `context_lines` - Number of context lines to include (used in text search fallback)
///
/// # Returns
///
/// A Vec of SearchResults, or an error if the file couldn't be parsed.
/// Returns an empty Vec if no matches found (after text search fallback also fails).
pub fn find_all_symbols_in_file(
    path: &Path,
    symbol: &str,
    content: &str,
    _allow_tests: bool,
    context_lines: usize,
) -> Result<Vec<SearchResult>> {
    resolve_symbols(path, symbol, content, context_lines, &mut None)
}

fn resolve_symbols(
    path: &Path,
    symbol: &str,
    content: &str,
    context_lines: usize,
    first_position: &mut Option<tree_sitter::Point>,
) -> Result<Vec<SearchResult>> {
    // An empty file has no source range, even for the whole-file fallback.
    if content.is_empty() {
        return Ok(Vec::new());
    }
    let debug_mode = std::env::var("DEBUG").unwrap_or_default() == "1";

    let symbol_parts: Vec<&str> = symbol.split('.').collect();
    let leaf_symbol = *symbol_parts.last().unwrap_or(&symbol);

    if debug_mode {
        eprintln!("\n[DEBUG] ===== Symbol Search (find_all) =====");
        if symbol_parts.len() > 1 {
            eprintln!("[DEBUG] Searching for nested symbol '{symbol}' in file {path:?}");
        } else {
            eprintln!("[DEBUG] Searching for symbol '{symbol}' in file {path:?}");
        }
        eprintln!(
            "[DEBUG] Content size: {} bytes, {} lines",
            content.len(),
            content.lines().count()
        );
    }

    // Get the effective file extension to determine the language
    // (extensionless shell scripts resolve via first-line shebang sniffing)
    let extension = crate::language::factory::effective_extension(path, content.lines().next());

    let (extension, header) = crate::language::tree_cache::extraction_header(extension, content)?;
    // Get the language implementation for this extension
    let language_impl = match crate::language::factory::get_language_impl(extension) {
        Some(impl_) => impl_,
        None => {
            if debug_mode {
                eprintln!(
                    "[DEBUG] Language '{extension}' not supported for AST parsing, returning full file"
                );
            }
            // Return the entire file as a single SearchResult when language is unsupported
            let lines: Vec<&str> = content.lines().collect();
            let filename = path
                .file_name()
                .map(|f| f.to_string_lossy().to_string())
                .unwrap_or_default();
            let tokenized_content =
                crate::ranking::preprocess_text_with_filename(content, &filename);

            return Ok(vec![SearchResult {
                file: path.to_string_lossy().to_string(),
                lines: (1, lines.len()),
                node_type: "file".to_string(),
                code: content.to_string(),
                symbol_signature: None,
                matched_by_filename: None,
                rank: None,
                score: None,
                tfidf_score: None,
                bm25_score: None,
                tfidf_rank: None,
                bm25_rank: None,
                new_score: None,
                hybrid2_rank: None,
                combined_score_rank: None,
                file_unique_terms: None,
                file_total_matches: None,
                file_match_rank: None,
                block_unique_terms: None,
                block_total_matches: None,
                parent_file_id: None,
                block_id: None,
                matched_keywords: None,
                matched_lines: None,
                tokenized_content: Some(tokenized_content),
                lsp_info: None,
                context_role: None,
                owner_resolution: None,
                deferred_reads: Default::default(),
                call_site: None,
                parent_context: None,
            }]);
        }
    };

    if debug_mode {
        eprintln!("[DEBUG] Language detected: {extension}");
        eprintln!("[DEBUG] Using tree-sitter to parse file");
    }

    // Parse the file with tree-sitter using pooled parser
    let tree = if let Some(tree) = header {
        tree
    } else {
        let mut parser = crate::language::get_pooled_parser(extension)
            .map_err(|e| anyhow::anyhow!("Failed to get pooled parser: {}", e))?;
        let tree = parser.parse(content.as_bytes(), None);
        crate::language::return_pooled_parser(extension, parser);
        tree.ok_or_else(|| anyhow::anyhow!("Failed to parse file"))?
    };

    let root_node = tree.root_node();

    if debug_mode {
        eprintln!("[DEBUG] File parsed successfully");
        eprintln!("[DEBUG] Root node type: {}", root_node.kind());
        eprintln!("[DEBUG] Searching for all matches of '{symbol}' in AST");
    }

    // Collect all matching nodes
    let mut matched_nodes = Vec::new();
    let is_typescript = matches!(extension, "ts" | "tsx");
    let selector = match extension {
        "c" | "h" | "cpp" | "cc" | "cxx" | "hpp" | "hxx" | "hh" => Selector::CFamily(&symbol_parts),
        "go" => Selector::Go,
        "hs" | "lhs" => Selector::Haskell,
        "ts" | "tsx" => Selector::TypeScript(symbol),
        "js" | "jsx" | "cjs" | "mjs" => Selector::JavaScript,
        "rb" => Selector::Ruby,
        "rs" => Selector::Rust,
        "swift" => Selector::Swift,
        _ => Selector::Other,
    };
    let script = matches!(selector, Selector::JavaScript | Selector::TypeScript(_));
    find_all_symbol_nodes(
        root_node,
        &symbol_parts,
        selector,
        language_impl.as_ref(),
        content.as_bytes(),
        debug_mode,
        &mut matched_nodes,
    );
    // Preserve read-only fallback (e.g. export as namespace) for bare
    // queries, but never let a use displace a real definition.
    let is_definition = |node| declares(node, selector, content.as_bytes(), leaf_symbol);
    if symbol_parts.len() > 1 || matched_nodes.iter().copied().any(is_definition) {
        matched_nodes.retain(|&node| is_definition(node));
    }

    if debug_mode {
        eprintln!(
            "[DEBUG] Found {} AST matches for '{symbol}'",
            matched_nodes.len()
        );
    }

    // For nested symbols (e.g., "Type.Method"), if AST search failed,
    // try receiver-based method resolution. This handles languages like Go
    // where methods are declared at the module level with a receiver parameter
    // (e.g., `func (r *Type) Method()`) instead of being nested inside the type.
    if matched_nodes.is_empty() && symbol_parts.len() == 2 && !symbol_parts.contains(&"") {
        let parent_name = symbol_parts[0];
        let method_name = symbol_parts[1];

        if debug_mode {
            eprintln!(
                "[DEBUG] Trying receiver-based method resolution for '{parent_name}.{method_name}'"
            );
        }

        let mut cursor = root_node.walk();
        for child in root_node.children(&mut cursor) {
            if language_impl.is_acceptable_parent(&child) {
                if let Some(receiver_type) =
                    language_impl.get_receiver_type(&child, content.as_bytes())
                {
                    if receiver_type == parent_name {
                        if child
                            .child_by_field_name("name")
                            .and_then(|name| name.utf8_text(content.as_bytes()).ok())
                            == Some(method_name)
                        {
                            matched_nodes.push(child);
                        }
                    }
                }
            }
        }

        if debug_mode {
            eprintln!(
                "[DEBUG] Receiver-based resolution found {} matches",
                matched_nodes.len()
            );
        }
    }

    if leaf_symbol == "_" {
        matched_nodes.retain(|&node| !read_only_constant(node, selector));
    }

    if matches!(selector, Selector::Haskell)
        && matched_nodes
            .iter()
            .any(|node| !matches!(node.kind(), "signature" | "default_signature"))
    {
        matched_nodes.retain(|node| !matches!(node.kind(), "signature" | "default_signature"));
    }

    // Single-symbol consumers use the first result. Keep overloads and
    // prototypes available, but put implementations ahead of declarations.
    if matches!(extension, "cpp" | "cc" | "cxx" | "hpp" | "hxx" | "hh") {
        matched_nodes.sort_by_key(|node| node.kind() != "function_definition");
    }

    // Recursive traversal may reach local bindings in another method of
    // the selected owner. Check the same name we print for replay.
    let mut named: Vec<_> = matched_nodes
        .into_iter()
        .map(|found_node| {
            let signature = is_typescript && typescript::is_signature(found_node.kind());
            // Build qualified name for disambiguation
            let qualified_name = if signature {
                typescript::signature_name(found_node, content.as_bytes())
                    .unwrap_or_else(|| leaf_symbol.to_owned())
            } else if let Some(name) = script
                .then(|| script::qualified_name(found_node, content.as_bytes()))
                .flatten()
            {
                name
            } else {
                get_qualified_name(
                    found_node,
                    leaf_symbol,
                    selector,
                    language_impl.as_ref(),
                    content.as_bytes(),
                )
            };

            (found_node, qualified_name, signature)
        })
        .collect();
    if symbol_parts.len() > 1 {
        // Prefer an exact selector printed by dry-run, keeping every overload.
        if named.iter().any(|(_, name, _)| name == symbol) {
            named.retain(|(_, name, _)| name == symbol);
        } else {
            named.retain(|(node, name, _)| {
                matches_path(name, symbol)
                    // The user can omit inline namespaces although the
                    // returned qualified name includes their full spelling.
                    || matches!(selector, Selector::CFamily(_))
                        && function_declarator_path(*node, content.as_bytes()).is_some_and(|path| {
                            matches_declaration_path(*node, content.as_bytes(), &path, &symbol_parts)
                        })
                    || matches!(selector, Selector::Rust)
                        && rust_method_shorthand(*node, name, content.as_bytes())
                            .is_some_and(|short| matches_path(&short, symbol))
            });
        }
    }
    if named.is_empty() {
        return text_search_fallback(path, symbol, content, context_lines, debug_mode);
    }
    let filename = path
        .file_name()
        .map(|f| f.to_string_lossy().to_string())
        .unwrap_or_default();

    // Go documentation often starts with the value's name. Keep the actual
    // binding for position lookups, including later names in a shared spec.
    if matches!(selector, Selector::Go) {
        if let Some((node, _, _)) = named.first() {
            if go::is_value_spec(*node) {
                *first_position = go::package_name(*node, content.as_bytes(), leaf_symbol)
                    .map(|id| id.start_position());
            }
        }
    }
    let results = named
        .into_iter()
        .filter_map(|(found_node, qualified_name, signature)| {
            // Go names belong to spec nodes. For a standalone declaration
            // include its keyword. Parenthesized groups end after the spec,
            // and expanding those would bring in unrelated siblings.
            let standalone = found_node.parent().filter(|parent| {
                extension == "go"
                    && matches!(
                        (parent.kind(), found_node.kind()),
                        ("type_declaration", "type_spec" | "type_alias")
                            | ("const_declaration", "const_spec")
                            | ("var_declaration", "var_spec")
                    )
                    && !parent.has_error()
                    && parent.end_byte() == found_node.end_byte()
            });
            let (first, last) = if matches!(selector, Selector::Go) && go::is_value_spec(found_node)
            {
                go::value_bounds(standalone.unwrap_or(found_node), content)
            } else if let Some(declaration) = standalone {
                (declaration, found_node)
            } else if script
                && found_node.kind() == "variable_declarator"
                && script::callable_binding(found_node).is_some()
            {
                let decl = script::binding_span(found_node);
                (decl, decl)
            } else if signature {
                typescript::signature_bounds(found_node)
            } else {
                let start = crate::language::declaration::start(found_node);
                let first = if script {
                    script::with_export(start)
                } else {
                    start
                };
                (first, found_node)
            };
            let first = if script {
                script::split_export(first, content).unwrap_or(first)
            } else {
                first
            };
            let verified = is_definition(found_node)
                && !read_only_constant(found_node, selector)
                && standalone_binding(found_node)
                && !found_node.has_error()
                && !found_node.is_missing();
            let last = if matches!(selector, Selector::Ruby) && found_node.kind() == "assignment" {
                ruby_assignment_end(last)?
            } else if script {
                script::declaration_end(last)
            } else {
                last
            };
            let node_start_line = first.start_position().row + 1;
            let node_end_line = last.end_position().row + 1;
            let node_text = &content[first.start_byte()..last.end_byte()];
            let node_text_str = node_text.to_string();

            if debug_mode {
                eprintln!(
                    "[DEBUG] Match: {} ({}) at lines {}-{}",
                    qualified_name,
                    found_node.kind(),
                    node_start_line,
                    node_end_line
                );
            }

            let tokenized_content =
                crate::ranking::preprocess_text_with_filename(&node_text_str, &filename);

            Some(SearchResult {
                file: path.to_string_lossy().to_string(),
                lines: (node_start_line, node_end_line),
                node_type: found_node.kind().to_string(),
                code: node_text_str,
                symbol_signature: verified.then_some(qualified_name),
                matched_by_filename: None,
                rank: None,
                score: None,
                tfidf_score: None,
                bm25_score: None,
                tfidf_rank: None,
                bm25_rank: None,
                new_score: None,
                hybrid2_rank: None,
                combined_score_rank: None,
                file_unique_terms: None,
                file_total_matches: None,
                file_match_rank: None,
                block_unique_terms: None,
                block_total_matches: None,
                parent_file_id: None,
                block_id: None,
                matched_keywords: None,
                matched_lines: None,
                tokenized_content: Some(tokenized_content),
                lsp_info: None,
                context_role: None,
                owner_resolution: None,
                deferred_reads: Default::default(),
                call_site: None,
                parent_context: None,
            })
        })
        .collect();

    Ok(results)
}

/// Find a symbol (function, struct, class, etc.) in a file by name.
///
/// Returns the FIRST matching symbol. For disambiguation when multiple symbols
/// share the same name, use `find_all_symbols_in_file` instead.
///
/// # Arguments
///
/// * `path` - The path to the file to search in
/// * `symbol` - The name of the symbol to find
/// * `content` - The content of the file
/// * `_allow_tests` - Whether to include test files and test code blocks
/// * `context_lines` - Number of context lines to include
///
/// # Returns
///
/// A SearchResult containing the extracted code block for the symbol, or an error
/// if the symbol couldn't be found.
pub fn find_symbol_in_file(
    path: &Path,
    symbol: &str,
    content: &str,
    _allow_tests: bool,
    context_lines: usize,
) -> Result<SearchResult> {
    first_symbol(path, symbol, content, context_lines, &mut None)
}

fn first_symbol(
    path: &Path,
    symbol: &str,
    content: &str,
    context_lines: usize,
    position: &mut Option<tree_sitter::Point>,
) -> Result<SearchResult> {
    resolve_symbols(path, symbol, content, context_lines, position)?
        .into_iter()
        .next()
        .ok_or_else(|| anyhow::anyhow!("Symbol '{}' not found in file {:?}", symbol, path))
}

/// Find a symbol and best-effort return its (line, column) position.
///
/// Position is 0-indexed and estimated from the returned block by locating the leaf
/// symbol text (for nested symbols, the part after the last dot).
pub fn find_symbol_in_file_with_position(
    path: &Path,
    symbol: &str,
    content: &str,
    _allow_tests: bool,
    context_lines: usize,
) -> Result<(SearchResult, Option<(u32, u32)>)> {
    let mut exact = None;
    let result = first_symbol(path, symbol, content, context_lines, &mut exact)?;
    if let Some(point) = exact {
        return Ok((result, Some((point.row as u32, point.column as u32))));
    }
    let needle = symbol.split('.').next_back().unwrap_or(symbol);
    let lines: Vec<&str> = content.lines().collect();
    let start = result.lines.0.saturating_sub(1);
    let end = result.lines.1.min(lines.len());
    let mut position = None;

    for (offset, line) in lines[start..end].iter().enumerate() {
        if let Some(col) = line.find(needle) {
            position = Some(((start + offset) as u32, col as u32));
            break;
        }
    }

    Ok((result, position))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;

    #[test]
    fn named_constants_resolve_declarations_not_comments_or_uses() {
        for (file, text, kind, expected) in [
            ("box.rs", "// Limit::MAX\nstruct Limit;\nimpl Limit {\nfn read() { const MAX: u8 = 0; }\nconst MAX: u8 =\n  23;\n}\nstruct Alt; impl Alt { const MAX: u8 = 12; }", "const_item", "const MAX: u8 =\n  23;"),
            ("box.rb", "# Limit::MAX\nmodule MathKit\nclass Limit\nMAX = 23\nend\nend\nclass Alt\nMAX = 12\nend", "assignment", "MAX = 23"),
        ] {
            let get = |name| find_all_symbols_in_file(Path::new(file), name, text, false, 0).unwrap();
            let hits = get("Limit.MAX");
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].node_type, kind);
            assert_eq!(hits[0].code, expected);
            assert!(hits[0].symbol_signature.is_none());
            assert_eq!(get("MAX").len(), 2);
            assert!(get("Unknown.MAX").is_empty());
        }
    }

    #[test]
    fn constant_reads_do_not_authorize_edits_or_leak_nested_owners() {
        for (file, symbol, source) in [
            ("lib.rs", "_", "const _: usize = 0;"),
            (
                "lib.rs",
                "Box.ONE",
                "impl Other for Box { const ONE: u8 = 1; }",
            ),
            (
                "lib.rb",
                "Box.INFO",
                "class Box\n INFO = <<~TEXT\n   hello\n TEXT\nend",
            ),
            (
                "lib.rb",
                "Box.INFO",
                "class Box\n class Inner\n INFO = 42\n end\nend",
            ),
            ("lib.rb", "Box.INFO", "class Box\n INFO = (SECOND = 4)\nend"),
        ] {
            let hits = find_all_symbols_in_file(Path::new(file), symbol, source, false, 0).unwrap();
            assert!(hits.iter().all(|r| r.symbol_signature.is_none()));
            if source.contains("<<") {
                assert_eq!(hits.len(), 1);
                assert_eq!(hits[0].code, "INFO = <<~TEXT\n   hello\n TEXT");
            } else if !source.contains("SECOND") {
                assert!(
                    hits.iter().all(|r| r.node_type == "text_search"),
                    "{source}"
                );
            }
        }
    }

    #[test]
    fn ruby_heredocs_never_borrow_a_sibling_body() {
        let source = "LEFT = <<~X; RIGHT = <<~Y\n abc\nX\n xyz\nY\n";
        for name in ["LEFT", "RIGHT"] {
            let hits =
                find_all_symbols_in_file(Path::new("lib.rb"), name, source, false, 0).unwrap();
            assert!(hits.is_empty());
        }
        let source = "BOTH = [<<~X, <<~Y] # label\n abc\nX\n xyz\nY\n";
        let hits = find_all_symbols_in_file(Path::new("lib.rb"), "BOTH", source, false, 0).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].code, source.trim_end());
        assert!(hits[0].symbol_signature.is_none());
    }

    #[test]
    fn comments_after_script_blocks_stay_outside_the_symbol_span() {
        let source = "function f(){} function g(){ /* inside */ } // outside\n";
        let hits = find_all_symbols_in_file(Path::new("code.js"), "g", source, false, 0).unwrap();
        assert_eq!(hits[0].code, "function g(){ /* inside */ }");
    }

    #[test]
    fn ruby_operator_methods_prefer_declarations_and_replay_their_owner() {
        let code = "\
# [] is also used in the documentation
values = []
class Buffer
  def [](index)
    fetch(index)
  end
  def []=(index, value); store(index, value); end
end
class Map
  def self.[](key); new(key); end
end
";
        let get = |name: &str| {
            find_all_symbols_in_file(Path::new("map.rb"), name, code, false, 0).unwrap()
        };
        let hits = get("[]");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].node_type, "method");
        assert_eq!(hits[0].lines, (4, 6));
        assert_eq!(hits[0].symbol_signature.as_deref(), Some("Buffer.[]"));
        assert_eq!(hits[1].node_type, "singleton_method");
        assert_eq!(hits[1].symbol_signature.as_deref(), Some("Map.[]"));
        for hit in hits {
            let replay = get(hit.symbol_signature.as_deref().unwrap());
            assert_eq!(replay.len(), 1);
            assert_eq!(replay[0].code, hit.code);
        }
        assert_eq!(get("Buffer.[]=")[0].lines, (7, 7));
    }

    #[test]
    fn ruby_alias_matches_only_the_new_static_name() {
        let code = "\
# mentions duplicate before the declaration
class Record
  def merge(other); self; end
  alias duplicate merge
  alias :+ :merge
  alias << merge
  def receiver.attach; end
end
";
        let get =
            |name| find_all_symbols_in_file(Path::new("record.rb"), name, code, false, 0).unwrap();
        for (query, declaration) in [
            ("duplicate", "alias duplicate merge"),
            ("Record.+", "alias :+ :merge"),
            ("<<", "alias << merge"),
        ] {
            let hits = get(query);
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].node_type, "alias");
            assert_eq!(hits[0].code, declaration);
        }
        let original = get("merge");
        assert_eq!(original.len(), 1);
        assert_eq!(original[0].node_type, "method");
        assert_eq!(get("receiver")[0].node_type, "text_search");
    }

    #[test]
    fn owners_are_declarations_and_not_return_types() {
        for (path, source, name) in [
            (
                "box.rs",
                "impl Box { fn read() -> Other { todo!() } }",
                "Box.read",
            ),
            (
                "box.py",
                "class A:\n    class B:\n        def read(self): pass",
                "A.B.read",
            ),
            ("box.rb", "class A::B; def read; end; end", "A::B.read"),
            ("box.swift", "class Box { func read() {} }", "Box.read"),
            ("Box.java", "class Box { Box() {} }", "Box.Box"),
        ] {
            let results =
                find_all_symbols_in_file(Path::new(path), name, source, false, 0).unwrap();
            assert_eq!(results.len(), 1, "{path}");
            assert_eq!(results[0].symbol_signature.as_deref(), Some(name), "{path}");
        }
    }

    #[test]
    fn swift_operators_use_the_function_name_rather_than_an_expression() {
        let code = "let sum = 1 + 2\nfunc + (a: Box, b: Box) -> Box { return a }\n";
        let hits = find_all_symbols_in_file(Path::new("box.swift"), "+", code, false, 0).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].node_type, "function_declaration");
        assert_eq!(hits[0].lines, (2, 2));
    }

    #[test]
    fn go_type_keeps_its_keyword_without_expanding_grouped_siblings() {
        let code = "package app\ntype Handle struct {\n  Name string\n}\ntype (\n  Level int\n  Other bool\n)\n";
        let get =
            |name| find_all_symbols_in_file(Path::new("store.go"), name, code, false, 0).unwrap();
        let hits = get("Handle");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].lines, (2, 4));
        assert_eq!(hits[0].code, "type Handle struct {\n  Name string\n}");
        let hits = get("Level");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].lines, (6, 6));
        assert_eq!(hits[0].code.trim(), "Level int");
    }

    #[test]
    fn text_fallback_reports_the_inclusive_source_range() {
        let source = "first\r\nsecond\r\nthird\r\nlast\r\n";
        for (name, context, bounds, expected) in [
            ("first", 2, (1, 3), "first\nsecond\nthird"),
            ("second", 0, (2, 2), "second"),
            ("last", 1, (3, 4), "third\nlast"),
            ("third", usize::MAX, (1, 4), "first\nsecond\nthird\nlast"),
        ] {
            let hits =
                text_search_fallback(Path::new("lib.rs"), name, source, context, false).unwrap();
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].lines, bounds);
            assert_eq!(hits[0].code, expected);
        }
    }

    #[test]
    fn empty_files_have_no_symbol_range() {
        for path in ["empty.py", "empty.xyz"] {
            let hits =
                find_all_symbols_in_file(Path::new(path), "name", "", false, usize::MAX).unwrap();
            assert!(hits.is_empty());
        }
    }

    #[test]
    fn swift_and_csharp_symbols_extract_the_callable_body() {
        for (path, source, kind) in [
            (
                "Demo.swift",
                "func add(x: Int) -> Int {\n    return x + 1\n}",
                "function_declaration",
            ),
            (
                "Demo.cs",
                "class Demo {\n    int add(int x) {\n        return x + 1;\n    }\n}",
                "method_declaration",
            ),
        ] {
            let result = find_symbol_in_file(Path::new(path), "add", source, false, 0).unwrap();
            assert_eq!(result.node_type, kind);
            assert!(result.code.contains("return x + 1"));
        }
    }

    #[test]
    fn test_find_symbol_unsupported_language_returns_full_file() {
        // Create a temporary terraform file for testing
        let temp_dir = std::env::temp_dir();
        let test_file = temp_dir.join("test_symbol_terraform.tf");

        let content = r#"resource "test" "example" {
  name = "test"

  variable "nodes" {
    type = map(number)
  }
}"#;

        let mut file = fs::File::create(&test_file).unwrap();
        write!(file, "{content}").unwrap();

        // Try to find a symbol in a .tf file (unsupported language)
        let result = find_symbol_in_file(&test_file, "nodes", content, true, 0);

        // Should return Ok with the full file content
        assert!(result.is_ok());
        let search_result = result.unwrap();
        assert_eq!(search_result.node_type, "file");
        assert_eq!(search_result.code, content);
        assert_eq!(search_result.lines, (1, 7)); // 7 lines in the content

        // Clean up
        let _ = fs::remove_file(&test_file);
    }

    #[test]
    fn test_find_symbol_in_bash_file() {
        // Bash function_definition exposes its name as a `word` node in the
        // "name" field (not as an `identifier`), which previously caused the
        // AST symbol lookup to miss and fall back to a one-line text search.
        let temp_dir = std::env::temp_dir();
        let test_file = temp_dir.join("test_symbol_bash.sh");

        let content = r#"#!/usr/bin/env bash

install_ufw_docker_rules() {
  local shim_dir status
  shim_dir=$(mktemp -d)
  rm -rf "$shim_dir"
}

cleanup() {
  echo "done"
}
"#;

        let mut file = fs::File::create(&test_file).unwrap();
        write!(file, "{content}").unwrap();

        // The #symbol lookup must return the full function_definition block,
        // not just the signature line via the text-search fallback.
        let result = find_symbol_in_file(&test_file, "install_ufw_docker_rules", content, true, 0);
        assert!(
            result.is_ok(),
            "Should find bash function via AST: {:?}",
            result.err()
        );
        let search_result = result.unwrap();
        assert_eq!(search_result.node_type, "function_definition");
        assert_eq!(search_result.lines, (3, 7));
        assert!(search_result.code.contains("install_ufw_docker_rules() {"));
        assert!(
            search_result.code.contains("shim_dir=$(mktemp -d)"),
            "should include the full function body, got: {}",
            search_result.code
        );
        assert_eq!(
            search_result.symbol_signature.as_deref(),
            Some("install_ufw_docker_rules")
        );

        // Second function resolves independently
        let result = find_symbol_in_file(&test_file, "cleanup", content, true, 0).unwrap();
        assert_eq!(result.node_type, "function_definition");
        assert!(result.code.contains("echo \"done\""));

        // Clean up
        let _ = fs::remove_file(&test_file);
    }

    #[test]
    fn test_find_symbol_in_rust_file() {
        // Create a temporary rust file for testing
        let temp_dir = std::env::temp_dir();
        let test_file = temp_dir.join("test_symbol_rust.rs");

        let content = r#"fn hello_world() {
    println!("Hello, world!");
}

fn test_function() {
    let x = 42;
}"#;

        let mut file = fs::File::create(&test_file).unwrap();
        write!(file, "{content}").unwrap();

        // Try to find a symbol in a .rs file (supported language)
        let result = find_symbol_in_file(&test_file, "test_function", content, true, 0);

        // Should return Ok with just the test_function
        assert!(result.is_ok());
        let search_result = result.unwrap();
        assert_eq!(search_result.node_type, "function_item");
        assert!(search_result.code.contains("fn test_function()"));
        assert!(search_result.code.contains("let x = 42"));

        // Clean up
        let _ = fs::remove_file(&test_file);
    }

    #[test]
    fn test_typescript_class_method_extraction() {
        let temp_dir = std::env::temp_dir();
        let test_file = temp_dir.join("test_typescript_class.ts");

        let content = r#"export class FailureConditionEvaluator {
  private sandbox: Sandbox;

  /**
   * Secure expression evaluation using SandboxJS
   */
  private evaluateExpression(condition: string, context: any): boolean {
    return true;
  }

  public anotherMethod(): void {
    console.log("test");
  }
}"#;

        let mut file = fs::File::create(&test_file).unwrap();
        write!(file, "{content}").unwrap();

        // Test simple method extraction
        let result = find_symbol_in_file(&test_file, "evaluateExpression", content, true, 0);
        assert!(result.is_ok(), "Should find evaluateExpression method");
        let search_result = result.unwrap();
        assert_eq!(search_result.node_type, "method_definition");
        assert!(search_result.code.contains("evaluateExpression"));

        // Test nested class.method extraction
        let result = find_symbol_in_file(
            &test_file,
            "FailureConditionEvaluator.evaluateExpression",
            content,
            true,
            0,
        );
        assert!(
            result.is_ok(),
            "Should find nested FailureConditionEvaluator.evaluateExpression"
        );
        let search_result = result.unwrap();
        assert_eq!(search_result.node_type, "method_definition");
        assert!(search_result.code.contains("evaluateExpression"));
        assert!(search_result.code.contains("private"));

        // Test other method in the class
        let result = find_symbol_in_file(
            &test_file,
            "FailureConditionEvaluator.anotherMethod",
            content,
            true,
            0,
        );
        assert!(
            result.is_ok(),
            "Should find nested FailureConditionEvaluator.anotherMethod"
        );
        let search_result = result.unwrap();
        assert_eq!(search_result.node_type, "method_definition");
        assert!(search_result.code.contains("anotherMethod"));
        assert!(search_result.code.contains("console.log"));

        // Clean up
        let _ = fs::remove_file(&test_file);
    }

    #[test]
    fn test_typescript_private_public_methods() {
        let temp_dir = std::env::temp_dir();
        let test_file = temp_dir.join("test_typescript_visibility.ts");

        let content = r#"class TestClass {
  private privateMethod(): string {
    return "private";
  }

  public publicMethod(): string {
    return "public";
  }

  protected protectedMethod(): string {
    return "protected";
  }

  regularMethod(): string {
    return "regular";
  }
}"#;

        let mut file = fs::File::create(&test_file).unwrap();
        write!(file, "{content}").unwrap();

        // Test different visibility modifiers
        let methods = [
            "privateMethod",
            "publicMethod",
            "protectedMethod",
            "regularMethod",
        ];

        for method in &methods {
            let result =
                find_symbol_in_file(&test_file, &format!("TestClass.{method}"), content, true, 0);
            assert!(result.is_ok(), "Should find TestClass.{method} method");
            let search_result = result.unwrap();
            assert_eq!(search_result.node_type, "method_definition");
            assert!(search_result.code.contains(method));
        }

        // Clean up
        let _ = fs::remove_file(&test_file);
    }

    #[test]
    fn test_ruby_class_and_nested_method_extraction() {
        let temp_dir = std::env::temp_dir();
        let test_file = temp_dir.join("test_ruby_nested_symbols.rb");

        let content = r#"module RuboCop
  module Cop
    class Base
      def self.documentation_url(config = nil)
        Documentation.url_for(self, config)
      end

      def add_offense(node_or_range, message: nil, severity: nil, &block)
        current_offenses << node_or_range
      end
    end
  end
end
"#;

        let mut file = fs::File::create(&test_file).unwrap();
        write!(file, "{content}").unwrap();

        let class_result = find_symbol_in_file(&test_file, "Base", content, true, 0)
            .expect("Ruby class lookup should use AST instead of text fallback");
        assert_eq!(class_result.node_type, "class");
        assert!(class_result.code.contains("class Base"));

        let method_result = find_symbol_in_file(&test_file, "Base.add_offense", content, true, 0)
            .expect("Ruby nested method lookup should resolve inside class");
        assert_eq!(method_result.node_type, "method");
        assert!(method_result.code.contains("def add_offense"));
        assert!(method_result.code.contains("current_offenses"));

        let singleton_result =
            find_symbol_in_file(&test_file, "Base.documentation_url", content, true, 0)
                .expect("Ruby singleton method lookup should resolve inside class");
        assert_eq!(singleton_result.node_type, "singleton_method");
        assert!(singleton_result.code.contains("def self.documentation_url"));

        let _ = fs::remove_file(&test_file);
    }

    #[test]
    fn test_cpp_header_symbol_extraction() {
        // Regression: `.h` headers holding C++ (namespaces, classes, templates,
        // attributes) used to be routed to the C grammar, which failed to parse them
        // (ERROR root) and fell back to a single-line text_search. They must now
        // resolve to their full C++ AST nodes.
        let temp_dir = std::env::temp_dir();
        let test_file = temp_dir.join("test_cpp_header_extraction.h");

        let content = r#"#pragma once

namespace myapp::security {

class [[nodiscard]] result {
public:
    result() = default;
    bool ok() const {
        return code_ == 0;
    }
private:
    int code_ = 0;
};

struct credentials {
    std::string user;
    std::string password;
};

int compute_hash(const std::string& input, int seed) {
    int h = seed;
    return h;
}

template <typename T>
class holder {
public:
    explicit holder(T value) : value_(value) {}
private:
    T value_;
};

} // namespace myapp::security
"#;

        let mut file = fs::File::create(&test_file).unwrap();
        write!(file, "{content}").unwrap();

        // Class with a [[nodiscard]] attribute -> full class_specifier, not text_search.
        let class_result = find_symbol_in_file(&test_file, "result", content, true, 0)
            .expect("C++ class in .h header should resolve via AST");
        assert_eq!(
            class_result.node_type, "class_specifier",
            "expected full class node, got {:?} ({:?})",
            class_result.node_type, class_result.lines
        );
        assert!(class_result.code.contains("bool ok() const"));
        assert!(class_result.code.contains("int code_ = 0;"));

        // Struct -> struct_specifier.
        let struct_result = find_symbol_in_file(&test_file, "credentials", content, true, 0)
            .expect("C++ struct in .h header should resolve via AST");
        assert_eq!(struct_result.node_type, "struct_specifier");
        assert!(struct_result.code.contains("std::string password"));

        // Free function -> function_definition.
        let func_result = find_symbol_in_file(&test_file, "compute_hash", content, true, 0)
            .expect("C++ free function in .h header should resolve via AST");
        assert_eq!(func_result.node_type, "function_definition");
        assert!(func_result.code.contains("int h = seed;"));

        // Templated class -> class_specifier (name lives under template_declaration).
        let template_result = find_symbol_in_file(&test_file, "holder", content, true, 0)
            .expect("C++ template class in .h header should resolve via AST");
        assert_eq!(template_result.node_type, "class_specifier");
        assert!(template_result.code.contains("explicit holder(T value)"));

        let _ = fs::remove_file(&test_file);
    }

    #[test]
    fn test_find_all_symbols_with_duplicate_names() {
        let temp_dir = std::env::temp_dir();
        let test_file = temp_dir.join("test_duplicate_symbols.js");

        let content = r#"// Top-level function named "process"
function process(data) {
  return data.map(x => x * 2);
}

// Class with a method also named "process"
class DataProcessor {
  constructor(name) {
    this.name = name;
  }

  process(data) {
    return data.filter(x => x > 0);
  }

  validate(data) {
    return data.every(x => typeof x === 'number');
  }
}

// Another class with "process" method
class StreamProcessor {
  process(stream) {
    return stream.pipe(this.transform);
  }
}

// Top-level function named "validate"
function validate(input) {
  return input !== null && input !== undefined;
}"#;

        let mut file = fs::File::create(&test_file).unwrap();
        write!(file, "{content}").unwrap();

        // Test: find_all_symbols_in_file should return ALL 3 "process" symbols
        let results = find_all_symbols_in_file(&test_file, "process", content, true, 0).unwrap();
        assert_eq!(
            results.len(),
            3,
            "Should find 3 symbols named 'process': got {} ({:?})",
            results.len(),
            results
                .iter()
                .map(|r| &r.symbol_signature)
                .collect::<Vec<_>>()
        );

        // Check that we have the right types
        let node_types: Vec<&str> = results.iter().map(|r| r.node_type.as_str()).collect();
        assert!(
            node_types.contains(&"function_declaration"),
            "Should include top-level function_declaration"
        );
        assert!(
            node_types
                .iter()
                .filter(|t| **t == "method_definition")
                .count()
                == 2,
            "Should include 2 method_definitions"
        );

        // Check qualified names for disambiguation
        let qualified_names: Vec<&str> = results
            .iter()
            .filter_map(|r| r.symbol_signature.as_deref())
            .collect();
        assert!(
            qualified_names.contains(&"process"),
            "Should have top-level 'process': {:?}",
            qualified_names
        );
        assert!(
            qualified_names.contains(&"DataProcessor.process"),
            "Should have 'DataProcessor.process': {:?}",
            qualified_names
        );
        assert!(
            qualified_names.contains(&"StreamProcessor.process"),
            "Should have 'StreamProcessor.process': {:?}",
            qualified_names
        );

        // Test: find_all_symbols_in_file with "validate" should return 2 results
        let results = find_all_symbols_in_file(&test_file, "validate", content, true, 0).unwrap();
        assert_eq!(
            results.len(),
            2,
            "Should find 2 symbols named 'validate': got {} ({:?})",
            results.len(),
            results
                .iter()
                .map(|r| &r.symbol_signature)
                .collect::<Vec<_>>()
        );

        // Test: find_symbol_in_file returns only the FIRST match (backward compat)
        let result = find_symbol_in_file(&test_file, "process", content, true, 0).unwrap();
        assert_eq!(result.node_type, "function_declaration");
        assert!(result.code.contains("data.map"));

        // Test: dotted name returns exactly 1 result (scoped)
        let results =
            find_all_symbols_in_file(&test_file, "DataProcessor.process", content, true, 0)
                .unwrap();
        assert_eq!(
            results.len(),
            1,
            "Dotted name should return exactly 1 result"
        );
        assert!(results[0].code.contains("data.filter"));

        // Clean up
        let _ = fs::remove_file(&test_file);
    }
}
