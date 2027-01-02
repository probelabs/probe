//! Preserve small syntax units around a literal value in an ordinary outline.
//! Anchor every extension in a ranked hit. Keep the normal outline when space is tight.
use super::super::{definitions, support};
use super::*;

mod inputs;

type Lines = Vec<(usize, OutlineLineType)>;

pub(super) fn complete(
    query: &str,
    section: &[&SearchResult],
    src: &OutlineSource,
    base: &[OutlineRow],
    budget: &mut OutlineBudget,
    render: impl Fn(Lines) -> Vec<OutlineRow>,
    fits: impl Fn(&[OutlineRow], &mut OutlineBudget) -> bool,
) -> Option<Vec<OutlineRow>> {
    let room = 20usize.saturating_sub(budget.value_rows);
    let mut bytes = budget.value_bytes;
    if room == 0
        || bytes >= 2048
        || base.len() > 1024
        || src.text.len() > 512 * 1024
        || section.iter().any(|r| r.context_role.is_some())
        || crate::language::is_test_file(Path::new(&section.first()?.file))
    {
        return None;
    }
    let tree = src.tree.as_ref()?;
    let language = src.language.as_deref()?;
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }
    let mut shown: BTreeMap<_, _> = base
        .iter()
        .filter_map(|r| Some((r.number?, r.kind)))
        .collect();
    let access = query.split_once('.');
    let identifier = access.map_or(query, |(receiver, _)| receiver);
    let anchors: Vec<_> = shown
        .keys()
        .copied()
        .filter(|&line| src.lines[line - 1].contains(identifier))
        .take(32)
        .collect();
    let before = shown.len();
    let mut calls = Vec::new();
    let mut exits = Vec::new();
    let mut functions = HashSet::new();
    for line in anchors {
        let row = src.lines[line - 1];
        if row.len() > 2048 {
            continue;
        }
        for (column, _) in row.match_indices(identifier).take(8) {
            let Some(id) = root.named_descendant_for_point_range(
                Point::new(line - 1, column),
                Point::new(line - 1, column + identifier.len()),
            ) else {
                continue;
            };
            let identifier_node = id.kind().ends_with("identifier");
            if !(identifier_node || matches!(id.kind(), "constant" | "name"))
                || support::text(id, src.text) != identifier
            {
                continue;
            }
            // PHP names and Ruby constants can identify a predicate too.
            // Keep ordinary value tracing limited to its original node types.
            if access.is_none() && exits.len() < 8 {
                if let Some(exit) = outcome(id) {
                    if exits.last().is_none_or(|&(_, prev)| prev != exit) {
                        exits.push((id, exit));
                    }
                }
            }
            if !identifier_node {
                continue;
            }
            let mut add = |unit: Node| {
                let (lo, hi) = support::range(unit);
                if hi.saturating_sub(lo) > 10
                    || unit.byte_range().len() > 768
                    || unit.descendant_count() > 180
                {
                    return false;
                }
                let mut missing = 0;
                let mut cost = 0;
                for n in (lo..=hi).filter(|r| !shown.contains_key(r)) {
                    missing += 1;
                    cost += src.lines[n - 1].len() + 1;
                }
                if missing == 0 {
                    return true;
                }
                if bytes + cost > 2048
                    || missing + shown.len() > before + room
                    || !completion::isolated(unit, src.text)
                    || access.is_none() && !invocation::covered(unit, section, src)
                    || !definitions::test_free(tree, src.text, language, (lo, hi))
                    || nested_body(unit)
                {
                    return false;
                }
                bytes += cost;
                for n in lo..=hi {
                    shown.entry(n).or_insert(OutlineLineType::NestedContext);
                }
                true
            };
            if let Some((receiver, member)) = access {
                // Some parsers return just the matching statement. Verify
                // that exact source span before walking its direct siblings
                // in the same block of this snapshot.
                if id.kind() != "identifier" || !invocation::covered(id, section, src) {
                    continue;
                }
                if let Some(field) = super::super::instance::bound_field(id, member, src.text) {
                    bound_conditions(id, field, src, &mut add);
                    continue;
                }
                let Some(parent) = id.parent().filter(|p| {
                    super::super::instance::is_access(p.kind()) && p.named_child(0) == Some(id)
                }) else {
                    continue;
                };
                // The member may be separated by punctuation or a line wrap.
                let field = ["property", "field", "attribute", "name"]
                    .iter()
                    .find_map(|key| parent.child_by_field_name(key));
                if field.is_some_and(|f| {
                    f.kind().ends_with("identifier") && support::text(f, src.text) == member
                }) {
                    nearby(id, receiver, src, &mut add);
                }
                continue;
            }
            if let Some(f) = invocation::enclosing(src, line) {
                functions.insert(f.id());
            }
            follow(id, src, &mut |unit| {
                add(unit);
            });
            if calls.len() < 8 {
                if let Some(call) = inputs::consumer(id) {
                    if calls.last() != Some(&call) {
                        calls.push(call);
                    }
                }
            }
        }
    }
    // Keep the existing completion independent. A rejected argument slice
    // must not remove a smaller initializer or guard that already fits.
    let added = shown.len() - before;
    let mut normal = None;
    if added > 0 {
        let next = render(shown.iter().map(|(&n, &kind)| (n, kind)).collect());
        if !continuity::preserves(base, &next, src) || !fits(&next, budget) {
            return None;
        }
        budget.value_rows += added;
        budget.value_bytes = bytes;
        normal = Some(next);
    }
    if access.is_some() {
        return normal;
    }
    let start = shown.len();
    // A visible decision can itself consume a value selected by an
    // earlier branch. Only repair already displayed, incomplete branches.
    let guards = base.iter().take(160).filter_map(|row| {
        let line = row.number?;
        let mut n = src.node_at(line)?;
        for _ in 0..5 {
            if is_guard(n.kind()) && support::range(n).0 == line && guard_input(n).is_some() {
                return functions
                    .contains(&invocation::enclosing(src, line)?.id())
                    .then_some(n);
            }
            n = n.parent()?;
        }
        None
    });
    let candidates = calls.into_iter().map(|n| (n, false)).chain(
        guards
            .take(if functions.is_empty() { 0 } else { 12 })
            .map(|n| (n, true)),
    );
    for (call, condition) in candidates {
        let extra = inputs::argument_rows(call, src, section, &shown, condition);
        if extra.is_empty() || shown.len() + extra.len() > before + room {
            continue;
        }
        let cost: usize = extra.iter().map(|n| src.lines[n - 1].len() + 1).sum();
        if bytes + cost <= 2048 {
            bytes += cost;
            for n in extra {
                shown.insert(n, OutlineLineType::NestedContext);
            }
        }
    }
    let added = shown.len() - start;
    if added != 0 {
        let next = render(shown.iter().map(|(&n, &k)| (n, k)).collect());
        if continuity::preserves(normal.as_deref().unwrap_or(base), &next, src)
            && fits(&next, budget)
        {
            budget.value_rows += added;
            budget.value_bytes = bytes;
            normal = Some(next);
        }
    }
    // A decision can lose the last statement before a closing brace, or
    // the body of a neighboring branch. Try the short gaps after existing
    // dependencies so they cannot displace a higher-priority expansion.
    let previous = normal.as_deref().unwrap_or(base);
    let mut rows: BTreeMap<_, _> = previous
        .iter()
        .filter_map(|r| Some((r.number?, r.kind)))
        .collect();
    let mut gaps: Vec<_> = rows
        .keys()
        .copied()
        .zip(rows.keys().copied().skip(1))
        .filter(|(a, b)| (2..=5).contains(&(b - a)))
        .collect();
    gaps.sort_by_key(|(a, b)| b - a);
    let mut added = 0;
    let mut cost = 0;
    for (a, b) in gaps.into_iter().take(24) {
        let count = b - a - 1;
        if added + count > 8 || added + count + budget.value_rows > 20 {
            break;
        }
        let gap = &src.lines[a..b - 1];
        let size = gap.iter().map(|s| s.len() + 1).sum::<usize>();
        if cost + size > 512 || budget.value_bytes + cost + size > 2048 {
            continue;
        }
        let Some(f) = invocation::enclosing(src, a) else {
            continue;
        };
        if !std::iter::successors(Some(f), |n| n.parent()).any(|n| functions.contains(&n.id()))
            || b > support::range(f).1
            || !section.iter().any(|r| {
                r.lines.0 > 0
                    && r.lines.0 <= a + 1
                    && r.lines.1 >= b - 1
                    && src
                        .lines
                        .get(r.lines.0 - 1..r.lines.1)
                        .is_some_and(|s| r.code.lines().eq(s.iter().copied()))
            })
            || linked_gap(src, a, b, query).is_none()
            || !definitions::test_free(tree, src.text, language, (a + 1, b - 1))
        {
            continue;
        }
        for n in a + 1..b {
            rows.insert(n, OutlineLineType::NestedContext);
        }
        added += count;
        cost += size;
    }

    // A visible predicate can lose its entire return. Give existing
    // repairs priority, then finish at most one queried branch.
    let mut restored = None;
    if added == 0 {
        for (id, exit) in exits {
            let Some((lo, hi)) = outcome_gap(id, exit, src, section, &rows) else {
                continue;
            };
            let size = src.lines[lo - 1..hi]
                .iter()
                .map(|s| s.len() + 1)
                .sum::<usize>();
            let count = hi + 1 - lo;
            if size > 512
                || budget.value_rows + count > 20
                || budget.value_bytes + size > 2048
                || !definitions::test_free(tree, src.text, language, (lo, hi))
            {
                continue;
            }
            for n in lo..=hi {
                rows.insert(n, OutlineLineType::NestedContext);
            }
            restored = Some(lo..=hi);
            added = count;
            cost = size;
            break;
        }
    }
    if added > 0 {
        let next = render(rows.into_iter().collect());
        // Rendering may filter individual rows in a mixed section.
        if restored.is_some_and(|span| !rendered(&next, span, src)) {
            return normal;
        }
        if continuity::preserves(previous, &next, src) && fits(&next, budget) {
            budget.value_rows += added;
            budget.value_bytes += cost;
            return Some(next);
        }
    }
    normal
}

fn rendered(
    rows: &[OutlineRow],
    mut span: std::ops::RangeInclusive<usize>,
    src: &OutlineSource,
) -> bool {
    let mut shown = rows.iter();
    span.all(|n| {
        shown
            .find(|row| row.number == Some(n))
            .is_some_and(|row| row.text.trim() == src.lines[n - 1].trim())
    })
}

// A Ruby block belongs to its call. Other grammars use the same
// node type for the ordinary body of an if statement.
fn branch_callable(node: Node) -> bool {
    continuity::callable(node.kind())
        || node.kind() == "do_block"
        || node.kind() == "block" && node.parent().is_some_and(|p| p.kind() == "call")
}

// Verify the occurrence is in the predicate or pattern itself. A
// reference in a nested function or a neighboring branch is insufficient.
fn outcome(id: Node) -> Option<Node> {
    let branch = std::iter::successors(id.parent(), |n| n.parent())
        .take(16)
        .take_while(|n| !branch_callable(*n))
        .find(|n| is_guard(n.kind()))?;
    let (test, body) = match branch.kind() {
        "if_statement" | "if_expression" | "if" | "elif_clause" => ("condition", "consequence"),
        "match_arm" => ("pattern", "value"),
        _ => return None,
    };
    if !branch
        .child_by_field_name(test)?
        .byte_range()
        .contains(&id.start_byte())
    {
        return None;
    }
    let body = branch
        .child_by_field_name(body)
        .or_else(|| branch.child_by_field_name("body"))
        .or_else(|| {
            // Swift gives the body no field name. Only use the first
            // statements node after the predicate, never an else block.
            let open = branch.child_by_field_name(test)?.next_sibling()?;
            let node = open.next_sibling()?;
            (open.kind() == "{" && node.kind() == "statements").then_some(node)
        })?;
    if matches!(body.kind(), "then" | "statements") {
        let last = body.named_child(body.named_child_count().checked_sub(1)?)?;
        return (last.kind() == "return"
            || last.kind() == "control_transfer_statement" && last.child(0)?.kind() == "return")
            .then_some(last);
    }
    exit_node(body)
}

// Include a preceding binding only if this exit reads it. Both sides
// of the missing interval must already be visible in this section.
fn outcome_gap(
    id: Node,
    exit: Node,
    src: &OutlineSource,
    section: &[&SearchResult],
    rows: &BTreeMap<usize, OutlineLineType>,
) -> Option<(usize, usize)> {
    let (mut first, last) = support::range(exit);
    if last - first >= 10
        || exit.byte_range().len() > 512
        || exit.descendant_count() > 160
        || !rows.contains_key(&(last + 1))
        || rows.range(first..=last).next().is_some()
        || !completion::isolated(exit, src.text)
        || contains_body(exit, branch_callable)
    {
        return None;
    }
    let mut start = exit;
    if !rows.contains_key(&(first - 1)) {
        let binding = exit.prev_named_sibling()?;
        start = binding;
        first = support::range(binding).0;
        if last - first >= 10
            || !rows.contains_key(&(first - 1))
            || rows.range(first..=last).next().is_some()
            || binding.descendant_count() > 160
            || binding.byte_range().len() > 512
            || !completion::isolated(binding, src.text)
            || contains_body(binding, branch_callable)
            || (decision_span(binding, first, src.text.as_bytes()) != Some((first, last))
                && !returns_local(binding, exit, src.text))
        {
            return None;
        }
    }
    if !invocation::covered(exit, section, src)
        || start != exit && !invocation::covered(start, section, src)
    {
        // Some parsers select the predicate and a later statement as
        // separate hits. Both must agree with this snapshot. Only bridge
        // from the immediate sibling in the same branch.
        let previous = start.prev_named_sibling()?;
        if section.len() < 2
            || section
                .iter()
                .any(|r| r.lines.0 <= last && r.lines.1 >= first)
            || support::range(previous).1 + 1 != first
            || !invocation::covered(id, section, src)
            || !section.iter().any(|r| {
                r.lines.0 > support::range(id).1 && invocation::covered(previous, &[*r], src)
            })
        {
            return None;
        }
    }
    Some((first, last))
}

// Some grammars wrap a local declaration or return in extra nodes.
// Accept only a single local returned verbatim in these cases.
fn returns_local(write: Node, exit: Node, source: &str) -> bool {
    let name = match write.kind() {
        "local_declaration_statement" => write
            .named_child(0)
            .filter(|d| d.kind() == "variable_declaration" && d.named_child_count() == 2)
            .and_then(|d| d.named_child(1))
            .and_then(|d| d.child_by_field_name("name")),
        "property_declaration" => {
            let mut cursor = write.walk();
            let mut names = write.children_by_field_name("name", &mut cursor);
            let first = names.next();
            first
                .filter(|_| names.next().is_none())
                .and_then(|n| n.child_by_field_name("bound_identifier"))
        }
        _ => single_binding(write),
    };
    let Some(name) = name.filter(|n| {
        matches!(
            n.kind(),
            "identifier" | "simple_identifier" | "variable_name"
        )
    }) else {
        return false;
    };
    let Some(value) = exit.named_child(0) else {
        return false;
    };
    matches!(
        exit.kind(),
        "return" | "return_statement" | "control_transfer_statement"
    ) && exit.named_child_count() == 1
        && support::text(name, source) == support::text(value, source)
}

fn linked_gap(src: &OutlineSource, a: usize, b: usize, query: &str) -> Option<()> {
    let after = src.node_at(b)?;
    // An empty-looking branch next to the queried alternative hides
    // the difference between the two outcomes.
    if let Some(branch) = std::iter::successors(Some(after), |n| n.parent())
        .take_while(|p| support::range(*p).0 == b)
        .find(|p| p.kind() == "elif_clause")
    {
        let parent = branch.parent()?;
        let first = parent.child_by_field_name("consequence")?;
        if support::range(parent.child_by_field_name("condition")?).1 == a
            && support::range(first).1 < b
            && !nested_body(first)
            && support::occurrences(branch.child_by_field_name("condition")?, src.text, query)
                .next()
                .is_some()
        {
            return Some(());
        }
    }
    // One complete statement surrounded by blank lines or comments.
    let mut step = None;
    for n in a + 1..b {
        if src.lines[n - 1].trim().is_empty() {
            continue;
        }
        let node = src.node_at(n)?;
        if is_comment_node(&node) {
            continue;
        }
        let stmt = std::iter::successors(Some(node), |n| n.parent())
            .take_while(|p| support::range(*p).0 > a && support::range(*p).1 < b)
            .last()?;
        if step.replace(stmt).is_some_and(|old| old != stmt) {
            return None;
        }
    }
    let stmt = step?;
    if !completion::isolated(stmt, src.text) || nested_body(stmt) {
        return None;
    }
    let call = statement(stmt);
    if !matches!(call.kind(), "call" | "call_expression") {
        return None;
    }
    fn receiver(n: Node<'_>) -> Option<Node<'_>> {
        ["operand", "object", "value"]
            .into_iter()
            .find_map(|field| n.child_by_field_name(field))
    }
    let id = receiver(call.child_by_field_name("function")?)
        .or_else(|| call.child_by_field_name("arguments")?.named_child(0))?;
    if id.kind() != "identifier" {
        return None;
    }
    // Keep the operation on the same receiver as the previous statement.
    // An identically spelled comment or string is not a field access.
    let prev = std::iter::successors(stmt.prev_named_sibling(), |n| n.prev_named_sibling())
        .take(5)
        .find(|n| !is_comment_node(n))?;
    if support::range(prev).1 != a || prev.descendant_count() > 128 {
        return None;
    }
    let mut stack = vec![prev];
    let mut cursor = prev.walk();
    while let Some(node) = stack.pop() {
        if matches!(
            node.kind(),
            "selector_expression"
                | "field_expression"
                | "member_expression"
                | "attribute"
                | "field_access"
        ) && receiver(node)
            .is_some_and(|object| support::text(object, src.text) == support::text(id, src.text))
        {
            return Some(());
        }
        stack.extend(node.named_children(&mut cursor));
    }
    None
}

fn nested_body(node: Node) -> bool {
    contains_body(node, |n| is_function(n.kind()))
}

fn contains_body(node: Node, callable: impl Fn(Node) -> bool) -> bool {
    let mut stack = vec![node];
    let mut cursor = node.walk();
    while let Some(n) = stack.pop() {
        if callable(n) || matches!(n.kind(), "class_definition" | "class_declaration") {
            return true;
        }
        stack.extend(n.named_children(&mut cursor));
    }
    false
}

fn simple(node: Node) -> bool {
    matches!(
        node.kind(),
        "const_item"
            | "static_item"
            | "const_declaration"
            | "lexical_declaration"
            | "variable_declaration"
            | "let_declaration"
            | "export_statement"
            | "local_variable_declaration"
            | "assignment"
            | "expression_statement"
            | "short_var_declaration"
            | "assignment_statement"
            | "declaration"
            | "field_declaration"
            | "return_statement"
            | "return_expression"
    )
}

fn read_names<'a>(node: Node, src: &'a str) -> HashSet<&'a str> {
    let mut names = HashSet::new();
    if node.descendant_count() <= 180 {
        identifiers(node, src.as_bytes(), &mut names);
    }
    names
}

// Require an actual value in common. Two branches calling the same
// helper, or looking at different attributes of the same object, need
// not be related. Collect only plain unqualified operands for this test.
fn operands<'a>(node: Node, src: &'a str) -> HashSet<&'a str> {
    let mut out = HashSet::new();
    if node.descendant_count() <= 180 {
        let mut stack = vec![node];
        let mut cursor = node.walk();
        while let Some(n) = stack.pop() {
            if n.kind() == "identifier" {
                out.insert(support::text(n, src));
            } else if !is_function(n.kind())
                && !matches!(
                    n.kind(),
                    "attribute"
                        | "field_expression"
                        | "member_expression"
                        | "field_access"
                        | "selector_expression"
                )
            {
                let callee = n.child_by_field_name("function");
                stack.extend(
                    n.named_children(&mut cursor)
                        .filter(|child| Some(*child) != callee),
                );
            }
        }
    }
    out
}

fn enclosing_statement(node: Node) -> Node {
    node.parent()
        .filter(|p| p.kind() == "expression_statement")
        .unwrap_or(node)
}

// Only a const object pattern guarantees that references in later
// sibling conditions still denote this binding. Do not descend into
// branch bodies to look for other uses of the same name.
fn bound_conditions(
    id: Node,
    field: Node,
    src: &OutlineSource,
    add: &mut impl FnMut(Node) -> bool,
) {
    let Some(stmt) = id.parent().and_then(|d| d.parent()) else {
        return;
    };
    if stmt.kind() != "lexical_declaration" || !stmt.child(0).is_some_and(|t| t.kind() == "const") {
        return;
    }
    let mut local = field;
    if field.kind() == "pair_pattern" {
        let Some(alias) = field.child_by_field_name("value") else {
            return;
        };
        local = alias;
    }
    if matches!(
        local.kind(),
        "assignment_pattern" | "object_assignment_pattern"
    ) {
        let Some(lhs) = local.named_child(0) else {
            return;
        };
        local = lhs;
    }
    if !matches!(
        local.kind(),
        "identifier" | "shorthand_property_identifier_pattern"
    ) || !add(stmt)
    {
        return;
    }
    let name = support::text(local, src.text);
    for sibling in
        std::iter::successors(stmt.next_named_sibling(), |n| n.next_named_sibling()).take(16)
    {
        if is_exit(sibling) {
            break;
        }
        let Some(test) = decision(sibling) else {
            continue;
        };
        if test.descendant_count() > 100 || nested_body(test) {
            continue;
        }
        let mut reads = HashSet::new();
        local_reads(test, src.text.as_bytes(), &mut reads);
        if reads.contains(name) && !add(sibling) {
            break;
        }
    }
}

// Keep a short decision together only when the access is in its condition
// or the condition directly reads a result. A use inside one branch is
// not evidence for including other branches.
fn decision(node: Node) -> Option<Node> {
    let node = statement(node);
    (matches!(node.kind(), "if_statement" | "if_expression" | "if")
        && node.end_position().row - node.start_position().row <= 7)
        .then(|| node.child_by_field_name("condition"))?
}

// Walk only adjacent statements in this block. The receiver may supply a
// local result which is returned after a final operation on the receiver.
fn nearby(id: Node, receiver: &str, src: &OutlineSource, add: &mut impl FnMut(Node) -> bool) {
    let mut anchor = id;
    for parent in std::iter::successors(id.parent(), |p| p.parent()).take(16) {
        if is_guard(parent.kind()) {
            if decision(parent) == Some(anchor) {
                add(parent);
            }
            return;
        }
        if is_function(parent.kind()) {
            return;
        }
        if matches!(
            parent.kind(),
            "block"
                | "statement_block"
                | "statement_list"
                | "compound_statement"
                | "body_statement"
        ) {
            steps(anchor, receiver, src, add);
            return;
        }
        anchor = parent;
    }
}

fn steps(anchor: Node, receiver: &str, src: &OutlineSource, add: &mut impl FnMut(Node) -> bool) {
    let safe = |n: Node| {
        n.byte_range().len() <= 768
            && n.descendant_count() <= 180
            && !inputs::unsupported(n, src.text, &HashSet::new())
    };
    let field = |n: Node| {
        matches!(
            n.kind(),
            "attribute"
                | "selector_expression"
                | "member_expression"
                | "field_expression"
                | "field_access"
        ) && n
            .named_child(0)
            .is_some_and(|obj| support::text(obj, src.text) == receiver)
    };
    if !simple(anchor) || !safe(anchor) || !add(anchor) {
        return;
    }
    if target(anchor).is_some_and(|n| n.kind() != "identifier" && !field(n)) {
        return;
    }
    let name = |n: Node| {
        target(n)
            .filter(|lhs| lhs.kind() == "identifier")
            .map(|lhs| support::text(lhs, src.text))
    };
    let siblings = |before| {
        std::iter::successors(Some(anchor), move |n| {
            if before {
                n.prev_named_sibling()
            } else {
                n.next_named_sibling()
            }
        })
        .skip(1)
        .take(6)
        .filter(|n| !is_comment_node(n))
    };
    // Only follow writes to other fields when this block acquired the
    // receiver. Sharing an object in a constructor isn't a value dependency.
    let mut setup = Vec::new();
    let mut acquired = false;
    for prev in siblings(true) {
        if !simple(prev) || !safe(prev) || is_exit(prev) {
            break;
        }
        let lhs = name(prev);
        if lhs == Some(receiver) {
            acquired = true;
            setup.push(prev);
            break;
        }
        if let Some(x) = target(prev).filter(|_| lhs.is_none()) {
            if !field(x) {
                break;
            }
        } else {
            let mut reads = HashSet::new();
            local_reads(prev, src.text.as_bytes(), &mut reads);
            if !reads.contains(receiver) {
                break;
            }
        }
        setup.push(prev);
    }
    let mut values = HashSet::new();
    let result = name(anchor);
    for prev in setup {
        if !acquired
            && (target(prev).is_some() && name(prev).is_none()
                || result.is_some() && result != Some(receiver))
        {
            break;
        }
        if !add(prev) {
            break;
        }
        if let Some(x) = name(prev) {
            if x != receiver && result.is_none() {
                values.insert(x);
            }
        }
    }
    if is_exit(anchor) || result == Some(receiver) {
        return;
    }
    values.extend(result);
    if acquired {
        values.insert(receiver);
    }
    for next in siblings(false) {
        if !safe(next) {
            break;
        }
        let mut reads = HashSet::new();
        if let Some(condition) = decision(next) {
            local_reads(condition, src.text.as_bytes(), &mut reads);
            if !reads.is_disjoint(&values) {
                add(next);
            }
            break;
        }
        if !simple(next) {
            break;
        }
        let lhs = name(next);
        if lhs.is_some_and(|x| x == receiver || values.contains(x)) {
            break;
        }
        if let Some(x) = target(next).filter(|_| lhs.is_none()) {
            if !acquired || !field(x) {
                break;
            }
        } else {
            local_reads(next, src.text.as_bytes(), &mut reads);
            if reads.is_disjoint(&values) {
                break;
            }
        }
        if !add(next) || is_exit(next) {
            break;
        }
        values.extend(lhs);
    }
}

fn follow(id: Node, src: &OutlineSource, add: &mut impl FnMut(Node)) {
    let mut local = None;
    let mut use_site = None;
    for node in std::iter::successors(id.parent(), |n| n.parent()).take(16) {
        if is_function(node.kind()) || node.kind().contains("string") || is_comment_node(&node) {
            break;
        }
        if simple(node) {
            use_site.get_or_insert(node);
            add(node);
            // A compact declaration can depend on the preceding binding.
            // Only consider the immediate sibling, in this lexical scope.
            if let Some(prev) = node.prev_named_sibling() {
                if let Some(lhs) = target(prev) {
                    if lhs.kind() == "identifier"
                        && read_names(node, src.text).contains(support::text(lhs, src.text))
                    {
                        add(prev);
                    }
                }
            }
            if let Some(lhs) = target(node) {
                if lhs.kind() == "identifier"
                    && lhs.end_byte() <= id.start_byte()
                    && lhs.parent().is_some_and(|p| {
                        p.child_by_field_name("value")
                            .or_else(|| p.child_by_field_name("right"))
                            .is_some_and(|rhs| rhs.byte_range().contains(&id.start_byte()))
                    })
                {
                    local = Some((node, lhs));
                }
            }
        }
        if is_guard(node.kind()) {
            add(node);
            // A hit can end at the beginning of the alternative, with the
            // first arm in range. Recover just that self-contained body.
            if let Some(body) = node.child_by_field_name("consequence") {
                if body.start_position().row > node.start_position().row && body.kind() == "block" {
                    add(body);
                }
            }
            if matches!(node.kind(), "except_clause" | "catch_clause") {
                // An exception path explains the failure of its own try.
                // Only show both when that protected statement is small.
                if let Some(parent) = node.parent().filter(|p| p.kind() == "try_statement") {
                    add(parent);
                }
                break;
            }
            let guard = enclosing_statement(node);
            // Preserve the alternative reached after a break/return, or
            // the next calculation using one of the guarded values.
            if let Some(next) = guard.next_named_sibling() {
                let exit = matches!(
                    statement(next).kind(),
                    "return_statement"
                        | "return_expression"
                        | "throw_statement"
                        | "raise_statement"
                );
                // Sharing an incidental argument with the body (for
                // instance two calls on a request) is too weak. Require
                // a value from the condition or the final assignment.
                let values = operands(next, src.text);
                let shared = node
                    .child_by_field_name("condition")
                    .is_some_and(|condition| !values.is_disjoint(&read_names(condition, src.text)))
                    || branch_value(node)
                        .is_some_and(|lhs| values.contains(support::text(lhs, src.text)));
                let exit = exit
                    && (early_exit_guard(guard)
                        || receiver_call(statement(next)).is_some_and(|receiver| {
                            read_names(node, src.text).contains(support::text(receiver, src.text))
                        }));
                if exit || (shared && (is_guard(statement(next).kind()) || simple(next))) {
                    add(next);
                }
            }
            // Rust blocks can return a final call without a return keyword.
            // A use inside a large nested loop can feed that result.
            if let Some(site) = use_site {
                if let Some(tail) = tail_call(guard) {
                    if !operands(tail, src.text).is_disjoint(&operands(site, src.text)) {
                        add(tail);
                    }
                }
            }
            break;
        }
    }
    if let Some((decl, lhs)) = local {
        // Stay adjacent. Even an intervening expression may rebind the
        // value through destructuring, an update or a nested assignment.
        if let Some(next) = decl.next_named_sibling() {
            if simple(next)
                && !is_guard(statement(next).kind())
                && target(next).is_none()
                && read_names(next, src.text).contains(support::text(lhs, src.text))
            {
                add(next);
            }
        }
    }
}

// Follow a direct assignment at the end of a branch. A new declaration
// can be local to the branch, so never use one as a link outside it.
fn branch_value(guard: Node) -> Option<Node> {
    let mut last = guard.child_by_field_name("consequence")?;
    for _ in 0..2 {
        if matches!(
            last.kind(),
            "block" | "statement_block" | "statement_list" | "compound_statement"
        ) {
            last = last.named_child(last.named_child_count().checked_sub(1)?)?;
        }
    }
    if !matches!(
        statement(last).kind(),
        "assignment" | "assignment_expression" | "assignment_statement"
    ) {
        return None;
    }
    target(last).filter(|lhs| lhs.kind() == "identifier")
}

// A guard can adjust a field before returning a method of that object.
fn receiver_call(exit: Node) -> Option<Node> {
    let value = exit.named_child(0)?;
    let call = if value.kind() == "expression_list" && value.named_child_count() == 1 {
        value.named_child(0)?
    } else {
        value
    };
    let callee = call.child_by_field_name("function")?;
    match callee.kind() {
        "member_expression" | "attribute" | "selector_expression" | "field_expression" => {
            callee.named_child(0)
        }
        _ => None,
    }
}

fn target(node: Node) -> Option<Node> {
    match node.kind() {
        "const_item" | "static_item" => node.child_by_field_name("name"),
        _ => single_binding(node),
    }
}

// Ascend only through final statements of guard bodies. Never leave
// a function, traverse an alternative, or search beyond a sibling.
fn tail_call(mut guard: Node) -> Option<Node> {
    for _ in 0..3 {
        let body = guard.parent()?;
        if body.kind() != "block" {
            break;
        }
        if let Some(next) = guard.next_named_sibling() {
            return (next.kind() == "call_expression" && next.next_named_sibling().is_none())
                .then_some(next);
        }
        let outer = body.parent()?;
        if !is_guard(outer.kind()) || outer.child_by_field_name("alternative").is_some() {
            break;
        }
        guard = enclosing_statement(outer);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extra(file: &str, text: &str, anchor: usize, cap: usize) -> Vec<usize> {
        let src = OutlineSource::new(file, text);
        let hit = SearchResult {
            file: file.to_owned(),
            lines: (1, src.lines.len()),
            code: text.into(),
            ..Default::default()
        };
        let render = |lines: Lines| {
            lines
                .into_iter()
                .map(|(n, kind)| OutlineRow {
                    text: src.lines[n - 1].to_string(),
                    number: Some(n),
                    kind,
                })
                .collect::<Vec<_>>()
        };
        let base = render(vec![(anchor, OutlineLineType::MatchedLine)]);
        let mut budget = OutlineBudget {
            max_bytes: Some(cap),
            ..Default::default()
        };
        let rows = complete(
            "MAX_SIZE",
            &[&hit],
            &src,
            &base,
            &mut budget,
            render,
            |rows, b| invocation::fits(rows, b, &[], &HashMap::new(), false),
        )
        .unwrap_or_default();
        let added: Vec<_> = rows
            .iter()
            .filter_map(|r| r.number)
            .filter(|n| *n != anchor)
            .collect();
        assert_eq!(budget.value_rows, added.len());
        added
    }

    #[test]
    fn only_complete_a_direct_exit_of_the_selected_condition() {
        fn gap(file: &str, text: &str, shown: &[usize]) -> Option<(usize, usize)> {
            let src = OutlineSource::new(file, text);
            let hit = SearchResult {
                file: file.into(),
                lines: (1, src.lines.len()),
                code: text.into(),
                ..Default::default()
            };
            let offset = text.find("LIMIT_MODE")?;
            let root = src.tree.as_ref()?.root_node();
            assert!(!root.has_error(), "{text}");
            let id = root.named_descendant_for_byte_range(offset, offset + "LIMIT_MODE".len())?;
            let rows = shown
                .iter()
                .map(|&n| (n, OutlineLineType::NestedContext))
                .collect();
            outcome_gap(id, outcome(id)?, &src, &[&hit], &rows)
        }

        let go = "package kiln\nfunc cost() int {\n if LIMIT_MODE {\n  log()\n  delay := next()\n  return delay\n }\n return 0\n}";
        assert_eq!(gap("kiln.go", go, &[3, 4, 7]), Some((5, 6)));
        assert_eq!(gap("kiln.go", go, &[3, 4, 5, 7]), Some((6, 6)));
        assert!(gap("kiln.go", go, &[3, 4]).is_none());
        assert!(gap(
            "kiln.go",
            &go.replace("return delay", "return 0"),
            &[3, 4, 7]
        )
        .is_none());
        let rust = "fn cost() -> i32 {\n match mode {\n LIMIT_MODE => {\n  return adjust(\n   time,\n  );\n }\n _ => 0\n }\n}";
        assert_eq!(gap("kiln.rs", rust, &[3, 7]), Some((4, 6)));
        assert!(gap("kiln.rs", rust, &[3, 5, 7]).is_none());

        for body in [
            "if (check(() => LIMIT_MODE)) {\n return 3;\n}",
            "if (enabled) {\n log(LIMIT_MODE);\n return 3;\n}",
            "if (LIMIT_MODE) {\n return { run() { return 3; } };\n}",
            "if (LIMIT_MODE) {\n return values.map(v => v.cost);\n}",
            "if (!LIMIT_MODE) {\n log();\n} else {\n return 3;\n}",
        ] {
            let code = format!("function cost() {{\n{body}\n}}");
            let line = code[..code.find("return").unwrap()].lines().count();
            assert!(
                gap("kiln.ts", &code, &[line - 1, line + 1]).is_none(),
                "{body}"
            );
        }
    }

    #[test]
    fn ruby_blocks_are_separate_scopes() {
        for (predicate, body) in [
            ("values.any? { |n| LIMIT_MODE }", "return 0"),
            ("LIMIT_MODE", "return items.map { |x| x.price }"),
        ] {
            let text = format!("def cost(values)\n if {predicate}\n  {body}\n end\nend");
            let src = OutlineSource::new("fees.rb", &text);
            let root = src.tree.as_ref().unwrap().root_node();
            assert!(!root.has_error());
            let offset = text.find("LIMIT_MODE").unwrap();
            let id = root
                .named_descendant_for_byte_range(offset, offset + 10)
                .unwrap();
            assert!(outcome(id).is_none_or(|exit| contains_body(exit, branch_callable)));
        }
    }

    #[test]
    fn only_bridge_split_hits_verified_in_the_same_branch() {
        let text = "function plan() {\n if (LIMIT_MODE) {\n  log();\n  const fee = next();\n  return fee;\n }\n}";
        let src = OutlineSource::new("fees.js", text);
        let root = src.tree.as_ref().unwrap().root_node();
        let offset = text.find("LIMIT_MODE").unwrap();
        let id = root
            .named_descendant_for_byte_range(offset, offset + 10)
            .unwrap();
        let exit = outcome(id).unwrap();
        let hit = |n: usize| SearchResult {
            file: "fees.js".into(),
            lines: (n, n),
            code: src.lines[n - 1].to_string(),
            ..Default::default()
        };
        let rows = [2, 3, 6]
            .into_iter()
            .map(|n| (n, OutlineLineType::MatchedLine))
            .collect();
        let check = |hits: &[&SearchResult]| outcome_gap(id, exit, &src, hits, &rows);
        assert_eq!(check(&[&hit(2), &hit(3)]), Some((4, 5)));
        assert!(check(&[&hit(2)]).is_none());
        let mut stale = hit(3);
        stale.code = "  other();".into();
        assert!(check(&[&hit(2), &stale]).is_none());
        assert!(check(&[&hit(2), &hit(3), &hit(4)]).is_none());
        let mut combined = hit(2);
        combined.lines.1 = 3;
        combined.code.push('\n');
        combined.code.push_str(src.lines[2]);
        assert!(check(&[&combined, &hit(1)]).is_none());
    }

    #[test]
    fn empty_then_does_not_borrow_the_else_exit() {
        for body in ["{} else { return 1 }", "{ return 2 } else { return 1 }"] {
            let text = format!("func cost() -> Int {{\n if LIMIT_MODE {body}\n return 0\n}}");
            let src = OutlineSource::new("Fees.swift", &text);
            let root = src.tree.as_ref().unwrap().root_node();
            assert!(!root.has_error());
            let start = text.find("LIMIT_MODE").unwrap();
            let id = root
                .named_descendant_for_byte_range(start, start + 10)
                .unwrap();
            assert_eq!(
                outcome(id).map(|n| support::text(n, &text)),
                body.contains('2').then_some("return 2")
            );
        }
    }

    #[test]
    fn branch_completion_also_recognizes_grammar_specific_lambdas() {
        let src = OutlineSource::new(
            "Example.java",
            "class Example { Object apply() { return items.map(x -> x.price); } }",
        );
        let root = src.tree.as_ref().unwrap().root_node();
        assert!(!root.has_error());
        let offset = src.text.find("return").unwrap();
        let exit = root
            .named_descendant_for_byte_range(offset, offset + 6)
            .unwrap();
        assert_eq!(exit.kind(), "return_statement");
        assert!(contains_body(exit, branch_callable));
    }

    #[test]
    fn require_every_proposed_line_after_rendering() {
        let src = OutlineSource::new("kiln.rs", "return cost(\n  items,\n);");
        let mut rows: Vec<_> = src
            .lines
            .iter()
            .enumerate()
            .map(|(i, line)| OutlineRow {
                number: Some(i + 1),
                text: line.to_string(),
                kind: OutlineLineType::NestedContext,
            })
            .collect();
        assert!(rendered(&rows, 1..=3, &src));
        rows[1].text = "...".into();
        assert!(!rendered(&rows, 1..=3, &src));
        rows.remove(1);
        assert!(!rendered(&rows, 1..=3, &src));
    }

    #[test]
    fn complete_only_if_it_fits() {
        let src = "def accept(n):\n    if n > MAX_SIZE:\n        return False\n    return True\n";
        assert_eq!(extra("worker.py", src, 2, 512), [3, 4]);
        assert!(extra("worker.py", src, 2, 25).is_empty());
        assert!(extra("test_worker.py", src, 2, 512).is_empty());
    }

    #[test]
    fn no_textual_or_nested_anchor() {
        for condition in ["'MAX_SIZE'", "MAX_SIZE_BYTES", "n # MAX_SIZE"] {
            let src = format!("def accept(n):\n    if {condition}:\n        reject()\n");
            assert!(extra("worker.py", &src, 2, 512).is_empty());
        }
        let src = "const MAX_SIZE = {\n  run: () => unsafeCall()\n};\n";
        assert!(extra("worker.ts", src, 1, 512).is_empty());
    }

    #[test]
    fn do_not_skip_reassignments_or_relate_separate_fields() {
        let src = "let wide = n > MAX_SIZE;\n[wide] = flags();\nprice(wide);\n";
        assert!(extra("worker.js", src, 1, 512).is_empty());
        let src = "if size > MAX_SIZE:\n    audit(job)\n    reject(job)\nlog(job)\n";
        assert_eq!(extra("worker.py", src, 1, 512), [2, 3]);
        let src = "if size > MAX_SIZE:\n    size = 0\nrecord(size)\n";
        assert_eq!(extra("worker.py", src, 1, 512), [2, 3]);
        let src = "let cost = base(), wide = n > MAX_SIZE;\nprice(cost);\n";
        assert!(extra("worker.js", src, 1, 512).is_empty());
        let src = "let wide = n > MAX_SIZE;\nprice(wide);\n";
        assert_eq!(extra("worker.js", src, 1, 512), [2]);
        let src="if self.width > MAX_SIZE:\n    warn(self.width)\nif self.height > 10:\n    warn(self.height)\n";
        assert_eq!(extra("worker.py", src, 1, 512), [2]);
    }

    #[test]
    fn follow_assigned_values_and_exception_paths() {
        let src = "if MAX_SIZE:\n    width = selected\nconsume(width)\n";
        assert_eq!(extra("worker.py", src, 1, 512), [2, 3]);
        let src = "if (MAX_SIZE) {\n    let width = selected;\n}\nconsume(width);\n";
        assert_eq!(extra("worker.js", src, 1, 512), [2, 3]);
        let src = "try:\n    width = read()\nexcept ValueError:\n    width = MAX_SIZE\n";
        assert_eq!(extra("worker.py", src, 4, 512), [1, 2, 3]);
    }

    #[test]
    fn last_call_of_enclosing_block() {
        let src="fn step(mut i: usize) -> usize {\n if ok() {\n  while ready() {\n   i = bump(i, MAX_SIZE);\n  }\n }\n finish(i)\n}\n";
        assert_eq!(extra("worker.rs", src, 4, 512), [3, 5, 7]);
    }

    #[test]
    fn earlier_assignment_feeds_a_call_without_unrelated_side_effects() {
        let source = "def send(job):\n    size = 0\n    if job.valid:\n        notify(job)\n        size = job.limit\n    if job.logging:\n        trace(job)\n    emit(MAX_SIZE, size)\n";
        assert_eq!(extra("queue.py", source, 8, 512), [3, 5]);
        assert!(extra("queue.py", source, 8, 26).is_empty());
    }

    #[test]
    fn ignore_an_overwritten_value_and_a_block_local() {
        let source = "def send(job):\n    if job.valid:\n        size = job.limit\n    size = 42\n    audit()\n    emit(MAX_SIZE, size)\n";
        assert!(extra("queue.py", source, 6, 512).is_empty());
        let source = "function send(job) {\n let size = 1;\n if (job.valid) {\n   const size = job.limit;\n   log(size);\n }\n emit(MAX_SIZE, size);\n}\n";
        assert!(extra("queue.ts", source, 7, 512).is_empty());
    }

    #[test]
    fn identifier_mentioned_only_in_a_nested_function_is_not_a_direct_argument() {
        let source = "def send(job):\n    if job.valid:\n        size = job.limit\n    emit(MAX_SIZE, lambda: size)\n";
        assert!(extra("queue.py", source, 4, 512).is_empty());
    }

    #[test]
    fn refuse_ambiguous_writes_exits_and_shared_lines() {
        for update in [
            "other = size = fresh()",
            "trace(size := fresh())",
            "[size, other] = values()",
            "other, [size] = values()",
            "other, (size, amount) = values()",
            "head, *size = values()",
            "for size in range(5): log(size)",
            "with resource() as size: log(size)",
        ] {
            let source = format!("def send(job):\n    if job.valid:\n        size = job.limit\n    {update}\n    emit(MAX_SIZE, size)\n");
            assert!(extra("queue.py", &source, 5, 512).is_empty());
        }
        let source = "def send(job):\n    if job.valid:\n        size = job.limit; unrelated()\n    emit(MAX_SIZE, size)\n";
        assert!(extra("queue.py", source, 4, 512).is_empty());
        let source = "def send(job):\n    if job.valid:\n        size = job.limit\n        audit()\n        notify()\n        close()\n        log()\n        return False\n    emit(MAX_SIZE, size)\n";
        assert!(extra("queue.py", source, 9, 512).is_empty());
    }

    #[test]
    fn skip_conditional_inputs_with_unmodeled_writes() {
        for change in [
            "try { log(); } finally { size = 1; }",
            "switch (flag) {case 0: size = 1; break; default: size = 42;}",
            "{ size = fresh(); }",
            "({ size } = obj);",
        ] {
            let source = format!("function send(flag) {{\n if (flag) {{\n   size = 0;\n }}\n {change}\n emit(MAX_SIZE, size);\n}}\n");
            assert!(extra("queue.js", &source, 6, 512).is_empty(), "{change}");
        }
        for change in ["const j = 42, size = 1;", "reset(size = fresh());"] {
            let source = format!("function send(flag) {{\n if (flag) {{\n   size = 0;\n   {change}\n }}\n emit(MAX_SIZE, size);\n}}\n");
            assert!(extra("queue.js", &source, 6, 512).is_empty(), "{change}");
        }
    }
}
