//! Bounded context for named callers, including local callback bodies
//! and uses of the result in later statements.
use super::*;

type Groups = Vec<std::ops::RangeInclusive<usize>>;

pub(super) fn later(call: Node, bytes: &[u8]) -> Groups {
    let mut rows = Vec::new();
    local_callee(call, bytes, &mut rows);
    let Some(item) = enclosing_statement(call) else {
        return rows;
    };
    // A declaration in a guard or loop header need not escape the statement.
    if is_guard(statement(item).kind())
        || matches!(
            item.kind(),
            "expression_switch_statement" | "type_switch_statement"
        )
    {
        return rows;
    }
    let Some(lhs) = call_binding(item, call) else {
        return rows;
    };
    if !matches!(
        lhs.kind(),
        "identifier"
            | "simple_identifier"
            | "variable_name"
            | "expression_list"
            | "pattern_list"
            | "tuple_pattern"
            | "array_pattern"
            | "object_pattern"
    ) {
        return rows;
    }
    let mut live = HashSet::new();
    frames::bound_names(lhs, bytes, &mut live);
    live.remove("_");
    if live.len() > 4 {
        return rows;
    }
    let originals = live.clone();

    // Walk only later statements in the same block. Use a substring
    // check to bypass large unrelated statements, never to select one.
    for n in std::iter::successors(item.next_named_sibling(), |x| x.next_named_sibling()).take(128)
    {
        if live.is_empty() || n.end_byte().saturating_sub(item.end_byte()) > 65536 || n.has_error()
        {
            break;
        }
        let exit = is_exit(statement(n)) || n.kind() == "control_transfer_statement";
        if n.utf8_text(bytes)
            .is_ok_and(|text| live.iter().any(|name| text.contains(name)))
        {
            // A nested declaration can replace a local without reading it.
            if n.kind() == "decorated_definition" {
                break;
            }
            if frames::callable(n) {
                if let Some(name) = n
                    .child_by_field_name("name")
                    .and_then(|id| id.utf8_text(bytes).ok())
                {
                    live.remove(name);
                }
                continue;
            }
            let lo = n.start_position().row + 1;
            let hi = end_line(n);
            let compact = hi < lo + 56 && n.byte_range().len() <= 8192;
            let expr = statement(n);
            // A guard's initializer runs before its condition. A local
            // it introduces can shadow a result with the same spelling.
            // Read the initializer in the enclosing scope first.
            // Use the field-aware walk below for grammars whose property names
            // share the same syntax as local references.
            let tested = compact
                && !matches!(lhs.kind(), "simple_identifier" | "variable_name")
                && is_guard(expr.kind())
                && guard_input(expr).is_some_and(|test| {
                    let mut reads = HashSet::new();
                    local_reads(test, bytes, &mut reads);
                    if let Some(init) = expr.child_by_field_name("initializer") {
                        invalidate(init, bytes, &mut reads);
                        local_reads(init, bytes, &mut reads);
                    }
                    !live.is_disjoint(&reads)
                });
            invalidate_with_limit(n, bytes, &mut live, 1024);
            if tested {
                rows.push(lo..=hi);
            } else if compact {
                let mut hits = HashSet::new();
                // Callback parameters can shadow just one of several
                // bindings. Check each result independently.
                for &name in &live {
                    links::capture_reads(n, bytes, &HashSet::from([name]), &mut hits, true);
                    if !hits.is_empty() {
                        rows.push(lo..=hi);
                        // Follow one short projection, e.g. an identifier
                        // extracted from a returned object, into callbacks.
                        if originals.contains(name) && hi == lo && live.len() < 4 {
                            if let Some(alias) = projection(n, name, bytes) {
                                live.insert(alias);
                            }
                        }
                        break;
                    }
                }
            }
        }
        if exit || rows.len() >= 12 {
            break;
        }
    }
    rows
}

// Recognize sibling registrations under different options on one object.
// Keep control flow, assignments, and dissimilar actions in the preview.
pub(super) struct Registration<'tree, 'src> {
    parent: Node<'tree>,
    receiver: &'src str,
    field: &'src str,
    target: &'src str,
}

impl Registration<'_, '_> {
    pub(super) fn sibling(&self, n: Node, bytes: &[u8]) -> bool {
        n.kind() == "if_statement"
            && n.parent() == Some(self.parent)
            && registration(n, bytes).is_some_and(|r| {
                r.receiver == self.receiver && r.field != self.field && r.target == self.target
            })
    }
}

pub(super) fn registration<'tree, 'src>(
    n: Node<'tree>,
    bytes: &'src [u8],
) -> Option<Registration<'tree, 'src>> {
    if n.kind() != "if_statement" || n.child_by_field_name("alternative").is_some() {
        return None;
    }
    let mut test = guard_input(n)?;
    if test.kind() == "parenthesized_expression" {
        test = test.named_child(0)?;
    }
    if !matches!(
        test.kind(),
        "member_expression"
            | "attribute"
            | "field_expression"
            | "selector_expression"
            | "field_access"
    ) {
        return None;
    }
    let recv = test.named_child(0)?;
    if recv.kind() != "identifier" {
        return None;
    }
    let block = n.child_by_field_name("consequence")?;
    if block.named_child_count() > 12 {
        return None;
    }
    let mut cursor = block.walk();
    let mut items = block
        .named_children(&mut cursor)
        .filter(|c| !is_comment_node(c));
    let action = items.find(|c| {
        !matches!(
            c.kind(),
            "lexical_declaration" | "const_declaration" | "let_declaration"
        )
    })?;
    if action.kind() != "expression_statement" || items.next().is_some() {
        return None;
    }
    let target = statement(action).child_by_field_name("function")?;
    Some(Registration {
        parent: n.parent()?,
        receiver: recv.utf8_text(bytes).ok()?,
        field: test.utf8_text(bytes).ok()?,
        target: target.utf8_text(bytes).ok()?,
    })
}

// A locally bound callback can itself be the requested callee.
fn local_callee(call: Node, bytes: &[u8], rows: &mut Groups) {
    let Some(item) = enclosing_statement(call) else {
        return;
    };
    let Some(id) = call
        .child_by_field_name("function")
        .filter(|n| n.kind() == "identifier")
    else {
        return;
    };
    let Ok(target) = id.utf8_text(bytes) else {
        return;
    };
    let mut live = HashSet::from([target]);
    for n in std::iter::successors(item.prev_named_sibling(), |n| n.prev_named_sibling()).take(16) {
        if n.byte_range().len() > 8192 || n.has_error() {
            break;
        }
        if !n.utf8_text(bytes).is_ok_and(|s| s.contains(target)) {
            continue;
        }
        if let Some(lhs) = binding(n).filter(|name| name.utf8_text(bytes) == Ok(target)) {
            let Some(decl) = lhs.parent() else { break };
            let value = decl
                .child_by_field_name("value")
                .or_else(|| decl.child_by_field_name("right"));
            let lo = n.start_position().row + 1;
            if value.is_some_and(frames::callable) && end_line(n) < lo + 32 {
                rows.push(lo..=end_line(n));
            }
            break;
        }
        invalidate(n, bytes, &mut live);
        if live.is_empty() {
            break;
        }
    }
}

// A field projection can be a separate local, never promote a shared receiver.
fn projection<'a>(item: Node, name: &str, bytes: &'a [u8]) -> Option<&'a str> {
    let mut id = binding(item)?;
    if id.kind() == "expression_list" && id.named_child_count() == 1 {
        id = id.named_child(0)?;
    }
    if id.kind() != "identifier" {
        return None;
    }
    let mut decl = id.parent()?;
    if decl.kind() == "expression_list" {
        decl = decl.parent()?;
    }
    let mut value = decl
        .child_by_field_name("value")
        .or_else(|| decl.child_by_field_name("right"))?;
    if value.kind() == "expression_list" && value.named_child_count() == 1 {
        value = value.named_child(0)?;
    }
    if !matches!(
        value.kind(),
        "selector_expression"
            | "member_expression"
            | "attribute"
            | "field_expression"
            | "field_access"
    ) || value.named_child(0)?.utf8_text(bytes).ok()? != name
    {
        return None;
    }
    id.utf8_text(bytes).ok().filter(|s| *s != "_")
}
