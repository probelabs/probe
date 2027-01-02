//! Evidence for possible implementations on an explicitly requested related read.
//! Follow a field initialized with a constructor, or an element of a Python
//! comprehension consumed by a for loop. Never infer the type from a call
//! elsewhere in the class, or use a path in the source to open another file.
use crate::search::support::{receiver_binding, text};
use std::path::Path;
use tree_sitter::Node;

pub(super) struct Edge {
    pub site: usize,
    pub method: String,
    pub class: String,
    pub assignment: usize,
    module: Option<String>,
}

impl Edge {
    pub(super) fn compatible(&self, src: &str, dest: &str) -> bool {
        let dest = Path::new(dest);
        Path::new(src).extension() == dest.extension()
            && self
                .module
                .as_deref()
                .is_none_or(|module| dest.file_stem().and_then(|n| n.to_str()) == Some(module))
    }
}

fn field<'s>(node: Node, src: &'s str) -> Option<&'s str> {
    let prop = match node.kind() {
        "attribute" if text(node.child_by_field_name("object")?, src) == "self" => "attribute",
        "member_expression" if node.child_by_field_name("object")?.kind() == "this" => "property",
        _ => return None,
    };
    Some(text(node.child_by_field_name(prop)?, src))
}

fn constructor<'s>(node: Node, src: &'s str) -> Option<(&'s str, Option<&'s str>)> {
    let class = match node.kind() {
        "call" => node.child_by_field_name("function")?,
        "new_expression" => node.child_by_field_name("constructor")?,
        _ => return None,
    };
    let name = match class.kind() {
        "identifier" => class,
        "attribute" => class.child_by_field_name("attribute")?,
        "member_expression" => class.child_by_field_name("property")?,
        _ => return None,
    };
    let module = if name == class {
        None
    } else {
        let qualifier = class.child_by_field_name("object")?;
        if qualifier.kind() != "identifier" || qualifier.byte_range().len() > 128 {
            return None;
        }
        Some(text(qualifier, src))
    };
    let name = text(name, src);
    (name.len() <= 128 && name.starts_with(char::is_uppercase)).then_some((name, module))
}

fn instance(method: Node, src: &str) -> bool {
    match method.kind() {
        "function_definition" => {
            receiver_binding(method, src).is_some_and(|id| text(id, src) == "self")
                && method
                    .child_by_field_name("body")
                    .is_some_and(|body| super::subscript::stable_receiver(body, src))
        }
        "method_definition" => !method
            .children(&mut method.walk())
            .any(|n| n.kind() == "static"),
        _ => false,
    }
}

// Support a single instance binding, with no writes to that field elsewhere.
// A loop variable must be used in its own body, outside nested scopes.
pub(super) fn trace(callee: Node, src: &str) -> Option<Edge> {
    let receiver = callee.child_by_field_name("object")?;
    let method = text(
        callee
            .child_by_field_name("attribute")
            .or_else(|| callee.child_by_field_name("property"))?,
        src,
    );
    let mut object = receiver;
    let mut child = callee;
    let mut parents = std::iter::successors(callee.parent(), |n| n.parent()).take(32);
    let function = loop {
        let parent = parents.next()?;
        match parent.kind() {
            "function_definition" | "method_definition" => break parent,
            "for_statement" if object.kind() == "identifier" => {
                let var = parent.child_by_field_name("left")?;
                if parent.child_by_field_name("body") != Some(child)
                    || var.kind() != "identifier"
                    || text(var, src) != text(object, src)
                {
                    return None;
                }
                // Refuse a rebound iteration variable, including bindings
                // inside destructuring, a comprehension or a nested loop.
                if child.descendant_count() > 512 {
                    return None;
                }
                let mut stack = vec![child];
                while let Some(n) = stack.pop() {
                    if n.kind() == "identifier" && n != receiver && text(n, src) == text(var, src) {
                        return None;
                    }
                    stack.extend(n.named_children(&mut n.walk()));
                }
                object = parent.child_by_field_name("right")?;
            }
            "lambda"
            | "list_comprehension"
            | "generator_expression"
            | "dictionary_comprehension"
            | "set_comprehension"
            | "function_expression"
            | "function_declaration"
            | "generator_function_declaration"
            | "generator_function"
            | "arrow_function"
            | "class_definition" => return None,
            _ => {}
        }
        child = parent;
    };
    let key = field(object, src)?;
    let body = function.parent()?;
    if !matches!(
        body.parent()?.kind(),
        "class_definition" | "class_declaration"
    ) || body.descendant_count() > 10000
    {
        return None;
    }
    if function.child_by_field_name("body") != Some(child) || !instance(function, src) {
        return None;
    }
    let mut result = None;
    let mut stack = vec![body];
    while let Some(node) = stack.pop() {
        if matches!(
            node.kind(),
            "assignment"
                | "assignment_expression"
                | "augmented_assignment"
                | "augmented_assignment_expression"
        ) && node.child_by_field_name("left").and_then(|l| field(l, src)) == Some(key)
        {
            let statement = node.parent()?;
            let init = statement.parent()?.parent()?;
            if result.is_some()
                || !matches!(node.kind(), "assignment" | "assignment_expression")
                || statement.kind() != "expression_statement"
                || init.parent() != Some(body)
                || !instance(init, src)
                || !matches!(
                    (init.kind(), text(init.child_by_field_name("name")?, src)),
                    ("function_definition", "__init__") | ("method_definition", "constructor")
                )
            {
                return None;
            }
            let value = node.child_by_field_name("right")?;
            let value = if object != receiver {
                if value.kind() != "list_comprehension" {
                    return None;
                }
                value.child_by_field_name("body")?
            } else {
                value
            };
            let (class, module) = constructor(value, src)?;
            if super::source::words(text(init.child_by_field_name("parameters")?, src))
                .any(|word| word == module.unwrap_or(class))
            {
                return None;
            }
            result = Some(Edge {
                module: module.map(str::to_owned),
                site: callee.end_position().row,
                method: method.to_owned(),
                class: class.to_owned(),
                assignment: node.start_position().row,
            });
        }
        stack.extend(node.named_children(&mut node.walk()));
    }
    result
}
