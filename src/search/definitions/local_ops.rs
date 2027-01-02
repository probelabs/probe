//! Before falling back to lexical uses, check for a complete, local group
//! of requested operations. This pass never infers dispatch or follows imports.
use super::super::search_output::{compact_rows, completion::isolated};
use super::*;
use support::{range, text};

pub(in crate::search) fn select(
    files: &[EarlyRankResult],
    options: &SearchOptions<'_>,
    session: Option<&str>,
) -> Option<Vec<SearchResult>> {
    let [query] = options.queries else {
        return None;
    };
    if options.reranker != "bm25"
        || options.exact
        || options.lsp
        || options.dry_run
        || options.no_merge
        || options.files_only
        || query.len() > 512
        || options.max_results.is_some_and(|n| n < 2)
    {
        return None;
    }
    let names: Vec<_> = query.split_whitespace().collect();
    if !(2..=5).contains(&names.len())
        || !names.iter().all(|n| pair::operand(n))
        || names.iter().collect::<HashSet<_>>().len() != names.len()
    {
        return None;
    }
    if let Some(session) = session {
        let cached = cache::SessionCache::load(session, &cache::hash_query(query)).ok()?;
        if !cached.block_identifiers.is_empty() || !cached.coverage.is_empty() {
            return None;
        }
    } else if files.len() != 1 || names.len() < 3 || !names.iter().all(|w| pair::distinctive(w)) {
        // The legacy operation list depends on pagination. Only a complete
        // single-file match can replace unpaged keyword results.
        return None;
    }
    let mut found = None;
    let mut bytes = 0;
    for file in files.iter().take(16) {
        // Short identifiers and stop words may have no match entry.
        if is_test_file(&file.path) || !safe_target(&file.path) {
            continue;
        }
        let Some(ext) = file.path.extension().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(language) = get_language_impl(ext) else {
            continue;
        };
        let Ok(meta) = file.path.symlink_metadata() else {
            continue;
        };
        if !meta.is_file() || meta.len() > 256 * 1024 {
            continue;
        }
        bytes += meta.len();
        if bytes > 1024 * 1024 {
            break;
        }
        let Some(src) = retrieval::read_source(file, meta.len()) else {
            continue;
        };
        if !names.iter().all(|n| src.contains(n)) {
            continue;
        }
        let path = file.path.to_string_lossy();
        let Ok(tree) = get_or_parse_tree_pooled(&path, &src, ext) else {
            continue;
        };
        let root = tree.root_node();
        if root.has_error() || root.descendant_count() > 40000 {
            continue;
        }
        let Some(nodes) = session
            .and_then(|_| operations(root, &src, &names))
            .or_else(|| {
                if files.len() != 1 {
                    return None;
                }
                shared_use(root, &src, &names)
            })
        else {
            continue;
        };
        if found.is_some() || nodes.len() > options.max_results.unwrap_or(usize::MAX) {
            return None;
        }
        let mut out = Vec::new();
        let lines: Vec<_> = src.lines().collect();
        for n in nodes {
            let span = range(wrapper(n));
            if span.1 - span.0 > 120
                || !isolated(wrapper(n), &src)
                || !navigation::test_free(&tree, &src, language.as_ref(), span)
            {
                return None;
            }
            let mut docs = Vec::new();
            if let Some(body) = n.child_by_field_name("body").filter(|_| ext == "py") {
                if let Some(doc) = regions::docstring(body, &src) {
                    docs.push(doc)
                }
                if n.kind() == "class_definition" {
                    for child in body.named_children(&mut body.walk()) {
                        if let Some(doc) = child
                            .child_by_field_name("body")
                            .and_then(|b| regions::docstring(b, &src))
                        {
                            docs.push(doc)
                        }
                    }
                }
            }
            let code = compact_rows(
                span,
                (span.0..=span.1)
                    .filter(|i| !docs.iter().any(|&(a, b)| a <= *i && *i <= b))
                    .map(|i| (i, lines[i - 1])),
            );
            if code.len() > FULL_BYTES || !fits_page(&out, None, &code, options) {
                return None;
            }
            out.push(SearchResult {
                file: path.to_string(),
                lines: span,
                code,
                context_role: Some(if out.len() < names.len() {
                    ContextRole::Focused
                } else {
                    ContextRole::Support
                }),
                node_type: n.kind().into(),
                ..Default::default()
            });
        }
        found = Some(out)
    }
    found
}

// A keyword can be a value rather than a declaration. If the requested
// functions occur together with it in a small implementation, show those
// sources together. No call edge is asserted: nested scopes and references
// on other receivers can still have a different runtime target.
fn shared_use<'a>(root: Node<'a>, src: &str, names: &[&str]) -> Option<Vec<Node<'a>>> {
    use super::super::search_output::is_function;
    use related::commonjs::single;
    if names.len() < 3 || !names.iter().all(|name| pair::distinctive(name)) {
        return None;
    }
    let mut stack = vec![root];
    let mut cursor = root.walk();
    let mut declarations = HashMap::new();
    let mut hosts = Vec::new();
    while let Some(node) = stack.pop() {
        stack.extend(node.named_children(&mut cursor));
        if !is_function(node.kind()) {
            continue;
        }
        let Some(id) = node.child_by_field_name("name") else {
            continue;
        };
        let name = text(id, src);
        if names.contains(&name) {
            if declarations.insert(name, node).is_some() {
                return None;
            }
        } else if names.iter().all(|w| text(node, src).contains(w)) {
            // A larger caller can be another valid answer. Detect ambiguity
            // before imposing presentation limits on the winning body.
            hosts.push(node);
            if hosts.len() > 8 {
                return None;
            }
        }
    }
    if declarations.len() < 2 || declarations.len() == names.len() {
        return None;
    }
    let host = single(hosts.into_iter().filter(|host| {
        let Some(body) = host.child_by_field_name("body") else {
            return false;
        };
        let mut stack = vec![body];
        let mut found = HashSet::new();
        while let Some(n) = stack.pop() {
            if is_function(n.kind()) || n.kind().contains("string") || n.kind().contains("comment")
            {
                continue;
            }
            if n.kind() == "identifier" {
                let id = text(n, src);
                if names.contains(&id)
                    && (!declarations.contains_key(id)
                        || n.parent()
                            .is_some_and(|call| call.child_by_field_name("function") == Some(n)))
                {
                    found.insert(id);
                }
            }
            stack.extend(n.named_children(&mut cursor));
        }
        found.len() == names.len()
    }))?;
    if host.byte_range().len() > FULL_BYTES || range(host).1 - range(host).0 >= 80 {
        return None;
    }
    // A similarly named private function in another sibling scope cannot
    // justify removing lexical hits. Also reject parameters shadowing a
    // requested helper and bindings local to the candidate host.
    let mut direct = Vec::new();
    let sites = support::call_sites(
        host,
        src,
        0,
        &mut direct,
        &mut vec![],
        &support::module_bindings(root, src),
    );
    for (&id, &decl) in &declarations {
        let scope = wrapper(decl).parent()?;
        if scope.start_byte() > host.start_byte()
            || scope.end_byte() < host.end_byte()
            || (decl.start_byte() <= host.end_byte() && host.start_byte() <= decl.end_byte())
            || !direct.iter().any(|&i| !sites[i].1 && sites[i].0 == id)
            || support::uncertain_callable(scope, src, id)
        {
            return None;
        }
    }
    let mut group: Vec<_> = names
        .iter()
        .filter_map(|id| declarations.get(id).copied())
        .collect();
    group.push(host);
    Some(group)
}

fn base_name<'a>(class: Node, src: &'a str) -> Option<&'a str> {
    let bases = class.child_by_field_name("superclasses")?;
    if bases.named_child_count() != 1 {
        return None;
    }
    let base = bases.named_child(0)?;
    (base.kind() == "identifier").then(|| text(base, src))
}

// Only direct, unmodified methods of an explicitly requested callable.
fn callable(class: Node, src: &str) -> bool {
    let Some(body) = class.child_by_field_name("body") else {
        return false;
    };
    let mut matched = HashSet::new();
    for n in body.named_children(&mut body.walk()) {
        if n.kind() == "function_definition" {
            let Some(id) = function_name(n) else {
                return false;
            };
            let name = text(id, src);
            if matches!(name, "__init__" | "__call__") && !matched.insert(name) {
                return false;
            }
        } else if text(n, src).contains("__call__") || text(n, src).contains("__init__") {
            return false;
        }
    }
    matched.len() == 2
}

// Module imports and direct bindings are handled by the ordinary resolver.
// A chained assignment or a write to a class attribute can also replace a
// callable after its definition. Decline wildcard imports altogether.
pub(super) fn python_writes<'s>(
    root: Node,
    src: &'s str,
    ambiguous: &mut HashSet<&'s str>,
) -> Option<()> {
    let mut todo = vec![root];
    let mut cursor = root.walk();
    while let Some(n) = todo.pop() {
        let target = match n.kind() {
            "wildcard_import" => return None,
            // Defaults and base expressions run in the enclosing scope.
            // A named expression there can replace an earlier operation,
            // while assignments inside the body normally bind local names.
            "function_definition" | "class_definition" | "lambda" => {
                let body = n.child_by_field_name("body")?;
                todo.extend(n.named_children(&mut cursor).filter(|&child| child != body));
                continue;
            }
            // Python 3.12 type aliases bind the name, not its type parameters.
            "type_alias_statement" => {
                let lhs = n.child_by_field_name("left")?.named_child(0)?;
                let name = if lhs.kind() == "generic_type" {
                    lhs.named_child(0)?
                } else {
                    lhs
                };
                if name.kind() != "identifier" {
                    return None;
                }
                ambiguous.insert(text(name, src));
                continue;
            }
            "assignment" | "augmented_assignment" => n.child_by_field_name("left"),
            "named_expression" => n.child_by_field_name("name"),
            "delete_statement" => Some(n),
            "call"
                if n.child_by_field_name("function")
                    .is_some_and(|id| matches!(text(id, src), "setattr" | "delattr")) =>
            {
                n.child_by_field_name("arguments")
                    .and_then(|a| a.named_child(0))
            }
            _ => None,
        };
        if let Some(lhs) = target {
            super::super::search_output::identifiers(lhs, src.as_bytes(), ambiguous);
        }
        todo.extend(n.named_children(&mut cursor));
    }
    Some(())
}

pub(super) struct OperationFiles {
    pub sources: Vec<(usize, String)>,
    pub call_files: Vec<(usize, Vec<(usize, usize)>)>,
}

// An invocation with the same spelling is evidence for a possible caller,
// not proof that it dispatches to one of the selected declarations.
pub(in crate::search) fn invoked_name(node: Node) -> Option<Node> {
    let target = match node.kind() {
        "call" => node
            .child_by_field_name("function")
            .or_else(|| node.child_by_field_name("method"))?,
        "call_expression" | "invocation_expression" => node.child_by_field_name("function")?,
        "method_invocation" => node.child_by_field_name("name")?,
        _ => return None,
    };
    let target = if target.kind() == "generic_function" {
        target.child_by_field_name("function")?
    } else {
        target
    };
    let name = ["field", "attribute", "property", "name"]
        .into_iter()
        .find_map(|key| target.child_by_field_name(key))
        .unwrap_or(target);
    name.kind().ends_with("identifier").then_some(name)
}

// Swift uses call_expression for subscripts and method references too.
// Inspect only the first argument. A long call can be visited once per
// identifier match when looking for its callers.
pub(in crate::search) fn swift_target(call: Node) -> Option<Node> {
    if call.kind() != "call_expression" {
        return None;
    }
    let suffix = call.named_child(1)?;
    if suffix.kind() != "call_suffix" {
        return None;
    }
    let args = suffix.named_child(0)?;
    if args.kind() == "value_arguments"
        && (args.child(0)?.kind() != "("
            || args
                .named_child(0)
                .is_some_and(|arg| arg.child_by_field_name("value").is_none()))
    {
        return None;
    }
    let target = call.named_child(0)?;
    match target.kind() {
        "simple_identifier" => Some(target),
        "navigation_expression" => target
            .child_by_field_name("suffix")?
            .child_by_field_name("suffix"),
        _ => None,
    }
}

// A ranked shortlist can omit nested declarations and even entire
// files of lower-ranked matches. Inspect binding positions independently
// of ranking, including each assignment in a chained write.
pub(super) fn operation_files(
    pool: &[&EarlyRankResult],
    names: &[&str],
    allow_tests: bool,
) -> Option<OperationFiles> {
    let mut seen = HashSet::new();
    let mut call_files = Vec::new();
    let sources = retrieval::operation_sources(pool)?;
    for (i, src) in &sources {
        if !names.iter().any(|name| src.contains(name)) {
            continue;
        }
        let path = &pool[*i].path;
        let ext = path.extension()?.to_str()?;
        let tree = get_or_parse_tree_pooled(&path.to_string_lossy(), src, ext).ok()?;
        let root = tree.root_node();
        if root.has_error() {
            return None;
        }
        let mut stack = vec![root];
        let mut cursor = tree.walk();
        let mut invoked = 0usize;
        let mut sites = Vec::new();
        while let Some(node) = stack.pop() {
            if let Some(id) = invoked_name(node) {
                if let Some(k) = names.iter().position(|&name| name == text(id, src)) {
                    let bit = 1usize.checked_shl(k as u32)?;
                    invoked |= bit;
                    sites.push((id.start_position().row + 1, bit));
                }
            }
            if let Some(id) = function_name(node) {
                let name = text(id, src);
                if names.contains(&name) && !seen.insert(name.to_owned()) {
                    return None;
                }
            }
            if matches!(
                node.kind(),
                "assignment"
                    | "assignment_expression"
                    | "augmented_assignment"
                    | "augmented_assignment_expression"
            ) && node
                .child_by_field_name("left")
                .is_some_and(|id| names.contains(&text(id, src)))
            {
                return None;
            }
            stack.extend(node.named_children(&mut cursor));
        }
        if invoked.count_ones() as usize == names.len() && (allow_tests || !is_test_file(path)) {
            call_files.push((*i, sites));
        }
    }
    (seen.len() == names.len()).then_some(OperationFiles {
        sources,
        call_files,
    })
}

pub(super) enum Declaration {
    Direct,
    Decorated,
}

// Selecting a group instead of lexical results needs stronger evidence
// than supplementing a page. Reject shared source lines, shadowing and
// parameter names that might have been intended as inputs.
pub(super) fn independent(d: &Candidate, names: &[&str]) -> Option<Declaration> {
    let (_, tree) = d.snapshot()?;
    let root = tree.root_node();
    d.with_body(|body, src| {
        let node = body.parent()?;
        let outer = wrapper(node);
        if root.has_error()
            || !isolated(outer, src)
            || support::conditional_name(root, src, &[&d.name])
            || support::module_bindings(root, src).contains_key(d.name.as_str())
        {
            return None;
        }
        if root.kind() == "module" {
            let mut writes = HashSet::new();
            python_writes(root, src, &mut writes)?;
            if writes.contains(d.name.as_str())
                || root.named_children(&mut root.walk()).any(|stmt| {
                    let decl = support::unwrap_declaration(stmt);
                    decl.kind() == "class_definition"
                        && decl
                            .child_by_field_name("name")
                            .is_some_and(|id| text(id, src) == d.name)
                })
            {
                return None;
            }
        }
        // Parameter fields vary by grammar (C declarators, JS arrow
        // parameters, grouped Go arguments). A second requested spelling
        // anywhere in the header can mean an input rather than an operation.
        // Even a literal can be a registry key. Keep ambiguous headers lexical.
        let header = src.get(outer.start_byte()..body.start_byte())?;
        let mut own = 0;
        for part in header.split(|c: char| !c.is_alphanumeric() && c != '_') {
            if part == d.name {
                own += 1;
            } else if names.contains(&part) {
                return None;
            }
        }
        if outer.kind() != "decorated_definition" {
            return Some(Declaration::Direct);
        }
        // A decorator can replace the function at runtime. Only identify a
        // top-level source declaration, with no competing use of its own name
        // in the wrapper.
        if root.kind() != "module"
            || outer.parent() != Some(root)
            || outer.child_by_field_name("definition") != Some(node)
            || node.kind() != "function_definition"
            || own != 1
        {
            return None;
        }
        Some(Declaration::Decorated)
    })
}

fn operations<'a>(root: Node<'a>, src: &'a str, names: &[&str]) -> Option<Vec<Node<'a>>> {
    // Multiple definitions, decorators or module writes make resolution
    // uncertain. Handle these through ordinary search, including usage hits.
    let mut decls = HashMap::new();
    let mut ambiguous = HashSet::new();
    let mut cursor = root.walk();
    for item in root.named_children(&mut cursor) {
        let decl = support::unwrap_declaration(item);
        let Some(id) = decl.child_by_field_name("name") else {
            continue;
        };
        let name = text(id, src);
        if decls.insert(name, decl).is_some() || item.kind() == "decorated_definition" {
            ambiguous.insert(name);
        }
    }
    let small = |n: Node| range(n).1 - range(n).0 <= 120;
    if !names
        .iter()
        .all(|name| decls.get(name).is_some_and(|n| small(*n)))
    {
        return None;
    }
    if root.kind() == "module" {
        python_writes(root, src, &mut ambiguous)?;
    }
    let bindings = support::module_bindings(root, src);
    // The general reference set includes calls inside nested callbacks.
    // Only direct, unqualified invocations justify adding another body.
    let direct = |caller: Node| {
        let mut indexes = vec![];
        let sites = support::call_sites(caller, src, 0, &mut indexes, &mut vec![], &bindings);
        indexes
            .into_iter()
            .filter(|&i| !sites[i].1)
            .map(|i| sites[i].0.clone())
            .collect::<HashSet<_>>()
    };
    let bound = |name: &str| {
        !ambiguous.contains(name)
            && !bindings.contains_key(name)
            && !support::conditional_name(root, src, &[name])
    };
    if !names.iter().all(|name| bound(name)) {
        return None;
    }
    if names
        .iter()
        .all(|name| decls[name].kind() == "class_definition" && callable(decls[name], src))
    {
        let mut out: Vec<_> = names.iter().map(|name| decls[name]).collect();
        // Only add an unambiguous local base shared by every operation.
        let Some(base) = base_name(out[0], src).filter(|b| {
            bound(b) && !names.contains(b) && out.iter().all(|d| base_name(*d, src) == Some(*b))
        }) else {
            return Some(out);
        };
        let Some(&parent) = decls.get(base).filter(|n| n.kind() == "class_definition") else {
            return Some(out);
        };
        if !small(parent) {
            return None;
        }
        out.push(parent);
        // Include a sibling only when a direct method constructs it through
        // an unshadowed call. Do not infer dispatch from a matching spelling.
        let body = parent.child_by_field_name("body")?;
        for method in body
            .named_children(&mut cursor)
            .filter(|n| n.kind() == "function_definition")
        {
            for callee in direct(method) {
                let name = callee.as_str();
                let Some(&item) = decls.get(name) else {
                    continue;
                };
                if item.kind() == "class_definition"
                    && !out.contains(&item)
                    && base_name(item, src) == Some(base)
                    && bound(name)
                    && callable(item, src)
                {
                    out.push(item);
                }
            }
        }
        out[names.len()..].sort_unstable_by_key(Node::start_byte);
        return Some(out);
    }
    let [a, b] = names else { return None };
    let first = decls[a];
    let second = decls[b];
    let function = |n: Node| {
        matches!(
            n.kind(),
            "function_definition" | "function_declaration" | "function_item"
        ) && n.child_by_field_name("body").is_some()
    };
    if !function(first) || !function(second) {
        return None;
    }
    let left = direct(first);
    let right = direct(second);
    if !left.contains(*b) && !right.contains(*a) {
        return None;
    }
    // A single small helper invoked directly by both operations can explain
    // the pair's shared behavior. Never traverse a second hop.
    let mut shared = left.intersection(&right).filter_map(|id| {
        let name = id.as_str();
        let &n = decls.get(name)?;
        (!names.contains(&name)
            && function(n)
            && range(n).1 - range(n).0 < 24
            && n.byte_range().len() <= 1200
            && bound(name))
        .then_some(n)
    });
    let mut out = vec![first, second];
    if let (Some(helper), None) = (shared.next(), shared.next()) {
        out.push(helper);
    }
    Some(out)
}

// A named declaration can already be on the page while the branch
// returning its result is absent. Keep the existing role and all shown
// coordinates. Only fill modest gaps, without changing any call edge.
pub(super) fn restore(
    out: &mut [SearchResult],
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) {
    use crate::models::DeferredRead;
    let [query] = options.queries else { return };
    if options.session.is_none()
        || options.reranker != "bm25"
        || options.lsp
        || options.dry_run
        || options.exact
        || options.no_merge
        || query.len() > 512
    {
        return;
    }
    let names: Vec<_> = query.split_whitespace().collect();
    if !(2..=5).contains(&names.len()) || !names.iter().all(|n| pair::operand(n)) {
        return;
    }
    let mut room = 400;
    for i in 0..out.len().min(8) {
        let h = &out[i];
        if !matches!(
            h.context_role,
            Some(ContextRole::Focused | ContextRole::Related | ContextRole::Support)
        ) || !(h.code.contains(" omitted ...") || h.matched_lines.is_some())
            || h.owner_resolution.is_some()
        {
            continue;
        }
        let Some(d) = docs
            .iter()
            .take(64)
            .find(|d| d.lines == h.lines && d.path.as_path() == Path::new(&h.file))
        else {
            continue;
        };
        if d.test
            || d.ambiguous
            || d.lexical_owner
            || !d.eligible
            || !names.contains(&d.name.as_str())
            || d.lines.1 - d.lines.0 >= 90
            || d.code.lines().count() != d.lines.1 - d.lines.0 + 1
            || d.code.contains(" omitted ...")
            || !allowed.contains(d.path.as_ref())
            || !navigation::readable(d, d.lines, false)
            || explicit::pending_except(out, &d.path, d.lines, |r| {
                matches!(r, DeferredRead::Candidate { paired: false, .. })
            })
            || out
                .iter()
                .enumerate()
                .any(|(j, t)| i != j && roots::overlaps(t, &d.path, d.lines))
        {
            continue;
        }
        let Some(seen) = within::visible(h, d) else {
            continue;
        };
        let Some(missing) = d.with_body(|body, src| {
            if !isolated(wrapper(body.parent()?), src) {
                return None;
            }
            let mut todo = vec![body];
            let mut cursor = body.walk();
            let mut gap = false;
            while let Some(n) = todo.pop() {
                if n != body && within::nested_function(n) {
                    continue;
                }
                if !seen.contains(&(n.start_position().row + 1))
                    && matches!(
                        n.kind(),
                        "return_statement"
                            | "return_expression"
                            | "raise_statement"
                            | "throw_statement"
                            | "match_arm"
                    )
                {
                    gap = true;
                    break;
                }
                todo.extend(n.named_children(&mut cursor));
            }
            Some(gap)
        }) else {
            continue;
        };
        if !missing {
            continue;
        }
        let rows = d.code.lines().enumerate().map(|(j, s)| (d.lines.0 + j, s));
        let additional = rows.clone().filter(|(n, _)| !seen.contains(n));
        if additional.clone().count() > 18 {
            continue;
        }
        // A focused result can hold the entire raw source, even though the
        // renderer shows only anchored rows. Charge for every extra row.
        let extra = additional.map(|(_, s)| s).collect::<Vec<_>>().join("\n");
        let cost = count_block_tokens(&extra);
        let code = compact_rows(d.lines, rows);
        if cost > room || !fits_page(out, Some(i), &code, options) {
            continue;
        }
        room -= cost;
        let hit = &mut out[i];
        hit.code = code;
        hit.matched_lines = None;
        if let Some(site) = hit.call_site.as_mut() {
            if site
                .omitted_decision
                .is_some_and(|(a, b)| d.lines.0 <= a && b <= d.lines.1)
            {
                site.omitted_decision = None;
            }
        }
        if i > 0 {
            let (start, end) = out.split_at_mut(i);
            roots::refresh_reads(start, &end[..1]);
        }
    }
}

#[cfg(test)]
mod shared_use_tests {
    use super::*;
    fn selected(src: &str) -> bool {
        let tree = get_or_parse_tree_pooled("group.js", src, "js").unwrap();
        assert!(!tree.root_node().has_error());
        let found = shared_use(
            tree.root_node(),
            src,
            &["loadParcel", "shipBox", "FREIGHT_LIMIT"],
        )
        .is_some();
        found
    }
    #[test]
    fn group_requires_an_actual_local_use_of_both_helpers() {
        let src="function loadParcel() {}\nfunction shipBox() {}\nfunction send() { return shipBox(loadParcel(), FREIGHT_LIMIT); }";
        assert!(selected(src));
        let large = format!(
            "{src}\nfunction second() {{\n{}return shipBox(loadParcel(), FREIGHT_LIMIT);\n}}",
            "    tick();\n".repeat(100)
        );
        assert!(!selected(&large));
        for s in [
            src.replace("send()", "send(shipBox)"),
            src.replace("shipBox(loadParcel()", "worker.shipBox(loadParcel()"),
            src.replace("FREIGHT_LIMIT", "'FREIGHT_LIMIT'"),
            src.replace("FREIGHT_LIMIT", "0 /* FREIGHT_LIMIT */"),
            src.replace(
                "function loadParcel() {}",
                "function other() { function loadParcel() {} }",
            ),
            format!("{src}\nfunction shipBox() {{}}"),
            format!("{src}\nfunction backup() {{ return shipBox(loadParcel(), FREIGHT_LIMIT); }}"),
        ] {
            assert!(!selected(&s), "{s}");
        }
    }
}
