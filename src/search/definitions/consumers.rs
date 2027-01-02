//! A setting can have the same spelling as a method. Keep the declaration
//! first, then show decisions that consume the value. These are syntactic
//! references, never resolved call edges.
use super::*;
use crate::search::search_output::{compact_caller, compact_rows};
use support::{occurrences, range, text};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Use {
    Builder,
    TypedReceiver,
    Guard(usize),
    Dispatch,
}

struct Site {
    behavior: Use,
    owner: bool,
    span: (usize, usize),
    line: usize,
}

// Look for the matching field store in the setter or an object literal
// initialized by a call to the selected function. A parameter alone is
// weak evidence, particularly for function names that also name callbacks.
pub(super) fn stored(d: &Candidate, name: &str) -> bool {
    d.with_body(|body, src| {
        let func = body.parent()?;
        if d.name != name
            && func
                .child_by_field_name("parameters")
                .is_some_and(|params| lexical::mentions(text(params, src), name))
        {
            return None;
        }
        occurrences(body, src, name).find_map(|id| {
            let parent = id.parent()?;
            let key = parent
                .child_by_field_name("key")
                .or_else(|| parent.child_by_field_name("field"));
            if matches!(parent.kind(), "pair" | "field_initializer") && key == Some(id) {
                let value = parent.child_by_field_name("value")?;
                if d.name == name
                    || value
                        .child_by_field_name("function")
                        .is_some_and(|f| text(f, src) == name)
                {
                    return Some(());
                }
            }
            let (_, member) = field::member(parent)?;
            // Go wraps both sides in expression lists even with one field.
            let lhs = parent
                .parent()
                .filter(|p| p.kind() == "expression_list")
                .unwrap_or(parent);
            let assign = lhs.parent()?;
            (d.name == name
                && member == id
                && assign.kind().contains("assignment")
                && assign.child_by_field_name("left") == Some(lhs))
            .then_some(())
        })
    })
    .is_some()
}

fn condition(n: Node<'_>) -> Option<Node<'_>> {
    n.child_by_field_name("condition")
        .or_else(|| match n.kind() {
            "match_expression" | "switch_statement" => n.child_by_field_name("value"),
            _ => None,
        })
}

// Repeated tests in sibling cases explain how the same option changes
// the output for different inputs. Show the enclosing dispatch header
// and short, complete arms instead of an isolated nested condition.
fn dispatch(decision: Node, body: Node, src: &str, name: &str) -> Option<(usize, usize)> {
    let arm = std::iter::successors(decision.parent(), |p| p.parent())
        .take_while(|p| *p != body)
        .find(|p| {
            matches!(
                p.kind(),
                "match_arm" | "switch_case" | "switch_section" | "case_statement"
            )
        })?;
    let block = arm.parent()?;
    let outer = block.parent()?;
    if !matches!(outer.kind(), "match_expression" | "switch_statement") {
        return None;
    }
    let start = range(outer).0;
    let mut last = start;
    let mut reads = 0;
    for part in related::commonjs::named(block)
        .take(16)
        .filter(|n| !n.is_extra())
    {
        let (a, b) = range(part);
        if part.kind() != arm.kind() || b - a > 10 || b - start >= FULL_LINES {
            break;
        }
        last = b;
        if occurrences(part, src, name).any(|id| {
            id.parent()
                .and_then(field::member)
                .is_some_and(|(_, f)| f == id)
        }) {
            reads += 1;
        }
    }
    (reads >= 2 && last >= range(arm).1).then_some((start, last))
}

// Walk the receiver spine only. The owner in an unrelated argument,
// a string or a comment is not evidence about the constructed object.
fn builder(mut receiver: Node, src: &str, owner: &str) -> bool {
    if owner.is_empty() {
        return false;
    }
    for _ in 0..10 {
        if matches!(receiver.kind(), "identifier" | "type_identifier") {
            return text(receiver, src) == owner;
        }
        if let Some(f) = receiver.child_by_field_name("function") {
            receiver = f;
        } else if let Some((base, _)) = field::member(receiver) {
            receiver = base;
        } else if let Some(path) = receiver.child_by_field_name("path") {
            receiver = path;
        } else if let Some(ctor) = receiver.child_by_field_name("constructor") {
            receiver = ctor;
        } else {
            return false;
        }
    }
    false
}

fn getter(d: &Candidate, name: &str) -> bool {
    d.name == name
        && d.with_body(|body, src| {
            let params = body.parent()?.child_by_field_name("parameters")?;
            if params.named_child_count() != 0 || body.named_child_count() != 1 {
                return None;
            }
            let stmt = body.named_child(0)?;
            let value = stmt.named_child(0)?;
            (stmt.kind() == "return_statement"
                && (text(value, src) == name
                    || field::member(value).is_some_and(|(_, field)| text(field, src) == name)))
            .then_some(())
        })
        .is_some()
}

fn inspect(
    body: Node,
    src: &str,
    name: &str,
    owner: &str,
    same_owner: bool,
    has_getter: bool,
) -> Option<Site> {
    let func = body.parent()?;
    let param = func
        .child_by_field_name("parameters")
        .is_some_and(|params| {
            related::commonjs::named(params).any(|p| {
                arguments::simple_name(p, src) == Some(name)
                    && p.child_by_field_name("type")
                        .is_some_and(|t| lexical::mentions(text(t, src), name))
            })
        });
    occurrences(body, src, name)
        .filter_map(|id| {
            let access = id.parent()?;
            if std::iter::successors(Some(access), |n| n.parent())
                .take_while(|n| *n != body)
                .any(|n| within::nested_function(n) || n.kind().contains("lambda"))
            {
                return None;
            }
            let getter_call = has_getter
                && access.kind() == "method_invocation"
                && access.child_by_field_name("name") == Some(id)
                && access.child_by_field_name("arguments")?.named_child_count() == 0;
            let (object, field) = if getter_call {
                (access.child_by_field_name("object")?, id)
            } else {
                field::member(access)?
            };
            if !same_owner && matches!(text(object, src), "self" | "this") {
                return None;
            }
            let parent = access.parent()?;
            let called = parent.child_by_field_name("function") == Some(access);
            // Keep calls only where the receiver expression visibly
            // mentions the selected owner, e.g. a builder chain.
            if field == id && called && builder(object, src, owner) {
                let span = range(parent);
                return (span.1 - span.0 < 10).then_some(Site {
                    behavior: Use::Builder,
                    owner: false,
                    span,
                    line: range(id).0,
                });
            }
            let receiver = param && object == id && called;
            if !receiver && (field != id || called) {
                return None;
            }
            let mut n = access;
            let mut guard = None;
            let mut span = None;
            while n != body {
                let p = n.parent()?;
                if p.child_by_field_name("left") == Some(n) && p.kind().contains("assignment") {
                    return None;
                }
                if condition(p) == Some(n) {
                    guard = Some(p);
                }
                if guard.is_some() && condition(p).is_some() && range(p).1 - range(p).0 < 56 {
                    span = Some(range(p));
                }
                n = p;
            }
            let behavior = if let Some(decision) = guard {
                if let Some(group) = dispatch(decision, body, src, name) {
                    span = Some(group);
                    Use::Dispatch
                } else {
                    Use::Guard(exits(decision))
                }
            } else if receiver {
                Use::TypedReceiver
            } else {
                return None;
            };
            // A guard on the selected receiver is stronger evidence than
            // the shape or length of an unrelated object's branches.
            let matches_owner = !owner.is_empty()
                && (same_owner && matches!(text(object, src), "this" | "self")
                    || func
                        .child_by_field_name("parameters")
                        .is_some_and(|params| {
                            related::commonjs::named(params).any(|p| {
                                arguments::simple_name(p, src) == Some(text(object, src))
                                    && p.child_by_field_name("type")
                                        .is_some_and(|ty| lexical::mentions(text(ty, src), owner))
                            })
                        }));
            Some(Site {
                behavior,
                owner: matches_owner,
                span: span.unwrap_or_else(|| range(body)),
                line: range(id).0,
            })
        })
        .max_by_key(|s| (s.owner, s.behavior))
}

// Prefer guards that select outcomes over simple forwarding. Saturate
// early so a long validation routine cannot win by counting branches.
fn exits(decision: Node) -> usize {
    let mut stack = vec![decision];
    let mut exits = 0;
    let mut cursor = decision.walk();
    for _ in 0..512 {
        let Some(node) = stack.pop() else { break };
        if matches!(
            node.kind(),
            "return_statement" | "return_expression" | "throw_statement" | "raise_statement"
        ) {
            exits += 1;
            if exits == 2 {
                break;
            }
        }
        if !within::nested_function(node) {
            stack.extend(node.named_children(&mut cursor));
        }
    }
    exits
}

// Parameters passed to a method often depend on a local callback. Prefer
// the complete computation when only standalone comments make it long.
fn statements(d: &Candidate) -> Option<String> {
    if d.lines.1 - d.lines.0 > 128 {
        return None;
    }
    d.with_body(|body, src| {
        let mut stack = vec![body];
        let mut cursor = body.walk();
        let mut omit = HashSet::new();
        while let Some(n) = stack.pop() {
            if n.kind().contains("comment") {
                let before = src[..n.start_byte()].rsplit('\n').next()?;
                let after = src[n.end_byte()..].split('\n').next()?;
                if before.trim().is_empty() && after.trim().is_empty() {
                    omit.extend(range(n).0..=range(n).1);
                }
            } else {
                stack.extend(n.named_children(&mut cursor));
            }
        }
        let lines = d.code.lines().enumerate().filter_map(|(i, s)| {
            let row = d.lines.0 + i;
            (!omit.contains(&row)).then_some((row, s))
        });
        let code = compact_rows(d.lines, lines);
        (code.lines().count() <= FULL_LINES + 12 && code.len() <= 3200).then_some(code)
    })
}

fn preview(d: &Candidate, site: &Site, intent: &Intent) -> Option<SearchResult> {
    let mut hit = result(d, ContextRole::Related, intent);
    if site.span.1 - site.span.0 < 56 || d.lines.1 - d.lines.0 < FULL_LINES {
        hit.code = compact_rows(
            d.lines,
            d.code.lines().enumerate().filter_map(|(i, line)| {
                let n = d.lines.0 + i;
                (site.behavior != Use::Builder && d.lines.1 - d.lines.0 < FULL_LINES
                    || i < d.header_lines
                    || (site.span.0..=site.span.1).contains(&n)
                    || n == d.lines.1 && matches!(line.trim(), "}" | "};" | "});"))
                .then_some((n, line))
            }),
        );
    } else if let Some(code) = statements(d) {
        hit.code = code;
    } else {
        hit.context_role = Some(ContextRole::Focused);
        hit.matched_lines = Some(vec![site.line - d.lines.0]);
        hit.code = compact_caller(&hit, 40, 3200)?;
        hit.matched_lines = None;
        hit.context_role = Some(ContextRole::Related);
    }
    (hit.code.len() <= 4000).then_some(hit)
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    name: &str,
    intent: &Intent,
    options: &SearchOptions<'_>,
) {
    if !bare_compound(name) || options.max_results.is_some_and(|n| n <= out.len()) {
        return;
    }
    let best = &docs[0];
    let candidates: Vec<_> = docs
        .iter()
        .filter(|d| {
            d.eligible
                && !d.test
                && d.path.extension() == best.path.extension()
                && d.code.len() <= 32 * 1024
                && d.code.contains(name)
        })
        .take(32)
        .collect();
    let has_getter = candidates
        .iter()
        .any(|d| d.path == best.path && getter(d, name));
    if !has_getter
        && !candidates.iter().any(|d| {
            d.path == best.path
                && (d.name != name || d.lines == best.lines)
                && d.code.matches(name).nth(1).is_some()
                && stored(d, name)
        })
    {
        return;
    }
    let owner = qualified::owner(best);
    // A common type name in another file isn't evidence that `self`
    // reads our field. Tie that receiver to a local declaration, including
    // a visible alternative with a distinct implementation of its own.
    let declarations: Vec<_> = candidates
        .iter()
        .copied()
        .filter(|d| {
            d.name == name
                && qualified::owner(d) == owner
                && out
                    .iter()
                    .any(|r| Path::new(&r.file) == d.path.as_path() && r.lines.0 == d.lines.0)
        })
        .collect();
    let mut sites: Vec<_> = candidates
        .into_iter()
        .filter(|d| d.name != name)
        .filter_map(|d| {
            Some((
                d,
                d.with_body(|body, src| {
                    inspect(
                        body,
                        src,
                        name,
                        owner,
                        declarations.iter().any(|decl| same_receiver(d, decl)),
                        has_getter,
                    )
                })?,
            ))
        })
        .collect();
    if sites.iter().any(|(_, s)| s.owner) {
        sites.retain(|(_, s)| s.owner || s.behavior == Use::Builder);
    }
    sites.sort_by_key(|(d, site)| (std::cmp::Reverse(site.behavior), d.lines.1 - d.lines.0));
    let mut files = HashSet::new();
    for (d, s) in sites {
        if files.contains(&d.path) || out.iter().any(|h| roots::overlaps(h, &d.path, d.lines)) {
            continue;
        }
        if !navigation::readable(d, d.lines, false) {
            continue;
        }
        let Some(mut hit) = preview(d, &s, intent) else {
            continue;
        };
        if instantiation::cost(out, std::slice::from_ref(&hit), options).is_some_and(|n| n <= 750) {
            hit.rank = Some(out.len() + 1);
            out.push(hit);
            files.insert(&d.path);
            if files.len() == 2 {
                break;
            }
        }
    }
}

// Inherent Rust methods on the same concrete type can be spread across
// impls. Keep namespaces, trait implementations and specializations apart.
pub(super) fn same_receiver(d: &Candidate, other: &Candidate) -> bool {
    if d.kind == "function_item" && !edges::compatible_gates(d, other) {
        return false;
    }
    if d.same_type(other) {
        return true;
    }
    if d.kind != "function_item"
        || d.owner.is_empty()
        || d.owner != other.owner
        || !d.same_scope(other)
    {
        return false;
    }
    let receiver = |d: &Candidate| {
        d.with_body(|body, src| {
            let block = body.parent()?.parent()?.parent()?;
            if block.kind() != "impl_item" || block.child_by_field_name("trait").is_some() {
                return None;
            }
            Some(text(block.child_by_field_name("type")?, src).to_owned())
        })
    };
    receiver(d).is_some_and(|ty| receiver(other) == Some(ty))
}
