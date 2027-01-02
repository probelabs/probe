//! When a symbol forwards to a namesake, a second signature often tells
//! the reader nothing new. Keep the alternative label: even an exact name
//! cannot determine which implementation a build or receiver will select.
use super::*;

// A call in a default argument, nested function or discarded expression
// does not forward the result. Accept only a single direct return or tail.
fn returns_call(function: Node, call: Node) -> bool {
    let Some(body) = function.child_by_field_name("body") else {
        return false;
    };
    let mut child = call;
    let mut returned = false;
    while child != body {
        let Some(parent) = child.parent() else {
            return false;
        };
        if parent.named_child_count() != 1 {
            return false;
        }
        match parent.kind() {
            "return_statement" | "return_expression" => returned = true,
            "statement_block" | "statement_list" | "block" | "expression_list" => (),
            _ => return false,
        }
        child = parent;
    }
    returned || function.kind() == "function_item" || body == call
}

// Count even names shorter than the usual ranking threshold.
fn single_call(candidate: &Candidate) -> Option<(Node<'_>, Node<'_>, &str)> {
    let (src, tree) = candidate.snapshot()?;
    let node = support::focus_node(tree.root_node(), candidate.lines)?;
    if node.has_error() || !candidate.code.contains(support::text(node, src)) {
        return None;
    }
    let mut pending = vec![node];
    let mut seen = None;
    while let Some(n) = pending.pop() {
        let mut cursor = n.walk();
        pending.extend(n.named_children(&mut cursor));
        if !matches!(
            n.kind(),
            "call"
                | "call_expression"
                | "method_invocation"
                | "function_call_expression"
                | "new_expression"
                | "object_creation_expression"
        ) {
            continue;
        }
        if seen.replace(n).is_some() || !returns_call(node, n) {
            return None;
        }
    }
    Some((node, seen?, src))
}

pub(super) fn namesake(candidate: &Candidate) -> Option<&str> {
    let (node, n, src) = single_call(candidate)?;
    let declared_receiver = node
        .child_by_field_name("receiver")
        .and_then(|r| r.named_child(0)?.child_by_field_name("name"))
        .or_else(|| {
            let params = node.child_by_field_name("parameters")?;
            (node.kind() == "function_definition" && !candidate.owner.is_empty())
                .then(|| params.named_child(0))
                .flatten()
        })
        .map(|n| support::text(n, src));
    let f = n.child_by_field_name("function").unwrap_or(n);
    let value = |field| f.child_by_field_name(field).map(|c| support::text(c, src));
    let name = ["name", "field", "property", "attribute"]
        .into_iter()
        .find_map(value);
    let receiver = ["object", "value", "operand", "path"]
        .into_iter()
        .find_map(value);
    if name != Some(&candidate.name)
        || !receiver.is_some_and(|r| {
            Some(r) != declared_receiver
                && !matches!(r, "this" | "self" | "Self" | "cls")
                && r.chars().all(|c| c == '_' || c.is_alphanumeric())
        })
    {
        return None;
    }
    receiver
}

// Only spend extra space on a multi-line method when a module-level
// receiver declaration agrees with its owner. Do not infer a class from
// the variable spelling or select one of several same-name methods.
pub(super) fn declared_type<'a>(caller: &'a Candidate, receiver: &str) -> Option<&'a str> {
    let (src, tree) = caller.snapshot()?;
    let root = tree.root_node();
    let node = support::focus_node(root, caller.lines)?;
    if !caller.owner.is_empty() || root.has_error() || wrapper(node).parent() != Some(root) {
        return None;
    }
    // A parameter can hide the module binding (including destructuring).
    let before = src.get(node.start_byte()..node.child_by_field_name("body")?.start_byte())?;
    if before
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|word| word == receiver)
    {
        return None;
    }

    // A stable binding alone cannot rule out a later method override.
    // Require one construction and one use in dynamic languages.
    let checked_instance = |ty: Node<'a>| {
        let occurrences = |id: &str| {
            src.split(|c: char| !c.is_alphanumeric() && c != '_')
                .filter(|word| *word == id)
                .take(3)
                .count()
        };
        (ty.kind() == "identifier"
            && occurrences(receiver) == 2
            && occurrences(support::text(ty, src)) == 2)
            .then_some(ty)
    };
    let mut found = None;
    let mut cursor = root.walk();
    let mut pending = vec![root];
    while let Some(n) = pending.pop() {
        match n.kind() {
            "source_file"
            | "module"
            | "program"
            | "var_declaration"
            | "var_spec_list"
            | "export_statement"
            | "expression_statement"
            | "lexical_declaration"
            | "variable_declaration" => {
                pending.extend(n.named_children(&mut cursor));
                continue;
            }
            "var_spec"
            | "static_item"
            | "const_item"
            | "assignment"
            | "variable_declarator"
            | "assignment_expression" => (),
            _ => continue,
        }
        if n.kind() == "var_spec"
            && n.children_by_field_name("name", &mut cursor)
                .skip(1)
                .any(|id| support::text(id, src) == receiver)
        {
            return None;
        }
        let Some(name) = n
            .child_by_field_name("name")
            .or_else(|| n.child_by_field_name("left"))
        else {
            continue;
        };
        if support::text(name, src) != receiver {
            continue;
        }
        if found.is_some() {
            return None;
        }
        if n.kind() == "var_spec" && n.child_by_field_name("value").is_none() {
            let mut ty = n.child_by_field_name("type")?;
            if ty.kind() == "pointer_type" {
                ty = ty.named_child(0)?;
            }
            if ty.kind() != "type_identifier" {
                return None;
            }
            found = Some(support::text(ty, src));
            continue;
        }
        let value = n
            .child_by_field_name("value")
            .or_else(|| n.child_by_field_name("right"))?;
        let ty = match (n.kind(), value.kind()) {
            ("var_spec", "expression_list") if value.named_child_count() == 1 => {
                let mut v = value.named_child(0)?;
                if v.kind() == "unary_expression" && support::text(v, src).starts_with('&') {
                    v = v.named_child(0)?;
                }
                if v.kind() != "composite_literal" {
                    return None;
                }
                let ty = v.child_by_field_name("type")?;
                if n.child_by_field_name("type").is_some_and(|decl| {
                    support::text(decl, src).trim_start_matches('*') != support::text(ty, src)
                }) {
                    return None;
                }
                ty
            }
            ("variable_declarator", "new_expression")
                if n.parent()?.child(0)?.kind() == "const" =>
            {
                let constructor = value.child_by_field_name("constructor")?;
                if caller.exact_name {
                    constructor
                } else {
                    checked_instance(constructor)?
                }
            }
            ("assignment", "call") => checked_instance(value.child_by_field_name("function")?)?,
            ("static_item" | "const_item", _) => n.child_by_field_name("type")?,
            _ => return None,
        };
        found = Some(support::text(ty, src));
    }
    found
}

// Follow a specialization only when its result is returned or checked.
// A matching prefix on a discarded metrics or logging call is insufficient.
fn specialization(caller: &Candidate, target: &Candidate, line: usize) -> bool {
    let base = downstream::parts(&caller.name);
    let name = downstream::parts(&target.name);
    if base.len() < 2
        || name.len() <= base.len()
        || !name.starts_with(&base)
        || target.test
        || target.ambiguous
        || !caller.same_scope(target)
        || caller.static_method != target.static_method
    {
        return false;
    }
    decision_site(caller, &target.name, line, false)
}

fn decision_site(caller: &Candidate, name: &str, line: usize, guard_only: bool) -> bool {
    caller.with_body(|body, src| {
        if evidence::local_import(&caller.path, body, src) {
            return Some(false);
        }
        let mut pending = vec![body];
        let mut matched = false;
        while let Some(n) = pending.pop() {
            let (start, end) = support::range(n);
            if start > line || end < line || super::super::search_output::is_function(n.kind()) {
                continue;
            }
            if n.child_by_field_name("function").is_some_and(|f| {
                support::range(f).1 == line
                    && support::text(f, src).rsplit('.').next() == Some(name)
            }) {
                if matched || !decides(n, body, src.as_bytes(), guard_only) {
                    return None;
                }
                matched = true;
            }
            pending.extend(n.named_children(&mut n.walk()));
        }
        Some(matched)
    }) == Some(true)
}

fn decides(mut value: Node, body: Node, bytes: &[u8], guard_only: bool) -> bool {
    use super::super::search_output::{binding, identifiers};
    while value != body {
        let Some(parent) = value.parent() else {
            return false;
        };
        if let Some(test) = parent.child_by_field_name("condition") {
            if guard_only && !super::super::search_output::early_exit_guard(parent) {
                return false;
            }
            if test == value {
                return true;
            }
            if parent.child_by_field_name("initializer") == Some(value) {
                let Some(lhs) = binding(value) else {
                    return false;
                };
                let mut names = HashSet::new();
                let mut reads = HashSet::new();
                identifiers(lhs, bytes, &mut names);
                identifiers(test, bytes, &mut reads);
                return !names.is_disjoint(&reads);
            }
        }
        match parent.kind() {
            "return_statement" | "return_expression" | "return" => return !guard_only,
            // Rust's ? propagates a failure even when the success value is discarded.
            "try_expression"
                if parent
                    .child(parent.child_count().saturating_sub(1))
                    .is_some_and(|n| n.kind() == "?") =>
            {
                return !guard_only
            }
            "not_operator" | "unary_expression"
                if guard_only
                    && parent
                        .child(0)
                        .is_some_and(|op| matches!(op.kind(), "!" | "not")) =>
            {
                ()
            }
            "parenthesized_expression"
            | "await_expression"
            | "try_expression"
            | "expression_list"
                if parent.named_child_count() == 1 =>
            {
                ()
            }
            _ if binding(parent).is_some() => (),
            _ => return false,
        }
        value = parent;
    }
    false
}

pub(super) fn expose(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    cache: Option<&cache::SessionCache>,
) {
    let Some(best) = docs.first() else {
        return;
    };
    if best.test
        || options.max_results.is_some_and(|n| n < 2)
        || best.lines.1 - best.lines.0 > 4
        || best.code.len() > 512
        || out.first().is_none_or(|r| {
            r.context_role != Some(ContextRole::Primary)
                || r.code != best.code
                || r.lines != best.lines
                || Path::new(&r.file) != best.path.as_path()
        })
        || !out
            .iter()
            .any(|r| r.context_role == Some(ContextRole::Alternative))
    {
        return;
    }
    let Some(receiver) = namesake(best) else {
        return;
    };
    let mut owner = None;

    // Spend only the slack remaining *after* selection. Never displace a
    // previously admitted declaration to expand its neighbor.
    let cost = |text: &str| options.max_tokens.map_or(0, |_| count_block_tokens(text));
    let mut bytes = options.max_bytes.unwrap_or(usize::MAX);
    let mut tokens = options.max_tokens.unwrap_or(usize::MAX);
    for hit in out.iter() {
        bytes = bytes.saturating_sub(hit.code.len());
        tokens = tokens.saturating_sub(cost(&hit.code));
    }
    let limit = options.max_results.unwrap_or(usize::MAX);
    let out_full = out.len() >= limit;
    let mut helpers = Vec::new();
    for hit in out.iter_mut().take(limit) {
        if hit.context_role != Some(ContextRole::Alternative) {
            continue;
        }
        let Some(other) = docs.iter().skip(1).take(8).find(|d| {
            d.eligible
                && !d.test
                && d.name == best.name
                && d.lines.0 == hit.lines.0
                && d.path.as_path() == Path::new(&hit.file)
                && d.code.len() <= bytes.saturating_add(hit.code.len())
                && cost(&d.code) <= tokens.saturating_add(cost(&hit.code))
                && if d.lines.0 == d.lines.1 {
                    d.code.len() <= 256
                } else {
                    d.path == best.path
                        && !d.owner.is_empty()
                        && d.lines.1.saturating_sub(d.lines.0) < FULL_LINES
                        && d.code.len() <= 2400
                        && cache
                            .is_none_or(|c| c.coverage.is_empty() && c.block_identifiers.is_empty())
                        && owner
                            .get_or_insert_with(|| declared_type(best, receiver))
                            .is_some_and(|ty| ty == d.owner)
                        && d.same_scope(best)
                        && !d.ambiguous
                        && !d.static_method
                        && docs
                            .iter()
                            .filter(|c| c.path == d.path && c.name == d.name && c.owner == d.owner)
                            .count()
                            == 1
                }
        }) else {
            continue;
        };
        bytes = bytes.saturating_add(hit.code.len()) - other.code.len();
        tokens = tokens.saturating_add(cost(&hit.code)) - cost(&other.code);
        hit.lines = other.lines;
        hit.code.clone_from(&other.code);
        // Nothing is hidden behind this line, so don't suggest rereading it.
        hit.matched_lines = Some(vec![]);
        let multiline = other.lines.0 != other.lines.1;
        if multiline {
            if !compound(&other.name) || out_full {
                continue;
            }
        } else if single_call(other).is_none() {
            continue;
        }
        let mut local = if multiline {
            support::forwarding_delegates(&other.path, other.lines, options.allow_tests)
        } else {
            support::supporting_context_with_ranking(
                &other.path,
                other.lines,
                options.allow_tests,
                None,
                true,
                false,
            )
        }
        .into_iter()
        .filter(|r| {
            r.call_site.as_ref().is_some_and(|site| {
                !multiline
                    || docs.iter().any(|d| {
                        d.path == other.path
                            && d.lines == r.lines
                            && d.code == r.code
                            && specialization(other, d, site.line)
                    })
            })
        });
        if let Some(mut helper) = local.next() {
            let (lines, bytes) = if multiline {
                (FULL_LINES, 1600)
            } else {
                (8, 320)
            };
            if local.next().is_none()
                && helper.lines.1.saturating_sub(helper.lines.0) < lines
                && helper.code.len() <= bytes
            {
                if multiline {
                    helper.context_role = Some(ContextRole::Related);
                }
                helpers.push(helper);
            }
        }
    }
    for helper in helpers {
        if out.len() < limit
            && helper.code.len() <= bytes
            && cost(&helper.code) <= tokens
            && !cache.is_some_and(|c| c.is_cached(&cache::generate_cache_key(&helper)))
            && !out.iter().any(|r| {
                r.file == helper.file && r.lines.0 <= helper.lines.1 && helper.lines.0 <= r.lines.1
            })
        {
            out.push(helper);
            break;
        }
    }
}

// A guard can delegate the entire decision to a helper whose name shares
// no terms with the lookup. Require the resolved site to control an early
// exit, including a checked initializer such as "if v, ok := f(); ok".
fn checked_return(best: &Candidate, hit: &SearchResult) -> Option<bool> {
    let line = hit.call_site.as_ref()?.line;
    if hit.lines.1 - hit.lines.0 >= FULL_LINES
        || hit.code.len() > 1600
        || hit.lines.0 <= best.lines.1 && best.lines.0 <= hit.lines.1
    {
        return None;
    }
    let (src, tree) = best.snapshot()?;
    let helper = support::focus_node(tree.root_node(), hit.lines)?;
    if support::text(wrapper(helper), src) != hit.code
        || !navigation::readable(best, hit.lines, false)
    {
        return None;
    }
    let name = support::text(function_name(helper)?, src);
    Some(decision_site(best, name, line, true))
}

// Exact identifier searches do not build the multi-term graph. Prefer
// a ranked specialization, then check a single local decision helper.
pub(super) fn checked_helper(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
) {
    let Some(best) = docs.first() else {
        return;
    };
    if best.test
        || options.dry_run
        || out.len() >= options.max_results.unwrap_or(usize::MAX)
        || best.code.len() > FULL_BYTES
        || !compound(&best.name)
        || !out.first().is_some_and(|h| {
            h.context_role == Some(ContextRole::Primary)
                && h.code == best.code
                && h.lines == best.lines
                && best.path.as_path() == Path::new(&h.file)
        })
    {
        return;
    }
    let base = downstream::parts(&best.name);
    let eligible: Vec<_> = docs
        .iter()
        .skip(1)
        .take(16)
        .filter(|d| {
            d.eligible
                && !d.test
                && d.path == best.path
                && d.owner == best.owner
                && (best.owner.is_empty() || d.same_type(best))
                && d.name != best.name
                && d.name.len() > best.name.len()
                && best.code.contains(&d.name)
                && d.lines.1 - d.lines.0 < FULL_LINES
                && d.code.len() <= 1600
                && !cooccurrence::overlap(d, out)
                && downstream::parts(&d.name).starts_with(&base)
        })
        .collect();
    if eligible.is_empty() {
        if !options.no_merge
            && out.len() == 1
            && !docs.iter().skip(1).any(|d| d.exact_name && !d.test)
        {
            let mut helpers = support::forwarding_delegates(&best.path, best.lines, false)
                .into_iter()
                .filter(|h| checked_return(best, h) == Some(true));
            if let Some(hit) = helpers.next() {
                if helpers.next().is_none() && fits_page(out, None, &hit.code, options) {
                    out.push(hit);
                }
            }
        }
        return;
    }
    let mut delegates = support::forwarding_delegates(&best.path, best.lines, false)
        .into_iter()
        .filter(|hit| {
            hit.call_site.as_ref().is_some_and(|site| {
                eligible.iter().any(|d| {
                    d.lines == hit.lines && d.code == hit.code && specialization(best, d, site.line)
                })
            })
        });
    let Some(mut hit) = delegates.next() else {
        return;
    };
    if delegates.next().is_none() && fits_page(out, None, &hit.code, options) {
        hit.context_role = Some(ContextRole::Related);
        out.push(hit);
    }
}
