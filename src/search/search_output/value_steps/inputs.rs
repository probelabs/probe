//! Restore missing assignments to the inputs of a visible call or decision.
//! Never modify the existing per-hit dependency allowance or ranking.
use super::*;

// Resolve only the immediate enclosing call. A hit in a closure or the
// body of an if is not a reference to arguments of its enclosing call.
pub(super) fn consumer(id: Node) -> Option<Node> {
    for node in std::iter::successors(id.parent(), |n| n.parent()).take(6) {
        if is_guard(node.kind()) || is_function(node.kind()) || node.kind().contains("string") {
            break;
        }
        if matches!(
            node.kind(),
            "call" | "call_expression" | "method_invocation"
        ) {
            return Some(node);
        }
    }
    None
}

pub(super) fn argument_rows(
    call: Node,
    src: &OutlineSource,
    section: &[&SearchResult],
    shown: &BTreeMap<usize, OutlineLineType>,
    condition: bool,
) -> HashSet<usize> {
    let mut rows = HashSet::new();
    let (Some(tree), Some(language)) = (src.tree.as_ref(), src.language.as_deref()) else {
        return rows;
    };
    let source = src.text.as_bytes();
    let mut step = call;
    let mut live = HashSet::new();
    if condition {
        let Some(test) = guard_input(call) else {
            return rows;
        };
        if test.descendant_count() > 80 || !invocation::covered(test, section, src) {
            return rows;
        }
        live = operands(test, src.text);
        step = enclosing_statement(call);
    } else {
        let Some(args) = call.child_by_field_name("arguments") else {
            return rows;
        };
        if call.descendant_count() > 120
            || nested_body(call)
            || !invocation::covered(call, section, src)
        {
            return rows;
        }
        let mut cursor = args.walk();
        for arg in args.named_children(&mut cursor) {
            let value = match arg.kind() {
                "keyword_argument" | "reference_expression" => {
                    arg.child_by_field_name("value").unwrap_or(arg)
                }
                _ => arg,
            };
            if value.kind() == "identifier" {
                live.insert(support::text(value, src.text));
            }
        }
    }
    if live.is_empty() || live.len() > 8 {
        return rows;
    }
    while let Some(parent) = step.parent() {
        if matches!(
            parent.kind(),
            "block" | "statement_block" | "statement_list" | "compound_statement"
        ) {
            break;
        }
        if !simple(parent)
            && !matches!(
                parent.kind(),
                "variable_declarator" | "expression_list" | "await_expression"
            )
        {
            return rows;
        }
        step = parent;
    }
    let anchor = support::range(step).0;
    let empty = HashSet::new();
    for item in
        std::iter::successors(step.prev_named_sibling(), |n| n.prev_named_sibling()).take(12)
    {
        let (lo, hi) = support::range(item);
        if live.is_empty()
            || anchor.saturating_sub(lo) > 40
            || item.descendant_count() > 220
            || unsupported(item, src.text, &live)
        {
            break;
        }
        if !is_guard(statement(item).kind()) {
            // Direct stores supersede earlier values. The ordinary outline
            // already collects their initializers. Avoid crossing exits.
            if is_exit(item) {
                break;
            }
            consumes_binding(item, source, &mut live);
            continue;
        }
        if condition && !(shown.contains_key(&lo) && shown.contains_key(&hi)) {
            break;
        }
        let mut needed = live.clone();
        let mut slice = HashSet::new();
        if !branch_writes(item, source, &mut needed, &empty, &mut slice, BRANCH_DEPTH) {
            continue;
        }
        // Do not widen the search to operands of a test or an initializer.
        live.retain(|x| needed.contains(x));
        slice.retain(|n| !shown.contains_key(n));
        if slice.is_empty() {
            continue;
        }
        // Small lexical hits may be narrower than the block. Permit a hole
        // between an already visible local binding and its use in that block.
        let covered = invocation::covered(item, section, src);
        let interior = !condition
            && step.parent().is_some_and(|block| {
                let start = support::range(block).0;
                start <= lo && shown.range(start..=lo).next_back().is_some()
            });
        if hi.saturating_sub(lo) > 18
            || !completion::isolated(item, src.text)
            || !(covered || interior)
            || !unambiguous(item, &slice, shown)
            || !definitions::test_free(tree, src.text, language, (lo, hi))
            || slice.iter().any(|n| !(lo..=hi).contains(n))
        {
            return HashSet::new();
        }
        rows.extend(slice);
    }
    rows
}

// Never walk back through a store the branch walker does not model.
// Assignments must stand alone. Stop at unhandled control flow, including
// finally blocks that can replace a value selected by a try or catch.
pub(super) fn unsupported(node: Node, text: &str, live: &HashSet<&str>) -> bool {
    let mut stack = vec![node];
    let mut cursor = node.walk();
    let guarded = is_guard(statement(node).kind());
    while let Some(n) = stack.pop() {
        if is_function(n.kind())
            || n.kind().ends_with("_pattern")
            || (n.kind() == "for_statement"
                && n.child_by_field_name("left")
                    .is_some_and(|target| live.contains(support::text(target, text))))
            || matches!(
                n.kind(),
                "class_definition"
                    | "class_declaration"
                    | "named_expression"
                    | "finally_clause"
                    | "finally_block"
                    | "switch_statement"
                    | "expression_switch_statement"
                    | "type_switch_statement"
                    | "match_statement"
                    | "match_expression"
                    | "pattern_list"
            )
        {
            return true;
        }
        // A declared type can precede the first declarator (e.g. Java).
        // A second declarator is still an ambiguous write.
        if n.kind() == "variable_declarator"
            && n.prev_named_sibling().is_some_and(|prev| {
                n.parent().and_then(|p| p.child_by_field_name("type")) != Some(prev)
            })
        {
            return true;
        }
        if matches!(
            n.kind(),
            "assignment"
                | "assignment_expression"
                | "assignment_statement"
                | "augmented_assignment"
                | "augmented_assignment_expression"
                | "compound_assignment_expr"
        ) && n != statement(node)
        {
            let direct = enclosing_statement(n).parent().is_some_and(|p| {
                matches!(
                    p.kind(),
                    "block" | "statement_block" | "statement_list" | "compound_statement"
                )
            });
            if !guarded || !direct {
                return true;
            }
        }
        stack.extend(n.named_children(&mut cursor));
    }
    false
}

// Showing an assignment but hiding the exit from its branch can imply
// that the value reaches the call. Likewise an interior physical line
// can disclose an unrelated neighboring statement. Decline both cases.
fn unambiguous(
    node: Node,
    added: &HashSet<usize>,
    shown: &BTreeMap<usize, OutlineLineType>,
) -> bool {
    let mut stack = vec![node];
    let mut cursor = node.walk();
    while let Some(n) = stack.pop() {
        if is_exit(n) {
            let (lo, hi) = support::range(n);
            if !(lo..=hi).all(|line| added.contains(&line) || shown.contains_key(&line)) {
                return false;
            }
        }
        if matches!(
            n.kind(),
            "statement_block" | "block" | "compound_statement" | "statement_list"
        ) {
            let mut previous = None;
            for item in n.named_children(&mut cursor) {
                let (lo, hi) = support::range(item);
                if previous == Some(lo) && added.contains(&lo) {
                    return false;
                }
                previous = Some(hi);
            }
        }
        stack.extend(n.named_children(&mut cursor));
    }
    true
}
