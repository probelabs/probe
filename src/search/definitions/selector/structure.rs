//! Query-local graph of visible calls and nearby declarations. A node is
//! identified by its source coordinates. Names are only a lookup index.
use super::*;

#[path = "receiver.rs"]
mod receiver;

struct NodeInfo<'a> {
    def: &'a Candidate,
    facts: Facts<'a>,
    visible: bool,
}

impl NodeInfo<'_> {
    fn same_owner(&self, next: &Self) -> bool {
        let (a, b) = (self.def, next.def);
        a.path == b.path
            && a.owner == b.owner
            && a.same_scope(b)
            && (a.owner.is_empty()
                || a.owner_range == b.owner_range
                || a.path.extension().is_some_and(|e| e == "go"))
    }

    fn calls(&self, next: &Self) -> bool {
        let (a, b) = (self.def, next.def);
        if !self.facts.calls.contains(b.name.as_str()) || !a.same_scope(b) {
            return false;
        }
        self.facts.direct.contains(b.name.as_str())
            && self.facts.sites.iter().any(|&site| {
                let (id, member, _) = &a.calls[site];
                id == &b.name
                    && if *member {
                        !a.owner.is_empty() && self.same_owner(next)
                    } else {
                        b.owner.is_empty() && !a.implicit_receiver()
                    }
            })
    }
}

// Match a common crate or parent trait import. Do not compare an identically
// spelled trait from another module or another crate.
fn root_trait(d: &Candidate) -> Option<(&Path, &str)> {
    let (src, tree) = d.snapshot()?;
    let decl = support::focus_node(tree.root_node(), d.lines)?;
    let item = decl.parent()?.parent()?;
    if item.parent()? != tree.root_node() || item.kind() != "impl_item" {
        return None;
    }
    let ty = item.child_by_field_name("trait")?;
    if ty.kind() != "type_identifier" {
        return None;
    }
    let name = text(ty, src);
    let mut cursor = tree.walk();
    let mut imports = tree
        .root_node()
        .named_children(&mut cursor)
        .filter_map(|n| {
            if n.kind() != "use_declaration" {
                return None;
            }
            let arg = n.child_by_field_name("argument")?;
            let path = text(arg.child_by_field_name("path")?, src);
            if let Some(id) = arg.child_by_field_name("name") {
                return (text(id, src) == name).then_some(path);
            }
            let list = arg.child_by_field_name("list")?;
            let mut c = list.walk();
            let found = list
                .named_children(&mut c)
                .any(|id| id.kind() == "identifier" && text(id, src) == name);
            found.then_some(path)
        });
    let path = imports.next()?;
    if imports.next().is_some() {
        return None;
    }
    match path {
        "super" if !d.path.ends_with("mod.rs") => return Some((d.path.parent()?, name)),
        "crate" => (),
        _ => return None,
    }
    let root = d
        .path
        .ancestors()
        .skip(1)
        .find(|dir| dir.file_name().is_some_and(|s| s == "src"))?;
    Some((root, name))
}

fn same_trait(a: &Candidate, b: &Candidate) -> bool {
    a.path.extension().is_some_and(|e| e == "rs")
        && root_trait(a).is_some_and(|ty| root_trait(b) == Some(ty))
}

// Compare the first self-call on both sides of a requested operation. In
// Rust the trait method and its inherent helper can be in separate impls.
// Require a unique declaration in the same module on the same concrete type.
fn delegate<'a>(a: &NodeInfo<'a>, pool: &'a [Candidate]) -> Option<&'a Candidate> {
    let source = a.def;
    let (_, site) = a
        .facts
        .sites
        .iter()
        .map(|&i| (i, &source.calls[i]))
        .filter(|(_, (name, member, _))| {
            *member && *name != source.name && a.facts.calls.contains(name.as_str())
        })
        .min_by_key(|(i, (_, _, offset))| (*offset, *i))?;
    let mut defs = pool
        .iter()
        .filter(|d| d.name == site.0 && d.owner == source.owner && d.same_scope(source));
    let d = defs.next()?;
    defs.next().is_none().then_some(d)
}

// A named Python import may be invoked inside a closure. This supports
// showing its definition, never a direct call edge from the outer function.
// Reject every other use of the name in this scope, including rebinding.
fn imported_callback(
    a: &Candidate,
    hit: &SearchResult,
    d: &Candidate,
    allowed: &HashSet<PathBuf>,
) -> bool {
    if !a.path.extension().is_some_and(|e| e == "py")
        || a.path == d.path
        || !hit.code.contains(&d.name)
    {
        return false;
    }
    a.with_body(|body, src| {
        let rows = within::visible(hit, a)?;
        let root = a.snapshot()?.1.root_node();
        if root.has_error() {
            return None;
        }
        let mut stack = vec![root];
        let mut cursor = body.walk();
        let mut found = false;
        while let Some(n) = stack.pop() {
            if n.kind() == "import_from_statement" && n.parent() == Some(root) {
                if text(n, src).contains('*') {
                    return None;
                }
                continue;
            }
            if n.kind() == "identifier" && text(n, src) == d.name {
                if n.parent()?.child_by_field_name("function") != Some(n) {
                    return None;
                }
                found |= rows.contains(&(n.start_position().row + 1));
            }
            stack.extend(n.named_children(&mut cursor));
        }
        (found
            && related::resolve(&a.path, allowed, root, src)
                .iter()
                .any(|i| i.file == *d.path && i.symbol == d.name && i.local == d.name))
        .then_some(())
    })
    .is_some()
}

pub(in crate::search::definitions) fn uses_state(
    caller: &Candidate,
    shown: &HashSet<usize>,
    target: &Candidate,
    allowed: &HashSet<PathBuf>,
) -> bool {
    facts(caller, Some(shown)).is_some_and(|f| {
        f.receivers.iter().any(|&(name, receiver)| {
            name == target.name
                && receiver::state_field(caller, receiver, target, allowed).is_some()
        })
    })
}

pub(super) fn propose<'a, 'b>(
    pool: &'a [Candidate],
    names: &[&str],
    allowed: &HashSet<PathBuf>,
    usable: impl Fn(&Candidate) -> bool,
    visible: impl Fn(&Candidate) -> Option<&'b SearchResult>,
    intent: &Intent,
    choices: &mut Vec<Choice<'a>>,
) {
    let named = |id: &str| names.contains(&id);
    let mut nodes = vec![];
    let mut by_name = HashMap::<&str, Vec<usize>>::new();
    for (rank, d) in pool.iter().enumerate() {
        if !usable(d) || !d.linkable {
            continue;
        }
        let hit = visible(d);
        if hit.is_none()
            && (d.lines.1 - d.lines.0 >= FULL_LINES
                || d.code.len() > FULL_BYTES
                || !(named(&d.name) || named(qualified::owner(d)) || rank < 12))
        {
            continue;
        }
        let rows = match hit {
            Some(hit) => {
                let Some(rows) = within::visible(hit, d) else {
                    continue;
                };
                Some(rows)
            }
            None => None,
        };
        let Some(info) = facts(d, rows.as_ref()) else {
            continue;
        };
        by_name.entry(&d.name).or_default().push(nodes.len());
        nodes.push(NodeInfo {
            def: d,
            facts: info,
            visible: hit.is_some(),
        });
    }
    let anchors = nodes.iter().filter(|n| n.visible).take(8);
    // The requested operation can be performed on an explicitly typed
    // field of a second requested owner. Include the state it consults
    // only from that very receiver and implementation, never by name alone.
    for source in anchors
        .clone()
        .filter(|a| !a.def.owner.is_empty() && named(&a.def.name))
    {
        for caller in nodes.iter().filter(|d| {
            !d.visible
                && !d.def.owner.is_empty()
                && named(qualified::owner(d.def))
                && d.def.owner != source.def.owner
        }) {
            let Some((_, receiver)) = caller.facts.receivers.iter().find(|&&(id, object)| {
                id == source.def.name
                    && receiver::state_field(caller.def, object, source.def, allowed).is_some()
            }) else {
                continue;
            };
            let Some(fields) = visible(source.def)
                .and_then(|h| within::visible(h, source.def))
                .and_then(|shown| collect_facts::<true>(source.def, Some(&shown)))
            else {
                continue;
            };
            let mut docs = vec![caller.def];
            for d in pool.iter().filter(|d| {
                d.owner_range == source.def.owner_range
                    && d.path == source.def.path
                    && d.owner == source.def.owner
                    && d.lines.1 - d.lines.0 <= 3
                    && d.linkable
                    && usable(d)
                    && visible(d).is_none()
                    && caller
                        .facts
                        .receivers
                        .contains(&(d.name.as_str(), receiver))
                    && source.def.same_scope(d)
            }) {
                if collect_facts::<true>(d, None)
                    .is_some_and(|g| !fields.fields.is_disjoint(&g.fields))
                {
                    docs.push(d);
                    // At most the first two ranked getters.
                    if docs.len() == 3 {
                        break;
                    }
                }
            }
            if docs.len() == 1 {
                continue;
            }
            // A local factory returning the exact caller type can establish
            // the initial state via an explicitly requested imported helper.
            let mut factories = nodes.iter().filter(|d| {
                d.def.owner.is_empty()
                    && d.def.same_scope(caller.def)
                    && typed(d.def, &caller.def.owner)
                    && receiver::initializes(d.def, receiver, source.def, names).is_some()
            });
            if let Some(factory) = factories.next() {
                if !factory.visible && factories.next().is_none() {
                    docs.insert(0, factory.def);
                }
            }
            choices.push(Choice {
                docs,
                priority: Reason::State,
            });
        }
    }
    if !intent.question {
        for (i, a) in anchors.clone().enumerate() {
            let owner = qualified::owner(a.def);
            if owner.is_empty() || !named(owner) || !named(&a.def.name) {
                continue;
            }
            for b in anchors.clone().skip(i + 1) {
                if b.def.name != a.def.name
                    || qualified::owner(b.def) == owner
                    || !named(qualified::owner(b.def))
                    || !same_trait(a.def, b.def)
                {
                    continue;
                }
                if let (Some(left), Some(right)) = (delegate(a, pool), delegate(b, pool)) {
                    let docs = vec![left, right];
                    if docs.iter().all(|d| {
                        usable(d)
                            && d.linkable
                            && visible(d).is_none()
                            && d.lines.1 - d.lines.0 < FULL_LINES
                            && d.code.len() <= FULL_BYTES
                    }) {
                        choices.push(Choice {
                            docs,
                            priority: Reason::Bridge,
                        });
                    }
                }
            }
        }
    }
    for d in nodes.iter().filter(|n| !n.visible) {
        let target = d.def;
        if intent.question {
            let owner = qualified::owner(target);
            let name_hits = term_mask(&target.name, &intent.terms);
            let mut strong = false;
            for a in anchors.clone() {
                if a.calls(d) {
                    strong |= target.name == a.def.name && name_hits > 0;
                }
                if !owner.is_empty()
                    && name_hits > 0
                    // Do not count a shared word in a type and its method twice.
                    && term_mask(owner, &intent.terms) & !name_hits != 0
                    && a.facts
                        .qualified
                        .iter()
                        .any(|&(id, ty)| id == target.name && ty == owner)
                    && a.def
                        .with_body(|body, src| (!shadowed(body, src, owner)).then_some(()))
                        .is_some()
                    && (a.def.same_scope(target)
                        || a.def.path.parent() == target.path.parent()
                            && anchors
                                .clone()
                                .any(|n| n.def.path == target.path && n.def.owner == target.owner))
                {
                    strong = true;
                }
            }
            if strong {
                choices.push(Choice {
                    docs: vec![target],
                    priority: Reason::Requested,
                });
            }
            continue;
        }
        let explicit = named(&target.name);
        let owner = qualified::owner(target);
        let requested_owner = !owner.is_empty() && named(owner);
        let mentions = d
            .facts
            .ids
            .iter()
            .any(|id| *id != target.name && *id != owner && named(id));
        // A visible caller in this file can already use one of two
        // requested helpers. Offer their joint path only when one actually
        // calls the other and there is no receiver guessing.
        if explicit && target.owner.is_empty() && compound(&target.name) {
            if let Some(peer) = d
                .facts
                .direct
                .iter()
                .filter(|id| named(id) && **id != target.name)
                .flat_map(|id| by_name.get(id).into_iter().flatten())
                .map(|&i| &nodes[i])
                .filter(|p| {
                    !p.visible
                        && p.def.owner.is_empty()
                        && compound(&p.def.name)
                        && d.calls(p)
                        && anchors.clone().any(|v| v.calls(p))
                })
                .min_by_key(|p| p.def.lines.0)
            {
                choices.push(Choice {
                    docs: vec![target, peer.def],
                    priority: Reason::Bridge,
                });
            }
        }
        for a in anchors.clone() {
            let source = a.def;
            let shared = d.facts.calls.iter().any(|id| {
                *id != target.name
                    && *id != source.name
                    && named(id)
                    && a.facts.calls.contains(id)
                    && d.facts.direct.contains(id)
                    && a.facts.direct.contains(id)
            });
            let paired = !owner.is_empty() && d.same_owner(a);
            let forward = a.calls(d);
            let backward = d.calls(a);
            let qualified = !owner.is_empty()
                && a.facts
                    .qualified
                    .iter()
                    .any(|&(name, ty)| name == target.name && ty == owner)
                && source.same_scope(target)
                && source
                    .with_body(|body, src| (!shadowed(body, src, owner)).then_some(()))
                    .is_some();
            // Two explicitly named implementations can be relevant even
            // when one is generic and dynamic dispatch is unknowable.
            let comparison = explicit
                && requested_owner
                && source.name == target.name
                && owner != qualified::owner(source)
                && named(qualified::owner(source))
                && same_trait(source, target);
            let imported = explicit
                && target.owner.is_empty()
                && mentions
                && named(&source.name)
                && visible(source).is_some_and(|h| imported_callback(source, h, target, allowed));
            if imported
                || comparison
                || explicit && receiver::matches(a, target)
                || explicit && (forward || qualified)
                || qualified && mentions
                // A wrapper can delegate to its more specific method. A
                // similarly named static operation alone is too weak.
                || forward && paired && named(&source.name)
                    && compound(&source.name) && target.name.starts_with(&source.name)
                || explicit
                    && backward
                    && (paired || target.owner.is_empty() && target.lines.1 - target.lines.0 < 8)
                || paired
                    && named(&source.name)
                    && (shared && explicit
                        || requested_owner
                            && mentions
                            && anchors.clone().any(|n| {
                                n.def.owner != target.owner
                                    && named(&n.def.name)
                                    && n.facts.receivers.iter().any(|&(name, object)| {
                                        name == target.name
                                            && n.facts
                                                .receivers
                                                .contains(&(source.name.as_str(), object))
                                    })
                            }))
            {
                choices.push(Choice {
                    docs: vec![target],
                    priority: Reason::Requested,
                });
                break;
            }
            if explicit && paired && named(&source.name) {
                // A method can delegate to a same-named module function.
                // Require the entire visible path to fit as a pair.
                if let Some(helper) = by_name[&target.name.as_str()]
                    .iter()
                    .map(|&j| &nodes[j])
                    .find(|h| !h.visible && h.def.owner.is_empty() && d.calls(h))
                {
                    choices.push(Choice {
                        docs: vec![target, helper.def],
                        priority: Reason::Requested,
                    });
                    break;
                }
            }
        }
    }
}
