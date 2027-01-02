//! A short use site for an explicitly named pair of operations.
//! Keep the declaration and the caller separate. Shared words or an
//! argument passed to both operations do not establish a flow.
use super::super::search_output::{
    binding, compact_rows, early_exit_guard, header_end, is_function, is_guard, statement,
};
use super::*;
use support::{range, text};

fn single(n: Node<'_>) -> Option<Node<'_>> {
    (n.named_child_count() == 1)
        .then(|| n.named_child(0))
        .flatten()
}

fn call(n: Node<'_>) -> Option<Node<'_>> {
    let n = statement(n);
    let n = match n.kind() {
        "lexical_declaration" | "variable_declaration" => single(n)?,
        "return_expression" | "return_statement" => single(n)?,
        _ => n,
    };
    let n = match n.kind() {
        "variable_declarator" | "let_declaration" => n.child_by_field_name("value")?,
        "assignment" | "short_var_declaration" | "assignment_statement" => {
            n.child_by_field_name("right")?
        }
        _ => n,
    };
    let n = if n.kind() == "expression_list" {
        single(n)?
    } else {
        n
    };
    matches!(n.kind(), "call" | "call_expression").then_some(n)
}

fn passes(lhs: Node, args: Node, source: &str) -> bool {
    if args.named_child_count() > 16 || lhs.named_child_count() > 16 {
        return false;
    }
    let mut names = Vec::new();
    match lhs.kind() {
        "identifier" => names.push(text(lhs, source)),
        "object_pattern" | "array_pattern" | "tuple_pattern" | "pattern_list"
        | "expression_list" => {
            for part in lhs.named_children(&mut lhs.walk()) {
                if !matches!(
                    part.kind(),
                    "identifier" | "shorthand_property_identifier_pattern"
                ) {
                    return false;
                }
                names.push(text(part, source));
            }
        }
        _ => return false,
    }
    // Earlier arguments can overwrite a value before it is read.
    for n in args.named_children(&mut args.walk()) {
        if n.kind() != "identifier" {
            return false;
        }
        if text(n, source) != "_" && names.contains(&text(n, source)) {
            return true;
        }
    }
    false
}

fn bare<'a>(call: Node, source: &'a str) -> Option<&'a str> {
    let name = call.child_by_field_name("function")?;
    (name.kind() == "identifier").then(|| text(name, source))
}

fn span<'a>(
    first: Node,
    source: &'a str,
    names: &[&str],
    target: &str,
) -> Option<(usize, usize, &'a str, &'a str)> {
    let lhs = binding(first)?;
    let a = bare(call(first)?, source)?;
    if !names.contains(&a) {
        return None;
    }
    let next = first.next_named_sibling()?;
    let second = call(next)?;
    let b = bare(second, source)?;
    if a == b
        || a != target && b != target
        || !names.contains(&b)
        || !passes(lhs, second.child_by_field_name("arguments")?, source)
        || first.has_error()
        || next.has_error()
        || range(first).1 >= range(next).0
    {
        return None;
    }
    let mut end = range(next).1;
    if let (Some(value), Some(guard)) = (binding(next), next.next_named_sibling()) {
        if value.kind() == "identifier"
            && early_exit_guard(guard)
            && range(guard).1 <= end + 4
            && guard.child_by_field_name("condition").is_some_and(|cond| {
                let mut cond = cond;
                while matches!(
                    cond.kind(),
                    "parenthesized_expression" | "unary_expression" | "not_operator"
                ) {
                    let Some(inner) = single(cond) else {
                        return false;
                    };
                    cond = inner;
                }
                cond.kind() == "identifier" && text(cond, source) == text(value, source)
            })
        {
            end = range(guard).1;
        }
    }
    let start = range(first).0;
    if end - start >= 10 {
        return None;
    }
    Some((start, end, a, b))
}

// A nested method may close over a different binding of either
// operation. Permit a local helper declaration only when it cannot
// be confused with a candidate declaration in the same file.
fn unshadowed(
    host: Node,
    source: &str,
    a: &str,
    b: &str,
    docs: &[Candidate],
    d: &Candidate,
) -> bool {
    let mut cursor = host.walk();
    let mut nodes = vec![host];
    let mut local = false;
    for _ in 0..4096 {
        let Some(n) = nodes.pop() else { return true };
        nodes.extend(n.named_children(&mut cursor));
        if !matches!(
            n.kind(),
            "identifier" | "shorthand_property_identifier_pattern"
        ) || ![a, b].contains(&text(n, source))
        {
            continue;
        }
        let Some(p) = n.parent() else { return false };
        if p.kind() == "call_expression" && p.child_by_field_name("function") == Some(n) {
            continue;
        }
        if local
            || p.kind() != "function_declaration"
            || p.child_by_field_name("name") != Some(n)
            || docs
                .iter()
                .any(|c| c.path == d.path && c.name == text(n, source))
        {
            return false;
        }
        local = true;
    }
    false
}

enum Window {
    Ambiguous,
    Rows(HashSet<usize>),
}

fn window(
    d: &Candidate,
    target: &str,
    names: &[&str],
    docs: &[Candidate],
    allow_tests: bool,
) -> Option<Window> {
    d.with_body(|body, source| {
        let mut stack = vec![body];
        let mut found = None;
        let mut cursor = body.walk();
        let mut budget = 4096usize;
        while let Some(node) = stack.pop() {
            if budget == 0 {
                return Some(Window::Ambiguous);
            }
            budget -= 1;
            if node != body && is_function(node.kind()) {
                // Include registered object methods and returned operation
                // tables. Never traverse arbitrary uncalled local functions.
                if node.kind() != "method_definition"
                    || !node.parent().is_some_and(|p| {
                        p.kind() == "object"
                            && p.parent().is_some_and(|n| {
                                matches!(n.kind(), "arguments" | "return_statement")
                            })
                    })
                {
                    continue;
                }
            }
            if matches!(
                node.kind(),
                "block" | "statement_block" | "statement_list" | "compound_statement"
            ) {
                for stmt in node.named_children(&mut cursor) {
                    if let Some(pos) = span(stmt, source, names, target) {
                        if found.replace((stmt, pos)).is_some() {
                            return Some(Window::Ambiguous);
                        }
                    }
                }
            }
            stack.extend(node.named_children(&mut cursor));
        }
        let (stmt, (lo, hi, a, b)) = found?;
        let scope =
            std::iter::successors(stmt.parent(), |n| n.parent()).find(|n| is_function(n.kind()))?;
        let (refs, _) = support::references_with_sites(scope, source, None, |_, _| {});
        let tree = &d.snapshot()?.1;
        let root = tree.root_node();
        if root.descendant_count() > 40000 || root.has_error() {
            return Some(Window::Ambiguous);
        }
        if !allow_tests {
            let lang = get_language_impl(d.path.extension()?.to_str()?)?;
            if !navigation::test_free(tree, source, lang.as_ref(), (lo, hi)) {
                return None;
            }
        }
        if root.kind() == "program" {
            let (writes, _) = support::possible_writes(root, source);
            if writes.contains(a) || writes.contains(b) {
                return None;
            }
        }
        if [a, b].iter().any(|name| {
            refs.get(&(name, false)) != Some(&true)
                || support::uncertain_callable(root, source, name)
        }) {
            return None;
        }
        let host = body.parent()?;
        if scope != host && !unshadowed(host, source, a, b, docs, d) {
            return None;
        }

        // Use the same header boundaries as the outline renderer. Never
        // drop an enclosing branch to squeeze an excerpt onto the page.
        let mut rows = HashSet::from([d.lines.0]);
        for n in std::iter::successors(stmt.parent(), |n| n.parent()) {
            if is_function(n.kind()) || is_guard(n.kind()) {
                let end = header_end(n, source.as_bytes());
                if end > lo || end > range(n).0 + 10 {
                    return None;
                }
                rows.extend(range(n).0..=end);
                if rows.len() > 20 {
                    return Some(Window::Ambiguous);
                }
            }
            if n == host {
                break;
            }
        }
        rows.extend(lo..=hi);
        Some(Window::Rows(rows))
    })
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
    allowed: &HashSet<PathBuf>,
) {
    let [query] = options.queries else { return };
    if options.no_merge
        || options.exact
        || out.is_empty()
        || out.len() >= options.max_results.unwrap_or(usize::MAX)
        || docs.len() > 256
    {
        return;
    }
    let names: Vec<_> = query
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|n| n.len() >= 3)
        .collect();
    if !(2..=16).contains(&names.len()) {
        return;
    }
    let Some(target) = docs.iter().take(12).find(|d| {
        d.owner.is_empty()
            && d.eligible
            && !d.test
            && evidence::linkable(d)
            && names.contains(&d.name.as_str())
            && out.iter().any(|h| {
                h.lines == d.lines && Path::new(&h.file) == d.path.as_path() && h.code == d.code
            })
    }) else {
        return;
    };
    let mut found = None;
    let candidates = docs.iter().filter(|d| {
        d.path == target.path
            && d.eligible
            && !d.test
            && !d.ambiguous
            && d.lines != target.lines
            && d.code.contains(&target.name)
            && names
                .iter()
                .any(|&n| n != target.name && d.code.contains(n))
    });
    // Skipping a large or seventh candidate could hide a competing use.
    for (i, d) in candidates.enumerate() {
        if i >= 6 || d.code.len() > 32000 || !allowed.contains(d.path.as_ref()) {
            return;
        }
        if !d.same_scope(target) {
            continue;
        }
        let Some(anchors) = window(d, &target.name, &names, docs, options.allow_tests) else {
            continue;
        };
        let Window::Rows(anchors) = anchors else {
            return;
        };
        if found.is_some() || cooccurrence::overlap(d, out) {
            return;
        }
        found = Some((d, anchors));
    }
    let Some((caller, rows)) = found else {
        return;
    };
    let mut hit = result(caller, ContextRole::Support, intent);
    hit.code = compact_rows(
        caller.lines,
        caller.code.lines().enumerate().filter_map(|(i, s)| {
            rows.contains(&(caller.lines.0 + i))
                .then_some((caller.lines.0 + i, s))
        }),
    );
    if hit.code.len() > 1600 || hit.code.lines().count() > 20 {
        return;
    }
    if fits_page(out, None, &hit.code, options) {
        out.push(hit);
    }
}
