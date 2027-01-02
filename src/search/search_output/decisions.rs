//! Finish a decision already visible in an outline without expanding the
//! entire function. Only fill source positions inside the original hit.
use super::*;

type Selected = BTreeMap<usize, OutlineLineType>;

fn enclosing_handler(
    source: &OutlineSource,
    line: usize,
    selected: &Selected,
) -> Option<(usize, usize)> {
    let raw = source.lines.get(line - 1)?;
    let row = raw.trim_start().trim_start_matches('}').trim_start();
    if !["except", "catch", "finally"]
        .iter()
        .any(|keyword| row.starts_with(keyword))
    {
        return None;
    }
    // A leading brace belongs to the preceding try body in JS and TS.
    let col = raw.len() - row.len();
    let node = source
        .tree
        .as_ref()?
        .root_node()
        .named_descendant_for_point_range(
            Point::new(line - 1, col),
            Point::new(line - 1, col + 1),
        )?;
    let clause = std::iter::successors(Some(node), |n| n.parent())
        .take(6)
        .find(|n| {
            matches!(
                n.kind(),
                "except_clause" | "catch_clause" | "finally_clause"
            )
        })?;
    let parent = clause.parent()?;
    let start = parent.start_position().row + 1;
    let end = end_line(clause);
    (parent.kind() == "try_statement"
        && selected.contains_key(&start)
        // Include the handler when the visible path might otherwise
        // appear to terminate unconditionally.
        && selected.range(start..line).rev().take(8).any(|(&n, _)| {
            source.node_at(n).is_some_and(|node| {
                std::iter::successors(Some(node), |n| n.parent())
                    .take(5).any(|n| n.start_byte() >= parent.start_byte() && (is_exit(n) || end_line(n) == n.start_position().row+1 && early_exit_guard(n)))
            })
        })
        && clause.start_position().row + 1 == line
        && !clause.has_error()
        && source.lines[end - 1]
            .get(clause.end_position().column..)?
            .trim()
            .is_empty()
        && end < line + 4
        && clause.byte_range().len() <= 300)
        .then_some((line, end))
}

// Rust's block result is an expression, not necessarily a return statement.
fn implicit_result(source: &OutlineSource, line: usize) -> bool {
    if source
        .lines
        .get(line)
        .is_none_or(|s| !s.trim_start().starts_with('}'))
    {
        return false;
    }
    let Some(node) = source.node_at(line) else {
        return false;
    };
    std::iter::successors(Some(node), |n| n.parent())
        .take(8)
        .any(|n| {
            n.start_position().row + 1 == line
                && end_line(n) == line
                && !is_comment_node(&n)
                && !n.has_error()
                && n.byte_range().len() <= 140
                && !matches!(
                    n.kind(),
                    "expression_statement" | "let_declaration" | "empty_statement"
                )
                && n.next_named_sibling().is_none()
                && n.parent().is_some_and(|block| {
                    block.kind() == "block"
                        && block.parent().is_some_and(|owner| {
                            matches!(owner.kind(), "function_item" | "match_arm")
                        })
                })
        })
}

// A function may publish a property of its return value just before
// returning it. Preserve that write even though the return doesn't read
// the destination. Do not include unrelated logging or adjacent statements.
fn published_result(
    source: &OutlineSource,
    store: Node,
    exit: Node,
    lo: usize,
    hi: usize,
) -> Option<(usize, usize)> {
    let exit = statement(exit);
    if !matches!(exit.kind(), "return_statement" | "return_expression")
        || exit.named_child_count() != 1
    {
        return None;
    }
    let mut value = exit.named_child(0)?;
    if value.kind() == "expression_list" && value.named_child_count() == 1 {
        value = value.named_child(0)?;
    }
    let start = store.start_position().row + 1;
    let end = end_line(store);
    if value.kind() != "identifier"
        || start < lo
        || end > hi
        || end - start >= 4
        || store.has_error()
        || store.byte_range().len() > 300
        || !completion::isolated(store, source.text)
        || !matches!(
            single_binding(store)?.kind(),
            "attribute"
                | "field_expression"
                | "member_expression"
                | "selector_expression"
                | "field_access"
        )
    {
        return None;
    }
    let rhs = statement(store).child_by_field_name("right")?;
    let mut reads = HashSet::new();
    local_reads(rhs, source.text.as_bytes(), &mut reads);
    reads
        .contains(value.utf8_text(source.text.as_bytes()).ok()?)
        .then_some((start, end))
}

// If the next visible statement consumes a value assigned in the missing
// branch, retain the decision and both alternatives, not arbitrary siblings.
fn reaching_branch(
    source: &OutlineSource,
    lo: usize,
    hi: usize,
    selected: &Selected,
) -> Option<(usize, usize)> {
    if hi - lo >= 14 {
        return None;
    }
    let node = source.node_at(hi + 1)?;
    let read = std::iter::successors(Some(node), |n| n.parent())
        .take(8)
        .find(|n| {
            n.parent().is_some_and(|p| {
                matches!(
                    p.kind(),
                    "block" | "statement_block" | "statement_list" | "compound_statement"
                )
            })
        })?;
    if read.start_position().row != hi
        || end_line(read) != hi + 1 && !is_exit(read)
        || read.byte_range().len() > 300
        || read.has_error()
    {
        return None;
    }
    // A hit can straddle several definitions. Don't let a recovered
    // branch pull in a sibling whose header wasn't even on this page.
    let owner = std::iter::successors(read.parent(), |n| n.parent())
        .take(16)
        .find(|n| is_function(n.kind()))?;
    if !selected.contains_key(&(owner.start_position().row + 1)) {
        return None;
    }
    let mut prev = read.prev_named_sibling()?;
    if is_comment_node(&prev) {
        prev = prev.prev_named_sibling()?;
    }
    if let Some(span) = published_result(source, prev, read, lo, hi) {
        return Some(span);
    }
    let branch = statement(prev);
    let start = branch.start_position().row + 1;
    let end = end_line(branch);
    if start < lo
        || end > hi
        || source.lines[lo - 1..start - 1]
            .iter()
            .any(|s| !s.trim().is_empty())
        || !matches!(branch.kind(), "if_statement" | "if_expression")
        || branch.has_error()
        || branch.byte_range().len() > 640
        || !source.lines[start - 1]
            .get(..branch.start_position().column)?
            .trim()
            .is_empty()
        || !source.lines[end - 1]
            .get(branch.end_position().column..)?
            .trim()
            .is_empty()
    {
        return None;
    }
    // A final conditional return before an unconditional failure is
    // the last path to success. Preserve the small guard with its setup.
    if matches!(
        statement(read).kind(),
        "raise_statement" | "throw_statement"
    ) && end - start < 6
        && branch.child_by_field_name("alternative").is_none()
    {
        let mut arm = branch.child_by_field_name("consequence")?;
        for _ in 0..3 {
            if exit_node(arm).is_some_and(|n| {
                matches!(
                    statement(n).kind(),
                    "return_statement" | "return_expression"
                )
            }) {
                return Some((start, end));
            }
            let Some(inner) = arm
                .named_child_count()
                .checked_sub(1)
                .and_then(|i| arm.named_child(i))
            else {
                break;
            };
            if !matches!(inner.kind(), "if_statement" | "if_expression")
                || inner.child_by_field_name("alternative").is_some()
            {
                break;
            }
            arm = inner.child_by_field_name("consequence")?;
        }
    }
    // Focus on a matched use, or on a mutation within an already
    // visible control path. Avoid expanding incidental adjacent helpers.
    if selected.get(&(hi + 1)) != Some(&OutlineLineType::MatchedLine)
        && selected.get(&(lo - 1)) != Some(&OutlineLineType::MatchedLine)
        && !std::iter::successors(read.parent(), |n| n.parent())
            .take_while(|n| *n != owner)
            .any(|n| is_guard(n.kind()) && selected.contains_key(&(n.start_position().row + 1)))
    {
        return None;
    }
    if end_line(read) != hi + 1 {
        return None;
    }
    let bytes = source.text.as_bytes();
    let mut needed = HashSet::new();
    identifiers(statement(read), bytes, &mut needed);
    let mut slice = HashSet::new();
    branch_writes(
        branch,
        bytes,
        &mut needed,
        &HashSet::new(),
        &mut slice,
        BRANCH_DEPTH,
    )
    .then_some((start, end))
    .filter(|_| {
        (start..=end).all(|n| {
            let line = source.lines[n - 1].trim();
            slice.contains(&n)
                || line.is_empty()
                || matches!(line, "{" | "}")
                || source.node_at(n).is_some_and(|node| is_comment_node(&node))
        })
    })
}

// An outline can show a condition and its alternative while hiding the
// entire consequence. Restore a small bounded arm between those boundaries.
fn consequence(source: &OutlineSource, lo: usize, hi: usize) -> Option<(usize, usize)> {
    if hi - lo >= 7 || lo < 2 || hi >= source.lines.len() {
        return None;
    }
    let n = source.node_at(lo)?;
    for guard in std::iter::successors(Some(n), |n| n.parent()).take(9) {
        if !matches!(guard.kind(), "if_expression" | "if_statement" | "if") || guard.has_error() {
            continue;
        }
        let Some(body) = guard.child_by_field_name("consequence") else {
            continue;
        };
        if guard.child_by_field_name("alternative").is_none()
            || !source.lines[lo - 2].trim_end().ends_with('{')
            || !source.lines[hi].trim_start().starts_with('}')
            || body.start_position().row + 1 != lo - 1
            || end_line(body) != hi + 1
            || body.byte_range().len() > 560
        {
            continue;
        }
        let Some(stmt) = body.named_child(0) else {
            continue;
        };
        if stmt.start_position().row + 1 != lo || is_comment_node(&stmt) {
            continue;
        }
        return Some((lo, hi));
    }
    None
}

// A visible branch that exits by publishing several fields can look like
// it falls through when only its loops survive compaction. Finish one
// nearly complete arm, with a fixed allowance for missing statements.
fn published_exit(source: &OutlineSource, hi: usize, selected: &Selected) -> Option<Vec<usize>> {
    if !matches!(
        source.lines.get(hi.checked_sub(1)?)?.trim(),
        "return;" | "return"
    ) || source.lines.get(hi)?.trim() != "}"
    {
        return None;
    }
    let exit = source.node_at(hi)?;
    if exit.kind() != "return_statement"
        || exit.named_child_count() != 0
        || exit.next_named_sibling().is_some()
    {
        return None;
    }
    let block = exit.parent()?;
    let guard = block.parent()?;
    let first = guard.start_position().row + 1;
    if !matches!(guard.kind(), "if_statement" | "if_expression")
        || guard.child_by_field_name("consequence") != Some(block)
        || block.has_error()
        || end_line(block) != hi + 1
        || hi - first > 24
        || !selected.contains_key(&first)
        || block.byte_range().len() > 1600
    {
        return None;
    }
    let mut cursor = exit;
    let mut receiver = None;
    let mut writes = 0;
    while let Some(prev) = cursor.prev_named_sibling() {
        let Some(lhs) = single_binding(prev) else {
            break;
        };
        if !matches!(
            lhs.kind(),
            "field_expression" | "member_expression" | "field_access" | "selector_expression"
        ) {
            break;
        }
        let obj = lhs.named_child(0)?;
        if !matches!(obj.kind(), "this" | "self") {
            return None;
        }
        let text = obj.utf8_text(source.text.as_bytes()).ok()?;
        if receiver.replace(text).is_some_and(|r| r != text) {
            return None;
        }
        writes += 1;
        cursor = prev;
    }
    if writes < 2 {
        return None;
    }
    let mut missing = Vec::new();
    for line in first + 1..=hi {
        if selected.contains_key(&line) || source.lines[line - 1].trim().is_empty() {
            continue;
        }
        let node = source.node_at(line)?;
        if is_comment_node(&node) {
            continue;
        }
        if missing.len() >= 6 || source.lines[line - 1].len() > 160 {
            return None;
        }
        missing.push(line);
    }
    (missing.len() * 2 <= hi - first).then_some(missing)
}

pub(super) fn complete(hit: &SearchResult, source: &OutlineSource, selected: &mut Selected) {
    let (first, last) = hit.lines;
    if hit.rank.is_some_and(|rank| rank > 3)
        || first == 0
        || last <= first
        || last > source.lines.len()
    {
        return;
    }
    let rust = hit.file.ends_with(".rs");
    let gaps: Vec<_> = selected
        .range(first..=last)
        .scan(None, |previous, (&n, _)| {
            Some(previous.replace(n).map(|p| (p + 1, n - 1)))
        })
        .flatten()
        .filter(|&(lo, hi)| lo <= hi)
        .take(48)
        .collect();
    // Several missing arms indicate a deliberately compressed decision
    // tree. Filling all of them can displace the entire enclosing function.
    let mut consequences = gaps
        .iter()
        .filter_map(|&(lo, hi)| consequence(source, lo, hi));
    let isolated = consequences
        .next()
        .filter(|_| consequences.next().is_none());
    let mut room = 10;
    for &(lo, hi) in &gaps {
        let range = enclosing_handler(source, lo, selected)
            .and_then(|(start, end)| {
                (end <= hi || (end == hi + 1 && source.lines[hi].trim() == "}"))
                    .then_some((start, end.min(hi)))
            })
            .or_else(|| (rust && lo == hi && implicit_result(source, lo)).then_some((lo, hi)))
            .or_else(|| reaching_branch(source, lo, hi, selected))
            .or_else(|| isolated.filter(|&span| span == (lo, hi)));
        let Some((start, end)) = range else { continue };
        if end < start
            || end - start >= room
            || source.lines[start - 1..end].iter().any(|s| s.len() > 200)
        {
            continue;
        }
        room -= end - start + 1;
        selected.extend((start..=end).map(|n| (n, OutlineLineType::NestedContext)));
        if room == 0 {
            break;
        }
    }
    // Earlier completions may have already filled an arm. Spend the
    // remaining allowance on the first unfinished arm that fits in full.
    if room == 0 {
        return;
    }
    if let Some(extra) = gaps
        .iter()
        .filter_map(|&(_, hi)| published_exit(source, hi, selected))
        .find(|lines| !lines.is_empty() && lines.len() <= room)
    {
        selected.extend(
            extra
                .into_iter()
                .map(|line| (line, OutlineLineType::NestedContext)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filled(file: &str, src: &str, shown: &[usize]) -> Vec<usize> {
        let source = OutlineSource::new(file, src);
        let hit = SearchResult {
            file: file.to_owned(),
            lines: (1, source.lines.len()),
            ..Default::default()
        };
        let mut selected = shown
            .iter()
            .map(|&n| (n, OutlineLineType::MatchedLine))
            .collect();
        complete(&hit, &source, &mut selected);
        selected
            .into_keys()
            .filter(|n| !shown.contains(n))
            .collect()
    }

    #[test]
    fn a_field_write_derived_from_the_return_value_survives_compaction() {
        for (file, code) in [
            ("result.js", "function build(data, meta) {\n const out = format(data)\n // display\n meta.size = out.length\n return out\n}"),
            ("result.py", "def build(data, meta):\n out = format(data)\n # display\n meta.size = len(out)\n return out"),
            ("result.go", "package view\nfunc build(out string, meta *Meta) string {\n // display\n meta.size = len(out)\n return out\n}"),
            ("result.rs", "fn build(data: Data, meta: &mut Meta) -> String {\n let out = format(data);\n // display\n meta.size = out.len();\n return out;\n}"),
        ] {
            assert_eq!(filled(file,code,&[1,2,5]),vec![4],"{file}");
        }
    }

    #[test]
    fn a_return_does_not_restore_unrelated_or_shared_line_stores() {
        for expression in [
            "meta.size = other.out",
            "meta.size = () => out.length",
            "meta.size = 'out'",
            "let ignored = out.length",
            "doOtherWork(); meta.size = out.length",
            "meta.size = out.length; check()",
        ] {
            let code = format!("function view(out, meta) {{\n {expression}\n return out\n}}");
            assert!(
                filled("result.js", &code, &[1, 3]).is_empty(),
                "{expression}"
            );
        }
    }

    #[test]
    fn closing_brace_can_share_a_line_with_catch() {
        let js = "function parse(v) {\n try {\n  return read(v);\n } catch (err) {\n  report(err);\n }\n return null;\n}";
        assert_eq!(filled("catch.js", js, &[1, 2, 3, 6, 7, 8]), [4, 5]);
        assert!(filled("catch.js", js, &[1, 3, 6, 7, 8]).is_empty());
        let conditional = js.replace("return read", "if (ok(v)) return read");
        assert_eq!(
            filled("catch.js", &conditional, &[1, 2, 3, 6, 7, 8]),
            [4, 5]
        );
        assert!(filled("catch.js", js, &[1, 2, 3, 5, 6, 7, 8]).is_empty());
    }

    #[test]
    fn short_handlers_require_a_visible_try_and_fit_in_the_gap() {
        let src = "def read(x):\n    try:\n        return parse(x)\n    except ValueError:\n        pass\n    return None";
        assert_eq!(filled("read.py", src, &[1, 2, 3, 6]), [4, 5]);
        assert!(filled("read.py", src, &[1, 3, 6]).is_empty());
        let long = src.replace("pass", "a()\n        b()\n        c()\n        d()");
        assert!(filled("read.py", &long, &[1, 2, 3, 9]).is_empty());
    }

    #[test]
    fn rust_tail_must_be_a_value() {
        let src = "fn result() -> i32 {\n let n = read();\n n + 1\n}";
        assert_eq!(filled("value.rs", src, &[1, 2, 4]), [3]);
        assert!(filled("value.rs", &src.replace("n + 1", "log(n);"), &[1, 2, 4]).is_empty());
    }

    #[test]
    fn fill_only_a_wholly_missing_short_consequence_between_visible_arms() {
        let js = "function f(x) {\n if (x) {\n  send(x);\n  return;\n } else {\n  wait();\n }\n}";
        let chain =
            "function f(x) {\n if (x) {\n a();\n } else if (y) {\n b();\n } else {\n c();\n }\n}";
        assert!(filled("chain.js", chain, &[1, 2, 4, 6, 7, 8, 9]).is_empty());
        let shown = &[1, 2, 5, 6, 7, 8];
        assert_eq!(filled("branch.js", js, shown), [3, 4]);
        assert!(filled("branch.js", js, &[1, 2, 6, 7, 8]).is_empty());
        assert!(filled("branch.js", &js.replace("send(x);", "// ignored"), shown).is_empty());
        assert!(filled(
            "branch.js",
            &js.replace("send(x);", &"send(x);\n".repeat(7)),
            &[1, 2, 12, 13, 14, 15]
        )
        .is_empty());
    }

    #[test]
    fn branch_must_write_a_read_name_and_have_its_own_lines() {
        let src = "function f(x) {\n let y = x;\n if (x) {\n  y = fix(x);\n }\n return y;\n}";
        let shown = &[1, 2, 6, 7];
        assert_eq!(filled("branch.js", src, shown), [3, 4, 5]);
        for other in [
            src.replace("y = fix", "z = fix"),
            src.replace(" if", " log(); if"),
            src.replace(" }\n", " } log();\n"),
            src.replace("y = fix", "let y = fix"),
        ] {
            assert!(filled("branch.js", &other, shown).is_empty(), "{other}");
        }
    }

    #[test]
    fn conditional_success_before_failure_requires_a_visible_owner() {
        let src = "def read(x):
    prepare()
    if ready(x):
        if valid(x):
            return x
    raise ValueError(
        'missing'
    )";
        assert_eq!(filled("guard.py", src, &[1, 2, 6, 7, 8]), [3, 4, 5]);
        assert!(filled("guard.py", src, &[2, 6, 7, 8]).is_empty());
        assert!(filled(
            "guard.py",
            &src.replace("return x", "report(x)"),
            &[1, 2, 6, 7, 8]
        )
        .is_empty());
    }

    #[test]
    fn skipped_assignment_or_unrelated_call_is_not_a_path_to_success() {
        let src = "def read(x):
    try:
        y = parse(x)
    except ValueError:
        y = None
    return x";
        assert!(filled("read.py", src, &[1, 2, 3, 6]).is_empty());
        let src = "function f(x) {
 let y = x;
 if (x) {
  unrelated();
  y = fix(x);
 }
 return y;
}";
        assert!(filled("branch.js", src, &[1, 2, 7, 8]).is_empty());
    }
    #[test]
    fn a_visible_guard_needs_the_state_writes_and_the_early_exit() {
        for file in ["cache.js", "cache.ts"] {
            let src="class Cache {\n clear(full) {\n  if (full) {\n   const value = empty();\n   const n = value.length;\n   const head = value.first;\n   this.count = n;\n   this.first = head;\n   return;\n  }\n  this.trim();\n }\n}";
            let visible = [2, 3, 4, 5, 6, 10, 11, 12];
            assert_eq!(filled(file, src, &visible), [7, 8, 9]);
            for wrong in [
                src.replace("this.", "other."),
                src.replace("this.first", "other.first"),
                src.replace("return;", "return head;"),
            ] {
                assert!(filled(file, &wrong, &visible).is_empty());
            }
            assert!(filled(file, src, &[2, 4, 5, 6, 10, 11, 12]).is_empty());
            assert!(filled(file, src, &[2, 3, 10, 11, 12]).is_empty());
        }
    }
}
