//! Fold only verified code that the reader already saw in this session.
//! The consumed block ranges include compaction gaps and cannot prove that.
use super::super::cache::Spans;
use super::{header_end, is_function, is_guard, OutlineLineType, OutlineRow, OutlineSource};

pub(super) const MARKER: &str = "... gap includes repeated context ...\n";

#[derive(Default)]
pub(super) struct Folds {
    pub mask: Vec<bool>,
    pub hidden: Vec<usize>,
    pub bytes: usize,
    pub tokens: usize,
}

fn exact(row: &OutlineRow, source: &[&str]) -> Option<usize> {
    let n = row.number?;
    let original = *source.get(n.checked_sub(1)?)?;
    (!original.trim().is_empty() && row.text == original).then_some(n)
}

pub(super) fn verified(rows: &[OutlineRow], source: &[&str], shown: &[usize]) -> Vec<usize> {
    rows.iter()
        .filter_map(|r| exact(r, source))
        .filter(|n| shown.binary_search(n).is_ok())
        .collect()
}

// Overlapping matches can assign a context kind to the first
// signature line before another match requests it as a header.
fn header(source: &OutlineSource, n: usize) -> bool {
    let mut current = source.node_at(n);
    while let Some(node) = current {
        if (is_function(node.kind()) || is_guard(node.kind()))
            && n <= header_end(node, source.text.as_bytes())
        {
            return true;
        }
        // Types and other owners can have a multiline declaration before
        // their body. The opening brace alone cannot identify the owner.
        if node
            .child_by_field_name("body")
            .is_some_and(|body| n <= body.start_position().row + 1)
        {
            return true;
        }
        current = node.parent();
    }
    false
}

// Keep the function identity, delimiters and return type. Only syntax
// can distinguish a parameter list from a guard, type or nested expression.
fn inside_parameters(source: &OutlineSource, line: usize) -> bool {
    let Some(mut item) = source.node_at(line) else {
        return false;
    };
    while let Some(list) = item.parent() {
        // Multi-line defaults and nested types have their own scope. Never
        // hide just part of a parameter or guess where a broken list ends.
        if item.start_position().row + 1 != line || super::end_line(item) != line {
            return false;
        }
        if list.start_position().row + 1 < line && line < super::end_line(list) {
            return list.parent().is_some_and(|owner| {
                is_function(owner.kind()) && owner.child_by_field_name("parameters") == Some(list)
            }) && !list.has_error();
        }
        item = list;
    }
    false
}

/// Preserve matches, signatures and a neighbor on both sides of new code.
/// A short repetition costs less attention than a separate gap marker.
pub(super) fn mask(
    rows: &[OutlineRow],
    source: &OutlineSource,
    previous: &Spans,
    missing: &[String],
) -> Vec<bool> {
    let mut candidates = vec![false; rows.len()];
    let mut keep = vec![false; rows.len()];
    for (i, row) in rows.iter().enumerate() {
        let Some(n) = row.number else { continue };
        if row.text.trim().is_empty() {
            candidates[i] = true;
        } else if exact(row, &source.lines).is_some() && previous.contains(n) {
            let closing = rows
                .get(i + 1)
                .is_some_and(|r| r.number.is_none() && r.kind == OutlineLineType::ClosingBrace);
            candidates[i] = !closing
                // A visible field or argument needs its enclosing expression.
                && !row.text.trim_end().ends_with(['{', '[', '('])
                && !row.text.trim_start().starts_with(['}', ']', ')'])
                && !matches!(
                    row.kind,
                    OutlineLineType::MatchedLine
                        | OutlineLineType::ClosingBrace
                )
                // If a direct alternative is still outstanding, keep its
                // evidence visible so an optional refill cannot mask it.
                && !missing.iter().any(|name| super::direct::contains(&row.text, name))
                && ((row.kind != OutlineLineType::FunctionSignature && !header(source, n))
                    || inside_parameters(source, n));
        } else {
            if i > 0 {
                keep[i - 1] = true;
            }
            if i + 1 < rows.len() {
                keep[i + 1] = true;
            }
        }
    }
    for (flag, protect) in candidates.iter_mut().zip(keep) {
        *flag &= !protect;
    }
    let mut offset = 0;
    for run in candidates.chunk_by_mut(|a, b| a == b) {
        if run[0]
            && rows[offset..offset + run.len()]
                .iter()
                .filter(|r| !r.text.trim().is_empty())
                .count()
                < 4
        {
            run.fill(false);
        }
        offset += run.len();
    }
    candidates
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_multiline_owners_and_closing_delimiters() {
        let source = OutlineSource::new("Task.java", "public final class Task extends\n  Job {\n  Object details = make(\n      a,\n      b,\n      c,\n      d\n  );\n}\n");
        assert!(header(&source, 1));
        let rows: Vec<_> = source
            .lines
            .iter()
            .enumerate()
            .map(|(i, line)| OutlineRow {
                number: Some(i + 1),
                text: (*line).to_owned(),
                kind: OutlineLineType::NestedContext,
            })
            .collect();
        let spans: Spans = serde_json::from_str("[[1,9]]").unwrap();
        let hidden = mask(&rows, &source, &spans, &[]);
        assert_eq!(
            hidden,
            [false, false, false, true, true, true, true, false, false]
        );
    }

    #[test]
    fn retains_the_container_before_visible_fields() {
        let source = OutlineSource::new("report.js", "function report(issues) {\n  return {\n    response: {\n      code: 'error',\n    },\n    issues,\n  };\n}");
        let rows: Vec<_> = source
            .lines
            .iter()
            .enumerate()
            .map(|(i, line)| OutlineRow {
                number: Some(i + 1),
                text: (*line).to_owned(),
                kind: if i == 5 {
                    OutlineLineType::MatchedLine
                } else {
                    OutlineLineType::NestedContext
                },
            })
            .collect();
        let spans: Spans = serde_json::from_str("[[1,8]]").unwrap();
        let hidden = mask(&rows, &source, &spans, &[]);
        assert!(!hidden[1] && !hidden[2] && !hidden[5]);
    }
}

#[cfg(test)]
#[test]
fn fold_only_verified_single_line_parameters() {
    let src = OutlineSource::new("sample.py", "def send(\n    first,\n    second=(\n        one,\n        two,\n    ),\n    third=None,\n):\n    run()\n");
    assert!(inside_parameters(&src, 2));
    assert!(inside_parameters(&src, 7));
    for n in [1, 3, 4, 5, 6, 8, 9] {
        assert!(!inside_parameters(&src, n), "line {n}");
    }
}
