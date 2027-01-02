//! Try a small, complete decision inside a single ranked lexical owner.
//! No new files, prepared bodies, or cross-declaration links.
use super::super::{
    definitions,
    support::{self, range, text},
};
use super::*;

type Lines = BTreeMap<usize, OutlineLineType>;

fn decision(n: Node) -> bool {
    is_guard(n.kind())
        || matches!(
            n.kind(),
            "expression_switch_statement"
                | "type_switch_statement"
                | "expression_case"
                | "type_case"
                | "switch_expression"
        )
}

// Does the gap affect an outcome the outline has already introduced?
// Do not infer that two unrelated fields share a value just because they
// have the same receiver. Preserve the entire qualified assignment target.
fn coupled(owner: Node, src: &OutlineSource, visible: &Lines) -> bool {
    let mut stack = vec![owner];
    let mut cursor = owner.walk();
    let bytes = src.text.as_bytes();
    let mut produced = Vec::new();
    let mut tested = Vec::new();
    let mut returned = Vec::new();
    let mut hidden = Vec::new();
    while let Some(n) = stack.pop() {
        if n != owner
            && (is_function(n.kind())
                || matches!(
                    n.kind(),
                    "class_definition" | "class_declaration" | "lambda_expression"
                ))
        {
            return false;
        }
        if is_comment_node(&n) || n.kind().contains("string") {
            continue;
        }
        stack.extend(n.named_children(&mut cursor));
        let (first, last) = range(n);
        let shown = visible.contains_key(&first);
        if shown && decision(n) {
            if let Some(test) = n.child_by_field_name("condition") {
                if (range(test).0..=range(test).1).all(|i| visible.contains_key(&i)) {
                    let mut names = HashSet::new();
                    collect_identifiers(test, bytes, &mut names, ReadMode::WithoutReceivers);
                    tested.push((first, names));
                }
            }
        }
        if let Some(lhs) = single_binding(n) {
            if shown && (first..=last).all(|i| visible.contains_key(&i)) {
                produced.push((last, text(lhs, src.text)));
            } else if !shown {
                hidden.push((n, Some(text(lhs, src.text))));
            }
        } else if is_exit(n) {
            if shown && (first..=last).all(|i| visible.contains_key(&i)) {
                let mut names = HashSet::new();
                collect_identifiers(n, bytes, &mut names, ReadMode::WithoutReceivers);
                returned.push((first, names));
            } else if !shown {
                hidden.push((n, None));
            }
        }
    }
    hidden.into_iter().any(|(op, lhs)| {
        let guards = std::iter::successors(op.parent(), |n| n.parent())
            .take_while(|p| *p != owner)
            .filter(|p| decision(*p));
        let (a, b) = range(op);
        if let Some(name) = lhs {
            // A returned member or local is set conditionally. For a loop,
            // a hidden update can feed a test on the next iteration.
            return guards.into_iter().any(|p| {
                if returned
                    .iter()
                    .any(|(line, names)| *line > b && names.contains(name))
                {
                    return true;
                }
                let (lo, hi) = range(p);
                matches!(
                    p.kind(),
                    "for_statement"
                        | "for_expression"
                        | "for_in_statement"
                        | "while_statement"
                        | "while_expression"
                        | "loop_statement"
                        | "loop_expression"
                ) && tested
                    .iter()
                    .any(|(line, names)| (lo..=hi).contains(line) && names.contains(name))
            });
        }
        // An unseen alternative tests visible values, and changes an exit.
        for p in guards.filter(|p| !visible.contains_key(&range(*p).0)) {
            let Some(test) = p
                .child_by_field_name("condition")
                .or_else(|| p.child_by_field_name("value"))
            else {
                continue;
            };
            let mut names = HashSet::new();
            collect_identifiers(test, bytes, &mut names, ReadMode::WithoutReceivers);
            if produced
                .iter()
                .any(|(line, name)| *line < a && names.contains(name))
                || tested
                    .iter()
                    .any(|(line, prior)| *line < a && !names.is_disjoint(prior))
            {
                return true;
            }
        }
        false
    })
}

pub(super) enum Request {
    Coupled,
    Pair([String; 2]),
}

// The agent explicitly named this operation and can already see its
// boundaries. Restore a missing computation, never a comment-only gap.
fn named_gap(f: Node, src: &OutlineSource, missing: &[usize], names: &[String; 2]) -> bool {
    let Some(id) = function_name(f) else {
        return false;
    };
    let name = text(id, src.text);
    if !names.iter().any(|s| s == name) {
        return false;
    }
    let mut todo = vec![f];
    let mut cursor = f.walk();
    let mut executable = false;
    while let Some(n) = todo.pop() {
        if n != f
            && (is_function(n.kind())
                || matches!(
                    n.kind(),
                    "class_definition" | "class_declaration" | "lambda_expression"
                ))
        {
            return false;
        }
        if missing.contains(&range(n).0)
            && (decision(n)
                || is_exit(n)
                || single_binding(n).is_some()
                || matches!(n.kind(), "match_arm" | "call_expression" | "call"))
        {
            executable = true;
        }
        todo.extend(n.named_children(&mut cursor));
    }
    if !executable || !invocation::unique(f, name, src.text) {
        return false;
    }
    // A later binding can replace a unique declaration in a dynamic module.
    if let Some(scope) =
        invocation::declaration_scope(f).filter(|s| matches!(s.kind(), "module" | "program"))
    {
        if support::module_bindings(scope, src.text).contains_key(name)
            || support::uncertain_callable(scope, src.text, name)
        {
            return false;
        }
    }
    true
}

fn candidate(q: &Request, f: Node, src: &OutlineSource, rows: &Lines) -> Option<Vec<usize>> {
    let (a, b) = range(f);
    if b <= a
        || b - a >= 48
        || f.descendant_count() > 1024
        || f.byte_range().len() > 4096
        || f.has_error()
        || !rows.contains_key(&a)
        || !rows.contains_key(&b)
        || function_name(f).is_none()
        || !completion::isolated(f, src.text)
        || std::iter::successors(f.parent(), |p| p.parent()).any(|p| is_function(p.kind()))
    {
        return None;
    }
    // A visible exit can itself be the last line of an indented body.
    // coupled() also requires a visible assignment, test, or exit.
    let first = header_end(f, src.text.as_bytes()) + 1;
    if first >= b {
        return None;
    }
    let missing: Vec<_> = (first..b).filter(|n| !rows.contains_key(n)).collect();
    if missing.is_empty()
        || missing.len() > 12
        || missing.iter().any(|n| src.lines[*n - 1].len() > 180)
        || missing
            .iter()
            .map(|n| src.lines[*n - 1].len() + 1)
            .sum::<usize>()
            > 768
        || !match q {
            Request::Coupled => coupled(f, src, rows),
            Request::Pair(names) => named_gap(f, src, &missing, names),
        }
    {
        return None;
    }
    Some(missing)
}

pub(super) fn expand(
    q: &Request,
    section: &[&SearchResult],
    src: &OutlineSource,
    base: &[OutlineRow],
    render: impl Fn(Vec<(usize, OutlineLineType)>) -> Vec<OutlineRow>,
) -> Option<Vec<OutlineRow>> {
    let path = Path::new(&section.first()?.file);
    let tree = src.tree.as_ref()?;
    if base.len() > 1024
        || src.text.len() > 512 * 1024
        || tree.root_node().has_error()
        || crate::language::is_test_file(path)
        || !definitions::safe_target(path)
        || section.iter().any(|r| r.context_role.is_some())
    {
        return None;
    }
    let mut rows: Lines = base
        .iter()
        .filter_map(|r| Some((r.number?, r.kind)))
        .collect();
    let mut options = Vec::new();
    for &i in rows.keys() {
        let Some(f) = invocation::enclosing(src, i) else {
            continue;
        };
        if range(f).0 != i {
            continue;
        }
        if let Some(missing) = candidate(q, f, src, &rows) {
            options.push((missing.len(), i, f, missing));
            if options.len() == 8 {
                break;
            }
        }
    }
    options.sort_by_key(|&(size, i, _, _)| (size, i));
    for (_, _, f, missing) in options {
        if !invocation::covered(f, section, src)
            || !definitions::test_free(tree, src.text, src.language.as_deref()?, range(f))
        {
            continue;
        }
        let old = rows.clone();
        for n in missing {
            rows.insert(n, OutlineLineType::NestedContext);
        }
        let next = render(rows.iter().map(|(&n, &k)| (n, k)).collect());
        // Text rendering can fill tiny brace-delimited holes. An implicit
        // fill must stay within the owner and the same allowance.
        let mut bytes = 0;
        let mut count = 0;
        if continuity::preserves(base, &next, src)
            && next.iter().all(|r| {
                let Some(n) = r.number else { return true };
                if old.contains_key(&n) {
                    return true;
                }
                count += 1;
                bytes += r.text.len() + 1;
                rows.contains_key(&n) && !r.oversized_context() && count <= 12 && bytes <= 768
            })
        {
            return Some(next);
        }
        rows = old;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn added(file: &str, code: &str, shown: &[usize], snapshot: &str) -> Vec<usize> {
        extra(&Request::Coupled, file, code, shown, snapshot)
    }

    fn extra(q: &Request, file: &str, code: &str, shown: &[usize], snapshot: &str) -> Vec<usize> {
        let src = OutlineSource::new(file, code);
        let hit = SearchResult {
            file: file.to_owned(),
            lines: (1, src.lines.len()),
            code: snapshot.to_owned(),
            ..Default::default()
        };
        let render = |lines: Vec<(usize, OutlineLineType)>| {
            lines
                .into_iter()
                .map(|(n, kind)| OutlineRow {
                    number: Some(n),
                    kind,
                    text: src.lines[n - 1].to_string(),
                })
                .collect::<Vec<_>>()
        };
        let base = render(
            shown
                .iter()
                .map(|&n| (n, OutlineLineType::MatchedLine))
                .collect(),
        );
        expand(q, &[&hit], &src, &base, render)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|row| row.number)
            .filter(|n| !shown.contains(n))
            .collect()
    }

    #[test]
    fn hidden_dispatch_returns_a_value_based_on_a_visible_local() {
        let code = "package p\nfunc classify(x int) int {\n v := x * 2\n switch {\n case v < 0:\n  return -1\n default:\n  return 1\n }\n}";
        assert_eq!(
            added("classify.go", code, &[2, 3, 10], code),
            [4, 5, 6, 7, 8, 9]
        );
    }

    #[test]
    fn an_alternate_exit_shares_operands_with_a_visible_test() {
        let code = "fn clip(x:i32) -> i32 {\n if x < 0 {\n  return 0;\n }\n if x > 10 {\n  return 10;\n }\n x\n}";
        assert_eq!(added("clip.rs", code, &[1, 2, 3, 4, 9], code), [5, 6, 7, 8]);
        let scoped = code.replace("x > 10", "config::x > 10");
        assert!(added("clip.rs", &scoped, &[1, 2, 3, 4, 9], &scoped).is_empty());
        let other = code.replace("x > 10", "z > 10");
        assert!(added("clip.rs", &other, &[1, 2, 3, 4, 9], &other).is_empty());
    }

    #[test]
    fn fields_on_the_same_receiver_are_not_the_same_decision() {
        let code="def check(obj):\n    if obj.count < 1:\n        return 0\n    if obj.unrelated:\n        return 2\n    return 3";
        assert!(added("check.py", code, &[1, 2, 3, 6], code).is_empty());
        let same = code.replace("obj.unrelated", "obj.count > 9");
        assert_eq!(added("check.py", &same, &[1, 2, 3, 6], &same), [4, 5]);
    }

    #[test]
    fn lazy_field_needs_the_exact_returned_member_and_current_snapshot() {
        let code = "def resolve(obj):\n    if obj.item is None:\n        obj.item = make()\n    return obj.item";
        assert_eq!(added("resolve.py", code, &[1, 4], code), [2, 3]);
        let other = code.replace("item = make", "counter = make");
        assert!(added("resolve.py", &other, &[1, 4], &other).is_empty());
        assert!(added("resolve.py", code, &[1, 4], &other).is_empty());
        assert!(added("resolve.py", code, &[4], code).is_empty());
    }

    #[test]
    fn loop_carried_flag_is_read_inside_the_same_loop() {
        let code = "function count(xs) {\n let skip = false;\n for (const x of xs) {\n  if (skip) {\n   skip = false;\n   continue;\n  }\n  skip = x;\n }\n return skip;\n}";
        assert_eq!(
            added("count.js", code, &[1, 2, 3, 4, 6, 7, 9, 11], code),
            [5, 8, 10]
        );
    }

    #[test]
    fn reject_nested_bodies_unsafe_boundaries_and_unbounded_additions() {
        let code = "function read(o) {\n if (!o.v) {\n  o.v = create();\n }\n return o.v;\n}";
        assert_eq!(added("read.js", code, &[1, 5, 6], code), [2, 3, 4]);
        for bad in [
            code.replace("create()", "() => create()"),
            code.replace("create()", &format!("'{}'", "a".repeat(190))),
            code.replace("create()", &format!("create({})", "\n".repeat(20))),
            code.to_owned() + " unrelated();",
        ] {
            let end = bad.lines().count();
            assert!(added("read.js", &bad, &[1, end - 1, end], &bad).is_empty());
        }
    }

    #[test]
    fn two_identifiers_restore_only_explicit_short_operations() {
        let request = Request::Pair(["close".into(), "settle".into()]);
        for (file, code, shown, wanted) in [
            (
                "pay.rs",
                "fn settle(n: u8) -> u8 {\n match n {\n  0 => 1,\n  _ => n,\n }\n}",
                &[1, 2, 5, 6][..],
                &[3, 4][..],
            ),
            (
                "pay.py",
                "def settle(n):\n    tax = calculate(n)\n    return n + tax",
                &[1, 3],
                &[2],
            ),
            (
                "pay.js",
                "function settle(n) {\n  let tax = calculate(n)\n  return n + tax\n}",
                &[1, 3, 4],
                &[2],
            ),
            (
                "pay.go",
                "package pay\nfunc settle(n int) int {\n tax := calculate(n)\n return n + tax\n}",
                &[2, 4, 5],
                &[3],
            ),
        ] {
            assert_eq!(extra(&request, file, code, shown, code), wanted, "{file}");
            let other = code.replace("settle", "settled");
            assert!(extra(&request, file, &other, shown, &other).is_empty());
            assert!(extra(&request, file, code, shown, &other).is_empty());
        }
    }

    #[test]
    fn pair_skips_changed_bindings_and_non_executable_gaps() {
        let q = Request::Pair(["close".into(), "settle".into()]);
        for write in [
            "from external import settle",
            "if debug: settle = replacement",
            "del settle",
        ] {
            let code = format!("def settle(n):\n    run(n)\n    return n\n{write}");
            assert!(
                extra(&q, "pay.py", &code, &[1, 3], &code).is_empty(),
                "{write}"
            );
        }
        for (code, shown) in [
            (
                "def settle(n):\n    run(n)\n    return n\ndef settle(n): return n * 2",
                &[1, 3][..],
            ),
            (
                "def settle(\n    n=build()\n):\n    # nothing hidden here\n    return n",
                &[1, 3, 5],
            ),
            (
                "def settle(n):\n    def nested():\n        return 1\n    return n",
                &[1, 4],
            ),
            ("def settle(n):\n    run(n)\n    return n", &[1]),
        ] {
            assert!(extra(&q, "pay.py", code, shown, code).is_empty(), "{code}");
        }
    }
}
