//! Negative questions often describe a default arm or a caught error without
//! using the names of the concrete implementation or the exception.
use super::*;

fn overlap(out: &[SearchResult], d: &Candidate) -> bool {
    out.iter().any(|r| {
        Path::new(&r.file) == d.path.as_path() && r.lines.0 <= d.lines.1 && d.lines.0 <= r.lines.1
    })
}

// A module can choose the meaning of a free call before its caller runs.
// Only accept a single import and a handler binding the same local name.
// Never infer an edge from that name to either possible implementation.
fn imported_name<'a>(node: Node, src: &'a str) -> Option<&'a str> {
    if !matches!(node.kind(), "import_statement" | "import_from_statement") {
        return None;
    }
    let mut cursor = node.walk();
    let mut names = node.children_by_field_name("name", &mut cursor);
    let item = names.next()?;
    if names.next().is_some() {
        return None;
    }
    let local = item.child_by_field_name("alias").unwrap_or(item);
    support::text(local, src).split('.').next()
}

fn fallback_name<'a>(node: Node, src: &'a str) -> Option<&'a str> {
    if node.kind() != "try_statement"
        || node.has_error()
        || node.byte_range().len() > 768
        || support::range(node).1 - support::range(node).0 >= 12
    {
        return None;
    }
    let mut cursor = node.walk();
    let mut parts = node.named_children(&mut cursor).filter(|n| !n.is_extra());
    let body = parts.next()?;
    let handler = parts.next()?;
    if parts.next().is_some()
        || body.kind() != "block"
        || handler.kind() != "except_clause"
        || !matches!(
            support::text(handler.child_by_field_name("value")?, src),
            "ImportError" | "ModuleNotFoundError"
        )
    {
        return None;
    }
    fn only(block: Node<'_>) -> Option<Node<'_>> {
        let mut cursor = block.walk();
        let mut statements = block.named_children(&mut cursor).filter(|n| !n.is_extra());
        let first = statements.next()?;
        statements.next().is_none().then_some(first)
    }
    let name = imported_name(only(body)?, src)?;
    let alternative = only(
        handler
            .named_children(&mut handler.walk())
            .find(|n| n.kind() == "block")?,
    )?;
    let local = if let Some(import) = imported_name(alternative, src) {
        import
    } else {
        let assignment = support::unwrap_declaration(alternative);
        if assignment.kind() != "assignment" {
            return None;
        }
        support::text(assignment.child_by_field_name("left")?, src)
    };
    (name == local).then_some(name)
}

fn import_choice(best: &Candidate, visible: Option<&[usize]>) -> Option<SearchResult> {
    let path = best.path.as_path();
    if path.extension()? != "py" || best.ambiguous || best.direct.is_empty() {
        return None;
    }
    // The candidate's direct call indices already exclude local variables,
    // parameters, unconditional module bindings and nested function calls.
    let free: HashSet<_> = best
        .direct
        .iter()
        .filter_map(|&i| {
            let (name, member, line) = &best.calls[i];
            (!member && visible.is_none_or(|rows| rows.contains(line))).then_some(name.as_str())
        })
        .collect();
    if free.is_empty()
        || !path
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= 2 * 1024 * 1024)
    {
        return None;
    }
    let src = std::fs::read_to_string(path).ok()?;
    if !src.contains("ImportError") && !src.contains("ModuleNotFoundError") {
        return None;
    }
    let tree = get_or_parse_tree_pooled(&path.to_string_lossy(), &src, "py").ok()?;
    let root = tree.root_node();
    let caller = support::focus_node(root, best.lines)?;
    if support::text(wrapper(caller), &src) != best.code {
        return None;
    }
    let mut cursor = root.walk();
    let mut choice = None;
    let mut declared = HashSet::new();
    for item in root.named_children(&mut cursor) {
        if let Some(name) = fallback_name(item, &src).filter(|name| free.contains(name)) {
            if choice.is_some() {
                return None;
            }
            choice = Some((item, name));
        } else if let Some(id) = support::unwrap_declaration(item).child_by_field_name("name") {
            declared.insert(support::text(id, &src));
        }
    }
    let (node, name) = choice?;
    if declared.contains(name) {
        return None;
    }
    Some(SearchResult {
        file: path.to_string_lossy().into_owned(),
        lines: support::range(node),
        code: support::text(node, &src).into(),
        node_type: node.kind().into(),
        context_role: Some(ContextRole::Related),
        ..Default::default()
    })
}

// Preserve the page's existing definitions and session keys. The decision
// can use a spare slot after selection and must fit the normal final budget.
pub(super) fn append_import(
    out: &mut Vec<SearchResult>,
    best: &Candidate,
    visible: Option<&[usize]>,
) {
    if let Some(hit) = import_choice(best, visible) {
        if !out
            .iter()
            .any(|r| r.file == hit.file && r.lines.0 <= hit.lines.1 && hit.lines.0 <= r.lines.1)
        {
            out.push(hit);
        }
    }
}

pub(super) fn expand(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    query: &str,
) {
    let mut negative = false;
    words(query, |word| {
        negative |= matches!(
            word.to_ascii_lowercase().as_str(),
            "unknown"
                | "unrecognized"
                | "unsupported"
                | "unhandled"
                | "invalid"
                | "fallback"
                | "default"
                | "caught"
                | "catch"
                | "missing"
                | "unexpected"
        )
    });
    if !negative {
        return;
    }
    let best = &docs[0];
    let candidates = docs.iter().take(48).filter(|d| {
        !d.test
            && !d.ambiguous
            && d.path.extension() == best.path.extension()
            && d.score >= best.score * 0.45
            && d.code.len() <= FULL_BYTES
            && d.lines.1 - d.lines.0 < FULL_LINES
            && d.frequency.iter().filter(|&&f| f > 0.).count() >= 3
    });
    for policy in candidates
        .filter(|d| {
            ["default:", "_ =>", "except ", "catch"]
                .iter()
                .any(|k| d.code.contains(k))
        })
        .take(4)
    {
        let targets = adjacent::targets(policy, None);
        // Never claim runtime dispatch. A proposed implementation must have
        // independent evidence in a short body and an exact AST call or type
        // match. The pair must be in the same language and filtered pool.
        let target = docs
            .iter()
            .take(512)
            .filter(|d| {
                d.path.extension() == policy.path.extension()
                    && !d.test
                    && !d.ambiguous
                    && d.lines.1 - d.lines.0 < 20
                    && d.code.len() <= 1400
                    && d.path != policy.path
                    && !overlap(out, d)
            })
            .find(|d| {
                let implementation = targets.defaults.contains(&d.owner)
                    && (d.name_hits >= 1. || siblings::body_evidence(d, intent).0 != 0);
                let raises = targets.catches
                    && targets.calls.contains(&d.name)
                    && targets
                        .receivers
                        .get(&d.name)
                        .is_some_and(|r| r.contains(&d.owner))
                    && d.code.lines().any(|l| {
                        l.trim_start().starts_with("raise ") || l.trim_start().starts_with("throw ")
                    });
                implementation || raises
            });
        if let Some(d) = target {
            if !overlap(out, policy) {
                out.push(result(policy, ContextRole::Support, intent));
            }
            out.push(result(d, ContextRole::Support, intent));
            break;
        }
    }
}
