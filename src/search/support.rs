//! One-hop context for a selected implementation. Only resolve declarations
//! visible in the same file. Never infer the target of an arbitrary object
//! access or follow imports beyond the caller's search scope.
use super::definitions::function_name;
use super::search_output::{binding, identifiers, is_function, mutation_target, statement};
use probe_code::language::{factory::get_language_impl, get_or_parse_tree_pooled, is_test_file};
use probe_code::models::{CallSite, ContextRole, SearchResult};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use tree_sitter::Node;

// Look up exact identifier leaves without traversing every node. Comments,
// string contents and longer names are not identifier occurrences.
pub(super) fn occurrences<'a>(
    body: Node<'a>,
    src: &'a str,
    name: &'a str,
) -> impl Iterator<Item = Node<'a>> {
    text(body, src)
        .match_indices(name)
        .take(24)
        .filter_map(move |(i, _)| {
            let start = body.start_byte() + i;
            let id = body.named_descendant_for_byte_range(start, start + name.len())?;
            (id.byte_range() == (start..start + name.len()) && id.kind().ends_with("identifier"))
                .then_some(id)
        })
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Kind {
    Constant,
    Delegate,
    Type,
}

pub(super) fn static_method(node: Node) -> bool {
    let mut cursor = node.walk();
    let found = node.children(&mut cursor).any(|n| n.kind() == "static");
    found
}

// Python unpacking binds each leaf. In `obj.attr, slots[index] = pair`
// neither the containers nor the index are rebound.
pub(super) fn assignment_targets(lhs: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    let mut first = Some(lhs);
    let mut pending = Vec::new();
    std::iter::from_fn(move || loop {
        let n = first.take().or_else(|| pending.pop())?;
        match n.kind() {
            "pattern_list" | "tuple_pattern" | "list_pattern" | "list_splat_pattern" => {
                pending.extend(n.named_children(&mut n.walk()));
            }
            _ => return Some(n),
        }
    })
}

// A class can install an instance field or overwrite a method in its body.
// A unique method declaration alone cannot establish dispatch in that case.
// Scan once per class, excluding nested classes with their own receivers.
pub(super) fn member_writes<'a>(scope: Node, src: &'a str) -> HashSet<&'a str> {
    let mut writes = HashSet::new();
    let python = scope
        .parent()
        .is_some_and(|p| p.kind() == "class_definition");
    if !python && scope.kind() != "class_body" {
        return writes;
    }
    let mut cursor = scope.walk();
    let mut pending: Vec<_> = scope.named_children(&mut cursor).collect();
    while let Some(node) = pending.pop() {
        let mut record = |key: Node| {
            let key = if key.kind() == "computed_property_name" {
                key.named_child(0).unwrap_or(key)
            } else {
                key
            };
            writes.insert(text(key, src).trim_matches(['\'', '"']));
        };
        match node.kind() {
            "class" | "class_declaration" | "class_definition" | "class_body" => continue,
            "field_definition" | "public_field_definition" => {
                if let Some(key) = node
                    .child_by_field_name("property")
                    .or_else(|| node.child_by_field_name("name"))
                {
                    record(key);
                }
            }
            "assignment"
            | "assignment_expression"
            | "augmented_assignment"
            | "augmented_assignment_expression" => {
                let at_class = python && node.parent().and_then(|s| s.parent()) == Some(scope);
                for lhs in node
                    .child_by_field_name("left")
                    .into_iter()
                    .flat_map(assignment_targets)
                {
                    match lhs.kind() {
                        "identifier" if at_class => record(lhs),
                        "attribute" | "member_expression" | "subscript_expression"
                            if lhs.child_by_field_name("object").is_some_and(|o| {
                                if python {
                                    matches!(text(o, src), "self" | "cls")
                                } else {
                                    text(o, src) == "this"
                                }
                            }) =>
                        {
                            if let Some(key) = lhs
                                .child_by_field_name("attribute")
                                .or_else(|| lhs.child_by_field_name("property"))
                                .or_else(|| lhs.child_by_field_name("index"))
                            {
                                record(key);
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        pending.extend(node.named_children(&mut cursor));
    }
    writes
}

pub(super) fn range(node: Node<'_>) -> (usize, usize) {
    let end = node.end_position();
    (
        node.start_position().row + 1,
        end.row + usize::from(end.column != 0),
    )
}

pub(super) fn text<'a>(node: Node<'_>, src: &'a str) -> &'a str {
    &src[node.byte_range()]
}

pub(super) fn unwrap_declaration(n: Node<'_>) -> Node<'_> {
    match n.kind() {
        "decorated_definition" => n.child_by_field_name("definition"),
        "export_statement" => n.child_by_field_name("declaration"),
        "expression_statement"
        | "lexical_declaration"
        | "variable_declaration"
        | "type_declaration"
        | "const_declaration"
            if n.named_child_count() == 1 =>
        {
            n.named_child(0)
        }
        "field_declaration" => {
            let mut cursor = n.walk();
            let mut vars = n
                .named_children(&mut cursor)
                .filter(|c| c.kind() == "variable_declarator");
            let first = vars.next();
            first.filter(|_| vars.next().is_none())
        }
        _ => None,
    }
    .map(unwrap_declaration)
    .unwrap_or(n)
}

// A precise span is required. Do not attach dependencies of a neighboring
// function when the file changed between retrieval and rendering.
pub(super) fn focus_node(mut node: Node<'_>, lines: (usize, usize)) -> Option<Node<'_>> {
    loop {
        let mut cursor = node.walk();
        let mut enclosing = node.named_children(&mut cursor).filter(|child| {
            let (lo, hi) = range(*child);
            lo <= lines.0 && lines.1 <= hi
        });
        let next = enclosing.next()?;
        if enclosing.next().is_some() {
            return None;
        }
        node = next;
        if range(node) == lines {
            let inner = unwrap_declaration(node);
            let inner = if inner.kind() == "variable_declarator" {
                inner.child_by_field_name("value")?
            } else {
                inner
            };
            if inner.child_by_field_name("body").is_some() && function_name(inner).is_some() {
                return Some(inner);
            }
        }
    }
}

// Keys distinguish an unqualified reference from a reference on self/this.
// A parameter or local binding shadows a file-level declaration, even if a
// reference with the same name also occurs in the enclosing function.
pub(super) type Key<'a> = (&'a str, bool);
pub(super) fn implicit_receiver(ext: &str) -> bool {
    matches!(
        ext,
        "java" | "cs" | "cpp" | "h" | "hpp" | "hxx" | "cc" | "cxx" | "kt" | "swift" | "rb"
    )
}

pub(super) fn references<'a>(
    focus: Node<'_>,
    src: &'a str,
    anchors: Option<&HashSet<usize>>,
) -> HashMap<Key<'a>, bool> {
    visit_references(focus, src, anchors, |_, _, _| {})
}

// Scan once per file for possible rebinding of a local candidate. Only
// a single import with no subsequent (or preceding) write can link files.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Binding {
    Import,
    Shadowed,
}

// Module bindings only cover direct declarations. A conditional import or
// assignment can replace a function or base before the call.
pub(super) fn conditional_name(root: Node, src: &str, names: &[&str]) -> bool {
    root.named_children(&mut root.walk()).any(|stmt| {
        matches!(
            stmt.kind(),
            "if_statement"
                | "delete_statement"
                | "for_statement"
                | "for_in_statement"
                | "while_statement"
                | "try_statement"
                | "with_statement"
                | "match_statement"
        ) && {
            // A call under a guard (for example a Python entry point)
            // does not invalidate the module binding. Inspect writes only.
            let mut pending = vec![stmt];
            while let Some(node) = pending.pop() {
                // A guarded Python import binds its local names only.
                // In "from tools import run as launch", neither the
                // module nor the original spelling can shadow a caller.
                if node.kind() == "import_from_statement"
                    || (root.kind() == "module" && node.kind() == "import_statement")
                {
                    if node.has_error()
                        || node
                            .named_children(&mut node.walk())
                            .any(|n| n.kind() == "wildcard_import")
                    {
                        return true;
                    }
                    let mut found = false;
                    for item in node.children_by_field_name("name", &mut node.walk()) {
                        found = true;
                        let local = match item.kind() {
                            "aliased_import" => match item.child_by_field_name("alias") {
                                Some(alias) => alias,
                                None => return true,
                            },
                            // import a.b binds a, import a.b as c binds c.
                            "dotted_name" => item.named_child(0).unwrap_or(item),
                            _ => return true,
                        };
                        if names.contains(&text(local, src)) {
                            return true;
                        }
                    }
                    if !found {
                        return true;
                    }
                    continue;
                }
                let field = match node.kind() {
                    "function_definition"
                    | "class_definition"
                    | "class_declaration"
                    | "function_declaration"
                    | "variable_declarator"
                    | "named_expression" => "name",
                    "assignment"
                    | "assignment_expression"
                    | "augmented_assignment"
                    | "augmented_assignment_expression"
                    | "for_statement"
                    | "for_in_statement" => "left",
                    "delete_statement" | "import_statement" | "as_pattern" | "case_pattern"
                    | "update_expression" => "",
                    _ => {
                        pending.extend(node.named_children(&mut node.walk()));
                        continue;
                    }
                };
                let target = if field.is_empty() {
                    Some(node)
                } else {
                    node.child_by_field_name(field)
                };
                if target.is_some_and(|t| {
                    text(t, src)
                        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '$')
                        .any(|word| names.contains(&word))
                }) {
                    return true;
                }
                if !matches!(
                    node.kind(),
                    "function_definition"
                        | "class_definition"
                        | "function_declaration"
                        | "class_declaration"
                ) {
                    pending.extend(node.named_children(&mut node.walk()));
                }
            }
            false
        }
    })
}

// Python also allows the name of an import or function to be bound by
// a class statement. A wildcard import cannot be verified statically.
pub(super) fn uncertain_callable(root: Node, src: &str, name: &str) -> bool {
    conditional_name(root, src, &[name])
        || root.kind() == "module"
            && root.named_children(&mut root.walk()).any(|stmt| {
                let item = unwrap_declaration(stmt);
                match item.kind() {
                    "class_definition" => item
                        .child_by_field_name("name")
                        .is_some_and(|id| text(id, src) == name),
                    "import_from_statement" => item
                        .named_children(&mut item.walk())
                        .any(|n| n.kind() == "wildcard_import"),
                    _ => false,
                }
            })
}

pub(super) fn module_bindings<'a>(root: Node, src: &'a str) -> HashMap<&'a str, Binding> {
    let mut names = HashMap::new();
    visit_module_bindings(root, src, |name, binding| {
        names
            .entry(name)
            .and_modify(|entry| *entry = Binding::Shadowed)
            .or_insert(binding);
    });
    names
}

// A declaration preview also needs to distinguish one ordinary assignment
// from several conflicting writes. Preserve each event before coalescing.
pub(super) fn visit_module_bindings<'a>(
    root: Node,
    src: &'a str,
    bind: impl FnMut(&'a str, Binding),
) {
    visit_module_bindings_after(root, src, 0, bind)
}

// A later unconditional declaration supersedes earlier module bindings.
pub(super) fn visit_module_bindings_after<'a>(
    root: Node,
    src: &'a str,
    offset: usize,
    mut bind: impl FnMut(&'a str, Binding),
) {
    if !matches!(root.kind(), "module" | "program") {
        return;
    }
    let mut cursor = root.walk();
    let mut pending: Vec<_> = root
        .named_children(&mut cursor)
        .filter(|n| n.start_byte() >= offset)
        .map(|n| (n, Binding::Shadowed))
        .collect();
    while let Some((statement, kind)) = pending.pop() {
        let node = unwrap_declaration(statement);
        let binding = match node.kind() {
            "assignment" | "assignment_expression" => {
                if let Some(lhs) = node.child_by_field_name("left") {
                    pending.extend(assignment_targets(lhs).map(|target| (target, kind)));
                }
                None
            }
            "import_statement" if node.child_by_field_name("source").is_some() => {
                // JS/TS imports bind the local alias, not the exported name.
                if !node.child(1).is_some_and(|n| n.kind() == "type") {
                    pending.extend(
                        node.named_children(&mut cursor)
                            .map(|n| (n, Binding::Import)),
                    );
                }
                None
            }
            "import_statement" | "import_from_statement" => {
                for item in node.children_by_field_name("name", &mut cursor) {
                    let local = item.child_by_field_name("alias").unwrap_or(item);
                    bind(
                        text(local, src).split('.').next().unwrap_or(""),
                        Binding::Import,
                    );
                }
                None
            }
            "import_clause"
            | "named_imports"
            | "namespace_import"
            | "lexical_declaration"
            | "variable_declaration"
            | "object_pattern"
            | "array_pattern"
            | "rest_pattern" => {
                pending.extend(node.named_children(&mut cursor).map(|n| (n, kind)));
                None
            }
            "import_specifier" if !node.child(0).is_some_and(|n| n.kind() == "type") => node
                .child_by_field_name("alias")
                .or_else(|| node.child_by_field_name("name")),
            "variable_declarator"
                if !node.child_by_field_name("value").is_some_and(|v| {
                    matches!(v.kind(), "arrow_function" | "function_expression")
                }) =>
            {
                node.child_by_field_name("name")
            }
            "pair_pattern" => node.child_by_field_name("value"),
            "assignment_pattern" | "object_assignment_pattern" => node.child_by_field_name("left"),
            "identifier" | "shorthand_property_identifier_pattern" => {
                bind(text(node, src), kind);
                None
            }
            _ => None,
        };
        if let Some(binding) = binding {
            pending.push((binding, kind));
        }
    }
}

// Record only strict invocation indices after sorting. Candidate ranking
// may still use callbacks, but a link must point to an actual call.
pub(super) fn call_sites(
    focus: Node<'_>,
    src: &str,
    start: usize,
    direct: &mut Vec<usize>,
    imported: &mut Vec<usize>,
    module: &HashMap<&str, Binding>,
) -> Vec<(String, bool, usize)> {
    let mut sites = vec![];
    let refs = visit_references(focus, src, None, |key, node, invoked| {
        sites.push((key, node.start_position().row + 1, invoked))
    });
    sites.sort_unstable();
    sites
        .into_iter()
        .filter(|(key, _, _)| refs.contains_key(key))
        .enumerate()
        .map(|(i, ((name, member), row, invoked))| {
            if invoked {
                match module.get(name) {
                    _ if member => direct.push(i),
                    None => direct.push(i),
                    Some(Binding::Import) => imported.push(i),
                    Some(Binding::Shadowed) => {}
                }
            }
            (name.to_owned(), member, row - start)
        })
        .collect()
}

pub(super) fn references_with_sites<'a>(
    focus: Node<'_>,
    src: &'a str,
    anchors: Option<&HashSet<usize>>,
    mut on_call: impl FnMut(Key<'a>, Node<'_>),
) -> (HashMap<Key<'a>, bool>, HashMap<Key<'a>, usize>) {
    let mut sites = HashMap::new();
    let refs = visit_references(focus, src, anchors, |key, node, invoked| {
        on_call(key, node);
        if invoked {
            // Traversal runs backwards, so the earliest visible call wins.
            sites.insert(key, node.start_position().row + 1);
        }
    });
    filter_enclosing_bindings(focus, src, refs, sites)
}

// Separate caller-local shadowing from module-level uncertainty. Callers
// that need both forms of evidence can share the same syntax traversal.
pub(super) fn filter_enclosing_bindings<'a>(
    focus: Node<'_>,
    src: &'a str,
    mut refs: HashMap<Key<'a>, bool>,
    mut sites: HashMap<Key<'a>, usize>,
) -> (HashMap<Key<'a>, bool>, HashMap<Key<'a>, usize>) {
    // A subsequent assignment can replace an otherwise unique declaration
    // or imported module. Only inspect enclosing scopes of selected callers.
    for scope in std::iter::successors(focus.parent(), |n| n.parent()) {
        if !matches!(
            scope.kind(),
            "module" | "program" | "block" | "statement_block"
        ) {
            continue;
        }
        // A Python star import can silently replace a module function,
        // including inside a conditional. Check the AST so multiplication,
        // variadic arguments and comments don't suppress unrelated edges.
        if scope.kind() == "module"
            && src.contains("import")
            && src.match_indices('*').any(|(i, _)| {
                scope
                    .named_descendant_for_byte_range(i, i + 1)
                    .is_some_and(|n| n.kind() == "wildcard_import")
            })
        {
            refs.retain(|(_, member), _| *member);
        }
        let mut cursor = scope.walk();
        for statement in scope.named_children(&mut cursor) {
            let assignment = unwrap_declaration(statement);
            if matches!(assignment.kind(), "assignment" | "assignment_expression") {
                for lhs in assignment
                    .child_by_field_name("left")
                    .into_iter()
                    .flat_map(assignment_targets)
                {
                    let name = text(lhs, src);
                    // A non-call may be a Python constant definition. Preserve
                    // those references for the normal declaration pass.
                    if lhs.kind() == "identifier"
                        && (name.chars().any(char::is_lowercase)
                            || sites.contains_key(&(name, false)))
                    {
                        refs.remove(&(name, false));
                    }
                }
            }
        }
    }
    sites.retain(|key, _| refs.get(key) == Some(&true));
    (refs, sites)
}

// A variable called self or cls isn't necessarily the current receiver.
// Go declares one explicitly, Python binds the first positional argument
// on methods, and static methods never bind one.
pub(super) fn receiver_binding<'t>(focus: Node<'t>, src: &str) -> Option<Node<'t>> {
    if let Some(params) = focus.child_by_field_name("receiver") {
        return params.named_child(0)?.child_by_field_name("name");
    }
    if focus.kind() != "function_definition" {
        return None;
    }
    let mut block = focus.parent()?;
    if block.kind() == "decorated_definition" {
        let mut cursor = block.walk();
        if block
            .named_children(&mut cursor)
            .any(|n| n.kind() == "decorator" && text(n, src).trim_end().ends_with("staticmethod"))
        {
            return None;
        }
        block = block.parent()?;
    }
    if block.parent()?.kind() != "class_definition" {
        return None;
    }
    let mut first = focus.child_by_field_name("parameters")?.named_child(0)?;
    if first.kind() == "typed_parameter" {
        first = first.named_child(0)?;
    }
    matches!(text(first, src), "self" | "cls").then_some(first)
}

pub(super) fn visit_references<'a>(
    focus: Node<'_>,
    src: &'a str,
    anchors: Option<&HashSet<usize>>,
    mut on_call: impl FnMut(Key<'a>, Node<'_>, bool),
) -> HashMap<Key<'a>, bool> {
    scoped_references(focus, src, anchors, &mut on_call, 0)
}

// Rust use items bind throughout their block, even above the declaration.
// Keep only the local spelling. A glob makes bare references uncertain.
fn rust_block_imports<'a>(
    block: Node,
    src: &'a str,
    imports: &mut Vec<(std::ops::Range<usize>, Option<&'a str>)>,
) {
    let mut pending = Vec::new();
    let mut cursor = block.walk();
    for item in block.named_children(&mut cursor) {
        if item.kind() == "use_declaration" {
            if let Some(arg) = item.child_by_field_name("argument") {
                pending.push((arg, None));
            }
        }
    }
    while let Some((part, prefix)) = pending.pop() {
        let local = match part.kind() {
            "scoped_use_list" => {
                if let Some(list) = part.child_by_field_name("list") {
                    pending.push((list, part.child_by_field_name("path")));
                }
                continue;
            }
            "use_list" => {
                pending.extend(part.named_children(&mut cursor).map(|n| (n, prefix)));
                continue;
            }
            "use_as_clause" => part.child_by_field_name("alias"),
            "self" if prefix.is_some() => prefix,
            "identifier" | "scoped_identifier" => Some(part),
            "use_wildcard" => None,
            _ => continue,
        };
        let name = local.map(|n| {
            text(n.child_by_field_name("name").unwrap_or(n), src).trim_start_matches("r#")
        });
        imports.push((block.byte_range(), name));
    }
}

fn scoped_references<'a>(
    focus: Node<'_>,
    src: &'a str,
    anchors: Option<&HashSet<usize>>,
    on_call: &mut dyn FnMut(Key<'a>, Node<'_>, bool),
    depth: usize,
) -> HashMap<Key<'a>, bool> {
    let mut refs = HashMap::new();
    let mut locals = HashSet::new();
    let enclosing = std::iter::successors(Some(focus), |n| n.parent())
        .find(|n| is_function(n.kind()))
        .unwrap_or(focus);
    let receiver_node = receiver_binding(enclosing, src);
    let receiver = receiver_node.map(|n| text(n, src));
    let rust = matches!(enclosing.kind(), "function_item" | "closure_expression");
    let scan_uses = rust && text(focus, src).contains("use");
    let mut imports = Vec::new();
    if rust {
        // A closure can use imports in an outer block.
        for block in
            std::iter::successors(focus.parent(), |n| n.parent()).filter(|n| n.kind() == "block")
        {
            rust_block_imports(block, src, &mut imports);
        }
    }
    let mut member_writes = HashSet::new();
    let mut rebound = false;
    // A nested function may capture a parameter in an outer scope.
    for outer in
        std::iter::successors(focus.parent(), |n| n.parent()).filter(|n| is_function(n.kind()))
    {
        if let Some(params) = outer
            .child_by_field_name("parameters")
            .or_else(|| outer.child_by_field_name("parameter"))
        {
            identifiers(params, src.as_bytes(), &mut locals);
        }
    }
    let mut stack = vec![(focus, true)];
    while let Some((node, direct)) = stack.pop() {
        if scan_uses {
            match node.kind() {
                "use_declaration" => continue,
                "block" => rust_block_imports(node, src, &mut imports),
                _ => {}
            }
        }
        let mut cursor = node.walk();
        // Only a nested declaration's name binds in this scope. Its
        // parameters, writes and calls belong to a different caller.
        if node != focus && is_function(node.kind()) {
            // Inline callbacks can implement the decision. Resolve their
            // free references in a separate scope, then apply the parent's
            // bindings too. A callback invocation is never a direct edge of
            // the outer function. Bound recursion for pathological inputs.
            if matches!(
                node.kind(),
                "arrow_function"
                    | "func_literal"
                    | "lambda"
                    | "closure_expression"
                    | "function_expression"
            ) {
                if depth < 4 {
                    for (key, called) in scoped_references(node, src, anchors, on_call, depth + 1) {
                        *refs.entry(key).or_insert(false) |= called;
                    }
                }
            } else {
                if let Some(id) = node.child_by_field_name("name") {
                    locals.insert(text(id, src));
                }
            }
            continue;
        }
        let direct = direct && !node.has_error();
        stack.extend(
            node.named_children(&mut cursor)
                .map(|child| (child, direct)),
        );
        if matches!(node.kind(), "import_from_statement" | "import_statement") {
            for item in node.children_by_field_name("name", &mut cursor) {
                let local = item.child_by_field_name("alias").unwrap_or(item);
                locals.insert(text(local, src).split('.').next().unwrap_or(""));
            }
        }
        // Bindings outside the displayed rows can still shadow a visible call.
        if node.kind() == "assignment" {
            for target in node
                .child_by_field_name("left")
                .into_iter()
                .flat_map(assignment_targets)
            {
                if target.kind() == "identifier" {
                    let name = text(target, src);
                    rebound |= receiver == Some(name);
                    locals.insert(name);
                } else if target.kind() == "attribute"
                    && target
                        .child_by_field_name("object")
                        .is_some_and(|obj| receiver == Some(text(obj, src)))
                {
                    if let Some(attr) = target.child_by_field_name("attribute") {
                        member_writes.insert(text(attr, src));
                    }
                }
            }
        }
        // Destructuring and C function pointers hide the bound identifier
        // below the immediate declaration node.
        let pattern = match node.kind() {
            "let_declaration" | "for_expression" | "let_condition" | "match_arm" | "parameter" => {
                node.child_by_field_name("pattern")
            }
            // A Go conversion or case-local variable can look like a
            // sibling package call, including when its binding is hidden.
            "type_spec" | "type_alias" => {
                if let Some(name) = node.child_by_field_name("name") {
                    locals.insert(text(name, src));
                }
                None
            }
            "type_switch_statement" => node.child_by_field_name("alias"),
            "receive_statement" => node.child_by_field_name("left"),
            "const_item" | "static_item" => node.child_by_field_name("name"),
            "parameter_declaration" | "init_declarator" => node.child_by_field_name("declarator"),
            "for_statement" | "for_in_clause" | "range_clause" | "for_in_statement" => {
                node.child_by_field_name("left")
            }
            "catch_clause" => node.child_by_field_name("parameter"),
            "as_pattern_target" => Some(node),
            _ => None,
        };
        if let Some(pattern) = pattern {
            if receiver.is_some_and(|name| text(pattern, src) == name) {
                rebound = true;
            }
            identifiers(pattern, src.as_bytes(), &mut locals);
        }
        if node.kind() == "shorthand_property_identifier_pattern" {
            locals.insert(text(node, src));
            continue;
        }
        // PHP uses a name node for an unqualified function call.
        let bare_call = node.kind() == "name"
            && node.parent().is_some_and(|p| {
                p.kind() == "function_call_expression"
                    && p.child_by_field_name("function") == Some(node)
            });
        if !bare_call
            && !matches!(
                node.kind(),
                "identifier"
                    | "type_identifier"
                    | "field_identifier"
                    | "property_identifier"
                    | "constant"
            )
        {
            continue;
        }
        let Some(parent) = node.parent() else {
            continue;
        };
        let name = text(node, src);
        let field = |key| parent.child_by_field_name(key) == Some(node);
        let binding = match parent.kind() {
            "parameters"
            | "lambda_parameters"
            | "formal_parameters"
            | "array_pattern"
            | "rest_pattern"
            | "list_splat_pattern"
            | "dictionary_splat_pattern" => true,
            "pair_pattern" => field("value"),
            "arrow_function" => field("parameter"),
            "assignment" | "assignment_pattern" | "assignment_expression" => field("left"),
            "expression_list" => parent.parent().is_some_and(|p| {
                p.kind() == "short_var_declaration" && p.child_by_field_name("left") == Some(parent)
            }),
            "parameter" => field("pattern") || field("name"),
            "let_declaration" | "required_parameter" | "optional_parameter" => field("pattern"),
            "typed_parameter" => parent.named_child(0) == Some(node),
            // Python match captures introduce function-local bindings. A
            // dotted value pattern (case ns.value) and the constructor in
            // a class pattern (case Widget(...)) are reads instead.
            "dotted_name" => {
                parent.named_child_count() == 1
                    && parent
                        .parent()
                        .is_some_and(|p| matches!(p.kind(), "case_pattern" | "keyword_pattern"))
            }
            "splat_pattern" => true,
            "as_pattern" => parent.parent().is_some_and(|p| p.kind() == "case_pattern"),
            // Go names sharing a type all bind, including the last
            // parameter in an otherwise unrelated group.
            "var_spec"
            | "const_spec"
            | "parameter_declaration"
            | "variadic_parameter_declaration" => parent
                .children_by_field_name("name", &mut cursor)
                .any(|id| id == node),
            "named_expression"
            | "variable_declarator"
            | "class_definition"
            | "class_declaration"
            | "default_parameter"
            | "typed_default_parameter"
            | "formal_parameter" => field("name"),
            _ => false,
        };
        if binding {
            if receiver == Some(name) && Some(node) != receiver_node {
                rebound = true;
            }
            locals.insert(name);
            continue;
        }
        // Hidden bindings still shadow visible references. Only shown anchors
        // should introduce dependencies of an outlined implementation.
        if anchors.is_some_and(|lines| !lines.contains(&node.start_position().row)) {
            continue;
        }
        // A qualified Ruby constant is resolved against its explicit
        // namespace (including the absolute ::NAME form), not the module
        // enclosing this method.
        if node.kind() == "constant"
            && parent.kind() == "scope_resolution"
            && field("name")
            && *node.language() == tree_sitter::Language::new(tree_sitter_ruby::LANGUAGE)
        {
            let path = text(parent, src);
            if path.strip_prefix("::") == Some(name) {
                refs.insert((path, false), false);
            }
            continue;
        }
        let qualifier = match parent.kind() {
            "attribute" if field("attribute") => Some("object"),
            "field_expression" if field("field") => Some("value"),
            "selector_expression" if field("field") => Some("operand"),
            "member_expression" if field("property") => Some("object"),
            "member_access_expression" if field("name") => Some("expression"),
            "scoped_identifier" | "scoped_type_identifier" if field("name") => Some("path"),
            "field_access" | "method_invocation" if field("name") || field("field") => {
                Some("object")
            }
            _ => None,
        }
        .and_then(|key| parent.child_by_field_name(key));
        if let Some(obj) = qualifier {
            let value = text(obj, src);
            let intrinsic = obj.kind() == "this"
                || (enclosing.kind() == "function_item" && matches!(value, "self" | "Self"));
            if !intrinsic && receiver != Some(value) {
                continue;
            }
            if parent
                .parent()
                .is_some_and(|p| p.child_by_field_name("left") == Some(parent))
            {
                member_writes.insert(name);
                continue;
            }
        } else if imports.iter().any(|(scope, local)| {
            scope.contains(&node.start_byte())
                && local.is_none_or(|id| id == name.trim_start_matches("r#"))
        }) || matches!(node.kind(), "property_identifier" | "field_identifier")
            || field("name") && parent.kind() != "method_invocation"
        {
            continue;
        }
        let target = if qualifier.is_some() { parent } else { node };
        // JS collection methods invoke a named first argument as a
        // callback. Keep unrelated values and arbitrary arguments uncalled.
        let callback = parent.kind() == "arguments"
            && parent.named_child(0) == Some(node)
            && parent
                .parent()
                .and_then(|call| call.child_by_field_name("function"))
                .filter(|f| f.kind() == "member_expression")
                .and_then(|f| f.child_by_field_name("property"))
                .is_some_and(|p| {
                    matches!(
                        text(p, src),
                        "map"
                            | "flatMap"
                            | "filter"
                            | "reduce"
                            | "forEach"
                            | "find"
                            | "some"
                            | "every"
                            | "sort"
                    )
                });
        let call = callback
            || target
                .parent()
                .is_some_and(|p| p.child_by_field_name("function") == Some(target))
            || (parent.kind() == "method_invocation" && field("name"));
        let key = (name, qualifier.is_some());
        if call {
            on_call(key, node, depth == 0 && direct && !callback);
        }
        let entry = refs.entry(key).or_insert(false);
        *entry |= call;
    }
    refs.retain(|(name, member), _| {
        if *member {
            !rebound && !member_writes.contains(name)
        } else {
            !locals.contains(name)
        }
    });
    refs
}

// Return the name and kind of a declaration, never a whole enclosing class
// just because one of its methods or fields was referenced.
pub(super) fn declaration<'a>(node: Node<'_>, src: &'a str) -> Option<(&'a str, Kind)> {
    let n = unwrap_declaration(node);
    if let Some(name) = function_name(n) {
        return Some((text(name, src), Kind::Delegate));
    }
    let kind = match n.kind() {
        "type_item"
        | "enum_item"
        | "struct_item"
        | "type_spec"
        | "type_alias_declaration"
        | "interface_declaration"
        | "enum_declaration"
        | "type_definition" => Kind::Type,
        "const_item" | "static_item" | "const_spec" | "preproc_def" => Kind::Constant,
        "assignment" => {
            let key = text(n.child_by_field_name("left")?, src);
            return (!key.chars().any(char::is_lowercase)).then_some((key, Kind::Constant));
        }
        "variable_declarator" | "public_field_definition" | "field_definition" => {
            let val = n.child_by_field_name("value")?;
            if matches!(val.kind(), "arrow_function" | "function_expression") {
                Kind::Delegate
            } else if n
                .parent()
                .is_some_and(|p| text(p, src).starts_with("const "))
                || !text(n.child_by_field_name("name")?, src)
                    .chars()
                    .any(char::is_lowercase)
            {
                Kind::Constant
            } else {
                return None;
            }
        }
        _ => return None,
    };
    let name = n
        .child_by_field_name("name")
        .or_else(|| n.child_by_field_name("declarator"))?;
    Some((text(name, src), kind))
}

// An incidental 500-line lookup table should not crowd out the implementation.
// Keep a source-addressable header for follow-up extraction instead of printing
// an arbitrary prefix of an initializer or half a control-flow branch.
pub(super) fn supporting_source(
    kind: Kind,
    node: Node<'_>,
    src: &str,
) -> Option<((usize, usize), String)> {
    let (lo, hi) = range(node);
    // Keep a compact data shape intact. A large schema typically documents
    // many unrelated fields, unlike the logic in a direct delegate.
    let limit = if kind == Kind::Type { 16 } else { 80 };
    if hi - lo < limit && node.byte_range().len() <= 4096 {
        // An inline comment can document a constant's meaning or units,
        // including on the closing line of a table or array.
        // Preserve the citable source line, without including a second
        // statement, a multiline comment or an arbitrarily long suffix.
        if kind == Kind::Constant {
            if let Some(comment) = node.next_named_sibling().filter(|n| {
                matches!(n.kind(), "comment" | "line_comment" | "block_comment")
                    && range(*n) == (hi, hi)
                    && n.end_byte() - node.end_byte() <= 160
                    && n.end_byte() - node.start_byte() <= 4096
                    && src[node.end_byte()..n.start_byte()].trim().is_empty()
            }) {
                return Some((
                    (lo, hi),
                    src[node.start_byte()..comment.end_byte()]
                        .trim_end()
                        .to_owned(),
                ));
            }
        }
        return Some(((lo, hi), text(node, src).trim_end().to_string()));
    }
    let inner = unwrap_declaration(node);
    let boundary = ["body", "value", "right", "type"]
        .into_iter()
        .find_map(|field| inner.child_by_field_name(field))?;
    let header = src[node.start_byte()..boundary.start_byte()].trim_end();
    if header.is_empty() || header.len() > 1024 {
        return None;
    }
    Some((
        (lo, lo + header.lines().count() - 1),
        format!("{header} ..."),
    ))
}

/// A named Go slice gives the second range variable a known element type.
/// Resolve only direct loops over the receiver and unqualified local types.
/// Ambiguous declarations or a shadowed range binding invalidate the edge.
fn go_slice_calls<'a>(
    focus: Node,
    root: Node,
    src: &'a str,
    rows: Option<&HashSet<usize>>,
) -> Option<(&'a str, HashSet<&'a str>)> {
    let receiver = focus.child_by_field_name("receiver")?.named_child(0)?;
    let owner = receiver.child_by_field_name("type")?;
    if owner.kind() != "type_identifier" {
        return None;
    }
    let instance = text(receiver.child_by_field_name("name")?, src);
    let mut ty = None;
    let mut cursor = root.walk();
    for decl in root
        .named_children(&mut cursor)
        .filter(|n| n.kind() == "type_declaration")
    {
        let mut specs = decl.walk();
        for spec in decl.named_children(&mut specs) {
            if !spec
                .child_by_field_name("name")
                .is_some_and(|n| text(n, src) == text(owner, src))
            {
                continue;
            }
            if ty.is_some() || spec.kind() != "type_spec" || spec.has_error() {
                return None;
            }
            let slice = spec
                .child_by_field_name("type")
                .filter(|n| n.kind() == "slice_type")?;
            let mut element = slice.child_by_field_name("element")?;
            if element.kind() == "pointer_type" {
                element = element.named_child(0)?;
            }
            if element.kind() != "type_identifier" {
                return None;
            }
            ty = Some(text(element, src));
        }
    }
    let ty = ty?;
    let mut calls = HashSet::new();
    let body = focus.child_by_field_name("body")?;
    let mut cursor = body.walk();
    'loops: for loop_node in body
        .named_children(&mut cursor)
        .filter(|n| n.kind() == "for_statement" && !n.has_error())
    {
        let Some(range) = loop_node
            .named_child(0)
            .filter(|n| n.kind() == "range_clause")
        else {
            continue;
        };
        if !range
            .child_by_field_name("right")
            .is_some_and(|n| n.kind() == "identifier" && text(n, src) == instance)
        {
            continue;
        }
        let Some(lhs) = range.child_by_field_name("left").filter(|n| {
            n.named_child_count() == 2 && n.next_sibling().is_some_and(|op| op.kind() == ":=")
        }) else {
            continue;
        };
        let value = lhs.named_child(1)?;
        let item = text(value, src);
        if value.kind() != "identifier" || item == "_" || item == instance {
            continue;
        }
        let mut local = Vec::new();
        let mut stack = vec![loop_node.child_by_field_name("body")?];
        while let Some(node) = stack.pop() {
            if node.kind() == "func_literal" {
                continue;
            }
            let mut c = node.walk();
            match node.kind() {
                "short_var_declaration"
                | "range_clause"
                | "receive_statement"
                | "type_switch_statement" => {
                    if node
                        .child_by_field_name("left")
                        .or_else(|| node.child_by_field_name("alias"))
                        .is_some_and(|lhs| {
                            text(lhs, src) == item
                                || lhs.named_children(&mut c).any(|n| text(n, src) == item)
                        })
                    {
                        continue 'loops;
                    }
                }
                "var_spec" | "const_spec"
                    if node
                        .children_by_field_name("name", &mut c)
                        .any(|n| text(n, src) == item) =>
                {
                    continue 'loops
                }
                "selector_expression"
                    if node.parent().is_some_and(|p| {
                        p.kind() == "call_expression"
                            && p.child_by_field_name("function") == Some(node)
                    }) && node
                        .child_by_field_name("operand")
                        .is_some_and(|n| n.kind() == "identifier" && text(n, src) == item) =>
                {
                    let field = node.child_by_field_name("field")?;
                    if rows.is_none_or(|r| r.contains(&field.start_position().row)) {
                        local.push(text(field, src));
                    }
                }
                _ => {}
            }
            stack.extend(node.named_children(&mut c));
        }
        calls.extend(local);
    }
    (!calls.is_empty()).then_some((ty, calls))
}

/// Prefer calls that produce the answer to incidental calls in their arguments.
/// Only rank already resolved, visible calls. Walk through transparent wrappers
/// but stop at a nested call, another function or a redefinition.
fn delegate_priority(callee: Node, focus: Node, src: &str, returned: &HashSet<&str>) -> u8 {
    for ancestor in std::iter::successors(callee.parent(), |n| n.parent()).take(48) {
        if ancestor == focus {
            break;
        }
        if is_function(ancestor.kind()) {
            return 0;
        }
    }
    let bytes = src.as_bytes();
    let mut node = callee;
    for _ in 0..8 {
        let Some(parent) = node.parent() else {
            return 0;
        };
        match parent.kind() {
            "return_statement" | "return_expression" | "return" => return 3,
            "call"
            | "call_expression"
            | "function_call_expression"
            | "method_invocation"
            | "attribute"
            | "member_expression"
            | "selector_expression"
            | "field_expression"
            | "parenthesized_expression"
            | "await_expression"
            | "try_expression"
            | "expression_list" => node = parent,
            _ if binding(parent).is_some() => node = parent,
            _ => break,
        }
    }
    let Some(lhs) = binding(node) else { return 0 };
    if node.byte_range().len() > 2048 {
        return 0;
    }
    let mut inputs = HashSet::new();
    identifiers(lhs, bytes, &mut inputs);
    inputs.remove("_");
    let mut checked = false;
    for sibling in
        std::iter::successors(node.next_named_sibling(), |n| n.next_named_sibling()).take(5)
    {
        if sibling.byte_range().len() > 2048 || inputs.is_empty() {
            break;
        }
        let operation = statement(sibling);
        let mut reads = HashSet::new();
        if let Some(test) = operation.child_by_field_name("condition") {
            identifiers(test, bytes, &mut reads);
            checked |= !reads.is_disjoint(&inputs);
            continue;
        }
        let target = binding(sibling);
        let output = matches!(
            operation.kind(),
            "return_statement" | "return_expression" | "return"
        ) || mutation_target(sibling, bytes)
            .or(target)
            .is_some_and(|n| returned.contains(text(n, src)));
        if output {
            identifiers(sibling, bytes, &mut reads);
            if !reads.is_disjoint(&inputs) {
                return 2 + u8::from(checked);
            }
        }
        if let Some(target) = target {
            let mut assigned = HashSet::new();
            identifiers(target, bytes, &mut assigned);
            inputs.retain(|name| !assigned.contains(name));
        }
    }
    u8::from(checked)
}

/// The caller applies its aggregate result/byte/token budget. Keep dependency
/// discovery local to the winning implementation, even when the budget is large.
/// Anchors are zero-based offsets from the first line, like matched_lines.
pub(crate) fn supporting_context(
    path: &Path,
    lines: (usize, usize),
    allow_tests: bool,
    anchors: Option<&[usize]>,
    compact_delegates: bool,
) -> Vec<SearchResult> {
    supporting_context_with_ranking(path, lines, allow_tests, anchors, compact_delegates, false)
}

pub(super) fn supporting_context_with_ranking(
    path: &Path,
    lines: (usize, usize),
    allow_tests: bool,
    anchors: Option<&[usize]>,
    compact_delegates: bool,
    prioritize_outputs: bool,
) -> Vec<SearchResult> {
    local_context(
        path,
        lines,
        allow_tests,
        anchors,
        compact_delegates,
        prioritize_outputs,
        Expansion::Standard,
    )
}

// The caller will only show a small decision from a large helper. Reuse
// the ordinary binding pass, including shadowing, duplicate and test gates.
pub(super) fn argument_delegates(
    path: &Path,
    lines: (usize, usize),
    allow_tests: bool,
    anchors: &[usize],
) -> Vec<SearchResult> {
    local_context(
        path,
        lines,
        allow_tests,
        Some(anchors),
        true,
        false,
        Expansion::Delegates(14),
    )
}

// For a forwarding alternative even a tiny helper can be its entire effect.
pub(super) fn forwarding_delegates(
    path: &Path,
    lines: (usize, usize),
    allow_tests: bool,
) -> Vec<SearchResult> {
    local_context(
        path,
        lines,
        allow_tests,
        None,
        true,
        false,
        Expansion::Delegates(1),
    )
}

// Rust permits multiple impls in the same module. Consider them as a
// single method scope so duplicate names are rejected together. Only
// match bare concrete types. Generics and projections need type resolution.
fn peer_methods<'t>(scope: Node<'t>, src: &str, siblings: &mut Vec<Node<'t>>) {
    let Some(item) = scope.parent().filter(|n| n.kind() == "impl_item") else {
        return;
    };
    let Some(module) = item.parent() else { return };
    let concrete = |n: Node<'t>| {
        let ty = n.child_by_field_name("type")?;
        (ty.kind() == "type_identifier" && n.child_by_field_name("type_parameters").is_none())
            .then(|| text(ty, src))
    };
    let Some(owner) = concrete(item) else { return };
    let mut walk = module.walk();
    for other in module.named_children(&mut walk) {
        if other == item || other.kind() != "impl_item" || concrete(other) != Some(owner) {
            continue;
        }
        let Some(body) = other.child_by_field_name("body") else {
            continue;
        };
        let mut c = body.walk();
        // Even a static method or an explicit receiver may compete.
        // Reject duplicate names before validating the receiver.
        siblings.extend(
            body.named_children(&mut c)
                .filter(|n| n.kind() == "function_item"),
        );
    }
}

// A declaration can be replaced inside another initializer or a
// destructuring assignment. Include nested writes as ambiguity blockers.
// Limit the traversal to the linked pass and skip very large JS modules.
pub(super) fn possible_writes<'s>(
    root: Node,
    src: &'s str,
) -> (HashSet<&'s str>, HashSet<&'s str>) {
    let mut result = HashSet::new();
    let mut members = HashSet::new();
    let mut stack = vec![root];
    let mut walk = root.walk();
    while let Some(node) = stack.pop() {
        let lhs = match node.kind() {
            "assignment_expression" | "augmented_assignment_expression" | "for_in_statement" => {
                node.child_by_field_name("left")
            }
            "update_expression" => node.child_by_field_name("argument"),
            // One declaration can contain several initializers. Do not
            // miss a second binding just because its value is a function.
            "variable_declarator"
                if node.parent().is_some_and(|parent| {
                    parent.named_child_count() > 1
                        || (parent.kind() == "variable_declaration"
                            && parent.parent() != Some(root)
                            && !std::iter::successors(parent.parent(), |n| n.parent())
                                .any(|n| is_function(n.kind())))
                }) =>
            {
                node.child_by_field_name("name")
            }
            _ => None,
        };
        if let Some(target) = lhs {
            // Only a top-level CommonJS export can publish a free function
            // here. A nested assignment may read a shadowing parameter, and
            // writing a global object property can replace a script binding.
            let publishes = node.kind() == "assignment_expression"
                && node.parent().is_some_and(|stmt| {
                    stmt.kind() == "expression_statement" && stmt.parent() == Some(root)
                })
                && target.kind() == "member_expression"
                && target
                    .child_by_field_name("object")
                    .is_some_and(|obj| matches!(text(obj, src), "exports" | "module.exports"))
                && target
                    .child_by_field_name("property")
                    .zip(node.child_by_field_name("right"))
                    .is_some_and(|(key, value)| {
                        value.kind() == "identifier" && text(key, src) == text(value, src)
                    });
            let writes = if publishes { &mut members } else { &mut result };
            writes.extend(
                text(target, src)
                    .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '$')
                    .filter(|w| !w.is_empty()),
            );
        }
        stack.extend(node.named_children(&mut walk));
    }
    (result, members)
}

enum Expansion<'a> {
    Standard,
    Delegates(usize),
    Linked(&'a [&'a str]),
}
pub(super) fn linked_context(
    path: &Path,
    lines: (usize, usize),
    offsets: &[usize],
    names: &[&str],
) -> Vec<SearchResult> {
    local_context(
        path,
        lines,
        false,
        Some(offsets),
        true,
        true,
        Expansion::Linked(names),
    )
}

// A top-level assignment can supply a function body without declaring a
// lexical name. Only follow calls *out* of the selected body. Never expose
// the assigned property as a free function or infer a receiver from it.
fn assigned_body<'a>(root: Node<'a>, lines: (usize, usize), src: &str) -> Option<Node<'a>> {
    if root.kind() != "program" || root.descendant_count() > 40000 || root.has_error() {
        return None;
    }
    let mut cursor = root.walk();
    let mut enclosing = root.named_children(&mut cursor).filter(|&n| {
        let (lo, hi) = range(n);
        lo <= lines.0 && lines.1 <= hi
    });
    let stmt = enclosing.next()?;
    if enclosing.next().is_some()
        || stmt.kind() != "expression_statement"
        || range(stmt) != lines
        || stmt.has_error()
    {
        return None;
    }
    let mut cursor = root.walk();
    let assign = stmt.named_child(0)?;
    let rhs = assign.child_by_field_name("right")?;
    if assign.kind() != "assignment_expression"
        || !matches!(rhs.kind(), "arrow_function" | "function_expression")
        || rhs.child_by_field_name("name").is_some()
    {
        return None;
    }
    let lhs = assign.child_by_field_name("left")?;
    if lhs.kind() != "member_expression"
        || lhs.child_by_field_name("property")?.kind() != "property_identifier"
    {
        return None;
    }
    // Textual binding identity is insufficient in dynamic scopes and
    // when an escaped identifier could alias the visible call.
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if n.kind() == "with_statement"
            || n.kind().contains("identifier")
                && (text(n, src).contains('\\') || text(n, src) == "eval")
        {
            return None;
        }
        stack.extend(n.named_children(&mut cursor));
    }
    Some(rhs)
}

fn local_context(
    path: &Path,
    lines: (usize, usize),
    allow_tests: bool,
    anchors: Option<&[usize]>,
    compact_delegates: bool,
    prioritize_outputs: bool,
    expansion: Expansion<'_>,
) -> Vec<SearchResult> {
    let min_delegate_lines = match expansion {
        Expansion::Delegates(n) => Some(n),
        _ => None,
    };
    if lines.0 == 0 || lines.1 < lines.0 || (!allow_tests && is_test_file(path)) {
        return Vec::new();
    }
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return Vec::new();
    };
    let Some(lang) = get_language_impl(ext) else {
        return Vec::new();
    };
    let Ok(src) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let file = path.to_string_lossy();
    let Ok(tree) = get_or_parse_tree_pooled(&file, &src, ext) else {
        return Vec::new();
    };
    let ordinary = focus_node(tree.root_node(), lines);
    let linked = ordinary.is_none() || matches!(expansion, Expansion::Linked(_));
    let Some(focus) = ordinary.or_else(|| assigned_body(tree.root_node(), lines, &src)) else {
        return Vec::new();
    };
    let rows = anchors.map(|offsets| {
        offsets
            .iter()
            .filter_map(|&i| (lines.0 - 1).checked_add(i))
            .collect()
    });
    let mut preferred = HashSet::new();
    let mut instance_calls = HashSet::new();
    let mut priority = HashMap::new();
    let (refs, sites) = if prioritize_outputs && focus.byte_range().len() <= 128 * 1024 {
        let mut returned = HashSet::new();
        let mut end = focus;
        for _ in 0..3 {
            let Some(last) = end
                .child_by_field_name("body")
                .or_else(|| end.named_child(end.named_child_count().checked_sub(1)?))
            else {
                break;
            };
            end = last;
            if matches!(
                statement(end).kind(),
                "return_statement" | "return_expression" | "return"
            ) {
                identifiers(end, src.as_bytes(), &mut returned);
                break;
            }
        }
        let mut remaining = 128;
        references_with_sites(focus, &src, rows.as_ref(), |key, node| {
            if remaining > 0 {
                remaining -= 1;
                if let Expansion::Linked(names) = expansion {
                    let callee = if key.1 {
                        node.parent().unwrap_or(node)
                    } else {
                        node
                    };
                    if key.1
                        && ext == "rs"
                        && callee.kind() == "field_expression"
                        && callee
                            .child_by_field_name("value")
                            .is_some_and(|receiver| receiver.kind() == "self")
                    {
                        instance_calls.insert((key, node.start_position().row + 1));
                    }
                    if callee
                        .parent()
                        .filter(|c| c.child_by_field_name("function") == Some(callee))
                        .and_then(|c| c.child_by_field_name("arguments"))
                        .is_some_and(|args| {
                            args.named_children(&mut args.walk()).any(|arg| {
                                let word = text(arg, &src);
                                rows.as_ref().is_some_and(|a: &HashSet<usize>| {
                                    a.contains(&arg.start_position().row)
                                }) && matches!(
                                    arg.kind(),
                                    "string" | "string_literal" | "identifier"
                                ) && names.contains(&word.trim_matches(['\'', '"']))
                            })
                        })
                    {
                        preferred.insert(key);
                    }
                }
                let score = delegate_priority(node, focus, &src, &returned);
                let best = priority.entry(key).or_insert(0);
                *best = score.max(*best);
            }
        })
    } else {
        references_with_sites(focus, &src, rows.as_ref(), |_, _| {})
    };
    let elements = if ext == "go" {
        go_slice_calls(focus, tree.root_node(), &src, rows.as_ref())
    } else {
        None
    };
    if refs.is_empty() && elements.is_none() {
        return Vec::new();
    }
    let go_receiver = lang.get_receiver_type(&focus, src.as_bytes());
    let mut matches = HashMap::new();
    // Keep root-qualified names distinct so the same method can refer to
    // both LIMIT in a nested module and ::LIMIT at the top level.
    let mut absolute = HashMap::new();
    if ext == "rb" {
        for &(name, member) in refs.keys() {
            if let Some(id) = name.strip_prefix("::") {
                absolute.insert(id, (name, member));
            }
        }
    }
    // Examine only siblings of the function, its containing class/impl and
    // enclosing module. Do not recurse into unrelated functions or classes.
    let mut ancestor = focus.parent();
    while let Some(scope) = ancestor {
        ancestor = scope.parent();
        if !allow_tests && lang.is_test_node(&scope, src.as_bytes()) {
            return Vec::new();
        }
        // Ruby wraps the declarations inside a class or module in a
        // body_statement. Other body statements (methods, blocks, rescue)
        // are not namespaces.
        let ruby_namespace = ext == "rb"
            && scope.kind() == "body_statement"
            && scope
                .parent()
                .is_some_and(|p| matches!(p.kind(), "class" | "module"));
        if !ruby_namespace
            && !matches!(
                scope.kind(),
                "source_file"
                    | "translation_unit"
                    | "program"
                    | "module"
                    | "class_body"
                    | "field_declaration_list"
                    | "declaration_list"
                    | "block"
                    | "statement_block"
                    | "namespace_body"
            )
        {
            continue;
        }
        let class_scope = scope.kind() == "class_body"
            || scope.parent().is_some_and(|p| {
                matches!(
                    p.kind(),
                    "impl_item"
                        | "class_definition"
                        | "class_declaration"
                        | "class_specifier"
                        | "struct_specifier"
                        | "struct_declaration"
                        | "trait_item"
                )
            });
        // Inner declarations shadow an outer binding of the same name.
        // Keep duplicates in this scope ambiguous until it is exhausted.
        let shadowed: HashSet<_> = matches.keys().copied().collect();
        let mut cursor = scope.walk();
        let mut siblings: Vec<_> = scope.named_children(&mut cursor).collect();
        if matches!(expansion, Expansion::Linked(_))
            && ext == "rs"
            && class_scope
            && refs.keys().any(|(_, member)| *member)
        {
            peer_methods(scope, &src, &mut siblings);
        }
        let bindings = module_bindings(scope, &src);
        let writes = if matches!(focus.kind(), "method_definition" | "function_definition") {
            member_writes(scope, &src)
        } else {
            HashSet::new()
        };
        while let Some(node) = siblings.pop() {
            // Method lookup is dynamic in Ruby. Restrict this scope to
            // literal constant declarations referenced by the shown body.
            if ruby_namespace
                && !(node.kind() == "assignment"
                    && node
                        .child_by_field_name("left")
                        .is_some_and(|n| n.kind() == "constant"))
            {
                continue;
            }
            // Resolve individual specs in Go declaration groups. A spec with
            // implicit iota state depends on its neighbors, so skip it.
            if ext == "go"
                && matches!(node.kind(), "const_declaration" | "type_declaration")
                && node.named_child_count() > 1
            {
                siblings.extend(node.named_children(&mut cursor));
                continue;
            }
            // An explicit iota also depends on its index in the group.
            // A detached spec would suggest the wrong numeric value.
            if node.kind() == "const_spec"
                && node.child_by_field_name("value").is_none_or(|v| {
                    text(v, &src)
                        .split(|c: char| !c.is_alphanumeric() && c != '_')
                        .any(|s| s == "iota")
                })
            {
                continue;
            }
            let (lo, hi) = range(node);
            if lo <= lines.1 && lines.0 <= hi {
                continue;
            }
            let Some((name, kind)) = declaration(node, &src) else {
                continue;
            };
            let inner = unwrap_declaration(node);
            let mut member = class_scope;
            let mut element_call = false;
            if ext == "go" && inner.kind() == "method_declaration" {
                let Some(owner) = lang.get_receiver_type(&inner, src.as_bytes()) else {
                    continue;
                };
                element_call = elements
                    .as_ref()
                    .is_some_and(|(ty, calls)| owner == *ty && calls.contains(name));
                if !element_call && go_receiver.as_ref() != Some(&owner) {
                    continue;
                }
                member = true;
            }
            // A class can inherit a method while declaring a namesake on
            // the other receiver. Never attach that call to a static peer.
            if member
                && inner.kind() == "method_definition"
                && static_method(inner) != static_method(focus)
            {
                continue;
            }
            let key = if !absolute.is_empty() && scope.kind() == "program" && kind == Kind::Constant
            {
                absolute.get(name).copied().unwrap_or((name, member))
            } else {
                (name, member)
            };
            if kind == Kind::Delegate && (bindings.contains_key(name) || writes.contains(name))
                || shadowed.contains(&(key, element_call))
            {
                continue;
            }
            if !element_call {
                let Some(&called) = refs.get(&key).or_else(|| {
                    if class_scope && implicit_receiver(ext) {
                        refs.get(&(name, false))
                    } else {
                        None
                    }
                }) else {
                    continue;
                };
                if kind == Kind::Delegate && !called {
                    continue;
                }
            }
            if kind == Kind::Delegate
                && !member
                && matches!(scope.kind(), "module" | "program")
                && uncertain_callable(scope, &src, name)
            {
                continue;
            }
            if !allow_tests && lang.is_test_node(&inner, src.as_bytes()) {
                continue;
            }
            // Ambiguous overloads and duplicate conditional definitions require
            // type resolution. Omitting them is safer than picking by file order.
            matches
                .entry((key, element_call))
                .and_modify(|m: &mut Option<(Kind, Node, bool)>| {
                    // Repeating an identical Python declaration binds the
                    // same implementation. Point to its last definition.
                    if ext == "py"
                        && kind == Kind::Delegate
                        && m.is_some_and(|(_, prev, _)| {
                            prev.parent() == node.parent() && text(prev, &src) == text(node, &src)
                        })
                    {
                        if m.as_ref()
                            .is_some_and(|(_, prev, _)| prev.start_byte() < node.start_byte())
                        {
                            *m = Some((kind, node, element_call));
                        }
                    } else {
                        *m = None;
                    }
                })
                .or_insert(Some((kind, node, element_call)));
        }
        if scope.parent().is_some_and(|p| p.kind() == "mod_item") {
            break;
        }
    }

    let (writes, members) = if linked && tree.root_node().kind() == "program" {
        if tree.root_node().descendant_count() > 40000 || tree.root_node().has_error() {
            return Vec::new();
        }
        possible_writes(tree.root_node(), &src)
    } else {
        (HashSet::new(), HashSet::new())
    };
    let mut relevant: Vec<_> = matches
        .into_iter()
        .filter_map(|(((name, member), _), hit)| {
            hit.map(|(kind, node, element_call)| (kind, node, element_call, name, member))
        })
        .collect();
    let priority_for = |name: &str, member| {
        priority
            .get(&(name, member))
            .or_else(|| {
                if member && implicit_receiver(ext) {
                    priority.get(&(name, false))
                } else {
                    None
                }
            })
            .copied()
            .unwrap_or(0)
    };
    relevant.sort_by_key(|&(kind, node, _, name, member)| {
        (
            kind,
            std::cmp::Reverse(priority_for(name, member)),
            node.start_byte(),
        )
    });
    let wrapper = focus
        .child_by_field_name("body")
        .is_some_and(|body| body.named_child_count() <= 3);
    // A final returned call can carry all of the decision logic after
    // several guards. Keep a single such delegate even in a non-wrapper.
    let tail = focus
        .child_by_field_name("body")
        .and_then(|body| body.named_child(body.named_child_count().checked_sub(1)?))
        .filter(|n| n.kind() == "return_statement");
    let returned = if compact_delegates && !wrapper && lines.1 - lines.0 < 16 {
        tail.map(|n| references(n, &src, rows.as_ref()))
            .unwrap_or_default()
    } else {
        HashMap::new()
    };
    let mut extra_outputs = 2;
    relevant
        .into_iter()
        .filter_map(|(kind, node, element_call, name, member)| {
            let (lo, hi) = range(node);
            // Don't expand a second large implementation for an incidental call
            // buried in a long routine. A thin wrapper's delegate is its meaning.
            if min_delegate_lines.is_some_and(|min| {
                kind != Kind::Delegate
                    || hi - lo + 1 < min
                    || hi - lo > 1500
                    || !sites.contains_key(&(name, member))
                    || node.byte_range().len() > 128 * 1024
            }) {
                return None;
            }
            if linked {
                if node.has_error()
                    || writes.contains(name)
                    || member && members.contains(name)
                    || !super::search_output::completion::isolated(node, &src)
                    || ext == "rs"
                        && member
                        && (node
                            .child_by_field_name("parameters")
                            .and_then(|args| args.named_child(0))
                            .is_none_or(|first| first.kind() != "self_parameter")
                            || !sites.get(&(name, member)).is_some_and(|line| {
                                instance_calls.contains(&((name, member), *line))
                            }))
                    || (!preferred.is_empty() && !preferred.contains(&(name, member)))
                    || !std::iter::successors(Some(node), |n| n.parent())
                        .all(|n| super::related::unconditional(path, n, &src))
                    || hi - lo >= 24
                    || node.byte_range().len() > 1400
                    || !(kind == Kind::Delegate && sites.contains_key(&(name, member))
                        || kind == Kind::Constant && lo == hi && node.kind() == "const_item")
                    || !super::definitions::test_free(&tree, &src, lang.as_ref(), (lo, hi))
                {
                    return None;
                }
            } else if min_delegate_lines.is_none()
                && kind == Kind::Delegate
                && !wrapper
                && hi - lo > 12
                && !(element_call && compact_delegates)
                && !(hi - lo < 80
                    && returned.len() <= 4
                    && (returned.get(&(name, member)) == Some(&true)
                        || member
                            && implicit_receiver(ext)
                            && returned.get(&(name, false)) == Some(&true)))
            {
                // A checked value feeding the result or a direct return
                // can carry the decision even in a long caller. Retain at
                // most two additional helpers under the same size limit.
                if !compact_delegates
                    || hi - lo >= 80
                    || extra_outputs == 0
                    || priority_for(name, member) != 3
                {
                    return None;
                }
                extra_outputs -= 1;
            }
            // The definition ranker needs the unabridged delegate to
            // choose anchors against the remaining budget. Second-hop
            // callers still get only a header for an oversized helper.
            let (lines, code) = if compact_delegates
                && kind == Kind::Delegate
                && node.byte_range().len() <= 128 * 1024
            {
                ((lo, hi), text(node, &src).trim_end().to_owned())
            } else {
                supporting_source(kind, node, &src)?
            };
            // The enclosing helper can be production code even when it
            // contains nested Rust items restricted to test builds.
            if !allow_tests
                && ext == "rs"
                && code.contains('#')
                && !super::definitions::test_free(&tree, &src, lang.as_ref(), lines)
            {
                return None;
            }
            let call_site = if kind == Kind::Delegate && !element_call && !node.has_error() {
                sites
                    .get(&(name, member))
                    .or_else(|| {
                        sites
                            .get(&(name, false))
                            .filter(|_| member && implicit_receiver(ext))
                    })
                    .map(|&line| CallSite::at(path, line))
            } else {
                None
            };
            Some(SearchResult {
                call_site,
                file: file.to_string(),
                lines,
                node_type: node.kind().to_string(),
                code,
                context_role: Some(ContextRole::Support),
                ..Default::default()
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(file: &str, src: &str, lines: (usize, usize)) -> Vec<SearchResult> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(file);
        std::fs::write(&path, src).unwrap();
        let results = supporting_context(&path, lines, false, None, false);
        for result in &results {
            assert_eq!(result.file, path.to_string_lossy());
            assert_eq!(result.context_role, Some(ContextRole::Support));
            assert_eq!(
                result.lines.1 + 1 - result.lines.0,
                result.code.lines().count()
            );
        }
        results
    }

    #[test]
    fn ruby_unqualified_constant_prefers_the_nearest_class_or_module() {
        let source="module Outer\n  LIMIT = 25\n  class Parser\n    LIMIT = 20\n    FLAGS = 3\n    def run(n)\n      n < LIMIT\n    end\n  end\nend";
        let hits = read("parser.rb", source, (6, 8));
        assert_eq!(
            hits.iter().map(|h| h.lines).collect::<Vec<_>>(),
            vec![(4, 4)]
        );
        let other = source.replace("n < LIMIT", "n < Remote::LIMIT");
        assert!(read("parser.rb", &other, (6, 8)).is_empty());
        let absolute = source.replace("n < LIMIT", "n < ::LIMIT");
        assert!(read("parser.rb", &absolute, (6, 8)).is_empty());
        let global = format!("LIMIT = 42\n{absolute}");
        assert_eq!(read("parser.rb", &global, (7, 9))[0].lines, (1, 1));
        let outer = source.replace("LIMIT = 20", "LOCAL = 20");
        assert_eq!(read("parser.rb", &outer, (6, 8))[0].lines, (2, 2));
        let ambiguous = source.replace("FLAGS = 3", "LIMIT = 3");
        assert!(read("parser.rb", &ambiguous, (6, 8)).is_empty());
    }

    #[test]
    fn assigned_callbacks_only_follow_unambiguous_local_calls() {
        for file in ["api.js", "api.ts", "api.jsx", "api.tsx"] {
            let source =
                "exports.ship = order => total(order);\nfunction total(item) { return item.cost }";
            let hits = read(file, source, (1, 1));
            assert_eq!(hits.len(), 1, "{file}");
            assert_eq!(hits[0].lines, (2, 2));
            // The assignment does not bind a bare function called ship.
            let caller = format!("{source}\nfunction run(item) {{ return ship(item) }}");
            assert!(read(file, &caller, (3, 3)).is_empty());
        }
        for stmt in [
            "exports.ship = total => total(order)",
            "exports.ship = function (order) { const total = alt; return total(order) }",
            "exports.ship = function (order, tot\\u0061l) { return total(order) }",
            "exports.ship = order => total(order); other();",
            "exports.ship = function(order) { with (order) { return total(order) } }",
            "exports[key] = order => total(order)",
            "if (enabled) exports.ship = order => total(order)",
            "exports.ship = function total(order) { return total(order) }",
            "exports.ship = () => { eval(code); return total(order) }",
        ] {
            let src = format!("{stmt}\nfunction total(item) {{ return item.cost }}");
            assert!(read("api.js", &src, (1, 1)).is_empty(), "{stmt}");
        }
        for change in [
            "({total} = other)",
            "function install() { total = other }",
            "function total(item) {return 0}",
        ] {
            let src=format!("exports.ship = item => total(item);\nfunction total(item) {{ return item.cost }}\n{change}");
            assert!(read("api.js", &src, (1, 1)).is_empty(), "{change}");
        }
    }

    #[test]
    fn publishing_a_function_preserves_its_binding_but_other_writes_still_block_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("invoice.js");
        let linked = |extra: &str| {
            let text = format!("exports.tax = tax;\nfunction tax(x) {{ return x * 0.2 }}\nfunction total(x) {{ return x + tax(x) }}\n{extra}");
            std::fs::write(&path, text).unwrap();
            linked_context(&path, (3, 3), &[0], &["total", "tax"])
        };
        assert_eq!(linked("").len(), 1);
        for write in [
            "tax = another",
            "if (debug) tax = another",
            "({tax} = other)",
            "globalThis.tax = another",
            "function install(tax) { globalThis.tax = tax }",
            "function register(tax) { exports.tax = tax }",
            "var tax = () => null, backup = tax",
            "var backup, tax = () => null",
            "var /* override */ tax = () => null",
            "{ var tax = () => null }",
        ] {
            assert!(linked(write).is_empty(), "{write}");
        }
    }

    #[test]
    fn closing_line_of_a_supported_constant_keeps_its_short_comment() {
        for (file, declaration, use_site) in [
            (
                "lookup.py",
                "KEYS = {\n    0: 1,\n}  # fmt: skip",
                "def lookup():\n    return KEYS[0]",
            ),
            (
                "lookup.rs",
                "const KEYS: [u8; 1] = [\n    42,\n]; // milliseconds",
                "fn lookup() -> u8 { KEYS[0] }",
            ),
            (
                "lookup.js",
                "const KEYS = [\n    42,\n]; // milliseconds",
                "function lookup() { return KEYS[0]; }",
            ),
        ] {
            let source = format!("{declaration}\n{use_site}\n");
            let hits = read(file, &source, (4, source.lines().count()));
            let item = hits
                .iter()
                .find(|h| h.lines == (1, 3))
                .unwrap_or_else(|| panic!("{file}"));
            assert_eq!(item.code, declaration, "{file}");
        }
    }

    #[test]
    fn closing_comment_respects_both_byte_limits_at_the_boundary() {
        for (size, suffix_size, include) in [
            (64, 160, true),
            (64, 161, false),
            (4032, 64, true),
            (4032, 65, false),
        ] {
            let empty = "KEYS = [\n    \"\",\n]";
            let table = empty.replace("\"\"", &format!("\"{}\"", "x".repeat(size - empty.len())));
            let suffix = format!("  # µ{}", "x".repeat(suffix_size - "  # µ".len()));
            let declaration = format!("{table}{suffix}");
            let source = format!("{declaration}\ndef lookup():\n    return KEYS[0]\n");
            let hits = read("lookup.py", &source, (4, 5));
            assert_eq!(hits[0].code, if include { declaration } else { table });
        }
    }

    #[test]
    fn constant_comments_never_extend_the_range_or_bypass_its_limits() {
        for suffix in [
            "\n# next line".to_owned(),
            "; EXTRA = 42  # another assignment".to_owned(),
        ] {
            let table = "KEYS = {\n    0: 1,\n}";
            let source = format!("{table}{suffix}\ndef lookup():\n    return KEYS[0]\n");
            let last = source.lines().count();
            let hits = read("lookup.py", &source, (last - 1, last));
            assert_eq!(hits[0].code, table);
        }
    }

    #[test]
    fn a_checked_value_feeding_the_output_precedes_a_nested_sizing_call_only_for_questions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("collect.go");
        let src = "package example
func reserve() int { return 8 }
func decode() (int, error) { return 1, nil }
func collect() ([]int, error) {
    items := make([]int, 0, reserve())
    next, err := decode()
    if err != nil { return nil, err }
    items = append(items, next)
    return items, nil
}";
        std::fs::write(&path, src).unwrap();
        let ids = |question, anchors: Option<&[usize]>| {
            supporting_context_with_ranking(&path, (4, 10), false, anchors, true, question)
                .into_iter()
                .map(|r| r.lines.0)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(false, None), [2, 3]);
        assert_eq!(ids(true, None), [3, 2]);
        assert_eq!(ids(true, Some(&[0, 1])), [2]);
    }

    #[test]
    fn only_output_bearing_long_helpers_can_cross_the_non_wrapper_cutoff() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("collect.go");
        let padding = "    inspect()\n".repeat(15);
        let src = format!(
            "package example
func collect() ([]int, error) {{
    items := make([]int, 0, capacity())
    next, err := decode()
    if err != nil {{ return nil, err }}
    items = append(items, next)
    return items, nil
}}
func capacity() int {{
{padding}    return 3
}}
func decode() (int, error) {{
{padding}    return 1, nil
}}"
        );
        std::fs::write(&path, src).unwrap();
        let got = supporting_context_with_ranking(&path, (2, 8), false, None, true, true);
        assert_eq!(got.len(), 1);
        assert!(got[0].code.starts_with("func decode"));
        assert!(supporting_context(&path, (2, 8), false, None, true).is_empty());
    }

    #[test]
    fn return_priority_skips_inner_arguments_callbacks_and_overwritten_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("process.js");
        let src = "function format(x) { return x; }
function scan() { return 1; }
function transform(x) { return x; }
function process(x) {
  const callback = () => { return format(x); };
  let result = scan();
  result = transform(format(x));
  return result;
}";
        std::fs::write(&path, src).unwrap();
        let rows = supporting_context_with_ranking(&path, (4, 9), false, None, true, true);
        assert_eq!(
            rows.iter().map(|r| r.lines.0).collect::<Vec<_>>(),
            [3, 1, 2]
        );
    }

    #[test]
    fn only_anchor_lines_add_dependencies_but_hidden_bindings_still_shadow() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pricing.js");
        let src = "const LIMIT = 3;
const OTHER = 4;
const BASE = 7;
function cost() {
  const BASE = 1;
  log(OTHER);
  return BASE + LIMIT;
}";
        std::fs::write(&path, src).unwrap();
        let got = supporting_context(&path, (4, 8), false, Some(&[0, 3]), false);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].lines, (1, 1));
    }

    #[test]
    fn rust_block_imports_shadow_bare_calls_even_when_hidden() {
        for import in [
            "crate::codec::decode",
            "crate::codec::{decode}",
            "crate::{codec::{read as decode, encode}}",
            "crate::codec::read as decode",
            "crate::codec::*",
            "crate::codec::{encode, *}",
        ] {
            let src = format!(
                "fn decode() -> u8 {{ 1 }}\nfn run() -> u8 {{\n    let x = decode();\n    use {import};\n    x\n}}"
            );
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("codec.rs");
            std::fs::write(&path, &src).unwrap();
            let hits = supporting_context(&path, (2, 6), false, Some(&[0, 1]), false);
            assert!(hits.is_empty(), "{import}");
            assert!(read("codec.rs", &src, (2, 6)).is_empty(), "{import}");
        }
    }

    #[test]
    fn rust_local_use_respects_aliases_and_block_boundaries() {
        let src = "fn decode() -> u8 { 1 }
fn run() -> u8 {
    use crate::codec::decode as other;
    { use crate::codec::decode; decode(); }
    decode()
}";
        let hits = read("codec.rs", src, (2, 6));
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].lines, (1, 1));
        assert_eq!(hits[0].call_site.as_ref().unwrap().line, 5);
        let hidden = src.replace("    decode()\n", "    other()\n");
        assert!(read("codec.rs", &hidden, (2, 6)).is_empty());
        let captured = src
            .replace("decode as other", "decode")
            .replace("    decode()\n", "    (|| decode())()\n");
        assert!(read("codec.rs", &captured, (2, 6)).is_empty());
    }

    #[test]
    fn resolves_rust_type_constant_and_direct_delegate_only() {
        let src = "struct Price { cents: u32 }
const MAX: u32 = 20;
const UNUSED: u32 = 9;
fn adjust(v: u32) -> u32 { inner(v) }
fn inner(v: u32) -> u32 { v+1 }
fn price(p: Price) -> u32 {
    // UNUSED
    adjust(p.cents.min(MAX))
}";
        let got = read("pricing.rs", src, (6, 9));
        assert_eq!(got.iter().map(|r| r.lines.0).collect::<Vec<_>>(), [2, 4, 1]);
        assert!(got[0].code.contains("20"));
    }

    #[test]
    fn resolves_decorated_python_class_references_without_other_classes() {
        let src = "LIMIT = 0
class A:
    LIMIT = 1

class B:
    LIMIT = 2
    @classmethod
    def size(cls):
        return cls.LIMIT";
        for span in [(7, 9), (8, 9)] {
            let got = read("limits.py", src, span);
            assert_eq!(got.len(), 1);
            assert_eq!(got[0].code, "LIMIT = 2");
        }
    }

    #[test]
    fn exported_typescript_function_sees_type_and_const_arrow() {
        let src = "export type Total = number;
export const plusOne = (x: number) => x+1;
export function total(x: Total): Total {
  return plusOne(x);
}";
        let got = read("pricing.ts", src, (3, 5));
        assert_eq!(got.len(), 2);
        assert!(got[0].code.starts_with("export const plusOne"));
        assert!(got[1].code.starts_with("export type Total"));
    }

    #[test]
    fn ignore_strings_properties_and_shadowed_bindings() {
        let src = "const LIMIT = 2;
const HIDDEN = 7;
function apply() { return LIMIT; }
function cost(LIMIT, obj) {
  const label = 'HIDDEN';
  return obj.apply(LIMIT, label);
}";
        assert!(read("pricing.js", src, (4, 7)).is_empty());
    }

    #[test]
    fn python_unpacking_shadows_only_the_bound_calls() {
        for (lhs, bare, member, sibling) in [
            ("batchReady, other", false, true, true),
            ("[batchReady]", false, true, true),
            ("(other, [*batchReady])", false, true, true),
            ("self, other", true, false, false),
            ("self.batchReady, other", true, false, true),
            ("[other, (self.batchReady, tail)]", true, false, true),
            ("obj.batchReady, self.slots[batchReady]", true, true, true),
        ] {
            let src = format!(
                "class Broker:
    def archiveMonitor(self, items, adapters):
        {lhs} = adapters
        if batchReady(items) and self.batchReady(items):
            return self.archive(items)"
            );
            let tree = get_or_parse_tree_pooled("broker.py", &src, "py").unwrap();
            let focus = focus_node(tree.root_node(), (2, 5)).unwrap();
            let mut direct = vec![];
            let sites = call_sites(focus, &src, 2, &mut direct, &mut vec![], &HashMap::new());
            let called = |name: &str, method| {
                direct
                    .iter()
                    .any(|&i| sites[i].0 == name && sites[i].1 == method)
            };
            assert_eq!(called("batchReady", false), bare, "{lhs}");
            assert_eq!(called("batchReady", true), member, "{lhs}");
            assert_eq!(called("archive", true), sibling, "{lhs}");
            let visible = references(focus, &src, Some(&HashSet::from([3, 4])));
            assert_eq!(visible.contains_key(&("batchReady", false)), bare, "{lhs}");
            assert_eq!(visible.contains_key(&("batchReady", true)), member, "{lhs}");
            assert_eq!(visible.contains_key(&("archive", true)), sibling, "{lhs}");
        }
    }

    #[test]
    fn python_class_unpacking_tracks_writes_in_other_methods() {
        let src = "class Manager:
    start, stop = hooks
    def configure(self, hooks):
        self.run, (cls.fetch, other.clear) = hooks
        local, self.items[index] = hooks";
        let tree = get_or_parse_tree_pooled("manager.py", src, "py").unwrap();
        let body = tree
            .root_node()
            .named_child(0)
            .unwrap()
            .child_by_field_name("body")
            .unwrap();
        assert_eq!(
            member_writes(body, src),
            HashSet::from(["start", "stop", "run", "fetch"])
        );
    }

    #[test]
    fn python_module_unpacking_shadows_only_reassigned_imports() {
        let src = "from hooks import batchReady, archive
other, (batchReady, obj.archive) = adapters";
        let tree = get_or_parse_tree_pooled("hooks.py", src, "py").unwrap();
        let bindings = module_bindings(tree.root_node(), src);
        assert!(matches!(
            bindings.get("batchReady"),
            Some(Binding::Shadowed)
        ));
        assert!(matches!(bindings.get("archive"), Some(Binding::Import)));
        assert!(!bindings.contains_key("obj"));
    }

    #[test]
    fn resolves_go_method_calls_for_same_receiver_type() {
        let src = "package pricing
const MaxCost = 9
func (c *Cart) extra() int { return 1 }
func (b *Bill) extra() int { return 2 }
func (c *Cart) cost() int {
    return MaxCost+c.extra()
}";
        let got = read("pricing.go", src, (5, 7));
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].lines, (2, 2));
        assert_eq!(got[1].lines, (3, 3));
    }

    #[test]
    fn go_slice_range_resolves_the_element_method_and_respects_anchors() {
        let src = "package listing
type Items []*Item
type Item struct{}
func (v Other) Cost() int { return 99 }
func (v *Item) Cost() int { return 1 }
func (xs Items) Total() int {
    sum := 0
    for _, item := range xs {
        sum += item.Cost()
    }
    return sum
}";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("listing.go");
        std::fs::write(&path, src).unwrap();
        let got = supporting_context(&path, (6, 12), false, Some(&[0, 2, 3]), true);
        assert!(got.iter().any(|r| r.lines == (5, 5)));
        assert!(!got.iter().any(|r| r.lines == (4, 4)));
        let hidden = supporting_context(&path, (6, 12), false, Some(&[0, 2]), true);
        assert!(!hidden.iter().any(|r| r.code.contains("Cost")));
        let tests = dir.path().join("listing_test.go");
        std::fs::write(&tests, src).unwrap();
        assert!(supporting_context(&tests, (6, 12), false, None, true).is_empty());
        for alt in [
            src.replace("range xs", "range ys"),
            src.replace(
                "sum += item.Cost()",
                "if item := other(); item != nil { sum += item.Cost() }",
            ),
            src.replace("sum += item.Cost()", "sum += other.Cost()"),
            src.replace("sum += item.Cost()", "_ = item.Cost"),
            src.replace(
                "sum += item.Cost()",
                "func(item Other) { item.Cost() }(other)",
            ),
            src.replace("_, item := range", "item := range"),
            src.replace("_, item := range", "_, item = range"),
            src.replace("[]*Item", "[]pkg.Item"),
            src.replace("func (v Other)", "func (v Item)"),
        ] {
            let got = read("listing.go", &alt, (6, 12));
            assert!(!got.iter().any(|r| r.code.contains("Cost")), "{alt}");
        }
    }

    #[test]
    fn go_slice_delegate_can_be_compacted_for_a_non_wrapper() {
        let src = format!(
            "package listing
type Items []Item
func (xs Items) Count() int {{
    n := 0
    setup()
    for _, item := range xs {{ n += item.Size() }}
    return n
}}
func (item Item) Size() int {{
{}    return 3
}}",
            "    use()\n".repeat(90)
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("listing.go");
        std::fs::write(&path, src).unwrap();
        let got = supporting_context(&path, (3, 8), false, None, true);
        assert!(got
            .iter()
            .any(|r| r.lines.0 == 9 && r.code.contains("return 3")));
        assert!(!supporting_context(&path, (3, 8), false, None, false)
            .iter()
            .any(|r| r.lines.0 == 9));
    }

    #[test]
    fn java_methods_only_use_their_own_class_members() {
        let src = "class Other { static int fee() { return 12; } }
class Cart {
  private static final int MAX = 8;
  private static final int FEE = 2;
  int fee() { return FEE; }
  int cost() { return Math.min(MAX, fee()) + Other.fee(); }
}";
        let got = read("Cart.java", src, (6, 6));
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].lines, (3, 3));
        assert_eq!(got[1].lines, (5, 5));
    }

    #[test]
    fn inner_binding_precedes_a_same_named_global() {
        let src = "def discount(): return 999
def factory():
    def discount(): return 12
    def total():
        return discount()
    return total";
        let got = read("price.py", src, (4, 5));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].lines, (3, 3));
    }

    #[test]
    fn grouped_iota_is_not_an_independent_constant() {
        let src = "package pricing
const (
    First = iota
    Second = 1 << iota
)
func price() int { return Second }";
        assert!(read("pricing.go", src, (6, 6)).is_empty());
    }

    #[test]
    fn returned_method_is_resolved_after_guard_clauses() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pricing.py");
        let src = format!(
            "class Price:
    def total(self, units):
        if units < 0: return 0
        if units > 20: return 20
        units += 1
        return self.adjust(units)

    def adjust(self, units):
{}        return units
",
            "        units += 1\n".repeat(14)
        );
        std::fs::write(&path, src).unwrap();
        let got = supporting_context(&path, (2, 6), false, None, true);
        assert!(got.iter().any(|r| r.lines.0 == 8), "{got:?}");
    }

    #[test]
    fn go_grouped_constants_skip_shadowed_names() {
        let src = "package pricing
const (
    MaxCost = 9
    Base = 2
)
func cost() int {
    Base := 5
    return MaxCost+Base
}";
        let got = read("pricing.go", src, (6, 9));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].lines, (3, 3));
    }

    #[test]
    fn large_interfaces_do_not_include_unrelated_fields() {
        let src = format!(
            "export interface Settings {{\n{}    count: number;\n}}\nexport function count(s: Settings) {{ return s.count; }}",
            (0..30).map(|i| format!("    name{i}: string;\n")).collect::<String>()
        );
        let got = read("settings.ts", &src, (34, 34));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].code, "export interface Settings ...");
        assert_eq!(got[0].lines, (1, 1));
    }

    #[test]
    fn skip_duplicate_declarations_and_tests() {
        let src = "fn helper() {}
fn helper() {}
#[test]
fn check() {}
fn run() { helper(); check(); }";
        assert!(read("entry.rs", src, (5, 5)).is_empty());
        assert!(read("entry.rs", src, (5, 8)).is_empty());
    }

    #[test]
    fn show_only_headers_for_large_delegates_and_lookup_tables() {
        let src = format!(
            "const DATA: &str = \"{}\";\nfn load() -> &str {{\n{}    DATA\n}}\nfn read() -> &str {{ load().trim_start_matches(DATA) }}",
            "x".repeat(5000), "    // loading\n".repeat(100)
        );
        let got = read("data.rs", &src, (105, 105));
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].code, "const DATA: &str = ...");
        assert_eq!(got[1].code, "fn load() -> &str ...");
        assert_eq!(got[1].lines, (2, 2));
    }
}
