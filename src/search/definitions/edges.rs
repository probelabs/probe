//! One additional region from the already ranked, filtered definitions. Keep
//! the related label: even a repeated receiver need not prove dispatch.
use super::super::search_output::{compact_rows, is_function, is_guard};
use super::*;
mod callee;
pub(super) use callee::{
    associated, comparison, compatible_gates, complete, inherent_receiver, input, local_field,
};

pub(super) fn skip(kind: &str) -> bool {
    kind.contains("string")
        || kind.contains("comment")
        || is_function(kind)
        || matches!(
            kind,
            "generator_function"
                | "lambda_expression"
                | "anonymous_function"
                | "anonymous_function_creation_expression"
        )
}

fn visible(d: &Candidate, out: &[SearchResult]) -> bool {
    out.iter().any(|h| {
        h.lines == d.lines
            && Path::new(&h.file) == d.path.as_path()
            && matches!(
                h.context_role,
                Some(ContextRole::Primary | ContextRole::Support | ContextRole::Related)
            )
            && h.code.trim() == d.code.trim()
    })
}

fn direct(caller: &Candidate, target: &Candidate, names: &[&str]) -> bool {
    if caller.path != target.path
        || !target.linkable
        || !target.owner.is_empty()
        || !names.contains(&caller.name.as_str())
    {
        return false;
    }
    caller.direct.iter().any(|&i| {
        let (name, member, offset) = &caller.calls[i];
        if *member || name != &target.name {
            return false;
        }
        if names.contains(&name.as_str()) {
            return true;
        }
        // The parser already identified a real, unshadowed, bare call.
        // Further require the call itself to lead a control condition.
        caller.code.lines().nth(*offset).is_some_and(|line| {
            ["if ", "while ", "match "].iter().any(|kw| {
                line.trim_start()
                    .strip_prefix(*kw)
                    .map(|s| s.trim_start_matches([' ', '(', '!']))
                    .and_then(|s| s.strip_prefix(name.as_str()))
                    .is_some_and(|s| s.trim_start().starts_with('('))
            })
        })
    })
}

// Look only at a displayed top-level const initialized with the same
// constructor as the owner already shown to the caller. Count calls on
// distinct lines of one visible body, skipping comments and nested functions.
fn repeated(
    path: &Path,
    callers: &[&Candidate],
    targets: &[&Candidate],
    out: &[SearchResult],
) -> Option<usize> {
    let (src, tree) = callers
        .iter()
        .find(|c| c.path.as_path() == path)?
        .snapshot()?;
    let root = tree.root_node();
    let mut receivers = HashMap::new();
    let mut cursor = root.walk();
    for stmt in root.named_children(&mut cursor) {
        if stmt.kind() != "lexical_declaration"
            || stmt.has_error()
            || stmt.child(0).is_none_or(|n| n.kind() != "const")
        {
            continue;
        }
        let decl = support::unwrap_declaration(stmt);
        let Some(id) = decl
            .child_by_field_name("name")
            .filter(|n| n.kind() == "identifier")
        else {
            continue;
        };
        let Some(ty) = decl
            .child_by_field_name("value")
            .filter(|n| n.kind() == "new_expression")
            .and_then(|n| n.child_by_field_name("constructor"))
        else {
            continue;
        };
        if ty.kind() == "identifier"
            && out.iter().any(|h| {
                Path::new(&h.file) == path
                    && h.lines == support::range(stmt)
                    && h.code.trim() == support::text(stmt, src).trim()
            })
        {
            receivers.insert(support::text(id, src), support::text(ty, src));
        }
    }
    if receivers.is_empty() {
        return None;
    }
    let mut best = None;
    for caller in callers.iter().filter(|c| c.path.as_path() == path) {
        let Some(node) = support::focus_node(root, caller.lines) else {
            continue;
        };
        if node.has_error() || support::text(wrapper(node), src) != caller.code {
            continue;
        }
        let Some(body) = node.child_by_field_name("body") else {
            continue;
        };
        let refs = support::references(node, src, None);
        let mut seen = HashMap::new();
        let mut stack = vec![body];
        while let Some(n) = stack.pop() {
            if skip(n.kind()) {
                continue;
            }
            stack.extend(n.named_children(&mut cursor));
            if n.kind() != "call_expression" {
                continue;
            }
            let Some(member) = n
                .child_by_field_name("function")
                .filter(|f| f.kind() == "member_expression")
            else {
                continue;
            };
            let (Some(obj), Some(prop)) = (
                member.child_by_field_name("object"),
                member.child_by_field_name("property"),
            ) else {
                continue;
            };
            let receiver = support::text(obj, src);
            let Some(&owner) = receivers.get(receiver) else {
                continue;
            };
            if !refs.contains_key(&(receiver, false)) {
                continue;
            }
            let method = support::text(prop, src);
            let row = n.start_position().row;
            if seen
                .insert((receiver, method), row)
                .is_some_and(|old| old != row)
            {
                if let Some(i) = targets
                    .iter()
                    .position(|d| d.owner == owner && d.name == method)
                {
                    best = Some(best.map_or(i, |prev: usize| prev.min(i)));
                }
            }
        }
    }
    best
}

// If a complete guard contains all the matching rows, preserve its entire
// branch and any immediately preceding short check. Never trade away a
// matching line for a closing brace.
pub(super) fn branch(
    mut node: Node<'_>,
    first: usize,
    last: usize,
) -> Option<std::ops::RangeInclusive<usize>> {
    loop {
        let (mut lo, hi) = support::range(node);
        if hi - lo < 16 && is_guard(node.kind()) {
            while let Some(prev) = node.prev_named_sibling() {
                let start = support::range(prev).0;
                if hi - start >= 16
                    || lo - start > 4
                    || !(prev.kind().contains("comment") || is_guard(prev.kind()))
                {
                    break;
                }
                node = prev;
                if !prev.kind().contains("comment") {
                    lo = start;
                    break;
                }
            }
            return Some(lo..=hi);
        }
        let mut cursor = node.walk();
        node = node.named_children(&mut cursor).find(|n| {
            let (lo, hi) = support::range(*n);
            lo <= first && last <= hi
        })?;
    }
}

// Only count syntax in the body. A mention in a signature, nested
// function or log message must not pull an excerpt away from a decision.
fn window(d: &Candidate, names: &[&str]) -> Option<std::ops::RangeInclusive<usize>> {
    d.with_body(|body, src| {
        let mut masks = vec![0u16; d.lines.1 - d.lines.0 + 1];
        let mut stack = vec![body];
        let mut cursor = body.walk();
        while let Some(n) = stack.pop() {
            let kind = n.kind();
            if skip(kind) {
                continue;
            }
            if kind.ends_with("identifier")
                || matches!(
                    kind,
                    "name" | "variable_name" | "shorthand_property_identifier_pattern"
                )
            {
                if let Some(i) = names.iter().position(|&word| word == support::text(n, src)) {
                    let row = (n.start_position().row + 1).checked_sub(d.lines.0)?;
                    *masks.get_mut(row)? |= 1 << i;
                }
            }
            stack.extend(n.named_children(&mut cursor));
        }
        let (start, best) = masks.windows(16).enumerate().max_by_key(|(i, span)| {
            (
                span.iter().fold(0u16, |a, b| a | b).count_ones(),
                span.iter().map(|m| m.count_ones()).sum::<u32>(),
                std::cmp::Reverse(*i),
            )
        })?;
        if best.iter().fold(0u16, |a, b| a | b).count_ones() < 2 {
            // A named intermediate can call the other requested operation
            // in several branches. Prefer a complete short decision over
            // cutting through a larger branch around the same call.
            if !names.contains(&d.name.as_str()) {
                return None;
            }
            return d.direct.iter().find_map(|&site| {
                let (name, _, offset) = &d.calls[site];
                if name == &d.name || !compound(name) || !names.contains(&name.as_str()) {
                    return None;
                }
                let line = d.lines.0 + offset;
                branch(body, line, line)
            });
        }
        let base = d.lines.0 + start;
        let first = base + best.iter().position(|m| *m != 0)?;
        let last = base + best.iter().rposition(|m| *m != 0)?;
        Some(branch(body, first, last).unwrap_or(base..=base + 15))
    })
}

pub(super) fn region(d: &Candidate, names: &[&str], intent: &Intent) -> Option<SearchResult> {
    let mut hit = result(d, ContextRole::Related, intent);
    if d.lines.1 - d.lines.0 >= 16 {
        let keep = window(d, names)?;
        hit.code = compact_rows(
            d.lines,
            d.code
                .lines()
                .enumerate()
                .filter(|(i, _)| *i == 0 || keep.contains(&(d.lines.0 + *i)))
                .map(|(i, l)| (d.lines.0 + i, l)),
        );
    }
    (hit.code.len() <= 2400).then_some(hit)
}

pub(super) fn find(
    out: &[SearchResult],
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
) -> Option<SearchResult> {
    let [query] = options.queries else {
        return None;
    };
    let names: Vec<_> = query.split_whitespace().collect();
    if !(2..=12).contains(&names.len())
        || intent.forced
        || intent.question
        || !names.iter().any(|w| compound(w))
    {
        return None;
    }
    let callers: Vec<_> = docs
        .iter()
        .take(48)
        .filter(|d| {
            d.eligible && !d.test && !d.ambiguous && d.code.len() <= FULL_BYTES && visible(d, out)
        })
        .collect();
    let mut methods = Vec::new();
    for (rank, target) in docs.iter().take(48).enumerate() {
        // The evidence pass resolves declarations by path, owner and
        // source coordinate before ranking. An explicitly requested short
        // callee can live well below lexical matches for its caller.
        let requested = names.contains(&target.name.as_str())
            && target.lines.1 - target.lines.0 < 16
            && callers.iter().any(|caller| {
                caller.path != target.path
                    && caller
                        .links
                        .iter()
                        .any(|(path, row, _)| *path == target.path && *row == target.lines.0)
            });
        if rank >= 20 && !requested {
            continue;
        }
        if !target.eligible
            || target.test
            || target.ambiguous
            || target.name.len() < 4
            || target.code.len() > 16000
            || target.lines.1 - target.lines.0 > 160
            || cooccurrence::overlap(target, out)
            || docs
                .iter()
                .filter(|d| !d.test && d.name == target.name)
                .take(2)
                .count()
                != 1
        {
            continue;
        }
        if requested || callers.iter().any(|c| direct(c, target, &names)) {
            if let Some(hit) = region(target, &names, intent) {
                return Some(hit);
            }
        }
        if !target.owner.is_empty()
            && term_mask(&target.name, &intent.terms) != 0
            && callers
                .iter()
                .any(|d| d.owner == target.owner && d.path == target.path)
        {
            methods.push(target);
        }
    }
    // Resolve all eligible receiver names together. Parse at most four
    // files, once each, and only if no direct candidate won.
    if methods.is_empty() {
        return None;
    }
    let mut seen = HashSet::new();
    let rank = callers
        .iter()
        .filter(|c| {
            methods
                .iter()
                .any(|m| c.code.matches(m.name.as_str()).take(2).count() == 2)
        })
        .map(|c| c.path.as_path())
        .filter(|p| {
            matches!(
                p.extension().and_then(|s| s.to_str()),
                Some("js" | "ts" | "jsx" | "tsx")
            ) && seen.insert(*p)
        })
        .take(4)
        .filter_map(|p| repeated(p, &callers, &methods, out))
        .min()?;
    region(methods[rank], &names, intent)
}
