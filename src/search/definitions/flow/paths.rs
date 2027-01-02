//! Look for an unnamed operation between two requested declarations.
//! Require an actual local invocation into the middle. The second call
//! may be dynamic, so show source as related, never assert its dispatch.
use super::*;
use crate::search::search_output::{binding, compact_caller, guard_input, identifiers, is_guard};
use related::commonjs::single;

// A nested call is not itself the value assigned to the local.
pub(super) fn assigned<'t, 's>(call: Node<'t>, src: &'s str) -> Option<(Node<'t>, &'s str)> {
    let mut assignment = call.parent()?;
    if assignment.kind() == "expression_list" && assignment.named_child_count() == 1 {
        assignment = assignment.parent()?;
    }
    let lhs = binding(assignment)?;
    let id = text(lhs, src);
    (lhs.end_byte() <= call.start_byte() && pair::operand(id)).then_some((assignment, id))
}

// A binding introduced by a call can decide the following branch. Keep
// that branch together when the compacted view would show only the call.
fn decision(d: &Candidate, site: usize) -> Option<(usize, usize)> {
    d.with_body(|body, src| {
        let (calls, _) = collect(body, src, false);
        let (call, _) = single(calls.into_iter().filter(|(n, _)| range(*n).0 == site))?;
        let (mut stmt, id) = assigned(call, src)?;
        while let Some(parent) = stmt.parent().filter(|p| binding(*p).is_some()) {
            stmt = parent;
        }
        for stmt in
            std::iter::successors(stmt.next_named_sibling(), |n| n.next_named_sibling()).take(6)
        {
            if let Some(lhs) = binding(stmt) {
                if text(lhs, src) == id {
                    return None;
                }
                continue;
            }
            if stmt.is_extra() {
                continue;
            }
            if !is_guard(stmt.kind()) {
                return None;
            }
            let mut inputs = HashSet::new();
            identifiers(guard_input(stmt)?, src.as_bytes(), &mut inputs);
            let (lo, hi) = range(stmt);
            return (inputs.contains(id) && hi - lo <= 10 && hi - site <= 18).then_some((site, hi));
        }
        None
    })
}

pub(super) fn available(d: &Candidate, allowed: &HashSet<PathBuf>) -> bool {
    !d.test
        && d.eligible
        && !d.lexical_owner
        && evidence::linkable(d)
        && d.code.len() <= 32768
        && allowed.contains(d.path.as_ref())
}

pub(super) fn local<'a>(
    caller: &Candidate,
    site: usize,
    docs: &'a [Candidate],
    allowed: &HashSet<PathBuf>,
) -> Option<&'a Candidate> {
    let (name, member, _) = &caller.calls[site];
    let d = single(docs.iter().take(96).filter(|d| {
        d.path == caller.path
            && d.name == *name
            && available(d, allowed)
            && evidence::invocation(caller, d, site, *member)
            && caller.same_scope(d)
    }))?;
    let (src, tree) = caller.snapshot()?;
    if d.owner.is_empty() && support::uncertain_callable(tree.root_node(), src, &d.name) {
        return None;
    }
    Some(d)
}

fn rendered(out: &[SearchResult], d: &Candidate) -> Option<usize> {
    out.iter().position(|h| {
        d.lines == h.lines
            && Path::new(&h.file) == d.path.as_path()
            && matches!(
                h.context_role,
                Some(
                    ContextRole::Primary
                        | ContextRole::Support
                        | ContextRole::Related
                        | ContextRole::Focused
                )
            )
    })
}

// Keep the call and its inputs when the middle operation itself needs
// compaction. Removing a docstring can be enough for a short method.
fn view(d: &Candidate, intent: &Intent, site: usize) -> Option<SearchResult> {
    let mut hit = result(d, ContextRole::Support, intent);
    regions::fold(&mut hit, d);
    if hit.code.lines().count() > FULL_LINES || hit.code.len() > FULL_BYTES {
        hit.matched_lines = Some(vec![site - d.lines.0]);
        hit.context_role = Some(ContextRole::Focused);
        hit.code = compact_caller(&hit, 42, 3000)?;
        hit.matched_lines = None;
        if let Some((lo, hi)) = decision(d, site) {
            let mut rows = within::visible(&hit, d)?;
            rows.extend(lo..=hi);
            hit.code = compact_rows(
                d.lines,
                d.code.lines().enumerate().filter_map(|(i, l)| {
                    let n = d.lines.0 + i;
                    rows.contains(&n).then_some((n, l))
                }),
            );
        }
    }
    if !within::visible(&hit, d)?.contains(&site) {
        return None;
    }
    hit.context_role = Some(ContextRole::Related);
    Some(hit)
}

fn visible_call(a: &Candidate, b: &Candidate, shown: &HashSet<usize>) -> bool {
    a.path == b.path
        && a.direct.iter().any(|&i| {
            let (name, member, at) = &a.calls[i];
            name == &b.name
                && shown.contains(&(a.lines.0 + at))
                && evidence::invocation(a, b, i, *member)
        })
        && a.same_scope(b)
}

pub(super) fn connect(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions,
    allowed: &HashSet<PathBuf>,
    names: &[&str],
) {
    let anchors: Vec<_> = docs
        .iter()
        .take(96)
        .filter(|d| names.contains(&d.name.as_str()) && available(d, allowed))
        .filter_map(|d| Some((d, rendered(out, d)?)))
        .collect();
    if !anchors.is_empty() && fragment(out, docs, &anchors, names, intent, options, allowed) {
        return;
    }
    if anchors.len() < 2 {
        return;
    }
    for &(a, index) in &anchors {
        let Some(shown) = within::visible(&out[index], a) else {
            continue;
        };
        for &site in a.direct.iter().take(48) {
            let (name, _, offset) = &a.calls[site];
            if names.contains(&name.as_str()) || !shown.contains(&(a.lines.0 + offset)) {
                continue;
            }
            let Some(b) = local(a, site, docs, allowed) else {
                continue;
            };
            let mut overlaps = out.iter().enumerate().filter(|(_, h)| {
                Path::new(&h.file) == b.path.as_path()
                    && h.lines.0 <= b.lines.1
                    && h.lines.1 >= b.lines.0
            });
            let replace = match overlaps.next() {
                Some((i, h))
                    if h.context_role == Some(ContextRole::Alternative)
                        && h.lines.0 == b.lines.0
                        && h.code == format!("{} …", b.signature)
                        && overlaps.next().is_none() =>
                {
                    Some(i)
                }
                Some(_) => continue,
                None if out.len() >= options.max_results.unwrap_or(usize::MAX) => continue,
                None => None,
            };
            let Some(row) = b.with_body(|body, src| {
                if !related::unconditional(&b.path, body.parent()?, src) {
                    return None;
                }
                collect(body, src, false)
                    .0
                    .into_iter()
                    .filter(|&(call, n)| {
                        let Some(&(c, _)) = single(
                            anchors
                                .iter()
                                .filter(|(c, _)| c.name != a.name && c.name == n),
                        ) else {
                            return false;
                        };
                        // The caller already demonstrates this connection.
                        // A second route can describe an unrelated branch.
                        if visible_call(a, c, &shown) {
                            return false;
                        }
                        if c.path == b.path {
                            return b.direct.iter().any(|&j| {
                                let (target, member, offset) = &b.calls[j];
                                target == n
                                    && b.lines.0 + offset == range(call).0
                                    && evidence::invocation(b, c, j, *member)
                                    && b.same_scope(c)
                            });
                        }
                        // A dynamic receiver can select a factory in another file.
                        // Keep only the matching call as context, never an edge.
                        c.owner.is_empty()
                            && pair::distinctive(n)
                            && call
                                .child_by_field_name("function")
                                .and_then(|f| f.child_by_field_name("object"))
                                .is_some_and(|o| {
                                    o.kind() == "identifier"
                                        && !matches!(text(o, src), "self" | "this" | "super")
                                })
                    })
                    .map(|(n, _)| range(n).0)
                    .min()
            }) else {
                continue;
            };
            let Some(hit) = view(b, intent, row) else {
                continue;
            };
            if count_block_tokens(&hit.code) > 550 || !fits_page(out, replace, &hit.code, options) {
                continue;
            }
            roots::refresh_reads(out, std::slice::from_ref(&hit));
            if let Some(i) = replace {
                out[i] = hit
            } else {
                out.push(hit)
            }
            return;
        }
    }
}

// An entry can be represented by just a signature and a few scattered
// statements. Recover its missing call into a visible intermediate and
// the next use of the result. Never expand a callback body here.
fn fragment(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    anchors: &[(&Candidate, usize)],
    names: &[&str],
    intent: &Intent,
    options: &SearchOptions,
    allowed: &HashSet<PathBuf>,
) -> bool {
    if out.len() >= options.max_results.unwrap_or(usize::MAX) {
        return false;
    }
    for a in docs
        .iter()
        .take(48)
        .filter(|d| names.contains(&d.name.as_str()) && available(d, allowed))
    {
        if !out.iter().any(|h| {
            h.lines.0 == a.lines.0
                && h.lines.1 < a.lines.1
                && Path::new(&h.file) == a.path.as_path()
                && h.context_role == Some(ContextRole::Support)
        }) {
            continue;
        }
        for &i in a.direct.iter().take(48) {
            let (name, _, offset) = &a.calls[i];
            let Some(b) = local(a, i, docs, allowed) else {
                continue;
            };
            let Some(index) = rendered(out, b) else {
                continue;
            };
            let Some(shown) = within::visible(&out[index], b) else {
                continue;
            };
            if !anchors
                .iter()
                .any(|(c, _)| c.name != a.name && visible_call(b, c, &shown))
            {
                continue;
            }
            let site = a.lines.0 + offset;
            let Some((lo, hi)) = consumer(a, name, site) else {
                continue;
            };
            if out.iter().any(|h| {
                Path::new(&h.file) == a.path.as_path() && h.lines.0 <= hi && h.lines.1 >= lo
            }) || !navigation::readable(a, (lo, hi), false)
            {
                continue;
            }
            let mut hit = result(a, ContextRole::Related, intent);
            hit.lines = (lo, hi);
            hit.code = a
                .code
                .lines()
                .skip(lo - a.lines.0)
                .take(hi - lo + 1)
                .collect::<Vec<_>>()
                .join("\n");
            if count_block_tokens(&hit.code) > 400 || !fits_page(out, None, &hit.code, options) {
                continue;
            }
            roots::refresh_reads(out, std::slice::from_ref(&hit));
            out.push(hit);
            return true;
        }
    }
    false
}

// Stop at the argument, even when a callback follows it. If the local
// could have been rebound in the interval, do not join the two sites.
fn consumer(a: &Candidate, name: &str, site: usize) -> Option<(usize, usize)> {
    a.with_body(|body, src| {
        let (calls, _) = collect(body, src, false);
        let &(call, _) = single(
            calls
                .iter()
                .filter(|(c, n)| *n == name && range(*c).0 == site),
        )?;
        let (stmt, id) = assigned(call, src)?;
        let arg = calls
            .iter()
            .filter(|(c, _)| c.start_byte() >= call.end_byte())
            .filter_map(|(c, _)| {
                named(c.child_by_field_name("arguments")?)
                    .find(|arg| arg.kind() == "identifier" && text(*arg, src) == id)
            })
            .min_by_key(|n| n.start_byte())?;
        let last = range(arg).1;
        if last - site > 30 {
            return None;
        }
        if !same_local(body, stmt, arg, id, src) {
            return None;
        }
        let first = std::iter::successors(Some(stmt), |s| s.parent())
            .take_while(|n| *n != body && site - range(*n).0 <= 3)
            .find(|s| is_guard(s.kind()) || s.kind() == "try_statement")
            .unwrap_or(stmt);
        Some((range(first).0, last))
    })
}

// Reject a use outside a declaration's block, and intervening writes or
// bindings. Assignments to an existing local can cross a try boundary.
fn same_local(body: Node, stmt: Node, arg: Node, id: &str, src: &str) -> bool {
    if !matches!(
        stmt.kind(),
        "assignment" | "assignment_expression" | "assignment_statement"
    ) && std::iter::successors(stmt.parent(), |p| p.parent())
        .take_while(|n| *n != body)
        .any(|n| {
            matches!(
                n.kind(),
                "block" | "statement_block" | "for_statement" | "for_in_statement" | "if_statement"
            ) && n.end_byte() <= arg.start_byte()
        })
    {
        return false;
    }
    let mut stack = vec![body];
    while let Some(n) = stack.pop() {
        if n.end_byte() <= stmt.end_byte() || n.start_byte() >= arg.start_byte() {
            continue;
        }
        if n.start_byte() >= stmt.end_byte() {
            let target = binding(n).or_else(|| match n.kind() {
                "for_in_statement" | "for_statement" | "range_clause" => {
                    n.child_by_field_name("left")
                }
                "catch_clause" => n.child_by_field_name("parameter"),
                "update_expression" => n.child_by_field_name("argument"),
                _ => None,
            });
            if let Some(lhs) = target {
                // A member write changes a property, not the receiver.
                if !matches!(
                    lhs.kind(),
                    "member_expression"
                        | "selector_expression"
                        | "attribute"
                        | "subscript_expression"
                        | "index_expression"
                ) && text(lhs, src)
                    .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '$')
                    .any(|word| word == id)
                {
                    return false;
                }
            }
        }
        stack.extend(named(n));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    fn survives(setup: &str) -> bool {
        let src = format!("function entry(value) {{ {setup} }}");
        let tree = get_or_parse_tree_pooled("binding.js", &src, "js").unwrap();
        let body = tree
            .root_node()
            .named_child(0)
            .unwrap()
            .child_by_field_name("body")
            .unwrap();
        let (calls, _) = collect(body, &src, false);
        let call = |name: &str| calls.iter().find(|(_, n)| *n == name).unwrap().0;
        let (stmt, id) = assigned(call("middle"), &src).unwrap();
        let arg = call("consume")
            .child_by_field_name("arguments")
            .unwrap()
            .named_child(0)
            .unwrap();
        same_local(body, stmt, arg, id, &src)
    }
    #[test]
    fn the_consumer_must_still_use_the_result_binding() {
        assert!(survives(
            "try {value=middle(); value.count=1;} catch(e){return;} consume(value);"
        ));
        assert!(survives("if(ok){const value=middle(); consume(value);}"));
        assert!(!survives("if(ok){const value=middle();} consume(value);"));
        assert!(!survives("value=middle(); [value]=arr; consume(value);"));
        assert!(!survives(
            "value=middle(); for(const value of list){consume(value);}"
        ));
    }
}
