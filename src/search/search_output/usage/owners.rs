//! An enclosing declaration is lexical context. It cannot establish
//! runtime dispatch or prove execution of a callback.
use super::{frames, function_name, Node};
use std::collections::HashMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(PartialEq, Eq)]
pub(in crate::search) struct Owner {
    name: String,
    line: usize,
    start: usize,
    anonymous: Option<usize>,
}

pub(in crate::search) type Rows = HashMap<usize, Option<Owner>>;
pub(in crate::search) type Files = Option<Arc<HashMap<PathBuf, Rows>>>;

// Only describe a callback when its syntactic role is clear. A closure
// assigned to a binding may have a better name than the outer function.
fn anonymous_boundary(mut node: Node) -> bool {
    for _ in 0..8 {
        let Some(parent) = node.parent() else {
            return false;
        };
        match parent.kind() {
            "parenthesized_expression" | "expression_list" | "keyword_argument" => node = parent,
            "arguments" | "argument_list" | "return_statement" | "return_expression" => {
                return true
            }
            "argument" => {
                return parent
                    .parent()
                    .is_some_and(|p| matches!(p.kind(), "argument_list" | "arguments"))
            }
            "call_expression" | "call" => {
                return parent.child_by_field_name("function") == Some(node)
            }
            _ => return false,
        }
    }
    false
}

// Some grammars group a declaration's name with its type and parameters.
// Follow just the signature so formal names cannot become owner labels.
fn signature_name(node: Node) -> Option<Node> {
    let mut signature = node.child_by_field_name("signature")?;
    if signature.kind() == "method_signature" {
        let mut walk = signature.walk();
        let child = signature
            .named_children(&mut walk)
            .find(|e| e.kind() == "function_signature")?;
        signature = child;
    }
    (signature.kind() == "function_signature").then(|| signature.child_by_field_name("name"))?
}

fn inline_body(node: Node, child: Node) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    match node.kind() {
        "lambda_literal" if child.kind() == "statements" => {
            parent.kind() == "call_suffix"
                || (parent.kind() == "annotated_lambda"
                    && parent.parent().is_some_and(|p| p.kind() == "call_suffix"))
                || (parent.kind() == "value_argument"
                    && parent
                        .parent()
                        .is_some_and(|p| p.kind() == "value_arguments"))
        }
        // A Scala case block outside a match or catch is a partial function.
        "case_block" if child.kind() == "case_clause" => {
            !matches!(parent.kind(), "match_expression" | "catch_clause")
        }
        // Scala has a parameters field but no body field.
        "lambda_expression" => {
            (parent.kind() == "arguments"
                || (parent.kind() == "block"
                    && parent
                        .parent()
                        .is_some_and(|p| p.child_by_field_name("arguments") == Some(parent))))
                && node.child_by_field_name("body").is_none()
                && node
                    .child_by_field_name("parameters")
                    .is_some_and(|n| n != child)
                && super::receivers::next(child).is_none()
        }
        // Ruby blocks passed to an explicit receiver. Stay conservative
        // around bare proc/lambda construction, super, and block parameters.
        "block" | "do_block" => {
            parent.kind() == "call"
                && parent.child_by_field_name("receiver").is_some()
                && parent.child_by_field_name("block") == Some(node)
                && node.child_by_field_name("body") == Some(child)
        }
        _ => false,
    }
}

pub(super) fn identify(call: Node, lines: &[&str]) -> Option<Owner> {
    let mut child = call;
    // A Scala placeholder in argument position defers this call.
    let mut anonymous = call.child_by_field_name("arguments").and_then(|args| {
        if args.kind() != "arguments" || *call.language() != tree_sitter_scala::LANGUAGE.into() {
            return None;
        }
        let mut cursor = args.walk();
        let partial = args.named_children(&mut cursor).any(|n| {
            n.kind() == "wildcard"
                || (n.kind() == "ascription_expression"
                    && n.named_child(0).is_some_and(|c| c.kind() == "wildcard"))
        });
        partial.then_some(call.start_byte())
    });
    for _ in 0..64 {
        let node = child.parent()?;
        if node.is_error() || node.is_missing() {
            return None;
        }
        // Inline functional arguments may lack a body field. Check both
        // the role of the function and the role of the visited child.
        if inline_body(node, child) {
            anonymous.get_or_insert(node.start_byte());
            child = node;
            continue;
        }
        match node.kind() {
            // Ruby block nodes attached to a call are callbacks,
            // unlike ordinary statement blocks.
            "block"
                if node
                    .parent()
                    .is_some_and(|p| matches!(p.kind(), "call" | "super")) =>
            {
                return None
            }
            "do_block"
            | "lambda_literal"
            | "closure_literal"
            | "type"
            | "requires_expression"
            | "alignof_expression"
            | "generator_expression"
            | "query_expression"
            | "const_block"
            | "const_item"
            | "static_item"
            | "enum_variant"
            | "decltype"
            | "sizeof_expression"
            | "noexcept_expression"
            | "generator_function"
            | "anonymous_method_expression"
            | "class_body"
            | "class_definition"
            | "class_declaration"
            | "field_declaration"
            | "async_block"
            | "default_parameter"
            | "parameter_list"
            | "formal_parameters"
            | "parameters"
            | "decorator"
            | "attribute_item" => return None,
            _ if frames::callable(node) => {
                // Kotlin assigns no fields to the function name and body.
                // Select only a direct identifier immediately before parameters.
                let unfielded = node.kind() == "function_declaration"
                    && child.kind() == "function_body"
                    && node.child_by_field_name("body").is_none();
                if !unfielded && node.child_by_field_name("body") != Some(child) {
                    return None;
                }
                let name = match node.kind() {
                    _ if unfielded => {
                        let mut walk = node.walk();
                        let mut names = node.named_children(&mut walk).filter(|n| {
                            n.kind() == "simple_identifier"
                                && super::receivers::next(*n)
                                    .is_some_and(|next| next.kind() == "function_value_parameters")
                        });
                        names.next()
                    }
                    "arrow_function" | "function_expression" => {
                        node.child_by_field_name("name").or_else(|| {
                            if node.parent()?.child_by_field_name("value") == Some(node) {
                                function_name(node)
                            } else {
                                None
                            }
                        })
                    }
                    _ => function_name(node).or_else(|| signature_name(node)),
                };
                let Some(mut id) = name else {
                    // A callback is a separate callable even when immediately
                    // invoked. Retain its boundary and label only containment.
                    if !anonymous_boundary(node)
                        || !matches!(
                            node.kind(),
                            "lambda"
                                | "lambda_expression"
                                | "closure_expression"
                                | "func_literal"
                                | "arrow_function"
                                | "function_expression"
                                | "anonymous_function"
                        )
                    {
                        return None;
                    }
                    anonymous.get_or_insert(node.start_byte());
                    child = node;
                    continue;
                };
                while id.kind() == "qualified_identifier" {
                    id = id.child_by_field_name("name")?;
                }
                let pos = id.start_position();
                let end = id.end_position();
                if pos.row != end.row || id.has_error() || id.byte_range().len() > 128 {
                    return None;
                }
                let name = lines.get(pos.row)?.get(pos.column..end.column)?;
                if name.is_empty()
                    || !name
                        .chars()
                        .all(|c| c == '_' || c == '$' || c.is_alphanumeric())
                {
                    return None;
                }
                return Some(Owner {
                    name: name.to_owned(),
                    line: pos.row + 1,
                    start: node.start_byte(),
                    anonymous,
                });
            }
            _ => child = node,
        }
    }
    None
}

pub(in crate::search) fn caption(files: &Files, file: &str, shown: &[usize]) -> Option<String> {
    let rows = files.as_ref()?.get(Path::new(file))?;
    let mut matched = shown
        .iter()
        .filter_map(|line| Some((line, rows.get(line)?)))
        .peekable();
    let mut text = String::new();
    while let Some((line, owner)) = matched.next() {
        write!(text, "Calls {line}").unwrap();
        while let Some((next, _)) = matched.next_if(|(_, candidate)| *candidate == owner) {
            write!(text, ",{next}").unwrap();
        }
        if let Some(owner) = owner {
            let relation = if owner.anonymous.is_some() {
                "inside anonymous function under"
            } else {
                "in"
            };
            write!(text, " {relation} {} (L{})", owner.name, owner.line).unwrap();
        }
        text.push('\n');
    }
    (!text.is_empty()).then_some(text)
}
