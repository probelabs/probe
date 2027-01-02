//! Preview the declarations for a bare identifier within a bounded AST lookup.
//! The receiver is unknown, so no candidate implies dispatch.
use super::super::*;
use crate::extract::symbol_finder::method_name;
use crate::search::search_output;

pub(in crate::search::definitions) fn supports_overloads(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|s| s.to_str()),
        Some("java" | "cs" | "cpp" | "cc" | "cxx" | "hpp" | "hxx" | "h")
    )
}

pub(in crate::search::definitions) fn word_methods(
    name: &str,
    intent: &Intent,
    options: &SearchOptions<'_>,
    pool: &[&EarlyRankResult],
    excluded: &HashSet<PathBuf>,
) -> Option<Vec<SearchResult>> {
    let files: Vec<_> = pool
        .iter()
        .copied()
        .filter(|file| !excluded.contains(&file.path) && !is_test_file(&file.path))
        .take(CANDIDATE_FILES + 1)
        .collect();
    if files.is_empty()
        || files.len() > CANDIDATE_FILES
        || !files.iter().all(|f| supports_overloads(&f.path))
    {
        return None;
    }
    let docs: Vec<_> = retrieval::member_sources(&files)?
        .into_par_iter()
        .flat_map_iter(|(i, src)| candidates_in_source(files[i], &src, intent, false))
        .collect();
    bare_methods(&docs, name, intent, options, &files)
}

// Preserve the original AST batch (including different casings and test
// declarations). When it already found overloads, check remaining exact
// spellings in the bounded source cache for a declaration we would hide.
pub(in crate::search::definitions) fn accounted(
    name: &str,
    intent: &Intent,
    pool: &[&EarlyRankResult],
    sources: &[(usize, String)],
    excluded: &HashSet<PathBuf>,
) -> bool {
    for (i, file) in pool.iter().enumerate() {
        if excluded.contains(&file.path) || is_test_file(&file.path) {
            continue;
        }
        let Some(pos) = sources.iter().position(|(j, _)| *j == i) else {
            return false;
        };
        if pos >= CANDIDATE_FILES
            && candidates_in_source(file, &sources[pos].1, intent, false)
                .iter()
                .any(|d| d.name == name || named_leaf(d, name))
        {
            return false;
        }
    }
    true
}

pub(in crate::search::definitions) fn named_leaf(d: &Candidate, name: &str) -> bool {
    d.name.contains("::")
        && d.name.ends_with(name)
        && owner_context::declaration_node(d).is_some_and(|(node, src)| {
            matches!(method_name(node, src.as_bytes()), Some((Some(_), leaf)) if leaf == name)
        })
}

/// Macro modifiers can disrupt a C++ return type or leave an extra
/// identifier in front of the declarator. Only display a short body with
/// intact arguments and a verified name. Never infer a receiver or call.
pub(in crate::search::definitions) fn preview(
    d: &Candidate,
    name: &str,
    intent: &Intent,
) -> Option<SearchResult> {
    let (node, src) = owner_context::declaration_node(d)?;
    let decl = node.child_by_field_name("declarator")?;
    let body = node.child_by_field_name("body")?;
    if !node.has_error()
        || !matches!(
            d.path.extension().and_then(|s| s.to_str()),
            Some("cpp" | "cc" | "cxx" | "h" | "hpp" | "hxx")
        )
        || node.kind() != "function_definition"
        || node.child_by_field_name("type").is_none()
        || decl.kind() != "function_declarator"
        || decl.child_by_field_name("parameters")?.has_error()
        || method_name(node, src.as_bytes())?.1 != name
        || body.kind() != "compound_statement"
        || body.has_error()
        || d.lines.1 - d.lines.0 >= FULL_LINES
        || d.code.len() > FULL_BYTES
        || d.code != support::text(wrapper(node), src)
        || !search_output::completion::isolated(wrapper(node), src)
    {
        return None;
    }
    let mut hit = result(d, ContextRole::Candidate, intent);
    hit.parent_context = None;
    hit.symbol_signature = None;
    Some(hit)
}

// Only elide an identical prototype. Include lexical namespaces, nested
// owners and the qualifiers following the parameters (e.g. const and &&).
// Template equivalence needs more information than a name lookup provides.
fn signature<'s>(declarator: Node<'_>, src: &'s str) -> Option<(Vec<&'s str>, &'s str)> {
    let mut scopes = Vec::new();
    for parent in std::iter::successors(declarator.parent(), |n| n.parent()) {
        match parent.kind() {
            "template_declaration" => return None,
            "namespace_definition" | "class_specifier" | "struct_specifier" => {
                scopes.push(support::text(parent.child_by_field_name("name")?, src));
            }
            _ => {}
        }
    }
    scopes.reverse();
    let mut id = declarator.child_by_field_name("declarator")?;
    while id.kind() == "qualified_identifier" {
        scopes.push(support::text(id.child_by_field_name("scope")?, src));
        id = id.child_by_field_name("name")?;
    }
    let start = declarator.child_by_field_name("parameters")?.start_byte();
    Some((scopes, src.get(start..declarator.end_byte())?))
}

// Unlike a directly ranked name, replacing a lexical C++ response can
// hide a specialization or a declaration with no visible definition.
// Require matching owner and parameter text before eliding a prototype.
// Unresolved prototypes still allow lexical ordering, but a competing
// field, type or variable keeps the lexical ranking intact.
pub(in crate::search::definitions) fn external_page(
    name: &str,
    sources: &[(usize, String)],
    pool: &[&EarlyRankResult],
    docs: &[Candidate],
) -> Option<bool> {
    let mut signatures = HashSet::new();
    let mut complete = true;
    for d in docs.iter().filter(|d| named_leaf(d, name)) {
        let (node, src) = owner_context::method(d)?;
        let key = crate::extract::symbol_finder::declarator_name(node)
            .and_then(|id| id.parent())
            .and_then(|parent| signature(parent, src))?;
        signatures.insert(key);
    }
    for (index, src) in sources {
        let path = &pool[*index].path;
        let ext = path.extension()?.to_str()?;
        if !matches!(ext, "cpp" | "cc" | "cxx" | "hpp" | "hxx" | "h") {
            // The C++ inventory cannot validate an interface, binding or
            // declaration in another language. Keep the lexical results.
            complete = false;
            continue;
        }
        let tree = get_or_parse_tree_pooled(&path.to_string_lossy(), src, ext).ok()?;
        let root = tree.root_node();
        for (index, (start, _)) in src.match_indices(name).enumerate() {
            if index >= 1024 {
                return None;
            }
            let id = root.named_descendant_for_byte_range(start, start + name.len())?;
            if support::text(id, src) != name {
                continue;
            }
            let Some(parent) = id.parent() else { continue };
            if matches!(
                parent.kind(),
                "template_function"
                    | "template_method"
                    | "field_declaration"
                    | "pointer_declarator"
                    | "reference_declarator"
                    | "parenthesized_declarator"
                    | "array_declarator"
                    | "declaration"
                    | "init_declarator"
                    | "type_definition"
                    | "alias_declaration"
                    | "class_specifier"
                    | "struct_specifier"
                    | "enum_specifier"
            ) {
                return None;
            }
            if parent.kind() != "function_declarator"
                || parent.child_by_field_name("declarator") != Some(id)
            {
                continue;
            }
            let declaration = parent.parent()?;
            if declaration.kind() == "function_definition" {
                continue;
            }
            let key = signature(parent, src)?;
            if !signatures.remove(&key) {
                complete = false;
            }
        }
    }
    Some(complete)
}

// With no supplied owner, each receiver is a possibility. A bare lookup
// must not select an overload by declaration order or silently omit a body.
pub(in crate::search::definitions) fn bare_methods(
    docs: &[Candidate],
    name: &str,
    intent: &Intent,
    options: &SearchOptions<'_>,
    pool: &[&EarlyRankResult],
) -> Option<Vec<SearchResult>> {
    if !bare_name(name) {
        return None;
    }
    let mut methods: Vec<_> = docs
        .iter()
        // As in the ranker, a test helper is not an alternative to a
        // production method. A selected test keeps its original page.
        .filter(|d| !d.test && (d.name == name || named_leaf(d, name)))
        .collect();
    if methods.is_empty()
        || methods.len() == 1 && methods[0].name == name
        || methods.len() > CANDIDATE_FILES
        || options
            .max_results
            .is_some_and(|limit| methods.len() > limit)
    {
        return None;
    }
    methods.sort_by_key(|d| (&d.path, d.lines));
    // Keep the overload bound for a single source. Independent receiver
    // files can share the existing AST batch when the whole group fits.
    if methods
        .chunk_by(|a, b| a.path == b.path)
        .any(|group| group.len() > 16)
    {
        return None;
    }
    let receivers = methods.iter().any(|d| !supports_overloads(&d.path));
    // Matching stores in multiple setters can crowd out the decision
    // that uses the field. Leave those to the normal consumer lookup.
    if receivers
        && bare_compound(name)
        && methods
            .iter()
            .filter(|d| d.code.matches(name).nth(1).is_some() && consumers::stored(d, name))
            .nth(1)
            .is_some()
    {
        return None;
    }
    let mut out = Vec::new();
    for d in methods {
        if !d.eligible || out.iter().any(|h| roots::overlaps(h, &d.path, d.lines)) {
            return None;
        }
        let Some((node, src)) = owner_context::method(d) else {
            if !supports_overloads(&d.path) {
                return None;
            }
            let mut hit = preview(d, name, intent)?;
            if !fits_page(&out, None, &hit.code, options) {
                return None;
            }
            hit.rank = Some(out.len() + 1);
            out.push(hit);
            continue;
        };
        if !supports_overloads(&d.path) {
            // Only syntax that distinguishes a method from an ordinary
            // function is eligible here. Keep dynamic bindings, getters
            // and free functions on their existing lookup and read paths.
            if d.owner.is_empty()
                || d.lexical_owner
                || d.ambiguous
                || d.runtime_row.is_some()
                || d.name != name
                || node.child_by_field_name("body").is_none()
                || !matches!(
                    node.kind(),
                    "method_declaration" | "method_definition" | "function_item"
                )
                || node.kind() == "method_definition"
                    && node
                        .children(&mut node.walk())
                        .any(|c| matches!(c.kind(), "get" | "set"))
            {
                return None;
            }
        } else {
            match node.kind() {
                "method_declaration" if d.name == name => {}
                "function_definition" if method_name(node, src.as_bytes())?.1 == name => {}
                _ => return None,
            }
        }
        let mut required = super::controls::required(d, intent)?;
        if receivers && (d.lines.1 - d.lines.0 >= FULL_LINES || d.code.len() > FULL_BYTES) {
            // A receiver preview replaces the lexical blocks in this span,
            // including on later pages. Keep their matches in the outline.
            let file = pool.iter().find(|file| file.path == *d.path)?;
            required.extend(lexical::matching_rows(file, d));
            required.sort_unstable();
            required.dedup();
        }
        super::local::append(&mut out, d, intent, options, &required)?;
        let hit = out.last()?;
        if hit.context_role == Some(ContextRole::CandidateOutline)
            && receivers
            && !lexical::keeps_rows(hit, &required)
        {
            return None;
        }
    }
    search_output::choices_fit(&out, options).then_some(out)
}

// The primary can be a different overload from the ones that share a
// validation step. Reuse call resolution, and require two distinct visible
// callers of the same short guard before adding a single supporting body.
fn shared_guard(
    group: &[SearchResult],
    best: &Candidate,
    options: &SearchOptions<'_>,
) -> Option<SearchResult> {
    if !(2..=4).contains(&group.len())
        || options.max_results.is_some_and(|n| group.len() >= n)
        || best.path.as_path() != Path::new(&group[0].file)
        || group.iter().any(|r| r.file != group[0].file)
    {
        return None;
    }
    let file = Path::new(&group[0].file);
    let mut seen = HashMap::new();
    for caller in group
        .iter()
        .filter(|r| r.context_role == Some(ContextRole::Candidate) && r.lines.1 - r.lines.0 < 10)
    {
        for helper in support::supporting_context(file, caller.lines, false, None, true) {
            if helper.call_site.is_none()
                || helper.file != caller.file
                || helper.lines.1 - helper.lines.0 >= 10
                || helper.code.len() > 720
                || group
                    .iter()
                    .any(|hit| roots::overlaps(hit, file, helper.lines))
            {
                continue;
            }
            if seen
                .insert(helper.lines, caller.lines)
                .is_some_and(|earlier| earlier != caller.lines)
                && fits_page(group, None, &helper.code, options)
            {
                let (source, tree) = best.snapshot()?;
                let method = support::focus_node(tree.root_node(), helper.lines)?;
                let body = method.child_by_field_name("body")?;
                let guard = body
                    .named_children(&mut body.walk())
                    .any(search_output::early_exit_guard);
                if guard && support::text(wrapper(method), source) == helper.code {
                    return Some(helper);
                }
            }
        }
    }
    None
}

// Keep useful helpers and already linked overloads. Only the alternative
// signatures are disposable, and only if their bodies can take their place.
pub(in crate::search::definitions) fn complete(
    mut group: Vec<SearchResult>,
    selected: &[SearchResult],
    best: &Candidate,
    options: &SearchOptions<'_>,
) -> Option<Vec<SearchResult>> {
    let first = selected.first()?;
    if !group
        .iter()
        .any(|g| g.file == first.file && g.lines == first.lines)
    {
        return None;
    }
    // A directory query may identify several owners. Keep the previously
    // ranked file first, even when the client clips the rendered reply.
    group.sort_by_key(|g| g.file != first.file);
    let alternative = |hit: &SearchResult| hit.context_role == Some(ContextRole::Alternative);
    if selected.iter().any(|s| {
        alternative(s)
            && !group
                .iter()
                .any(|g| g.file == s.file && g.lines.0 == s.lines.0)
    }) {
        return None;
    }
    if selected.iter().skip(1).all(alternative) {
        if let Some(helper) = shared_guard(&group, best, options) {
            group.push(helper);
            if !search_output::choices_fit(&group, options) {
                group.pop();
            }
        }
        for (rank, hit) in group.iter_mut().enumerate() {
            hit.rank = Some(rank + 1);
        }
        return Some(group);
    }
    let mut out: Vec<_> = selected
        .iter()
        .filter(|s| !alternative(s))
        .cloned()
        .collect();
    // Keep the original helper links, but include the selected branch
    // labels from the direct method preview when the primary was compact.
    if first.context_role == Some(ContextRole::Focused) {
        let primary = group
            .iter()
            .find(|g| g.file == first.file && g.lines == first.lines)?;
        if primary.context_role == Some(ContextRole::CandidateOutline) {
            out[0].code.clone_from(&primary.code);
            out[0].matched_lines = None;
        }
    }
    group.retain(|g| !out.iter().any(|s| s.file == g.file && s.lines == g.lines));
    if group.is_empty()
        || options
            .max_results
            .is_some_and(|limit| group.len() + out.len() > limit)
        || group.iter().any(|g| {
            out.iter()
                .any(|s| roots::overlaps(s, Path::new(&g.file), g.lines))
        })
    {
        return None;
    }
    // Several viable methods remain even if the leading preview has
    // supporting context. Its rank cannot establish the intended receiver.
    super::mark_candidates(&mut out);
    out.append(&mut group);
    if !fits_page(&out, None, "", options) {
        return None;
    }
    for (i, h) in out.iter_mut().enumerate() {
        h.rank = Some(i + 1);
    }
    Some(out)
}
