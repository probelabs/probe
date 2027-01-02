//! File-local evidence for optional reads. All names borrow the supplied
//! snapshot. A spelling found at a call site does not resolve its receiver.
use super::super::OutlineSource;
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

#[derive(Debug)]
pub(super) struct Declaration<'a> {
    pub(super) name: &'a str,
    pub(super) owner: &'a str,
    pub(super) binding: usize,
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) kind: char,
    pub(super) property: bool,
    pub(super) generic_function: bool,
}

#[derive(Debug, Default)]
pub(super) struct FileFacts<'a> {
    pub(super) defs: Vec<Declaration<'a>>,
    pub(super) ids: HashMap<usize, HashSet<&'a str>>,
    pub(super) calls: HashMap<usize, HashSet<&'a str>>,
    // Go parses some calls with explicit type arguments as conversions.
    pub(super) conversions: HashMap<usize, HashSet<&'a str>>,
    excluded: Vec<(usize, usize)>,
    pub(super) code: HashSet<usize>,
}

impl FileFacts<'_> {
    pub(super) fn excluded(&self, line: usize) -> bool {
        let i = self.excluded.partition_point(|&(_, end)| end < line);
        self.excluded
            .get(i)
            .is_some_and(|&(start, _)| start <= line)
    }
}

fn category(kind: &str) -> Option<char> {
    match kind {
        "method_definition"
        | "method_declaration"
        | "function_item"
        | "function_definition"
        | "function_declaration"
        | "function_expression"
        | "arrow_function"
        | "generator_function_declaration" => Some('f'),
        "impl_item"
        | "class_definition"
        | "class_declaration"
        | "struct_item"
        | "enum_item"
        | "type_spec"
        | "type_alias_declaration" => Some('t'),
        "const_item"
        | "static_item"
        | "const_spec"
        | "var_spec"
        | "variable_declarator"
        | "assignment" => Some('a'),
        _ => None,
    }
}

fn name_node(node: Node<'_>) -> Option<Node<'_>> {
    let field = match node.kind() {
        "assignment" => "left",
        "impl_item" => "type",
        _ => "name",
    };
    if matches!(node.kind(), "arrow_function" | "function_expression") {
        // Keep named declarations (including CommonJS exports). For
        // anonymous values use the assigned member or object key instead.
        if let Some(name) = node.child_by_field_name(field) {
            return Some(name);
        }
        let parent = node.parent()?;
        match parent.kind() {
            "pair" => return parent.child_by_field_name("key"),
            "assignment_expression" => {
                let lhs = parent.child_by_field_name("left")?;
                return Some(lhs.child_by_field_name("property").unwrap_or(lhs));
            }
            _ => return parent.child_by_field_name("name"),
        }
    }
    node.child_by_field_name(field)
}

// Go receivers may have a name, a pointer and type parameters. The
// final identifier of (*Queue[T]) would be the parameter, not the owner.
fn receiver_type(receiver: Node<'_>) -> Option<Node<'_>> {
    let mut cursor = receiver.walk();
    let parameter = receiver
        .named_children(&mut cursor)
        .find(|n| n.kind() == "parameter_declaration")?;
    let mut ty = parameter.child_by_field_name("type")?;
    if ty.kind() == "pointer_type" {
        ty = ty.named_child(0)?;
    }
    if ty.kind() == "generic_type" {
        ty = ty.child_by_field_name("type")?;
    }
    (ty.kind() == "type_identifier").then_some(ty)
}

// Only the named endpoint is evidence. In f("name")(x) the inner call
// is visited separately, and neither its argument nor a dynamic key names
// the outer function. Avoid rescanning overlapping expression prefixes.
fn callee(node: Node<'_>) -> Option<(Node<'_>, bool)> {
    let mut target = match node.kind() {
        "call" | "call_expression" => node.child_by_field_name("function")?,
        "new_expression" => node.child_by_field_name("constructor")?,
        "macro_invocation" => node.child_by_field_name("macro")?,
        "type_conversion_expression" => {
            let ty = node.child_by_field_name("type")?;
            if ty.kind() != "generic_type" {
                return None;
            }
            ty.child_by_field_name("type")?
        }
        _ => return None,
    };
    let tentative = node.kind() == "type_conversion_expression";
    for _ in 0..16 {
        target = match target.kind() {
            kind if kind.ends_with("identifier")
                && target.named_child_count() == 0
                && !target.is_missing() =>
            {
                return Some((target, tentative))
            }
            "generic_function" => target.child_by_field_name("function")?,
            "scoped_identifier" | "qualified_type" | "qualified_identifier" => {
                target.child_by_field_name("name")?
            }
            "attribute" => target.child_by_field_name("attribute")?,
            "field_expression" | "selector_expression" => target.child_by_field_name("field")?,
            "member_expression" => target.child_by_field_name("property")?,
            // A plain string literal is a static JS property. Escapes and
            // computed keys would require evaluation, so leave them out.
            "subscript_expression" => {
                let key = target.child_by_field_name("index")?;
                if key.kind() != "string" || key.named_child_count() != 1 {
                    return None;
                }
                let name = key.named_child(0)?;
                return (name.kind() == "string_fragment").then_some((name, tentative));
            }
            "reference_expression" => target.child_by_field_name("value")?,
            "type_assertion" if target.named_child_count() == 2 => target.named_child(1)?,
            "parenthesized_expression" | "non_null_expression" | "as_expression" => {
                let mut cursor = target.walk();
                let inner = target.named_children(&mut cursor).find(|c| !c.is_extra())?;
                inner
            }
            // A JavaScript comma expression evaluates to its last operand.
            "sequence_expression" => {
                let mut cursor = target.walk();
                let inner = target
                    .named_children(&mut cursor)
                    .filter(|c| !c.is_extra())
                    .last()?;
                inner
            }
            _ => return None,
        };
    }
    None
}

/// Input file eligibility, including test-file filtering, belongs to the caller.
/// Return one-based, inclusive source coordinates, in declaration order.
pub(super) fn collect<'a>(source: &OutlineSource<'a>, allow_tests: bool) -> Option<FileFacts<'a>> {
    if source.text.len() > 512 * 1024 {
        return None;
    }
    let tree = source.tree.as_ref()?;
    let lang = source.language.as_ref()?;
    let bytes = source.text.as_bytes();
    let mut facts = FileFacts::default();
    let mut excluded = Vec::new();
    let mut pending = vec![(tree.root_node(), "", false)];
    let mut cursor = tree.walk();
    let mut count = 0;
    while let Some((node, mut owner, mut local)) = pending.pop() {
        count += 1;
        if count > 100_000 {
            return None;
        }
        let kind = node.kind();
        if node.is_missing()
            || kind.contains("comment")
            || (kind == "string"
                && node
                    .parent()
                    .is_some_and(|p| p.kind() == "expression_statement"))
        {
            continue;
        }
        let start = node.start_position().row + 1;
        let end = node.end_position().row + 1;
        if node.is_error() || (!allow_tests && lang.is_test_node(&node, bytes)) {
            excluded.push((start, end));
            continue;
        }
        if let Some(k) = category(kind) {
            let binding = name_node(node);
            let name = binding.and_then(|n| n.utf8_text(bytes).ok()).unwrap_or("");
            let property = matches!(kind, "function_expression" | "arrow_function")
                && node.child_by_field_name("name").is_none()
                && node.parent().is_some_and(|p| p.kind() == "pair");
            if kind == "method_declaration" {
                if let Some(receiver) = node.child_by_field_name("receiver") {
                    owner = receiver_type(receiver)
                        .and_then(|ty| ty.utf8_text(bytes).ok())
                        .unwrap_or("");
                }
            }
            if !name.is_empty()
                && name.len() < 100
                && !(local && k == 'a')
                && end <= source.lines.len()
            {
                facts.defs.push(Declaration {
                    binding: binding?.start_byte(),
                    name,
                    owner,
                    start,
                    end,
                    kind: k,
                    property,
                    generic_function: kind == "function_declaration"
                        && node.child_by_field_name("type_parameters").is_some(),
                });
            }
            if k == 't' {
                owner = name;
            }
            local |= k == 'f';
        }
        if let Some((id, tentative)) = callee(node) {
            let calls = if tentative {
                &mut facts.conversions
            } else {
                &mut facts.calls
            };
            calls
                .entry(id.start_position().row + 1)
                .or_default()
                .insert(id.utf8_text(bytes).ok()?);
        }
        if kind.ends_with("identifier") {
            facts
                .ids
                .entry(start)
                .or_default()
                .insert(node.utf8_text(bytes).ok()?);
        }
        if node.child_count() == 0 {
            facts.code.insert(start);
        } else {
            let base = pending.len();
            pending.extend(node.named_children(&mut cursor).map(|n| (n, owner, local)));
            pending[base..].reverse();
        }
    }
    // A gap inside an enclosing declaration could otherwise reintroduce a
    // skipped test. Excluded subtrees are non-overlapping and in source order.
    if !excluded.is_empty() {
        let overlaps = |lo, hi| {
            let i = excluded.partition_point(|&(_, end)| end < lo);
            excluded.get(i).is_some_and(|&(start, _)| start <= hi)
        };
        facts.defs.retain(|d| !overlaps(d.start, d.end));
        facts.code.retain(|&n| !overlaps(n, n));
        facts.ids.retain(|&n, _| !overlaps(n, n));
        facts.calls.retain(|&n, _| !overlaps(n, n));
        facts.conversions.retain(|&n, _| !overlaps(n, n));
        facts.excluded = excluded;
    }
    // An entry script can call a requested helper without defining anything.
    // The planner still requires the call to occur on a delivered line.
    (!facts.defs.is_empty() || !facts.calls.is_empty() || !facts.conversions.is_empty())
        .then_some(facts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generic_calls_use_the_identifier_line() {
        let text = "fn run() {\n    x.parse::<\n        Config,\n    >();\n    crate::util::apply::<Value>(x);\n}";
        let f = collect(&OutlineSource::new("task.rs", text), true).unwrap();
        assert_eq!(
            f.calls,
            HashMap::from([(2, HashSet::from(["parse"])), (5, HashSet::from(["apply"]))])
        );
    }

    #[test]
    fn dynamic_targets_do_not_turn_arguments_into_calls() {
        for (file, text) in [
            (
                "task.js",
                "function run() { dispatch('ghost')(v); ops[key](v); (a.parse)(v); }",
            ),
            (
                "task.ts",
                "function run() { dispatch('ghost')(v); ops[key](v); a?.parse<T>(v); }",
            ),
            (
                "task.py",
                "def run(): dispatch('ghost')(v); ops[key](v); (a.parse)(v)",
            ),
        ] {
            let f = collect(&OutlineSource::new(file, text), true).unwrap();
            assert_eq!(f.calls[&1], HashSet::from(["dispatch", "parse"]), "{file}");
        }
    }

    #[test]
    fn go_conversions_are_tentative_and_do_not_call_the_type_argument() {
        let text = "package app\nfunc run() int { return adjust[int](2) }\nfunc adjust[T ~int](v T) T { return v }";
        let f = collect(&OutlineSource::new("task.go", text), true).unwrap();
        assert_eq!(f.conversions[&2], HashSet::from(["adjust"]));
        assert!(f.calls.is_empty());
        assert!(f
            .defs
            .iter()
            .any(|d| d.name == "adjust" && d.generic_function));
    }

    #[test]
    fn entry_scripts_retain_calls_without_declarations() {
        for (file, source) in [
            ("main.py", "run(payload(42))"),
            ("main.js", "run(payload(42));"),
        ] {
            let facts = collect(&OutlineSource::new(file, source), true).unwrap();
            assert!(facts.defs.is_empty());
            assert_eq!(facts.calls[&1], HashSet::from(["run", "payload"]));
        }
    }

    #[test]
    fn go_generic_receivers_and_multiple_arguments_keep_their_base_names() {
        let src = OutlineSource::new(
            "worker.go",
            "package app\nfunc (q *Queue[T]) Next() int { return adjust[int](1,2) }",
        );
        let f = collect(&src, true).unwrap();
        assert_eq!(f.defs[0].owner, "Queue");
        // With two arguments, the pinned Go grammar emits a call expression.
        assert_eq!(f.calls[&2], HashSet::from(["adjust"]));
        assert!(f.conversions.is_empty());
    }

    #[test]
    fn static_properties_do_not_require_evaluating_dynamic_keys() {
        for file in ["task.js", "task.ts"] {
            let f=collect(&OutlineSource::new(file,r#"function run(){ x["cost"](); x?.["sum"]?.(); x[key](); x["base" + field](); }"#),true).unwrap();
            assert_eq!(f.calls[&1], HashSet::from(["cost", "sum"]));
        }
    }

    #[test]
    fn repeated_call_expressions_retain_their_function_name() {
        let repeated = "()".repeat(300);
        let text = format!("def invoke():\n    return café{repeated}\n");
        let src = OutlineSource::new("example.py", &text);
        let facts = collect(&src, true).unwrap();
        assert_eq!(facts.calls[&2], HashSet::from(["café"]));
    }

    #[test]
    fn fluent_chains_retain_their_distinct_calls() {
        let text = format!(
            "function run() {{ start(){}.done(); }}",
            ".check()".repeat(512)
        );
        let f = collect(&OutlineSource::new("task.js", &text), true).unwrap();
        assert_eq!(f.calls[&1], HashSet::from(["start", "check", "done"]));
    }

    #[test]
    fn javascript_function_bindings_keep_named_exports() {
        let src=OutlineSource::new("cart.js",
            "Cart.prototype.sum = function() { return 1; };\nconst ops = { discount: () => 0 };\nmodule.exports = function checkout() { return ops; };");
        let f = collect(&src, false).unwrap();
        assert_eq!(
            f.defs
                .iter()
                .filter(|x| x.kind == 'f')
                .map(|x| (x.name, x.property))
                .collect::<Vec<_>>(),
            [("sum", false), ("discount", true), ("checkout", false)]
        );
    }

    #[test]
    fn go_owner_and_visible_calls_are_line_local() {
        let src = OutlineSource::new(
            "stream.go",
            "package stream\nfunc (q *Queue) Next() int {\n    return q.read(q.read(0))\n}\n",
        );
        let f = collect(&src, false).unwrap();
        let d = &f.defs[0];
        assert_eq!(
            (d.name, d.owner, d.start, d.end, d.kind),
            ("Next", "Queue", 2, 4, 'f')
        );
        assert_eq!(f.calls[&3], HashSet::from(["read"]));
        assert!(f.ids[&3].contains("q"));
        assert!(!f.code.contains(&4));
    }

    #[test]
    fn nested_assignments_and_docstrings_are_not_operations() {
        let src = OutlineSource::new("settings.py","class Config:\n    default = 3\n    def load(self):\n        \"read(config)\"\n        tmp = open_file()\n        return tmp\n");
        let f = collect(&src, false).unwrap();
        assert_eq!(
            f.defs
                .iter()
                .map(|d| (d.owner, d.name, d.kind))
                .collect::<Vec<_>>(),
            [
                ("", "Config", 't'),
                ("Config", "default", 'a'),
                ("Config", "load", 'f')
            ]
        );
        assert!(!f.code.contains(&4));
        assert_eq!(f.calls[&5], HashSet::from(["open_file"]));
    }

    #[test]
    fn arrow_functions_use_their_binding_and_tests_do_not_leak() {
        let src = OutlineSource::new(
            "queue.js",
            "const create = x => new Queue(x);\n// fake()\ntest('create', () => hidden());\n",
        );
        let f = collect(&src, false).unwrap();
        assert!(f.defs.iter().any(|d| d.name == "create" && d.kind == 'f'));
        assert_eq!(f.calls[&1], HashSet::from(["Queue"]));
        assert!(!f.code.contains(&2));
        assert!(!f.calls.contains_key(&3));
        assert!(collect(&src, true).unwrap().calls[&3].contains("hidden"));
    }

    #[test]
    fn a_rust_test_excludes_its_container_but_not_its_neighbors() {
        let src = OutlineSource::new("queue.rs","impl Queue {\n    #[cfg(test)]\n    fn fixture() { hidden(); }\n    fn next() { trace!(); }\n}\n");
        let f = collect(&src, false).unwrap();
        assert_eq!(f.defs.len(), 1);
        assert_eq!((f.defs[0].owner, f.defs[0].name), ("Queue", "next"));
        assert!(!f.calls.contains_key(&3));
        assert!(f.calls[&4].contains("trace"));
    }
}
