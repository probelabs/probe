//! A named type can hide the decision in its initializer, even when that
//! initializer has a generic name. Keep evidence local to the selected type.
use super::super::search_output::{compact_rows, is_guard};
use super::*;
use qualified::owner;
use support::{range, text};

pub(super) fn initializer(d: &Candidate) -> bool {
    !d.owner.is_empty()
        && !d.lexical_owner
        && d.signature.split_whitespace().next() != Some("static")
        && matches!(
            (d.kind.as_str(), d.name.as_str()),
            ("constructor_declaration", _)
                | ("function_definition", "__init__")
                | ("method_definition", "constructor")
        )
}

fn field_range(n: Node, body: Node, src: &str, names: &[&str]) -> Option<(usize, usize, usize)> {
    if !matches!(
        n.kind(),
        "assignment" | "assignment_expression" | "assignment_statement"
    ) {
        return None;
    }
    let left = n.child_by_field_name("left")?;
    let ("self" | "this", field) = text(left, src).rsplit_once('.')? else {
        return None;
    };
    let index = names.iter().position(|w| *w == field)?;
    let guard = std::iter::successors(n.parent(), |p| p.parent())
        .take_while(|p| *p != body)
        .find(|p| is_guard(p.kind()));
    if guard.is_none()
        && n.child_by_field_name("right")
            .is_some_and(|r| text(r, src) == field)
    {
        return None;
    }
    let (lo, hi) = range(guard.unwrap_or(n));
    (hi - lo < 14).then_some((index, lo, hi))
}

fn explicit_field(d: &Candidate, names: &[&str]) -> Option<String> {
    d.with_body(|body, src| {
        let mut fields = HashSet::new();
        let mut rows = HashSet::new();
        let mut pending = vec![body];
        while let Some(n) = pending.pop() {
            if super::super::search_output::is_function(n.kind())
                || n.kind().contains("comment")
                || n.kind().contains("string")
            {
                continue;
            }
            if let Some((index, lo, hi)) = field_range(n, body, src, names) {
                fields.insert(names[index]);
                rows.extend(lo..=hi);
            }
            pending.extend(n.named_children(&mut n.walk()));
        }
        if rows.len() > 14 || fields.len() < 2 && !fields.iter().any(|field| compound(field)) {
            return None;
        }
        // The first Python block row is a statement, while the opening
        // brace in a JS method can be on its own line after the signature.
        let mut header_end = d.lines.0 + d.signature.lines().count().checked_sub(1)?;
        if src.as_bytes().get(body.start_byte()) == Some(&b'{') {
            header_end = body.start_position().row + 1;
        }
        rows.extend(d.lines.0..=header_end);
        if rows.len() > 20 {
            return None;
        }
        Some(compact_rows(
            d.lines,
            d.code.lines().enumerate().filter_map(|(i, s)| {
                let row = d.lines.0 + i;
                rows.contains(&row).then_some((row, s))
            }),
        ))
    })
}

// Short initializers that transform an argument can be opaque without
// their first consumer. Include it only for a direct use of the stored
// field, or an implicit Python attribute read forwarding to the instance.
fn construction(d: &Candidate, intent: &Intent) -> Option<SearchResult> {
    d.with_body(|body, src| {
        let next = body.parent()?.next_named_sibling()?;
        let (lo, hi) = range(next);
        if next.has_error()
            || lo <= d.lines.1
            || lo - d.lines.1 > 3
            || hi - lo > 6
            || hi - d.lines.0 >= 28
            || !super::super::search_output::is_function(next.kind())
        {
            return None;
        }
        let mut fields = HashSet::new();
        let mut pending = vec![body];
        let mut conditional = false;
        while let Some(n) = pending.pop() {
            if super::super::search_output::is_function(n.kind()) {
                continue;
            }
            conditional |= is_guard(n.kind());
            if let (Some(lhs), Some(rhs)) = (
                n.child_by_field_name("left"),
                n.child_by_field_name("right"),
            ) {
                if matches!(lhs.kind(), "attribute" | "member_expression")
                    && matches!(rhs.kind(), "call" | "call_expression")
                    && text(lhs, src)
                        .rsplit_once('.')
                        .is_some_and(|(receiver, _)| matches!(receiver, "self" | "this"))
                {
                    fields.insert(text(lhs, src));
                }
            }
            pending.extend(n.named_children(&mut n.walk()));
        }
        let delegate = conditional
            && next
                .child_by_field_name("name")
                .is_some_and(|n| text(n, src) == "__getattr__");
        let mut used = false;
        pending.push(next.child_by_field_name("body")?);
        while let Some(n) = pending.pop() {
            if super::super::search_output::is_function(n.kind()) {
                continue;
            }
            if matches!(n.kind(), "attribute" | "member_expression")
                && (fields.contains(text(n, src))
                    || delegate
                        && text(n, src).starts_with("self.")
                        && n.parent()
                            .is_some_and(|p| p.child_by_field_name("function") == Some(n)))
            {
                used = true;
                break;
            }
            pending.extend(n.named_children(&mut n.walk()));
        }
        if !used {
            return None;
        }
        let mut hit = result(d, ContextRole::Related, intent);
        hit.lines.1 = hi;
        hit.code = src
            .get(wrapper(body.parent()?).start_byte()..next.end_byte())?
            .to_string();
        hit.symbol_signature = None;
        Some(hit)
    })
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
) {
    let [query] = options.queries else { return };
    let names: Vec<_> = query.split_whitespace().collect();
    let (Some(primary), Some(first)) = (docs.first(), out.first()) else {
        return;
    };
    if !(3..=10).contains(&names.len())
        || first.context_role != Some(ContextRole::Primary)
        || first.lines != primary.lines
        || Path::new(&first.file) != primary.path.as_path()
    {
        return;
    }
    for d in docs.iter().take(48).filter(|d| {
        d.eligible
            && !d.test
            && !d.ambiguous
            && initializer(d)
            && names.contains(&owner(d))
            && d.code.len() <= 3000
            && d.lines.1 - d.lines.0 < 48
    }) {
        if docs
            .iter()
            .filter(|other| initializer(other) && owner(other) == owner(d))
            .count()
            != 1
        {
            continue;
        }
        let old = out.iter().position(|h| {
            h.context_role == Some(ContextRole::Alternative)
                && h.lines.0 == d.lines.0
                && Path::new(&h.file) == d.path.as_path()
                && h.code.strip_suffix(" …") == Some(d.signature.as_str())
        });
        if old.is_none() && out.len() >= options.max_results.unwrap_or(usize::MAX) {
            continue;
        }
        let hit = if old.is_some() || d.path == primary.path && d.owner == primary.owner {
            explicit_field(d, &names).map(|code| {
                let mut hit = result(d, ContextRole::Related, intent);
                hit.code = code;
                hit
            })
        } else if first.code == primary.code
            && primary
                .direct
                .iter()
                .chain(&primary.imported)
                .any(|&i| !primary.calls[i].1 && primary.calls[i].0 == owner(d))
        {
            construction(d, intent)
        } else {
            None
        };
        let Some(hit) = hit else { continue };
        if hit.code.len() > 1600
            || out.iter().enumerate().any(|(i, h)| {
                Some(i) != old
                    && h.file == hit.file
                    && h.lines.0 <= hit.lines.1
                    && hit.lines.0 <= h.lines.1
            })
            || !fits_page(out, old, &hit.code, options)
        {
            continue;
        }
        if let Some(i) = old {
            out[i] = hit;
        } else {
            out.push(hit);
        }
        return;
    }
}
