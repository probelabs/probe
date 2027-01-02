//! Resolve qualified methods by walking forward from the requested class.
//! The lexical pool nominates the owner. Intermediate source files need not
//! contain query terms, but each must be an admitted, unambiguous import.
pub(super) mod binding;
mod dispatch;
mod owners;
use super::{
    bindings::unparenthesize,
    qualified::{owner, Member},
    related::{
        self,
        commonjs::{named, single},
    },
    retrieval,
    support::{self, text, unwrap_declaration, Binding},
    *,
};
use crate::language::extensions::{declaration_stub, grammar};
use crate::models::OwnerResolution;
pub(super) use dispatch::add_parent;
pub(in crate::search) use owners::possible_class;

#[derive(Default)]
pub(super) struct Resolution {
    pub verified: bool,
    pub detail: Option<OwnerResolution>,
    pub headers: Vec<SearchResult>,
}

pub(super) fn language(path: &Path) -> Option<bool> {
    if declaration_stub(path) {
        return None;
    }
    match grammar(path.extension()?.to_str()?) {
        "py" => Some(true),
        "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" => Some(false),
        _ => None,
    }
}

fn classes<'a>(root: Node<'a>) -> impl Iterator<Item = Node<'a>> {
    named(root).filter_map(|outer| {
        let item = unwrap_declaration(outer);
        matches!(
            item.kind(),
            "class_definition" | "class_declaration" | "class"
        )
        .then_some(item)
    })
}

fn class_name<'a>(class: Node, src: &'a str) -> Option<&'a str> {
    Some(text(class.child_by_field_name("name")?, src))
}

fn base_node(class: Node) -> Option<Node> {
    let bases = class
        .child_by_field_name("superclasses")
        .or_else(|| named(class).find(|n| n.kind() == "class_heritage"))?;
    let parent = single(named(bases).filter(|n| !n.is_extra() && n.kind() != "implements_clause"))?;
    let parent = if parent.kind() == "extends_clause" {
        single(named(parent).filter(|n| n.kind() != "type_arguments"))?
    } else {
        parent
    };
    // Only follow a bare generic base. Reject custom subscription hooks below.
    let parent = if parent.kind() == "subscript" {
        parent.child_by_field_name("value")?
    } else {
        parent
    };
    Some(parent)
}

fn base<'a>(class: Node, src: &'a str) -> Option<&'a str> {
    let parent = base_node(class)?;
    matches!(parent.kind(), "identifier" | "type_identifier").then(|| text(parent, src))
}

fn exported(class: Node, symbol: &str) -> bool {
    let Some(parent) = class.parent().filter(|n| n.kind() == "export_statement") else {
        return false;
    };
    let default = parent
        .children(&mut parent.walk())
        .any(|n| n.kind() == "default");
    default == (symbol == "default")
}

// Re-exporting a class or storing a constructor is common. Follow simple
// aliases so a write through another name still prevents a proof.
fn alias<'a>(node: Node, src: &'a str) -> Option<(&'a str, &'a str)> {
    let (lhs, rhs) = match node.kind() {
        "variable_declarator" => ("name", "value"),
        "assignment" | "assignment_expression" => ("left", "right"),
        _ => return None,
    };
    let v = unparenthesize(node.child_by_field_name(rhs)?)?;
    let a = node.child_by_field_name(lhs)?;
    let base = match v.kind() {
        "identifier" => v,
        // The inner assignment is visited separately. Link A to B in
        // A = B = Owner without walking the whole chain for each target.
        "assignment" | "assignment_expression" => v.child_by_field_name("left")?,
        "member_expression" if text(v.child_by_field_name("property")?, src) == "prototype" => {
            v.child_by_field_name("object")?
        }
        _ => return None,
    };
    (a.kind() == "identifier" && base.kind() == "identifier")
        .then(|| (text(base, src), text(a, src)))
}

fn write_receiver<'a>(node: Node, src: &'a str, method: &str, inherited: bool) -> Option<&'a str> {
    let callee = text(node.child_by_field_name("function")?, src);
    let args = node.child_by_field_name("arguments")?;
    let receiver = text(unparenthesize(args.named_child(0)?)?, src);
    // Mutating a field or collection element is not a direct write to
    // its owner. JavaScript prototype writes do affect instance methods.
    let target = receiver.strip_suffix(".prototype").unwrap_or(receiver);
    match callee {
        "Object.assign" | "Object.defineProperties" => Some(target),
        // Changing the prototype affects inherited lookup, but an own
        // method remains callable and should stay visible in direct searches.
        "Object.setPrototypeOf" | "Reflect.setPrototypeOf" if inherited => Some(target),
        "setattr"
        | "delattr"
        | "Object.defineProperty"
        | "Reflect.defineProperty"
        | "Reflect.set"
        | "Reflect.deleteProperty" => {
            let key = args.named_child(1)?;
            // Computed keys or escapes are unresolved.
            (key.kind() != "string"
                || text(key, src).contains('\\')
                || text(key, src).trim_matches(['\'', '"']) == method)
                .then_some(target)
        }
        _ => None,
    }
}

fn symbol_read(node: Node, src: &str) -> bool {
    let call = |n: Node| {
        n.parent().is_some_and(|p| {
            p.kind() == "call_expression" && p.child_by_field_name("function") == Some(n)
        })
    };
    call(node)
        || node.parent().is_some_and(|p| {
            p.kind() == "member_expression"
                && ((text(p, src) == "Symbol.for" && call(p))
                    || symbol_property(p, src)
                        && p.parent().is_some_and(|q| {
                            matches!(
                                q.kind(),
                                "binary_expression"
                                    | "subscript_expression"
                                    | "computed_property_name"
                            )
                        }))
        })
}

fn symbol_property(n: Node, src: &str) -> bool {
    matches!(
        text(n, src),
        "Symbol.iterator"
            | "Symbol.asyncIterator"
            | "Symbol.dispose"
            | "Symbol.asyncDispose"
            | "Symbol.toStringTag"
    )
}

// A Symbol key is disjoint from a string method name. Recognize simple
// module constants and standard Symbol fallbacks for declaration previews
// only. This does not establish a runtime binding or relax dispatch checks.
fn symbol_key(root: Node, key: Node, src: &str) -> bool {
    let Some(id) = single(named(key)) else {
        return false;
    };
    let name = text(id, src);
    let mut shadowed = false;
    let mut bindings = 0;
    support::visit_module_bindings(root, src, |id, _| {
        shadowed |= id == "Symbol";
        bindings += usize::from(id == name);
    });
    if shadowed {
        return false;
    }
    // A well-known symbol can also appear directly as the computed key.
    // The caller still rejects assignments to Symbol and nonstandard uses.
    if id.kind() == "member_expression" {
        return symbol_property(id, src);
    }
    if id.kind() != "identifier" || bindings != 1 {
        return false;
    }
    let Some(mut value) = named(root)
        .take_while(|n| n.end_byte() < key.start_byte())
        .map(unwrap_declaration)
        .find(|n| {
            n.kind() == "variable_declarator"
                && n.parent()
                    .and_then(|d| d.child(0))
                    .is_some_and(|k| k.kind() == "const")
                && n.child_by_field_name("name")
                    .is_some_and(|k| text(k, src) == name)
        })
        .and_then(|n| n.child_by_field_name("value"))
    else {
        return false;
    };
    if value.kind() == "as_expression" {
        value = value.named_child(0).unwrap_or(value);
    }
    if value.kind() == "binary_expression"
        && value
            .child_by_field_name("operator")
            .is_some_and(|op| matches!(op.kind(), "||" | "??"))
        && value
            .child_by_field_name("left")
            .is_some_and(|left| symbol_property(left, src))
    {
        value = value.child_by_field_name("right").unwrap_or(value);
    }
    value.kind() == "call_expression"
        && value
            .child_by_field_name("function")
            .is_some_and(|f| matches!(text(f, src), "Symbol" | "Symbol.for"))
}

// A callback may register additional methods using dynamic keys. Never
// resolve a call through such a receiver. For a declaration preview only,
// distinguish this case from an explicit replacement of the named method.
fn registers_method(
    root: Node,
    assignment: Node,
    target: Node,
    src: &str,
    owner: &str,
) -> Option<()> {
    if assignment.kind() != "assignment_expression"
        || target.kind() != "subscript_expression"
        || !matches!(
            assignment.child_by_field_name("right")?.kind(),
            "function_expression" | "arrow_function"
        )
    {
        return None;
    }
    let key = target.child_by_field_name("index")?;
    let input = match key.kind() {
        "identifier" => key,
        "member_expression" => key.child_by_field_name("object")?,
        "subscript_expression" if key.child_by_field_name("index")?.kind() == "number" => {
            key.child_by_field_name("object")?
        }
        _ => return None,
    };
    if input.kind() != "identifier" {
        return None;
    }
    // Require a simple callback with only this assignment. In particular,
    // no local binding or earlier write may supply a fixed method name.
    let callback = match assignment.parent()? {
        statement if statement.kind() == "expression_statement" => {
            let block = statement.parent()?;
            if block.kind() != "statement_block"
                || single(named(block).filter(|n| !n.is_extra()))? != statement
            {
                return None;
            }
            block.parent()?
        }
        arrow => arrow,
    };
    if !matches!(callback.kind(), "function_expression" | "arrow_function")
        || callback.parent()?.kind() != "arguments"
        || callback.has_error()
    {
        return None;
    }
    let parameter = callback
        .child_by_field_name("parameter")
        .or_else(|| single(named(callback.child_by_field_name("parameters")?)))?;
    if parameter.child_by_field_name("value").is_some()
        || arguments::simple_name(parameter, src)? != text(input, src)
    {
        return None;
    }
    let receiver = target.child_by_field_name("object")?;
    let prototype = |v: Node| {
        v.kind() == "member_expression" && text(v, src).strip_suffix(".prototype") == Some(owner)
    };
    if prototype(receiver) {
        return Some(());
    }
    if receiver.kind() != "identifier" {
        return None;
    }
    named(root)
        .take_while(|n| n.end_byte() <= callback.start_byte())
        .filter(|n| {
            n.kind() == "lexical_declaration" && n.child(0).is_some_and(|k| k.kind() == "const")
        })
        .flat_map(named)
        .any(|decl| {
            decl.child_by_field_name("name")
                .is_some_and(|v| text(v, src) == text(receiver, src))
                && decl.child_by_field_name("value").is_some_and(prototype)
        })
        .then_some(())
}

// A read such as self.process(x) is not an override. Check write targets
// both in the class (including constructors) and after its declaration.
fn masks(
    root: Node,
    class: Node,
    src: &str,
    method: &str,
    owner: &str,
    direct: Option<&Candidate>,
    preview: bool,
) -> bool {
    // The importer can patch the base without touching the defining module.
    let inherited = direct.is_none();
    let parent = inherited.then(|| base(class, src)).flatten();
    let mut direct_aliases = HashSet::new();
    let mut bindings = HashMap::<_, Vec<_>>::new();
    let mut writes = HashSet::new();
    let mut global_writes = HashSet::new();
    let mut computed = 0;
    let mut symbol_override = false;
    let mut registrations = 0;
    let mut instance_write = false;
    let mut literal_key = false;
    let mut todo = vec![(root, false, false, true)];
    while let Some((n, within, local, module)) = todo.pop() {
        // An installer may receive a list with the very name we seek.
        // Check string keys regardless of traversal order or list aliasing.
        if preview && matches!(n.kind(), "string" | "template_string") {
            let key = text(n, src).trim_matches(['\'', '"', '`']);
            // Escapes can spell a key without its literal source text.
            // Abstain if the prefix before the first escape still matches.
            literal_key |= key == method
                || key.split_once('\\').is_some_and(|(prefix, escape)| {
                    // A control character cannot be part of an identifier.
                    method.starts_with(prefix)
                        && !escape.starts_with(['n', 't', 'r', 'f', 'b', 'v', '\\', '\'', '"'])
                });
        }
        // A local function, alias or assignment can replace Symbol or
        // Symbol.for. Allow only reads of standard keys and direct calls.
        if preview && !symbol_override {
            symbol_override = match n.kind() {
                "identifier"
                | "type_identifier"
                | "property_identifier"
                | "shorthand_property_identifier_pattern" => {
                    let id = text(n, src);
                    // Escaped identifiers can hide a binding or reference.
                    id.contains('\\') || id == "Symbol" && !symbol_read(n, src)
                }
                _ => false,
            };
        }
        let within = within || n == class;
        let later = !local && !within && n.start_byte() >= class.end_byte();
        // In Python, only later bindings in this class namespace can
        // replace the method. An earlier import or nested class cannot.
        let binds_member = || {
            within
                && !local
                && class.kind() == "class_definition"
                && direct.is_none_or(|d| n.start_position().row >= d.lines.1)
                && std::iter::successors(n.parent(), |p| p.parent())
                    .find(|p| p.kind() == "class_definition")
                    == Some(class)
        };
        if matches!(n.kind(), "class_definition" | "function_definition")
            && binds_member()
            && class_name(n, src) == Some(method)
            && direct.is_some()
        {
            return true;
        }
        if later
            && matches!(
                n.kind(),
                "function_definition"
                    | "class_definition"
                    | "class_declaration"
                    | "function_declaration"
            )
            && class_name(n, src) == Some(owner)
        {
            return true;
        }
        let local = local
            || matches!(
                n.kind(),
                "function_definition" | "method_definition" | "arrow_function"
            );
        if let Some((source, name)) = alias(n, src) {
            // Only join names across module bindings. Two independent
            // methods can both have a local variable called "cls".
            if module {
                bindings.entry(source).or_default().push(name);
            } else if source == owner || Some(source) == parent {
                direct_aliases.insert(name);
            } else if preview && matches!(source, "globalThis" | "global" | "window" | "self") {
                symbol_override = true;
            }
        }
        if matches!(n.kind(), "call" | "call_expression") {
            if preview && n.kind() == "call_expression" {
                global_writes.extend(write_receiver(n, src, "Symbol", false));
            }
            if let Some(receiver) = write_receiver(n, src, method, direct.is_none()) {
                if within && matches!(receiver, "this" | "self" | "cls") {
                    return true;
                }
                writes.insert(receiver);
            }
        }
        let target = match n.kind() {
            "assignment"
            | "assignment_expression"
            | "augmented_assignment"
            | "augmented_assignment_expression" => n.child_by_field_name("left"),
            // Arrow-function fields can be the selected declaration itself.
            // Other fields with the same key still block ownership.
            "public_field_definition" | "field_definition"
                if within
                    && direct.is_some_and(|d| {
                        n.child_by_field_name("value").is_some_and(|v| {
                            matches!(v.kind(), "arrow_function" | "function_expression")
                                && (support::range(n) == d.lines || support::range(v) == d.lines)
                        })
                    }) =>
            {
                None
            }
            "public_field_definition" | "field_definition" if within => n
                .child_by_field_name("name")
                .or_else(|| n.child_by_field_name("property")),
            "delete_statement" => Some(n),
            "update_expression" => n.child_by_field_name("argument"),
            "unary_expression" if n.child(0).is_some_and(|op| op.kind() == "delete") => {
                n.child_by_field_name("argument")
            }
            "wildcard_import" if later => return true,
            "for_statement" | "for_in_statement" if later || binds_member() => {
                n.child_by_field_name("left")
            }
            "named_expression" if later || binds_member() => n.child_by_field_name("name"),
            "as_pattern" if later || binds_member() => n.child_by_field_name("alias"),
            "aliased_import" if later => n.child_by_field_name("alias"),
            "case_pattern" if (later || binds_member()) && n.named_child_count() == 1 => n
                .named_child(0)
                .filter(|name| name.kind() == "dotted_name" && name.named_child_count() == 1),
            "import_from_statement" | "import_statement" if later || binds_member() => {
                // In Python, importing a.b binds a unless an alias is given.
                // A class-body import can replace the method itself.
                let target = if later { owner } else { method };
                if n.children_by_field_name("name", &mut n.walk()).any(|id| {
                    text(id.child_by_field_name("alias").unwrap_or(id), src)
                        .split('.')
                        .next()
                        == Some(target)
                }) {
                    return true;
                }
                None
            }
            // Computed class members can replace a method. A computed
            // key in a local object literal belongs to that object instead.
            "computed_property_name"
                if within
                    && n.parent().and_then(|p| p.parent()).is_some_and(|body| {
                        body.kind() == "class_body" && body.parent() == Some(class)
                    }) =>
            {
                // A class can expose several standard symbol protocols.
                // Each key must be disjoint and checking keys scans bindings.
                if !preview || computed >= 4 || !symbol_key(root, n, src) {
                    return true;
                }
                computed += 1;
                None
            }
            // TypeScript constructor parameter properties create instance
            // fields even with no assignment in the constructor body.
            "required_parameter" | "optional_parameter"
                if within
                    && n.children(&mut n.walk()).any(|child| {
                        matches!(child.kind(), "accessibility_modifier" | "readonly")
                    }) =>
            {
                n.child_by_field_name("pattern")
            }
            "method_definition" if within => {
                if let Some(key) = n
                    .child_by_field_name("name")
                    .filter(|k| k.kind() == "string")
                {
                    let literal = text(key, src);
                    if literal.contains('\\') || literal.trim_matches(['\'', '"']) == method {
                        return true;
                    }
                }
                None
            }
            "identifier"
                if inherited
                    && within
                    && matches!(
                        text(n, src),
                        "__getattr__" | "__getattribute__" | "__class_getitem__"
                    ) =>
            {
                return true
            }
            _ => None,
        };
        if let Some(target) = target {
            // A computed global write can replace the constructor without
            // a module binding. Merely reading another key is harmless.
            if preview && target.kind() == "subscript_expression" {
                if let Some(base) = target
                    .child_by_field_name("object")
                    .and_then(unparenthesize)
                {
                    global_writes.insert(text(base, src));
                }
            }
            // In Python a del statement can have multiple targets. The
            // statement text starts with "del", not the receiver's name.
            if matches!(
                target.kind(),
                "delete_statement" | "attribute" | "pattern_list" | "tuple_pattern"
            ) {
                let mut targets = vec![target];
                while let Some(t) = targets.pop() {
                    match t.kind() {
                        "attribute"
                            if t.child_by_field_name("attribute")
                                .is_some_and(|key| text(key, src) == method) =>
                        {
                            if let Some(base) =
                                t.child_by_field_name("object").and_then(unparenthesize)
                            {
                                writes.insert(text(base, src));
                            }
                        }
                        "delete_statement"
                        | "expression_list"
                        | "pattern_list"
                        | "tuple_pattern"
                        | "tuple"
                        | "list"
                        | "parenthesized_expression" => targets.extend(named(t)),
                        _ => {}
                    }
                }
            }
            let lhs = text(target, src);
            let word = |id: &str| {
                lhs.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '$')
                    .any(|w| w == id)
            };
            if later
                && ((n.kind() == "delete_statement" && word(owner))
                    || support::assignment_targets(target).any(|id| text(id, src) == owner))
            {
                return true;
            }
            // Deleting a different, statically named property leaves this
            // declaration intact. Computed keys, escapes and prototype
            // replacement remain inconclusive, even for previews.
            let other_delete = preview
                && n.kind() == "unary_expression"
                && target.kind() == "member_expression"
                && target.child_by_field_name("object").is_some_and(|object| {
                    text(object, src).strip_suffix(".prototype") == Some(owner)
                })
                && target.child_by_field_name("property").is_some_and(|field| {
                    let key = text(field, src);
                    field.kind() == "property_identifier" && !key.contains('\\') && key != method
                });
            let registration = preview
                && direct.is_some()
                && !within
                && registrations < 4
                && registers_method(root, n, target, src, owner).is_some();
            if registration {
                registrations += 1;
            }
            if !other_delete
                && !registration
                && (word(method) || word("prototype") || lhs.contains('['))
            {
                if let Some(name) = lhs.split(['.', '[']).next().filter(|name| *name != lhs) {
                    writes.insert(name.trim());
                }
                if !within && (word(owner) || parent.is_some_and(word)) {
                    return true;
                }
            }
            if within
                && target
                    .child_by_field_name("attribute")
                    .or_else(|| target.child_by_field_name("property"))
                    .map_or_else(|| word(method), |field| text(field, src) == method)
            {
                // A function-local variable and a field on a nested value
                // are distinct from a class or receiver attribute.
                let nested = target.child_by_field_name("object").is_some_and(|obj| {
                    matches!(obj.kind(), "attribute" | "member_expression") && !word("prototype")
                });
                if !nested
                    && !(local
                        && !matches!(n.kind(), "required_parameter" | "optional_parameter")
                        && matches!(
                            target.kind(),
                            "identifier" | "pattern_list" | "tuple_pattern"
                        ))
                {
                    return true;
                }
            } else if within
                && target.kind() == "subscript_expression"
                && target
                    .child_by_field_name("object")
                    .and_then(unparenthesize)
                    .is_some_and(|base| base.kind() == "this")
            {
                // An instance can acquire arbitrary options by key. This
                // blocks dispatch, but a direct prototype declaration is
                // still useful as an explicitly unverified candidate.
                if !(preview
                    && direct.is_some()
                    && n.kind() == "assignment_expression"
                    && target
                        .child_by_field_name("index")
                        .is_some_and(|key| key.kind() == "identifier"))
                {
                    return true;
                }
                instance_write = true;
            }
        }
        let module = module
            && (n == root
                || matches!(
                    n.kind(),
                    "assignment"
                        | "assignment_expression"
                        | "expression_statement"
                        | "parenthesized_expression"
                        | "variable_declaration"
                        | "variable_declarator"
                        | "lexical_declaration"
                        | "export_statement"
                ));
        todo.extend(named(n).map(|child| (child, within, local, module)));
    }
    // A write can travel through several aliases, in either source order.
    // Walk each binding once, even when assignments form a cycle.
    let changed = |names: &[&str], writes: &HashSet<&str>| {
        if writes.is_empty() {
            return false;
        }
        let mut pending = names.to_vec();
        let mut seen = HashSet::new();
        while let Some(id) = pending.pop() {
            if writes.contains(id) {
                return true;
            }
            if seen.insert(id) {
                if let Some(aliases) = bindings.get(id) {
                    pending.extend(aliases.iter().copied());
                }
            }
        }
        false
    };
    (literal_key && (registrations != 0 || instance_write))
        || !direct_aliases.is_disjoint(&writes)
        || changed(&[owner], &writes)
        || parent.is_some_and(|p| changed(&[p], &writes))
        || (computed > 0
            && (symbol_override
                || changed(&["globalThis", "global", "window", "self"], &global_writes)))
}

pub(in crate::search) fn concrete(body: Node, src: &str) -> bool {
    named(body).any(|stmt| {
        let inner = unwrap_declaration(stmt);
        !stmt.is_extra()
            && !matches!(
                inner.kind(),
                "pass_statement" | "ellipsis" | "string" | "comment" | "empty_statement"
            )
            && !text(inner, src).starts_with("raise NotImplementedError")
    })
}

// Qualified lookup starts at the named class. A super call starts the
// same walk one class later, even when the caller overrides this method.
// Let the consumer select a ranked declaration or read the AST directly.
fn follow<T>(
    after: Option<&Candidate>,
    member: &Member<'_>,
    start: &Path,
    headers: &mut Vec<SearchResult>,
    allowed: &HashSet<PathBuf>,
    choose: impl FnOnce(&Path, Node, Node, &str, &tree_sitter::Tree) -> Option<T>,
) -> Option<(Option<T>, OwnerResolution)> {
    let mut path = start.to_owned();
    let mut symbol = member.scope.to_owned();
    let mut chain = vec![];
    let mut seen = HashSet::new();
    let mut imported = false;
    let mut commonjs = false;
    // Bound I/O even when a generated hierarchy spans many modules.
    while chain.len() < 8 {
        if !allowed.contains(&path)
            || !related::direct_path(start, &path)
            || is_test_file(&path)
            || !seen.insert((path.clone(), symbol.clone()))
        {
            return None;
        }
        let python = language(&path)?;
        let (src, tree) = related::parse(&path)?;
        let root = tree.root_node();
        if root.has_error()
            || named(root).any(|n| {
                n.kind() == "import_from_statement"
                    && named(n).any(|c| c.kind() == "wildcard_import")
            })
        {
            return None;
        }
        let class = single(classes(root).filter(|c| {
            if imported && !python && symbol == "default" {
                exported(*c, &symbol)
            } else {
                class_name(*c, &src) == Some(&symbol)
            }
        }))?;
        if commonjs {
            if !related::commonjs::exports_class(root, &src, &symbol) {
                return None;
            }
        } else if imported && !python && !exported(class, &symbol) {
            return None;
        }
        if class.parent()?.kind() == "decorated_definition"
            || named(class).any(|n| n.kind() == "decorator")
        {
            return None;
        }
        let name = class_name(class, &src)?;
        let bindings = support::module_bindings(root, &src);
        if bindings.contains_key(name)
            || named(root).any(|n| {
                let item = unwrap_declaration(n);
                item != class && class_name(item, &src) == Some(name)
            })
        {
            return None;
        }
        // Python and JS evaluate a local base when the class is defined.
        // Reject forward references, including cycles at the winning class.
        if let Some(parent) = base(class, &src) {
            if classes(root).any(|c| {
                class_name(c, &src) == Some(parent) && c.start_byte() >= class.start_byte()
            }) {
                return None;
            }
        }
        chain.push(name.to_owned());
        let body = class.child_by_field_name("body")?;
        if masks(root, class, &src, member.name, name, None, false) {
            return None;
        }
        let skip = chain.len() == 1 && after.is_some();
        if let Some(caller) = after {
            if skip && (caller.owner_range != support::range(class) || caller.snapshot()?.0 != src)
                || !dispatch::stable(root, class, &src, name)
            {
                return None;
            }
        }
        let mut method = None;
        let mut declared = false;
        for statement in named(body) {
            let item = unwrap_declaration(statement);
            if class_name(item, &src) != Some(member.name) {
                continue;
            }
            if after.is_some() && declared {
                return None;
            }
            declared = true;
            if !matches!(item.kind(), "function_definition" | "method_definition") {
                return None;
            }
            if item
                .child_by_field_name("body")
                .is_some_and(|b| concrete(b, &src))
            {
                if method.replace(statement).is_some() {
                    return None;
                }
            }
        }
        if declared && !skip {
            if chain.len() < 2 {
                return None;
            }
            let target = method?;
            let index = choose(&path, class, target, &src, &tree)?;
            return Some((Some(index), OwnerResolution::Inherited { chain }));
        }
        if let Some(hit) = header(&path, class, &src) {
            headers.push(hit);
        }
        commonjs = false;
        if let Some(expr) = base_node(class).filter(|n| n.kind() == "member_expression") {
            let edge = related::commonjs::base_import(&path, allowed, root, &src, expr)?;
            path = edge.file;
            symbol = edge.symbol;
            commonjs = true;
            imported = false;
            continue;
        }
        let parent = base(class, &src)?;
        let local = classes(root).any(|c| class_name(c, &src) == Some(parent));
        if local {
            if bindings.contains_key(parent) {
                return None;
            }
            symbol = parent.to_owned();
            imported = false;
            continue;
        }
        if bindings.get(parent) == Some(&Binding::Shadowed) {
            return None;
        }
        let external = || {
            Some((
                None,
                OwnerResolution::UnresolvedBase {
                    owner: member.scope.to_owned(),
                    base: parent.to_owned(),
                },
            ))
        };
        if bindings.get(parent) != Some(&Binding::Import) {
            return external();
        }
        let Some(edge) = single(
            related::resolve(&path, allowed, root, &src)
                .into_iter()
                .filter(|i| i.local == parent),
        ) else {
            return external();
        };
        if edge.symbol == "*" || language(&edge.file) != Some(python) {
            return None;
        }
        path = edge.file;
        symbol = edge.symbol;
        imported = true;
    }
    None
}

// A bare lookup requires an immediate member of an unshadowed class.
// Nested declarations, factories and conditional bindings do not suffice.
fn declares_member(root: Node, class: Node, src: &str, member: &Member<'_>, d: &Candidate) -> bool {
    if class
        .parent()
        .is_some_and(|p| p.kind() == "decorated_definition")
        || named(class).any(|n| n.kind() == "decorator")
    {
        return false;
    }
    unshadowed(root, class, src, member) && immediate(class, d)
}

fn unshadowed(root: Node, class: Node, src: &str, member: &Member<'_>) -> bool {
    let mut shadowed = false;
    support::visit_module_bindings_after(root, src, class.end_byte(), |id, _| {
        shadowed |= id == member.scope
    });
    !shadowed
}

fn immediate(class: Node, d: &Candidate) -> bool {
    let Some(body) = class.child_by_field_name("body") else {
        return false;
    };
    named(body).any(|item| {
        let node = unwrap_declaration(item);
        let (lo, hi) = support::range(item);
        lo <= d.lines.0
            && hi >= d.lines.1
            && matches!(
                node.kind(),
                "function_definition"
                    | "method_definition"
                    | "field_definition"
                    | "public_field_definition"
            )
    })
}

pub(in crate::search) fn needs_binding_check(path: &Path) -> bool {
    use crate::language::extensions::{JAVASCRIPT, PYTHON, TYPESCRIPT};
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            PYTHON.contains(&ext) || JAVASCRIPT.contains(&ext) || TYPESCRIPT.contains(&ext)
        })
}

pub(super) fn possible_member(d: &Candidate, member: &Member<'_>) -> bool {
    let Some((src, tree)) = d.snapshot() else {
        return false;
    };
    let root = tree.root_node();
    if !needs_binding_check(&d.path) {
        return true;
    }
    let Some(class) = single(classes(root).filter(|c| class_name(*c, src) == Some(member.scope)))
    else {
        return false;
    };
    support::range(class) == d.owner_range
        && declares_member(root, class, src, member, d)
        && !masks(root, class, src, member.name, member.scope, Some(d), true)
}

// An explicit pair can show the source of a decorated class or a method
// under Python's typing guard. Neither proves which object is used at runtime.
pub(super) fn listed_member(d: &Candidate, member: &Member<'_>) -> bool {
    if language(&d.path) != Some(true) {
        return possible_member(d, member);
    }
    let Some((src, tree)) = d.snapshot() else {
        return false;
    };
    let root = tree.root_node();
    let Some(class) = single(classes(root).filter(|c| class_name(*c, src) == Some(member.scope)))
    else {
        return false;
    };
    let Some(body) = class.child_by_field_name("body") else {
        return false;
    };
    let matches = |item: Node| {
        let node = unwrap_declaration(item);
        node.kind() == "function_definition"
            && class_name(node, src) == Some(member.name)
            && support::range(item) == d.lines
            && text(item, src) == d.code
    };
    !root.has_error()
        && support::range(class) == d.owner_range
        && unshadowed(root, class, src, member)
        && named(body).any(|item| {
            matches(item)
                || (item.kind() == "if_statement"
                    && item
                        .child_by_field_name("condition")
                        .is_some_and(|c| text(c, src) == "not TYPE_CHECKING")
                    && item
                        .child_by_field_name("consequence")
                        .is_some_and(|block| named(block).any(matches)))
        })
        && !masks(root, class, src, member.name, member.scope, Some(d), false)
}

pub(super) fn direct_member(
    d: &Candidate,
    member: &Member<'_>,
    bare: bool,
    unique_class: impl FnOnce() -> bool,
) -> bool {
    if !needs_binding_check(&d.path) {
        return true;
    }
    if declaration_stub(&d.path) {
        return false;
    }
    // A direct declaration may also be replaced after the class body.
    let Some((src, tree)) = related::parse(&d.path) else {
        return false;
    };
    let root = tree.root_node();
    let mut local = classes(root).filter(|class| class_name(*class, &src) == Some(member.scope));
    let class = local.next();
    if bare && !class.is_some_and(|c| declares_member(root, c, &src, member, d)) {
        return false;
    }
    if let Some(class) = class {
        if local.next().is_some()
            || support::range(class) != d.owner_range
            || !unique_class()
            || masks(root, class, &src, member.name, member.scope, Some(d), false)
        {
            return false;
        }
    }
    true
}

pub(super) fn resolve(
    docs: &mut Vec<Candidate>,
    member: &Member<'_>,
    pool: &[&EarlyRankResult],
    allowed: &HashSet<PathBuf>,
    bare: bool,
    class_files: &HashSet<PathBuf>,
) -> Resolution {
    let namesake = |d: &Candidate| !d.test && d.name.trim_start_matches('.') == member.name;
    let source = || {
        let eligible = |path: &Path| {
            needs_binding_check(path)
                && !declaration_stub(path)
                && !is_test_file(path)
                && allowed.contains(path)
        };
        // Include rival classes even if their file never matched a query
        // term. A header can veto uniqueness, but cannot introduce a new
        // result. The owning class and method still require local AST checks.
        if !class_files.is_empty() {
            let only = owners::unique(class_files.iter().filter(|p| eligible(p)), member.scope)?;
            return pool
                .iter()
                .find(|f| f.path == only)
                .map(|f| f.path.as_path());
        }
        // Backends without full-source markers keep the bounded scan.
        let files: Vec<_> = pool
            .iter()
            .copied()
            .filter(|file| eligible(&file.path))
            .collect();
        retrieval::class_source(&files, member.scope)
    };
    let mut direct = docs
        .iter()
        .enumerate()
        .filter(|(_, d)| namesake(d) && owner(d) == member.scope);
    if let Some((i, d)) = direct.next() {
        if d.ambiguous || direct.next().is_some() || (bare && d.lexical_owner) {
            return Resolution::default();
        }
        if !direct_member(d, member, bare, || source() == Some(d.path.as_path())) {
            return Resolution::default();
        }
        docs[..=i].rotate_right(1);
        return Resolution {
            verified: true,
            ..Default::default()
        };
    }
    if !docs
        .iter()
        .any(|d| namesake(d) && !d.owner.is_empty() && language(&d.path).is_some())
    {
        return Resolution::default();
    }
    let mut headers = vec![];
    let Some((winner, detail)) = source().and_then(|file| {
        follow(
            None,
            member,
            file,
            &mut headers,
            allowed,
            |path, class, target, src, _| {
                let name = class_name(class, src)?;
                let (index, _) = single(docs.iter().enumerate().filter(|(_, d)| {
                    !d.test
                        && d.eligible
                        && !d.lexical_owner
                        && d.path.as_path() == path
                        && owner(d) == name
                        && d.name == member.name
                        && d.owner_range == support::range(class)
                        && d.lines == support::range(target)
                        && d.code == text(target, src)
                }))?;
                Some(index)
            },
        )
    }) else {
        return Resolution::default();
    };
    if let Some(index) = winner {
        docs[..=index].rotate_right(1);
        // Don't let unrelated namesakes nominate their callees or displace
        // supporting code. Leave the underlying lexical/session cache intact.
        let chosen = (docs[0].path.clone(), docs[0].lines);
        docs.retain(|d| !namesake(d) || (d.path == chosen.0 && d.lines == chosen.1));
    } else if let Some(index) = docs.iter().position(|d| namesake(d) && d.eligible) {
        // A caller on the requested class may outscore all possible methods.
        // Attach the missing base to a candidate with the requested name.
        // Keep the alternatives and their existing order.
        docs[..=index].rotate_right(1);
    } else {
        return Resolution::default();
    }
    Resolution {
        verified: winner.is_some(),
        detail: Some(detail),
        headers,
    }
}

// Preserve exact source coordinates without repeating a class body or
// claiming that a header is a call. Multiline headers need a separate read.
fn header(path: &Path, class: Node, src: &str) -> Option<SearchResult> {
    let row = class.start_position().row;
    let line = src.split('\n').nth(row)?.trim_end_matches('\r');
    let body = class.child_by_field_name("body")?;
    if line.len() > 240
        || body.start_position().row == row
            && !(body.kind() == "class_body" && line.trim_end().ends_with('{'))
    {
        return None;
    }
    if !line.trim_end().ends_with([':', '{']) {
        return None;
    }
    Some(SearchResult {
        file: path.to_string_lossy().into_owned(),
        lines: (row + 1, row + 1),
        code: line.to_owned(),
        node_type: class.kind().to_owned(),
        context_role: Some(ContextRole::Related),
        ..Default::default()
    })
}

// When a pair replaces a broad lexical page, retain the declaration
// that identifies the receiver and its bases. No base lookup is implied.
pub(super) fn declaring_class(method: &Candidate) -> Option<SearchResult> {
    method.with_body(|body, src| {
        let class = std::iter::successors(body.parent(), |n| n.parent()).find(|n| {
            matches!(n.kind(), "class_definition" | "class_declaration" | "class")
                && support::range(*n) == method.owner_range
                && class_name(*n, src) == Some(owner(method))
        })?;
        header(&method.path, class, src)
    })
}

pub(super) fn append_headers(
    out: &mut Vec<SearchResult>,
    headers: Vec<SearchResult>,
    options: &SearchOptions<'_>,
) {
    for hit in headers {
        if out.len() >= options.max_results.unwrap_or(usize::MAX)
            || !fits_page(out, None, &hit.code, options)
        {
            break;
        }
        if !out
            .iter()
            .any(|r| r.file == hit.file && r.lines.0 <= hit.lines.0 && r.lines.1 >= hit.lines.1)
        {
            out.push(hit);
        }
    }
}

// A visible Child.method call and an excerpt headed "In Parent" can
// look contradictory. Show the actual class declaration as related
// source, without asserting dispatch or changing method resolution.
pub(super) fn receiver_header(
    caller: &Candidate,
    receiver: &str,
    method: &Candidate,
    allowed: &HashSet<PathBuf>,
) -> Option<SearchResult> {
    let python = language(&method.path)?;
    if method.owner.is_empty()
        || receiver == owner(method)
        || !method.linkable
        || caller.path == method.path
        || language(&caller.path)? != python
    {
        return None;
    }
    let (src, tree) = method.snapshot()?;
    let root = tree.root_node();
    let child = single(classes(root).filter(|&n| class_name(n, src) == Some(receiver)))?;
    let parent = single(classes(root).filter(|&n| class_name(n, src) == Some(owner(method))))?;
    if support::range(parent) != method.owner_range
        || parent.end_byte() > child.start_byte()
        || root.has_error()
    {
        return None;
    }
    // The first Python base is worth showing even with mixins. Do not
    // use this relaxed test in the single-inheritance resolver.
    let base_name = if python {
        let first = named(child.child_by_field_name("superclasses")?).find(|n| !n.is_extra())?;
        let bare = if first.kind() == "subscript" {
            first.child_by_field_name("value")?
        } else {
            first
        };
        (bare.kind() == "identifier").then(|| text(bare, src))?
    } else {
        base(child, src)?
    };
    if base_name != owner(method)
        || named(child.child_by_field_name("body")?)
            .any(|item| class_name(unwrap_declaration(item), src) == Some(&method.name))
    {
        return None;
    }
    let (caller_src, caller_tree) = caller.snapshot()?;
    let module = caller_tree.root_node();
    // Do not attach a class header through a parameter, local assignment
    // or another binding that shadows the import. Only accept ordinary
    // uses of this identifier inside the displayed caller.
    if module.has_error()
        || !caller.with_body(|body, src| {
            Some(related::commonjs::unambiguous(
                body.parent()?,
                src,
                |id, name| {
                    name != receiver
                        || id.parent().is_some_and(|p| {
                            matches!(p.kind(), "return_statement" | "argument_list" | "arguments")
                                || matches!(p.kind(), "attribute" | "member_expression")
                                    && p.child_by_field_name("object") == Some(id)
                        })
                },
            ))
        })?
    {
        return None;
    }
    let import = single(
        related::resolve(&caller.path, allowed, module, caller_src)
            .into_iter()
            .filter(|i| i.local == receiver),
    )?;
    if import.symbol != receiver
        || import.file != *method.path
        || support::module_bindings(module, caller_src).get(receiver) != Some(&Binding::Import)
        || masks(root, child, src, &method.name, receiver, None, false)
    {
        return None;
    }
    header(&method.path, child, src)
}

#[cfg(test)]
mod header_tests {
    use super::*;

    #[test]
    fn a_direct_import_can_connect_a_visible_method_to_a_subclass() {
        let intent = Intent {
            terms: vec![term("read_node"), term("Branch"), term("convert")],
            related: HashMap::new(),
            identifier: None,
            forced: false,
            question: false,
            plain_name: false,
            actions: HashSet::new(),
        };
        let dir = tempfile::tempdir().unwrap();
        let module = dir.path().join("tree.py");
        let path = dir.path().join("run.py");
        let allowed = HashSet::from([module.clone(), path.clone()]);
        for (import, parameter, local, bases, child, expected) in [
            ("Branch", "obj", "", "Tree", "pass", true),
            (
                "Branch",
                "obj, BranchName",
                "",
                "Tree[T], Mixin",
                "pass",
                true,
            ),
            ("Other as Branch", "obj", "", "Tree", "pass", false),
            ("Branch", "obj, Branch", "", "Tree", "pass", false),
            (
                "Branch",
                "obj",
                "Branch = obj.cls\n    ",
                "Tree",
                "pass",
                false,
            ),
            ("Branch", "obj", "", "Other, Tree", "pass", false),
            ("Branch", "obj", "", "Tree", "convert = replacement", false),
            (
                "Branch",
                "obj",
                "",
                "Tree",
                "@classmethod\n    def convert(cls, obj): return obj",
                false,
            ),
        ] {
            let source=format!("class Tree:\n    @classmethod\n    def convert(cls, value):\n        return cls(value)\n\nclass Branch({bases}):\n    {child}\n");
            let consumer=format!("from tree import {import}\n\ndef read_node({parameter}):\n    {local}return Branch.convert(obj)\n");
            std::fs::write(&module, &source).unwrap();
            std::fs::write(&path, &consumer).unwrap();
            let defs = collect_definitions(&module, &source, &intent, false, None);
            let calls = collect_definitions(&path, &consumer, &intent, false, None);
            let method = defs
                .iter()
                .find(|d| d.name == "convert" && d.owner == "Tree")
                .unwrap();
            let hit = receiver_header(&calls[0], "Branch", method, &allowed);
            assert_eq!(hit.is_some(), expected, "{source}\n{consumer}");
            if let Some(hit) = hit {
                assert_eq!(hit.code, format!("class Branch({bases}):"));
                assert!(hit.owner_resolution.is_none());
            }
        }
    }
}
