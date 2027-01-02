//! Show how a directly named operation's result controls a nearby decision.
//! A bare mention, argument passed through another call, or coincidental
//! read elsewhere in the file does not constitute a use of that result.
use super::*;
use crate::search::search_output::{binding, early_exit_guard, is_guard, local_reads};
use related::commonjs::single;

fn decision(d: &Candidate, site: usize, target: &str, terms: &[String]) -> Option<(usize, usize)> {
    d.with_body(|body, src| {
        let (calls, _) = collect(body, src, false);
        let (call, _) = single(
            calls
                .into_iter()
                .filter(|(n, name)| *name == target && bare(*n) && range(*n).0 == site),
        )?;
        let (mut stmt, id) = paths::assigned(call, src)?;
        while let Some(parent) = stmt.parent().filter(|p| binding(*p).is_some()) {
            stmt = parent;
        }
        let block = stmt.parent()?;
        let mut ids = HashSet::from([id]);
        let mut guard = stmt.next_named_sibling()?;
        while let Some(lhs) = binding(guard) {
            if ids.len() > 3 || lhs.kind() != "identifier" || !ids.insert(text(lhs, src)) {
                return None;
            }
            let mut decl = guard;
            while matches!(
                decl.kind(),
                "variable_declaration" | "lexical_declaration" | "expression_statement"
            ) && decl.named_child_count() == 1
            {
                decl = decl.named_child(0)?;
            }
            let value = decl
                .child_by_field_name("value")
                .or_else(|| decl.child_by_field_name("right"))?;
            let object = value
                .child_by_field_name("object")
                .or_else(|| value.child_by_field_name("operand"))
                .or_else(|| value.child_by_field_name("value"))?;
            if !matches!(
                value.kind(),
                "member_expression" | "attribute" | "selector_expression" | "field_expression"
            ) || text(object, src) != id
            {
                return None;
            }
            guard = guard.next_named_sibling()?;
        }
        if !is_guard(guard.kind()) {
            return None;
        }
        let cond = guard_input(guard)?;
        let mut reads = HashSet::new();
        local_reads(cond, src.as_bytes(), &mut reads);
        if reads.is_disjoint(&ids) {
            return None;
        }
        let (mut lo, mut hi) = (range(stmt).0, range(guard).1);
        if block != body && block.kind() != "statement_list" {
            let parent = block.parent()?;
            let enclosing = guard_input(parent)?;
            if parent.child_by_field_name("consequence") != Some(block)
                || parent.parent()? != body
                || term_mask(text(enclosing, src), terms) & term_mask(text(cond, src), terms) == 0
            {
                return None;
            }
            lo = range(parent).0;
            hi = excerpt::last_statement(block)?;
        } else if early_exit_guard(guard) {
            // Adjacent exits can establish precedence when they operate on
            // the very same input. Never borrow unrelated checks.
            let mut args = HashSet::new();
            local_reads(
                call.child_by_field_name("arguments")?,
                src.as_bytes(),
                &mut args,
            );
            let linked = |n: &Node| {
                let mut uses = HashSet::new();
                if let Some(cond) = guard_input(*n) {
                    local_reads(cond, src.as_bytes(), &mut uses);
                }
                early_exit_guard(*n) && !uses.is_disjoint(&args)
            };
            if let Some(before) = stmt.prev_named_sibling().filter(|n| early_exit_guard(*n)) {
                if linked(&before) {
                    lo = range(before).0;
                }
                if let Some(input) = before.prev_named_sibling() {
                    if let Some(lhs) = binding(input) {
                        let mut needed = HashSet::new();
                        let mut sources = HashSet::new();
                        local_reads(guard_input(before)?, src.as_bytes(), &mut needed);
                        local_reads(input, src.as_bytes(), &mut sources);
                        if needed.contains(text(lhs, src)) && !sources.is_disjoint(&args) {
                            lo = range(input).0;
                        }
                    }
                }
            }
            if let Some(after) = guard.next_named_sibling().filter(linked) {
                hi = range(after).1;
            }
        } else {
            return None;
        }
        (lo <= site && site <= hi && hi - lo < 32).then_some((lo, hi))
    })
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions,
    allowed: &HashSet<PathBuf>,
) {
    let (Some(primary), Some(first)) = (docs.first(), out.first()) else {
        return;
    };
    let [query] = options.queries else { return };
    if !intent.question
        || first.lines != primary.lines
        || primary.path.as_path() != Path::new(&first.file)
        || primary.name.len() < 4
        || !query
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .any(|w| w == primary.name)
        || !paths::available(primary, allowed)
        || !primary.owner.is_empty()
        || out.len() >= options.max_results.unwrap_or(usize::MAX)
    {
        return;
    }
    let mut choices = Vec::new();
    for d in docs
        .iter()
        .skip(1)
        .take(32)
        .filter(|d| {
            d.path == primary.path
                && d.lines.1 - d.lines.0 < 240
                && paths::available(d, allowed)
                && d.code.contains(&primary.name)
        })
        .take(6)
    {
        if out
            .iter()
            .any(|h| h.file == first.file && h.lines.0 <= d.lines.1 && d.lines.0 <= h.lines.1)
        {
            continue;
        }
        let Some(i) = single(d.direct.iter().copied().filter(|&i| {
            let (name, member, _) = &d.calls[i];
            !*member && name == &primary.name
        })) else {
            continue;
        };
        if paths::local(d, i, docs, allowed).is_none_or(|t| t.lines != primary.lines) {
            continue;
        }
        if let Some((lo, hi)) = decision(d, d.lines.0 + d.calls[i].2, &primary.name, &intent.terms)
        {
            choices.push((d, lo, hi));
        }
    }
    let Some((d, lo, hi)) = single(choices.into_iter()) else {
        return;
    };
    let Some((src, tree)) = d.snapshot() else {
        return;
    };
    if tree.root_node().kind() == "program"
        && support::possible_writes(tree.root_node(), src)
            .0
            .contains(primary.name.as_str())
    {
        return;
    }
    if !navigation::readable(d, (lo, hi), options.allow_tests) {
        return;
    }
    let mut h = result(d, ContextRole::Related, intent);
    h.code = compact_rows(
        d.lines,
        d.code.lines().enumerate().filter_map(|(i, s)| {
            let n = i + d.lines.0;
            (i < d.header_lines || (lo..=hi).contains(&n)).then_some((n, s))
        }),
    );
    if h.code.len() <= 2000 && fits_page(out, None, &h.code, options) {
        roots::refresh_reads(out, std::slice::from_ref(&h));
        out.push(h);
    }
}
