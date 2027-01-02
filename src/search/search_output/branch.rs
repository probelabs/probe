//! Keep switch and match context for calls and named branch queries.
use super::super::{
    definitions::term,
    support::{range, text},
};
use super::*;
use probe_code::search::elastic_query::Expr;

// A named refinement can include unquoted (and therefore stemmed) modifiers.
// Require an explicit symbol as well, so prose and single names stay compact.
pub(super) fn named_query(plan: &QueryPlan) -> bool {
    if plan.exact || !plan.excluded_terms.is_empty() || !(2..=16).contains(&plan.term_indices.len())
    {
        return false;
    }
    let mut pending = vec![&plan.ast];
    while let Some(expr) = pending.pop() {
        match expr {
            Expr::Term {
                keywords,
                field: None,
                excluded: false,
                exact: true,
                ..
            } if keywords.len() == 1 => {
                let key = &keywords[0];
                if key.len() >= 4
                    && key.bytes().all(|c| c == b'_' || c.is_ascii_alphanumeric())
                    && (key.contains('_') || key.bytes().any(|c| c.is_ascii_uppercase()))
                {
                    return true;
                }
            }
            Expr::And(a, b) | Expr::Or(a, b) => pending.extend([a.as_ref(), b.as_ref()]),
            _ => {}
        }
    }
    false
}

fn discriminant(pattern: Node, source: &str, terms: &[String], named_owner: bool) -> bool {
    let mut pending = vec![pattern];
    while let Some(node) = pending.pop() {
        // Match the selected field or variant, never the name of a common
        // namespace, an argument to a predicate, or a string in a case.
        let field = match node.kind() {
            "scoped_identifier" => "name",
            "selector_expression" | "field_expression" if named_owner => "field",
            "member_expression" if named_owner => "property",
            "match_pattern"
            | "expression_list"
            | "binary_expression"
            | "parenthesized_expression" => {
                let mut cursor = node.walk();
                pending.extend(node.named_children(&mut cursor));
                continue;
            }
            _ => continue,
        };
        if let Some(id) = node.child_by_field_name(field) {
            let value = text(id, source);
            if value.len() >= 4
                && (terms.iter().any(|kw| kw.eq_ignore_ascii_case(value))
                    || (node.kind() == "scoped_identifier" && terms.contains(&term(value))))
            {
                return true;
            }
        }
    }
    false
}

fn candidate(
    row: usize,
    source: &OutlineSource,
    section: &[&SearchResult],
    shown: &HashSet<usize>,
) -> Option<(usize, usize)> {
    let arm = std::iter::successors(Some(source.node_at(row)?), |n| n.parent())
        .take(8)
        .find(|n| {
            matches!(
                n.kind(),
                "expression_case" | "match_arm" | "switch_case" | "case_statement"
            )
        })?;
    let (first, last) = range(arm);
    let pattern = arm
        .child_by_field_name("pattern")
        .or_else(|| arm.child_by_field_name("value"))?;
    if first != row
        || end_line(pattern) != row
        || last.saturating_sub(first) >= 20
        || arm.byte_range().len() > 1800
        || arm.has_error()
        // A zero column is the start of the following line, outside the arm.
        || arm.end_position().column != 0 && !shown.contains(&last)
            && !source
                .lines
                .get(last - 1)?
                .get(arm.end_position().column..)?
                .trim()
                .is_empty()
    {
        return None;
    }
    let owner =
        std::iter::successors(arm.parent(), |n| n.parent()).find(|n| is_function(n.kind()))?;
    let id = function_name(owner)?;
    let name = text(id, source.text);
    if owner.has_error() || !shown.contains(&(id.start_position().row + 1)) {
        return None;
    }
    let mut decision = false;
    let mut pending = vec![arm];
    while let Some(node) = pending.pop() {
        if is_function(node.kind()) {
            return None;
        }
        decision |= node != arm
            && is_guard(node.kind())
            && !shown.contains(&(node.start_position().row + 1));
        let mut cursor = node.walk();
        pending.extend(node.named_children(&mut cursor));
    }
    if !decision {
        return None;
    }
    let lang = source.language.as_ref()?;
    if std::iter::successors(Some(owner), |n| n.parent())
        .any(|n| lang.is_test_node(&n, source.text.as_bytes()))
    {
        return None;
    }
    // Require a single live lexical hit to cover the whole arm. Never read
    // past the selected fragment or complete stale, already prepared code.
    section
        .iter()
        .any(|hit| {
            let (lo, hi) = hit.lines;
            lo > 0
                && lo <= first
                && hi >= last
                && hit.matched_keywords.as_ref().is_some_and(|terms| {
                    let named = terms.iter().any(|kw| kw.eq_ignore_ascii_case(name));
                    discriminant(pattern, source.text, terms, named)
                })
                && source
                    .lines
                    .get(lo - 1..hi)
                    .is_some_and(|s| hit.code.lines().eq(s.iter().copied()))
        })
        .then_some((first, last))
}

pub(super) fn expand(
    section: &[&SearchResult],
    source: &OutlineSource,
    lines: &[(usize, OutlineLineType)],
) -> Option<Vec<(usize, OutlineLineType)>> {
    if crate::language::is_test_file(Path::new(&section.first()?.file)) {
        return None;
    }
    let shown = lines.iter().map(|&(n, _)| n).collect();
    let (first, last) = lines
        .iter()
        .filter(|(_, kind)| *kind == OutlineLineType::MatchedLine)
        .take(128)
        .find_map(|&(row, _)| candidate(row, source, section, &shown))?;
    let mut out = lines.to_vec();
    out.extend(
        (first..=last)
            .filter(|n| !shown.contains(n))
            .map(|n| (n, OutlineLineType::NestedContext)),
    );
    out.sort_unstable_by_key(|(n, _)| *n);
    Some(out)
}

// Rust match arms, Python case clauses and JS cases already contribute
// enclosing guards. Other grammars put the label next to the statements
// in a single node. Read only through the direct delimiter of that node.
pub(super) fn invocation_label(
    node: Node,
    source: &OutlineSource,
    line: usize,
    query: &str,
) -> Option<(usize, usize)> {
    let arm = std::iter::successors(Some(node), |n| n.parent())
        .take(24)
        .take_while(|n| !is_function(n.kind()) && n.kind() != "lambda_expression")
        .find(|n| {
            matches!(
                n.kind(),
                "switch_expression_arm"
                    | "switch_section"
                    | "switch_rule"
                    | "switch_block_statement_group"
                    | "type_case"
                    | "expression_case"
                    | "communication_case"
                    | "default_case"
                    | "case_statement"
            )
        })?;
    let first = arm.start_position().row + 1;
    if first >= line || arm.has_error() || query.is_empty() {
        return None;
    }
    let mut cursor = arm.walk();
    let separator = arm
        .children(&mut cursor)
        .take(16)
        .take_while(|child| child.start_position().row < line)
        .filter(|t| matches!(t.kind(), ":" | "=>" | "->"))
        .last()?;
    let end = end_line(separator);
    let last = end.min(line - 1);
    // Don't copy a preceding arm, an inline statement, or a large pattern.
    if end > line
        || last < first
        || last - first >= 4
        || !source
            .lines
            .get(first - 1)?
            .get(..arm.start_position().column)?
            .trim()
            .is_empty()
        || source
            .lines
            .get(first - 1..last)?
            .iter()
            .map(|s| s.len())
            .sum::<usize>()
            > 512
        || end < line && {
            let suffix = source
                .lines
                .get(end - 1)?
                .get(separator.end_position().column..)?
                .trim();
            !matches!(suffix, "" | "{") && !suffix.starts_with("//")
        }
    {
        return None;
    }

    matched_call(arm, source, line, query).map(|_| (first, last))
}

pub(super) fn matched_call<'a>(
    scope: Node<'a>,
    source: &OutlineSource,
    line: usize,
    query: &str,
) -> Option<Node<'a>> {
    // Confirm the matched bytes name a call, including partial and qualified
    // literals such as ".Send(". A string or comment cannot supply a callee.
    let row = line - 1;
    let raw = source.lines.get(row)?;
    let target = query.split(['(', '<']).next()?.trim_end();
    let leaf = target.rsplit(['.', ':', '>']).next()?;
    if raw.len() > 512 || leaf.is_empty() {
        return None;
    }
    let offset = target.len() - leaf.len();
    raw.as_bytes()
        .windows(query.len())
        .enumerate()
        .filter(|(_, s)| s.eq_ignore_ascii_case(query.as_bytes()))
        .take(8)
        .find_map(|(column, _)| {
            let id = scope.named_descendant_for_point_range(
                Point::new(row, column + offset),
                Point::new(row, column + target.len()),
            )?;
            usage::call_of(id)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_outline_keeps_the_calling_arm_and_prioritizes_matches() {
        let code = r#"class Dispatch {
    bool Run(object job) => job switch
    {
        Emergency other => other.Skip(),
        _ when job is Handler next
            && next.Ready
            => next.Send(),
        _ => false
    };
}"#;
        let path = "Dispatch.cs";
        let source = OutlineSource::new(path, code);
        let hit = SearchResult {
            file: path.into(),
            code: code.into(),
            lines: (1, source.lines.len()),
            matched_lines: Some(vec![6]),
            ..Default::default()
        };
        let plan = crate::search::query::create_query_plan(".send(", true).unwrap();
        let (lines, closings) = file_outline(&[&hit], &source, exact_name(Some(&plan)));
        assert!(lines.contains(&(7, OutlineLineType::MatchedLine)));
        for xml in [false, true] {
            let rows = outline_rows(
                lines.iter().copied(),
                &source.lines,
                path,
                &closings,
                0,
                xml,
            );
            let mut budget = OutlineBudget::default();
            budget.render(&rows, xml, false, false);
            assert!(budget.shown.contains(&5) && budget.shown.contains(&6));
            assert!(!budget.shown.contains(&4) && !budget.shown.contains(&8));

            let mut tight = OutlineBudget {
                max_bytes: Some(source.lines[6].len()),
                ..Default::default()
            };
            tight.render(&rows, xml, false, false);
            assert_eq!(tight.shown, [7]);
        }
    }

    #[test]
    fn only_a_real_invocation_can_restore_a_bounded_case_label() {
        let code = r#"class Dispatch {
    void Run(object job) {
        switch (job) {
            case Handler next when next.Ready:
            {
                Log("next.Send(");
                // next.Send();
                Prepare();
                next.Send();
                break;
            }
            case Backup other: Prepare();
                other.Send();
                break;
        }
    }
}"#;
        let source = OutlineSource::new("Cases.cs", code);
        let label = |n| invocation_label(source.node_at(n).unwrap(), &source, n, ".Send(");
        assert_eq!(label(6), None);
        assert_eq!(label(7), None);
        assert_eq!(label(9), Some((4, 4)));
        assert_eq!(label(13), None);
    }

    #[test]
    fn case_delimiters_belong_to_the_enclosing_grammar() {
        for (path, code) in [
            ("Router.java", "class Router { void run(Object o) { switch (o) {\ncase Handler h ->\n h.send();\ndefault -> {}\n} } }"),
            ("router.go", "package router\nfunc run(h any) { switch h := h.(type) {\ncase Handler:\n h.send()\n} }"),
            ("router.c", "void run(int x) { switch (x) {\ncase 1:\n send();\n break;\n} }"),
        ] {
            let source = OutlineSource::new(path, code);
            let line = source.lines.iter().position(|s| s.contains("send(")).unwrap() + 1;
            let node = source.node_at(line).unwrap();
            assert_eq!(
                invocation_label(node, &source, line, "send"),
                Some((line-1, line-1)),
                "{path}",
            );
        }
    }
}
