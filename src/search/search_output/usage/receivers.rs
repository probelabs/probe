//! Additional call shapes for explicit receiver searches. Each proof
//! ties the terminal identifier to the callee, never to an argument.
use tree_sitter::{Node, Parser, Tree};

pub(in crate::search) fn parse(extension: &str, content: &str) -> Option<Tree> {
    let grammar = match extension {
        "kt" | "kts" => tree_sitter_kotlin_sg::LANGUAGE,
        "scala" | "sc" | "sbt" => tree_sitter_scala::LANGUAGE,
        "lua" => tree_sitter_lua::LANGUAGE,
        "dart" => tree_sitter_dart_orchard::LANGUAGE,
        "ex" | "exs" => tree_sitter_elixir::LANGUAGE,
        _ => return None,
    };
    let mut parser = Parser::new();
    parser.set_language(&grammar.into()).ok()?;
    parser.parse(content, None)
}

pub(super) fn separator(token: Node, text: Option<&str>) -> bool {
    // A matching lexeme can instead be a lambda arrow, label or type.
    // Verify the role of each separator, including earlier chain links.
    let parent = || token.parent().map(|p| p.kind());
    match text {
        Some("." | "?." | "&.") => true,
        Some("->" | "?->") => matches!(
            parent(),
            Some(
                "field_expression"
                    | "member_access_expression"
                    | "member_call_expression"
                    | "nullsafe_member_call_expression"
                    | "nullsafe_member_access_expression"
            )
        ),
        Some("::") => matches!(
            parent(),
            Some(
                "qualified_identifier"
                    | "scoped_identifier"
                    | "scoped_call_expression"
                    | "scoped_property_access_expression"
                    | "class_constant_access_expression"
                    | "call"
                    | "scope_resolution"
            )
        ),
        Some(":") => parent() == Some("method_index_expression"),
        _ => false,
    }
}

fn nth(node: Node, n: usize) -> Option<Node> {
    let mut walk = node.walk();
    let result = node
        .named_children(&mut walk)
        .filter(|n| !n.is_extra())
        .nth(n);
    result
}

pub(super) fn next(mut n: Node) -> Option<Node> {
    loop {
        n = n.next_named_sibling()?;
        if !n.is_extra() {
            return Some(n);
        }
    }
}

// In C++, the terminal name can be wrapped in multiple scope qualifiers
// and template arguments. Each step must follow the name, never a type
// argument, an argument expression or the left operand of a scope.
fn qualified(mut n: Node) -> Option<Node> {
    for _ in 0..32 {
        let parent = n.parent()?;
        let field = match parent.kind() {
            "dependent_name" if nth(parent, 0)? == n => {
                n = parent;
                continue;
            }
            "qualified_identifier" | "template_method" | "template_function" => "name",
            "field_expression" => "field",
            "call_expression" => {
                return (parent.child_by_field_name("function")? == n).then_some(parent)
            }
            _ => return None,
        };
        if parent.child_by_field_name(field)? != n {
            return None;
        }
        n = parent;
    }
    None
}

// A PHP variable used as a dynamic property or variable name describes
// the dispatch mechanism. It is not a literal receiver in that chain.
pub(super) fn literal_receiver(id: Node) -> bool {
    let Some(variable) = id.parent().filter(|p| p.kind() == "variable_name") else {
        return true;
    };
    !variable.parent().is_some_and(|p| {
        p.kind() == "dynamic_variable_name"
            || (matches!(
                p.kind(),
                "member_access_expression" | "nullsafe_member_access_expression"
            ) && p.child_by_field_name("name") == Some(variable))
    })
}

pub(super) fn invocation(id: Node) -> Option<Node> {
    let member = id.parent()?;
    let target = member.parent()?;
    match member.kind() {
        "qualified_identifier" | "template_method" | "template_function" => qualified(id),
        "call"
            if id.kind() == "constant"
                && member.child_by_field_name("method") == Some(id)
                && member.child_by_field_name("arguments").is_some() =>
        {
            Some(member)
        }
        // Kotlin navigation has no field names. A reference or subscript
        // alone has no call suffix attached to this navigation expression.
        "navigation_suffix" if target.kind() == "navigation_expression" => {
            let call = target.parent()?;
            (id.kind() == "simple_identifier"
                && nth(member, 0)? == id
                && nth(target, 1)? == member
                && call.kind() == "call_expression"
                && nth(call, 0)? == target
                && nth(call, 1)?.kind() == "call_suffix"
                && target.child_by_field_name("suffix").is_none())
            .then_some(call)
        }
        // Dart uses the same selector nodes for property reads and calls.
        // Only the terminal identifier of the invoked selector qualifies.
        "unconditional_assignable_selector" | "conditional_assignable_selector" => (target.kind()
            == "method_invocation"
            && target.child_by_field_name("function")? == member
            && target.child_by_field_name("arguments").is_some()
            && id.kind() == "identifier"
            && nth(member, 2)? == id
            && nth(member, 1)?.kind() == "assignable_operator")
            .then_some(target),
        "method_index_expression" | "dot_index_expression" => {
            let name = member
                .child_by_field_name("method")
                .or_else(|| member.child_by_field_name("field"))?;
            (name == id
                && target.kind() == "function_call"
                && target.child_by_field_name("name")? == member)
                .then_some(target)
        }
        // Elixir also parses property reads as calls. Require arguments.
        "dot" => (member.child_by_field_name("right")? == id
            && target.kind() == "call"
            && target.child_by_field_name("target")? == member
            && matches!(next(member)?.kind(), "arguments" | "do_block"))
        .then_some(target),
        _ => None,
    }
}

fn token_text<'a>(n: Node, lines: &[&'a str]) -> Option<&'a str> {
    let from = n.start_position();
    let to = n.end_position();
    if from.row != to.row {
        return None;
    }
    lines.get(from.row)?.get(from.column..to.column)
}

// Elixir evaluates quote options, including bind_quoted, outside the
// quoted body. Unquoting inside the body is conditional on those options.
fn quoted_body(quote: Node, call: Node, escaped: bool, lines: &[&str]) -> bool {
    let mut enabled = None;
    let mut bound = false;
    let mut cursor = quote.walk();
    for args in quote
        .named_children(&mut cursor)
        .filter(|n| n.kind() == "arguments")
    {
        let mut children = args.walk();
        for option in args.named_children(&mut children) {
            // Bracketed options and inline keyword arguments have the
            // same semantics. Option values are evaluated outside quote.
            if option.kind() != "keywords" && option.byte_range().contains(&call.start_byte()) {
                return false;
            }
            let keywords = match option.kind() {
                "keywords" => option,
                "list" => match nth(option, 0) {
                    Some(list) if list.kind() == "keywords" => list,
                    _ => continue,
                },
                _ => continue,
            };
            let mut fields = keywords.walk();
            for pair in keywords
                .named_children(&mut fields)
                .filter(|n| n.kind() == "pair")
            {
                let key = pair
                    .child_by_field_name("key")
                    .and_then(|k| token_text(k, lines))
                    .map(str::trim);
                if key != Some("do:") && pair.byte_range().contains(&call.start_byte()) {
                    return false;
                }
                match key {
                    Some("bind_quoted:") => bound = true,
                    Some("unquote:") => {
                        enabled = Some(
                            pair.child_by_field_name("value")
                                .and_then(|v| token_text(v, lines))
                                == Some("true"),
                        )
                    }
                    _ => {}
                }
            }
        }
    }
    !(escaped && enabled.unwrap_or(!bound))
}

// Some grammars assign a call node to a method reference or a setter.
pub(super) fn executed_form(call: Node, lines: &[&str]) -> bool {
    let text = |n| token_text(n, lines);
    if *call.language() == tree_sitter_cpp::LANGUAGE.into() {
        for (depth, n) in std::iter::successors(call.parent(), |n| n.parent()).enumerate() {
            if depth >= 128 {
                return false;
            }
            match n.kind() {
                "decltype"
                | "sizeof_expression"
                | "noexcept"
                | "noexcept_expression"
                | "requires_expression"
                | "alignof_expression" => return false,
                // In an initializer, the grammar can parse noexcept as a call.
                "call_expression"
                    if n.child_by_field_name("function").and_then(text) == Some("noexcept") =>
                {
                    return false;
                }
                "function_definition" => break,
                _ => {}
            }
        }
    } else if *call.language() == tree_sitter_elixir::LANGUAGE.into() {
        // A remote type has the same shape as a call. Other module
        // attributes may contain ordinary compile-time calls.
        let mut escaped = false;
        for (depth, n) in std::iter::successors(call.parent(), |n| n.parent()).enumerate() {
            if depth >= 128 {
                return false;
            }
            if n.kind() == "call" {
                match n.child_by_field_name("target").and_then(text) {
                    Some("unquote" | "unquote_splicing") => escaped = true,
                    Some("quote") if quoted_body(n, call, escaped, lines) => return false,
                    Some("quote") => escaped = false,
                    _ => {}
                }
            }
            if n.kind() == "unary_operator"
                && n.child_by_field_name("operator").and_then(text) == Some("@")
                && matches!(
                    n.child_by_field_name("operand")
                        .and_then(|a| a.child_by_field_name("target"))
                        .and_then(text),
                    Some("spec" | "type" | "typep" | "opaque" | "callback" | "macrocallback")
                )
            {
                return false;
            }
        }
    }
    match call.kind() {
        "member_call_expression" | "nullsafe_member_call_expression" | "scoped_call_expression" => {
            let Some(args) = call.child_by_field_name("arguments") else {
                return false;
            };
            // In PHP f(...) builds a callable, while f(...$args) invokes it.
            let mut cursor = args.walk();
            let first = args.named_children(&mut cursor).find(|n| !n.is_extra());
            !first.is_some_and(|n| n.kind() == "variadic_placeholder")
        }
        "call" => !call.parent().is_some_and(|p| {
            matches!(p.kind(), "assignment" | "operator_assignment")
                && p.child_by_field_name("left") == Some(call)
                && call.child_by_field_name("method").is_some()
        }),
        _ => true,
    }
}

// Keep the lexical scanner and verifier on the same bounded window.
// Store borrowed rows, never a copy or another full-file line index.
pub(super) const BREAKS: usize = 3;

// Similar names or another expression on the next line can exhaust
// the file verification budget. Reject clear mismatches early, leaving
// comments and language-specific punctuation to the AST.
fn possible_receiver(prefix: &str, before: &[&str; BREAKS], last: &str) -> bool {
    let mut separator = false;
    let mut comment = false;
    for (distance, part) in std::iter::once(prefix)
        .chain(before.iter().copied())
        .enumerate()
    {
        if distance > 0 && part.len() > 512 {
            break;
        }
        separator |= part.contains(['.', ':']) || part.contains("->");
        // Reading backwards, an unmatched closer can introduce arbitrary
        // comment text on preceding rows. Lua long brackets admit any
        // number of '=' characters. The parser validates their pairing.
        comment |= part.contains("*/")
            || part.starts_with("=end")
            || part
                .match_indices(']')
                .any(|(i, _)| part[i + 1..].trim_start_matches('=').starts_with(']'));
        // A C/C++ line splice can carry a line comment across a
        // physical line whose contents look like a new expression.
        let uncertain = comment
            || before.get(distance).is_some_and(|s| s.ends_with('\\'))
            || part.contains("/*")
            || part.contains("//")
            || part.contains('#')
            || part.contains("--")
            || part.contains("template");
        let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
        let gap = |s: &str| !s.bytes().any(|c| word(c) || c == b';');
        if separator {
            if let Some((left, tail)) = part.rsplit_once(last) {
                if uncertain || (!left.bytes().next_back().is_some_and(word) && gap(tail)) {
                    return true;
                }
            }
        }
        if part.contains("/*") || part.contains("--[") || part.starts_with("=begin") {
            comment = false;
        }
        if !uncertain && !gap(part) {
            break;
        }
    }
    false
}

pub(in crate::search) fn candidates(
    source: &str,
    receiver: &str,
    method: &str,
) -> std::collections::HashSet<usize> {
    let last = receiver.rsplit('.').next().unwrap();
    let mut before = [""; BREAKS];
    let mut rows = std::collections::HashSet::new();
    for (i, line) in source.lines().enumerate() {
        // Check each occurrence independently, including repeated names
        // inside comments. On dense rows defer to syntax instead of
        // rescanning an unbounded number of overlapping prefixes.
        if line
            .match_indices(method)
            .enumerate()
            .any(|(n, (pos, _))| n >= 8 || possible_receiver(&line[..pos], &before, last))
        {
            rows.insert(i + 1);
        }
        before.rotate_right(1);
        before[0] = line;
    }
    rows
}
