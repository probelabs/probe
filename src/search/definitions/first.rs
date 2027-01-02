//! Complete local conditions on an initial behavior question. A second
//! definition with matching operations is evidence, never a resolved edge.
use super::super::search_output::{binding, compact_rows, is_function, prepared_lines};
use super::*;
use support::{range, text};

fn inspect(d: &Candidate, mut visit: impl FnMut(Node, &str)) -> Option<()> {
    d.with_body(|body, src| {
        let mut stack = vec![body];
        while let Some(n) = stack.pop() {
            if n.kind().contains("comment")
                || n.kind().contains("string")
                || (is_function(n.kind()) && n.kind() != "arrow_function")
            {
                continue;
            }
            visit(n, src);
            let mut cursor = n.walk();
            stack.extend(n.named_children(&mut cursor));
        }
        Some(())
    })
}

fn identifiers(n: Node, src: &str, name: &str) -> bool {
    let mut ids = HashSet::new();
    super::super::search_output::identifiers(n, src.as_bytes(), &mut ids);
    ids.contains(name)
}

fn excerpt(d: &Candidate, rows: &HashSet<usize>) -> String {
    compact_rows(
        d.lines,
        d.code
            .lines()
            .enumerate()
            .map(|(i, line)| (d.lines.0 + i, line))
            .filter(|(n, _)| rows.contains(n)),
    )
}

// A configuration copy may fall immediately after the visible initializer.
// A sentinel check may be the only branch referencing a literal local.
fn local(d: &Candidate, hit: &SearchResult, terms: &[String]) -> Option<String> {
    if !d.code.contains(" = ")
        || (hit.matched_lines.is_none() && !hit.code.contains(" omitted ..."))
    {
        return None;
    }
    let mut extra = HashSet::new();
    let mut locals = Vec::new();
    let _ = inspect(d, |n, src| {
        let (lo, hi) = range(n);
        if lo == hi
            && matches!(
                n.kind(),
                "assignment_statement" | "assignment" | "assignment_expression"
            )
        {
            let Some((left, right)) = text(n, src).split_once(" = ") else {
                return;
            };
            let (Some((owner, field)), Some((base, other))) =
                (left.rsplit_once('.'), right.rsplit_once('.'))
            else {
                return;
            };
            if base.strip_prefix(owner).is_some_and(|t| t.starts_with('.'))
                && field.eq_ignore_ascii_case(other)
                && compound(field)
                && term_mask(field, terms).count_ones() >= 2
            {
                extra.insert(lo);
            }
        }
        if lo == hi
            && lo <= d.lines.0 + 8
            && matches!(
                n.kind(),
                "const_spec" | "variable_declarator" | "let_declaration"
            )
        {
            if let Some(id) = binding(n) {
                if text(n, src).contains(" = \"") {
                    locals.push((lo, text(id, src).to_owned()));
                }
            }
        }
    });
    if !locals.is_empty() {
        let _ = inspect(d, |n, src| {
            let (lo, hi) = range(n);
            if !matches!(n.kind(), "if_statement" | "if_expression") || hi - lo > 3 {
                return;
            }
            if let (Some(cond), Some(body)) = (
                n.child_by_field_name("condition"),
                n.child_by_field_name("consequence"),
            ) {
                if !text(body, src).contains("return ") {
                    return;
                }
                for (start, id) in &locals {
                    if *start < lo && lo - *start <= 7 && identifiers(cond, src, id) {
                        extra.insert(*start);
                        extra.extend(lo..=hi);
                    }
                }
            }
        });
    }
    if extra.is_empty()
        || extra.len() > 6
        || d.code
            .lines()
            .enumerate()
            .filter(|(i, _)| extra.contains(&(d.lines.0 + i)))
            .map(|(_, s)| s.len())
            .sum::<usize>()
            > 512
    {
        return None;
    }
    // Freeze the original outline first. Re-anchoring can evict source
    // already chosen by the dependency pass.
    let mut old = hit.clone();
    if old.matched_lines.is_some() {
        old.code = super::super::search_output::compact_outline(hit, true);
        old.matched_lines = None;
    }
    let before: HashSet<_> = prepared_lines(&old).filter_map(|(n, _)| n).collect();
    if extra.is_subset(&before) {
        return None;
    }
    extra.extend(before);
    let code = excerpt(d, &extra);
    if code.len() <= old.code.len() + 512
        && count_block_tokens(&code) <= count_block_tokens(&old.code) + 120
    {
        Some(code)
    } else {
        None
    }
}

// A short conditional can coordinate two selected operations, or test a
// just-assigned value and replace it with a fallback on the same target.
fn guarded(
    n: Node,
    src: &str,
    visible: &HashSet<&str>,
    terms: &[String],
) -> Option<(usize, usize)> {
    if !matches!(n.kind(), "if_statement" | "if_expression") {
        return None;
    }
    let cond = n.child_by_field_name("condition")?;
    let body = n.child_by_field_name("consequence")?;
    let (mut lo, hi) = (range(n).0, range(body).1);
    let mut mask = term_mask(text(cond, src), terms);
    if hi - lo > 5 || mask == 0 {
        return None;
    }
    let mut calls = HashSet::new();
    let mut stack = vec![body];
    while let Some(child) = stack.pop() {
        if is_function(child.kind()) {
            continue;
        }
        if let Some(target) = child
            .child_by_field_name("function")
            .filter(|_| matches!(child.kind(), "call" | "call_expression"))
        {
            let name = text(target, src).rsplit('.').next()?;
            if visible.contains(name) && term_mask(name, terms) != 0 {
                calls.insert(name);
                mask |= term_mask(name, terms);
            }
        }
        let mut cursor = child.walk();
        stack.extend(child.named_children(&mut cursor));
    }
    if mask.count_ones() < 2 || calls.is_empty() {
        return None;
    }
    if calls.len() == 1 {
        let prior = n.prev_named_sibling()?;
        let lhs = text(binding(prior)?, src);
        let write = binding(body.named_child(0)?)?;
        if text(write, src) != lhs
            || !text(cond, src)
                .strip_prefix(lhs)
                .is_some_and(|s| s.starts_with(char::is_whitespace))
            || lo - range(prior).0 > 3
        {
            return None;
        }
        lo = range(prior).0;
    }
    Some((lo, hi))
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
) {
    let terms = &intent.terms;
    if out.is_empty() || terms.len() < 3 || out.len() >= options.max_results.unwrap_or(usize::MAX) {
        return;
    }
    let mut visible = HashSet::new();
    let mut forwarded = Vec::new();
    let candidates = || {
        docs.iter()
            .take(20)
            .filter(|d| d.eligible && !d.test && !d.ambiguous && d.code.len() <= 24000)
    };
    let mut restored = 0;
    for d in candidates() {
        let Some(index) = out.iter().position(|r| {
            r.lines == d.lines
                && Path::new(&r.file) == d.path.as_path()
                && r.context_role != Some(ContextRole::Alternative)
        }) else {
            continue;
        };
        if restored < 2 {
            if let Some(code) =
                local(d, &out[index], terms).filter(|s| fits_page(out, Some(index), s, options))
            {
                out[index].code = code;
                out[index].matched_lines = None;
                restored += 1;
            }
        }
        let hit = &out[index];
        if compound(&d.name) && term_mask(&d.name, terms) != 0 && hit.code.contains(&d.name) {
            visible.insert(d.name.as_str());
        }
        if hit.matched_lines.is_none() && hit.code.contains(" if ") && hit.code.contains(" else ") {
            let shown: HashSet<_> = prepared_lines(hit).filter_map(|(n, _)| n).collect();
            let _ = inspect(d, |n, src| {
                if n.kind() != "keyword_argument" || !shown.contains(&range(n).0) {
                    return;
                }
                let (Some(key), Some(val)) = (
                    n.child_by_field_name("name"),
                    n.child_by_field_name("value"),
                ) else {
                    return;
                };
                let name = text(key, src);
                if val.kind() != "conditional_expression"
                    || term_mask(name, terms) == 0
                    || !identifiers(val, src, name)
                {
                    return;
                }
                if let Some(target) = n
                    .parent()
                    .and_then(|p| p.parent())
                    .and_then(|c| c.child_by_field_name("function"))
                {
                    let Some((module, _)) = text(target, src).split_once('.') else {
                        return;
                    };
                    let root = std::iter::successors(Some(target), |p| p.parent())
                        .last()
                        .unwrap();
                    if shown.contains(&range(target).0)
                        && support::module_bindings(root, src).get(module)
                            == Some(&support::Binding::Import)
                    {
                        forwarded.push((
                            text(target, src).to_owned(),
                            name.to_owned(),
                            d.path.parent(),
                        ));
                    }
                }
            });
        }
    }
    let mut checks = 0;
    for d in candidates() {
        if out.iter().any(|r| {
            Path::new(&r.file) == d.path.as_path()
                && r.lines.0 <= d.lines.1
                && d.lines.0 <= r.lines.1
        }) {
            continue;
        }
        let key = forwarded.iter().find(|(name, key, parent)| {
            *parent == d.path.parent()
                && name.rsplit_once('.').is_some_and(|(owner, f)| {
                    f == d.name && d.path.file_stem().and_then(|s| s.to_str()) == Some(owner)
                })
                && d.signature
                    .split(|c: char| !c.is_alphanumeric() && c != '_')
                    .any(|s| s == key)
                && docs.iter().filter(|x| x.name == d.name).count() == 1
        });
        if key.is_none() && !visible.iter().any(|name| d.code.contains(*name)) {
            continue;
        }
        checks += 1;
        if checks > 5 {
            break;
        }
        let mut rows = HashSet::new();
        let mut aliases = HashSet::new();
        let _ = inspect(d, |n, src| {
            if rows.is_empty() {
                if let Some((start, end)) = guarded(n, src, &visible, terms) {
                    rows.extend(start..=end);
                }
            }
            let Some((_, word, _)) = key else { return };
            if n.kind() == "assignment"
                && n.child_by_field_name("right")
                    .is_some_and(|v| v.kind() == "comparison_operator" && identifiers(v, src, word))
            {
                if let Some(id) = binding(n) {
                    aliases.insert(text(id, src).to_owned());
                    rows.insert(range(n).0);
                }
            }
        });
        if !aliases.is_empty() {
            let _ = inspect(d, |n, src| {
                let (lo, hi) = range(n);
                if hi - lo <= 3
                    && matches!(n.kind(), "assignment" | "if_statement")
                    && aliases.iter().any(|id| identifiers(n, src, id))
                {
                    rows.extend(lo..=hi);
                }
            });
        }
        if rows.len() < 2 || rows.len() > 10 {
            continue;
        }
        rows.insert(d.lines.0);
        let mut hit = result(d, ContextRole::Related, intent);
        hit.code = excerpt(d, &rows);
        if hit.code.len() <= 1200
            && count_block_tokens(&hit.code) <= 256
            && fits_page(out, None, &hit.code, options)
        {
            out.push(hit);
            return;
        }
    }
}
