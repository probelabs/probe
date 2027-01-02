//! Find an implementation that uses several requested identifiers together.
//! This is independent source evidence, not a resolved edge.
use super::*;
#[path = "window_context.rs"]
mod window_context;

// A mapping is local to one expression. Do not combine two separate
// assignments sharing a source row or unrelated call arguments. A method
// on a field may spell its receiver with the type's initial lowercased.
fn mapping(n: Node<'_>, src: &str, names: &[&str], strong: u16) -> bool {
    let pair = || {
        let left = n.child_by_field_name("left")?;
        let right = n.child_by_field_name("right")?;
        let key = |node| {
            let id = support::text(node, src).rsplit('.').next()?;
            names
                .iter()
                .enumerate()
                .find(|(i, w)| strong & (1 << i) != 0 && **w == id)
                .map(|(i, _)| i)
        };
        if let (Some(a), Some(b)) = (key(left), key(right)) {
            return Some(a != b);
        }
        let call = right.child_by_field_name("function")?;
        let method = key(call)?;
        let object = call
            .child_by_field_name("object")
            .or_else(|| call.child_by_field_name("operand"))?;
        let receiver = support::text(object, src).rsplit('.').next()?;
        Some(names.iter().enumerate().any(|(i, w)| {
            i != method && strong & (1 << i) != 0 && w.eq_ignore_ascii_case(receiver)
        }))
    };
    pair() == Some(true)
}

// Pre-filter cheaply before inspecting syntax. Never count a comment,
// docstring or a separate nested definition as a second operation.
fn window(
    d: &Candidate,
    names: &[&str],
    strong: u16,
    mapping_only: bool,
) -> Option<(usize, usize, usize)> {
    d.with_body(|body, src| {
        let mut masks = vec![0u16; d.lines.1 - d.lines.0 + 1];
        let mut guards = vec![false; masks.len()];
        let mut mapped = None;
        let mut stack = vec![body];
        while let Some(n) = stack.pop() {
            if super::super::search_output::is_function(n.kind())
                || n.kind().contains("comment")
                || n.kind().contains("string")
            {
                continue;
            }
            let row = (n.start_position().row + 1).checked_sub(d.lines.0)?;
            if super::super::search_output::is_guard(n.kind())
                || matches!(n.kind(), "expression_case" | "switch_case" | "match_arm")
            {
                *guards.get_mut(row)? = true;
            }
            if n.child_count() == 0 {
                let term = support::text(n, src);
                let index = names.iter().position(|&w| w == term);
                if let Some(i) = index {
                    *masks.get_mut(row)? |= 1 << i;
                }
            } else {
                if matches!(
                    n.kind(),
                    "assignment" | "assignment_expression" | "assignment_statement"
                ) && n.start_position().row == n.end_position().row
                    && mapping(n, src, names, strong)
                {
                    mapped = Some((1, row, row + 1));
                }
                let mut cursor = n.walk();
                stack.extend(n.named_children(&mut cursor));
            }
        }
        if mapping_only {
            return mapped;
        }
        let declaration = names
            .iter()
            .position(|name| *name == d.name)
            .map_or(0, |i| 1 << i);
        let mut best = None;
        for (i, &mask) in masks.iter().enumerate() {
            if mask == 0 {
                continue;
            }
            let span = &masks[i..(i + 12).min(masks.len())];
            // An exact operation name plus two distinct terms on the same
            // branch header is sufficient even without a second compound.
            let matched_name = if (mask & !declaration).count_ones() >= 2 && guards[i] {
                declaration
            } else {
                0
            };
            let all = span.iter().fold(matched_name, |m, v| m | v);
            let count = all.count_ones();
            let specific = (all & strong).count_ones();
            let together = span.iter().any(|m| (m & strong).count_ones() >= 2);
            if specific < 2 || count < 3 && !together {
                continue;
            }
            // Two names in an initializer or in a sequence of unrelated
            // calls are weak evidence without nearby control flow.
            if specific < 3 && !guards[i.saturating_sub(1)..i + span.len()].contains(&true) {
                continue;
            }
            let score = (count * 4 + specific + u32::from(together)) as usize;
            if best.is_none_or(|(s, _)| score > s) {
                best = Some((
                    score,
                    i.saturating_sub(2).min(masks.len().saturating_sub(16)),
                ));
            }
        }
        best.map(|(score, start)| (score, start, start + 16))
            .or(mapped)
    })
}

pub(super) fn overlap(d: &Candidate, out: &[SearchResult]) -> bool {
    out.iter().any(|r| {
        Path::new(&r.file) == d.path.as_path() && r.lines.0 <= d.lines.1 && d.lines.0 <= r.lines.1
    })
}

pub(super) fn find(
    out: &[SearchResult],
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
) -> Vec<SearchResult> {
    let [query] = options.queries else {
        return Vec::new();
    };
    let words: Vec<_> = query.split_whitespace().collect();
    if !(3..=12).contains(&words.len()) {
        return Vec::new();
    }
    let mut names = Vec::new();
    let mut strong = 0u16;
    for word in words {
        if names.contains(&word) || word.len() < 3 {
            continue;
        }
        if compound(word) {
            strong |= 1 << names.len();
        }
        names.push(word);
    }
    if strong == 0 {
        return Vec::new();
    }
    // Exact declarations have priority when a query names a type and
    // method, or several operations from one module or type.
    let exact: Vec<_> = docs
        .iter()
        .take(8)
        .filter(|d| !d.test && d.eligible && !d.ambiguous && names.contains(&d.name.as_str()))
        .collect();
    // Two requested methods on the same type can implement complementary
    // operations. Require independent evidence in both bodies before
    // admitting common, unqualified names.
    if strong.count_ones() == 1 {
        for (i, left) in exact.iter().enumerate() {
            if left.owner.is_empty() || overlap(left, out) || !left.linkable {
                continue;
            }
            for right in &exact[i + 1..] {
                if right.name == left.name
                    || right.owner != left.owner
                    || right.path != left.path
                    || !right.linkable
                    || overlap(right, out)
                    || (left.lines.1 - left.lines.0) + (right.lines.1 - right.lines.0) >= 31
                    || left.code.len() + right.code.len() > 2400
                {
                    continue;
                }
                if left.direct.iter().any(|&a| {
                    let (name, member, _) = &left.calls[a];
                    *member
                        && name.len() >= 4
                        && right
                            .direct
                            .iter()
                            .any(|&b| right.calls[b].1 && right.calls[b].0 == *name)
                }) {
                    return vec![
                        result(left, ContextRole::Related, intent),
                        result(right, ContextRole::Related, intent),
                    ];
                }
            }
        }
        // With only one compound term the exact owner must be
        // explicit and one of its operations must already be shown.
        if !exact
            .iter()
            .any(|d| names.contains(&qualified::owner(d)) && overlap(d, out))
        {
            return Vec::new();
        }
    }
    let mut group: Vec<&Candidate> = Vec::new();
    let mut remaining = 24;
    for &d in &exact {
        let height = d.lines.1 - d.lines.0 + 1;
        if !exact.iter().any(|other| other.name != d.name)
            || !(3..=remaining).contains(&height)
            || d.code.len() > 2400
            || overlap(d, out)
            || group.first().is_some_and(|first| {
                first.path != d.path
                    || first.owner != d.owner
                    || first.name == d.name
                    || (first.lines.0 <= d.lines.1 && d.lines.0 <= first.lines.1)
            })
        {
            continue;
        }
        // Require a qualified use or an already selected member of
        // the explicitly named owner. This does not prove a call.
        // For unqualified methods require two missing sibling operations.
        let qualified = names.contains(&qualified::owner(d)) && {
            let call = format!("{}.{}(", d.owner, d.name);
            out.iter().any(|h| {
                h.code.contains(&call)
                    || (Path::new(&h.file) == d.path.as_path()
                        && h.parent_context.as_ref().is_some_and(|parents| {
                            parents
                                .iter()
                                .any(|ctx| ctx.node_type == "owner" && ctx.context_line == d.owner)
                        }))
            })
        };
        let sibling = compound(&d.name)
            && exact.iter().any(|other| {
                other.name != d.name
                    && other.owner == d.owner
                    && other.path == d.path
                    && compound(&other.name)
                    && (d.owner.is_empty() || !overlap(other, out))
            });
        if !qualified && (strong.count_ones() < 2 || height < 4 || !sibling) {
            continue;
        }
        group.push(d);
        remaining -= height;
        if strong.count_ones() == 1 || group.len() == 2 {
            break;
        }
    }
    let mut selected: Vec<_> = group
        .into_iter()
        .map(|d| result(d, ContextRole::Related, intent))
        .collect();
    if strong.count_ones() < 2 {
        return selected;
    }
    let mut best = None;
    for (rank, d) in docs
        .iter()
        .enumerate()
        .skip(1)
        .take(47)
        .filter(|(_, d)| {
            !d.test
                && !d.ambiguous
                && d.eligible
                && d.code.len() <= 16384
                && d.lines.1 - d.lines.0 < 240
                && !overlap(d, out)
                && !overlap(d, &selected)
                && names
                    .iter()
                    .enumerate()
                    .filter(|(i, w)| strong & (1 << i) != 0 && d.code.contains(**w))
                    .take(2)
                    .count()
                    == 2
        })
        .take(4)
    {
        let Some((score, start, end)) =
            window(d, &names, strong, rank > 24 || !selected.is_empty())
        else {
            continue;
        };
        if best.as_ref().is_some_and(|(s, _)| *s >= score) {
            continue;
        }
        let mut hit = result(d, ContextRole::Related, intent);
        if d.lines.1 - d.lines.0 >= 16 || end - start == 1 {
            hit.code = super::super::search_output::compact_rows(
                d.lines,
                d.code
                    .lines()
                    .enumerate()
                    .filter(|(i, _)| *i == 0 || (start..end).contains(i))
                    .map(|(i, line)| (d.lines.0 + i, line)),
            );
        }
        if hit.code.len() > 1800 {
            continue;
        }
        if end - start > 1
            && !options.no_merge
            && options.max_tokens.is_none_or(|n| n >= 2000)
            && options.max_bytes.is_none()
        {
            if let Some(code) = window_context::expand(d, &names, start, end, options.allow_tests) {
                let mut other = out.to_vec();
                other.extend_from_slice(&selected);
                if fits_page(&other, None, &code, options) {
                    hit.code = code;
                }
            }
        }
        best = Some((score, hit));
    }
    selected.extend(best.map(|(_, hit)| hit));
    selected
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_single_field_mapping_or_member_chain_qualifies() {
        for (input, expected) in [
            ("state.readFlag = config.ReadFlag", true),
            ("state.readFlag = x; other = config.ReadFlag", false),
            ("a = reader.readFlag(config.ReadFlag)", false),
            ("a = this.readFlag.ReadFlag()", true),
            ("state.readFlag = 'config.ReadFlag'", false),
        ] {
            let src = format!("function copy() {{ {input}; }}");
            let tree = get_or_parse_tree_pooled("copy.js", &src, "js").unwrap();
            let mut stack = vec![tree.root_node()];
            let mut matched = false;
            while let Some(node) = stack.pop() {
                if node.kind() == "assignment_expression" {
                    matched |= mapping(node, &src, &["readFlag", "ReadFlag"], 3);
                }
                let mut cursor = node.walk();
                stack.extend(node.named_children(&mut cursor));
            }
            assert_eq!(matched, expected, "{input}");
        }
    }
}
