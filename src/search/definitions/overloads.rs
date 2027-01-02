//! Typing-only overloads can be useful signatures, but cannot explain a
//! runtime decision. Keep them in the candidate set for ambiguity checks.
use super::*;

pub(in crate::search) fn asks_for_types(query: &str) -> bool {
    query
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|word| {
            matches!(
                word.to_ascii_lowercase().as_str(),
                "type"
                    | "types"
                    | "typing"
                    | "overload"
                    | "overloads"
                    | "overloaded"
                    | "signature"
                    | "signatures"
                    | "annotation"
                    | "annotations"
                    | "stub"
                    | "stubs"
                    | "hint"
                    | "hints"
                    | "mypy"
                    | "pyright"
            )
        })
}

// Check the class suite separately from the module. A local import or
// declaration can hide a verified module alias. Do not scan method bodies.
fn shadowed(scope: Node, src: &str, id: &str) -> bool {
    let class = scope.kind() == "block";
    scope.named_children(&mut scope.walk()).any(|stmt| {
        let node = support::unwrap_declaration(stmt);
        let target = match node.kind() {
            "function_definition" | "class_definition" => node.child_by_field_name("name"),
            "import_statement" | "import_from_statement" if class => {
                return node
                    .children_by_field_name("name", &mut node.walk())
                    .any(|name| {
                        let binding = name.child_by_field_name("alias").unwrap_or(name);
                        support::text(binding, src).split('.').next() == Some(id)
                    })
                    || support::text(node, src).trim_end().ends_with('*');
            }
            "assignment" | "augmented_assignment" => node.child_by_field_name("left"),
            _ => None,
        };
        target.is_some_and(|target| {
            support::text(target, src)
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|word| word == id)
        })
    })
}

// Check the actual module import, once per file. A custom decorator with
// the same spelling must not be treated as typing metadata.
#[derive(Default)]
pub(in crate::search) struct Imports(std::cell::OnceCell<HashMap<String, usize>>);

impl Imports {
    fn allows(&self, mut scope: Node<'_>, src: &str, key: &str, at: usize) -> bool {
        if scope.kind() == "block" {
            let binding = key.trim_start_matches('@').split('.').next().unwrap_or("");
            if shadowed(scope, src, binding) || support::conditional_name(scope, src, &[binding]) {
                return false;
            }
            let Some(root) = scope
                .parent()
                .and_then(|class| wrapper(class).parent())
                .filter(|n| n.kind() == "module")
            else {
                return false;
            };
            scope = root;
        }
        self.0
            .get_or_init(|| {
                let mut accepted = HashMap::new();
                let bindings = support::module_bindings(scope, src);
                for stmt in scope.named_children(&mut scope.walk()) {
                    let from = stmt.kind() == "import_from_statement"
                        && stmt
                            .child_by_field_name("module_name")
                            .is_some_and(|module| {
                                matches!(support::text(module, src), "typing" | "typing_extensions")
                            });
                    if !from && stmt.kind() != "import_statement" {
                        continue;
                    }
                    for name in stmt.children_by_field_name("name", &mut stmt.walk()) {
                        let original = name.child_by_field_name("name").unwrap_or(name);
                        let id =
                            support::text(name.child_by_field_name("alias").unwrap_or(name), src);
                        let decorator = match (from, support::text(original, src)) {
                            (true, "overload") if id == "overload" => "@overload".to_owned(),
                            (false, "typing" | "typing_extensions") => format!("@{id}.overload"),
                            _ => continue,
                        };
                        if bindings.get(id) == Some(&support::Binding::Import)
                            && !support::uncertain_callable(scope, src, id)
                            && !shadowed(scope, src, id)
                        {
                            accepted.entry(decorator).or_insert(stmt.end_byte());
                        }
                    }
                }
                accepted
            })
            .get(key)
            .is_some_and(|&end| end <= at)
    }
}

// A local ranking signal only. Do not use this for call resolution.
// Walk consecutive siblings in a single module or class suite. Limit work
// on generated code and leave conditional definitions and wrappers alone.
pub(in crate::search) fn implementation(
    node: Node<'_>,
    src: &str,
    imports: &Imports,
) -> Option<usize> {
    if node.kind() != "function_definition" || node.parent()?.kind() != "decorated_definition" {
        return None;
    }
    let key = support::text(node.child_by_field_name("name")?, src);
    let mut outer = node.parent()?;
    let scope = outer.parent()?;
    if !(scope.kind() == "module"
        || (scope.kind() == "block" && scope.parent()?.kind() == "class_definition"))
    {
        return None;
    }
    let mut mode = None;
    for _ in 0..24 {
        if outer.has_error() {
            return None;
        }
        if outer.kind() == "comment" {
            outer = outer.next_named_sibling()?;
            continue;
        }
        let mut marker = None;
        let mut kind = "";
        let def = if outer.kind() == "decorated_definition" {
            let mut cursor = outer.walk();
            for item in outer
                .named_children(&mut cursor)
                .filter(|n| n.kind() == "decorator")
            {
                match support::text(item, src).trim() {
                    s if marker.is_none() && (s == "@overload" || s.ends_with(".overload")) => {
                        marker = Some(s)
                    }
                    s @ ("@staticmethod" | "@classmethod") => kind = s,
                    _ => return None,
                }
            }
            outer.child_by_field_name("definition")?
        } else {
            outer
        };
        if def.kind() != "function_definition"
            || support::text(def.child_by_field_name("name")?, src) != key
        {
            return None;
        }
        let style = (kind, def.child(0)?.kind() == "async");
        if *mode.get_or_insert(style) != style {
            return None;
        }
        let body = def.child_by_field_name("body")?;
        if let Some(decorator) = marker {
            if !imports.allows(scope, src, decorator, outer.start_byte()) {
                return None;
            }
        } else {
            return (def != node && heritage::concrete(body, src))
                .then_some(def.child_by_field_name("name")?.start_position().row);
        }
        if !matches!(support::text(body, src).trim(), "..." | "pass") {
            return None;
        }
        outer = outer.next_named_sibling()?;
    }
    None
}

// Only reorder a live group the user actually named. The receiver and
// graph checks have already run and still see all of the declarations.
pub(super) fn focus(docs: &mut [Candidate], query: &str, intent: &Intent) -> bool {
    if intent.forced
        || !docs.iter().any(|d| d.runtime_row.is_some())
        || asks_for_types(query)
        || (intent.question && asks_for_usage(query, true))
    {
        return false;
    }
    let mentions = |name: &str| {
        query
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .any(|w| w == name)
    };
    let mut targets = docs.iter().filter_map(|d| {
        let row = d.runtime_row?;
        if d.exact_name
            || (intent.question && mentions(&d.name) && (compound(&d.name) || !d.owner.is_empty()))
        {
            Some((d, row))
        } else {
            None
        }
    });
    let Some((sig, row)) = targets.next() else {
        return false;
    };
    if targets.any(|(other, r)| r != row || other.path != sig.path) {
        return false;
    }
    let mut live = None;
    for (i, d) in docs.iter().enumerate().filter(|(_, d)| d.name == sig.name) {
        if d.path != sig.path || d.owner != sig.owner {
            return false;
        }
        if d.name_row == row && d.eligible && !d.test {
            live = Some(i);
        } else if d.runtime_row != Some(row) {
            return false;
        }
    }
    let Some(i) = live else {
        return false;
    };
    if docs[0].name != sig.name {
        if !intent.question || mentions(&docs[0].name) {
            return false;
        }
        if !sig.owner.is_empty() {
            let member = format!("{}.{}", qualified::owner(sig), sig.name);
            if !query
                .split(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '.'))
                .any(|w| w.trim_end_matches('.') == member)
            {
                return false;
            }
        }
    }
    docs[..=i].rotate_right(1);
    true
}
