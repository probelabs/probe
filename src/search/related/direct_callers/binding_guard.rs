//! Check the binding visible at one invocation. A declaration in a sibling
//! branch must not hide a package selector or an imported function.
use super::*;
use crate::search::search_output::binding;

pub(super) fn shadowed(call: Node<'_>, src: &str, name: &str) -> bool {
    let mut child = call;
    while let Some(scope) = child.parent() {
        let binds = |node| declares(node, src, name, call.start_byte());
        if ["parameters", "parameter", "receiver", "result"]
            .into_iter()
            .filter_map(|key| scope.child_by_field_name(key))
            .any(|n| n != child && binds(n))
        {
            return true;
        }
        let hidden = match scope.kind() {
            "module" | "program" => {
                support::module_bindings(scope, src).get(name) == Some(&support::Binding::Shadowed)
            }
            // Python assignments anywhere in the function bind its locals.
            "function_definition" => scope.child_by_field_name("body").is_some_and(|body| {
                body == child
                    && (support::conditional_name(body, src, &[name])
                        || body.named_children(&mut body.walk()).any(binds))
            }),
            "statement_list" | "statement_block" | "block" | "switch_case" => {
                scope.named_children(&mut scope.walk()).any(binds)
            }
            "if_statement" | "for_statement" | "expression_switch_statement" | "for_clause" => {
                scope.child_by_field_name("initializer").is_some_and(binds)
                    || scope
                        .named_children(&mut scope.walk())
                        .any(|n| matches!(n.kind(), "range_clause" | "for_clause") && binds(n))
            }
            "list_comprehension"
            | "set_comprehension"
            | "dictionary_comprehension"
            | "generator_expression" => scope
                .named_children(&mut scope.walk())
                .filter(|n| n.kind() == "for_in_clause")
                .any(|clause| {
                    clause.child_by_field_name("left").is_some_and(binds)
                        && (clause.start_byte() < child.start_byte()
                            || scope.child_by_field_name("body") == Some(child))
                }),
            "match_arm" | "for_expression" => {
                scope.child_by_field_name("pattern").is_some_and(binds)
            }
            "for_in_statement" => scope.child_by_field_name("left").is_some_and(binds),
            "if_expression" | "while_expression"
                if scope.child_by_field_name("alternative") != Some(child) =>
            {
                scope.child_by_field_name("condition").is_some_and(binds)
            }
            "type_switch_statement" => scope.child_by_field_name("alias").is_some_and(binds),
            "communication_case" => scope
                .child_by_field_name("communication")
                .is_some_and(binds),
            "function_expression" => scope.child_by_field_name("name").is_some_and(binds),
            _ => false,
        };
        if hidden {
            return true;
        }
        child = scope;
    }
    false
}

// Descend through binding patterns only. In particular, a type annotation,
// default value or destructured object's original property is not a local.
fn declares(node: Node<'_>, src: &str, name: &str, at: usize) -> bool {
    let mut pending = vec![node];
    let mut c = node.walk();
    while let Some(n) = pending.pop() {
        let field = |key| n.child_by_field_name(key);
        let target = match n.kind() {
            "identifier" | "shorthand_property_identifier_pattern" => {
                if text(n, src) == name {
                    return true;
                }
                continue;
            }
            "parameter_list"
            | "parameters"
            | "formal_parameters"
            | "lambda_parameters"
            | "closure_parameters"
            | "expression_list"
            | "pattern_list"
            | "slice_pattern"
            | "or_pattern"
            | "tuple_struct_pattern"
            | "struct_pattern"
            | "tuple_pattern"
            | "object_pattern"
            | "array_pattern"
            | "rest_pattern"
            | "ref_pattern"
            | "mut_pattern"
            | "match_pattern"
            | "list_splat_pattern"
            | "dictionary_splat_pattern"
            | "var_declaration"
            | "var_spec_list"
            | "const_declaration"
            | "lexical_declaration"
            | "variable_declaration"
            | "use_list" => {
                pending.extend(n.named_children(&mut c));
                continue;
            }
            "parameter_declaration"
            | "variadic_parameter_declaration"
            | "var_spec"
            | "const_spec" => {
                if !matches!(n.kind(), "var_spec" | "const_spec") || n.end_byte() <= at {
                    pending.extend(n.children_by_field_name("name", &mut c));
                }
                continue;
            }
            "import_from_statement" | "import_statement" => {
                if n.children_by_field_name("name", &mut c).any(|item| {
                    text(item.child_by_field_name("alias").unwrap_or(item), src)
                        .split('.')
                        .next()
                        == Some(name)
                }) {
                    return true;
                }
                continue;
            }
            "for_clause" => field("initializer"),
            "use_declaration" => field("argument"),
            "scoped_use_list" => field("list"),
            "use_as_clause" => field("alias"),
            "use_wildcard" => return true,
            "function_definition"
            | "class_definition"
            | "function_declaration"
            | "function_item"
            | "class_declaration"
            | "default_parameter"
            | "typed_default_parameter"
            | "scoped_identifier" => field("name"),
            "typed_parameter" => n.named_child(0),
            "required_parameter" | "optional_parameter" | "parameter" | "let_condition" => {
                field("pattern")
            }
            "pair_pattern" => field("value"),
            "assignment_pattern" | "object_assignment_pattern" => field("left"),
            // Go short declarations and Rust lets become visible after the initializer.
            "short_var_declaration" | "let_declaration" | "range_clause" | "receive_statement"
                if n.end_byte() > at =>
            {
                None
            }
            "range_clause" | "receive_statement" => field("left"),
            _ => binding(n),
        };
        pending.extend(target);
    }
    false
}
