//! Keep a small caller decision when the definition would hide the only
//! available explanation of how its result is used. Do not rank new files
//! or infer runtime dispatch from a matching method name.
use super::super::search_output::{completion::isolated, local_reads, single_binding};
use super::*;
use support::{range, text};

mod implicit;
mod inputs;
mod property;

// C# declarations put a type before the declarator. Ignore declarations
// with several destinations, since we only follow a single local.
fn destination(n: Node<'_>) -> Option<Node<'_>> {
    if n.kind() == "var_declaration" {
        let spec = related::commonjs::single(related::commonjs::named(n))?;
        let mut cursor = spec.walk();
        if spec.kind() != "var_spec"
            || spec.children_by_field_name("name", &mut cursor).count() != 1
            || spec.child_by_field_name("value")?.named_child_count() != 1
        {
            return None;
        }
    }
    if matches!(
        n.kind(),
        "lexical_declaration"
            | "variable_declaration"
            | "local_variable_declaration"
            | "declaration"
    ) && related::commonjs::named(n)
        .filter(|node| matches!(node.kind(), "variable_declarator" | "init_declarator"))
        .nth(1)
        .is_some()
    {
        return None;
    }
    if n.kind() == "local_declaration_statement" {
        let decl = related::commonjs::named(n).find(|p| p.kind() == "variable_declaration")?;
        return single_binding(related::commonjs::single(
            related::commonjs::named(decl).filter(|p| p.kind() == "variable_declarator"),
        )?);
    }
    single_binding(n)
}

fn invalidates(n: Node, src: &str, name: &str) -> bool {
    // Local reads alone also collect the left side of a nested assignment.
    // Do not attribute a new value or a callback parameter to the helper.
    let mut pending = vec![n];
    while let Some(node) = pending.pop() {
        if within::nested_function(node)
            || node.kind().contains("lambda")
            || matches!(node.kind(), "named_expression" | "for_in_clause")
            // A C# member can have the same spelling as the local.
            // The general compactor also reads member names, so abstain
            // here when that would make the binding ambiguous.
            || node.kind() == "member_access_expression"
                && node.child_by_field_name("name").is_some_and(|field| text(field, src) == name)
            || single_binding(node).is_some_and(|b| lexical::mentions(text(b, src), name))
            || matches!(
                node.kind(),
                "update_expression" | "inc_statement" | "dec_statement"
            ) && lexical::mentions(text(node, src), name)
        {
            return true;
        }
        pending.extend(related::commonjs::named(node));
    }
    false
}

fn reads_value(n: Node, src: &str, name: &str) -> bool {
    if invalidates(n, src, name) {
        return false;
    }
    let mut reads = HashSet::new();
    local_reads(n, src.as_bytes(), &mut reads);
    reads.contains(name)
}

fn consequent(item: Node<'_>) -> Option<Node<'_>> {
    let mut branch = item.child_by_field_name("consequence")?;
    while matches!(
        branch.kind(),
        "block" | "statement_list" | "statement_block"
    ) && branch.named_child_count() == 1
    {
        branch = branch.named_child(0)?;
    }
    Some(branch)
}

// A helper can return a value that is tested or transformed a statement
// later. Stay in the same block and stop at a write or a control boundary.
fn bound_use(n: Node, src: &str) -> Option<(u8, usize, usize)> {
    let lhs = destination(n)?;
    if lhs.kind() != "identifier" {
        return None;
    }
    let name = text(lhs, src);
    let start = range(n).0;
    let mut item = n;
    let mut found = None;
    for _ in 0..3 {
        let Some(next) = item.next_named_sibling() else {
            break;
        };
        item = next;
        let end = range(item).1;
        if end - start > 12 || item.end_byte() - n.start_byte() > 1050 || !isolated(item, src) {
            break;
        }
        if item.is_extra() {
            continue;
        }
        let condition = item.child_by_field_name("condition");
        // A write in the branch happens after its test. An initializer
        // in the same header, however, can hide the earlier result.
        if condition.is_none() && invalidates(item, src, name)
            || item
                .child_by_field_name("initializer")
                .is_some_and(|init| invalidates(init, src, name))
        {
            break;
        }
        let binding = destination(item);
        // A wrapper may immediately return the result of a method on
        // this value. A plain argument in an unrelated return is weaker.
        if item.kind() == "return_statement" && reads_value(item, src, name) {
            if support::occurrences(item, src, name).any(|id| {
                let Some(access) = id.parent() else {
                    return false;
                };
                field::member(access).is_some_and(|(receiver, _)| receiver == id)
                    && access
                        .parent()
                        .is_some_and(|p| p.child_by_field_name("function") == Some(access))
            }) {
                found = Some((2, start, end));
            }
            break;
        }
        if condition.is_none() && !binding.is_some_and(|b| b.kind() == "identifier") {
            break;
        }
        if consequent(item)
            .is_some_and(|ret| ret.kind() == "return_statement" && reads_value(ret, src, name))
            && !condition.is_some_and(|c| lexical::mentions(text(c, src), name))
        {
            // Prefer the result that actually escapes over a decision
            // involving a second, intermediate call to the same helper.
            found = Some((3, start, end));
        } else if reads_value(condition.unwrap_or(item), src, name) {
            found = Some((if condition.is_some() { 2 } else { 1 }, start, end));
        }
        if condition.is_some() {
            break;
        }
    }
    found
}

// Keep the whole statement that consumes the call. An anchor alone can
// cut a fluent chain before the operation that actually executes it.
fn statement(mut n: Node, body: Node, src: &str) -> Option<(u8, usize, usize)> {
    if std::iter::successors(n.parent(), |p| p.parent())
        .take_while(|p| *p != body)
        .any(|p| within::nested_function(p) || p.kind().contains("lambda"))
    {
        return None;
    }
    let mut calls = 0;
    let mut guard = false;
    let mut conditional = false;
    loop {
        if matches!(
            n.kind(),
            "method_invocation" | "call" | "call_expression" | "invocation_expression"
        ) {
            calls += 1;
        }
        let parent = n.parent()?;
        if matches!(
            parent.kind(),
            "statement_block" | "block" | "compound_statement" | "statement_list"
        ) || parent == body
        {
            break;
        }
        conditional |= matches!(
            parent.kind(),
            "conditional_expression" | "ternary_expression"
        );
        guard |= parent.child_by_field_name("condition") == Some(n)
            || parent.kind() == "match_expression"
                && parent.child_by_field_name("value") == Some(n);
        n = parent;
    }
    let (start, end) = range(n);
    if end - start > 12 || n.byte_range().len() > 1050 || calls == 0 || !isolated(n, src) {
        return None;
    }
    if matches!(n.kind(), "switch_statement" | "switch_expression") {
        // A short guard on the discriminant can rule out an otherwise
        // visible case before the switch is reached.
        let mut lo = start;
        if let (Some(value), Some(prev)) =
            (n.child_by_field_name("condition"), n.prev_named_sibling())
        {
            if let Some(test) = prev.child_by_field_name("condition") {
                let mut names = HashSet::new();
                local_reads(value, src.as_bytes(), &mut names);
                if prev.kind() == "if_statement"
                    && end - range(prev).0 <= 12
                    && n.end_byte() - prev.start_byte() <= 1050
                    && isolated(prev, src)
                    && names.iter().any(|s| reads_value(test, src, s))
                {
                    lo = range(prev).0;
                }
            }
        }
        return Some((2, lo, end));
    }
    guard |= conditional && destination(n).is_some_and(|b| b.kind() == "identifier");
    if guard || calls > 1 || n.kind() == "tuple_expression" {
        Some((if guard { 2 } else { 1 }, start, end))
    } else {
        bound_use(n, src)
    }
}

// A method on a field is not a call on the current receiver. Verify the
// field's declared type separately before looking at the enclosing call.
fn nested_receiver(
    d: &Candidate,
    best: &Candidate,
    body: Node,
    src: &str,
) -> Option<(u8, usize, usize)> {
    if d.kind != "function_item" || best.owner.is_empty() || !d.same_scope(best) {
        return None;
    }
    let mut sites = Vec::new();
    for id in support::occurrences(body, src, &best.name).take(8) {
        let Some(access) = id.parent() else { continue };
        let Some((base, member)) = field::member(access) else {
            continue;
        };
        let Some((receiver, key)) = field::member(base) else {
            continue;
        };
        if member != id
            || text(receiver, src) != "self"
            || access.parent()?.child_by_field_name("function") != Some(access)
        {
            continue;
        }
        if let Some(span) = statement(id, body, src) {
            if edges::local_field(d, best, text(key, src)).is_some() {
                sites.push(span);
            }
        }
    }
    sites.into_iter().max()
}

// An explicit type-qualified call can be made from a different receiver.
// Require a local declaration and reject competing bindings in the caller.
fn associated(
    d: &Candidate,
    best: &Candidate,
    body: Node,
    src: &str,
) -> Option<(u8, usize, usize)> {
    let owner = qualified::owner(best);
    if owner.is_empty() || !d.same_scope(best) || !d.code.contains(owner) {
        return None;
    }
    let access = match best.kind.as_str() {
        "function_item" if edges::compatible_gates(d, best) => {
            edges::associated(best)?;
            "scoped_identifier"
        }
        "function_definition" if d.same_type(best) && best.path.extension()?.to_str()? == "py" => {
            let (source, tree) = best.snapshot()?;
            let root = tree.root_node();
            if support::module_bindings(root, source).contains_key(owner)
                || support::conditional_name(root, source, &[owner])
                || !best
                    .signature
                    .lines()
                    .any(|s| matches!(s.trim(), "@staticmethod" | "@classmethod"))
            {
                return None;
            }
            "attribute"
        }
        _ => return None,
    };
    let func = body.parent()?;
    if access == "scoped_identifier" {
        let mut parent = func.parent()?;
        if parent.kind() == "declaration_list" {
            parent = parent.parent()?;
            if parent.kind() != "impl_item"
                || parent
                    .child_by_field_name("type_parameters")
                    .is_some_and(|params| lexical::mentions(text(params, src), owner))
            {
                return None;
            }
            parent = parent.parent()?;
        }
        if parent.kind() != "source_file" {
            return None;
        }
    }
    let mut nodes = vec![func];
    let mut strongest = None;
    while let Some(node) = nodes.pop() {
        if matches!(
            node.kind(),
            "use_declaration" | "import_from_statement" | "import_statement"
        ) && (text(node, src).contains('*') || lexical::mentions(text(node, src), owner))
        {
            return None;
        }
        if node.kind().ends_with("identifier") && text(node, src) == owner {
            let target = node.parent()?;
            if target.kind() != access || target.named_child(0)? != node {
                return None;
            }
            if text(target.named_child(1)?, src) == best.name {
                let call = target.parent()?;
                if call.child_by_field_name("function") != Some(target) {
                    return None;
                }
                strongest = strongest.max(statement(node, body, src));
            }
        }
        nodes.extend(related::commonjs::named(node));
    }
    strongest
}

// A direct call can be the effect of a decision. Preserve a short
// conditional as a unit, including alternatives that explain when the
// call does not run. A nested callable has its own control flow.
fn guarded_effect(node: Node, body: Node, src: &str) -> Option<(u8, usize, usize)> {
    let ancestors = std::iter::successors(node.parent(), |p| p.parent()).take_while(|p| *p != body);
    if ancestors
        .clone()
        .any(|p| within::nested_function(p) || p.kind().contains("lambda"))
    {
        return None;
    }
    let is_if = |n: &Node| {
        matches!(
            n.kind(),
            "if_statement" | "if_expression" | "if" | "unless" | "if_modifier" | "unless_modifier"
        )
    };
    // A Swift guard can be the only conditional. Keep an enclosing if
    // when one already explains the additional precondition.
    let mut branch = ancestors
        .clone()
        .find(is_if)
        .or_else(|| ancestors.clone().find(|n| n.kind() == "guard_statement"))?;
    // An else-if is a child of the preceding if, sometimes through a
    // separate clause node. Starting there would hide the first test.
    while let Some(mut parent) = branch.parent() {
        if matches!(parent.kind(), "else_clause" | "elif_clause") {
            parent = parent.parent()?;
        }
        if !is_if(&parent) {
            break;
        }
        branch = parent;
    }
    let (lo, hi) = range(branch);
    (branch.child_by_field_name("condition").is_some()
        && hi - lo < 10
        && branch.byte_range().len() <= 900
        && isolated(branch, src))
    .then_some((0, lo, hi))
}

fn select(d: &Candidate, best: &Candidate) -> Option<(u8, usize, usize)> {
    d.with_body(|body, src| {
        let func = body.parent()?;
        let qualified = || associated(d, best, body, src);
        if !best.owner.is_empty() && !consumers::same_receiver(d, best) {
            return nested_receiver(d, best, body, src).or_else(qualified);
        }
        if !d.same_scope(best)
            || best.owner.is_empty()
                && d.kind == "function_item"
                && !edges::compatible_gates(d, best)
        {
            return None;
        }
        let mut options = Vec::new();
        let references = support::visit_references(func, src, None, |key, node, invoked| {
            if invoked && key.0 == best.name && d.can_call(best, key.1) && options.len() < 16 {
                options.push((key, node.start_byte(), statement(node, body, src)));
            }
        });
        let (references, _) =
            support::filter_enclosing_bindings(func, src, references, HashMap::new());
        options
            .iter()
            .filter(|(key, _, _)| references.get(key) == Some(&true))
            .filter_map(|(key, byte, span)| {
                let (score, lo, hi) = (*span)?;
                let node = body.descendant_for_byte_range(*byte, *byte + 1)?;
                // Keep short alternatives together if both invoke the
                // same helper. A single branch can hide the deciding test.
                for parent in std::iter::successors(node.parent(), |p| p.parent())
                    .take_while(|p| *p != body && p.byte_range().len() <= 1050)
                    .filter(|p| p.kind() == "if_statement")
                {
                    let (a, b) = range(parent);
                    if b - a <= 12
                        && a <= lo
                        && b >= hi
                        && isolated(parent, src)
                        && options.iter().any(|(k, other, _)| {
                            k == key && other != byte && parent.byte_range().contains(other)
                        })
                    {
                        return Some((score + 1, a, b));
                    }
                }
                Some((score, lo, hi))
            })
            .max()
            .or_else(qualified)
            .or_else(|| {
                options
                    .iter()
                    .filter(|(key, _, _)| references.get(key) == Some(&true))
                    .filter_map(|(_, byte, _)| {
                        let node = body.descendant_for_byte_range(*byte, *byte + 1)?;
                        guarded_effect(node, body, src)
                    })
                    .min_by_key(|&(_, lo, hi)| (hi - lo, lo))
            })
            .or_else(|| implicit::effect(d, best, body, src))
    })
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    name: &str,
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) {
    let (Some(best), Some(primary)) = (docs.first(), out.first()) else {
        return;
    };
    if !bare_compound(name)
        || best.test
        || best.ambiguous
        || options.dry_run
        || options.no_merge
        || !allowed.contains(&*best.path)
        || !matches!(
            primary.context_role,
            Some(ContextRole::Primary | ContextRole::Focused)
        )
        || primary.lines != best.lines
        || Path::new(&primary.file) != best.path.as_path()
        || options.max_results.is_some_and(|limit| out.len() >= limit)
        || docs.iter().skip(1).any(|d| d.exact_name && !d.test)
        || out
            .iter()
            .any(|r| r.context_role == Some(ContextRole::Related))
    {
        return;
    }
    if best.lexical_owner {
        property::append(out, best, options);
        return;
    }
    let mut hits = docs
        .iter()
        .skip(1)
        .filter(|d| {
            d.path == best.path
                && d.eligible
                && !d.test
                && d.code.len() <= 32000
                && d.code.contains(name)
                && !cooccurrence::overlap(d, out)
        })
        .take(16)
        .filter_map(|d| Some((d, select(d, best)?)))
        .collect::<Vec<_>>();
    // Keep existing uses of the return value ahead of a bare call, even
    // when the latter occurs more than once or its preview cannot fit.
    if hits.iter().any(|(_, (strength, _, _))| *strength > 0) {
        hits.retain(|(_, (strength, _, _))| *strength > 0);
    } else {
        let before = out.len();
        property::append(out, best, options);
        if hits.is_empty() || out.len() > before {
            return;
        }
    }
    if best.owner.is_empty() {
        let Some((src, tree)) = best.snapshot() else {
            return;
        };
        if support::module_bindings(tree.root_node(), src).contains_key(name)
            || support::uncertain_callable(tree.root_node(), src, name)
        {
            return;
        }
    }
    // Prefer a caller that forwards its own inputs to a caller that
    // supplies constants. The header explains where those values came from.
    hits.sort_by_cached_key(|(d, (strength, lo, hi))| {
        let inputs = d
            .with_body(|body, src| {
                let params = body.parent()?.child_by_field_name("parameters")?;
                let mut names = HashSet::new();
                local_reads(params, src.as_bytes(), &mut names);
                let line = d.code.lines().nth(lo.checked_sub(d.lines.0)?)?;
                Some(names.iter().filter(|p| lexical::mentions(line, p)).count())
            })
            .unwrap_or_default();
        (std::cmp::Reverse((*strength, inputs)), hi - lo)
    });
    for (d, (_, lo, hi)) in hits {
        let whole = navigation::readable(d, d.lines, false);
        if d.header_lines > 6
            || !whole
                && (!navigation::readable(
                    d,
                    (d.lines.0, d.lines.0 + d.header_lines.saturating_sub(1)),
                    false,
                ) || !navigation::readable(d, (lo, hi), false)
                    || !navigation::readable(d, (d.lines.1, d.lines.1), false))
        {
            continue;
        }
        let mut hit = result(d, ContextRole::Related, intent);
        let extra = inputs::guarded(d, lo, hi).unwrap_or_default();
        let compact = |with_inputs: bool| {
            super::super::search_output::compact_rows(
                d.lines,
                d.code.lines().enumerate().filter_map(|(i, row)| {
                    let n = d.lines.0 + i;
                    (i < d.header_lines
                        || (lo..=hi).contains(&n)
                        || with_inputs && extra.contains(&n)
                        || n == d.lines.1 && row.trim() == "}")
                        .then_some((n, row))
                }),
            )
        };
        let minimal = compact(false);
        // An omission marker can be more expensive than a short fallback.
        if !whole
            || minimal.len() < hit.code.len() && d.lines.1 - d.lines.0 >= 12
            || !instantiation::cost(out, std::slice::from_ref(&hit), options)
                .is_some_and(|n| n <= 300)
        {
            hit.code = minimal;
            if !extra.is_empty() {
                let mut expanded = hit.clone();
                expanded.code = compact(true);
                if instantiation::cost(out, std::slice::from_ref(&expanded), options)
                    .is_some_and(|n| n <= 300)
                {
                    hit = expanded;
                }
            }
        }
        if instantiation::cost(out, std::slice::from_ref(&hit), options).is_some_and(|n| n <= 300) {
            hit.rank = Some(out.len() + 1);
            out.push(hit);
            return;
        }
    }
}
