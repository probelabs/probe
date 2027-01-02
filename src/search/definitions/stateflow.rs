//! A visible read can be explained by a sibling's assignment. This is
//! supporting evidence only, never a call edge.
use super::*;
use support::{range, text};

#[derive(Debug, Default)]
struct Writer {
    span: (usize, usize),
    rows: Vec<usize>,
}

fn assignments<'a>(
    reader: Node<'_>,
    src: &'a str,
    visible: impl Fn(usize) -> bool,
) -> HashMap<&'a str, Writer> {
    let mut reads = HashSet::new();
    let mut writes = HashMap::new();
    let outer = wrapper(reader);
    let Some(scope) = outer.parent() else {
        return writes;
    };
    if scope.byte_range().len() > 128 * 1024 || scope.has_error() {
        return writes;
    }
    let owner = evidence::owner(reader, src).0;
    let mut cursor = scope.walk();
    // Count competing writes even in methods excluded from the ranked pool.
    for sibling in scope.named_children(&mut cursor) {
        let method = support::unwrap_declaration(sibling);
        let Some(body) = method.child_by_field_name("body") else {
            continue;
        };
        if function_name(method).is_none() || evidence::owner(method, src).0 != owner {
            continue;
        }
        let receiver = method
            .child_by_field_name("receiver")
            .and_then(|r| r.named_child(0)?.child_by_field_name("name"))
            .or_else(|| {
                let params = method.child_by_field_name("parameters")?;
                let first = params.named_child(0)?;
                (params.kind() == "parameters" && text(first, src) == "self").then_some(first)
            })
            .map(|n| text(n, src));
        let mut stack = vec![body];
        while let Some(n) = stack.pop() {
            if super::super::search_output::is_function(n.kind()) || n.kind().contains("string") {
                continue;
            }
            stack.extend(n.named_children(&mut n.walk()));
            if !matches!(
                n.kind(),
                "attribute"
                    | "field_expression"
                    | "member_expression"
                    | "field_access"
                    | "selector_expression"
                    | "member_access_expression"
            ) || n.named_child_count() != 2
            {
                continue;
            }
            let (Some(object), Some(field), Some(mut parent)) =
                (n.named_child(0), n.named_child(1), n.parent())
            else {
                continue;
            };
            if !matches!(object.kind(), "this" | "self") && Some(text(object, src)) != receiver {
                continue;
            }
            let key = text(field, src);
            let mut target = n;
            if parent.kind() == "expression_list" {
                target = parent;
                let Some(list_parent) = target.parent() else {
                    continue;
                };
                parent = list_parent;
            }
            if parent.kind().contains("assignment")
                && parent.child_by_field_name("left") == Some(target)
            {
                let plain = target.next_sibling().is_some_and(|op| op.kind() == "=")
                    && (target == n || target.named_child_count() == 1);
                let span = range(sibling);
                let writer = writes
                    .entry(key)
                    .or_insert_with(|| Writer { span, rows: vec![] });
                if plain && writer.span == span {
                    writer.rows.push(field.start_position().row + 1 - span.0);
                } else {
                    writer.span = (0, 0);
                }
            } else if method == reader
                && visible(field.start_position().row)
                && parent.child_by_field_name("function") != Some(n)
                && !matches!(parent.kind(), "update_expression" | "delete_statement")
            {
                reads.insert(key);
            }
        }
    }
    writes.retain(|field, lines| {
        reads.contains(field) && lines.span.0 != 0 && lines.span != range(outer)
    });
    writes
}

pub(super) fn writer(
    out: &[SearchResult],
    docs: &[Candidate],
    intent: &Intent,
) -> Option<SearchResult> {
    if !intent.question || intent.identifier.is_some() {
        return None;
    }
    let writers: Vec<_> = out
        .iter()
        .take(6)
        .filter_map(|hit| {
            let reader = docs.iter().find(|d| {
                d.lines == hit.lines
                    && d.path.as_path() == Path::new(&hit.file)
                    && !d.test
                    && !d.ambiguous
                    && !d.lexical_owner
                    && !d.owner.is_empty()
                    && d.code == hit.code
            })?;
            let path = reader.path.as_path();
            let mut siblings = docs
                .iter()
                .filter(|d| {
                    d.path == reader.path
                        && d.owner == reader.owner
                        && !d.ambiguous
                        && !d.test
                        && d.eligible
                        && d.code.len() <= 2200
                        && d.lines.1 - d.lines.0 < 32
                        && !out.iter().any(|r| {
                            r.file == hit.file && r.lines.0 <= d.lines.1 && d.lines.0 <= r.lines.1
                        })
                })
                .peekable();
            siblings.peek()?;
            let meta = path.symlink_metadata().ok()?;
            if !meta.is_file() || meta.len() > 2 * 1024 * 1024 {
                return None;
            }
            let src = std::fs::read_to_string(path).ok()?;
            let tree =
                get_or_parse_tree_pooled(&hit.file, &src, path.extension()?.to_str()?).ok()?;
            let node = support::focus_node(tree.root_node(), reader.lines)?;
            if text(wrapper(node), &src) != reader.code {
                return None;
            }
            let mut writes = assignments(node, &src, |row| {
                hit.matched_lines.as_ref().is_none_or(|shown| {
                    (row + 1)
                        .checked_sub(reader.lines.0)
                        .is_some_and(|i| shown.contains(&i))
                })
            });
            // Apply the same relevance filter to the displayed writes as
            // to their owner. Reading two fields from one receiver does
            // not make both initializers relevant to the question.
            writes.retain(|field, w| w.rows.len() > 1 || coverage::coverage(field, intent) != 0);
            let d = siblings
                .filter(|d| {
                    writes.iter().any(|(field, span)| {
                        span.span == d.lines
                            && (coverage::coverage(field, intent) != 0
                                || siblings::body_evidence(d, intent).1)
                    }) && support::focus_node(tree.root_node(), d.lines)
                        .is_some_and(|writer| text(wrapper(writer), &src) == d.code)
                })
                .max_by(|a, b| {
                    // Competing writes in one method expose both outcomes
                    // of a choice, while a simple initializer exposes one.
                    let branches = |d: &Candidate| {
                        writes
                            .values()
                            .any(|w| w.span == d.lines && w.rows.len() > 1)
                    };
                    branches(a)
                        .cmp(&branches(b))
                        .then_with(|| a.score.total_cmp(&b.score))
                })?;
            let mut rows: Vec<_> = writes
                .values()
                .filter(|w| w.span == d.lines)
                .flat_map(|w| w.rows.iter().copied())
                .collect();
            rows.sort_unstable();
            rows.dedup();
            Some((d, rows))
        })
        .collect();
    let (helper, _) = writers.iter().max_by(|(a, x), (b, y)| {
        (x.len() > 1)
            .cmp(&(y.len() > 1))
            .then_with(|| a.score.total_cmp(&b.score))
    })?;
    let mut hit = result(helper, ContextRole::Support, intent);
    if helper.lines.1 - helper.lines.0 >= 16 {
        let mut anchors: Vec<_> = writers
            .iter()
            .filter(|(d, _)| d.path == helper.path && d.lines == helper.lines)
            .flat_map(|(_, rows)| rows.iter().copied())
            .collect();
        anchors.sort_unstable();
        anchors.dedup();
        hit.context_role = Some(ContextRole::Focused);
        hit.matched_lines = Some(anchors);
        hit.code = super::super::search_output::compact_outline(&hit, true);
        hit.matched_lines = None;
        hit.context_role = Some(ContextRole::Support);
    }
    Some(hit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unique_visible_field_assignment() {
        for (ext, src, line) in [
            ("py", "class Meter:\n def reset(self): self.level = 0\n def read(self): return self.level", 3),
            ("go", "package meter\nfunc (m *Meter) reset() { m.level = 0 }\nfunc (n *Meter) read() int { return n.level }", 3),
            ("js", "class Meter {\n reset() { this.level = 0; }\n read() { return this.level; }\n}", 3),
            ("rs", "impl Meter {\n fn reset(&mut self) { self.level = 0; }\n fn read(&self) -> i32 { self.level }\n}", 3),
            ("java", "class Meter {\n void reset() { this.level = 0; }\n int read() { return this.level; }\n}", 3),
        ] {
            let tree = get_or_parse_tree_pooled("meter", src, ext).unwrap();
            let reader = support::focus_node(tree.root_node(), (line, line)).unwrap();
            assert_eq!(assignments(reader, src, |_| true).get("level").map(|w|w.span), Some((2, 2)), "{ext}");
            assert!(assignments(reader, src, |_| false).is_empty());
        }
    }

    #[test]
    fn property_keeps_both_writes_in_one_method() {
        let src = "class Meter:\n def reset(self, x):\n  if x: self.level = 1\n  else: self.level = 2\n @property\n def value(self): return self.level";
        let tree = get_or_parse_tree_pooled("example.py", src, "py").unwrap();
        let reader = support::focus_node(tree.root_node(), (5, 6)).unwrap();
        let mut rows = assignments(reader, src, |_| true)
            .remove("level")
            .unwrap()
            .rows;
        rows.sort_unstable();
        assert_eq!(rows, [1, 2]);
    }
    #[test]
    fn rejects_ambiguous_or_spurious_writers() {
        let src = "class Meter {\n reset() { this.level = 0; other.size = 1; }\n update() { this.level = 1; /* this.size = 2 */ return 'this.size = 3'; }\n read() { return this.level + this.size; }\n}";
        let tree = get_or_parse_tree_pooled("meter.js", src, "js").unwrap();
        let reader = support::focus_node(tree.root_node(), (4, 4)).unwrap();
        assert!(assignments(reader, src, |_| true).is_empty());
    }
}
