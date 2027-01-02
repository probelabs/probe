//! A Go short declaration or a chained call can identify the concrete
//! result of a same-package factory. Never infer an owner from a method name.
use super::*;
use related::commonjs::{named, single};

// Only inspect files admitted by the search filters. Decline incomplete
// package scans instead of trusting a method name in the first matching file.
pub(in crate::search::definitions) fn package(
    caller: &Candidate,
    allowed: &HashSet<PathBuf>,
    intent: &Intent,
) -> Option<Vec<Candidate>> {
    const MAX_FILES: usize = 32;
    let mut paths = allowed
        .iter()
        .filter(|p| {
            p.parent() == caller.path.parent()
                && p.extension().is_some_and(|e| e == "go")
                && !is_test_file(p)
        })
        .take(MAX_FILES + 1)
        .collect::<Vec<_>>();
    if paths.len() > MAX_FILES || !paths.contains(&caller.path.as_ref()) {
        return None;
    }
    paths.sort_unstable();
    let mut room = 512 * 1024usize;
    let mut docs = Vec::new();
    for path in paths {
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_file() {
            return None;
        }
        room = room.checked_sub(meta.len() as usize)?;
        let src = std::fs::read_to_string(path).ok()?;
        docs.extend(collect_definitions(path, &src, intent, false, None));
        if docs.len() > 512 {
            return None;
        }
    }
    Some(docs)
}

pub(super) fn unique<'a>(
    docs: &'a [Candidate],
    caller: &Candidate,
    name: &str,
    owner: &str,
) -> Option<&'a Candidate> {
    let kind = if owner.is_empty() {
        "function_declaration"
    } else {
        "method_declaration"
    };
    let d = single(docs.iter().filter(|d| {
        d.name == name && d.kind == kind && qualified::owner(d) == owner && local(caller, d)
    }))?;
    (d.eligible
        && d.linkable
        && !d.test
        && !d.ambiguous
        && !d.lexical_owner
        && !d.code.is_empty()
        && d.owner == owner)
        .then_some(d)
}

fn result_type(factory: &Candidate, rows: &HashSet<usize>) -> Option<String> {
    factory.with_body(|body, src| {
        let decl = body.parent()?;
        let result = decl.child_by_field_name("result")?;
        let ty = if result.kind() == "pointer_type" {
            result.named_child(0)?
        } else {
            result
        };
        (decl.parent()?.kind() == "source_file"
            && ty.kind() == "type_identifier"
            && decl.child_by_field_name("type_parameters").is_none()
            && rows.contains(&(factory.name_row + 1))
            && rows.contains(&range(ty).0))
        .then(|| text(ty, src).to_owned())
    })
}

pub(super) fn bindings<'a, 'b>(
    caller: &Candidate,
    facts: &Facts<'a>,
    rows: &HashSet<usize>,
    scope: impl Fn() -> &'b [Candidate],
    out: &[SearchResult],
) -> HashMap<&'a str, Option<String>> {
    let mut result = HashMap::new();
    if facts.receivers.is_empty()
        || facts.direct.is_empty()
        || !caller.linkable
        || caller.lexical_owner
        || !matches!(
            caller.kind.as_str(),
            "function_declaration" | "method_declaration"
        )
    {
        return result;
    }
    caller.with_body(|body, src| {
        if body.parent()?.parent()?.kind() != "source_file" {
            return None;
        }
        let mut locals = HashMap::new();
        for stmt in named(body).filter(|n| n.kind() == "short_var_declaration") {
            let left = stmt.child_by_field_name("left")?;
            let right = stmt.child_by_field_name("right")?;
            let call = right.named_child(0)?;
            if left.named_child_count() != 1
                || right.named_child_count() != 1
                || call.kind() != "call_expression"
            {
                continue;
            }
            let id = left.named_child(0)?;
            let callee = call.child_by_field_name("function")?;
            let name = text(callee, src);
            if id.kind() != "identifier"
                || callee.kind() != "identifier"
                || !rows.contains(&range(id).0)
                || !rows.contains(&range(callee).0)
                || !facts.direct.contains(name)
            {
                continue;
            }
            locals.insert(text(id, src), (id, stmt.end_byte(), name));
        }
        let mut chained = HashMap::new();
        // Check all bindings in one pass. Even an omitted reassignment,
        // shadowing parameter or earlier read makes the spelling unsafe.
        let mut types = HashSet::new();
        let mut pending = vec![body.parent()?];
        let mut cursor = body.walk();
        while let Some(n) = pending.pop() {
            pending.extend(n.named_children(&mut cursor));
            if n.kind() == "selector_expression"
                && n.parent()?.child_by_field_name("function") == Some(n)
            {
                // Only a bare, unshadowed factory call immediately under
                // the method selector. The source text is just a key for
                // the receiver facts, never parsed as a call.
                let base = n.child_by_field_name("operand")?;
                if base.kind() == "call_expression" {
                    let callee = base.child_by_field_name("function")?;
                    let (first, last) = range(n);
                    if callee.kind() == "identifier"
                        && facts.direct.contains(text(callee, src))
                        && (first..=last).all(|line| rows.contains(&line))
                    {
                        let method = text(n.child_by_field_name("field")?, src);
                        chained.insert((method, text(base, src)), text(callee, src));
                    }
                }
            }
            // A local type conversion has the same call syntax as a factory.
            if matches!(n.kind(), "type_spec" | "type_alias") {
                types.insert(text(n.child_by_field_name("name")?, src));
            }
            if n.kind() != "identifier" {
                continue;
            }
            let key = text(n, src);
            if let Some(&(id, end, _)) = locals.get(key) {
                let parent = n.parent()?;
                // A guard such as `value == nil` reads the binding. Keep
                // rejecting earlier uses, shadowing, writes and hidden calls.
                let read = parent.kind() == "binary_expression"
                    && ["left", "right"]
                        .iter()
                        .any(|f| parent.child_by_field_name(f) == Some(n));
                let selector = parent.kind() == "selector_expression"
                    && parent.child_by_field_name("operand") == Some(n)
                    && (rows.contains(&range(n).0)
                        || parent.parent()?.child_by_field_name("function") != Some(parent));
                if n != id && (n.start_byte() < end || !(read || selector)) {
                    locals.remove(key);
                }
            }
        }
        for &(method, receiver) in &facts.receivers {
            let Some(name) = locals
                .get(receiver)
                .map(|&(_, _, name)| name)
                .or_else(|| chained.get(&(method, receiver)).copied())
            else {
                continue;
            };
            if result.len() == 8 {
                break;
            }
            result.entry(receiver).or_insert_with(|| {
                // Only inspect enclosing generic scopes for the bounded
                // set of locals actually used as visible receivers.
                if types.contains(name) || shadowed(body, src, name) {
                    return None;
                }
                let factory = unique(scope(), caller, name, "")?;
                result_type(factory, &visible(out, factory)?)
            });
        }
        Some(())
    });
    result
}

// An outline may have kept a standalone signature and the closing brace
// of a method beside the next declaration. Preserve the existing support
// role and coordinates of every row we keep.
pub(super) fn header(out: &[SearchResult], d: &Candidate, rows: &HashSet<usize>) -> Option<usize> {
    let (first, last) = d.lines;
    if d.kind != "method_declaration"
        || last <= first + 1
        || (first + 1..last).any(|n| rows.contains(&n))
    {
        return None;
    }
    out.iter().position(|h| {
        Path::new(&h.file) == d.path.as_path()
            && h.context_role == Some(ContextRole::Support)
            && h.lines.1 == first
            && h.code.lines().last() == d.code.lines().next()
    })
}

// Grow an existing support fragment in place. Its last row may be the
// signature and the next fragment may already contain the closing brace.
pub(super) fn place(
    out: &mut Vec<SearchResult>,
    d: &Candidate,
    mut hit: SearchResult,
    rows: &mut HashSet<usize>,
    options: &SearchOptions,
) -> bool {
    if !d.eligible
        || !d.linkable
        || d.kind != "method_declaration"
        || d.owner.is_empty()
        || d.owner != qualified::owner(d)
        || Path::new(&hit.file) != d.path.as_path()
        || hit.lines != d.lines
    {
        return false;
    }
    if (d.lines.0..=d.lines.1).any(|n| rows.contains(&n)) {
        let Some(i) = header(out, d, rows) else {
            return false;
        };
        if rows.contains(&d.lines.1) {
            let Some((code, "}")) = hit.code.rsplit_once('\n') else {
                return false;
            };
            hit.code.truncate(code.len());
            hit.lines.1 -= 1;
        }
        let Some((_, body)) = hit.code.split_once('\n') else {
            return false;
        };
        let code = format!("{}\n{}", out[i].code.trim_end_matches('\n'), body);
        if !fits_page(out, Some(i), &code, options) {
            return false;
        }
        out[i].code = code;
        out[i].lines.1 = hit.lines.1;
    } else {
        if out.len() >= options.max_results.unwrap_or(usize::MAX)
            || !fits_page(out, None, &hit.code, options)
        {
            return false;
        }
        rows.extend(prepared_lines(&hit).filter_map(|(n, _)| n));
        out.push(hit);
        return true;
    }
    rows.extend(prepared_lines(&hit).filter_map(|(n, _)| n));
    true
}

// Follow only the first newly shown concrete method, and only when its
// visible direct calls on the declared receiver form a small set. The
// ranked call sites already exclude shadowed bindings and nested functions.
pub(super) fn follow(
    out: &mut Vec<SearchResult>,
    caller: &Candidate,
    docs: &[Candidate],
    rows: &mut HashSet<usize>,
    options: &SearchOptions,
    intent: &Intent,
) {
    let mut methods = HashSet::new();
    for &site in &caller.direct {
        let (name, member, offset) = &caller.calls[site];
        if *member && rows.contains(&(caller.lines.0 + offset)) {
            methods.insert(name);
        }
    }
    if methods.is_empty() || methods.len() > 2 {
        return;
    }
    let mut branches = None;
    for dst in docs {
        if dst.owner != caller.owner
            || !local(caller, dst)
            || dst.kind != "method_declaration"
            || !methods.remove(&dst.name)
            || dst.lines.1 - dst.lines.0 >= 24
            || dst.code.len() > 1600
            || unique(docs, caller, &dst.name, &caller.owner).is_none()
        {
            continue;
        }
        if let Some((hit, _)) = sections::prepare(dst, intent, 220, 1600) {
            if dst.path != caller.path {
                if let Some(mut other) = visible(out, dst) {
                    place(out, dst, hit, &mut other, options);
                }
                continue;
            }
            place(out, dst, hit, rows, options);
        }
        if branches.is_none() && (dst.lines.0..=dst.lines.1).all(|n| rows.contains(&n)) {
            branches = switch_arms(dst, docs);
        }
    }
    if let Some(arms) = branches {
        show_arms(out, rows, options, intent, arms);
    }
}

// Only a complete switch with a single direct receiver return per case
// can justify expanding a second level. Never chase arbitrary callees.
fn switch_arms<'a>(d: &Candidate, docs: &'a [Candidate]) -> Option<Vec<&'a Candidate>> {
    d.with_body(|body, src| {
        let switch = single(named(body).filter(|n| !n.is_extra()))?;
        if switch.kind() != "expression_switch_statement"
            || switch.child_by_field_name("initializer").is_some()
        {
            return None;
        }
        let receiver = text(support::receiver_binding(body.parent()?, src)?, src);
        let mut arms = Vec::new();
        let mut default = false;
        // The switch expression is optional. Comments, compound labels,
        // and argument expressions don't affect the receiver binding.
        for branch in named(switch)
            .filter(|n| !n.is_extra() && Some(*n) != switch.child_by_field_name("value"))
        {
            if arms.len() == 3 {
                return None;
            }
            match branch.kind() {
                "expression_case" => {}
                "default_case" if !default => default = true,
                _ => return None,
            }
            let ret = single(
                named(branch)
                    .filter(|n| !n.is_extra() && Some(*n) != branch.child_by_field_name("value")),
            )?;
            let expressions = single(named(ret).filter(|n| !n.is_extra()))?;
            let call = single(named(expressions).filter(|n| !n.is_extra()))?;
            let selector = call.child_by_field_name("function")?;
            let field = selector.child_by_field_name("field")?;
            let key = text(field, src);
            if ret.kind() != "return_statement"
                || call.kind() != "call_expression"
                || selector.kind() != "selector_expression"
                || text(selector.child_by_field_name("operand")?, src) != receiver
                || !d.direct.iter().any(|&i| {
                    let (name, member, offset) = &d.calls[i];
                    *member && name == key && d.lines.0 + offset == range(field).0
                })
            {
                return None;
            }
            let dst = unique(docs, d, key, &d.owner)?;
            if dst.lines.1 - dst.lines.0 >= 24
                || dst.code.len() > 1600
                || !d.same_type(dst)
                || dst.lines == d.lines
            {
                return None;
            }
            arms.push(dst);
        }
        (default && arms.len() >= 2).then_some(arms)
    })
}

// Commit the whole set or nothing. Limit the temporary page as well as
// the added context. Overlapping support fragments can grow in place.
fn show_arms(
    out: &mut Vec<SearchResult>,
    rows: &mut HashSet<usize>,
    options: &SearchOptions,
    intent: &Intent,
    arms: Vec<&Candidate>,
) {
    if out.len() > 64 || out.iter().map(|h| h.code.len()).sum::<usize>() > 32768 {
        return;
    }
    let mut page = out.clone();
    let mut visible = rows.clone();
    let mut cost = 0;
    for d in arms {
        if (d.lines.0..=d.lines.1).all(|n| visible.contains(&n)) {
            continue;
        }
        let Some((hit, tokens)) = sections::prepare(d, intent, 220, 1600) else {
            return;
        };
        cost += tokens;
        if cost > 360 || hit.code != d.code || !place(&mut page, d, hit, &mut visible, options) {
            return;
        }
    }
    *out = page;
    *rows = visible;
}
