//! Show related source for visible Rust associated calls without asserting dispatch.
use super::*;
use related::commonjs::{named, single};
use support::{range, text};

fn ordinary(d: &Candidate) -> Option<(Node<'_>, &str)> {
    let (src, tree) = d.snapshot()?;
    let root = tree.root_node();
    let f = support::focus_node(root, d.lines)?;
    if f.kind() != "function_item"
        || root.has_error()
        || text(f, src) != d.code
        || f.child_by_field_name("type_parameters").is_some()
        || !related::unconditional(&d.path, f, src)
        || macro_links::gated_file(root, src)
    {
        return None;
    }
    if f.parent()? != root {
        let owner = f.parent()?.parent()?;
        if owner.kind() != "impl_item"
            || owner.parent()? != root
            || owner.child_by_field_name("type_parameters").is_some()
            || !related::unconditional(&d.path, owner, src)
        {
            return None;
        }
    }
    Some((f, src))
}

// Restrict the prefix to a bare type. Local items can shadow imports
// throughout a block, including before their declaration.
fn calls<'a>(d: &'a Candidate, shown: &HashSet<usize>) -> Option<Vec<(&'a str, &'a str, usize)>> {
    let (f, src) = ordinary(d)?;
    let mut stack = vec![f.child_by_field_name("body")?];
    let mut sites = Vec::new();
    while let Some(n) = stack.pop() {
        match n.kind() {
            "closure_expression" | "function_item" => continue,
            // A macro can introduce a local type or import into this block.
            "macro_invocation" | "use_declaration" | "extern_crate_declaration" => return None,
            kind if kind.ends_with("_item") => return None,
            _ => stack.extend(named(n)),
        }
        if n.kind() != "call_expression" {
            continue;
        }
        let fun = n.child_by_field_name("function")?;
        if fun.kind() != "scoped_identifier" {
            continue;
        }
        let path = fun.child_by_field_name("path")?;
        let (lo, hi) = range(fun);
        if path.kind() == "identifier" && (lo..=hi).all(|row| shown.contains(&row)) {
            let args = n.child_by_field_name("arguments")?;
            let arity = named(args).filter(|a| !a.is_extra()).count();
            let name = text(fun.child_by_field_name("name")?, src);
            sites.push((text(path, src), name, arity));
        }
    }
    sites.sort_unstable();
    sites.dedup();
    (sites.len() <= 12).then_some(sites)
}

fn gated_import(path: &Path, root: Node, src: &str, owner: &str) -> bool {
    named(root).any(|n| {
        n.kind() == "use_declaration"
            && text(n, src).contains(owner)
            && !related::unconditional(path, n, src)
    })
}

// For a non-root caller the import resolver can only infer filenames.
// Corroborate a direct child module or a crate-root re-export against
// the root's declarations, including cfg and path overrides.
fn imported(a: &Candidate, d: &Candidate, owner: &str, allowed: &HashSet<PathBuf>) -> Option<()> {
    let (source, tree) = a.snapshot()?;
    let scope = tree.root_node();
    if gated_import(&a.path, scope, source, owner) {
        return None;
    }
    if a.path == d.path {
        return Some(());
    }
    let file = related::rust_owner_path(&a.path, allowed, scope, source, owner)?;
    if matches!(a.path.file_name()?.to_str()?, "lib.rs" | "main.rs") {
        return (file == *d.path).then_some(());
    }
    let root = single(
        ["lib.rs", "main.rs"]
            .into_iter()
            .map(|name| a.path.with_file_name(name))
            .filter(|p| allowed.contains(p)),
    )?;
    if !related::direct_path(&a.path, &root) || (file != *d.path && file != root) {
        return None;
    }
    let (src, tree) = related::parse(&root)?;
    let scope = tree.root_node();
    if scope.has_error() || macro_links::gated_file(scope, &src) {
        return None;
    }
    if file != *d.path
        && (gated_import(&root, scope, &src, owner)
            || !related::rust_reexport(&root, &d.path, owner, allowed))
    {
        return None;
    }
    if *d.path != root {
        let module = match d.path.file_stem()?.to_str()? {
            "mod" => d.path.parent()?.file_name()?.to_str()?,
            stem => stem,
        };
        let path = format!("self::{module}::{}", d.owner);
        if related::rust_owner_path(&root, allowed, scope, &src, &path)? != *d.path {
            return None;
        }
    }
    Some(())
}

fn target(a: &Candidate, d: &Candidate, arity: usize, allowed: &HashSet<PathBuf>) -> Option<()> {
    let (f, src) = ordinary(d)?;
    let implementation = f.parent()?.parent()?;
    let params = f.child_by_field_name("parameters")?;
    if implementation.kind() != "impl_item"
        || implementation.child_by_field_name("trait").is_some()
        || named(params).any(|p| !p.is_extra() && p.kind() != "parameter")
        || named(params).filter(|p| !p.is_extra()).count() != arity
    {
        return None;
    }
    // Include conditional and unranked declarations in the ambiguity check.
    let root = implementation.parent()?;
    let id = |n: Node, key: &str| n.child_by_field_name(key).map(|v| text(v, src));
    let implementations =
        named(root).filter(|n| n.kind() == "impl_item" && id(*n, "type") == Some(d.owner.as_str()));
    let methods = implementations
        .filter_map(|n| n.child_by_field_name("body"))
        .flat_map(named);
    if single(
        methods.filter(|m| m.kind() == "function_item" && id(*m, "name") == Some(d.name.as_str())),
    )? != f
    {
        return None;
    }
    imported(a, d, &d.owner, allowed)
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions,
    allowed: &HashSet<PathBuf>,
    names: &[&str],
) {
    use ContextRole::{Focused, Primary, Related, Support};
    let eligible = |d: &Candidate| {
        d.path.extension().is_some_and(|e| e == "rs")
            && d.eligible
            && !d.test
            && !d.lexical_owner
            && !d.ambiguous
            && allowed.contains(d.path.as_ref())
    };
    let mut roots = Vec::new();
    for d in docs
        .iter()
        .filter(|d| eligible(d) && d.code.len() <= FULL_BYTES && names.contains(&d.name.as_str()))
    {
        let Some(h) = out.iter().take(12).find(|h| {
            h.lines == d.lines
                && Path::new(&h.file) == d.path.as_path()
                && matches!(h.context_role, Some(Primary | Support | Focused))
        }) else {
            continue;
        };
        if let Some(sites) = within::visible(h, d).and_then(|shown| calls(d, &shown)) {
            roots.push((d, sites));
        }
    }
    let mut room = 500;
    for (caller, sites) in &roots {
        for &(owner, name, arity) in sites {
            let matches = docs
                .iter()
                .filter(|d| d.name == name && d.owner == owner && eligible(d));
            let Some(d) = single(matches) else { continue };
            if !names.contains(&name)
                && !roots.iter().any(|(other, _)| {
                    other.path == d.path && other.owner == owner && other.name != caller.name
                })
            {
                continue;
            }
            if d.lines.1 - d.lines.0 >= FULL_LINES || d.code.len() > FULL_BYTES {
                continue;
            }
            // Only a bare signature can be replaced. Retain any excerpt
            // that already has dependencies, a call site or a navigation hint.
            let first = d.code.lines().next().map(str::trim);
            let mut overlap = out.iter().enumerate().filter(|(_, h)| {
                Path::new(&h.file) == d.path.as_path()
                    && h.lines.0 <= d.lines.1
                    && h.lines.1 >= d.lines.0
            });
            let prior = match overlap.next() {
                Some((i, h))
                    if h.lines == (d.lines.0, d.lines.0)
                        && d.lines != h.lines
                        && h.call_site.is_none()
                        && h.deferred_reads.is_empty()
                        && h.owner_resolution.is_none()
                        && h.context_role == Some(Support)
                        && first == Some(h.code.trim()) =>
                {
                    Some(i)
                }
                None if out.len() < options.max_results.unwrap_or(usize::MAX) => None,
                _ => continue,
            };
            let cost = count_block_tokens(&d.code);
            if overlap.next().is_some()
                || cost > room
                || !fits_page(out, prior, &d.code, options)
                || !navigation::readable(d, d.lines, false)
                || target(caller, d, arity, allowed).is_none()
            {
                continue;
            }
            let hit = result(d, Related, intent);
            roots::refresh_reads(out, std::slice::from_ref(&hit));
            match prior {
                Some(i) => out[i] = hit,
                None => out.push(hit),
            }
            room -= cost;
        }
    }
}

// Resolve an explicitly requested producer and operation together. Their
// names alone need not be unique, but the returned type must resolve to
// the module declaring the implementation. Do not infer data flow.
pub(super) fn returned<'a>(
    a: &Candidate,
    hit: &SearchResult,
    docs: &'a [Candidate],
    names: &[&str],
    allowed: &HashSet<PathBuf>,
) -> Option<&'a Candidate> {
    if !a.path.extension().is_some_and(|s| s == "rs") || !names.contains(&a.name.as_str()) {
        return None;
    }
    let calls = selector::connected::visible_calls(a, hit)?;
    let requested = |d: &&Candidate| {
        !d.test && names.contains(&d.name.as_str()) && calls.contains(d.name.as_str())
    };
    let ops: Vec<_> = docs.iter().filter(requested).take(13).collect();
    if !(2..=12).contains(&ops.len()) {
        return None;
    }
    single(ops.iter().copied().filter(|d| {
        let owner = qualified::owner(d);
        !owner.is_empty()
            && d.path != a.path
            && d.path.extension() == a.path.extension()
            && ops
                .iter()
                .filter(|op| op.name == d.name && qualified::owner(op) == owner)
                .count()
                == 1
            && ops.iter().any(|p| {
                p.path == a.path
                    && p.name != d.name
                    && p.eligible
                    && evidence::linkable(p)
                    && ops.iter().filter(|other| other.name == p.name).count() == 1
                    && selector::connected::typed(p, owner)
                    && ordinary(p).is_some()
                    && imported(p, d, owner, allowed).is_some()
            })
    }))
}
