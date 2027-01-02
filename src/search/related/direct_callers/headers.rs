//! Direct calls to a free function defined in a local C or C++ header.
//! Only quoted, file-relative includes establish visibility.
use super::*;
use crate::language::cpp::declarator_name;

struct Function<'a> {
    name: &'a str,
    namespace: String,
    arity: usize,
    start: usize,
}

fn definition<'a>(root: Node, src: &str, name: &'a str) -> Option<Function<'a>> {
    let mut stack = vec![root];
    let mut found = None;
    while let Some(node) = stack.pop() {
        if !matches!(node.kind(), "function_definition" | "declaration") {
            stack.extend(node.named_children(&mut node.walk()));
            continue;
        }
        let Some(id) = declarator_name(node).filter(|id| text(*id, src) == name) else {
            continue;
        };
        if found.is_some() || node.kind() != "function_definition" || node.has_error() {
            return None;
        }
        let mut path = Vec::new();
        for outer in std::iter::successors(node.parent(), |n| n.parent()) {
            match outer.kind() {
                "namespace_definition" => path.push(text(outer.child_by_field_name("name")?, src)),
                "translation_unit"
                | "declaration_list"
                | "linkage_specification"
                | "preproc_ifdef" => {}
                _ => return None,
            }
        }
        let params = id.parent()?.child_by_field_name("parameters")?;
        if params
            .children(&mut params.walk())
            .any(|c| c.kind() == "...")
        {
            return None;
        }
        let mut arity = 0;
        for p in params
            .named_children(&mut params.walk())
            .filter(|p| !p.is_extra())
        {
            if p.kind() != "parameter_declaration" {
                return None;
            }
            arity += usize::from(text(p, src) != "void");
        }
        path.reverse();
        found = Some(Function {
            name,
            namespace: path.join("::"),
            arity,
            start: id.end_byte(),
        });
    }
    found
}

fn included(root: Node, src: &str, caller: &Path, file: &Path) -> Option<usize> {
    let mut stack = vec![root];
    let mut first = None;
    while let Some(n) = stack.pop() {
        match n.kind() {
            "translation_unit" => stack.extend(n.named_children(&mut n.walk())),
            "preproc_ifdef" if text(n, src).starts_with("#ifndef") => {
                stack.extend(n.named_children(&mut n.walk()));
            }
            "preproc_include" => {
                let Some(p) = n
                    .child_by_field_name("path")
                    .filter(|p| p.kind() == "string_literal")
                else {
                    continue;
                };
                let spec = text(p, src).trim_matches('"');
                if !Path::new(spec).is_absolute()
                    && relative_module(caller, &format!("./{spec}")).as_deref() == Some(file)
                {
                    first = Some(first.unwrap_or(usize::MAX).min(p.end_byte()));
                }
            }
            _ => {}
        }
    }
    first
}

#[derive(Clone, Default)]
struct Bindings<'a> {
    namespace: String,
    aliases: HashMap<&'a str, bool>,
    imported: bool,
    hidden: bool,
}

impl Bindings<'_> {
    fn resolves(&self, scope: &str, target: &Function) -> bool {
        if scope.is_empty() {
            return target.namespace.is_empty();
        }
        if let Some(full) = scope.strip_prefix("::") {
            return full == target.namespace;
        }
        if let Some(resolved) = self.aliases.get(scope) {
            return *resolved;
        }
        // A relative name inside a namespace may denote a different
        // nested namespace. Require a known prefix or explicit ::.
        if self.namespace.is_empty() {
            return scope == target.namespace;
        }
        target
            .namespace
            .strip_prefix(&self.namespace)
            .and_then(|rest| rest.strip_prefix("::"))
            == Some(scope)
            || (scope == self.namespace && scope == target.namespace)
    }

    fn matches(&self, id: &str, target: &Function) -> bool {
        match id.rsplit_once("::") {
            Some((scope, name)) => name == target.name && self.resolves(scope, target),
            None => {
                id == target.name
                    && !self.hidden
                    && (self.imported || self.namespace == target.namespace)
            }
        }
    }
}

struct Calls<'a> {
    src: &'a str,
    target: &'a Function<'a>,
    visible: usize,
    rows: HashSet<usize>,
}

impl<'a> Calls<'a> {
    // Visit in source order, copying bindings only at scope boundaries.
    fn visit(&mut self, n: Node, scope: &mut Bindings<'a>, depth: usize) {
        if depth > 96 {
            return;
        }
        let src = self.src;
        let target = self.target;
        let mut inner;
        let mut current = scope;
        match n.kind() {
            "class_specifier"
            | "struct_specifier"
            | "union_specifier"
            | "alias_declaration"
            | "preproc_def"
            | "preproc_function_def" => {
                if let Some(id) = n.child_by_field_name("name") {
                    let binding = text(id, src);
                    current.hidden |= binding == target.name;
                    if binding == target.namespace || current.aliases.contains_key(binding) {
                        current.aliases.insert(binding, false);
                    }
                }
                if !matches!(
                    n.kind(),
                    "class_specifier" | "struct_specifier" | "union_specifier"
                ) {
                    return;
                }
                // Bare calls inside a class can resolve to members declared later.
                inner = current.clone();
                inner.hidden = true;
                current = &mut inner;
            }
            "preproc_if" => {
                // Follow a literal condition only. Evaluating build flags
                // or macro expressions requires a preprocessor.
                let Some(condition) = n.child_by_field_name("condition") else {
                    return;
                };
                inner = current.clone();
                for child in n.named_children(&mut n.walk()) {
                    match (text(condition, src), child.kind()) {
                        ("0", "preproc_else") => {
                            for branch in child.named_children(&mut child.walk()) {
                                self.visit(branch, &mut inner, depth + 1);
                            }
                        }
                        ("1", _) => self.visit(child, &mut inner, depth + 1),
                        _ => {}
                    }
                }
                return;
            }
            "preproc_else" | "preproc_elif" => return,
            "lambda_capture_specifier" | "template_parameter_list" => {
                current.hidden |= has_identifier(text(n, src), target.name);
                return;
            }
            "lambda_expression"
            | "template_declaration"
            | "preproc_ifdef"
            | "function_definition"
            | "namespace_definition"
            | "compound_statement"
            | "if_statement"
            | "for_statement"
            | "for_range_loop"
            | "while_statement"
            | "switch_statement"
            | "catch_clause" => {
                inner = current.clone();
                if n.kind() == "for_range_loop" {
                    inner.hidden |=
                        declarator_name(n).is_some_and(|id| text(id, src) == target.name);
                } else if n.kind() == "namespace_definition" {
                    let Some(ns) = n.child_by_field_name("name") else {
                        return;
                    };
                    if !inner.namespace.is_empty() {
                        inner.namespace.push_str("::");
                    }
                    inner.namespace.push_str(text(ns, src));
                } else if n.kind() == "function_definition" {
                    let Some(id) = declarator_name(n)
                        .filter(|i| matches!(i.kind(), "identifier" | "field_identifier"))
                    else {
                        return;
                    };
                    if text(id, src) == target.name && id.end_byte() != self.visible {
                        current.hidden = true;
                        inner.hidden = true;
                    }
                }
                current = &mut inner;
            }
            "namespace_alias_definition" => {
                if let (Some(key), Some(value)) = (n.named_child(0), n.named_child(1)) {
                    let resolves = current.resolves(text(value, src), target);
                    if current.aliases.len() < 64 {
                        current.aliases.insert(text(key, src), resolves);
                    }
                }
                return;
            }
            "using_declaration" => {
                if let Some(item) = n.named_child(0).filter(|_| n.start_byte() >= self.visible) {
                    let path = text(item, src);
                    if n.children(&mut n.walk()).any(|c| c.kind() == "namespace") {
                        current.imported |= current.resolves(path, target);
                    } else if path.rsplit("::").next() == Some(target.name) {
                        current.imported = current.matches(path, target);
                        current.hidden |= !current.imported;
                    }
                }
                return;
            }
            "declaration"
            | "parameter_declaration"
            | "optional_parameter_declaration"
            | "type_definition"
            | "for_range_declaration"
            | "condition_clause" => {
                for d in n.children_by_field_name("declarator", &mut n.walk()) {
                    let id = declarator_name(d).unwrap_or(d);
                    current.hidden |= text(id, src) == target.name
                        || (matches!(
                            id.kind(),
                            "parenthesized_declarator" | "structured_binding_declarator"
                        ) && has_identifier(text(id, src), target.name));
                }
                // A prototype's parameter names expire with its declarator.
                inner = current.clone();
                current = &mut inner;
            }
            "call_expression" if n.start_byte() >= self.visible && !n.has_error() => {
                if let (Some(f), Some(args)) = (
                    n.child_by_field_name("function"),
                    n.child_by_field_name("arguments"),
                ) {
                    if matches!(f.kind(), "identifier" | "qualified_identifier")
                        && current.matches(text(f, src), target)
                        && args
                            .named_children(&mut args.walk())
                            .filter(|c| !c.is_extra())
                            .count()
                            == target.arity
                    {
                        self.rows.insert(f.end_position().row + 1);
                    }
                }
            }
            _ => {}
        }
        for child in n.named_children(&mut n.walk()) {
            self.visit(child, current, depth + 1);
        }
    }
}

fn parse_source(path: &Path) -> Option<(String, Tree)> {
    let lang = match path.extension()?.to_str()? {
        "c" => "c",
        "h" | "hpp" | "hh" | "hxx" | "cpp" | "cc" | "cxx" => "cpp",
        _ => return None,
    };
    let src = read_bounded(path)?;
    let tree = get_or_parse_tree_pooled(&format!("{}_{lang}", path.display()), &src, lang).ok()?;
    Some((src, tree))
}

pub(super) fn narrow(
    hits: &mut FileMatches,
    file: &Path,
    name: &str,
    allowed: &HashSet<PathBuf>,
) -> Result<()> {
    let (src, tree) = parse_source(file).context("Cannot parse the selected header.")?;
    let target = definition(tree.root_node(), &src, name).with_context(|| {
        format!("Expected one free function definition in the header. Use caller:{name} to search by spelling.")
    })?;
    hits.retain(|caller, terms| {
        if !allowed.contains(caller) || !direct_path(file, caller) {
            return false;
        }
        let Some((src, tree)) = parse_source(caller) else {
            return false;
        };
        let root = tree.root_node();
        let visible = if caller == file {
            target.start
        } else if let Some(end) = included(root, &src, caller, file) {
            end
        } else {
            return false;
        };
        let mut calls = Calls {
            src: &src,
            target: &target,
            visible,
            rows: HashSet::new(),
        };
        calls.visit(root, &mut Bindings::default(), 0);
        for rows in terms.values_mut() {
            rows.clone_from(&calls.rows);
        }
        !calls.rows.is_empty()
    });
    Ok(())
}
