//! Trace a queried field used in a condition to a writer in a named
//! import. This suggests related source, not object identity or dispatch.
use super::*;
use support::{range, text};

pub(super) fn member(n: Node) -> Option<(Node, Node)> {
    if n.kind() == "member_expression" {
        return Some((
            n.child_by_field_name("object")?,
            n.child_by_field_name("property")?,
        ));
    }
    if n.named_child_count() != 2
        || !matches!(
            n.kind(),
            "attribute"
                | "field_expression"
                | "member_expression"
                | "field_access"
                | "selector_expression"
                | "member_access_expression"
        )
    {
        return None;
    }
    Some((n.named_child(0)?, n.named_child(1)?))
}

fn read(d: &Candidate, hit: &SearchResult, intent: &Intent) -> Option<(String, String)> {
    let rows = within::visible(hit, d)?;
    d.with_body(|body, src| {
        let mut stack = vec![body];
        let mut cursor = body.walk();
        let mut found = None;
        while let Some(n) = stack.pop() {
            stack.extend(n.named_children(&mut cursor));
            let Some((base, id)) = member(n) else {
                continue;
            };
            let field = text(id, src);
            if field.len() < 5
                || coverage::coverage(field, intent) == 0
                || !rows.contains(&range(id).0)
            {
                continue;
            }
            let mut condition = n;
            while condition.parent().is_some_and(|p| {
                matches!(
                    p.kind(),
                    "parenthesized_expression" | "unary_expression" | "not_operator"
                )
            }) {
                condition = condition.parent()?;
            }
            if condition.parent()?.child_by_field_name("condition") != Some(condition) {
                continue;
            }
            let Some((object, receiver)) = member(base) else {
                continue;
            };
            let root = *arguments::formals(body.parent()?, src, false)?.first()?;
            if let Some(callback) = nested(body, n) {
                let (_, collection) = iteration(callback, object, src)?;
                let source = member(collection.child_by_field_name("function")?)?.0;
                if text(source, src) != root {
                    return None;
                }
            } else if text(object, src) != root {
                return None;
            }
            let key = (text(receiver, src).to_owned(), field.to_owned());
            if found.as_ref().is_some_and(|prev| prev != &key) {
                return None;
            }
            found = Some(key);
        }
        found
    })
}

// The same caller must pass the same local to both operations in
// order. A named import alone does not connect their inputs.
fn predecessors<'a>(root: Node, src: &'a str, second: &str) -> HashSet<&'a str> {
    let mut result = HashSet::new();
    if root.descendant_count() > 25000 {
        return result;
    }
    let mut stack = vec![root];
    let mut seen = HashMap::new();
    let mut cursor = root.walk();
    while let Some(n) = stack.pop() {
        stack.extend(n.named_children(&mut cursor));
        if let Some(id) = super::super::search_output::binding(n) {
            if id.kind() == "identifier" {
                seen.retain(|(_, key), _| *key != text(id, src));
            }
        }
        let Some(f) = n
            .child_by_field_name("function")
            .filter(|f| f.kind() == "identifier")
        else {
            continue;
        };
        let name = text(f, src);

        let Some(arg) = n
            .child_by_field_name("arguments")
            .and_then(|a| a.named_child(0))
            .filter(|a| a.kind() == "identifier")
        else {
            continue;
        };
        // Require two plain sibling statements. Byte order alone
        // also holds for mutually exclusive arms of a conditional.
        let Some(statement) = n.parent() else {
            continue;
        };
        if !(statement.kind() == "expression_statement"
            || name == second && statement.kind() == "return_statement")
        {
            continue;
        }
        let Some(block) = statement
            .parent()
            .filter(|p| matches!(p.kind(), "statement_block" | "block" | "statement_list"))
        else {
            continue;
        };
        let key = (block.id(), text(arg, src));
        // Stack visits the block from right to left.
        if name == second {
            seen.insert(key, n.start_byte());
        } else if seen.get(&key).is_some_and(|pos| n.end_byte() < *pos) {
            result.insert(name);
        }
    }
    result
}

fn source_of<'a>(base: Node<'a>, op: Node<'a>, src: &str) -> Option<Node<'a>> {
    if base.kind() != "identifier" {
        return Some(base);
    }
    let mut stmt = op;
    if op.parent()?.kind() == "expression_statement" {
        stmt = op.parent()?
    }
    for prev in std::iter::successors(stmt.prev_named_sibling(), |s| s.prev_named_sibling()).take(6)
    {
        if let Some(key) = super::super::search_output::binding(prev) {
            if text(key, src) != text(base, src) {
                continue;
            }
            let decl = key.parent()?;
            return decl
                .child_by_field_name("value")
                .or_else(|| decl.child_by_field_name("right"));
        }
        if super::super::search_output::is_guard(prev.kind()) {
            break;
        }
    }
    None
}

fn supplied(value: Node, src: &str, leaf: &str, root: &str) -> bool {
    let mut stack = vec![value];
    while let Some(n) = stack.pop() {
        if matches!(n.kind(), "ternary_expression" | "conditional_expression") {
            stack.extend(n.named_children(&mut n.walk()));
        } else if n
            .child_by_field_name("function")
            .is_some_and(|f| text(f, src) == leaf)
            && n.child_by_field_name("arguments")
                .and_then(|a| a.named_child(0))
                .is_some_and(|arg| text(arg, src) == root)
        {
            return true;
        }
    }
    false
}

fn nested<'a>(body: Node<'a>, n: Node<'a>) -> Option<Node<'a>> {
    std::iter::successors(n.parent(), |p| p.parent())
        .take_while(|p| *p != body)
        .find(|p| super::super::search_output::is_function(p.kind()))
}

fn iteration<'a>(callback: Node<'a>, object: Node<'a>, src: &str) -> Option<(Node<'a>, Node<'a>)> {
    let arg = callback
        .child_by_field_name("parameter")
        .or_else(|| callback.child_by_field_name("parameters")?.named_child(0))?;
    if arguments::simple_name(arg, src)? != text(object, src) {
        return None;
    }
    let call = callback.parent()?.parent()?;
    let (collection, method) = member(call.child_by_field_name("function")?)?;
    matches!(
        text(method, src),
        "forEach" | "map" | "filter" | "some" | "every" | "find" | "flatMap"
    )
    .then_some((call, collection))
}
fn writes(body: Node, src: &str, receiver: &str, field: &str, leaf: &str) -> Option<()> {
    let root = *arguments::formals(body.parent()?, src, false)?.first()?;
    let mut stack = vec![body];
    let mut cursor = body.walk();
    while let Some(n) = stack.pop() {
        stack.extend(n.named_children(&mut cursor));
        if !matches!(
            n.kind(),
            "assignment_expression" | "assignment_statement" | "assignment"
        ) {
            continue;
        }
        let lhs = n.child_by_field_name("left")?;
        if lhs.next_sibling()?.kind() != "=" {
            continue;
        }
        let Some((base, id)) = member(lhs) else {
            continue;
        };
        if text(id, src) != field {
            continue;
        }
        let (object, prop) = member(source_of(base, n, src)?)?;
        if text(prop, src) != receiver {
            return None;
        }
        if let Some(callback) = nested(body, n) {
            let (iteration, collection) = iteration(callback, object, src)?;
            let value = source_of(collection, iteration, src)?;
            return supplied(value, src, leaf, root).then_some(());
        }
        return (text(object, src) == root
            && supplied(n.child_by_field_name("right")?, src, leaf, root))
        .then_some(());
    }
    None
}

fn requested(name: &str, intent: &Intent) -> bool {
    let mut seen = false;
    words(name, |word| {
        let stem = term(word);
        seen |= stem.len() >= 5
            && intent
                .terms
                .iter()
                .any(|t| t == &stem || t.strip_suffix("li") == Some(&stem));
    });
    seen
}

pub(super) fn follow(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions,
    allowed: &HashSet<PathBuf>,
) -> Option<()> {
    let hit = out.first()?;
    if out.len() > 4
        || hit.code.len() > 2400
        || out.len() >= options.max_results.unwrap_or(usize::MAX)
    {
        return None;
    }
    let reader = docs.iter().take(32).find(|d| {
        d.lines == hit.lines
            && d.path.as_path() == Path::new(&hit.file)
            && !d.test
            && !d.ambiguous
            && d.code.len() < 4000
    })?;
    let (receiver, field) = read(reader, hit, intent)?;
    let (src, tree) = reader.snapshot()?;
    let prior = predecessors(tree.root_node(), src, &reader.name);
    if prior.is_empty() {
        return None;
    }
    let imports = related::resolve(&reader.path, allowed, tree.root_node(), src);
    let usable = |d: &Candidate| {
        !d.test
            && !d.ambiguous
            && d.owner.is_empty()
            && allowed.contains(d.path.as_ref())
            && d.code.len() <= 2000
            && d.lines.1 - d.lines.0 < 32
            && !cooccurrence::overlap(d, out)
    };
    let mut pair = None;
    for d in docs.iter().take(64).filter(|d| {
        d.path != reader.path
            && d.code.contains(&field)
            && usable(d)
            && imports.iter().any(|imp| {
                imp.file == *d.path && imp.symbol == d.name && prior.contains(imp.local.as_str())
            })
    }) {
        let mut callees = docs.iter().take(160).filter(|target| {
            target.path != d.path
                && usable(target)
                && requested(&target.name, intent)
                && d.calls
                    .iter()
                    .any(|(name, member, _)| !member && name == &target.name)
                && selector::connected::import_site(d, target, allowed).is_some()
        });
        let Some(leaf) = callees.next() else { continue };
        if d.with_body(|body, src| writes(body, src, &receiver, &field, &leaf.name))
            .is_none()
        {
            continue;
        }
        if callees.next().is_some() || pair.replace([d, leaf]).is_some() {
            return None;
        }
    }
    let selected = pair?;

    for d in selected {
        let h = result(d, ContextRole::Related, intent);
        if out.len() >= options.max_results.unwrap_or(usize::MAX)
            || !fits_page(out, None, &h.code, options)
        {
            break;
        }
        out.push(h);
    }

    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn common_caller_checks_order_and_reassignment() {
        for (steps, expected) in [
            ("prepare(v); return show(v)", true),
            ("show(v); prepare(v)", false),
            ("prepare(w); return show(v)", false),
            ("if(w) prepare(v); else show(v)", false),
            ("w ? prepare(v) : show(v)", false),
            ("prepare(v); v = newer; return show(v)", false),
            ("prepare(v); return () => show(v)", false),
        ] {
            let src = format!("function process(v,w) {{ {steps} }}");
            let tree = get_or_parse_tree_pooled("calls.js", &src, "js").unwrap();
            assert_eq!(
                predecessors(tree.root_node(), &src, "show").contains("prepare"),
                expected,
                "{src}"
            );
        }
    }
    #[test]
    fn distinguish_callback_source_from_a_nearby_call() {
        for (value, expected) in [
            ("choose(source)", true),
            ("choose(other)", false),
            ("other", false),
        ] {
            let src=format!("function prepare(source) {{ choose(source); const rows = {value}; rows?.forEach(entry => {{ const state = entry.meta; state.active = true; }}); }}");
            let tree = get_or_parse_tree_pooled("source.js", &src, "js").unwrap();
            let body = tree
                .root_node()
                .named_child(0)
                .unwrap()
                .child_by_field_name("body")
                .unwrap();
            assert_eq!(
                writes(body, &src, "meta", "active", "choose").is_some(),
                expected,
                "{src}"
            );
        }
    }
}
