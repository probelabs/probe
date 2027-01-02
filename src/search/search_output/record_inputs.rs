//! Restore the value of a visible result field when its local initializer
//! or conditional update disappeared between two matching excerpts.
use super::super::support::{range, text};
use super::*;

fn block(n: Node) -> bool {
    matches!(
        n.kind(),
        "statement_block"
            | "block"
            | "statement_list"
            | "compound_statement"
            | "block_body"
            | "body_statement"
            | "do_block"
            | "then"
    )
}

fn input(n: Node) -> bool {
    if n.kind() == "shorthand_property_identifier" {
        return true;
    }
    if n.kind() != "identifier" {
        return false;
    }
    let Some(p) = n.parent() else { return false };
    match p.kind() {
        "pair" | "field_initializer" | "keyed_element" => p.child_by_field_name("value") == Some(n),
        "shorthand_field_initializer" | "return_statement" | "return_expression" => true,
        "expression_list" => p.parent().is_some_and(|x| x.kind() == "return_statement"),
        "literal_element" => p.parent().is_some_and(|x| {
            x.kind() == "keyed_element" && x.child_by_field_name("value") == Some(p)
        }),
        _ => false,
    }
}

fn record_steps(
    sink: Node,
    src: &OutlineSource,
    section: &[&SearchResult],
    visible: &impl Fn(usize) -> bool,
) -> Option<Vec<usize>> {
    let (lo, hi) = range(sink);
    if hi == lo || hi - lo > 15 || !visible(lo) || sink.descendant_count() > 150 {
        return None;
    }
    let mut names = HashSet::new();
    let mut stack = vec![sink];
    let mut cursor = sink.walk();
    while let Some(n) = stack.pop() {
        if is_function(n.kind()) || is_guard(n.kind()) || n.kind().contains("string") {
            continue;
        }
        if input(n) && visible(range(n).0) {
            names.insert(text(n, src.text));
        }
        stack.extend(n.named_children(&mut cursor));
    }
    if names.is_empty() || names.len() > 10 {
        return None;
    }
    let anchored = invocation::covered(sink, section, src);
    // A local may be initialized outside the guard. Require a simple
    // dominating store and only cross short, independent siblings.
    let mut updates: HashMap<&str, (usize, usize, usize)> = HashMap::new();
    let mut rows = vec![];
    'siblings: for prev in
        std::iter::successors(sink.prev_named_sibling(), |p| p.prev_named_sibling()).take(10)
    {
        let (a, b) = range(prev);
        if names.is_empty() || lo - a > 24 || prev.descendant_count() > 120 || prev.has_error() {
            break;
        }
        // A later in-place update may invalidate this producer, even
        // without a second plain assignment.
        if let Some(target) = mutation_target(prev, src.text.as_bytes()) {
            names.remove(text(target, src.text));
        }
        if let Some(id) = single_binding(prev).filter(|n| n.kind() == "identifier") {
            let key = text(id, src.text);
            if names.remove(key)
                && a == b
                && text(prev, src.text) == src.lines[a - 1].trim()
                && (anchored || invocation::covered(prev, section, src))
            {
                if let Some((header, write, end)) = updates.remove(key) {
                    rows.extend([a, header, write]);
                    if matches!(src.lines[end - 1].trim(), "}" | "end") {
                        rows.push(end)
                    }
                }
            }
            continue;
        }
        let guard = statement(prev);
        if !matches!(guard.kind(), "if_statement" | "if_expression" | "if") {
            if !is_comment_node(&prev)
                && (is_guard(guard.kind()) || is_exit(guard) || binding(prev).is_some())
            {
                break;
            }
            continue;
        }
        if b - a > 8
            || guard.child_by_field_name("alternative").is_some()
            || !completion::isolated(prev, src.text)
        {
            break;
        }
        let mut body = guard.child_by_field_name("consequence")?;
        while matches!(body.kind(), "block" | "statement_block" | "then")
            && body.named_child_count() == 1
            && body.named_child(0)?.kind() == "statement_list"
        {
            body = body.named_child(0)?;
        }
        for op in body.named_children(&mut cursor) {
            let value = statement(op);
            if is_guard(value.kind()) || is_exit(value) {
                break 'siblings;
            }
            if let Some(target) = mutation_target(op, src.text.as_bytes()) {
                names.remove(text(target, src.text));
            }
            if !matches!(
                value.kind(),
                "assignment" | "assignment_expression" | "assignment_statement"
            ) {
                if value.kind().contains("assignment") {
                    break 'siblings;
                }
                continue;
            }
            let Some(id) = single_binding(op).filter(|n| n.kind() == "identifier") else {
                continue;
            };
            let key = text(id, src.text);
            if !names.contains(key) {
                continue;
            }
            let (x, y) = range(op);
            if x != y
                || x != a + 1
                || text(op, src.text) != src.lines[x - 1].trim()
                || !(anchored || invocation::covered(op, section, src))
                || updates.insert(key, (a, x, b)).is_some()
            {
                return None;
            }
        }
    }
    rows.retain(|n| !visible(*n));
    (!rows.is_empty() && rows.len() <= 5 && rows.iter().all(|&i| src.lines[i - 1].len() <= 128))
        .then_some(rows)
}

// A ranked hit can stop at the last mutation of an accumulator. Its
// return is a structural part of that function, even outside the hit.
fn returned(
    item: Node,
    src: &OutlineSource,
    section: &[&SearchResult],
    visible: &impl Fn(usize) -> bool,
) -> Option<()> {
    let ret = statement(item);
    if !matches!(ret.kind(), "return_statement" | "return_expression")
        || ret.named_child_count() != 1
        || item.next_named_sibling().is_some()
    {
        return None;
    }
    let mut id = ret.named_child(0)?;
    if id.kind() == "expression_list" && id.named_child_count() == 1 {
        id = id.named_child(0)?
    }
    let mut body = item.parent()?;
    if body.kind() == "statement_list" {
        body = body.parent()?
    }
    let f = body.parent()?;
    let (a, b) = range(f);
    if id.kind() != "identifier"
        || !is_function(f.kind())
        || !visible(a)
        || !visible(b)
        || b - a > 100
        || f.descendant_count() > 1200
    {
        return None;
    }
    let name = text(id, src.text);
    let mut stack = vec![body];
    let mut cursor = body.walk();

    while let Some(n) = stack.pop() {
        if is_function(n.kind()) || n.kind().contains("comment") || n.kind().contains("string") {
            continue;
        }
        if range(n).0 < range(ret).0
            && range(ret).0 - range(n).0 <= 10
            && visible(range(n).0)
            && mutation_target(n, src.text.as_bytes()).is_some_and(|x| text(x, src.text) == name)
            && invocation::covered(n, section, src)
        {
            return Some(());
        }
        stack.extend(n.named_children(&mut cursor));
    }
    None
}

// A return inside try can still run cleanup or even have its result
// replaced. Keep a small finalizer together with the matched return.
fn cleanup(src: &OutlineSource, row: usize, shown: &impl Fn(usize) -> bool) -> Option<Vec<usize>> {
    let mut chain = std::iter::successors(Some(src.node_at(row)?), |n| n.parent())
        .take(16)
        .take_while(|n| !is_function(n.kind()));
    let ret = chain.find(|n| n.kind() == "return_statement")?;
    let block = chain.find(|n| n.kind() == "try_statement")?;
    if !shown(range(block).0) || block.has_error() {
        return None;
    }
    let tail = block
        .named_children(&mut block.walk())
        .find(|n| n.kind() == "finally_clause")?;
    let (lo, hi) = range(tail);
    let prefix = src.text[..tail.start_byte()].rsplit('\n').next()?.trim();
    if lo <= range(ret).1
        || hi - lo >= 6
        || tail.byte_range().len() > 240
        || !matches!(prefix, "" | "}")
        || !src.text[tail.end_byte()..]
            .split('\n')
            .next()?
            .trim()
            .is_empty()
    {
        return None;
    }
    // With a short try body keep the alternative exit together with the
    // cleanup. Otherwise a conditional return can look unconditional.
    let (start, end) = range(block);
    let first = if end == hi
        && hi - start < 10
        && block.byte_range().len() <= 480
        && completion::isolated(block, src.text)
        && block.named_child_count() == 2
    {
        start
    } else {
        lo
    };
    Some((first..=hi).filter(|&n| !shown(n)).collect())
}

pub(super) fn expand(
    section: &[&SearchResult],
    src: &OutlineSource,
    base: &[OutlineRow],
) -> Option<Vec<(usize, OutlineLineType)>> {
    if base.len() > 1024
        || src.text.len() > 512 * 1024
        || src.tree.as_ref()?.root_node().has_error()
        || crate::language::is_test_file(Path::new(&section.first()?.file))
    {
        return None;
    }
    let mut shown: BTreeMap<_, _> = base
        .iter()
        .filter_map(|r| Some((r.number?, r.kind)))
        .collect();
    let mut add = Vec::new();
    let visible = |i| shown.contains_key(&i);
    let keys: Vec<_> = shown.keys().copied().collect();
    for pair in keys
        .windows(2)
        .filter(|p| (2..=3).contains(&(p[1] - p[0])))
        .take(32)
    {
        let row = pair[1] - 1;
        let a = row - 1;
        if pair[0] + 1 != row && !src.lines.get(pair[0])?.trim().is_empty() {
            continue;
        }
        let line = src.lines.get(a)?;
        if line.len() > 128 || line.trim().is_empty() {
            continue;
        }
        let Some(item) = src.node_at(row).and_then(|n| {
            std::iter::successors(Some(n), |p| p.parent())
                .take(8)
                .find(|x| x.parent().is_some_and(block))
        }) else {
            continue;
        };
        if text(item, src.text) != line.trim() || returned(item, src, section, &visible).is_none() {
            continue;
        }
        add.push(row);
        if add.len() == 3 {
            break;
        }
    }
    let mut examined = HashSet::new();
    for &row in keys
        .iter()
        .filter(|&&n| {
            n > 1 && (!visible(n - 1) || src.lines[n - 1].trim_end().ends_with(['{', ',']))
        })
        .take(64)
    {
        let Some(item) = src.node_at(row).and_then(|n| {
            std::iter::successors(Some(n), |p| p.parent())
                .take(10)
                .find(|x| x.parent().is_some_and(block))
        }) else {
            continue;
        };
        if !examined.insert(item.id()) {
            continue;
        }
        if let Some(rows) = record_steps(item, src, section, &visible) {
            add.extend(rows);
            break;
        }
    }
    if add.is_empty() && src.text.contains("finally") {
        for row in keys
            .iter()
            .copied()
            .filter(|&n| src.lines[n - 1].trim_start().starts_with("return"))
            .take(24)
        {
            if section.iter().any(|hit| {
                hit.lines.0 <= row
                    && row <= hit.lines.1
                    && hit
                        .matched_lines
                        .as_ref()
                        .is_some_and(|rows| rows.contains(&(row - hit.lines.0)))
                    && hit.code.lines().nth(row - hit.lines.0) == Some(src.lines[row - 1])
            }) {
                if let Some(rows) = cleanup(src, row, &visible).filter(|r| !r.is_empty()) {
                    add.extend(rows);
                    break;
                }
            }
        }
    }
    if add.is_empty() {
        return None;
    }
    for n in add {
        shown.insert(n, OutlineLineType::NestedContext);
    }
    Some(shown.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_try_keeps_both_exits() {
        let src = OutlineSource::new("reader.py", "def reader(key):\n    try:\n        if key:\n            return load(key)\n        return default()\n    finally:\n        close()\n");
        assert_eq!(cleanup(&src, 4, &|n| n <= 4), Some(vec![5, 6, 7]));
    }

    #[test]
    fn keep_small_finalizers_on_matched_returns_in_the_same_function() {
        for (file, text, expected) in [
            ("foo.py", "def f():\n    try:\n        return lookup()\n    finally:\n        release()\n", vec![4, 5]),
            ("foo.js", "function f() {\n  try {\n    return lookup();\n  } finally {\n    release();\n  }\n}", vec![4, 5, 6]),
            ("Foo.java", "class Foo { int f() {\n  try {\n    return lookup();\n  } finally {\n    release();\n  }\n}}", vec![4, 5, 6]),
        ] {
            let src = OutlineSource::new(file, text);
            assert_eq!(cleanup(&src, 3, &|n| n <= 3), Some(expected), "{file}");
            assert_eq!(cleanup(&src, 3, &|n| n == 3), None);
        }
        for text in [
            "function f() {\n try { const cb = () => {\n return lookup();\n }; } finally { release(); }\n}",
            "function f() {\n try {\n return lookup();\n } finally { release(); } sideEffect();\n}",
            "function f() {\n try {\n return lookup();\n } finally {\n x();\n x();\n x();\n x();\n x();\n }\n}",
        ] {
            let src = OutlineSource::new("foo.js", text);
            assert_eq!(cleanup(&src, 3, &|n| n <= 3), None, "{text}");
        }
    }

    fn recover(code: &str) -> Vec<usize> {
        let src = OutlineSource::new("outline.js", code);
        let pos = code.lines().position(|s| s.contains("return {")).unwrap() + 1;
        let item = std::iter::successors(src.node_at(pos), |n| n.parent())
            .find(|n| n.kind() == "return_statement")
            .unwrap();
        let hit = SearchResult {
            code: code.to_owned(),
            lines: (1, code.lines().count()),
            ..Default::default()
        };
        record_steps(item, &src, &[&hit], &|n| n >= pos).unwrap_or_default()
    }

    #[test]
    fn keep_the_condition_and_the_reaching_write() {
        let code="function format(active) {\n let size = 0;\n if (active) {\n size = 2;\n }\n return {\n bytes: size,\n };\n}";
        assert_eq!(recover(code), vec![2, 3, 4, 5]);
        for other in [
            code.replace("bytes: size", "size: 0"),
            code.replace("bytes: size", "bytes: 'size'"),
            code.replace("size = 2", "const size = 2"),
            code.replace("size = 2", "other.size = 2"),
            code.replace("return {", "size = 3;\n return {"),
            code.replace("size = 2;", "log(() => { size = 2; });"),
            code.replace("size = 2;", "size = 2;\n return null;"),
            code.replace("size = 2;", "size = 2; unrelated();"),
            code.replace("return {", "size.push(1);\n return {"),
            code.replace("size = 2;", "size = 2;\n size++;"),
        ] {
            assert!(recover(&other).is_empty(), "{other}");
        }
    }
}
