//! Recover a decision or final state change compacted out of an explicitly
//! named operation. Require both declarations in the visible source. Sharing
//! a lexical scope does not establish a runtime call.
use super::*;
use support::{range, text};

#[path = "pair_dependencies.rs"]
mod dependencies;
#[path = "pair_graph.rs"]
mod graph;
#[path = "shared_lookup.rs"]
mod shared_lookup;

const LIMIT: usize = 24;

// A JS assignment expression is its own scope in declaration_scope. Accept
// only direct, same-object assignments to the two names at module level.
fn object<'s>(f: Node, src: &'s str) -> Option<&'s str> {
    let assign = f.parent()?;
    let statement = assign.parent()?;
    let lhs = assign.child_by_field_name("left")?;
    let receiver = lhs.child_by_field_name("object")?;
    (assign.kind() == "assignment_expression"
        && assign.child_by_field_name("right") == Some(f)
        && statement.kind() == "expression_statement"
        && statement.parent()?.kind() == "program"
        && lhs.kind() == "member_expression"
        && receiver.kind() == "identifier"
        && text(lhs.child_by_field_name("property")?, src)
            == text(f.child_by_field_name("name")?, src))
    .then(|| text(receiver, src))
}

// Use the outer binding, even when a function expression has a private
// name of its own. Exclude destructuring and multi-binding declarations.
fn variable_scope(f: Node) -> Option<Node> {
    let binding = f.parent()?;
    let declaration = binding.parent()?;
    (binding.kind() == "variable_declarator"
        && binding.child_by_field_name("value") == Some(f)
        && binding.child_by_field_name("name")?.kind() == "identifier"
        && matches!(
            declaration.kind(),
            "lexical_declaration" | "variable_declaration"
        )
        && declaration.named_child_count() == 1)
        .then_some(())?;
    let parent = declaration.parent()?;
    if parent.kind() == "export_statement" {
        parent.parent()
    } else {
        Some(parent)
    }
}

// A decoration macro can be parsed as an extra identifier in a C
// function header. Both the declarator and the body must be intact.
fn decorated(f: Node, src: &str) -> Option<bool> {
    let decl = f.child_by_field_name("declarator")?;
    let body = f.child_by_field_name("body")?;
    let ty = f.child_by_field_name("type")?;
    if f.kind() != "function_definition"
        || f.parent()?.kind() != "translation_unit"
        || body.kind() != "compound_statement"
        || decl.kind() != "function_declarator"
        || body.has_error()
        || decl.has_error()
        || ty.has_error()
    {
        return None;
    }
    if !f.has_error() {
        return Some(true);
    }
    let mut cursor = f.walk();
    let mut errors = f.children(&mut cursor).filter(|n| n.has_error());
    let error = errors.next()?;
    let word = text(error, src);
    Some(
        errors.next().is_none()
            && error.is_error()
            && error.child_count() == 1
            && matches!(error.child(0)?.kind(), "identifier" | "type_identifier")
            && error.child(0)?.byte_range() == error.byte_range()
            && !word.starts_with(|c: char| c.is_ascii_digit())
            && ty.end_byte() <= error.start_byte()
            && error.end_byte() <= decl.start_byte()
            && word.chars().any(|c| c.is_ascii_uppercase())
            && word
                .chars()
                .all(|c| c.is_ascii_uppercase() || c == '_' || c.is_ascii_digit()),
    )
}

// Some C APIs decorate the declared name itself as MACRO(name)(args).
// Require exactly one bare argument and a separate real parameter list.
fn wrapped_name<'a>(n: Node<'a>, code: &str) -> Option<Node<'a>> {
    if n.kind() != "function_definition"
        || n.has_error()
        || n.parent()?.kind() != "translation_unit"
    {
        return None;
    }
    let outer = n.child_by_field_name("declarator")?;
    let inner = outer.child_by_field_name("declarator")?;
    if outer.kind() != "function_declarator" || inner.kind() != "function_declarator" {
        return None;
    }
    let word = text(inner.child_by_field_name("declarator")?, code);
    if !word.chars().any(|c| c.is_ascii_uppercase())
        || !word
            .chars()
            .all(|c| c.is_ascii_uppercase() || c == '_' || c.is_ascii_digit())
    {
        return None;
    }
    let args = inner.child_by_field_name("parameters")?;
    let arg = args.named_child(0)?;
    let name = arg.child_by_field_name("type")?;
    (args.named_child_count() == 1
        && arg.named_child_count() == 1
        && name.kind() == "type_identifier")
        .then_some(name)
}

fn operations<'a>(
    names: &[String; 2],
    src: &'a OutlineSource,
    anchors: &HashSet<usize>,
) -> Option<[Node<'a>; 2]> {
    let root = src.tree.as_ref()?.root_node();
    if src.text.len() > 2 * declarations::MAX_FILE {
        return None;
    }
    let mut found = [None; 2];
    let mut stack = vec![root];
    let mut cursor = root.walk();
    while let Some(n) = stack.pop() {
        if !continuity::callable(n.kind()) {
            stack.extend(n.named_children(&mut cursor));
            continue;
        }
        let Some(id) = wrapped_name(n, src.text)
            .or_else(|| function_name(n))
            .or_else(|| n.child_by_field_name("name"))
        else {
            continue;
        };
        let Some(i) = names.iter().position(|s| s == text(id, src.text)) else {
            continue;
        };
        if anchors.contains(&range(id).0) && found[i].replace(n).is_some() {
            return None;
        }
    }
    let [Some(a), Some(b)] = found else {
        return None;
    };
    if root.has_error()
        && !(wrapped_name(a, src.text).is_some() && wrapped_name(b, src.text).is_some())
        && (!(a.has_error() || b.has_error())
            || !decorated(a, src.text)?
            || !decorated(b, src.text)?)
    {
        return None;
    }
    if !continuity::same_scope(a, b, src)
        && !variable_scope(a).is_some_and(|scope| variable_scope(b) == Some(scope))
        && object(a, src.text)? != object(b, src.text)?
    {
        return None;
    }
    Some([a, b])
}

// Start on a statement boundary. A large body stays compact even when
// a return or mutation was omitted. Do not cross a nested callable.
fn suffix(
    f: Node,
    src: &OutlineSource<'_>,
    shown: &HashSet<usize>,
    limit: usize,
) -> Option<Vec<usize>> {
    let body = f.child_by_field_name("body")?;
    let (a, b) = range(body);
    let braced = text(body, src.text).starts_with('{');
    if !(2..=256).contains(&(b - a))
        || !(a + usize::from(braced)..=b).any(|i| shown.contains(&i))
        || (braced && !shown.contains(&a))
    {
        return None;
    }
    let mut ignore = HashSet::new();
    let mut starts = HashSet::new();
    let mut signals = HashSet::new();
    let mut stack = vec![body];
    let mut cursor = body.walk();
    while let Some(n) = stack.pop() {
        let (lo, hi) = range(n);
        if continuity::callable(n.kind())
            || matches!(n.kind(), "class_definition" | "class_declaration")
        {
            // A fully displayed callback is opaque. Do not promote any
            // statement from its scope into the enclosing operation.
            if matches!(n.kind(), "function_expression" | "arrow_function")
                && (lo..=hi).all(|i| shown.contains(&i))
            {
                continue;
            }
            return None;
        }
        if is_comment_node(&n)
            || n.kind() == "expression_statement"
                && n.named_child(0).is_some_and(|s| s.kind() == "string")
        {
            if isolated(n, src.text) {
                ignore.extend(lo..=hi);
            }
            continue;
        }
        if n != body
            && n.parent().is_some_and(|p| {
                p == body
                    || matches!(
                        p.kind(),
                        "block" | "statement_list" | "statement_block" | "compound_statement"
                    ) && shown.contains(&range(p).0)
            })
            && src
                .lines
                .get(lo - 1)?
                .get(..n.start_position().column)?
                .trim()
                .is_empty()
        {
            starts.insert(lo);
        }
        if is_guard(n.kind())
            || continuity::dispatch(n.kind())
            || is_exit(n)
            || single_binding(n).is_some()
        {
            signals.insert(lo);
        }
        stack.extend(n.named_children(&mut cursor));
    }
    let mut rows = Vec::new();
    for i in (a..=b).rev() {
        if !shown.contains(&i) && !ignore.contains(&i) && !src.lines.get(i - 1)?.trim().is_empty() {
            rows.push(i);
            if rows.len() == limit {
                break;
            }
        }
    }
    // A late return does not justify a long unrelated prefix of calls.
    rows.truncate(
        rows.iter()
            .rposition(|i| starts.contains(i) && signals.contains(i))?
            + 1,
    );
    rows.reverse();
    // A suffix cut inside identical statements can misrepresent the
    // number of side effects. Show the boundaries of the run with the
    // usual gap between them. Leave complete and mixed suffixes alone.
    if rows.len() == limit {
        let first = rows[0];
        let same = |i: usize| {
            starts.contains(&i)
                && signals.contains(&i)
                && !shown.contains(&i)
                && src.lines[i - 1] == src.lines[first - 1]
        };
        if rows
            .iter()
            .enumerate()
            .all(|(j, &i)| i == first + j && same(i))
        {
            let mut start = first;
            while start > a && same(start - 1) {
                start -= 1;
            }
            if start < first {
                return (limit >= 2).then(|| vec![start, rows[limit - 1]]);
            }
        }
    }
    Some(rows)
}

pub(in crate::search::search_output) fn complete_pair(
    names: &[String; 2],
    file_path: &str,
    src: &OutlineSource,
    budget: &OutlineBudget,
    rows: &[OutlineRow],
) -> Option<(Fill, bool)> {
    // Require verbatim anchors. Annotated closings and shortened
    // signatures still count for deduplication.
    let mut anchors = budget.read_rows.get(file_path).cloned().unwrap_or_default();
    anchors.extend(budget.indented.get(file_path).into_iter().flatten());
    let mut emitted = budget
        .declarations
        .emitted
        .get(file_path)
        .cloned()
        .unwrap_or_default();
    for row in rows {
        if let Some(i) = row.number {
            emitted.insert(i);
            if i > 0
                && src
                    .lines
                    .get(i - 1)
                    .is_some_and(|line| line.trim_start() == row.text.trim_start())
            {
                anchors.insert(i);
            }
        }
    }

    // Helpers may belong to a different implementation block. Keep
    // them out of sections labeled with the caller's owner.
    let (fill, inline) = if let Some(fill) = pair_fill(names, file_path, src, &anchors, &emitted) {
        (fill, true)
    } else {
        (
            graph::rank(names, file_path, src, &anchors, &emitted)?,
            false,
        )
    };
    if let Some(masked) = budget.hidden.get(Path::new(file_path)) {
        if fill
            .rows
            .iter()
            .filter_map(|r| r.number)
            .any(|i| masked.binary_search(&i).is_ok())
        {
            return None;
        }
    }
    Some((fill, inline))
}

// When the two suffixes compete for the same allowance, preserve
// complete, small outcomes in both. A conditional exit is meaningful
// only with its guard. Never cut off the second operation mid-statement.
fn outcomes(
    f: Node,
    src: &OutlineSource,
    shown: &HashSet<usize>,
    emitted: &HashSet<usize>,
) -> Option<Vec<usize>> {
    let body = f.child_by_field_name("body")?;
    let mut rows = Vec::new();
    let mut has_exit = false;
    for n in body.named_children(&mut body.walk()) {
        let stmt = if is_exit(n) || single_binding(n).is_some() {
            n
        } else if let Some(exit) = guard_exit(n) {
            let (start, _) = range(n);
            if n.child_by_field_name("consequence") != Some(exit)
                || start == range(exit).0
                || !(start..range(exit).0).all(|i| shown.contains(&i))
            {
                continue;
            }
            exit
        } else {
            continue;
        };
        let (a, b) = range(stmt);
        if isolated(stmt, src.text) && (a..=b).all(|i| !emitted.contains(&i)) {
            has_exit |= is_exit(stmt);
            rows.extend(a..=b);
        }
    }
    (has_exit && rows.len() <= LIMIT / 2).then_some(rows)
}

// A Ruby accessor may simply chain a call on another parameterless
// accessor. With no parameters or preceding statements the receiver
// cannot be a local binding introduced by that method.
fn accessor(f: Node, src: &OutlineSource, shown: &HashSet<usize>) -> Option<(usize, usize)> {
    if f.kind() != "method" || f.child_by_field_name("parameters").is_some() {
        return None;
    }
    let body = f.child_by_field_name("body")?;
    let first = body.named_child(0)?;
    let receiver = first.child_by_field_name("receiver")?;
    if body.kind() != "body_statement"
        || body.named_child_count() != 1
        || first.kind() != "call"
        || receiver.kind() != "identifier"
        || !shown.contains(&range(receiver).0)
        || !definitions::test_free(
            src.tree.as_ref()?,
            src.text,
            src.language.as_deref()?,
            range(f),
        )
    {
        return None;
    }
    let name = text(receiver, src.text);
    let scope = f.parent()?;
    if !matches!(scope.parent()?.kind(), "class" | "module")
        || scope.named_children(&mut scope.walk()).any(|n| {
            n.kind() != "method"
                && !is_comment_node(&n)
                && text(n, src.text)
                    .split(|c: char| !c.is_alphanumeric() && c != '_')
                    .any(|word| word == name)
        })
    {
        return None;
    }
    let mut cursor = scope.walk();
    let mut candidates = scope.named_children(&mut cursor).filter(|&n| {
        n.kind() == "method" && function_name(n).is_some_and(|id| text(id, src.text) == name)
    });
    let target = candidates.next()?;
    let (a, b) = range(target);
    (candidates.next().is_none()
        && target.child_by_field_name("parameters").is_none()
        && b - a < LIMIT / 4
        && (a..=b).all(|i| !shown.contains(&i))
        && isolated(target, src.text)
        && definitions::test_free(
            src.tree.as_ref()?,
            src.text,
            src.language.as_deref()?,
            (a, b),
        ))
    .then_some((a, b))
}

fn pair_fill(
    names: &[String; 2],
    file: &str,
    src: &OutlineSource<'_>,
    anchors: &HashSet<usize>,
    emitted: &HashSet<usize>,
) -> Option<Fill> {
    let mut choices: Vec<(usize, usize)> = Vec::new();
    let mut left = LIMIT;
    let ops = operations(names, src, anchors)?;
    let mut selections = ops.map(|f| suffix(f, src, anchors, LIMIT));
    if selections.iter().flatten().map(Vec::len).sum::<usize>() > LIMIT {
        let compact = ops.map(|f| outcomes(f, src, anchors, emitted));
        if compact.iter().all(Option::is_some) {
            selections = compact;
        } else {
            // Preserve the operation with more unseen exits. Fit the
            // other one again, starting at a complete statement.
            let exits = [0, 1].map(|i| {
                let mut count = 0;
                let mut stack = vec![ops[i]];
                while let Some(n) = stack.pop() {
                    if n != ops[i] && continuity::callable(n.kind()) {
                        continue;
                    }
                    let line = range(n).0;
                    if is_exit(n)
                        && !emitted.contains(&line)
                        && selections[i]
                            .as_ref()
                            .is_some_and(|rows| rows.binary_search(&line).is_ok())
                    {
                        count += 1;
                        continue;
                    }
                    stack.extend(n.named_children(&mut n.walk()));
                }
                count
            });
            if exits[0] != exits[1] {
                let priority = usize::from(exits[1] > exits[0]);
                let spare = LIMIT - selections[priority].as_ref()?.len();
                // Do not let an oversized earlier selection displace the
                // higher-priority exits if no coherent shorter suffix fits.
                selections[1 - priority] = if spare > 0 {
                    suffix(ops[1 - priority], src, anchors, spare)
                } else {
                    None
                };
            }
        }
    }
    for (f, rows) in ops.into_iter().zip(selections) {
        let Some(rows) = rows else {
            continue;
        };
        if rows.len() > left
            || !definitions::test_free(
                src.tree.as_ref()?,
                src.text,
                src.language.as_deref()?,
                range(f),
            )
        {
            continue;
        }
        left -= rows.len();
        for i in rows {
            match choices.last_mut() {
                Some((_, b)) if *b + 1 == i => *b = i,
                _ => choices.push((i, i)),
            }
        }
    }
    if choices.is_empty() {
        let known = shared_lookup::getter(ops, src, anchors).or_else(|| {
            let mut targets = ops.into_iter().filter_map(|f| accessor(f, src, anchors));
            let first = targets.next()?;
            targets.all(|t| t == first).then_some(first)
        });
        if let Some((a, b)) = known {
            if (a..=b).any(|i| emitted.contains(&i)) {
                return None;
            }
            choices.push((a, b));
        } else {
            if !ops.iter().all(|&f| {
                src.tree
                    .as_ref()
                    .zip(src.language.as_deref())
                    .is_some_and(|(tree, lang)| {
                        definitions::test_free(tree, src.text, lang, range(f))
                    })
            }) {
                return None;
            }
            if let Some(span) = ops
                .into_iter()
                .filter_map(|f| dependencies::returned(f, src, anchors))
                .find(|&(a, b)| (a..=b).all(|i| !emitted.contains(&i)))
            {
                choices.push(span);
            } else {
                choices = dependencies::support_spans(ops, src, anchors)?;
                if choices
                    .iter()
                    .any(|&(a, b)| (a..=b).any(|i| emitted.contains(&i)))
                {
                    return None;
                }
            }
        }
    }
    materialize(src, file, emitted.clone(), choices)
}

// Merge only into a source-ordered section. A declaration on an earlier
// section must not inherit this section's owner or call label.
pub(in crate::search::search_output) fn inline_pair(
    base: &[OutlineRow],
    fill: &Fill,
) -> Option<Vec<OutlineRow>> {
    let mut add = fill.rows.iter().filter(|r| r.number.is_some()).peekable();
    if add.peek()?.number? <= base.first()?.number? || base.last()?.number.is_none() {
        return None;
    }
    let mut next = Vec::new();
    let mut last = 0;
    for row in base {
        let Some(i) = row.number else {
            if row.text.trim() != "..." {
                return None;
            }
            continue;
        };
        if i <= last {
            return None;
        }
        while let Some(extra) = add.next_if(|r| r.number.is_some_and(|n| n < i)) {
            let n = extra.number?;
            if n <= last {
                return None;
            }
            if last + 1 < n {
                next.push(gap())
            }
            next.push(extra.clone());
            last = n;
        }
        if last != 0 && last + 1 < i {
            next.push(gap())
        }
        next.push(row.clone());
        last = i;
    }
    add.next().is_none().then_some(next)
}

fn gap() -> OutlineRow {
    OutlineRow {
        number: None,
        text: "...".into(),
        kind: OutlineLineType::NestedContext,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill(path: &str, code: &str, visible: &[usize]) -> Option<Fill> {
        let seen = visible.iter().copied().collect();
        pair_fill(
            &["launch".into(), "finish".into()],
            path,
            &OutlineSource::new(path, code),
            &seen,
            &seen,
        )
    }

    #[test]
    fn switch_preserves_the_condition_and_final_write_without_repeating_actions() {
        let code = "package app
func launch(mode int) int {
    value := 0
    switch mode { // only once
    case 2:
        value = finish()
    default:
        value = 7
    }
    // internal note
    return value
}
func finish() int { return 1 }";
        let extra = fill("task.go", code, &[2, 3, 6, 8, 13]).unwrap();
        let numbers: Vec<_> = extra.rows.iter().filter_map(|r| r.number).collect();
        assert_eq!(numbers, [4, 5, 7, 11, 12]);
        assert_eq!(extra.ranges, [(4, 5), (7, 7), (11, 12)]);
    }

    #[test]
    fn keep_braces_skip_documentation_and_refuse_nested_callbacks() {
        let code = "fn launch(n:i32) {
    log(n);
    // internal note
    if n>0 {
        finish();
    }
}
fn finish() {}";
        let extra = fill("task.rs", code, &[1, 2, 8]).unwrap();
        assert_eq!(extra.ranges, [(4, 7)]);
        assert_eq!(extra.rows.last().unwrap().text, "}");
        assert!(fill(
            "task.rs",
            &code.replace("finish();", "let other = || finish();"),
            &[1, 2, 8]
        )
        .is_none());
        assert!(fill(
            "task.rs",
            &code.replace("if n>0 {", "if n>0 ) {"),
            &[1, 2, 8]
        )
        .is_none());
        assert!(fill("task.rs", code, &[1, 2]).is_none());
        assert!(fill("task.rs", code, &[1, 2, 4, 5, 6, 7, 8]).is_none());
    }

    #[test]
    fn same_named_methods_of_distinct_receivers_do_not_qualify() {
        let py = "class A:
    def launch(self):
        self.start()
        self.active = False
        return True
class B:
    def finish(self): pass";
        assert!(fill("task.py", py, &[2, 3, 7]).is_none());
        let js = "out.launch = function launch() {
    start();
    if (ready) {
        this.finish();
    }
};
other.finish = function finish() {};";
        assert!(fill("task.js", js, &[1, 2, 7]).is_none());
        assert!(fill("task.js", &js.replace("other.", "out."), &[1, 2, 7]).is_some());
    }

    #[test]
    fn merge_keeps_order_and_does_not_remove_a_fold_marker() {
        let row = |i| OutlineRow {
            number: Some(i),
            text: format!("line {i}"),
            kind: OutlineLineType::MatchedLine,
        };
        let extra = Fill {
            path: "a.go".into(),
            tokens: 3,
            rows: vec![row(2)],
            ranges: vec![(2, 2)],
        };
        let merged = inline_pair(&[row(1), gap(), row(3), gap(), row(6)], &extra).unwrap();
        assert_eq!(
            merged.iter().map(|r| r.number).collect::<Vec<_>>(),
            [Some(1), Some(2), Some(3), None, Some(6)]
        );
        assert!(inline_pair(&[row(1), row(2), row(3)], &extra).is_none());
        let folded = OutlineRow {
            text: "... 1 line omitted ...".into(),
            ..gap()
        };
        assert!(inline_pair(&[row(1), folded, row(3)], &extra).is_none());
        assert!(inline_pair(&[row(3), row(4)], &extra).is_none());
    }

    #[test]
    fn an_incomplete_run_of_identical_statements_keeps_both_ends() {
        let check = |statements: &str| {
            let source = format!(
                "def launch(x):\n    total = finish(x)\n{statements}    return total\ndef finish(x): return x\n"
            );
            let end = 3 + statements.lines().count();
            fill("task.py", &source, &[1, 2, end, end + 1]).unwrap()
        };
        let repeated = "    total += 1\n";
        let extra = check(&repeated.repeat(60));
        assert_eq!(extra.ranges, [(3, 3), (62, 62)]);
        assert_eq!(extra.rows[1].text, "...");
        assert_eq!(check(&repeated.repeat(LIMIT)).ranges, [(3, 2 + LIMIT)]);
        let mixed = format!("{}    total *= 2\n", repeated.repeat(60));
        let extra = check(&mixed);
        assert_eq!(extra.rows.len(), LIMIT);
        assert_eq!(extra.rows.last().unwrap().text.trim(), "total *= 2");
    }

    #[test]
    fn a_tight_suffix_budget_never_miscounts_a_partial_run() {
        let code =
            "def launch(x):\n    start()\n    x += 1\n    x += 1\n    x += 1\n    return x\n";
        let src = OutlineSource::new("task.py", code);
        let f = src
            .tree
            .as_ref()
            .unwrap()
            .root_node()
            .named_child(0)
            .unwrap();
        let shown = HashSet::from([1, 2, 6]);
        assert_eq!(suffix(f, &src, &shown, 1), None);
        assert_eq!(suffix(f, &src, &shown, 2), Some(vec![3, 5]));
        assert_eq!(suffix(f, &src, &shown, 3), Some(vec![3, 4, 5]));
    }

    #[test]
    fn long_bodies_stay_compact() {
        let py = format!(
            "def launch():
    start()
{}    if done:
        return finish()
def finish(): pass",
            "    log()\n".repeat(85)
        );
        let extra = fill("task.py", &py, &[1, 2, 90]).unwrap();
        assert_eq!(extra.rows.len(), 2);
        assert!(extra.rows.iter().any(|r| r.text.trim() == "if done:"));
    }
    #[test]
    fn allow_one_c_decoration_but_no_broken_expressions() {
        let code = "int API launch(int v) {
    start();
    return finish(v);
}
int finish(int v) { return v; }";
        assert!(fill("task.c", code, &[1, 2, 5]).is_some());
        for bad in [
            code.replace("API", "123ABC"),
            code.replace("API", "broken"),
            code.replace("finish(v);", "finish(;"),
        ] {
            assert!(fill("task.c", &bad, &[1, 2, 5]).is_none(), "{bad}");
        }
    }

    #[test]
    fn competing_suffixes_keep_both_guarded_exits_and_results() {
        let code = ["launch", "finish"]
            .map(|name| {
                format!(
                    "int {name}(int v) {{
    if (v < 0)
        return -1;
    if (v == 0) return 0;
{}    return v;
}}
",
                    "    process(v);\n".repeat(14)
                )
            })
            .concat();
        let extra = fill("task.c", &code, &[1, 2, 21, 22]).unwrap();
        assert_eq!(extra.ranges, [(3, 3), (19, 19), (23, 23), (39, 39)]);
        assert!(fill("task.c", &code, &[1, 2, 21, 22, 23, 39])
            .unwrap()
            .rows
            .iter()
            .all(|row| row.number.unwrap() <= 20));
    }

    #[test]
    fn only_skip_a_callback_when_its_whole_scope_is_visible() {
        let code = "export const launch = function start(v) {
    run(function () {
        return false;
    });
    return finish(v);
};
export const finish = function finish(v) { return v; };";
        assert!(fill("task.js", code, &[1, 2, 3, 4, 7]).is_some());
        assert!(fill("task.js", code, &[1, 2, 4, 7]).is_none());
    }

    #[test]
    fn avoid_shadowed_ruby_accessors() {
        let code = "class Task
  def launch
    queue.values
  end
  def finish
    launch.last
  end
  def queue
    @queue
  end
end";
        let shown = [2, 3, 4, 5, 6, 7];
        assert_eq!(fill("task.rb", code, &shown).unwrap().ranges, [(8, 10)]);
        for shadow in [
            "alias queue replacement",
            "undef queue",
            "attr_reader :queue",
            "define_method(:queue) { nil }",
            "def queue; nil; end",
        ] {
            let modified = format!("{}  {shadow}\nend", code.strip_suffix("end").unwrap());
            assert!(fill("task.rb", &modified, &shown).is_none(), "{shadow}");
        }
    }
    #[test]
    fn guarded_helper_must_change_the_visible_receiver_field() {
        let code = "package job
type Job struct { ready bool }
func (j *Job) launch() {
    if !j.ready {
        j.prepare()
    }
}
func (j *Job) finish() {
    j.stop()
}
func (s *Job) prepare() {
    s.ready = true
}";
        let shown: Vec<_> = (3..=10).collect();
        assert_eq!(fill("task.go", code, &shown).unwrap().ranges, [(11, 13)]);
        for bad in [
            code.replace("s.ready", "s.other"),
            code.replace("s *Job", "s *Other"),
            code.replace("j.prepare()", "other.prepare()"),
            format!("{code}\nfunc (s *Job) prepare() {{}}"),
        ] {
            assert!(fill("task.go", &bad, &shown).is_none(), "{bad}");
        }
    }

    #[test]
    fn short_shared_decision_requires_two_visible_calls() {
        let code = "def launch(x):
    return valid(x)
def finish(x):
    return valid(x)
def valid(x):
    if x:
        return True
    return False";
        assert_eq!(
            fill("task.py", code, &[1, 2, 3, 4]).unwrap().ranges,
            [(5, 8)]
        );
        for bad in [
            code.replace("finish(x)", "finish(x,valid)"),
            code.replace(
                "def finish(x):\n    return valid(x)",
                "def finish(x):\n    return other(x)",
            ),
            format!("{code}\nvalid = replacement"),
        ] {
            assert!(fill("task.py", &bad, &[1, 2, 3, 4]).is_none(), "{bad}");
        }
    }

    #[test]
    fn only_the_returned_callback_is_completed() {
        let code = "function launch(x) {
    const other = () => work();
    return wrap(v => {
        if (v) return finish(v);
        return false;
    });
}
function finish(v) { return v; }";
        let shown = [1, 3, 7, 8];
        assert_eq!(fill("task.js", code, &shown).unwrap().ranges, [(4, 6)]);
        assert!(fill("task.js", code, &[1, 3, 5, 7, 8]).is_none());
        assert!(fill("task.js", &code.replace("return wrap", "wrap"), &shown).is_none());
        let big = code.replace(
            "        if",
            &format!("{}        if", "        run();\n".repeat(30)),
        );
        assert!(fill("task.js", &big, &[1, 3, 37, 38]).is_none());
    }

    #[test]
    fn named_callback_refuses_shadowed_argument() {
        let code = "function launch(xs) {
    return xs.map(normalize);
}
function finish() {}
function normalize(x) {
    return x + 1;
}";
        assert_eq!(
            fill("task.js", code, &[1, 2, 3, 4]).unwrap().ranges,
            [(5, 7)]
        );
        for bad in [
            code.replace("launch(xs)", "launch(xs,normalize)"),
            code.replace("xs.map", "xs.log"),
            code.replace("xs.map(normalize)", "xs.map(obj.normalize)"),
        ] {
            assert!(fill("task.js", &bad, &[1, 2, 3, 4]).is_none(), "{bad}");
        }
    }

    #[test]
    fn c_name_wrappers_accept_only_a_single_undamaged_name() {
        let code = "int API(launch)(int v) {
    start(v);
    return v;
}
int API(finish)(int v) { return v; }";
        assert!(fill("task.c", code, &[1, 2, 5]).is_some());
        for bad in [
            code.replace("API(", "lower("),
            code.replace("API(launch)", "API(launch, other)"),
            code.replace("return v;", "return );"),
        ] {
            assert!(fill("task.c", &bad, &[1, 2, 5]).is_none(), "{bad}");
        }
    }

    #[test]
    fn competing_tails_keep_the_hidden_error_branch() {
        let first = format!(
            "int launch(int v) {{
    touch(v);
    if (!v) return 0;
{}    v = next(v);
    return v;
}}
",
            "    work(v);\n".repeat(12)
        );
        let second = format!(
            "int finish(int v) {{
    touch(v);
    if (v < 0) goto bad;
{}    return v;
bad:
    if (!ready()) {{
        return -1;
    }}
    return -2;
}}
",
            "    work(v);\n".repeat(9)
        );
        let code = first + &second;
        let extra = fill("task.c", &code, &[1, 2, 19, 20]).unwrap();
        assert!(extra.rows.iter().any(|r| r.text.contains("return -2;")));
        assert!(extra.rows.iter().any(|r| r.text.contains("next(v)")));
        assert!(extra.rows.iter().filter(|r| r.number.is_some()).count() <= LIMIT);
    }
}
