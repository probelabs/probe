//! Compare short paths between requested operations before spending spare
//! space. A lexical relationship does not prove runtime dispatch.
use super::*;
use crate::search::search_output::{compact_rows, is_function, is_guard};
use support::text;

#[path = "structure.rs"]
mod structure;
#[path = "traversal.rs"]
mod traversal;
pub(in crate::search::definitions) use structure::uses_state;
pub(in crate::search::definitions) use traversal::{append as trace_visible, package};

// Keep the identifier and invocation sets separate. Only observed syntax
// can corroborate a call. Never count a comment, literal or nested function.
#[derive(Default)]
struct Facts<'a> {
    ids: HashSet<&'a str>,
    arguments: HashSet<&'a str>,
    members: HashSet<&'a str>,
    fields: HashSet<&'a str>,
    calls: HashSet<&'a str>,
    direct: HashSet<&'a str>,
    qualified: Vec<(&'a str, &'a str)>,
    sites: Vec<usize>,
    receivers: Vec<(&'a str, &'a str)>,
}

fn facts<'a>(d: &'a Candidate, shown: Option<&HashSet<usize>>) -> Option<Facts<'a>> {
    collect_facts::<false>(d, shown)
}

// Only first-page keyword selection needs argument and member sets.
fn collect_facts<'a, const EXTRA: bool>(
    d: &'a Candidate,
    shown: Option<&HashSet<usize>>,
) -> Option<Facts<'a>> {
    let (src, tree) = d.snapshot()?;
    let decl = support::focus_node(tree.root_node(), d.lines)?;
    if decl.has_error() || text(wrapper(decl), src) != d.code {
        return None;
    }
    let mut f = Facts::default();
    // A visible other.run cannot stand in for an omitted self.run.
    for &site in &d.direct {
        let (name, _, offset) = &d.calls[site];
        if shown.is_none_or(|rows| rows.contains(&(d.lines.0 + offset))) {
            f.sites.push(site);
            f.direct.insert(name);
        }
    }
    let mut pending = vec![decl.child_by_field_name("body")?];
    let mut cursor = decl.walk();
    while let Some(n) = pending.pop() {
        let kind = n.kind();
        if kind.contains("comment")
            || kind.contains("string")
            || kind.contains("lambda")
            || is_function(kind)
        {
            continue;
        }
        if kind.ends_with("identifier")
            && shown.is_none_or(|lines| lines.contains(&(n.start_position().row + 1)))
        {
            let id = text(n, src);
            f.ids.insert(id);
            let Some(parent) = n.parent() else { continue };
            if parent.kind() == "scoped_identifier"
                && parent.child_by_field_name("name") == Some(n)
                && parent
                    .parent()
                    .is_some_and(|c| c.child_by_field_name("function") == Some(parent))
            {
                if let Some(scope) = parent.child_by_field_name("path") {
                    f.qualified.push((id, text(scope, src)));
                }
            }
            let func = if ["field", "attribute", "property"]
                .iter()
                .any(|s| parent.child_by_field_name(s) == Some(n))
            {
                parent
            } else {
                n
            };
            if EXTRA && func != n {
                f.members.insert(id);
                // A shared method such as len() says nothing about which
                // field was read. Require a direct field on this instance.
                if ["object", "value"].iter().any(|field| {
                    func.child_by_field_name(field)
                        .is_some_and(|base| matches!(text(base, src), "self" | "this"))
                }) && !func
                    .parent()
                    .is_some_and(|p| p.child_by_field_name("function") == Some(func))
                {
                    f.fields.insert(id);
                }
            }
            if EXTRA
                && func
                    .parent()
                    .is_some_and(|args| matches!(args.kind(), "argument_list" | "arguments"))
            {
                f.arguments.insert(id);
            }
            if func
                .parent()
                .is_some_and(|p| p.child_by_field_name("function") == Some(func))
                || parent.child_by_field_name("method") == Some(n) && parent.kind() == "call"
                || (kind == "identifier"
                    && parent.kind() == "method_invocation"
                    && parent.child_by_field_name("name") == Some(n))
            {
                if let Some(object) = func
                    .child_by_field_name("object")
                    .or_else(|| func.child_by_field_name("operand"))
                    .or_else(|| {
                        func.child_by_field_name("value")
                            .filter(|_| func.kind() == "field_expression")
                    })
                {
                    f.receivers.push((id, text(object, src)));
                }
                if parent.kind() == "call" {
                    if parent
                        .parent()
                        .is_some_and(|p| p.child_by_field_name("left") == Some(parent))
                    {
                        continue;
                    }
                    if let Some(receiver) = parent.child_by_field_name("receiver") {
                        f.receivers.push((id, text(receiver, src)));
                    }
                }
                f.calls.insert(id);
            }
        }
        pending.extend(n.named_children(&mut cursor));
    }
    Some(f)
}

// Suggestions can point to other definitions without claiming a call
// edge. Only use invocations whose names survived source compaction.
pub(in crate::search::definitions) fn visible_calls<'a>(
    d: &'a Candidate,
    hit: &SearchResult,
) -> Option<HashSet<&'a str>> {
    let shown = within::visible(hit, d)?;
    Some(facts(d, Some(&shown))?.calls)
}

pub(in crate::search::definitions) fn visible_references<'a>(
    d: &'a Candidate,
    hit: &SearchResult,
    calls: &mut HashSet<&'a str>,
    arguments: &mut HashSet<&'a str>,
) {
    let Some(rows) = within::visible(hit, d) else {
        return;
    };
    if let Some(f) = collect_facts::<true>(d, Some(&rows)) {
        calls.extend(f.calls);
        arguments.extend(f.arguments);
    }
}

// A shared field read is evidence for a small neighboring method only
// within one owner. Match the actual field, not receivers or local names.
pub(in crate::search::definitions) fn shares_member(
    d: &Candidate,
    a: &Candidate,
    hit: &SearchResult,
) -> bool {
    let Some(rows) = within::visible(hit, a) else {
        return false;
    };
    collect_facts::<true>(a, Some(&rows)).is_some_and(|x| {
        collect_facts::<true>(d, None).is_some_and(|y| !x.members.is_disjoint(&y.members))
    })
}

// A Ruby instance variable can corroborate a matching class name. A
// constant receiver needs an actual module export, not an instance method.
fn ruby_receiver(d: &Candidate, receiver: &str) -> bool {
    if let Some(field) = receiver.strip_prefix('@') {
        return d.kind == "method" && !d.owner.is_empty() && field.eq_ignore_ascii_case(&d.owner);
    }
    if !d.owner.is_empty() || !receiver.starts_with(char::is_uppercase) {
        return false;
    }
    d.with_body(|body, src| {
        let list = body.parent()?.parent()?;
        let module = list.parent()?;
        if module.kind() != "module" || text(module.child_by_field_name("name")?, src) != receiver {
            return None;
        }
        let mut cursor = list.walk();
        for item in list.named_children(&mut cursor) {
            if item.kind() != "call"
                || item
                    .child_by_field_name("method")
                    .is_none_or(|m| text(m, src) != "module_function")
            {
                continue;
            }
            if let Some(args) = item.child_by_field_name("arguments") {
                let mut c = args.walk();
                if args
                    .named_children(&mut c)
                    .any(|arg| text(arg, src).strip_prefix(':') == Some(&d.name))
                {
                    return Some(());
                }
            }
        }
        None
    })
    .is_some()
}

pub(in crate::search::definitions) fn local(a: &Candidate, b: &Candidate) -> bool {
    if a.path == b.path {
        return true;
    }
    if a.path.parent() != b.path.parent() || a.path.extension() != b.path.extension() {
        return false;
    }
    if a.path.extension().is_some_and(|s| s == "go") {
        let package = |d: &Candidate| {
            let (src, tree) = d.snapshot()?;
            related::go_package(tree.root_node(), src).map(str::to_owned)
        };
        return package(a).is_some_and(|p| Some(p) == package(b));
    }
    true
}

pub(in crate::search::definitions) fn shadowed(body: Node<'_>, src: &str, owner: &str) -> bool {
    std::iter::successors(body.parent(), |n| n.parent()).any(|n| {
        // Go receiver type arguments declare parameters in method scope.
        if let Some(receiver) = n.child_by_field_name("receiver") {
            let mut stack = vec![receiver];
            let mut cursor = receiver.walk();
            while let Some(node) = stack.pop() {
                if node.kind() == "type_arguments"
                    && node
                        .named_children(&mut cursor)
                        .any(|arg| text(arg, src) == owner)
                {
                    return true;
                }
                stack.extend(node.named_children(&mut cursor));
            }
        }
        n.child_by_field_name("type_parameters")
            .is_some_and(|params| {
                // A constraint or trait bound is not a new binding. Go can
                // declare multiple parameters with the same constraint.
                let mut cursor = params.walk();
                for param in params.named_children(&mut cursor) {
                    let mut child = param.walk();
                    if param
                        .children_by_field_name("name", &mut child)
                        .any(|id| text(id, src) == owner)
                    {
                        return true;
                    }
                }
                false
            })
    })
}

pub(in crate::search::definitions) fn typed(d: &Candidate, owner: &str) -> bool {
    if owner.is_empty() || !d.signature.contains(owner) {
        return false;
    }
    d.with_body(|body, src| {
        if shadowed(body, src, owner) {
            return None;
        }
        let decl = body.parent()?;
        let ty = decl
            .child_by_field_name("result")
            .or_else(|| decl.child_by_field_name("return_type"))?;
        // TypeScript wraps the declared return type together with its colon.
        let ty = if ty.kind() == "type_annotation" {
            let mut cursor = ty.walk();
            let mut children = ty.named_children(&mut cursor).filter(|n| !n.is_extra());
            let only = children.next()?;
            if children.next().is_some() {
                return None;
            }
            only
        } else {
            ty
        };
        if text(ty, src).trim_start_matches(['*', '&']) == owner {
            return Some(());
        }
        // For related source, allow a returned borrow to name its base type.
        // Never erase type or const arguments, even on a unique result.
        if ty.kind() != "generic_type" || text(ty.child_by_field_name("type")?, src) != owner {
            return None;
        }
        let args = ty.child_by_field_name("type_arguments")?;
        let mut params = related::commonjs::named(args)
            .filter(|n| !n.is_extra())
            .peekable();
        (params.peek().is_some() && params.all(|n| n.kind() == "lifetime")).then_some(())
    })
    .is_some()
}

// For an explicit comparison only, a Go factory may also report an
// error. This does not make a multi-value call a valid method receiver.
fn produces(d: &Candidate, owner: &str) -> bool {
    if typed(d, owner) {
        return true;
    }
    if d.kind != "function_declaration" || !d.signature.contains(owner) {
        return false;
    }
    d.with_body(|body, src| {
        let result = body.parent()?.child_by_field_name("result")?;
        if result.kind() != "parameter_list" || shadowed(body, src, owner) {
            return None;
        }
        let mut outputs = related::commonjs::named(result).filter(|n| !n.is_extra());
        let value = outputs.next()?;
        let error = outputs.next()?;
        let plural = |p: Node| {
            p.children_by_field_name("name", &mut p.walk())
                .nth(1)
                .is_some()
        };
        if outputs.next().is_some()
            || plural(value)
            || plural(error)
            || text(error.child_by_field_name("type")?, src) != "error"
        {
            return None;
        }
        let ty = value.child_by_field_name("type")?;
        let ty = if ty.kind() == "pointer_type" {
            related::commonjs::named(ty).find(|n| !n.is_extra())?
        } else {
            ty
        };
        (ty.kind() == "type_identifier" && text(ty, src) == owner).then_some(())
    })
    .is_some()
}

// The user can ask for a method of an input type alongside the operation
// that consumes it. This supports a comparison, not a resolved invocation.
pub(in crate::search::definitions) fn takes(d: &Candidate, owner: &str) -> bool {
    if owner.is_empty() || !d.signature.contains(owner) {
        return false;
    }
    d.with_body(|body, src| {
        if shadowed(body, src, owner) {
            return None;
        }
        let params = body.parent()?.child_by_field_name("parameters")?;
        let mut cursor = params.walk();
        for p in params.named_children(&mut cursor) {
            if let Some(ty) = p.child_by_field_name("type") {
                if text(ty, src).trim_start_matches(['*', '&']) == owner {
                    return Some(());
                }
            }
        }
        None
    })
    .is_some()
}

fn excerpt(d: &Candidate, intent: &Intent, names: &[&str], reason: Reason) -> Option<SearchResult> {
    if let Reason::Importer(site) = reason {
        let (name, _, offset) = d.calls.get(site)?;
        let line = d.lines.0 + offset;
        let mut hit = result(d, ContextRole::Related, intent);
        if d.lines.1 - d.lines.0 >= FULL_LINES || count_block_tokens(&d.code) > 520 {
            // Keep the decision that led here. An unrelated early return
            // cannot explain why the requested helper is relevant.
            let keep = d
                .with_body(|body, _| edges::branch(body, line, line))
                .unwrap_or_else(|| line.saturating_sub(2)..=line + 2);
            hit.code = compact_rows(
                d.lines,
                d.code
                    .lines()
                    .enumerate()
                    .map(|(i, s)| (d.lines.0 + i, s))
                    .filter(|(n, _)| {
                        *n < d.lines.0 + d.signature.lines().count() || keep.contains(n)
                    }),
            );
        }
        return visible_calls(d, &hit)?
            .contains(name.as_str())
            .then_some(hit);
    }
    if reason == Reason::Caller {
        return edges::region(d, names, intent);
    }
    if d.lines.1 - d.lines.0 > FULL_LINES && reason == Reason::Operation && !d.owner.is_empty() {
        let guard = d.with_body(|body, _| {
            let mut cursor = body.walk();
            for n in body.named_children(&mut cursor) {
                if is_guard(n.kind())
                    && n.end_position().row - n.start_position().row < 6
                    && n.child_by_field_name("consequence").is_some_and(|block| {
                        let mut cursor = block.walk();
                        let returns = block
                            .named_children(&mut cursor)
                            .any(|c| c.kind() == "return_statement");
                        returns
                    })
                {
                    return Some(support::range(n));
                }
            }
            None
        });
        if let Some((lo, hi)) = guard {
            let mut hit = result(d, ContextRole::Related, intent);
            hit.code = compact_rows(
                d.lines,
                d.code
                    .lines()
                    .enumerate()
                    .map(|(i, s)| (i + d.lines.0, s))
                    .filter(|(n, _)| {
                        *n < d.lines.0 + d.signature.lines().count() || (lo..=hi).contains(n)
                    }),
            );
            return Some(hit);
        }
    }
    let (mut hit, _) = sections::prepare(d, intent, 520, 3200)?;
    if d.path.extension().is_some_and(|s| s == "py") {
        if let Some((lo, hi)) = d.with_body(regions::docstring) {
            let rows = prepared_lines(&hit)
                .filter_map(|(n, s)| Some((n?, s)))
                .filter(|(n, _)| !(lo..=hi).contains(n));
            hit.code = compact_rows(d.lines, rows);
        }
    }
    if reason == Reason::Decision && !visible_decision(d, &hit) {
        return None;
    }
    Some(hit)
}

// Sort by corroboration first. Lexical rank breaks ties within each tier.
#[derive(Ord, PartialOrd, Eq, PartialEq, Clone, Copy)]
enum Reason {
    Decision,
    Importer(usize),
    Requested,
    Caller,
    Qualified,
    Operation,
    Bridge,
    State,
}

struct Choice<'a> {
    docs: Vec<&'a Candidate>,
    priority: Reason,
}

// A CommonJS binding can refer to a function defined earlier in its
// module. Reject renames, spreads and other possible rebindings.
fn commonjs_import(
    caller: &Candidate,
    target: &Candidate,
    allowed: &HashSet<PathBuf>,
) -> Option<()> {
    use related::commonjs::{binding, export_value, named};
    // A reassigned declaration may no longer be the exported value.
    if !target.linkable
        || !caller.path.extension().is_some_and(|s| s == "js")
        || !target.owner.is_empty()
    {
        return None;
    }
    let (src, tree) = caller.snapshot()?;
    let (file, whole) = binding(
        tree.root_node(),
        src,
        &target.name,
        &caller.path,
        allowed,
        false,
    )?;
    if file != *target.path
        || !caller
            .calls
            .iter()
            .any(|(id, member, _)| !member && id == &target.name)
    {
        return None;
    }
    let (src, tree) = target.snapshot()?;
    let node = support::focus_node(tree.root_node(), target.lines)?;
    if wrapper(node).parent()? != tree.root_node() {
        return None;
    }
    let obj = export_value(tree.root_node(), src)?;
    // Also reject writes through conditional assignments and destructuring.
    // Outside the declaration and export, only ordinary calls are safe.
    if !related::commonjs::unambiguous(tree.root_node(), src, |n, id| {
        id != target.name
            || obj.byte_range().contains(&n.start_byte())
            || n.parent().is_some_and(|p| {
                p.child_by_field_name("name") == Some(n) && wrapper(p) == wrapper(node)
                    || p.kind() == "call_expression" && p.child_by_field_name("function") == Some(n)
            })
    }) {
        return None;
    }
    if whole {
        return (obj.kind() == "identifier" && text(obj, src) == target.name).then_some(());
    }
    // A module can wrap an exported function before exposing it. This
    // proves the local definition participates, not what the wrapper does.
    if obj.kind() != "object" {
        return None;
    }
    let mut found = false;
    for item in named(obj) {
        let key = match item.kind() {
            "comment" => continue,
            "shorthand_property_identifier" => item,
            "pair" => item.child_by_field_name("key")?,
            _ => return None,
        };
        if !matches!(
            key.kind(),
            "property_identifier" | "shorthand_property_identifier"
        ) {
            return None;
        }
        if text(key, src) != target.name {
            continue;
        }
        if found {
            return None;
        }
        found = true;
        if key != item {
            let value = item.child_by_field_name("value")?;
            let bound = if value.kind() == "call_expression" {
                related::commonjs::single(named(value.child_by_field_name("arguments")?))?
            } else {
                value
            };
            if bound.kind() != "identifier" || text(bound, src) != target.name {
                return None;
            }
        }
    }
    found.then_some(())
}

// Both the connected selector and the independent-name fallback must
// require the same evidence when a caller names a cross-file target.
pub(in crate::search::definitions) fn import_site(
    caller: &Candidate,
    target: &Candidate,
    allowed: &HashSet<PathBuf>,
) -> Option<usize> {
    if let Some((_, _, offset)) = caller
        .links
        .iter()
        .find(|(path, start, _)| path == &target.path && *start == target.lines.0)
    {
        if matches!(
            caller.path.extension().and_then(|e| e.to_str()),
            Some("js" | "ts" | "jsx" | "tsx")
        ) {
            let (src, tree) = target.snapshot()?;
            if support::uncertain_callable(tree.root_node(), src, &target.name) {
                return None;
            }
        }
        return caller
            .calls
            .iter()
            .position(|(id, _, row)| id == &target.name && row == offset);
    }
    commonjs_import(caller, target, allowed)?;
    caller
        .calls
        .iter()
        .position(|(id, member, _)| id == &target.name && !member)
}

// A comparison can request two operations that never call each other.
// Look for a common caller or a common delegated operation. These are
// candidates for reading together, never evidence of runtime dispatch.
fn complementary<'a>(
    requested: &[&'a Candidate],
    shown: &[(&Candidate, Facts<'_>)],
    counts: &HashMap<&str, usize>,
    names: &[&str],
    allowed: &HashSet<PathBuf>,
    choices: &mut Vec<Choice<'a>>,
) {
    let unique = |doc: &Candidate| counts.get(doc.name.as_str()) == Some(&1);
    let named_count = names
        .iter()
        .filter(|n| counts.contains_key(**n))
        .copied()
        .collect::<HashSet<_>>()
        .len();
    for (i, &d) in requested.iter().enumerate() {
        let owner = qualified::owner(d);
        let Some(f) = facts(d, None) else { continue };
        // When multiple receivers implement the same method, an explicit
        // receiver and a second requested name in its body distinguish it.
        if !owner.is_empty()
            && names.contains(&owner)
            && shown.iter().any(|(a, _)| {
                a.name == d.name
                    && a.owner != d.owner
                    && names.contains(&qualified::owner(a))
                    && (a.same_scope(d)
                        || d.path.extension().is_some_and(|s| s == "go") && local(a, d))
            })
            && f.calls
                .iter()
                .any(|id| *id != d.name && names.contains(id) && compound(id))
        {
            choices.push(Choice {
                docs: vec![d],
                priority: Reason::Qualified,
            });
            continue;
        }
        // Multiple explicit operations can be requested independently.
        // A bare method name does not determine its receiver. Require a
        // named type, or a unique top-level function in a related scope.
        let explicit_owner = !owner.is_empty() && names.contains(&owner);
        let same_scope = shown.iter().any(|(a, _)| {
            (names.contains(&a.name.as_str()) || names.contains(&qualified::owner(a)))
                && (a.same_scope(d)
                    || (d.path.extension().is_some_and(|s| s == "go") && local(a, d)))
        });
        let corroborated = f.ids.iter().any(|id| *id != d.name && names.contains(id));
        let unique_method = explicit_owner
            && !shown
                .iter()
                .any(|(a, _)| a.name == d.name && a.owner == d.owner);
        if same_scope
            && (unique_method && (named_count >= 3 || corroborated)
                || (unique(d)
                    && owner.is_empty()
                    && named_count >= 3
                    && (compound(&d.name) || corroborated)))
        {
            choices.push(Choice {
                docs: vec![d],
                priority: Reason::Requested,
            });
        }
        if !unique(d) {
            continue;
        }
        // A caller or one of two parallel operations may already be
        // visible. Check only invocations in those displayed lines.
        if compound(&d.name)
            && shown.iter().any(|(a, v)| {
                if d.path != a.path
                    && v.calls.contains(d.name.as_str())
                    && names.contains(&a.name.as_str())
                    && commonjs_import(a, d, allowed).is_some()
                {
                    return true;
                }
                !owner.is_empty()
                    && a.owner == d.owner
                    && a.same_scope(d)
                    && (f.direct.contains(a.name.as_str())
                        && f.calls.contains(a.name.as_str())
                        && named_count >= 3
                        && d.lines.1 - d.lines.0 < 12
                        || names.contains(&a.name.as_str())
                            && f.receivers.iter().any(|&(id, receiver)| {
                                compound(id)
                                    && names.contains(&id)
                                    && (receiver.starts_with("self.")
                                        || receiver.starts_with("this."))
                                    && v.receivers.contains(&(id, receiver))
                            }))
            })
        {
            choices.push(Choice {
                docs: vec![d],
                priority: Reason::Requested,
            });
        }
        // A requested helper may already be visible while its explicitly
        // requested importer is absent. Require the call in executable code.
        if compound(&d.name) {
            if let Some(site) = shown.iter().find_map(|(a, _)| {
                if !unique(a)
                    || !names.contains(&a.name.as_str())
                    || !compound(&a.name)
                    || a.path == d.path
                    || !f.calls.contains(a.name.as_str())
                {
                    return None;
                }
                import_site(d, a, allowed)
            }) {
                choices.push(Choice {
                    docs: vec![d],
                    priority: Reason::Importer(site),
                });
            }
        }
        for &peer in &requested[i + 1..] {
            if !unique(peer)
                || d.owner != peer.owner
                || !d.same_scope(peer)
                || !(compound(&d.name) || compound(&peer.name))
            {
                continue;
            }
            let common_caller = shown.iter().any(|(a, v)| {
                a.owner == d.owner
                    && a.same_scope(d)
                    && [d, peer].iter().all(|m| {
                        v.direct.contains(m.name.as_str()) && v.calls.contains(m.name.as_str())
                    })
            });
            let common_delegate = d.lines.1 - d.lines.0 < 12
                && peer.lines.1 - peer.lines.0 < 12
                && !owner.is_empty()
                && facts(peer, None).is_some_and(|other| {
                    f.receivers.iter().any(|&(id, receiver)| {
                        compound(id)
                            && names.contains(&id)
                            && (receiver.starts_with("self.") || receiver.starts_with("this."))
                            && other.receivers.contains(&(id, receiver))
                            && shown.iter().any(|(a, _)| {
                                a.name == id
                                    && if a.path == d.path {
                                        a.same_scope(d)
                                    } else {
                                        local(a, d)
                                    }
                            })
                    })
                });
            if common_caller || common_delegate {
                choices.push(Choice {
                    docs: vec![d, peer],
                    priority: Reason::Requested,
                });
            }
        }
    }
}

pub(in crate::search::definitions) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) {
    let [query] = options.queries else { return };
    let names: Vec<_> = query.split_whitespace().collect();
    let limit = options.max_results.unwrap_or(usize::MAX);
    if out.is_empty()
        || out.len() > limit
        || limit <= 1
        || !intent.question && !(3..=12).contains(&names.len())
    {
        return;
    }
    let pool = &docs[..docs.len().min(80)];
    let usable = |d: &Candidate| {
        d.eligible
            && !d.test
            && !d.ambiguous
            && !d.lexical_owner
            && d.code.len() <= 16000
            && d.lines.1 - d.lines.0 <= 160
            && d.lines.1 > d.lines.0
            && allowed.contains(&*d.path)
    };
    let named = |s: &str| names.contains(&s);
    let visible = |d: &Candidate| {
        out.iter().find(|h| {
            h.lines == d.lines
                && Path::new(&h.file) == d.path.as_path()
                && h.context_role != Some(ContextRole::Alternative)
        })
    };
    if intent.question {
        let mut paths = vec![];
        structure::propose(pool, &[], allowed, &usable, &visible, intent, &mut paths);
        commit(out, paths, options, intent, &[], limit);
        return;
    }
    let anchors: Vec<_> = pool
        .iter()
        .filter(|d| usable(d) && (named(&d.name) || named(qualified::owner(d))))
        .filter_map(|d| {
            let shown = within::visible(visible(d)?, d)?;
            Some((d, facts(d, Some(&shown))?))
        })
        .take(6)
        .collect();

    let mut candidates = Vec::new();
    // This count describes the ranked scope only. It suppresses obvious
    // collisions, but cannot establish identity without separate evidence.
    let mut counts = HashMap::new();
    for d in docs.iter().filter(|d| !d.test) {
        *counts.entry(d.name.as_str()).or_insert(0usize) += 1;
    }
    let requested: Vec<_> = pool
        .iter()
        .take(16)
        .filter(|d| {
            named(&d.name)
                && usable(d)
                && d.linkable
                && visible(d).is_none()
                && d.name.len() >= 3
                && d.code.len() <= FULL_BYTES
        })
        .collect();
    if !requested.is_empty() {
        let shown: Vec<_> = pool
            .iter()
            .take(24)
            .filter(|d| usable(d))
            .filter_map(|d| {
                let rows = within::visible(visible(d)?, d)?;
                Some((d, facts(d, Some(&rows))?))
            })
            .take(8)
            .collect();
        complementary(
            &requested,
            &shown,
            &counts,
            &names,
            allowed,
            &mut candidates,
        );
    }
    // Keep all ordinary proposals ahead of equally ranked comparisons.
    let comparisons = std::mem::take(&mut candidates);
    let anchored = if anchors.is_empty() { &[][..] } else { pool };
    for d in anchored {
        if !usable(d) || visible(d).is_some() || d.name.len() < 3 || !d.linkable {
            continue;
        }
        let name = d.name.as_str();
        let owner = qualified::owner(d);
        let explicit = named(name);
        let scoped = named(owner);
        if !explicit && !scoped {
            continue;
        }
        let primary = &docs[0];
        if explicit
            && scoped
            && !owner.is_empty()
            && d.path.extension().is_some_and(|s| s == "go")
            && local(primary, d)
            && primary.path != d.path
            && named(&primary.name)
            && edges::comparison(&out[0], primary, d, &names, allowed)
        {
            candidates.push(Choice {
                docs: vec![d],
                priority: Reason::Operation,
            });
            continue;
        }
        if anchors.iter().any(|(a, _)| a.name == name) {
            continue;
        }
        // A named factory and method can answer independent parts of
        // the request, in either order. Only the visible declaration's
        // own scope can disambiguate a namesake in a different file.
        if explicit
            && anchors.iter().any(|(a, _)| {
                let (factory, method) = if owner.is_empty() { (d, *a) } else { (*a, d) };
                let ty = qualified::owner(method);
                !ty.is_empty()
                    && factory.owner.is_empty()
                    && named(ty)
                    && named(&a.name)
                    && a.linkable
                    && a.same_scope(d)
                    && produces(factory, ty)
            })
            && !candidates
                .iter()
                .any(|choice| choice.docs.iter().any(|prev| prev.name == name))
        {
            candidates.push(Choice {
                docs: vec![d],
                priority: Reason::Operation,
            });
            continue;
        }
        let unique = counts.get(name) == Some(&1);
        if explicit && unique {
            let direct = anchors.iter().any(|(a, f)| {
                if !named(&a.name) || !f.calls.contains(name) {
                    return false;
                }
                if d.path.extension().is_some_and(|x| x == "rb") {
                    return a.path.extension() == d.path.extension()
                        && (local(a, d)
                            || d.path.parent() == Some(a.path.with_extension("").as_path()))
                        && f.receivers
                            .iter()
                            .any(|&(id, receiver)| id == name && ruby_receiver(d, receiver));
                }
                if a.owner == d.owner && a.same_scope(d) {
                    return f.direct.contains(name)
                        && (!owner.is_empty()
                            || siblings::body_evidence(d, intent).0.count_ones() >= 2);
                }
                false
            });
            let returned = !owner.is_empty()
                && anchors.iter().any(|(a, _)| {
                    named(&a.name)
                        && typed(a, owner)
                        && (a.same_scope(d)
                            || d.path.extension().is_some_and(|s| s == "go") && local(a, d))
                });
            if direct || returned {
                candidates.push(Choice {
                    docs: vec![d],
                    priority: Reason::Operation,
                });
                continue;
            }
        }
        if explicit
            && unique
            && compound(name)
            && !owner.is_empty()
            && anchors.iter().any(|(a, f)| {
                named(&a.name)
                    && !f.calls.contains(name)
                    && ((scoped
                        && qualified::owner(a) == owner
                        && (a.same_scope(d)
                            || a.path != d.path
                                && related::mentions_import(&a.path, &d.path, owner, allowed)))
                        || (compound(&a.name)
                            && (a.same_scope(d)
                                || d.path.extension().is_some_and(|s| s == "go") && local(a, d))
                            && takes(a, owner)))
            })
        {
            candidates.push(Choice {
                docs: vec![d],
                priority: Reason::Requested,
            });
            continue;
        }
        let Some(f) = facts(d, None) else { continue };
        let others = names
            .iter()
            .filter(|&&k| k != name && k != owner && f.ids.contains(k))
            .collect::<HashSet<_>>()
            .len();
        if explicit
            && scoped
            && others > 0
            && anchors
                .iter()
                .any(|(a, _)| named(&a.name) && a.same_scope(d))
        {
            candidates.push(Choice {
                docs: vec![d],
                priority: Reason::Qualified,
            });
            continue;
        }
        // Two explicitly requested methods may form their own pair
        // without either being directly called by the primary definition.
        if explicit
            && unique
            && d.code.len() <= FULL_BYTES
            && others >= 2
            && d.lines.1 - d.lines.0 < FULL_LINES
            && anchors.iter().any(|(a, _)| {
                named(&a.name)
                    && (a.same_scope(d)
                        || d.path.extension().is_some_and(|s| s == "go") && local(a, d))
            })
        {
            if let Some(m) = pool.iter().find(|m| {
                usable(m)
                    && m.linkable
                    && m.name != name
                    && named(&m.name)
                    && f.calls.contains(m.name.as_str())
                    && counts.get(m.name.as_str()) == Some(&1)
                    && m.lines.1 - m.lines.0 < FULL_LINES
                    && m.code.len() <= FULL_BYTES
                    && visible(m).is_none()
                    && (d.same_scope(m)
                        || d.path.extension().is_some_and(|s| s == "go") && local(d, m))
            }) {
                if excerpt(d, intent, &names, Reason::Requested)
                    .and_then(|hit| within::visible(&hit, d))
                    .and_then(|rows| facts(d, Some(&rows)))
                    .is_some_and(|vf| vf.calls.contains(m.name.as_str()))
                {
                    candidates.push(Choice {
                        docs: vec![d, m],
                        priority: Reason::Requested,
                    });
                }
            }
        }
        let dependencies = anchors
            .iter()
            .filter(|(a, _)| {
                named(&a.name)
                    && d.owner == a.owner
                    && a.same_scope(d)
                    && f.calls.contains(a.name.as_str())
                    && f.direct.contains(a.name.as_str())
            })
            .count();
        if scoped
            && dependencies > 0
            && others >= 2
            && (dependencies >= 2
                || d.lines.1 - d.lines.0 < 16 && siblings::body_evidence(d, intent).1)
        {
            candidates.push(Choice {
                docs: vec![d],
                priority: Reason::Caller,
            });
        }
        // A named entry and a visible operation can be separated by one
        // same-owner delegate. Offer the pair only when it fits together.
        if explicit
            && unique
            && !owner.is_empty()
            && compound(name)
            && d.path.extension().is_some_and(|s| s == "py")
        {
            for m in pool.iter().filter(|m| {
                usable(m)
                    && m.path == d.path
                    && m.owner == d.owner
                    && m.name != name
                    && f.direct.contains(m.name.as_str())
                    && f.calls.contains(m.name.as_str())
                    && visible(m).is_none()
            }) {
                // Require the two connecting calls in the actual excerpts.
                let shown = |doc| {
                    let hit = excerpt(doc, intent, &names, Reason::Bridge)?;
                    let rows = within::visible(&hit, doc)?;
                    facts(doc, Some(&rows))
                };
                if shown(d).is_some_and(|df| {
                    df.direct.contains(m.name.as_str()) && df.calls.contains(m.name.as_str())
                }) && shown(m).is_some_and(|mf| {
                    anchors.iter().any(|(a, _)| {
                        compound(&a.name)
                            && local(a, d)
                            && named(&a.name)
                            && mf.receivers.iter().any(|&(method, r)| {
                                method == a.name
                                    && r.strip_prefix("self.").is_some_and(|attr| {
                                        let ty = qualified::owner(a);
                                        let attr = attr.trim_start_matches('_');
                                        !attr.is_empty()
                                            && ty.to_lowercase().ends_with(&attr.to_lowercase())
                                    })
                            })
                            && related::mentions_import(
                                &m.path,
                                &a.path,
                                qualified::owner(a),
                                allowed,
                            )
                    })
                }) {
                    candidates.push(Choice {
                        docs: vec![d, m],
                        priority: Reason::Bridge,
                    });
                    break;
                }
            }
        }
    }
    candidates.extend(comparisons);
    commit(out, candidates, options, intent, &names, limit);
    let visible = |d: &Candidate| {
        out.iter().find(|h| {
            h.lines == d.lines
                && Path::new(&h.file) == d.path.as_path()
                && h.context_role != Some(ContextRole::Alternative)
        })
    };
    let mut paths = Vec::new();
    structure::propose(pool, &names, allowed, &usable, &visible, intent, &mut paths);
    if out.len() < limit && !docs[0].test && docs.len() <= 512 {
        missing_decision(
            pool,
            &anchors,
            &names,
            &counts,
            |d| usable(d) && !cooccurrence::overlap(d, out),
            intent,
            &mut paths,
        );
    }
    commit(out, paths, options, intent, &names, limit);
}

// A method can arrive after the first pass as a related result. Inspect
// only the displayed candidates once that selection has settled.
pub(in crate::search::definitions) fn receiver_header(
    out: &[SearchResult],
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) -> Option<SearchResult> {
    let [query] = options.queries else {
        return None;
    };
    let names: Vec<_> = query.split_whitespace().collect();
    if !(3..=12).contains(&names.len())
        || out.len() < 2
        || out.len() >= options.max_results.unwrap_or(usize::MAX)
    {
        return None;
    }
    let shown = docs
        .iter()
        .take(80)
        .filter(|d| {
            !d.test
                && d.linkable
                && !d.ambiguous
                && !d.lexical_owner
                && names.contains(&d.name.as_str())
                && heritage::language(&d.path).is_some()
        })
        .filter_map(|d| {
            let hit = out.iter().find(|h| {
                h.context_role != Some(ContextRole::Alternative)
                    && h.lines == d.lines
                    && Path::new(&h.file) == d.path.as_path()
            })?;
            Some((d, hit))
        })
        .take(6)
        .collect::<Vec<_>>();
    if shown.len() < 2 || !shown.iter().any(|(m, _)| !m.owner.is_empty()) {
        return None;
    }
    // Repeated calls need only one import check. Keep the bound on
    // syntax walks independent of the number of occurrences.
    let mut checked = HashSet::new();
    for &(caller, hit) in &shown {
        if caller.code.len() > 16000 {
            continue;
        }
        let Some(facts) = within::visible(hit, caller).and_then(|rows| facts(caller, Some(&rows)))
        else {
            continue;
        };
        for (name, receiver) in facts.receivers {
            if !names.contains(&name)
                || !names.contains(&receiver)
                || !checked.insert((&caller.path, caller.lines, name, receiver))
            {
                continue;
            }
            if checked.len() > 4 {
                return None;
            }
            for &(method, _) in &shown {
                if method.name == name && !method.owner.is_empty() {
                    if let Some(header) =
                        heritage::receiver_header(caller, receiver, method, allowed)
                    {
                        return Some(header);
                    }
                }
            }
        }
    }
    None
}

// A visible entry point can delegate a decision to another pair of
// ranked declarations. Select the caller and its target as a unit.
fn missing_decision<'a>(
    pool: &'a [Candidate],
    anchors: &[(&Candidate, Facts<'_>)],
    names: &[&str],
    counts: &HashMap<&str, usize>,
    usable: impl Fn(&Candidate) -> bool,
    intent: &Intent,
    paths: &mut Vec<Choice<'a>>,
) {
    let available = |d: &Candidate| {
        usable(d)
            && d.linkable
            && d.code.len() <= FULL_BYTES
            && d.lines.1 - d.lines.0 < 2 * FULL_LINES
    };
    let calls = |from: &Candidate, to: &Candidate, sites: &[usize]| {
        from.path == to.path
            && sites.iter().any(|&i| {
                let (name, member, _) = &from.calls[i];
                name == &to.name && evidence::invocation(from, to, i, *member)
            })
            && from.same_scope(to)
    };
    for target in pool.iter().skip(1).take(7) {
        if !available(target)
            || counts.get(target.name.as_str()) != Some(&1)
            || !anchors.iter().any(|(a, _)| a.path == target.path)
        {
            continue;
        }
        let named = names.contains(&target.name.as_str());
        let (bits, guard) = siblings::body_evidence(target, intent);
        if !guard || !named && (bits.count_ones() < 2 || target.name_hits < 1.) {
            continue;
        }
        if let Some(caller) = pool.iter().take(48).find(|c| {
            c.lines != target.lines
                && c.lines.1 - c.lines.0 < FULL_LINES
                && available(c)
                && calls(c, target, &c.direct)
                && siblings::body_evidence(c, intent).1
                && anchors.iter().any(|(a, f)| {
                    calls(a, c, &f.sites)
                        || !c.owner.is_empty()
                            && returned_owner(a, f, qualified::owner(c))
                            && a.same_scope(c)
                })
        }) {
            paths.push(Choice {
                docs: vec![caller, target],
                priority: Reason::Decision,
            });
        } else if named
            && target.owner.is_empty()
            && target.lines.1 - target.lines.0 < FULL_LINES
            && anchors
                .iter()
                .any(|(a, _)| a.owner.is_empty() && a.same_scope(target))
        {
            paths.push(Choice {
                docs: vec![target],
                priority: Reason::Decision,
            });
        }
    }
}

// A constructed owner can explain the result only if the anchor actually
// returns it. This does not prove the consumer will invoke any one method.
fn returned_owner(anchor: &Candidate, facts: &Facts<'_>, owner: &str) -> bool {
    if !facts.direct.contains(owner) {
        return false;
    }
    anchor
        .with_body(|body, src| {
            let call = terminal::returned(body.parent()?)?;
            let name = call.child_by_field_name("function")?;
            let line = name.start_position().row + 1;
            (text(name, src) == owner
                && facts.sites.iter().any(|&site| {
                    let (id, member, offset) = &anchor.calls[site];
                    !member && id == owner && anchor.lines.0 + offset == line
                }))
            .then_some(())
        })
        .is_some()
}

// Inspect the actual excerpt. A hidden branch or a guard inside an
// unrelated nested function cannot justify returning the outer function.
pub(in crate::search::definitions) fn visible_decision(d: &Candidate, hit: &SearchResult) -> bool {
    has_visible_guard(d, hit, |_| true)
}

pub(in crate::search::definitions) fn has_visible_guard(
    d: &Candidate,
    hit: &SearchResult,
    accept: impl Fn(usize) -> bool,
) -> bool {
    d.with_body(|body, src| {
        let rows = within::visible(hit, d)?;
        let lang = get_language_impl(d.path.extension()?.to_str()?)?;
        let mut pending = vec![(body, false)];
        let mut cursor = body.walk();
        let mut visible = false;
        while let Some((node, nested)) = pending.pop() {
            if lang.is_test_node(&node, src.as_bytes()) {
                return None;
            }
            let nested = nested || is_function(node.kind());
            let line = node.start_position().row + 1;
            visible |= !nested
                && (is_guard(node.kind())
                    || matches!(
                        node.kind(),
                        "expression_switch_statement"
                            | "expression_case"
                            | "type_switch_statement"
                            | "type_case"
                            | "switch_expression"
                            | "switch_rule"
                    ))
                && rows.contains(&line)
                && accept(line);
            pending.extend(node.named_children(&mut cursor).map(|n| (n, nested)));
        }
        visible.then_some(())
    })
    .is_some()
}

fn commit(
    out: &mut Vec<SearchResult>,
    mut candidates: Vec<Choice<'_>>,
    options: &SearchOptions<'_>,
    intent: &Intent,
    names: &[&str],
    limit: usize,
) {
    candidates.sort_by_key(|c| {
        std::cmp::Reverse(match c.priority {
            // Call offsets are source coordinates, never a ranking signal.
            Reason::Importer(_) => Reason::Operation,
            priority => priority,
        })
    });
    let mut slots = 2;
    for group in candidates {
        // A typed state transition and its small getters form one unit.
        // Keep the original two-slot budget and bound their aggregate size.
        let cost = if group.priority == Reason::State {
            if group.docs.len() > 4
                || group
                    .docs
                    .iter()
                    .map(|d| d.lines.1 - d.lines.0 + 1)
                    .sum::<usize>()
                    > FULL_LINES
                || group
                    .docs
                    .iter()
                    .map(|d| count_block_tokens(&d.code))
                    .sum::<usize>()
                    > 520
            {
                continue;
            }
            2
        } else {
            group.docs.len()
        };
        if slots < cost {
            continue;
        }
        // Stage both parts together. A half-visible bridge could consume
        // the last slot and hide the candidate that makes it relevant.
        let mut trial = out.clone();
        let mut valid = true;
        for d in &group.docs {
            let alt = trial.iter().position(|h| {
                h.context_role == Some(ContextRole::Alternative)
                    && h.lines.0 == d.lines.0
                    && Path::new(&h.file) == d.path.as_path()
            });
            if alt.is_none() && trial.len() >= limit
                || trial.iter().enumerate().any(|(i, h)| {
                    Some(i) != alt
                        && Path::new(&h.file) == d.path.as_path()
                        && d.lines.0 <= h.lines.1
                        && h.lines.0 <= d.lines.1
                })
            {
                valid = false;
                break;
            }
            let Some(hit) = excerpt(d, intent, names, group.priority)
                .filter(|h| fits_page(&trial, alt, &h.code, options))
            else {
                valid = false;
                break;
            };
            if hit.code.len() > 3200 || count_block_tokens(&hit.code) > 520 {
                valid = false;
                break;
            }
            if let Some(i) = alt {
                trial[i] = hit;
            } else {
                trial.push(hit);
            }
        }
        if valid {
            slots -= cost;
            *out = trial;
        }
        if slots == 0 {
            break;
        }
    }
}

#[cfg(test)]
mod return_type_tests {
    use super::*;

    #[test]
    fn fallible_factory_comparisons_require_one_result_and_one_error() {
        let intent = Intent {
            terms: vec![term("OpenView"), term("View")],
            related: HashMap::new(),
            identifier: None,
            forced: false,
            question: false,
            plain_name: false,
            actions: HashSet::new(),
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("view.go");
        for (sig, expected) in [
            ("(*View, error)", true),
            ("(v *View, err error)", true),
            ("(View, /* optional */ error)", true),
            ("(v, w *View, err error)", false),
            ("(View, bool)", false),
            ("(other.View, error)", false),
            ("(View, int, error)", false),
            ("(error, View)", false),
        ] {
            let src = format!("package ui\nfunc OpenView() {sig} {{ panic(0) }}\n");
            std::fs::write(&path, &src).unwrap();
            let docs = collect_definitions(&path, &src, &intent, false, None);
            assert_eq!(produces(&docs[0], "View"), expected, "{sig}");
            assert!(!typed(&docs[0], "View"), "{sig}");
        }
    }

    #[test]
    fn only_lifetimes_may_be_elided_for_the_returned_owner() {
        let intent = Intent {
            terms: vec![term("open_view"), term("View")],
            related: HashMap::new(),
            identifier: None,
            forced: false,
            question: false,
            plain_name: false,
            actions: HashSet::new(),
        };
        for (ty, owner, expected) in [
            ("View<'_>", "View", true),
            ("View<'a, 'b>", "View", true),
            ("View<u8>", "View<u8>", true),
            ("View<u8>", "View", false),
            ("View<'a, 3>", "View", false),
            ("foreign::View<'_>", "View", false),
            ("Option<View<'_>>", "View", false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("factory.rs");
            let src = format!("fn open_view(bytes: &[u8]) -> {ty} {{ todo!() }}\n");
            std::fs::write(&path, &src).unwrap();
            let docs = collect_definitions(&path, &src, &intent, false, None);
            let d = docs.iter().find(|d| d.name == "open_view").unwrap();
            assert_eq!(typed(d, owner), expected, "{ty} -> {owner}");
        }
    }
}
