//! Optional exact reads when a visible wrapper delegates through another
//! small free function. Syntax can corroborate names, not runtime dispatch.
use super::*;
use crate::models::DeferredRead;
use crate::search::search_output::{binding, early_exit_guard};
use support::text;
mod producers;

fn top_level(d: &Candidate) -> bool {
    d.with_body(|body, _| {
        let decl = body.parent()?;
        let outer = wrapper(decl);
        Some(
            matches!(
                decl.kind(),
                "function_declaration" | "function_item" | "function_definition"
            ) && outer.kind() != "decorated_definition"
                && outer.parent()?.parent().is_none(),
        )
    }) == Some(true)
}

fn package(d: &Candidate) -> Option<&str> {
    if d.path.extension()? != "go" {
        return None;
    }
    let (src, tree) = d.snapshot()?;
    related::go_package(tree.root_node(), src)
}

// Ranking can omit signatures without bodies and build variants. Check
// the admitted package once, only after locating a complete pair.
fn unique_package(pair: [&Candidate; 2], allowed: &HashSet<PathBuf>) -> Option<()> {
    let b = pair[0];
    if b.path.extension()? != "go" {
        return Some(());
    }
    let pkg = package(b)?;
    let mut remaining = 4 * 1024 * 1024usize;
    let mut seen = [false; 2];
    for (i, path) in allowed
        .iter()
        .filter(|path| {
            path.parent() == b.path.parent()
                && path.extension() == b.path.extension()
                && !is_test_file(path)
        })
        .enumerate()
    {
        if i >= 64 {
            return None;
        }
        let (src, tree) = related::parse(path)?;
        remaining = remaining.checked_sub(src.len())?;
        let root = tree.root_node();
        if root.has_error() {
            return None;
        }
        if related::go_package(root, &src)? != pkg {
            continue;
        }
        let mut cursor = tree.walk();
        let mut items: Vec<_> = root.named_children(&mut cursor).collect();
        while let Some(n) = items.pop() {
            match n.kind() {
                "var_declaration" | "var_spec_list" | "const_declaration" | "type_declaration" => {
                    items.extend(n.named_children(&mut cursor));
                    continue;
                }
                "var_spec" | "const_spec" | "type_spec" | "type_alias" | "function_declaration" => {
                    ()
                }
                _ => continue,
            }
            for id in n.children_by_field_name("name", &mut cursor) {
                if let Some(j) = pair.iter().position(|d| d.name == text(id, &src)) {
                    let target = pair[j];
                    if seen[j]
                        || path != target.path.as_ref()
                        || support::range(n) != target.lines
                        || text(n, &src) != target.code
                    {
                        return None;
                    }
                    seen[j] = true;
                }
            }
        }
    }
    (seen == [true, true]).then_some(())
}

// The first wrapper must return the call directly. The next may also bind
// its result, check errors and return the bound value. Ignore arbitrary
// statements, calls inside arguments and callbacks.
pub(super) fn forwards(d: &Candidate, shown: Option<&HashSet<usize>>) -> Option<(String, bool)> {
    d.with_body(|body, src| {
        let decl = body.parent()?;
        let mut node = body;
        if body.named_child_count() == 1 && body.named_child(0)?.kind() == "statement_list" {
            node = body.named_child(0)?;
        }
        let mut cursor = node.walk();
        let mut statements = node.named_children(&mut cursor).filter(|n| !n.is_extra());
        let first = statements.next()?;
        let mut call = match first.kind() {
            "return_statement" | "return_expression" if first.named_child_count() == 1 => {
                first.named_child(0)?
            }
            "call_expression" if decl.kind() == "function_item" => first,
            _ if shown.is_none() => {
                let lhs = binding(first)?;
                // Only early exits can intervene. A plain return of the
                // first bound value rules out wrapping or discarding it.
                let mut last = statements.next()?;
                for stmt in statements {
                    if !early_exit_guard(last) || last.child_by_field_name("initializer").is_some()
                    {
                        return None;
                    }
                    // A guard can itself assign a new value, even when
                    // its conditional return is never taken.
                    let mut pending = vec![last.child_by_field_name("condition")?];
                    while let Some(n) = pending.pop() {
                        if binding(n).is_some()
                            || matches!(
                                n.kind(),
                                "named_expression"
                                    | "update_expression"
                                    | "augmented_assignment_expression"
                            )
                        {
                            return None;
                        }
                        let mut walk = n.walk();
                        pending.extend(n.named_children(&mut walk));
                    }
                    last = stmt;
                }
                if !matches!(last.kind(), "return_statement" | "return_expression") {
                    return None;
                }
                let mut returned = last.named_child(0)?;
                if returned.kind() == "expression_list" {
                    returned = returned.named_child(0)?;
                }
                let bound = if lhs.kind() == "expression_list" {
                    lhs.named_child(0)?
                } else {
                    lhs
                };
                if bound.kind() != "identifier"
                    || returned.kind() != "identifier"
                    || text(bound, src) == "_"
                    || text(returned, src) != text(bound, src)
                {
                    return None;
                }
                let parent = bound.parent()?;
                first
                    .child_by_field_name("right")
                    .or_else(|| parent.child_by_field_name("right"))
                    .or_else(|| parent.child_by_field_name("value"))?
            }
            _ => return None,
        };
        if call.kind() == "expression_list" && call.named_child_count() == 1 {
            call = call.named_child(0)?;
        }
        // Go can parse f[T](v) as a conversion or indexing. Only accept
        // this ambiguity if the target really declares type parameters.
        let (id, generic) = match call.kind() {
            "type_conversion_expression" => {
                let ty = call.child_by_field_name("type")?;
                if ty.kind() != "generic_type" {
                    return None;
                }
                (ty.child_by_field_name("type")?, true)
            }
            "call" | "call_expression" => {
                let f = call.child_by_field_name("function")?;
                match f.kind() {
                    "generic_function" => (f.child_by_field_name("function")?, true),
                    "index_expression" if d.path.extension()? == "go" => {
                        (f.child_by_field_name("operand")?, true)
                    }
                    _ => (f, call.child_by_field_name("type_arguments").is_some()),
                }
            }
            _ => return None,
        };
        let name = text(id, src);
        if !matches!(id.kind(), "identifier" | "type_identifier")
            || name == d.name
            || shown.is_some_and(|lines| !lines.contains(&(id.start_position().row + 1)))
            || !support::references(decl, src, None).contains_key(&(name, false))
        {
            return None;
        }
        Some((name.to_owned(), generic))
    })
}

pub(super) fn suggest(
    out: &mut [SearchResult],
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) {
    if out.is_empty()
        || options
            .max_results
            .is_some_and(|n| n.saturating_sub(out.len()) < 2)
        || out[0]
            .deferred_reads
            .iter()
            .any(|r| matches!(r, DeferredRead::Candidate { .. }))
    {
        return;
    }
    let free = |d: &Candidate| {
        d.linkable
            && d.eligible
            && !d.ambiguous
            && !d.test
            && !d.lexical_owner
            && d.owner.is_empty()
            && d.code.len() <= FULL_BYTES
            && d.lines.1 - d.lines.0 < FULL_LINES
            && allowed.contains(&*d.path)
    };
    let next = |caller: &Candidate, shown: Option<&HashSet<usize>>| {
        let (name, generic) = forwards(caller, shown)?;
        let mut matches = docs.iter().filter(|d| {
            d.name == name
                && d.owner.is_empty()
                && (d.path == caller.path
                    || d.path.parent() == caller.path.parent()
                        && package(caller).is_some_and(|p| package(d) == Some(p)))
        });
        let d = matches.next()?;
        if matches.next().is_some()
            || !free(d)
            || !top_level(d)
            || generic
                && d.with_body(|b, _| {
                    b.parent()?
                        .child_by_field_name("type_parameters")
                        .map(|_| ())
                })
                .is_none()
            || out.iter().any(|h| {
                Path::new(&h.file) == d.path.as_path()
                    && h.lines.0 <= d.lines.1
                    && d.lines.0 <= h.lines.1
            })
        {
            return None;
        }
        Some(d)
    };
    let pair = out.iter().take(8).find_map(|hit| {
        if hit.context_role == Some(ContextRole::Alternative) {
            return None;
        }
        let a = docs
            .iter()
            .take(80)
            .find(|d| d.lines == hit.lines && Path::new(&hit.file) == d.path.as_path())?;
        if !free(a) || a.lines.1 - a.lines.0 >= 10 || !top_level(a) {
            return None;
        }
        let b = next(a, Some(&within::visible(hit, a)?))?;
        if b.lines.1 - b.lines.0 >= 20 {
            return None;
        }
        let c = next(b, None)?;
        if b.path != c.path
            || !navigation::safe_target(&b.path)
            || !crate::extract::can_suggest(&b.path)
        {
            return None;
        }
        Some([b, c])
    });
    if let Some(pair) = pair
        .or_else(|| producers::find(out, docs, allowed))
        .filter(|p| unique_package(*p, allowed).is_some())
    {
        let mut reads = std::mem::take(&mut out[0].deferred_reads).into_vec();
        reads.extend(pair.map(|d| DeferredRead::Candidate {
            paired: true,
            target: d.path.to_string_lossy().into_owned(),
            symbol: d.name.clone(),
            range: d.lines,
            reason: "matching call name",
        }));
        out[0].deferred_reads = reads.into_boxed_slice();
    }
}
