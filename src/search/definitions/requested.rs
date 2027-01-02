//! One short, explicitly requested definition missing from the current page.
//! The evidence is a reason to show related source, not proof of dispatch.
use super::*;
use support::text;
mod binding;
pub(super) mod reverse;

// A method of the sole embedded type can sit below many unrelated backends
// sharing its name. Only follow a call on the receiver itself. A named field
// does not promote any methods.
fn embedded(caller: &Candidate, target: &Candidate) -> bool {
    if caller.path.extension().is_none_or(|e| e != "go")
        || caller.path.parent() != target.path.parent()
        || caller.owner.is_empty()
        || target.owner.is_empty()
        || caller.path.extension() != target.path.extension()
        || !caller.direct.iter().any(|&i| {
            let (name, member, _) = &caller.calls[i];
            *member && name == &target.name
        })
    {
        return false;
    }
    let Some((src, tree)) = caller.snapshot() else {
        return false;
    };
    let root = tree.root_node();
    let mut cursor = root.walk();
    for decl in root
        .named_children(&mut cursor)
        .filter(|n| n.kind() == "type_declaration")
    {
        let Some(spec) = decl.named_child(0).filter(|s| {
            !s.has_error()
                && s.child_by_field_name("name")
                    .is_some_and(|n| text(n, src) == caller.owner)
        }) else {
            continue;
        };
        let Some(fields) = spec
            .child_by_field_name("type")
            .filter(|n| n.kind() == "struct_type")
            .and_then(|n| n.named_child(0))
        else {
            return false;
        };
        let mut cursor = fields.walk();
        let mut bases = fields
            .named_children(&mut cursor)
            .filter(|n| n.kind() == "field_declaration" && n.child_by_field_name("name").is_none());
        return bases
            .next()
            .is_some_and(|base| text(base, src).trim_start_matches('*') == target.owner)
            && bases.next().is_none();
    }
    false
}

// Identifiers inside strings and comments are not evidence. A member use
// is contextual evidence only, not a resolved call.
#[derive(Clone, Copy)]
enum Reference {
    Member,
    Identifier,
    Folded,
}

fn mentions(d: &Candidate, name: &str, kind: Reference) -> bool {
    if !matches!(kind, Reference::Folded) && !d.code.contains(name) {
        return false;
    }
    d.with_body(|body, src| {
        let mut pending = vec![body];
        while let Some(n) = pending.pop() {
            if super::super::search_output::is_function(n.kind())
                || n.kind().contains("string")
                || n.kind().contains("comment")
            {
                continue;
            }
            if matches!(kind, Reference::Member) {
                if let Some(fun) = n.child_by_field_name("function") {
                    if ["attribute", "field", "property"].iter().any(|k| {
                        fun.child_by_field_name(k)
                            .is_some_and(|id| text(id, src) == name)
                    }) {
                        return Some(true);
                    }
                }
            } else if n.kind().ends_with("identifier")
                && (text(n, src) == name
                    || matches!(kind, Reference::Folded) && text(n, src).eq_ignore_ascii_case(name))
            {
                return Some(true);
            }
            let mut cursor = n.walk();
            pending.extend(n.named_children(&mut cursor));
        }
        None
    })
    .is_some()
}

// Follow at most one local export-star. The target must itself export
// the requested name. Never infer this link from an alias or package.
fn exported(file: &Path, target: &Candidate, allowed: &HashSet<PathBuf>) -> bool {
    if file == target.path.as_path() {
        return true;
    }
    let Some((src, tree)) = related::parse(file) else {
        return false;
    };
    let root = tree.root_node();
    let mut cursor = root.walk();
    let mut found = false;
    for n in root
        .named_children(&mut cursor)
        .filter(|n| n.kind() == "export_statement")
    {
        // An explicit export can override a wildcard, even after it.
        if n.has_error() {
            return false;
        }
        if !n.child(1).is_some_and(|child| child.kind() == "*") {
            if text(n, &src)
                .split(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '$'))
                .any(|id| id == target.name)
            {
                return false;
            }
            continue;
        }
        found |= n.child_by_field_name("source").is_some_and(|spec| {
            let spec = text(spec, &src).trim_matches(['\'', '"']);
            related::javascript_path(file, spec, allowed).as_ref() == Some(target.path.as_ref())
        });
    }
    found && related::direct_path(file, &target.path)
}

fn related(
    target: &Candidate,
    shown: &[&Candidate],
    names: &[&str],
    allowed: &HashSet<PathBuf>,
) -> bool {
    if target.owner.is_empty() {
        // Import barrels can hide the final file. Two distinct invocation
        // rows are stronger evidence than a single use or a callback.
        return target.named_export
            && shown.iter().any(|c| {
                let mut rows = c.imported.iter().filter_map(|&i| {
                    let (name, _, row) = &c.calls[i];
                    (name == &target.name).then_some(row)
                });
                rows.next()
                    .is_some_and(|first| rows.any(|row| row != first))
                    && related::imports(&c.path, allowed).iter().any(|binding| {
                        binding.local == target.name
                            && binding.symbol == target.name
                            && exported(&binding.file, target, allowed)
                    })
            });
    }
    let owner = qualified::owner(target);
    let owner_named = names.contains(&owner);
    let constructed = shown.iter().any(|c| {
        c.path == target.path
            && c.direct.iter().any(|&i| {
                let (name, member, _) = &c.calls[i];
                !*member && name == owner
            })
    });
    if !(constructed || owner_named) {
        return false;
    }
    if shown
        .iter()
        .any(|c| mentions(c, &target.name, Reference::Member))
    {
        return true;
    }
    // Implicit operations (e.g. equality) need not have an explicit
    // invocation. Require the named owner and another requested type that
    // the current implementation constructs and the method body uses.
    owner_named
        && names.iter().any(|&id| {
            id != owner
                && id != target.name
                && id.len() >= 4
                && target.code.contains(id)
                && shown.iter().any(|c| {
                    mentions(c, id, Reference::Member)
                        || c.direct.iter().any(|&i| c.calls[i].0 == id)
                })
                && mentions(target, id, Reference::Identifier)
        })
}

pub(super) fn find(
    out: &[SearchResult],
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
    allowed: &HashSet<PathBuf>,
) -> Option<SearchResult> {
    let [query] = options.queries else {
        return None;
    };
    let names: Vec<_> = query.split_whitespace().collect();
    if !(2..=12).contains(&names.len()) || !names.iter().any(|w| compound(w)) {
        return None;
    }
    let viable = |d: &Candidate| {
        d.eligible && !d.test && !d.ambiguous && d.linkable && names.contains(&d.name.as_str())
    };
    let shown: Vec<_> = docs
        .iter()
        .take(64)
        .filter(|c| {
            viable(c)
                && c.code.len() <= FULL_BYTES
                && out.iter().any(|r| {
                    matches!(
                        r.context_role,
                        Some(ContextRole::Primary | ContextRole::Support | ContextRole::Related)
                    ) && r.lines == c.lines
                        && Path::new(&r.file) == c.path.as_path()
                        && r.code.trim() == c.code.trim()
                })
        })
        .take(4)
        .collect();
    if shown.is_empty() {
        return None;
    }
    let mut scans = 0;
    for (rank, d) in docs.iter().take(64).enumerate() {
        if !viable(d)
            || d.lines.1 - d.lines.0 >= 16
            || d.code.len() > 1600
            || d.name.len() < 4
            || d.code.lines().any(|s| s.len() > 320)
            || shown.iter().any(|c| c.name == d.name)
            || cooccurrence::overlap(d, out)
        {
            continue;
        }
        let unique = docs
            .iter()
            .filter(|c| !c.test && c.name == d.name && c.owner == d.owner)
            .take(2)
            .count()
            == 1;
        if !unique {
            continue;
        }
        scans += 1;
        if scans > 6 {
            break;
        }
        let linked = rank < 20
            && count_block_tokens(&d.code) <= 200
            && shown
                .iter()
                .any(|caller| binding::matches(caller, d, allowed).is_some())
            || rank < 3 && related(d, &shown, &names, allowed)
            || (rank < 20
                && !d.owner.is_empty()
                && d.direct.iter().any(|&i| {
                    let (name, member, _) = &d.calls[i];
                    *member
                        && name != &d.name
                        && name.len() >= 4
                        && names.contains(&name.as_str())
                        && shown
                            .iter()
                            .any(|c| c.owner == d.owner || mentions(c, name, Reference::Folded))
                }))
            || shown.iter().any(|c| {
                embedded(c, d)
                    && !docs.iter().any(|other| {
                        other.name == d.name
                            && other.owner == c.owner
                            && other.path.parent() == c.path.parent()
                    })
            });
        if linked && fits_page(out, None, &d.code, options) {
            return Some(result(d, ContextRole::Related, intent));
        }
    }
    None
}

// When a query explicitly names a type and several of its methods, each
// operation is independently useful. A signature-only alternative can hide
// the entire answer even when all requested methods were ranked.
pub(super) fn methods(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
) {
    let ([q], Some(best)) = (options.queries, docs.first()) else {
        return;
    };
    let names: Vec<_> = q.split_whitespace().collect();
    if !(3..=10).contains(&names.len()) || best.test || is_test_file(&best.path) {
        return;
    }
    // Keep the concrete specialization of a qualified C++ primary.
    // A private class field can also supply an arrow function's name.
    let explicit = |d: &Candidate| {
        let (owner, method) = d.name.rsplit_once("::").unwrap_or((&d.owner, &d.name));
        let base = owner.split(['<', '[']).next().unwrap_or("");
        !d.lexical_owner
            && names[0] == base
            && names[1..].contains(&method.trim_start_matches('#'))
            && best
                .name
                .rsplit_once("::")
                .is_none_or(|(ty, _)| ty == owner)
    };
    let named = docs
        .iter()
        .take(64)
        .filter(|d| !d.test && explicit(d) && d.same_scope(best))
        .collect::<Vec<_>>();
    let limit = options.max_results.unwrap_or(usize::MAX);
    if !named.iter().any(|d| {
        out.iter().take(limit).any(|hit| {
            hit.lines.0 == d.lines.0
                && hit.context_role != Some(ContextRole::Alternative)
                && Path::new(&hit.file) == d.path.as_path()
        })
    }) {
        return;
    }
    let mut added = 0;
    for &d in &named {
        if named.iter().any(|other| {
            other.name != d.name
                && other.name.trim_start_matches('#') == d.name.trim_start_matches('#')
        }) {
            continue;
        }
        let overload = d.ambiguous
            && d.name == best.name
            && (d.name.contains("::")
                || (best.kind == "singleton_method"
                    && d.kind == "method"
                    && d.owner_range == best.owner_range))
            && d.lines.1 - d.lines.0 < 8
            && named.iter().filter(|s| s.name == d.name).count() == 2;
        if (d.ambiguous && !overload)
            || d.lines.1 - d.lines.0 >= FULL_LINES
            || d.code.len() > FULL_BYTES
            || d.code.lines().any(|s| s.len() > 320)
        {
            continue;
        }
        let old = out
            .iter()
            .take(limit)
            .position(|h| h.lines.0 == d.lines.0 && Path::new(&h.file) == d.path.as_path());
        if let Some(i) = old {
            let hit = &out[i];
            if hit.code == d.code
                || hit.context_role == Some(ContextRole::Primary)
                || hit.context_role == Some(ContextRole::Focused)
                || hit.lines.1 > d.lines.1
                || within::visible(hit, d).is_none()
            {
                continue;
            }
        } else if out.len() >= options.max_results.unwrap_or(usize::MAX) {
            continue;
        }
        if out.iter().enumerate().any(|(i, h)| {
            Some(i) != old
                && Path::new(&h.file) == d.path.as_path()
                && h.lines.0 <= d.lines.1
                && h.lines.1 >= d.lines.0
        }) || !fits_page(out, old, &d.code, options)
        {
            continue;
        }
        if let Some(i) = old {
            let h = &mut out[i];
            h.lines = d.lines;
            h.code = d.code.clone();
            h.matched_lines = None;
            if h.context_role == Some(ContextRole::Alternative) {
                h.context_role = Some(ContextRole::Related);
            }
        } else {
            out.push(result(d, ContextRole::Related, intent));
        }
        added += 1;
        if added == 2 {
            break;
        }
    }
}

// An explicitly named entry point may sit above the selected implementation.
// Require its own query evidence and a real invocation with the selected
// spelling. The receiver may dispatch elsewhere, so only claim relevance.
pub(super) fn entry(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
    allowed: &HashSet<PathBuf>,
) {
    let ([query], Some(first), Some(best)) = (options.queries, out.first(), docs.first()) else {
        return;
    };
    let names: Vec<_> = query.split_whitespace().collect();
    // The query can name a helper before the operation that calls it.
    // The cross-file entry rule below only applies when the first
    // identifier is missing. Here it is already shown.
    if (3..=12).contains(&names.len())
        && names.first() == Some(&best.name.as_str())
        && best.name.len() >= 4
        && !best.test
        && !best.ambiguous
        && best.linkable
        && first.lines == best.lines
        && Path::new(&first.file) == best.path.as_path()
        && out.len() < options.max_results.unwrap_or(usize::MAX)
    {
        for d in docs.iter().take(12) {
            if !d.eligible
                || d.test
                || d.ambiguous
                || !d.linkable
                || d.lexical_owner
                || d.name == best.name
                || !compound(&d.name)
                || !names.contains(&d.name.as_str())
                || d.path != best.path
                || d.code.len() > FULL_BYTES
                || cooccurrence::overlap(d, out)
                || !d
                    .direct
                    .iter()
                    .any(|&i| d.calls[i].0 == best.name && d.can_call(best, d.calls[i].1))
                || !names.iter().any(|&n| {
                    n != d.name
                        && n != best.name
                        && n.len() >= 3
                        && mentions(d, n, Reference::Identifier)
                })
            {
                continue;
            }
            if let Some((hit, _)) = sections::prepare(d, intent, 420, 2400) {
                if fits_page(out, None, &hit.code, options) {
                    out.push(hit);
                    return;
                }
            }
        }
    }
    let Some(&entry) = names.first() else { return };
    if !(2..=12).contains(&names.len())
        || !compound(entry)
        || best.name == entry
        || best.name.len() < 4
        || best.lines != first.lines
        || first.code.trim() != best.code.trim()
        || Path::new(&first.file) != best.path.as_path()
        || best.test
        || out.len() >= options.max_results.unwrap_or(usize::MAX)
    {
        return;
    }
    let owner = names[1..].contains(&qualified::owner(best));
    let requested = names[1..]
        .iter()
        .copied()
        .filter(|&w| w.len() >= 4 && best.code.contains(w))
        .collect::<HashSet<_>>()
        .len();
    if !owner && requested < 2 {
        return;
    }
    let mut matches = docs
        .iter()
        .enumerate()
        .filter(|(_, d)| d.name == entry && !d.test);
    let Some((rank, d)) = matches.next() else {
        return;
    };
    if matches.next().is_some()
        || rank >= 6
        || !d.eligible
        || d.ambiguous
        || !d.linkable
        || d.lexical_owner
        || d.path == best.path
        || d.path.extension() != best.path.extension()
        || d.path.parent() != best.path.parent()
        || d.code.len() > FULL_BYTES
        || !d.code.contains(&best.name)
        || cooccurrence::overlap(d, out)
    {
        return;
    }
    let operations = adjacent::collect(d, None, true);
    if !operations.calls.contains(&best.name) {
        return;
    }
    let Some((hit, _)) = sections::prepare(d, intent, 420, 2400) else {
        return;
    };
    if hit.code != d.code || !fits_page(out, None, &hit.code, options) {
        return;
    }
    if owner {
        if operations.receivers.contains_key(&best.name)
            && related::mentions_import(&d.path, &best.path, qualified::owner(best), allowed)
        {
            out.push(hit);
        }
        return;
    }
    // A local binding can choose between implementations. Keep the
    // selection expression with the named caller, including both arms.
    if out.len() + 2 > options.max_results.unwrap_or(usize::MAX)
        || !names[1..]
            .iter()
            .any(|&n| n != best.name && operations.calls.contains(n))
    {
        return;
    }
    let Some(binding) = related::commonjs::conditional(&d.path, &best.name, &best.path, allowed)
    else {
        return;
    };
    if out.iter().any(|h| {
        h.file == binding.file && h.lines.0 <= binding.lines.1 && h.lines.1 >= binding.lines.0
    }) {
        return;
    }
    out.push(hit);
    if fits_page(out, None, &binding.code, options) {
        out.push(binding);
    } else {
        out.pop();
    }
}

pub(super) fn small(d: &Candidate, allowed: &HashSet<PathBuf>) -> bool {
    d.eligible
        && !d.test
        && !d.ambiguous
        && !d.lexical_owner
        && allowed.contains(d.path.as_ref())
        && d.lines.1 - d.lines.0 < FULL_LINES
        && d.code.len() <= FULL_BYTES
}

pub(super) fn show_related(
    out: &mut Vec<SearchResult>,
    d: &Candidate,
    intent: &Intent,
    options: &SearchOptions<'_>,
) -> bool {
    let mut replace = None;
    for (i, h) in out.iter().enumerate() {
        if roots::overlaps(h, &d.path, d.lines) {
            if h.lines.0 != d.lines.0
                || h.context_role != Some(ContextRole::Alternative)
                || replace.replace(i).is_some()
            {
                return false;
            }
        }
    }
    if (replace.is_none() && out.len() >= options.max_results.unwrap_or(usize::MAX))
        || !fits_page(out, replace, &d.code, options)
        || !navigation::readable(d, d.lines, false)
    {
        return false;
    }
    let h = result(d, ContextRole::Related, intent);
    roots::refresh_reads(out, std::slice::from_ref(&h));
    if let Some(i) = replace {
        out[i] = h;
    } else {
        out.push(h);
    }
    true
}

// A signature alone can hide a requested entry's call into a visible
// operation. Require the same argument name at the call and declaration,
// since short verb names recur on unrelated receivers.
pub(super) fn expand_preview(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) -> Option<()> {
    if !out
        .iter()
        .any(|h| h.context_role == Some(ContextRole::Alternative))
    {
        return None;
    }
    let names = roots::query_words(options)?;
    let mut previews = docs.iter().filter(|d| {
        d.name.len() >= 4
            && names.contains(&d.name.as_str())
            && small(d, allowed)
            && out.iter().any(|h| {
                h.context_role == Some(ContextRole::Alternative)
                    && d.path.as_path() == Path::new(&h.file)
                    && d.lines.0 == h.lines.0
            })
    });
    let d = previews.next()?;
    if previews.next().is_some() || docs.iter().filter(|other| other.name == d.name).count() != 1 {
        return None;
    }
    let mut visible = HashMap::new();
    for t in docs
        .iter()
        .filter(|t| !t.test && !t.ambiguous && t.name.len() >= 3)
    {
        if out.iter().any(|h| {
            h.context_role != Some(ContextRole::Alternative)
                && h.lines == t.lines
                && Path::new(&h.file) == t.path.as_path()
        }) {
            visible
                .entry(t.name.as_str())
                .and_modify(|v| *v = None)
                .or_insert(Some(t));
        }
    }
    d.with_body(|body, src| {
        let mut stack = vec![body];
        let mut cursor = body.walk();
        while let Some(n) = stack.pop() {
            if n != body && within::nested_function(n) {
                continue;
            }
            stack.extend(n.named_children(&mut cursor));
            let Some(name) = local_ops::invoked_name(n) else {
                continue;
            };
            let Some(Some(target)) = visible.get(text(name, src)) else {
                continue;
            };
            let Some(args) = n.child_by_field_name("arguments") else {
                continue;
            };
            let (decl, source) = owner_context::method(target)?;
            let (formals, positional) = input_bridge::formals(decl, source)?;
            for (arg, id) in related::commonjs::named(args)
                .filter(|a| !a.is_extra())
                .zip(formals)
                .take(positional)
            {
                if arg.kind() == "identifier" && id.len() >= 3 && id == text(arg, src) {
                    return Some(());
                }
            }
        }
        None
    })?;
    show_related(out, d, intent, options);
    Some(())
}
