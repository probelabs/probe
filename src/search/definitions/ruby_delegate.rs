//! Complete a named operation across an explicit constant or superclass.
//! These are related declarations. Ruby dispatch can change at runtime.
use super::*;
use support::{range, text};

fn scope<'a>(node: Node<'_>, src: &'a str) -> Option<Vec<&'a str>> {
    let mut path = vec![];
    for n in std::iter::successors(node.parent(), |p| p.parent()) {
        match n.kind() {
            "class" | "module" => {
                let id = n.child_by_field_name("name")?;
                if id.kind() != "constant" {
                    return None;
                }
                path.push(text(id, src));
            }
            "body_statement" | "program" => (),
            _ => return None,
        }
    }
    Some(path)
}

fn arity(method: Node) -> Option<std::ops::RangeInclusive<usize>> {
    let mut min = 0;
    let mut max = 0;
    if let Some(params) = method.child_by_field_name("parameters") {
        for n in params
            .named_children(&mut params.walk())
            .filter(|n| !n.is_extra())
        {
            match n.kind() {
                "identifier" => min += 1,
                "optional_parameter" => (),
                _ => return None,
            }
            max += 1;
        }
    }
    Some(min..=max)
}

// Limit lookup to a nested constant or a parent in the same namespace.
// A simple name alone cannot resolve aliases or runtime rebinding.
fn stable(d: &Candidate, owner: &str) -> Option<()> {
    let (src, tree) = d.snapshot()?;
    let root = tree.root_node();
    if root.descendant_count() > 25000 {
        return None;
    }
    let mut stack = vec![root];
    let mut cursor = root.walk();
    while let Some(n) = stack.pop() {
        if n.kind().contains("assignment")
            && n.child_by_field_name("left")
                .is_some_and(|lhs| text(lhs, src).rsplit("::").next() == Some(owner))
            || n.kind() == "call"
                && n.child_by_field_name("method")
                    .is_some_and(|id| matches!(text(id, src), "const_set" | "remove_const"))
        {
            return None;
        }
        stack.extend(n.named_children(&mut cursor));
    }
    Some(())
}

struct Destination<'a> {
    path: Vec<&'a str>,
    name: &'a str,
    kind: &'static str,
    args: std::ops::RangeInclusive<usize>,
}

fn destination<'a>(
    caller: &'a Candidate,
    hit: &SearchResult,
    names: &[&str],
) -> Option<Destination<'a>> {
    let (method, src) = owner_context::method(caller)?;
    let mut path = scope(method, src)?;
    let rows = within::visible(hit, caller)?;
    let mut stack = vec![method.child_by_field_name("body")?];
    let mut cursor = method.walk();
    let mut found = None;
    while let Some(n) = stack.pop() {
        if matches!(
            n.kind(),
            "class" | "module" | "method" | "singleton_method" | "block" | "do_block" | "lambda"
        ) || n
            .child_by_field_name("operator")
            .is_some_and(|op| text(op, src) == "defined?")
        {
            continue;
        }
        stack.extend(n.named_children(&mut cursor));
        if n.kind() == "super"
            && method.kind() == "method"
            && names.contains(&caller.owner.as_str())
        {
            let site = n
                .parent()
                .filter(|p| p.child_by_field_name("method") == Some(n))
                .unwrap_or(n);
            if found.replace((site, None)).is_some() {
                return None;
            }
        } else if n.kind() == "call" {
            let (Some(receiver), Some(id)) = (
                n.child_by_field_name("receiver"),
                n.child_by_field_name("method"),
            ) else {
                continue;
            };
            if receiver.kind() == "constant"
                && names.contains(&text(receiver, src))
                && names.contains(&text(id, src))
                && found
                    .replace((n, Some((text(receiver, src), text(id, src)))))
                    .is_some()
            {
                return None;
            }
        }
    }
    let (site, constant) = found?;
    if !(range(site).0..=range(site).1).all(|r| rows.contains(&r)) {
        return None;
    }
    let args = if site.kind() == "super" {
        arity(method)?
    } else {
        let mut count = 0;
        if let Some(args) = site.child_by_field_name("arguments") {
            for a in related::commonjs::named(args).filter(|n| !n.is_extra()) {
                if matches!(
                    a.kind(),
                    "pair"
                        | "splat_argument"
                        | "hash_splat_argument"
                        | "block_argument"
                        | "forward_argument"
                ) {
                    return None;
                }
                count += 1;
            }
        }
        count..=count
    };
    let (name, kind) = if let Some((owner, name)) = constant {
        path.insert(0, owner);
        (name, "singleton_method")
    } else {
        let parent = method
            .parent()?
            .parent()?
            .child_by_field_name("superclass")?
            .named_child(0)?;
        if parent.kind() != "constant" {
            return None;
        }
        *path.first_mut()? = text(parent, src);
        (caller.name.as_str(), "method")
    };
    Some(Destination {
        path,
        name,
        kind,
        args,
    })
}

pub(super) fn follow(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) -> Option<()> {
    let hit = out.first()?;
    if Path::new(&hit.file).extension()? != "rb" {
        return None;
    }
    let names = roots::query_words(options)?;
    let caller = docs.iter().find(|d| {
        d.lines == hit.lines
            && d.path.as_path() == Path::new(&hit.file)
            && names.contains(&d.name.as_str())
    })?;
    let Destination {
        path,
        name,
        kind,
        args,
    } = destination(caller, hit, &names)?;
    let mut matches = docs
        .iter()
        .filter(|d| d.owner == path[0] && d.name == name && d.kind == kind);
    let target = matches.next()?;
    if matches.next().is_some() || !requested::small(target, allowed) {
        return None;
    }
    let (method, src) = owner_context::method(target)?;
    if scope(method, src)? != path
        || kind == "singleton_method" && method.child_by_field_name("object")?.kind() != "self"
    {
        return None;
    }
    let accepts = arity(method)?;
    if !accepts.contains(args.start()) || !accepts.contains(args.end()) {
        return None;
    }
    stable(caller, path[0])?;
    if target.path != caller.path {
        stable(target, path[0])?;
    }
    if !requested::show_related(out, target, intent, options) {
        return None;
    }
    // Memoized value: the complete body is a single assignment to an
    // instance variable with a bare identifier as its fallback.
    let body = method.child_by_field_name("body")?;
    let assignment = body.named_child(0)?;
    if body.named_child_count() != 1
        || method.child_by_field_name("parameters").is_some()
        || assignment.kind() != "operator_assignment"
        || assignment.child_by_field_name("left")?.kind() != "instance_variable"
        || text(assignment.child_by_field_name("operator")?, src) != "||="
    {
        return None;
    }
    let id = assignment.child_by_field_name("right")?;
    if id.kind() != "identifier" {
        return None;
    }
    let mut helpers = docs.iter().filter(|d| {
        d.path == target.path
            && d.owner_range == target.owner_range
            && d.kind == kind
            && d.name == text(id, src)
    });
    let helper = helpers.next()?;
    if helpers.next().is_none() && requested::small(helper, allowed) {
        let (node, _) = owner_context::method(helper)?;
        if node.child_by_field_name("parameters").is_none()
            && (kind == "method" || node.child_by_field_name("object")?.kind() == "self")
        {
            requested::show_related(out, helper, intent, options);
        }
    }
    Some(())
}
