//! Complete one short operation linked to the current page by a common
//! expression or a requested method of a visible type. No call edge is inferred.
use super::*;
use support::text;

fn contains(code: &str, name: &str) -> bool {
    code.split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|s| s == name)
}

fn symbols(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| s.len() >= 3)
}

// A returned test of the same indexed parameter that the primary assigns
// can explain whether an existing entry will be overwritten. Require both
// parameters and a shared operation name, even if the key spelling matches.
fn assigned(primary: &Candidate) -> Option<String> {
    if !primary.code.contains('[') || !compound(&primary.name) {
        return None;
    }
    primary.with_body(|body, src| {
        let mut cursor = body.walk();
        for stmt in body.named_children(&mut cursor) {
            let node = if stmt.kind() == "expression_statement" {
                stmt.named_child(0)
            } else {
                Some(stmt)
            };
            let Some(node) = node else { continue };
            if !matches!(
                node.kind(),
                "assignment_expression" | "assignment" | "assignment_statement"
            ) {
                continue;
            }
            let Some(left) = node.child_by_field_name("left") else {
                continue;
            };
            if !matches!(
                left.kind(),
                "subscript_expression" | "subscript" | "index_expression"
            ) {
                continue;
            }
            let key = text(left, src);
            let args: Vec<_> = symbols(key).collect();
            if args.len() == 2
                && args.iter().all(|w| contains(&primary.signature, w))
                && args.iter().any(|w| compound(w))
            {
                return Some(key.to_owned());
            }
        }
        None
    })
}

// A generic pair such as "start end" is insufficient. Require two
// explicitly requested compound fields of one receiver, or a named
// operation applied directly to another requested member.
fn member<'a>(n: Node, src: &'a str) -> Option<(&'a str, &'a str)> {
    if !matches!(
        n.kind(),
        "member_expression" | "selector_expression" | "attribute" | "field_expression"
    ) {
        return None;
    }
    text(n, src).rsplit_once('.')
}

fn operation(n: Node, src: &str, names: &[&str], absent: &[&str]) -> Option<bool> {
    let fun = n.child_by_field_name("function")?;
    if let Some((_, method)) = member(fun, src) {
        // A newly mentioned operation in a constructed class must be
        // consumed, not a standalone diagnostic or logging call.
        return Some(absent.contains(&method) && n.parent()?.kind() != "expression_statement");
    }
    let name = text(fun, src);
    if fun.kind() != "identifier" || !names.iter().any(|w| w.eq_ignore_ascii_case(name)) {
        return None;
    }
    let args = n.child_by_field_name("arguments")?;
    let (_, arg) = member(args.named_child(0)?, src)?;
    Some(args.named_child_count() == 1 && names.contains(&arg) && !name.eq_ignore_ascii_case(arg))
}

fn returned_test(n: Node, src: &str, key: &str) -> Option<bool> {
    let parent = n.parent()?;
    if text(n, src) != key
        || !(parent.kind() == "comparison_operator"
            || parent.kind() == "binary_expression"
                && matches!(
                    text(parent.child_by_field_name("operator")?, src),
                    "==" | "===" | "!=" | "!==" | "<" | ">" | "<=" | ">="
                ))
    {
        return None;
    }
    let mut current = parent;
    while matches!(
        current.kind(),
        "comparison_operator"
            | "binary_expression"
            | "parenthesized_expression"
            | "boolean_operator"
    ) {
        current = current.parent()?;
    }
    Some(current.kind() == "return_statement")
}

fn expression(body: Node, src: &str, names: &[&str], absent: &[&str], index: Option<&str>) -> bool {
    let mut stack = vec![body];
    while let Some(n) = stack.pop() {
        let kind = n.kind();
        if kind.contains("string")
            || kind.contains("comment")
            || super::super::search_output::is_function(kind)
        {
            continue;
        }
        match kind {
            "subscript_expression" | "subscript" | "index_expression"
                if index.is_some_and(|k| returned_test(n, src, k) == Some(true)) =>
            {
                return true
            }
            "call" | "call_expression" | "invocation_expression"
                if operation(n, src, names, absent) == Some(true) =>
            {
                return true
            }
            "binary_expression" | "binary_operator" => {
                let field = |side| n.child_by_field_name(side).and_then(|c| member(c, src));
                if let (Some((receiver, a)), Some((other, b))) = (field("left"), field("right")) {
                    if receiver == other
                        && a != b
                        && [a, b].iter().all(|w| compound(w) && names.contains(w))
                    {
                        return true;
                    }
                }
            }
            _ => {}
        }
        stack.extend(n.named_children(&mut n.walk()));
    }
    false
}

pub(super) fn find(
    out: &[SearchResult],
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
) -> Option<SearchResult> {
    let names: Vec<_> = symbols(options.queries.first()?).collect();
    if !(3..=12).contains(&names.len()) || !names.iter().any(|w| compound(w)) {
        return None;
    }
    let absent: Vec<_> = names
        .iter()
        .copied()
        .filter(|w| !out.iter().any(|r| contains(&r.code, w)))
        .collect();
    let primary = docs.first()?;
    let written = out
        .first()
        .filter(|h| h.code == primary.code)
        .and_then(|_| assigned(primary));
    let mut scans = 0;
    for d in docs.iter().take(20) {
        if !d.eligible
            || d.ambiguous
            || d.test
            || d.code.len() > 1800
            || d.lines.1 - d.lines.0 >= 16
            || d.lines.0 == d.lines.1
            || cooccurrence::overlap(d, out)
        {
            continue;
        }
        let same = out.iter().any(|r| Path::new(&r.file) == d.path.as_path());
        let key = written.as_deref().filter(|k| {
            d.code.contains(k)
                && symbols(k).all(|w| contains(&d.signature, w))
                && (term_mask(&d.name, &intent.terms) & term_mask(&primary.name, &intent.terms))
                    .count_ones()
                    >= 2
        });
        let constructed = same
            && !d.owner.is_empty()
            && absent.iter().any(|w| contains(&d.code, w))
            && docs.iter().take(20).any(|c| {
                c.path == d.path
                    && c.direct
                        .iter()
                        .any(|&i| !c.calls[i].1 && c.calls[i].0 == d.owner)
                    && out.iter().any(|r| {
                        r.lines == c.lines
                            && Path::new(&r.file) == c.path.as_path()
                            && r.code == c.code
                    })
            });
        let in_file = same
            && names
                .iter()
                .filter(|w| symbols(&d.code).any(|s| s.eq_ignore_ascii_case(w)))
                .take(2)
                .count()
                >= 2;
        if key.is_none() && !constructed && !in_file {
            continue;
        }
        scans += 1;
        if scans > 4 {
            break;
        }
        let good = d.with_body(|node, source| {
            Some(expression(
                node,
                source,
                if same { &names } else { &[] },
                if constructed { &absent } else { &[] },
                key,
            ))
        });
        if good == Some(true) {
            return Some(result(d, ContextRole::Related, intent));
        }
    }
    None
}
