//! A named method may guard state initialized elsewhere, or reset the flags
//! checked by another operation. This is related source, never a call edge.
use super::super::search_output::{is_function, is_guard};
use super::*;
use support::{range, text};

#[derive(Default)]
struct State<'a> {
    guarded: HashSet<&'a str>,
    writes: HashSet<&'a str>,
    inputs: HashSet<&'a str>,
    resets: HashSet<&'a str>,
}

// Only direct instance fields. Never join two objects by property name.
pub(super) fn field<'a>(n: Node<'_>, src: &'a str, python: bool) -> Option<&'a str> {
    match n.kind() {
        "instance_variable" => Some(text(n, src)),
        "member_expression" if n.child_by_field_name("object")?.kind() == "this" => {
            Some(text(n.child_by_field_name("property")?, src))
        }
        "attribute" if python && text(n.child_by_field_name("object")?, src) == "self" => {
            Some(text(n.child_by_field_name("attribute")?, src))
        }
        _ => None,
    }
}

fn inspect<'a>(method: Node<'_>, src: &'a str) -> Option<State<'a>> {
    // Static methods have a different receiver. A decorated Python
    // method is wrapped by decorated_definition and is not a direct sibling.
    if method.kind() == "method_definition"
        && method
            .children(&mut method.walk())
            .any(|n| n.kind() == "static")
    {
        return None;
    }
    let mut state = State::default();
    let params = method.child_by_field_name("parameters");
    let python =
        method.kind() == "function_definition" && text(params?.named_child(0)?, src) == "self";
    let mut names = HashSet::new();
    if let Some(params) = params {
        for p in params.named_children(&mut params.walk()) {
            let id = p.child_by_field_name("name").unwrap_or(p);
            if id.kind() == "identifier" {
                names.insert(text(id, src));
            }
        }
    }
    let mut todo = vec![(method.child_by_field_name("body")?, false)];
    while let Some((n, condition)) = todo.pop() {
        let kind = n.kind();
        // Conservatively reject rebinding or passing self through an alias.
        if python
            && kind == "identifier"
            && text(n, src) == "self"
            && n.parent()?.child_by_field_name("object") != Some(n)
        {
            return None;
        }
        if is_function(kind)
            || matches!(
                kind,
                "generator_function" | "generator_function_declaration"
            )
            || (method.kind() == "method"
                && matches!(kind, "block" | "do_block")
                && (n.child_by_field_name("parameters").is_some()
                    || n.parent()?.child_by_field_name("method").is_some_and(|id| {
                        let name = text(id, src);
                        name.ends_with("_eval") || name.ends_with("_exec")
                    })))
            || kind.contains("string")
            || kind.contains("comment")
            || matches!(
                kind,
                "class" | "class_definition" | "module" | "class_declaration"
            )
        {
            continue;
        }
        if condition {
            if let Some(key) = field(n, src, python) {
                state.guarded.insert(key);
            }
        }
        if matches!(
            kind,
            "assignment"
                | "assignment_expression"
                | "operator_assignment"
                | "augmented_assignment"
                | "augmented_assignment_expression"
                | "update_expression"
        ) {
            let lhs = n.child_by_field_name(if kind == "update_expression" {
                "argument"
            } else {
                "left"
            })?;
            // A pattern or an indexed update can invalidate another writer's
            // uniqueness. Only a simple assignment can establish a new pair.
            let mut targets = vec![lhs];
            while let Some(part) = targets.pop() {
                let target = match part.kind() {
                    "pattern_list"
                    | "tuple_pattern"
                    | "list_pattern"
                    | "list_splat_pattern"
                    | "array_pattern"
                    | "object_pattern"
                    | "rest_pattern"
                    | "left_assignment_list"
                    | "destructured_left_assignment"
                    | "rest_assignment"
                    | "parenthesized_expression" => {
                        targets.extend(part.named_children(&mut part.walk()));
                        continue;
                    }
                    "pair_pattern" => {
                        targets.push(part.child_by_field_name("value")?);
                        continue;
                    }
                    "assignment_pattern" | "object_assignment_pattern" => {
                        targets.push(part.child_by_field_name("left")?);
                        continue;
                    }
                    "element_reference" | "subscript_expression" => {
                        part.child_by_field_name("object")?
                    }
                    "subscript" => part.child_by_field_name("value")?,
                    "identifier" if names.contains(text(part, src)) => return None,
                    _ => part,
                };
                if let Some(key) = field(target, src, python) {
                    state.writes.insert(key);
                    if part != lhs || !matches!(kind, "assignment" | "assignment_expression") {
                        continue;
                    }
                    let rhs = n.child_by_field_name("right")?;
                    if rhs.kind() == "identifier" && names.contains(text(rhs, src)) {
                        state.inputs.insert(key);
                    }
                    if target == lhs && matches!(rhs.kind(), "nil" | "false" | "null" | "none") {
                        state.resets.insert(key);
                    }
                }
            }
        }
        let guard = if is_guard(kind) || kind == "unless" {
            n.child_by_field_name("condition")
        } else {
            None
        };
        let mut cursor = n.walk();
        todo.extend(
            n.named_children(&mut cursor)
                .map(|c| (c, condition || Some(c) == guard)),
        );
    }
    Some(state)
}

fn companions<'a>(docs: &'a [Candidate], words: &[&str]) -> Option<Vec<&'a Candidate>> {
    let primary = docs.first()?;
    let (src, tree) = primary.snapshot()?;
    let method = support::focus_node(tree.root_node(), primary.lines)?;
    let scope = method.parent()?;
    let class = scope.parent()?;
    if !matches!(
        class.kind(),
        "class" | "module" | "class_definition" | "class_declaration"
    ) || !words.contains(&text(class.child_by_field_name("name")?, src))
        || scope.byte_range().len() > 96 * 1024
        || scope.has_error()
        || text(method, src) != primary.code
    {
        return None;
    }
    let seen = inspect(method, src)?;
    if seen.guarded.is_empty() && seen.resets.len() < 2 {
        return None;
    }
    // Inspect even unranked siblings so an ambiguous writer cannot win
    // simply because another definition scored too low to be displayed.
    let mut writers = HashMap::new();
    let mut pairs = Vec::new();
    for other in scope.named_children(&mut scope.walk()) {
        if other == method {
            continue;
        }
        let Some(state) = (other.kind() == method.kind())
            .then(|| inspect(other, src))
            .flatten()
        else {
            // An opaque method could write the same fields. Do not infer
            // uniqueness when it mentions a field relevant to this pair.
            if matches!(
                other.kind(),
                "decorated_definition"
                    | "field_definition"
                    | "public_field_definition"
                    | "method"
                    | "method_definition"
                    | "function_definition"
                    | "call"
            ) && seen
                .guarded
                .iter()
                .chain(seen.resets.iter())
                .any(|k| text(other, src).contains(k))
            {
                return None;
            }
            continue;
        };
        for &key in &state.writes {
            *writers.entry(key).or_insert(0usize) += 1;
        }
        let input: Vec<_> = seen.guarded.intersection(&state.inputs).copied().collect();
        let reset = seen
            .resets
            .iter()
            .filter(|key| state.guarded.contains(**key) && state.writes.contains(**key))
            .count()
            >= 2;
        if !input.is_empty() || reset {
            pairs.push((other, input, reset));
        }
    }
    // A reset should identify exactly one transition across the scope.
    let unique_transition = pairs.iter().filter(|(_, _, reset)| *reset).count() == 1;
    let mut matches = Vec::new();
    let mut named_input = false;
    for (other, inputs, reset) in pairs {
        let Some(d) = docs.iter().take(20).find(|d| {
            d.path == primary.path
                && d.lines == range(other)
                && d.eligible
                && !d.ambiguous
                && !d.test
                && text(other, src) == d.code
                && d.lines.1 - d.lines.0 < 32
                && d.code.len() <= 2400
        }) else {
            continue;
        };
        if inputs.iter().any(|k| writers.get(k) == Some(&1)) {
            named_input |= words.contains(&d.name.as_str());
            matches.push(d);
        } else if reset
            && unique_transition
            && words.iter().any(|w| {
                *w != primary.name && *w != primary.owner && w.len() >= 4 && {
                    let mut named = false;
                    super::words(&d.name, |part| named |= part.eq_ignore_ascii_case(w));
                    named
                }
            })
        {
            return Some(vec![d]);
        }
    }
    (named_input && matches.len() <= 2).then_some(matches)
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
) {
    let ([query], Some(primary), Some(hit)) = (options.queries, docs.first(), out.first()) else {
        return;
    };
    let limit = options.max_results.unwrap_or(usize::MAX);
    if out.len() >= limit
        || primary.ambiguous
        || primary.test
        || !primary.eligible
        || primary.lines.1 - primary.lines.0 >= 24
        || primary.code.len() > FULL_BYTES
        || hit.context_role != Some(ContextRole::Primary)
        || hit.lines != primary.lines
        || Path::new(&hit.file) != primary.path.as_path()
        || hit.code != primary.code
        || !matches!(
            primary.kind.as_str(),
            "method" | "method_definition" | "function_definition"
        )
    {
        return;
    }
    let names: Vec<_> = query.split_whitespace().collect();
    if !(3..=10).contains(&names.len()) || !names.contains(&primary.name.as_str()) {
        return;
    }
    let Some(mut related) = companions(docs, &names) else {
        return;
    };
    related.sort_by_key(|d| !names.contains(&d.name.as_str()));
    for d in related {
        if out.len() < limit
            && !cooccurrence::overlap(d, out)
            && fits_page(out, None, &d.code, options)
        {
            out.push(result(d, ContextRole::Related, intent));
        }
    }
}
