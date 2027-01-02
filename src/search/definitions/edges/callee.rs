use super::*;
use std::cell::OnceCell;
use support::text;
mod rust;
pub(in crate::search::definitions) use rust::{
    associated, compatible_gates, inherent_receiver, local_field,
};

// A visible operation can refer to a high-ranked implementation in a
// different file. Keep inferred matches as related definitions, never as
// call-site annotations. Reuse scoped binding checks and source limits.
fn cross_file(
    caller: &Candidate,
    imports: &OnceCell<Vec<related::Import>>,
    target: &Candidate,
    names: &[&str],
    allowed: &HashSet<PathBuf>,
    intent: &Intent,
) -> bool {
    if caller.path == target.path
        || !allowed.contains(&*caller.path)
        || !allowed.contains(&*target.path)
    {
        return false;
    }
    let named = names.contains(&target.name.as_str());
    let linked = named
        && caller
            .links
            .iter()
            .any(|(path, line, _)| path == &target.path && *line == target.lines.0);
    if (!linked && !caller.code.contains(&target.name))
        || !related::direct_path(&caller.path, &target.path)
    {
        return false;
    }
    if linked {
        return true;
    }
    if caller.path.extension().is_some_and(|s| s == "rs")
        && target.path.extension() == caller.path.extension()
        && rust::matches(caller, imports, target, names, allowed).is_some()
    {
        return true;
    }
    // A method must pass the same-package receiver and shadowing checks
    // below. Only free functions still need a distinctive spelling.
    if !named {
        return false;
    }
    let rows: Vec<_> = caller
        .direct
        .iter()
        .chain(&caller.imported)
        .filter_map(|&i| {
            let (name, member, row) = &caller.calls[i];
            (name == &target.name && *member != target.owner.is_empty()).then_some(*row)
        })
        .collect();
    if rows.is_empty() {
        return false;
    }
    if !target.owner.is_empty() {
        return caller.owner == target.owner
            && related::peer::go_method(
                &caller.path,
                caller.lines,
                &target.path,
                target.lines,
                allowed,
                false,
            );
    }
    if !compound(&target.name) {
        return false;
    }
    let parent = result(caller, ContextRole::Primary, intent);
    related::dependencies_with_local(&parent, Some(&rows), allowed, false, &intent.terms, &[])
        .iter()
        .any(|h| {
            h.call_site.is_some()
                && h.lines == target.lines
                && Path::new(&h.file) == target.path.as_path()
        })
}

// A fully shown delegate can lead to one small decision. Retain only a
// guard containing an explicitly requested invocation on this path.
fn guard(
    delegate: &Candidate,
    decision: &Candidate,
    names: &[&str],
    intent: &Intent,
) -> Option<SearchResult> {
    if delegate.owner.is_empty()
        || decision.owner != delegate.owner
        || !delegate.direct.iter().any(|&i| {
            let (name, member, _) = &delegate.calls[i];
            *member && name == &decision.name
        })
    {
        return None;
    }
    let keep = decision.with_body(|body, src| {
        let mut pending = vec![body];
        let mut cursor = body.walk();
        while let Some(n) = pending.pop() {
            if skip(n.kind()) {
                continue;
            }
            if let Some(f) = n.child_by_field_name("function") {
                let key = f
                    .child_by_field_name("field")
                    .or_else(|| f.child_by_field_name("attribute"))
                    .or_else(|| f.child_by_field_name("property"))
                    .unwrap_or(f);
                let id = text(key, src);
                if id.len() >= 4 && names.contains(&id) {
                    let (lo, hi) = support::range(n);
                    if let Some(span) = branch(body, lo, hi) {
                        return Some(span);
                    }
                }
            }
            pending.extend(n.named_children(&mut cursor));
        }
        None
    })?;
    let mut hit = result(decision, ContextRole::Related, intent);
    hit.code = compact_rows(
        decision.lines,
        decision
            .code
            .lines()
            .enumerate()
            .filter(|(i, _)| {
                *i < decision.signature.lines().count() || keep.contains(&(decision.lines.0 + *i))
            })
            .map(|(i, line)| (decision.lines.0 + i, line)),
    );
    (hit.code.len() < 1600).then_some(hit)
}

// For a chained call, the returned type can identify the owner even when
// the same method name exists on several unrelated types.
fn chained(caller: &Candidate, delegate: &Candidate, decision: &Candidate) -> bool {
    if !delegate.owner.is_empty()
        || decision.owner.is_empty()
        || decision.lines.1 - decision.lines.0 >= 16
    {
        return false;
    }
    let typed = delegate.with_body(|body, src| {
        let decl = body.parent()?;
        let ty = decl
            .child_by_field_name("result")
            .or_else(|| decl.child_by_field_name("return_type"))?;
        (text(ty, src).trim_start_matches(['*', '&']) == decision.owner).then_some(())
    });
    typed.is_some()
        && caller
            .with_body(|body, src| {
                let mut pending = vec![body];
                let mut cursor = body.walk();
                while let Some(n) = pending.pop() {
                    if skip(n.kind()) {
                        continue;
                    }
                    if let Some(f) = n.child_by_field_name("function") {
                        if let (Some(field), Some(obj)) = (
                            f.child_by_field_name("field")
                                .or_else(|| f.child_by_field_name("attribute")),
                            f.child_by_field_name("operand")
                                .or_else(|| f.child_by_field_name("object"))
                                .or_else(|| f.child_by_field_name("value")),
                        ) {
                            if text(field, src) == decision.name
                                && obj
                                    .child_by_field_name("function")
                                    .is_some_and(|func| text(func, src) == delegate.name)
                            {
                                return Some(());
                            }
                        }
                    }
                    pending.extend(n.named_children(&mut cursor));
                }
                None
            })
            .is_some()
}

// Require an explicitly typed parameter. A selector on an unrelated field
// must not bypass the field ownership and shadowing checks above.
fn parameter(caller: &Candidate, variable: &str, owner: &str) -> bool {
    caller
        .with_body(|body, src| {
            let params = body.parent()?.child_by_field_name("parameters")?;
            let mut cursor = params.walk();
            for p in params.named_children(&mut cursor) {
                let Some(mut ty) = p.child_by_field_name("type") else {
                    continue;
                };
                let Some(name) = p
                    .child_by_field_name("pattern")
                    .or_else(|| p.child_by_field_name("name"))
                else {
                    continue;
                };
                if text(name, src) != variable {
                    continue;
                }
                while matches!(ty.kind(), "reference_type" | "generic_type") {
                    ty = ty.child_by_field_name("type")?;
                }
                if text(ty, src) != owner {
                    return None;
                }
                // A method receiver isn't necessarily collected as a free reference.
                let mut cursor = body.walk();
                let mut todo = vec![body];
                while let Some(n) = todo.pop() {
                    if ["pattern", "left", "name"].iter().any(|field| {
                        n.child_by_field_name(field)
                            .is_some_and(|key| text(key, src) == variable)
                    }) {
                        return None;
                    }
                    todo.extend(n.named_children(&mut cursor));
                }
                return Some(());
            }
            None
        })
        .is_some()
}

// Unlike resolved dependencies, these definitions have independent query
// evidence. A visible selector corroborates relevance but cannot prove
// dynamic dispatch. Limit such comparisons to the strongest lexical hits.
pub(in crate::search::definitions) fn comparison(
    first: &SearchResult,
    best: &Candidate,
    target: &Candidate,
    names: &[&str],
    allowed: &HashSet<PathBuf>,
) -> bool {
    if best.path == target.path
        || best.path.extension() != target.path.extension()
        || best.path.parent() != target.path.parent()
        || !allowed.contains(&*target.path)
        || !related::direct_path(&best.path, &target.path)
        || target.code.len() > FULL_BYTES
        || target.lines.1 - target.lines.0 >= FULL_LINES
        || !names.contains(&target.name.as_str())
        || target.lexical_owner
        || first.lines != best.lines
        || Path::new(&first.file) != best.path.as_path()
    {
        return false;
    }
    if target.name == best.name {
        if target
            .imported
            .iter()
            .any(|&i| target.calls[i].0 == best.name)
            && related::mentions_import(&target.path, &best.path, &best.name, allowed)
        {
            return true;
        }
        return target.owner.is_empty()
            && target.code.matches(&best.name).take(2).count() == 2
            && adjacent::collect(target, None, true)
                .receivers
                .get(&best.name)
                .is_some_and(|receivers| {
                    receivers
                        .iter()
                        .any(|r| related::commonjs::namespace(&target.path, r, &best.path, allowed))
                });
    }
    if !names.contains(&best.name.as_str())
        || target.owner.is_empty()
        || !best.code.contains(&target.name)
    {
        return false;
    }
    let Some(shown) = within::visible(first, best) else {
        return false;
    };
    let offsets: Vec<_> = shown
        .iter()
        .filter_map(|n| n.checked_sub(best.lines.0))
        .collect();
    let calls = adjacent::collect(best, Some(&offsets), true);
    calls.receivers.get(&target.name).is_some_and(|receivers| {
        let owner = qualified::owner(target);
        if names.contains(&owner) {
            return receivers.iter().any(|r| parameter(best, r, owner));
        }
        target.lines.1 - target.lines.0 < 12 && receivers.iter().any(|r| r.ends_with(')'))
    })
}

pub(in crate::search::definitions) fn complete(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
    allowed: &HashSet<PathBuf>,
) {
    let [query] = options.queries else { return };
    let names: Vec<_> = query.split_whitespace().collect();
    if !(2..=12).contains(&names.len()) {
        return;
    }
    let limit = options.max_results.unwrap_or(usize::MAX);
    if out.len() > limit {
        return;
    }
    let viable =
        |d: &Candidate| d.eligible && !d.test && !d.ambiguous && d.linkable && !d.name.is_empty();
    let callers: Vec<_> = docs
        .iter()
        .take(48)
        .filter(|d| viable(d) && d.code.len() <= FULL_BYTES && visible(d, out))
        .take(4)
        .map(|d| (d, OnceCell::new()))
        .collect();
    if out.is_empty() || docs.is_empty() {
        return;
    }
    let continuation = |caller: &Candidate, d: &Candidate, out: &[SearchResult]| {
        for next in docs.iter().take(48).filter(|next| {
            next.path == d.path
                && viable(next)
                && next.code.len() <= FULL_BYTES
                && !next.lexical_owner
        }) {
            if cooccurrence::overlap(next, out) {
                continue;
            }
            let extra = if chained(caller, d, next) {
                sections::prepare(next, intent, 240, 1600).map(|v| v.0)
            } else {
                guard(d, next, &names, intent)
            };
            if let Some(hit) = extra.filter(|h| fits_page(out, None, &h.code, options)) {
                return Some(hit);
            }
        }
        None
    };
    for (rank, d) in docs.iter().take(12).enumerate() {
        if !d.eligible
            || d.test
            || d.ambiguous
            || d.name.len() < 4
            || d.code.len() > 16000
            || d.lines.1 - d.lines.0 > 160
            || (!names.contains(&d.name.as_str()) && !names.contains(&qualified::owner(d)))
        {
            continue;
        }
        // Earlier selection may already have displayed the complete Go
        // delegate. Recheck the cross-file receiver before following it,
        // without charging or showing the same declaration twice.
        if d.path.extension().is_some_and(|e| e == "go")
            && !d.owner.is_empty()
            && viable(d)
            && visible(d, out)
        {
            if out.len() < limit {
                if let Some((caller, _)) = callers
                    .iter()
                    .find(|(c, imports)| cross_file(c, imports, d, &names, allowed, intent))
                {
                    if let Some(hit) = continuation(caller, d, out) {
                        out.push(hit);
                        return;
                    }
                }
            }
            continue;
        }
        let replace = out.iter().position(|h| {
            h.context_role == Some(ContextRole::Alternative)
                && Path::new(&h.file) == d.path.as_path()
                && h.lines.0 == d.lines.0
        });
        if replace.is_none() && out.len() >= limit {
            continue;
        }
        if out.iter().enumerate().any(|(i, h)| {
            Some(i) != replace
                && Path::new(&h.file) == d.path.as_path()
                && h.lines.0 <= d.lines.1
                && d.lines.0 <= h.lines.1
        }) {
            continue;
        }
        let caller = callers
            .iter()
            .find(|(c, imports)| d.linkable && cross_file(c, imports, d, &names, allowed, intent));
        if caller.is_none() && !(rank < 4 && comparison(&out[0], &docs[0], d, &names, allowed)) {
            continue;
        }
        let prepared = if caller.is_none() && d.path.extension().is_some_and(|x| x == "py") {
            d.with_body(regions::docstring).and_then(|(lo, hi)| {
                let mut hit = result(d, ContextRole::Related, intent);
                hit.code = compact_rows(
                    d.lines,
                    d.code
                        .lines()
                        .enumerate()
                        .filter(|(i, _)| !(lo..=hi).contains(&(d.lines.0 + i)))
                        .map(|(i, s)| (d.lines.0 + i, s)),
                );
                (hit.code.len() <= 2400 && count_block_tokens(&hit.code) <= 420).then_some(hit)
            })
        } else {
            None
        };
        let Some(hit) = prepared.or_else(|| sections::prepare(d, intent, 420, 2400).map(|v| v.0))
        else {
            continue;
        };
        if !fits_page(out, replace, &hit.code, options) {
            continue;
        }
        if let Some(i) = replace {
            out[i] = hit;
        } else {
            out.push(hit);
        }
        let Some((caller, _)) = caller else { return };
        if out.len() >= limit || !visible(d, out) {
            return;
        }
        if let Some(hit) = continuation(caller, d, out) {
            out.push(hit);
        }
        return;
    }
}

// A named operation in prose may be a method of an input rather than the
// entry point. Match the displayed selector to a declared receiver type.
// Keep the method as related source and abstain on competing targets.
pub(in crate::search::definitions) fn input(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
    allowed: &HashSet<PathBuf>,
) {
    let ([query], Some(hit), Some(caller)) = (options.queries, out.first(), docs.first()) else {
        return;
    };
    let Some(ext @ ("rs" | "go")) = caller.path.extension().and_then(|e| e.to_str()) else {
        return;
    };
    if options.dry_run
        || options.no_merge
        || out.len() >= options.max_results.unwrap_or(usize::MAX)
        || !visible(caller, out)
        || hit.lines != caller.lines
        || Path::new(&hit.file) != caller.path.as_path()
        || caller.test
        || caller.ambiguous
        || caller.lexical_owner
        || caller.code.len() > FULL_BYTES
    {
        return;
    }
    let words = roots::words_of(query);
    let options_for = |d: &&Candidate| {
        !d.owner.is_empty()
            && !d.test
            && !d.lexical_owner
            && d.eligible
            && !d.ambiguous
            && d.name.len() >= 4
            && d.path.extension() == caller.path.extension()
            && words.iter().any(|w| w.eq_ignore_ascii_case(&d.name))
            && caller.code.contains(&d.name)
            && d.name != caller.name
            && !cooccurrence::overlap(d, out)
            && allowed.contains(&*d.path)
    };
    let mut targets = docs.iter().take(24).filter(options_for).peekable();
    let Some(first) = targets.peek() else { return };
    let name = first.name.as_str();
    if targets.clone().any(|d| d.name != name) {
        return;
    }
    let Some(shown) = within::visible(hit, caller) else {
        return;
    };
    let offsets: Vec<_> = shown
        .iter()
        .filter_map(|row| row.checked_sub(caller.lines.0))
        .collect();
    let calls = adjacent::collect(caller, Some(&offsets), true);
    let Some(receivers) = calls.receivers.get(name) else {
        return;
    };
    let Some(receiver) = related::commonjs::single(receivers.iter()) else {
        return;
    };
    let found = if ext == "go" {
        let Some(method) = caller.with_body(|body, src| {
            let rows = shown.iter().filter_map(|row| row.checked_sub(1)).collect();
            related::peer::field::resolve_named(
                &caller.path,
                src,
                body.parent()?,
                &rows,
                allowed,
                false,
                name,
            )
        }) else {
            return;
        };
        related::commonjs::single(targets.filter(|d| {
            d.path.as_path() == Path::new(&method.file)
                && d.lines == method.lines
                && d.code == method.code
        }))
    } else {
        related::commonjs::single(targets.filter(|d| {
            d.path == caller.path
                && rust::inherent(d).is_some()
                && rust::typed_input(caller, receiver, qualified::owner(d)).is_some()
        }))
    };
    let Some(d) = found else { return };
    if let Some((h, _)) = sections::prepare(d, intent, 420, 2400) {
        if fits_page(out, None, &h.code, options) {
            out.push(h);
        }
    }
}
