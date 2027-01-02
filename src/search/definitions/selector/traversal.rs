//! Follow a visible receiver through a compacted search page. These are
//! related definitions, never claims about runtime dispatch.
use super::*;
use crate::search::search_output::{focused_rows, prepared};
use support::range;
#[path = "receiver_path.rs"]
mod receiver_path;
pub(in crate::search::definitions) use receiver_path::package;
#[path = "tables.rs"]
mod tables;
#[path = "worklist.rs"]
mod worklist;

fn visible(out: &[SearchResult], d: &Candidate) -> Option<HashSet<usize>> {
    let mut seen = HashSet::new();
    let path = d.path.to_string_lossy();
    for hit in out.iter().filter(|r| r.file == path) {
        if prepared(hit) {
            seen.extend(prepared_lines(hit).filter_map(|(n, _)| n));
        } else {
            seen.extend(focused_rows(hit, &d.snapshot()?.0));
        }
    }
    Some(seen)
}

// A receiver initialized in a guard may already exist. Keep its possible
// implementation only when the caller shows exactly one constructor binding.
fn constructed(caller: &Candidate, receiver: &str, shown: &HashSet<usize>) -> Option<String> {
    caller.with_body(|body, src| {
        let decl = body.parent()?;
        if !matches!(
            decl.kind(),
            "function_definition" | "function_declaration" | "method_definition"
        ) {
            return None;
        }
        let mut pending = vec![decl];
        let mut cursor = decl.walk();
        let mut binding = None;
        let mut use_at = usize::MAX;
        while let Some(n) = pending.pop() {
            if n.kind() == "identifier" && text(n, src) == receiver {
                let parent = n.parent()?;
                if parent.child_by_field_name("object") == Some(n) {
                    // Reading the receiver for a call is safe. A write,
                    // deletion or escape can replace the method dynamically.
                    if !matches!(parent.kind(), "member_expression" | "attribute")
                        || parent.parent()?.child_by_field_name("function") != Some(parent)
                    {
                        return None;
                    }
                    use_at = use_at.min(n.start_byte());
                } else if matches!(parent.kind(), "assignment" | "variable_declarator")
                    && (parent.child_by_field_name("left") == Some(n)
                        || parent.child_by_field_name("name") == Some(n))
                {
                    let init = parent
                        .child_by_field_name("right")
                        .or_else(|| parent.child_by_field_name("value"))?;
                    let key = match init.kind() {
                        "call" => init.child_by_field_name("function")?,
                        "new_expression" => init.child_by_field_name("constructor")?,
                        _ => return None,
                    };
                    if key.kind() != "identifier"
                        || !shown.contains(&range(n).0)
                        || !shown.contains(&range(key).0)
                        || binding.replace((init.end_byte(), text(key, src))).is_some()
                    {
                        return None;
                    }
                } else if !matches!(parent.kind(), "global_statement" | "comparison_operator") {
                    return None;
                }
            }
            if n == decl || !is_function(n.kind()) {
                pending.extend(n.named_children(&mut cursor));
            }
        }
        let (end, owner) = binding?;
        // Another occurrence can bind the constructor itself (a parameter,
        // import, local assignment, or type parameter). Abstain on ambiguity.
        let unique = text(decl, src)
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|s| *s == owner)
            .count()
            == 1;
        (unique && end < use_at && use_at != usize::MAX).then(|| owner.to_owned())
    })
}

// Resolve each receiver at most once per caller even when a common method
// is invoked repeatedly or implemented by dozens of unrelated classes.
fn bindings<'a>(
    caller: &Candidate,
    f: &Facts<'a>,
    shown: &HashSet<usize>,
) -> HashMap<&'a str, Option<String>> {
    let mut result = HashMap::new();
    for &(_, receiver) in &f.receivers {
        if result.len() == 8 {
            break;
        }
        result
            .entry(receiver)
            .or_insert_with(|| constructed(caller, receiver, shown));
    }
    result
}

fn linked(
    caller: &Candidate,
    facts: &Facts,
    dst: &Candidate,
    bindings: &HashMap<&str, Option<String>>,
    names: &[&str],
) -> bool {
    let owner = qualified::owner(dst);
    if owner.is_empty() || caller.path != dst.path {
        return false;
    }
    let scoped = facts
        .qualified
        .iter()
        .any(|&(key, scope)| key == dst.name && scope == owner);
    let bound = facts.receivers.iter().any(|&(key, receiver)| {
        key == dst.name && bindings.get(receiver).and_then(|name| name.as_deref()) == Some(owner)
    });
    if !scoped && !bound {
        return false;
    }
    if scoped
        && (caller.with_body(|body, src| Some(shadowed(body, src, owner))) != Some(false)
            || dst.with_body(|body, _| {
                let imp = body.parent()?.parent()?.parent()?;
                if imp.kind() != "impl_item" || imp.child_by_field_name("trait").is_some() {
                    return None;
                }
                // A qualified call alone also finds many trivial wrappers.
                // Keep named operations, control decisions and unpacked
                // results. Straight-line wrappers can stay compact.
                Some(
                    names.iter().any(|key| dst.name.eq_ignore_ascii_case(key))
                        || related::commonjs::named(body).any(|n| {
                            let n = crate::search::search_output::statement(n);
                            is_guard(n.kind())
                                || crate::search::search_output::binding(n)
                                    .is_some_and(|lhs| lhs.named_child_count() >= 2)
                        }),
                )
            }) != Some(true))
    {
        return false;
    }
    caller.same_scope(dst)
}

// A returned type can implement a protocol in a separate declaration. If
// both its construction and implementation header survived selection, a
// sole mutating method can explain the returned value.
fn protocol(caller: &Candidate, dst: &Candidate, rows: &HashSet<usize>) -> bool {
    let owner = qualified::owner(dst);
    if owner.is_empty() || !rows.contains(&dst.owner_range.0) || !caller.signature.contains(owner) {
        return false;
    }
    caller
        .with_body(|body, src| {
            let ty = body.parent()?.child_by_field_name("return_type")?;
            let base = ty.child_by_field_name("type").unwrap_or(ty);
            if text(base, src) != owner
                || !rows.contains(&range(base).0)
                || shadowed(body, src, owner)
            {
                return None;
            }
            let mut pending = vec![body];
            let mut cursor = body.walk();
            while let Some(node) = pending.pop() {
                if node.kind() == "struct_expression"
                    && node
                        .child_by_field_name("name")
                        .is_some_and(|n| text(n, src) == owner && rows.contains(&range(n).0))
                {
                    return Some(());
                }
                if !is_function(node.kind()) {
                    pending.extend(node.named_children(&mut cursor));
                }
            }
            None
        })
        .is_some()
        && dst
            .with_body(|body, _| {
                let list = body.parent()?.parent()?;
                let imp = list.parent()?;
                let functions = related::commonjs::named(list)
                    .filter(|m| is_function(m.kind()))
                    .collect::<Vec<_>>();
                let mutable = |method: Node<'_>| {
                    method
                        .child_by_field_name("parameters")
                        .and_then(|params| params.named_child(0))
                        .is_some_and(|id| {
                            id.kind() == "self_parameter"
                                && related::commonjs::named(id)
                                    .any(|n| n.kind() == "mutable_specifier")
                        })
                };
                let only = mutable(body.parent()?)
                    && functions.iter().filter(|&&n| mutable(n)).count() == 1;
                (imp.kind() == "impl_item" && imp.child_by_field_name("trait").is_some() && only)
                    .then_some(())
            })
            .is_some()
        && caller.same_scope(dst)
}

// For dynamic calls there may be an interface and several concrete types.
// A visible assertion naming the same operation can justify one related
// implementation in the same package. Do not label the dispatch resolved.
fn asserted(caller: &Candidate, dst: &Candidate, f: &Facts, rows: &HashSet<usize>) -> bool {
    if !compound(&dst.name)
        || dst.owner.is_empty()
        || !caller.path.extension().is_some_and(|e| e == "go")
        || !f.receivers.iter().any(|&(n, _)| n == dst.name)
        || !local(caller, dst)
    {
        return false;
    }
    caller
        .with_body(|body, src| {
            let mut pending = vec![body];
            let mut cursor = body.walk();
            while let Some(n) = pending.pop() {
                if n.kind() == "method_elem"
                    && n.child_by_field_name("name")
                        .is_some_and(|id| text(id, src) == dst.name && rows.contains(&range(id).0))
                {
                    let interface = n.parent()?;
                    let assign = interface.parent()?.parent()?.parent()?;
                    let receiver = assign.child_by_field_name("left")?.named_child(0)?;
                    // A method name alone does not satisfy an interface.
                    // Require matching parameter and result syntax as well.
                    let same = dst.with_body(|block, source| {
                        let target = block.parent()?;
                        Some(["parameters", "result"].iter().all(|field| {
                            n.child_by_field_name(field).map(|p| text(p, src))
                                == target.child_by_field_name(field).map(|p| text(p, source))
                        }))
                    }) == Some(true);
                    return (same
                        && interface.kind() == "interface_type"
                        && assign.kind() == "short_var_declaration"
                        && f.receivers
                            .contains(&(dst.name.as_str(), text(receiver, src))))
                    .then_some(());
                }
                if !is_function(n.kind()) {
                    pending.extend(n.named_children(&mut cursor));
                }
            }
            None
        })
        .is_some()
}

pub(in crate::search::definitions) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions,
    intent: &Intent,
    allowed: &HashSet<PathBuf>,
) {
    if out.len() >= options.max_results.unwrap_or(usize::MAX) || docs.len() > 1024 {
        return;
    }
    let [query] = options.queries else { return };
    let names: Vec<_> = query
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .collect();
    let mut shown = HashMap::new();
    let package = std::cell::OnceCell::new();
    let mut targets: Vec<(&Candidate, bool)> = vec![];
    let mut args = vec![];
    let mut feedback = None;
    for caller in docs.iter().take(80) {
        if !caller.eligible
            || caller.test
            || caller.ambiguous
            || caller.code.len() > 16384
            || !out.iter().any(|h| {
                Path::new(&h.file) == caller.path.as_path()
                    && h.lines.0 <= caller.lines.1
                    && h.lines.1 >= caller.lines.0
            })
        {
            continue;
        }
        let rows = shown
            .entry(caller.path.as_path())
            .or_insert_with(|| visible(out, caller).unwrap_or_default());
        if !rows.contains(&(caller.name_row + 1)) {
            continue;
        }
        let Some(mut f) = collect_facts::<true>(caller, Some(rows)) else {
            continue;
        };
        if feedback.is_none()
            && !f.receivers.is_empty()
            && caller.path.extension().is_some_and(|e| e == "rs")
        {
            feedback = worklist::follow(caller, rows, intent, allowed);
        }
        if let Some(input) = tables::inputs(caller, &f, rows, names.contains(&caller.name.as_str()))
        {
            args.push(input);
        }
        f.receivers.sort_unstable();
        f.receivers.dedup();
        let go = caller.path.extension().is_some_and(|e| e == "go");
        if go && !f.receivers.is_empty() && !f.direct.is_empty() && caller.linkable {
            // Build at most one bounded package view for this page. Its
            // non-lexical candidates are only eligible via a visible factory.
            let scope = || {
                package
                    .get_or_init(|| {
                        receiver_path::package(caller, allowed, intent).unwrap_or_default()
                    })
                    .as_slice()
            };
            let bound = receiver_path::bindings(caller, &f, rows, scope, out);
            for &(name, base) in &f.receivers {
                let Some(Some(owner)) = bound.get(base) else {
                    continue;
                };
                let Some(dst) = receiver_path::unique(scope(), caller, name, owner) else {
                    continue;
                };
                if dst.lines.1 - dst.lines.0 >= 160
                    || dst.code.len() > 8192
                    || targets
                        .iter()
                        .any(|(old, _)| old.path == dst.path && old.lines == dst.lines)
                {
                    continue;
                }
                targets.push((dst, true));
                if targets.len() >= 2 {
                    break;
                }
            }
        }
        let bound = bindings(caller, &f, rows);
        for dst in docs.iter().take(96) {
            if !dst.eligible
                || dst.test
                || dst.ambiguous
                || dst.lexical_owner
                || dst.code.is_empty()
                || dst.code.len() > 8192
                || dst.lines.1 - dst.lines.0 >= 160
            {
                continue;
            }
            let local_match = dst.path == caller.path
                && (linked(caller, &f, dst, &bound, &names) || protocol(caller, dst, rows));

            if dst.path == caller.path && rows.contains(&(dst.name_row + 1)) {
                continue;
            }
            if !local_match && !asserted(caller, dst, &f, rows) {
                continue;
            }
            if docs.iter().any(|d| {
                d.name == dst.name
                    && !d.owner.is_empty()
                    && (d.path != dst.path || d.lines != dst.lines)
                    && if local_match {
                        (d.path == dst.path || go && local(d, dst))
                            && qualified::owner(d) == qualified::owner(dst)
                    } else {
                        local(d, dst)
                    }
            }) {
                continue;
            }
            if !targets
                .iter()
                .any(|(old, _)| old.path == dst.path && old.lines == dst.lines)
            {
                targets.push((dst, false));
            }
        }
    }
    let mut follow = None;
    for (d, factory) in targets.into_iter().take(2) {
        let rows = shown
            .entry(d.path.as_path())
            .or_insert_with(|| visible(out, d).unwrap_or_default());
        if !factory && (d.lines.0..=d.lines.1).any(|n| rows.contains(&n)) {
            continue;
        }
        let Some(hit) = excerpt(d, intent, &names, Reason::Qualified) else {
            continue;
        };
        if factory {
            if receiver_path::place(out, d, hit, rows, options) {
                follow.get_or_insert(d);
            }
        } else if out.len() < options.max_results.unwrap_or(usize::MAX)
            && fits_page(out, None, &hit.code, options)
        {
            out.push(hit);
        }
    }
    if let (Some(d), Some(scope)) = (follow, package.get()) {
        if let Some(rows) = shown.get_mut(d.path.as_path()) {
            receiver_path::follow(out, d, scope, rows, options, intent);
        }
    }
    tables::append(out, args, &shown, options);
    if let Some(hit) = feedback {
        if out.len() < options.max_results.unwrap_or(usize::MAX)
            && !out
                .iter()
                .any(|h| h.file == hit.file && h.lines.0 <= hit.lines.1 && hit.lines.0 <= h.lines.1)
            && fits_page(out, None, &hit.code, options)
        {
            out.push(hit);
        }
    }
}
