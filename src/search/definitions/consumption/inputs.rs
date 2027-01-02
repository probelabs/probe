//! A guarded transformation can be meaningless without the expression
//! producing its input. Preserve the adjacent assignment and, when both
//! statements depend on the same guard, its local default.
use super::*;

pub(super) fn guarded(d: &Candidate, lo: usize, hi: usize) -> Option<Vec<usize>> {
    if lo != hi || d.lines.1 - d.lines.0 < 12 {
        return None;
    }
    d.with_body(|body, src| {
        let row = d.code.lines().nth(lo.checked_sub(d.lines.0)?)?;
        let point = tree_sitter::Point::new(lo - 1, row.len() - row.trim_start().len());
        let leaf = body.named_descendant_for_point_range(point, point)?;
        let stmt = std::iter::successors(Some(leaf), |p| p.parent())
            .take_while(|p| *p != body && range(*p) == (lo, hi))
            .last()?;
        let lhs = destination(stmt)?;
        let mut pending = vec![stmt];
        while let Some(n) = pending.pop() {
            if matches!(n.kind(), "conditional_expression" | "ternary_expression") {
                return inputs(d, stmt, src, text(lhs, src));
            }
            pending.extend(related::commonjs::named(n));
        }
        None
    })
}

fn inputs(d: &Candidate, stmt: Node, src: &str, output: &str) -> Option<Vec<usize>> {
    let prev = stmt.prev_named_sibling()?;
    let name = destination(prev)?;
    let (lo, hi) = range(prev);
    if name.kind() != "identifier"
        || text(name, src) == output
        || hi + 1 != range(stmt).0
        || hi - lo > 2
        || !isolated(prev, src)
        || !reads_value(stmt, src, text(name, src))
        || !navigation::readable(d, (lo, hi), false)
    {
        return None;
    }
    let mut rows = (lo..=hi).collect::<Vec<_>>();
    let mut used = HashSet::new();
    let mut inputs = HashSet::new();
    local_reads(stmt, src.as_bytes(), &mut used);
    local_reads(prev, src.as_bytes(), &mut inputs);
    used.retain(|name| inputs.contains(name));
    // Stop tracking each name independently at the closest possible
    // write. Never move a default past a later conditional reassignment.
    for item in
        std::iter::successors(prev.prev_named_sibling(), |n| n.prev_named_sibling()).take(24)
    {
        let (start, end) = range(item);
        if used.is_empty() || lo - start > 40 {
            break;
        }
        if end - start <= 2
            && default_key(item, src).is_some_and(|key| used.contains(key))
            && isolated(item, src)
            && navigation::readable(d, (start, end), false)
        {
            rows.extend(start..=end);
            break;
        }
        used.retain(|key| !invalidates(item, src, key));
    }
    Some(rows)
}

// A declaration in the branch may introduce a different local. Only an
// assignment to the tested name can supply its default outside the branch.
fn default_key<'a>(item: Node, src: &'a str) -> Option<&'a str> {
    if item.kind() != "if_statement"
        || item.child_by_field_name("alternative").is_some()
        || item.child_by_field_name("initializer").is_some()
    {
        return None;
    }
    let write = crate::search::search_output::statement(consequent(item)?);
    if !matches!(
        write.kind(),
        "assignment" | "assignment_expression" | "assignment_statement"
    ) {
        return None;
    }
    let target = destination(write)?;
    let key = text(target, src);
    let test = item.child_by_field_name("condition")?;
    (target.kind() == "identifier" && reads_value(test, src, key)).then_some(key)
}
