//! Reorder only already-visible candidates. A replacement statement is
//! useful evidence but cannot guarantee runtime dispatch.
use super::*;

fn key(n: Node, src: &str, expected: &str) -> bool {
    match n.kind() {
        "string" => text(n, src).trim_matches(['\'', '"']) == expected,
        "property_identifier" | "identifier" => text(n, src) == expected,
        _ => false,
    }
}

fn reference<'a>(n: Node, src: &'a str, method: &str) -> Option<&'a str> {
    if !matches!(
        n.kind(),
        "member_expression" | "attribute" | "subscript_expression"
    ) {
        return None;
    }
    let prop = n
        .child_by_field_name("property")
        .or_else(|| n.child_by_field_name("attribute"))
        .or_else(|| n.child_by_field_name("index"))?;
    let object = n.child_by_field_name("object")?;
    key(prop, src, method).then(|| text(object, src))
}

fn property<'a>(n: Node<'a>, src: &str, expected: &str) -> Option<Node<'a>> {
    if n.kind() != "object" {
        return None;
    }
    // A descriptor can also have flags. Reject spreads, computed keys and
    // duplicate entries rather than guessing which value will survive.
    let mut value = None;
    for pair in named(n).filter(|n| !n.is_extra()) {
        let k = pair.child_by_field_name("key")?;
        if pair.kind() != "pair"
            || !matches!(k.kind(), "string" | "property_identifier")
            || text(k, src).contains('\\')
        {
            return None;
        }
        if key(k, src, expected) && value.replace(pair.child_by_field_name("value")?).is_some() {
            return None;
        }
    }
    value
}

fn assignment<'a>(n: Node<'a>, src: &'a str, method: &str) -> Option<(&'a str, Node<'a>)> {
    match n.kind() {
        "assignment" | "assignment_expression" => Some((
            reference(n.child_by_field_name("left")?, src, method)?,
            n.child_by_field_name("right")?,
        )),
        "call" | "call_expression" => {
            let op = text(n.child_by_field_name("function")?, src);
            let args = n.child_by_field_name("arguments")?;
            let receiver = text(args.named_child(0)?, src);
            let field = args.named_child(1)?;
            let value = match op {
                "Object.assign" if args.named_child_count() == 2 => property(field, src, method)?,
                "setattr" | "Reflect.set" | "Object.defineProperty"
                    if args.named_child_count() == 3
                        && field.kind() == "string"
                        && key(field, src, method) =>
                {
                    let v = args.named_child(2)?;
                    if op == "Object.defineProperty" {
                        property(v, src, "value")?
                    } else {
                        v
                    }
                }
                _ => return None,
            };
            Some((receiver, value))
        }
        _ => None,
    }
}

pub(in crate::search::definitions) fn find<'a>(
    member: &Member,
    docs: &'a [Candidate],
) -> Option<(&'a Candidate, SearchResult)> {
    let current = docs.first()?;
    if current.name != member.name || current.test || !current.eligible {
        return None;
    }
    let path = current.path.as_path();
    let python = language(path)?;
    let (src, tree) = related::parse(path)?;
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }
    let class = single(classes(root).filter(|n| class_name(*n, &src) == Some(member.scope)))?;
    let mut receivers = HashSet::from([member.scope]);
    if owner(current) != member.scope {
        let parent = base(class, &src)?;
        if owner(current) != parent {
            return None;
        }
        receivers.insert(parent);
    }
    let mut prototypes = HashSet::new();
    let mut found = None;
    for outer in named(root).filter(|n| n.start_byte() >= class.end_byte()) {
        let statement = unwrap_declaration(outer);
        if let Some((_, id)) = alias(statement, &src).filter(|(owner, _)| receivers.contains(owner))
        {
            if !python
                && statement
                    .child_by_field_name("value")
                    .is_some_and(|v| text(v, &src).ends_with(".prototype"))
            {
                prototypes.insert(id);
            } else {
                receivers.insert(id);
            }
        }
        let Some((object, rhs)) = assignment(statement, &src, member.name) else {
            continue;
        };
        let applies = if python {
            receivers.contains(object)
        } else {
            object
                .strip_suffix(".prototype")
                .is_some_and(|name| receivers.contains(name))
                || prototypes.contains(object)
        };
        if !applies {
            continue;
        }
        let owner = reference(rhs, &src, member.name)?;
        let owner = if python {
            owner
        } else {
            owner.strip_suffix(".prototype")?
        };
        if found.replace((owner, outer)).is_some() {
            return None;
        }
    }
    let (provider, site) = found?;
    let d = single(docs.iter().filter(|d| {
        d.path.as_path() == path
            && owner(d) == provider
            && d.name == member.name
            && d.eligible
            && !d.test
    }))?;
    if d.lines.1 - d.lines.0 >= FULL_LINES || d.code.len() > FULL_BYTES || current.lines == d.lines
    {
        return None;
    }
    let lines = support::range(site);
    let code = text(site, &src);
    if lines.0 != lines.1 || code.len() > 240 {
        return None;
    }
    let proof = SearchResult {
        file: path.to_string_lossy().into_owned(),
        lines,
        code: code.to_owned(),
        node_type: site.kind().to_owned(),
        context_role: Some(ContextRole::Related),
        ..Default::default()
    };
    Some((d, proof))
}

pub(in crate::search::definitions) fn reorder(
    out: &mut Vec<SearchResult>,
    (d, proof): (&Candidate, SearchResult),
    intent: &Intent,
    options: &SearchOptions,
) -> Option<()> {
    let first = out.first()?;
    if first.context_role != Some(ContextRole::Candidate)
        || first.owner_resolution.is_some()
        || out.len() < 2
        || out.len() >= options.max_results.unwrap_or(usize::MAX)
        || out.iter().skip(1).any(|r| {
            r.file != first.file
                || r.call_site.is_some()
                || !matches!(
                    r.context_role,
                    Some(ContextRole::Alternative | ContextRole::Support)
                )
        })
    {
        return None;
    }
    if first.file != proof.file {
        return None;
    }
    let index = out.iter().position(|r| {
        r.lines == d.lines
            && matches!(
                r.context_role,
                Some(ContextRole::Alternative | ContextRole::Support)
            )
    })?;
    if !fits_page(
        out,
        Some(index),
        &format!("{}\n{}", d.code, proof.code),
        options,
    ) {
        return None;
    }
    out[index] = result(d, ContextRole::Candidate, intent);
    out[0].context_role = Some(ContextRole::Alternative);
    // The previous candidate is already visible in full.
    out[0].matched_lines = Some(Vec::new());
    out.swap(0, index);
    out.push(proof);
    Some(())
}
