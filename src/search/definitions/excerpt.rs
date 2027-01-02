//! Restore the local statement that makes an existing excerpt intelligible.
//! Keep previously selected rows and leave large surrounding bodies compact.
use super::super::search_output::{binding, compact_rows, is_function};
use super::*;
use related::commonjs::named;
use support::{range, text};

// A closing brace can share its row with an unrelated else clause.
// In indentation-based languages the last row can itself be the effect.
pub(super) fn last_statement(block: Node) -> Option<usize> {
    named(block)
        .filter(|n| !n.is_extra())
        .last()
        .map(|n| range(n).1)
}

fn resumes(node: Node, src: &str, subject: &str, shown: &HashSet<usize>) -> bool {
    let Some(nested) = node.child_by_field_name("body") else {
        return false;
    };
    let (calls, _) = flow::collect(nested, src, false);
    calls.into_iter().any(|(call, _)| {
        !shown.contains(&range(call).0)
            && call.child_by_field_name("arguments").is_some_and(|args| {
                named(args).any(|arg| {
                    if arg.kind() == "identifier" {
                        return text(arg, src) == subject;
                    }
                    arg.child_by_field_name("function").is_some_and(|method| {
                        method
                            .child_by_field_name("object")
                            .is_some_and(|v| text(v, src) == subject)
                            && method
                                .child_by_field_name("property")
                                .is_some_and(|v| text(v, src) == "bind")
                    })
                })
            })
    })
}

// Check the entire host, including its parameters, before expanding a
// callback on the strength of a reference to that host's name.
fn shadowed(body: Node, src: &str, subject: &str) -> bool {
    let mut stack = vec![body];
    let mut cursor = body.walk();
    while let Some(n) = stack.pop() {
        for key in [
            binding(n),
            n.child_by_field_name("parameters"),
            n.child_by_field_name("parameter"),
            n.child_by_field_name("name")
                .filter(|_| is_function(n.kind())),
        ]
        .into_iter()
        .flatten()
        {
            if text(key, src)
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|s| s == subject)
            {
                return true;
            }
        }
        stack.extend(n.named_children(&mut cursor));
    }
    body.parent()
        .and_then(|n| n.child_by_field_name("parameters"))
        .is_some_and(|p| roots::words_of(text(p, src)).contains(&subject))
}

fn headers(body: Node, shown: &HashSet<usize>) -> Vec<(usize, usize)> {
    let mut stack = vec![body];
    let mut cursor = body.walk();
    let mut spans = Vec::new();
    while let Some(node) = stack.pop() {
        if is_function(node.kind()) {
            continue;
        }
        let (start, end) = range(node);
        if end <= start {
            continue;
        }
        if matches!(
            node.kind(),
            "struct_expression" | "composite_literal" | "object" | "dictionary"
        ) && !shown.contains(&start)
            && (start + 1..end).any(|i| shown.contains(&i))
        {
            // Only a direct assignment. A nested object can be an argument
            // to an unrelated call or an element of a different collection.
            let mut parent = node.parent();
            while let Some(p) = parent {
                if range(p).0 != start {
                    break;
                }
                if binding(p).is_some() {
                    spans.push((start, start));
                    break;
                }
                if !matches!(
                    p.kind(),
                    "unary_expression" | "expression_list" | "parenthesized_expression"
                ) {
                    break;
                }
                parent = p.parent();
            }
        }
        stack.extend(node.named_children(&mut cursor));
    }
    spans
}

// A visible branch can lose every use of a requested helper. Prefer the
// earliest branch containing both an already displayed call and a hidden
// call to a different requested operation. Keep its terminal effect.
fn branch(body: Node, src: &str, shown: &HashSet<usize>, names: &[&str]) -> Option<(usize, usize)> {
    let mut stack = vec![body];
    let mut cursor = body.walk();
    let mut best = None;
    let mut callbacks = Vec::new();
    while let Some(node) = stack.pop() {
        let (a, b) = range(node);
        if node != body && is_function(node.kind()) {
            // A callback can resume the enclosing operation. Require its
            // boundary and a recursive reference in an actual argument.
            if b > a + 2
                && b - a <= 24
                && shown.contains(&a)
                && shown.contains(&b)
                && node
                    .parent()
                    .is_some_and(|p| matches!(p.kind(), "arguments" | "argument_list"))
                && node.child_by_field_name("name").is_none()
            {
                if resumes(node, src, names[0], shown) {
                    callbacks.push((a, b));
                }
            }
            continue;
        }
        if names.len() >= 3
            && matches!(
                node.kind(),
                "statement_block" | "block" | "compound_statement"
            )
            && node
                .parent()
                .is_some_and(|p| p.child_by_field_name("consequence") == Some(node))
            && b > a
            && b - a <= 28
            && shown.contains(&a)
        {
            let (calls, _) = flow::collect(node, src, false);
            let mut visible = HashSet::new();
            let mut missing = HashSet::new();
            for (call, id) in calls {
                if names[1..].contains(&id) {
                    if shown.contains(&range(call).0) {
                        visible.insert(id);
                    } else {
                        missing.insert(id);
                    }
                }
            }
            if !visible.is_empty()
                && !missing.is_subset(&visible)
                && best.is_none_or(|(start, _)| a < start)
            {
                if let Some(end) = last_statement(node) {
                    best = Some((a, end));
                }
            }
        }
        stack.extend(node.named_children(&mut cursor));
    }
    best.or_else(|| match callbacks.as_slice() {
        [span] if !shadowed(body, src, names[0]) => Some(*span),
        _ => None,
    })
}

pub(super) fn complete(out: &mut [SearchResult], docs: &[Candidate], options: &SearchOptions<'_>) {
    if options.no_merge
        || options.exact
        || options.dry_run
        || options.max_bytes.is_some()
        || options.max_tokens.is_some_and(|cap| cap < 2000)
    {
        return;
    }
    let [query] = options.queries else { return };
    if query.len() > 2048 {
        return;
    }
    let words: Vec<_> = query
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| s.len() >= 3)
        .collect();
    for index in 0..out.len().min(12) {
        let hit = &out[index];
        let primary = index == 0 && hit.context_role == Some(ContextRole::Focused);
        if !primary
            && (hit.context_role != Some(ContextRole::Related)
                || !hit.code.contains(" omitted ...")
                || !hit.code.contains(':'))
        {
            continue;
        }
        let Some(d) = docs.iter().find(|d| {
            d.lines == hit.lines
                && d.path.as_path() == Path::new(&hit.file)
                && d.eligible
                && !d.test
                && !d.ambiguous
                && d.lines.1 - d.lines.0 < 400
                && d.code.len() <= 32768
        }) else {
            continue;
        };
        let mut names = vec![d.name.as_str()];
        if primary {
            if !words.contains(&d.name.as_str()) {
                continue;
            }
            names.extend(
                words
                    .iter()
                    .copied()
                    .filter(|&s| s != d.name && d.code.contains(s)),
            );
        }
        let Some(mut shown) = within::visible(hit, d) else {
            continue;
        };
        let Some(spans) = d.with_body(|body, src| {
            if primary {
                branch(body, src, &shown, &names).map(|span| vec![span])
            } else {
                Some(headers(body, &shown))
            }
        }) else {
            continue;
        };
        if spans.is_empty()
            || spans.len() > 3
            || !spans
                .iter()
                .all(|&r| navigation::readable(d, r, options.allow_tests))
        {
            continue;
        }
        let original_len = shown.len();
        for (a, b) in spans {
            shown.extend(a..=b);
        }
        if shown.len() == original_len {
            continue;
        }
        let code = compact_rows(
            d.lines,
            d.code.lines().enumerate().filter_map(|(i, s)| {
                let n = i + d.lines.0;
                shown.contains(&n).then_some((n, s))
            }),
        );
        if code.len() <= FULL_BYTES && fits_page(out, Some(index), &code, options) {
            out[index].code = code;
            out[index].matched_lines = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(ext: &str, src: &str, shown: &[usize]) -> Option<(usize, usize)> {
        let tree = get_or_parse_tree_pooled(&format!("roll.{ext}"), src, ext).unwrap();
        assert!(!tree.root_node().has_error());
        let body = tree
            .root_node()
            .named_child(0)?
            .child_by_field_name("body")?;
        branch(
            body,
            src,
            &shown.iter().copied().collect(),
            &["rollBatch", "openBox", "closeBox"],
        )
    }

    #[test]
    fn keep_the_last_statement_in_a_branch_without_a_closing_line() {
        let py="def rollBatch(pack):\n    if pack.ready:\n        openBox(pack)\n        pack.send()\n        closeBox(pack)\n";
        assert_eq!(span("py", py, &[1, 2, 3]), Some((3, 5)));
        let js="function rollBatch(pack) {\n if (pack.ready) {\n  openBox(pack);\n  closeBox(pack); }\n}";
        assert_eq!(span("js", js, &[1, 2, 3]), Some((2, 4)));
        let other = js.replace("closeBox(pack)", "pack.send()");
        assert_eq!(span("js", &other, &[1, 2, 3]), None);
    }

    #[test]
    fn only_resume_with_the_enclosing_function_as_an_argument() {
        let js="function rollBatch(pack) {\n pack.ready(() => {\n  pack.send();\n  enqueue(rollBatch);\n });\n}";
        let check = |src: &str| span("js", src, &[1, 2, 5]);
        assert_eq!(check(js), Some((2, 5)));
        assert_eq!(
            check(&js.replace("enqueue(rollBatch)", "enqueue(rollBatch.bind(null, pack))")),
            Some((2, 5))
        );
        for other in [
            js.replace("() =>", "(rollBatch) =>"),
            js.replace("() =>", "rollBatch =>"),
            js.replace("pack.send();", "const rollBatch = pack.send();"),
            js.replace("enqueue(rollBatch)", "enqueue(rollBatch.length)"),
            js.replace("enqueue(rollBatch)", "enqueue(pack.rollBatch)"),
        ] {
            assert_eq!(check(&other), None, "{other}");
        }
    }
}
