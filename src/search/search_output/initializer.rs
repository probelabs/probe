//! Show how the value assigned on a matching line is used locally.
//! A call can be part of a larger expression. These are ordinary lines
//! of context, never extra matches or assertions about data flow.
use super::super::{
    definitions,
    support::{range, text},
};
use super::*;
mod loop_binding;
pub(in crate::search) mod nearby;

// Round-robin across matched assignments before returning additional uses.
const MAX_READS: usize = 5;

// Check the token and its path to the next sibling statement. Stop at
// potential writes, rebinding or a new scope, even inside an expression.
fn read(id: Node, stmt: Node) -> Option<bool> {
    // A TypeScript class name is a type_identifier, yet it can also
    // introduce a value in this scope. Go specs may have several names.
    if id.parent().is_some_and(|p| {
        matches!(
            p.kind(),
            "class"
                | "class_declaration"
                | "class_definition"
                | "generator_function_declaration"
                | "abstract_class_declaration"
                | "enum_declaration"
                | "struct_item"
                | "use_as_clause"
                | "declaration_pattern"
                | "declaration_expression"
        ) || (p.kind() == "instanceof_expression" && p.child_by_field_name("name") == Some(id))
            || (matches!(p.kind(), "var_spec" | "const_spec")
                && p.child_by_field_name("value")
                    .is_none_or(|rhs| id.end_byte() <= rhs.start_byte()))
    }) {
        return None;
    }
    if !matches!(id.kind(), "identifier" | "shorthand_property_identifier") {
        return (!id.kind().contains("pattern")).then_some(false);
    }
    let mut child = id;
    for _ in 0..24 {
        if child == stmt {
            return Some(true);
        }
        let p = child.parent()?;
        // Inspect the entire containing statement before releasing any
        // rows. A binding in a nested branch can shadow earlier uses.
        if matches!(p.kind(), "statement_block" | "block" | "statement_list")
            && !matches!(
                p.parent()?.kind(),
                "if_statement"
                    | "if_expression"
                    | "elif_clause"
                    | "try_statement"
                    | "else_clause"
                    | "block"
                    | "for_statement"
                    | "while_statement"
                    | "enhanced_for_statement"
                    | "foreach_statement"
                    | "for_expression"
                    | "for_in_statement"
            )
        {
            return None;
        }
        if matches!(
            p.kind(),
            "for_statement"
                | "for_expression"
                | "for_in_statement"
                | "range_clause"
                | "foreach_statement"
                | "enhanced_for_statement"
        ) && ["left", "name", "pattern"]
            .iter()
            .any(|key| p.child_by_field_name(key) == Some(child))
        {
            return None;
        }
        if p.kind() == "reference_expression" && (p.child_count() != 2 || p.child(0)?.kind() != "&")
        {
            return None;
        }
        // A C# ref or out argument can replace the caller's binding.
        if p.kind() == "argument"
            && p.children(&mut p.walk())
                .any(|c| matches!(c.kind(), "out" | "ref"))
        {
            return None;
        }
        if (p.kind() == "let_condition" && p.child_by_field_name("value") != Some(child))
            || is_function(p.kind())
            || matches!(
                p.kind(),
                "token_tree"
                    | "pointer_expression"
                    | "ref_expression"
                    | "update_expression"
                    | "inc_statement"
                    | "dec_statement"
                    | "delete_statement"
                    | "named_expression"
                    | "use_declaration"
                    | "use_as_clause"
                    | "switch_statement"
                    | "type_switch_statement"
                    | "lambda_expression"
                    | "class_body"
                    | "catch_clause"
                    | "except_clause"
                    | "class_definition"
                    | "import_statement"
                    | "import_from_statement"
                    | "aliased_import"
                    | "generator_expression"
                    | "as_pattern_target"
                    | "match_expression"
                    | "with_statement"
                    | "compound_statement"
            )
            || p.kind().ends_with("_pattern")
            || p.kind().ends_with("_comprehension")
            || binding(p).is_some_and(|lhs| {
                lhs.start_byte() <= id.start_byte() && id.end_byte() <= lhs.end_byte()
            })
        {
            return None;
        }
        if child == id
            && ["field", "property", "attribute", "name", "key"]
                .iter()
                .any(|f| p.child_by_field_name(f) == Some(id))
        {
            // A name in an import path may also introduce a new local.
            if p.kind() == "scoped_identifier" {
                return None;
            }
            return Some(false);
        }
        child = p;
    }
    None
}

fn reads<'tree>(sibling: Node<'tree>, src: &str, name: &str) -> Option<Vec<Node<'tree>>> {
    // An escaped binding can later be overwritten using its plain spelling.
    if name.starts_with("r#") || name.starts_with('@') || name.contains('\\') {
        return None;
    }
    let mut rows = Vec::new();
    // Siblings are already byte-bounded. Short names also occur inside
    // unrelated identifiers, keywords and strings.
    let body = text(sibling, src);
    // Conversely, a write to a plain name can use a Unicode escape,
    // a Rust raw identifier or a C# verbatim identifier.
    for marker in ["\\u", "\\U", "r#", "@"] {
        for (offset, _) in body.match_indices(marker) {
            let start = sibling.start_byte() + offset;
            let token = sibling.named_descendant_for_byte_range(start, start + marker.len())?;
            if token.kind().contains("identifier")
                && (marker.starts_with('\\') || text(token, src).strip_prefix(marker) == Some(name))
            {
                return None;
            }
        }
    }
    for (offset, _) in body.match_indices(name) {
        let start = sibling.start_byte() + offset;
        let token = sibling.named_descendant_for_byte_range(start, start + name.len())?;
        if token.byte_range() == (start..start + name.len()) && read(token, sibling)? {
            if rows.len() >= 64 {
                return None;
            }
            rows.push(token);
        }
    }
    Some(rows)
}

// Keep each optional explanation tied to the read it describes.
struct LocalRead {
    line: usize,
    context: Vec<usize>,
    secondary: bool,
}

// A guard or loop header can be the only read. When there is a
// single short action, show the actual operation chosen by that test.
fn action(mut body: Node, iteration: bool) -> Option<std::ops::RangeInclusive<usize>> {
    for _ in 0..2 {
        if !matches!(body.kind(), "statement_list" | "block" | "statement_block") {
            break;
        }
        let mut cursor = body.walk();
        let mut statements = body
            .named_children(&mut cursor)
            .filter(|n| !is_comment_node(n));
        let only = statements.next()?;
        if let Some(last) = statements.next() {
            // Some iterations record and then emit a value. Keep both
            // statements only if the entire simple body fits.
            let (a, b) = (range(only).0, range(last).1);
            return (iteration
                && statements.next().is_none()
                && b <= a + 2
                && [only, last]
                    .iter()
                    .all(|n| !is_guard(statement(*n).kind()) && !is_function(n.kind())))
            .then_some(a..=b);
        }
        body = only;
    }
    let (start, end) = range(body);
    if end > start + 2 || is_guard(statement(body).kind()) || is_function(body.kind()) {
        return None;
    }
    Some(start..=end)
}

// When a branch calls through a receiver set immediately before
// the test, its binding distinguishes otherwise identical calls.
fn receiver(call: Node) -> Option<Node> {
    let callee = match call.kind() {
        "method_invocation" => call,
        "call_expression" | "call" => call.child_by_field_name("function")?,
        _ => return None,
    };
    callee
        .child_by_field_name("object")
        .or_else(|| callee.child_by_field_name("operand"))
        .filter(|n| n.kind() == "identifier")
}

fn context(token: Node, sibling: Node, src: &OutlineSource) -> Vec<usize> {
    let mut rows = Vec::new();
    let mut child = token;
    let mut target = None;
    while child != sibling {
        let Some(parent) = child.parent() else {
            break;
        };
        if target.is_none() {
            target = receiver(parent)
                .map(|obj| text(obj, src.text))
                .filter(|&name| name != text(token, src.text));
        }
        // A bare try marker says nothing about its exception handlers.
        if parent.kind() != "try_statement"
            && (is_guard(parent.kind()) || parent.kind() == "enhanced_for_statement")
        {
            let start = range(parent).0;
            let end = header_end(parent, src.text.as_bytes());
            if end >= start + 3 {
                break;
            }
            rows.extend((start..=end).filter(|&n| src.lines[n - 1].trim() != "{"));
            if let Some(name) = target.take() {
                // Follow one more definition only for an immediate
                // update of the same receiver, e.g. api = configure(api).
                for previous in
                    std::iter::successors(parent.prev_named_sibling(), |n| n.prev_named_sibling())
                        .take(2)
                {
                    let (a, b) = range(previous);
                    if a != b
                        || previous.has_error()
                        || previous.byte_range().len() > 192
                        || !single_binding(previous).is_some_and(|id| {
                            id.kind() == "identifier" && text(id, src.text) == name
                        })
                    {
                        break;
                    }
                    rows.push(a);
                    if !statement(previous)
                        .child_by_field_name("right")
                        .and_then(|rhs| reads(rhs, src.text, name))
                        .is_some_and(|uses| !uses.is_empty())
                    {
                        break;
                    }
                }
            }
            if let Some(body) = parent
                .child_by_field_name("consequence")
                .or_else(|| parent.child_by_field_name("body"))
            {
                if token.end_byte() <= body.start_byte() {
                    let iteration = matches!(
                        parent.kind(),
                        "for_statement"
                            | "for_expression"
                            | "for_in_statement"
                            | "foreach_statement"
                            | "enhanced_for_statement"
                    );
                    if let Some(lines) = action(body, iteration) {
                        rows.extend(lines);
                    }
                }
            }
            // Some grammars attach the alternate block directly to the
            // conditional, with an anonymous else token between the arms.
            if parent.child_by_field_name("alternative") == Some(child) {
                if let Some(marker) = child.prev_sibling().filter(|n| n.kind() == "else") {
                    rows.push(range(marker).0);
                }
            }
        }
        if token.kind() == "shorthand_property_identifier"
            && child.kind() == "object"
            && parent.kind() == "variable_declarator"
        {
            rows.extend([range(parent).0, range(child).0]);
        }
        child = parent;
    }
    rows.sort_unstable();
    rows.dedup();
    rows.retain(|&n| n != range(token).0);
    rows
}

fn assignment<'a>(
    stmt: Node<'a>,
    row: usize,
    query: &str,
    src: &OutlineSource,
) -> Option<(Vec<Node<'a>>, bool)> {
    // The first local can receive the first return value of a single
    // call in Go. Never attribute a later declarator or RHS to it.
    if stmt.has_error()
        || stmt.byte_range().len() > 512
        || stmt
            .named_children(&mut stmt.walk())
            .filter(|c| {
                matches!(
                    c.kind(),
                    "variable_declarator" | "init_declarator" | "var_spec" | "const_spec"
                )
            })
            .count()
            > 1
    {
        return None;
    }
    // A C# local wraps its declarators in a typed declaration.
    // The first named child there can be the type instead of the binding.
    let lhs = if stmt.kind() == "local_declaration_statement" {
        let mut cursor = stmt.walk();
        let decl = stmt
            .named_children(&mut cursor)
            .find(|n| n.kind() == "variable_declaration")?;
        let mut cursor = decl.walk();
        let mut names = decl
            .named_children(&mut cursor)
            .filter(|n| n.kind() == "variable_declarator");
        let name = single_binding(names.next()?)?;
        if names.next().is_some() {
            return None;
        }
        name
    } else {
        single_binding(stmt)?
    };
    // A Go var spec can carry multiple initializers inside a single
    // declaration. Never associate a later one with the first local.
    let right = statement(stmt)
        .child_by_field_name("right")
        .or_else(|| lhs.parent()?.child_by_field_name("value"));
    // A Python variable annotation may itself contain a call.
    if statement(stmt).kind() == "assignment" && right.is_none() {
        return None;
    }
    if let Some(right) = right {
        if right.kind() == "expression_list" && right.named_child_count() != 1 {
            return None;
        }
    }
    if range(lhs) != (row, row) {
        return None;
    }
    let tail = src
        .text
        .get(lhs.end_byte()..stmt.end_byte())?
        .lines()
        .next()?;
    let start = lhs.end_byte() + tail.find(query)?;
    let call = stmt.named_descendant_for_byte_range(start, start + query.len())?;
    if !matches!(
        call.kind(),
        "call" | "call_expression" | "method_invocation" | "invocation_expression"
    ) {
        return None;
    }
    if right
        .is_some_and(|rhs| call.start_byte() < rhs.start_byte() || call.end_byte() > rhs.end_byte())
    {
        return None;
    }
    // For destructuring, require the whole initializer to be this
    // call. Never attribute an independent second expression to it.
    let mut names = vec![lhs];
    if matches!(
        lhs.kind(),
        "expression_list" | "pattern_list" | "tuple_pattern" | "array_pattern"
    ) {
        let rhs = right?;
        let direct = rhs == call
            || (rhs.kind() == "expression_list"
                && rhs.named_child_count() == 1
                && rhs.named_child(0) == Some(call));
        if direct
            && lhs.named_child_count() <= 4
            && lhs
                .named_children(&mut lhs.walk())
                .all(|n| matches!(n.kind(), "identifier" | "_"))
        {
            names = lhs.named_children(&mut lhs.walk()).collect();
        } else if lhs.kind() == "expression_list" {
            // Keep the first result of a single Go initializer even when
            // a later target is a field or an indexed element.
            names = vec![lhs.named_child(0)?];
        } else {
            return None;
        }
    }
    if names
        .iter()
        .any(|n| !matches!(n.kind(), "identifier" | "_"))
    {
        return None;
    }

    Some((
        names,
        matches!(lhs.kind(), "expression_list" | "identifier"),
    ))
}

fn evidence(
    src: &OutlineSource,
    row: usize,
    query: &str,
    section: &[&SearchResult],
) -> Option<Vec<LocalRead>> {
    let stmt = std::iter::successors(Some(src.node_at(row)?), |n| n.parent())
        .take(12)
        .find(|n| {
            n.parent().is_some_and(|p| {
                matches!(
                    p.kind(),
                    "statement_block" | "block" | "statement_list" | "compound_statement"
                )
            })
        })?;
    let mut loop_body = None;
    let (names, primary) = if let Some(binding) = assignment(stmt, row, query, src) {
        binding
    } else {
        // The iterable must be this exact call and this whole loop must
        // belong to the selected snapshot. Never follow a name after it.
        if stmt.byte_range().len() > 4096 {
            return None;
        }
        let column = src.lines.get(row - 1)?.find(query)?;
        let call = stmt.named_descendant_for_point_range(
            Point::new(row - 1, column),
            Point::new(row - 1, column + query.len()),
        )?;
        let (owner, names, body) = loop_binding::iteration(call).or_else(|| {
            // A visible method chain can be the iterable. Only follow
            // the receiver, never an argument or an unrelated wrapper.
            let member = call.parent()?;
            if !["expression", "object", "operand"]
                .iter()
                .any(|key| member.child_by_field_name(key) == Some(call))
            {
                return None;
            }
            let outer = member.parent()?;
            if outer.child_by_field_name("function") != Some(member) || range(outer).1 != row {
                return None;
            }
            loop_binding::iteration(outer)
        })?;
        if owner != statement(stmt) || range(owner).0 != row {
            return None;
        }
        loop_body = Some(body);
        (names, false)
    };
    let end = if loop_body.is_some() {
        row
    } else {
        range(stmt).1
    };
    let mut bound = HashSet::new();
    for &id in &names {
        let name = text(id, src.text);
        if name != "_" && !bound.insert(name) {
            return None;
        }
    }
    let hit = section.iter().copied().find(|r| {
        r.lines.0 <= row
            && row <= r.lines.1
            && r.code.len() <= 128 * 1024
            && invocation::covered(stmt, &[r], src)
    })?;
    // Some grammars select just the assignment as the result. Following
    // siblings then belong to the same block but lie outside its line span.
    // Require the complete anchor from this snapshot. A partially sliced
    // larger hit still ends at its own boundary.
    let standalone = hit.lines == range(stmt)
        && std::iter::successors(stmt.parent(), |n| n.parent())
            .take(24)
            .any(|n| is_function(n.kind()));
    let tree = src.tree.as_ref()?;
    let lang = src.language.as_deref()?;
    let visible = |n: usize| {
        n > end
            && n - row <= 64
            && (n <= hit.lines.1 || standalone)
            && src.lines.get(n - 1).is_some_and(|line| line.len() <= 192)
            && definitions::test_free(tree, src.text, lang, (n, n))
    };
    let (first, limit) = match loop_body {
        Some(body) if matches!(body.kind(), "block" | "statement_block") => {
            let first = body.named_child(0)?;
            let first = if first.kind() == "statement_list" {
                first.named_child(0)?
            } else {
                first
            };
            (Some(first), 16)
        }
        Some(body) => (Some(body), 1),
        None => (stmt.next_named_sibling(), 16),
    };
    let mut rows = Vec::new();
    for (index, id) in names.into_iter().enumerate() {
        let secondary = index > 0 || !primary;
        let name = text(id, src.text);
        if name == "_" {
            continue;
        }
        for sibling in std::iter::successors(first, |n| n.next_named_sibling()).take(limit) {
            if sibling.end_byte().saturating_sub(stmt.end_byte()) > 4096 || sibling.has_error() {
                break;
            }
            let Some(next) = reads(sibling, src.text, name) else {
                break;
            };
            for (i, &token) in next.iter().enumerate() {
                let n = range(token).0;
                if !rows.iter().any(|v: &LocalRead| v.line == n) && visible(n) {
                    let mut context = context(token, sibling, src);
                    if context.len() > 8 || context.iter().any(|&k| !visible(k)) {
                        context.clear();
                    }
                    // A last adjacent use can complete a pair of operations.
                    // Charge it as optional detail, separate from primary reads.
                    if rows.len() + 1 == MAX_READS
                        && context.len() < 8
                        && !context.contains(&(n + 1))
                        && next[i + 1..].iter().any(|&t| range(t).0 == n + 1)
                        && visible(n + 1)
                    {
                        context.push(n + 1);
                    }
                    rows.push(LocalRead {
                        line: n,
                        context,
                        secondary,
                    });
                    if rows.len() == MAX_READS {
                        return Some(rows);
                    }
                }
            }
            if is_exit(sibling) {
                break;
            }
        }
    }
    (!rows.is_empty()).then_some(rows)
}

pub(super) fn expand(
    query: &str,
    section: &[&SearchResult],
    src: &OutlineSource,
    base: &[OutlineRow],
    budget: &mut OutlineBudget,
    render: impl Fn(Vec<(usize, OutlineLineType)>) -> Vec<OutlineRow>,
    page_tokens: impl Fn(&[OutlineRow], &mut OutlineBudget) -> Option<usize>,
) -> Option<Vec<OutlineRow>> {
    // The value walk and the nearby slice both use the cached file. A
    // changed or unreadable snapshot invalidates both, including on retry.
    if let Some(out) = &budget.page.continuation.buffer {
        if out
            .call_snapshots
            .get(Path::new(&section.first()?.file))
            .is_some_and(|state| *state != delivery::Snapshot::Verified)
        {
            return None;
        }
    }
    // Share the allowance across the entire page, including other expansions.
    let cap = budget.max_tokens.unwrap_or(DEFAULT_OUTLINE_TOKENS);
    let room = (cap / 100).min(128);
    if budget.value_rows >= room
        || base.len() > 512
        || src.text.len() > 512 * 1024
        || section.len() > 64
        || crate::language::is_test_file(Path::new(&section.first()?.file))
    {
        return None;
    }
    let mut shown = BTreeMap::new();
    for row in base {
        if let Some(n) = row.number {
            shown.insert(n, row.kind);
        }
    }
    let mut extra = Vec::new();
    let before = shown.len();
    let mut bytes = budget.value_bytes;
    let candidates: Vec<_> = base
        .iter()
        .filter(|r| r.kind == OutlineLineType::MatchedLine)
        .take(16)
        .filter_map(|r| evidence(src, r.number?, query, section))
        .collect();
    'outer: for depth in 0..MAX_READS {
        for n in candidates
            .iter()
            .filter_map(|v| v.get(depth).filter(|r| !r.secondary).map(|r| r.line))
        {
            let cost = src.lines[n - 1].len() + 1;
            if shown.contains_key(&n) || bytes + cost > room * 64 {
                continue;
            }
            shown.insert(n, OutlineLineType::NestedContext);
            bytes += cost;
            extra.push((n, cost));
            if shown.len() - before >= 16 || budget.value_rows + shown.len() - before >= room {
                break 'outer;
            }
        }
    }
    // Give primary reads first claim. If a full set costs a later
    // match, try a shorter prefix in the same order.
    let mut primary = None;
    while !extra.is_empty() {
        let rows = render(shown.iter().map(|(&n, &k)| (n, k)).collect());
        if continuity::preserves(base, &rows, src)
            && page_tokens(&rows, budget).is_some_and(|used| used <= cap - cap / 8)
        {
            budget.value_rows += extra.len();
            budget.value_bytes = bytes;
            primary = Some(rows);
            break;
        }
        let keep = extra.len() / 2;
        for (n, cost) in extra.drain(keep..) {
            shown.remove(&n);
            bytes -= cost;
        }
    }
    // Additional bindings and explanations share a smaller allowance
    // and must fit as a group without displacing any primary rows.
    let previous = shown.len();
    let remaining = (room / 2).saturating_sub(budget.value_details).min(16);
    let mut detail_bytes = budget.value_detail_bytes;
    for read in (0..MAX_READS).flat_map(|depth| candidates.iter().filter_map(move |v| v.get(depth)))
    {
        if !read.secondary && !shown.contains_key(&read.line) {
            continue;
        }
        let complete = std::iter::once(read.line).chain(read.context.iter().copied());
        let missing = complete.clone().filter(|n| !shown.contains_key(n));
        let cost = missing
            .clone()
            .map(|n| src.lines[n - 1].len() + 1)
            .sum::<usize>();
        if shown.len() - previous + missing.count() > remaining
            || detail_bytes + cost > room / 2 * 64
        {
            continue;
        }
        detail_bytes += cost;
        for n in complete {
            shown.entry(n).or_insert(OutlineLineType::NestedContext);
        }
    }
    if shown.len() > previous {
        let details = shown.len() - previous;
        let complete = render(shown.into_iter().collect());
        if continuity::preserves(primary.as_deref().unwrap_or(base), &complete, src)
            && page_tokens(&complete, budget).is_some_and(|used| used <= cap - cap / 4)
        {
            budget.value_details += details;
            budget.value_detail_bytes = detail_bytes;
            primary = Some(complete);
        }
    }
    if primary.is_some() {
        if let Some(out) = &mut budget.page.continuation.buffer {
            out.added_uses = true;
        }
    }
    if let Some(width) = budget
        .page
        .continuation
        .buffer
        .as_ref()
        .map(|out| out.nearby_lines)
        .filter(|&n| n > 0)
    {
        let current = primary.as_deref().unwrap_or(base);
        if let Some(lines) = nearby::excerpt(query, section, src, current, budget, width) {
            let candidate = render(lines);
            if continuity::preserves(current, &candidate, src)
                && page_tokens(&candidate, budget).is_some_and(|tokens| tokens <= cap - cap / 4)
            {
                if let Some(out) = &mut budget.page.continuation.buffer {
                    out.added_nearby = true;
                }
                return Some(candidate);
            }
        }
    }
    primary
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(path: &str, code: &str, expected: Option<usize>) {
        let src = OutlineSource::new(path, code);
        assert!(
            !src.tree.as_ref().unwrap().root_node().has_error(),
            "{path}: {code}"
        );
        let hit = SearchResult {
            file: path.into(),
            lines: (1, code.lines().count()),
            code: code.into(),
            matched_lines: Some(vec![2]),
            ..Default::default()
        };
        assert_eq!(
            evidence(&src, 2, "load(", &[&hit]).and_then(|v| v.iter().map(|r| r.line).max()),
            expected,
            "{path}: {code}"
        );
    }

    #[test]
    fn a_selected_statement_can_show_the_next_use_in_its_own_block() {
        let code = "def pick():\n    item = load()\n    return item.key\n\ndef other(item):\n    return item.key";
        let src = OutlineSource::new("a.py", code);
        let mut hit = SearchResult {
            file: "a.py".into(),
            lines: (2, 2),
            code: "    item = load()".into(),
            ..Default::default()
        };
        assert_eq!(evidence(&src, 2, "load(", &[&hit]).unwrap()[0].line, 3);
        hit.code = "    item = old()".into();
        assert!(evidence(&src, 2, "load(", &[&hit]).is_none());
        for stop in [
            "import pkg as x",
            "from pkg import x",
            "class x: pass",
            "any(x.id for x in others)",
            "del x",
            "x = other()",
        ] {
            check(
                "item.py",
                &format!("def pick():\n    x = load()\n    {stop}\n    return x.key"),
                None,
            );
        }
    }

    #[test]
    fn an_annotation_can_begin_before_the_declaration() {
        check(
            "item.java",
            "class A { void send() { @Deprecated\n Item x = load();\n post(x);\n}}",
            Some(3),
        );
    }

    #[test]
    fn loops_are_admitted_only_for_reads_of_the_same_local() {
        check("item.js","function f() {\n const x = load();\n for (const k of keys) {\n   const y = x[k];\n }\n}",Some(4));
        check(
            "item.rs",
            "fn f() {\n let x=load();\n post(&x.key);\n}",
            Some(3),
        );
        check(
            "item.js",
            "function f() {\n const x=load();\n for (const x of other) post(x);\n}",
            None,
        );
        check(
            "item.go",
            "func f() {\n x := load()\n for _, x := range others { post(x) }\n}",
            None,
        );
        check(
            "item.py",
            "def f():\n    x = load()\n    for x in more:\n        post(x)",
            None,
        );
        check(
            "item.java",
            "class X {void f() {\n Item x = load();\n for(Item x: others) post(x);\n}}",
            None,
        );
        check(
            "item.ts",
            "function f() {\n const x=load();\n if(ok) { post(x); const x=other(); }\n}",
            None,
        );
    }

    #[test]
    fn classes_and_multiple_declarators_shadow_values() {
        check(
            "item.ts",
            "function f(){\n const x = load();\n if (ok) { class x {} post(x); }\n}",
            None,
        );
        check(
            "item.js",
            "function f(){\n const x = load();\n if (ok) { class x {} post(x); }\n}",
            None,
        );
        check(
            "item.go",
            "func f(){\n x := load()\n for ok { var a,x = pair(); post(x) }\n}",
            None,
        );
    }

    #[test]
    fn local_wrappers_and_conditions_keep_the_original_binding() {
        check(
            "item.cs",
            "class C { void f() {\n var x = load();\n use(x);\n}}",
            Some(3),
        );
        check(
            "item.cs",
            "class C { void f() {\n Item x = load(), y = other();\n use(x);\n}}",
            None,
        );
        check(
            "item.ts",
            "function f(){\n const x=load();\n return { x };\n}",
            Some(3),
        );
        check(
            "item.rs",
            "fn f(){\n let mut x=load();\n if let Some(n)=x.next() {\n  consume(x);\n }\n}",
            Some(4),
        );
        check(
            "item.rs",
            "fn f(){\n let x=load();\n if let Some(x)=something() { consume(x); }\n}",
            None,
        );
        check("item.py","def f():\n    x=load()\n    try:\n        consume(x)\n    except ValueError:\n        pass",Some(4));
        check("item.py","def f():\n    x=load()\n    try:\n        consume(x)\n    except ValueError as x:\n        pass",None);
    }

    #[test]
    fn a_write_through_an_argument_ends_the_walk() {
        for mode in ["ref", "out"] {
            check("item.cs",&format!("class C {{ void f() {{\n var x=load();\n parse(data, {mode} x);\n use(x);\n}}}}"),None);
        }
        check(
            "item.go",
            "func f(){\n var x,y = other(),load()\n post(x)\n}",
            None,
        );
        check(
            "item.go",
            "func f(){\n var x = load()\n post(x)\n}",
            Some(3),
        );
    }

    #[test]
    fn block_local_items_can_also_shadow_values() {
        for item in ["enum x { A }", "abstract class x {}"] {
            check(
                "item.ts",
                &format!("function f() {{\n const x=load();\n if(ok) {{ {item} post(x); }}\n}}"),
                None,
            );
        }
        for item in ["use other::x;", "use other::y as x;", "struct x;"] {
            check(
                "item.rs",
                &format!("fn f() {{\n let x=load();\n if ok {{ {item} post(x); }}\n}}"),
                None,
            );
        }
        check(
            "item.java",
            "class C { void f() {\n Object x=load();\n if(o instanceof Foo x) post(x);\n}}",
            None,
        );
    }

    #[test]
    fn keep_the_match_and_charge_only_the_context_that_fits() {
        let code = "def f():\n    item = load()\n    first(item)\n    second(item)\n    last(item)";
        let src = OutlineSource::new("item.py", code);
        let hit = SearchResult {
            file: "item.py".into(),
            lines: (2, 2),
            code: src.lines[1].into(),
            matched_lines: Some(vec![2]),
            ..Default::default()
        };
        let render = |lines: Vec<(usize, OutlineLineType)>| {
            lines
                .into_iter()
                .map(|(n, kind)| OutlineRow {
                    number: Some(n),
                    text: src.lines[n - 1].into(),
                    kind,
                })
                .collect::<Vec<_>>()
        };
        let base = render(vec![(2, OutlineLineType::MatchedLine)]);
        let mut ledger = OutlineBudget {
            max_tokens: Some(5000),
            ..Default::default()
        };
        assert!(expand(
            "load(",
            &[&hit],
            &src,
            &base,
            &mut ledger,
            render,
            |_, _| None
        )
        .is_none());
        assert_eq!((ledger.value_rows, ledger.value_bytes), (0, 0));
        let rows = expand(
            "load(",
            &[&hit],
            &src,
            &base,
            &mut ledger,
            render,
            |rows, _| (rows.len() <= 2).then_some(50),
        )
        .unwrap();
        assert_eq!(
            rows.iter().filter_map(|r| r.number).collect::<Vec<_>>(),
            [2, 3]
        );
        assert_eq!(rows[0].kind, OutlineLineType::MatchedLine);
        assert_eq!(
            (ledger.value_rows, ledger.value_bytes),
            (1, src.lines[2].len() + 1)
        );
    }

    fn context_at(path: &str, code: &str, line: usize) -> Vec<usize> {
        let src = OutlineSource::new(path, code);
        assert!(
            !src.tree.as_ref().unwrap().root_node().has_error(),
            "{code}"
        );
        let hit = SearchResult {
            file: path.into(),
            lines: (1, code.lines().count()),
            code: code.into(),
            ..Default::default()
        };
        evidence(&src, 2, "load(", &[&hit])
            .unwrap()
            .into_iter()
            .find(|r| r.line == line)
            .unwrap()
            .context
    }

    #[test]
    fn conditional_reads_show_their_own_guards() {
        let body="class Demo { void f(){\n Item x=load();\n if(ok) {\n  first(x);\n }\n else {\n  if(ready) {\n   send(x);\n  }\n }\n}}";
        assert_eq!(context_at("Demo.java", body, 4), [3]);
        assert_eq!(context_at("Demo.java", body, 8), [3, 6, 7]);
        let body =
            "function f(){\n const x=load();\n if(enabled &&\n    ready) {\n   report(x);\n }\n}";
        assert_eq!(context_at("x.js", body, 5), [3, 4]);
    }

    #[test]
    fn include_the_single_short_action_of_a_condition_or_iteration() {
        let body="function f(){\n const xs=load();\n for(const x of xs) {\n  remove(x);\n }\n for(const x of xs) {\n  restore(x);\n }\n}";
        assert_eq!(context_at("x.js", body, 3), [4]);
        assert_eq!(context_at("x.js", body, 6), [7]);
        let body = "def f():\n    x = load()\n    if not x:\n        raise ValueError()";
        assert_eq!(context_at("x.py", body, 3), [4]);
        let body = "def f():\n    x = load()\n    if not x:\n        a()\n        b()";
        assert!(context_at("x.py", body, 3).is_empty());
    }

    #[test]
    fn omit_a_bare_try_and_keep_a_short_loop_outcome_together() {
        let body="def f():\n    x = load()\n    try:\n        save(x)\n    except Exception:\n        pass";
        assert!(context_at("x.py", body, 4).is_empty());
        let body="function f(){\n const xs=load();\n for(const x of xs) {\n  save(x);\n  send(x);\n }\n}";
        assert_eq!(context_at("x.js", body, 3), [4, 5]);
    }

    #[test]
    fn distinguish_local_receivers_and_shorthand_fields() {
        let body="function f(){\n const x=load();\n const api = choose();\n if(ready) {\n  api.send(x);\n }\n}";
        assert_eq!(context_at("x.js", body, 5), [3, 4]);
        let body = "function f(){\n const x=load();\n const result = {\n  x,\n  value: 2\n };\n}";
        assert_eq!(context_at("x.js", body, 4), [3]);
    }

    #[test]
    fn only_follow_simple_patterns_bound_directly_to_one_call() {
        check(
            "x.py",
            "def f():\n    x, y = load()\n    consume(y)",
            Some(3),
        );
        check(
            "x.py",
            "def f():\n    x, y = load(), other()\n    consume(y)",
            None,
        );
        check(
            "x.js",
            "function f(){\n const [x,y]=load();\n consume(y);\n}",
            Some(3),
        );
        check(
            "x.js",
            "function f(){\n const [x,y]=[load(),other()];\n consume(y);\n}",
            None,
        );
        check(
            "x.js",
            "function f(){\n const [x,y]=load();\n y=other();\n consume(y);\n}",
            None,
        );
    }

    #[test]
    fn annotations_and_escaped_writes_are_not_initializer_reads() {
        check(
            "x.py",
            "def f():\n    item: load() = other()\n    return item.key",
            None,
        );
        check(
            "x.py",
            "def f():\n    item: load()\n    return item.key",
            None,
        );
        check(
            "x.py",
            "def f():\n    item: Type = load()\n    return item.key",
            Some(3),
        );
        check(
            "x.js",
            "function f(){\n let item=load();\n \\u0069tem=other();\n send(item);\n}",
            None,
        );
        check(
            "x.js",
            "function f(){\n let item=load();\n log('\\u0069tem');\n send(item);\n}",
            Some(4),
        );
    }

    #[test]
    fn later_targets_do_not_hide_a_go_result() {
        for targets in ["x, out.err", "x, values[i]", "x, a, b, c, d"] {
            check(
                "file.go",
                &format!("func f(){{\n {targets} = load()\n send(x)\n}}"),
                Some(3),
            );
        }
        check(
            "file.go",
            "func f(){\n x, out.err = other(), load()\n send(x)\n}",
            None,
        );
    }

    #[test]
    fn stop_at_shadowing_but_keep_prior_loop_reads() {
        check("x.cs", "class C { void F(){\n var x=load();\n foreach ((var x, var y) in other) {\n consume(x);\n }\n}}",None);
        check(
            "x.js",
            "function f(){\n for (let [x,y] of load()) {\n save(y);\n y=other();\n send(y);\n }\n}",
            Some(3),
        );
        check(
            "x.rs",
            "fn f(){\n for (_, x) in load() {\n save(x);\n }\n}",
            Some(3),
        );
        check(
            "x.py",
            &format!(
                "def f():\n    i=load()\n    print('{}')\n    send(i)",
                "i".repeat(70)
            ),
            Some(4),
        );
    }

    #[test]
    fn receiver_and_adjacent_reads_keep_their_own_condition() {
        let code = "function f(){\n const x=load();\n if(ok){\n x.merge(x);\n }\n}";
        assert_eq!(context_at("x.js", code, 4), [3]);
        let code="function f(){\n const x=load();\n const api=choose();\n if(ok){\n log.info(api.send(x));\n }\n}";
        assert_eq!(context_at("x.js", code, 5), [3, 4]);
        let updated="class C { void f(){\n Item x=load();\n Api api=choose();\n api=configure(api);\n if(ok){\n api.send(x);\n }\n}}";
        assert_eq!(context_at("C.java", updated, 6), [3, 4, 5]);
        let replaced = updated.replace("configure(api)", "other()");
        assert_eq!(context_at("C.java", &replaced, 6), [4, 5]);
        let code="function f(){\n const x=load();\n if(ok){\n a(x);\n b(x);\n c(x);\n d(x);\n e(x,x);\n send(x);\n }\n}";
        assert_eq!(context_at("x.js", code, 8), [3, 9]);
        let long = code.replace("send(x)", &format!("send(x,'{}')", "a".repeat(200)));
        assert_eq!(context_at("x.js", &long, 8), [3]);
    }

    #[test]
    fn primary_reads_precede_secondary_results_in_the_budget() {
        let code = "func send(){\n x, err := load()\n if err != nil {return}\n post(x)\n}";
        let src = OutlineSource::new("item.go", code);
        let hit = SearchResult {
            file: "item.go".into(),
            lines: (1, 5),
            code: code.into(),
            ..Default::default()
        };
        let reads = evidence(&src, 2, "load(", &[&hit]).unwrap();
        assert_eq!(
            reads
                .iter()
                .map(|r| (r.line, r.secondary))
                .collect::<Vec<_>>(),
            [(4, false), (3, true)]
        );
    }

    #[test]
    fn iteration_does_not_leak_past_the_body_or_cross_arguments() {
        check(
            "x.js",
            "function f(){\n for (const x of load()) {\n send(x);\n }\n send(x);\n}",
            Some(3),
        );
        check(
            "x.py",
            "def f():\n    for x in load():\n        save(x)\n    reject(x)",
            Some(3),
        );
        check("x.cs","class C { async Task F(){\n await foreach (var x in load().WithOptions(false)) {\n consume(x);\n }\n}}",Some(3));
        check("x.cs","class C { async Task F(){\n await foreach (var x in obj.GetItems(load())) {\n consume(x);\n }\n}}",None);
    }

    #[test]
    fn local_call_delivers_a_member_comparison() {
        check("item.js", "function pick(db) {\n  const x = db && db.load(1);\n  if (x?.status === 'ready') save();\n}", Some(3));
        check("item.js", "function pick(db) {\n  const x = db.load(1);\n  if (!x) return;\n  if (x?.status === 'ready') save();\n}", Some(4));
        check(
            "item.go",
            "func pick() {\n x := load()\n if x.Status != 1 { return }\n}",
            Some(3),
        );
        check(
            "item.py",
            "def pick():\n    x = load()\n    return x.status == 'ok'",
            Some(3),
        );
        check(
            "item.rs",
            "fn pick() {\n let x = load();\n if x.status == 1 { return; }\n}",
            Some(3),
        );
    }

    #[test]
    fn follows_call_arguments_receivers_and_returns() {
        check(
            "item.java",
            "class A { void send() {\n Item x = db.load();\n post(x.id());\n}}",
            Some(3),
        );
        check(
            "item.ts",
            "async function send(){\n const x = await api.load();\n return x['id'];\n}",
            Some(3),
        );
        check(
            "item.go",
            "func send(){\n x, err := load()\n if err != nil {return}\n post(x)\n}",
            Some(4),
        );
        check(
            "item.py",
            "def send():\n    x = load()\n    data = other.x\n    return 1 + x",
            Some(4),
        );
        check(
            "item.rs",
            "fn send(){\n let x = load()?;\n post(x);\n}",
            Some(3),
        );
    }
    #[test]
    fn unrelated_calls_and_tests_are_not_context() {
        check(
            "item.js",
            "function pick() {\n const x = other(), y = load();\n post(x);\n}",
            None,
        );
        check(
            "item.go",
            "func pick(){\n x, y := other(), load()\n post(x)\n}",
            None,
        );
        check(
            "item.js",
            "function pick() {\n const x = load();\n expect(x).toBe(1);\n}",
            None,
        );
        check(
            "item.js",
            "function pick() {\n const x = load();\n post(x); test('case', other);\n}",
            None,
        );
    }
    #[test]
    fn ignores_other_bindings_and_mutations() {
        check(
            "item.rs",
            "fn pick() {\n let mut x=load();\n reset(&mut x);\n post(x);\n}",
            None,
        );
        check(
            "item.rs",
            "fn pick() {\n let x=load();\n info!(x = other);\n}",
            None,
        );
        check(
            "item.js",
            "function pick() {\n const x = other(); // load(1)\n post(x);\n}",
            None,
        );
        for middle in [
            "x = clear();",
            "({x} = clear());",
            "x.status = 2;",
            "x.status++;",
            "foo(x, x = other());",
        ] {
            check("item.js", &format!("function pick() {{\n let x = load();\n {middle}\n if (x.status === 0) done();\n}}"), None);
        }
        check("item.js", "function pick() {\n const x = load();\n if (ok) { const x = other(); if (x.status === 0) done(); }\n}", None);
        check(
            "item.js",
            "function pick() {\n const x = load();\n run(x => x.status === 0);\n}",
            None,
        );
        check(
            "item.js",
            "function pick() {\n const x = wrap(load());\n return x.status === 0;\n}",
            Some(3),
        );
        check(
            "item.go",
            "func pick() {\n x := load()\n x = other()\n if x.Status == 0 { return }\n}",
            None,
        );
        check(
            "item.go",
            "func pick() {\n x := load()\n if x := other(); x.Status != 0 { return }\n}",
            None,
        );
        check(
            "item.py",
            "def pick():\n    x = load()\n    return 'x.status == 0'  # x.status == 0",
            None,
        );
        check(
            "item.py",
            "def pick():\n    x = load()\n    x.status = 0\n    return x.status == 0",
            None,
        );
        check(
            "item.rs",
            "fn pick() {\n let x = load();\n let x = other();\n if x.status == 0 {}\n}",
            None,
        );
    }

    #[test]
    fn escaped_spellings_can_hide_rebindings_in_either_direction() {
        for (name, other) in [("x", "r#x"), ("r#x", "x")] {
            check(
                "x.rs",
                &format!("fn f(){{\n let {name}=load();\n let {other}=next();\n send({name});\n}}"),
                None,
            );
        }
        for (name, other) in [
            ("x", "@x"),
            ("@x", "x"),
            ("x", r"\U00000078"),
            (r"\u0078", "x"),
        ] {
            check(
                "x.cs",
                &format!(
                    "class C {{ void F(){{\n var {name}=load();\n {other}=next();\n send({name});\n}}}}"
                ),
                None,
            );
        }
        check(
            "x.rs",
            "fn f(){\n let x=load();\n let r#other=next();\n send(x);\n}",
            Some(4),
        );
    }

    #[test]
    fn a_go_type_switch_can_shadow_an_outer_binding() {
        check(
            "x.go",
            "func f(){\n x:=load()\n switch x:=other().(type) {\n case string: post(x)\n }\n}",
            None,
        );
    }

    #[test]
    fn a_macro_inside_a_test_module_cannot_supply_production_context() {
        check(
            "x.rs",
            "#[cfg(test)] mod tests { wrap! { fn helper(){\n let x=load();\n send(x);\n} } }",
            None,
        );
    }
}
