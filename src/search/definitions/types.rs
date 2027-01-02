//! Rank exact type declarations before lexical mentions on a fresh identifier lookup.
use super::*;
use crate::search::{
    search_output::{completion::isolated, prepared_lines},
    search_tokens::count_block_tokens,
};
use support::{range, text, unwrap_declaration};

pub(super) fn eligible(name: &str, options: &SearchOptions<'_>) -> bool {
    !options.lsp
        && options.max_bytes.is_none()
        && name.len() <= 128
        && name.starts_with(char::is_uppercase)
        && name.chars().any(char::is_lowercase)
        && name.chars().all(|c| c.is_alphanumeric() || c == '_')
}

pub(super) fn lookup(
    name: &str,
    sources: &[(usize, String)],
    pool: &[&EarlyRankResult],
    options: &SearchOptions<'_>,
) -> Option<Vec<SearchResult>> {
    declarations(name, sources, pool, options, false)
}

// A bare compound can be a suffix of the type's actual name. Only use
// spellings from the existing source shortlist. Require one consistent
// spelling and a complete declaration, never a header hiding its methods.
pub(super) fn related(
    name: &str,
    sources: &[(usize, String)],
    pool: &[&EarlyRankResult],
    options: &SearchOptions<'_>,
) -> Option<Selection> {
    if !eligible(name, options)
        || options.max_results.is_some()
        || options.max_tokens.is_none()
        || options.no_merge
        || options.queries.first()?.trim() != name
        || pool.len() > retrieval::SCAN_FILES
    {
        return None;
    }
    let mut found = None;
    for (_, src) in sources {
        // A whole token, even with different case, competes with a suffix.
        for token in src.split(split).filter(|s| s.len() >= name.len()) {
            if token.as_bytes()[token.len() - name.len()..].eq_ignore_ascii_case(name.as_bytes())
                && (token.len() == name.len() || !token.ends_with(name))
            {
                return None;
            }
            if !token.contains(name) {
                continue;
            }
            let prefix = token.strip_suffix(name)?;
            if !prefix.ends_with(|c: char| c == '_' || c.is_lowercase() || c.is_ascii_digit())
                || found.is_some_and(|other| other != token)
            {
                return None;
            }
            found = Some(token);
        }
    }
    let full = found?;
    let mut hits = declarations(full, sources, pool, options, true)?;
    hits[0].context_role = Some(ContextRole::Candidate);
    Some(Selection::RelatedType(full.to_owned(), hits))
}

fn declarations(
    name: &str,
    sources: &[(usize, String)],
    pool: &[&EarlyRankResult],
    options: &SearchOptions<'_>,
    require_body: bool,
) -> Option<Vec<SearchResult>> {
    if !eligible(name, options) {
        return None;
    }
    // These are the same source snapshots the callable pass shortlisted.
    // Reuse its tree cache. Never open a path supplied by the query.
    let mut page = None;
    for (i, src) in sources {
        let f = pool[*i];
        let path = &f.path;
        if src.len() > 512 * 1024
            || !src.contains(name)
            || (!options.allow_tests && is_test_file(path))
        {
            continue;
        }
        let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(tree) = get_or_parse_tree_pooled(&path.to_string_lossy(), src, ext) else {
            continue;
        };
        let Some(lang) = get_language_impl(ext) else {
            continue;
        };
        let root = tree.root_node();
        if root.descendant_count() > 100_000 {
            continue;
        }
        let mut cursor = root.walk();
        // Some grammars synthesize a missing end-of-file terminator
        // (e.g. Go without a final newline). Require all declarations
        // to be intact even when the enclosing file has such an error.
        if root.has_error() && root.named_children(&mut cursor).any(|n| n.has_error()) {
            continue;
        }
        for item in root.named_children(&mut cursor) {
            let decl = unwrap_declaration(item);
            if !matches!(
                decl.kind(),
                "struct_item"
                    | "trait_item"
                    | "enum_item"
                    | "type_spec"
                    | "class_definition"
                    | "class_declaration"
                    | "interface_declaration"
                    | "enum_declaration"
                    | "struct_declaration"
                    | "record_declaration"
            ) {
                continue;
            }
            let Some(id) = decl.child_by_field_name("name") else {
                continue;
            };
            if text(id, src) != name
                || !isolated(item, src)
                || !f
                    .match_info
                    .content_matches
                    .values()
                    .any(|ls| ls.contains(&range(id).0))
            {
                continue;
            }
            if page.is_some() {
                return None;
            }
            let (lo, hi) = range(item);
            let end = if hi - lo < 16 && item.end_byte() - item.start_byte() <= 1536 {
                hi
            } else {
                range(id).1
            };
            if !options.allow_tests && !test_free(&tree, src, lang.as_ref(), (lo, end)) {
                return None;
            }
            let code = src
                .lines()
                .skip(lo - 1)
                .take(end + 1 - lo)
                .collect::<Vec<_>>()
                .join("\n");
            if code.len() > 2048
                || count_block_tokens(&code) > options.max_tokens.unwrap_or(2000) / 3
            {
                return None;
            }
            let head = SearchResult {
                file: path.to_str()?.to_string(),
                lines: (lo, end),
                node_type: decl.kind().into(),
                context_role: Some(ContextRole::Primary),
                code,
                ..Default::default()
            };
            let mut hits = vec![head];
            if decl.kind() == "struct_item" {
                methods(&mut hits, path, &tree, name, src, options);
            }
            // A header alone can hide the behavior of a requested type while
            // incidental lexical matches fill the rest of the page. Spend
            // at most half the page on a complete declaration.
            // Keep separate Rust impl methods and never trade a valid header
            // for an over-budget or test-containing block.
            if hits.len() == 1
                && end < hi
                && hi - lo < 192
                && item.end_byte() - item.start_byte() <= 8192
            {
                let full = src
                    .lines()
                    .skip(lo - 1)
                    .take(hi + 1 - lo)
                    .collect::<Vec<_>>()
                    .join("\n");
                let allowance = options
                    .max_tokens
                    .map_or(2560, |tokens| (tokens / 2).min(2560));
                if full.len() <= 8192
                    && count_block_tokens(&full) <= allowance
                    && (options.allow_tests || test_free(&tree, src, lang.as_ref(), (lo, hi)))
                {
                    hits[0].lines.1 = hi;
                    hits[0].code = full;
                }
            }
            if require_body && hits[0].lines.1 != hi {
                return None;
            }
            page = Some(hits);
        }
    }
    page
}

// A method or local helper can itself use a type of the same name.
// Offer both as candidates without replacing the callable or its support.
// Reuse the bounded shortlist, and never assume the name resolves here.
pub(super) fn companion(
    name: &str,
    docs: &[Candidate],
    sources: &[(usize, String)],
    pool: &[&EarlyRankResult],
    options: &SearchOptions<'_>,
) -> Option<SearchResult> {
    if options.max_results.is_some() {
        return None;
    }
    let mut matches = docs.iter().filter(|d| d.eligible && d.name == name);
    let d = matches.next()?;
    if matches.next().is_some()
        || d.test
        || d.owner.is_empty()
        || d.code.split(split).filter(|&s| s == name).nth(1).is_none()
    {
        return None;
    }
    // A second spelling in a string, comment or recursive call is weak
    // evidence. Require a type annotation or a local import as well.
    d.with_body(|body, src| {
        let mut pending = vec![body.parent()?];
        while let Some(n) = pending.pop() {
            match n.kind() {
                "type_identifier" if text(n, src) == name => return Some(()),
                "identifier" if text(n, src) == name => {
                    let parent = n.parent()?;
                    if parent.kind() == "type" {
                        return Some(());
                    }
                    // Only the imported name is evidence. Exclude module
                    // paths, renamed imports and qualified components.
                    if parent.kind() == "dotted_name" && text(parent, src) == name {
                        let import = parent.parent()?;
                        if import.kind() == "import_from_statement"
                            && import
                                .children_by_field_name("name", &mut import.walk())
                                .any(|item| item == parent)
                        {
                            return Some(());
                        }
                    }
                }
                _ => {}
            }
            pending.extend(n.named_children(&mut n.walk()));
        }
        None
    })?;
    let mut hit = lookup(name, sources, pool, options)?.into_iter().next()?;
    hit.context_role = Some(ContextRole::Candidate);
    Some(hit)
}

// The Rust impl is separate from the declaration. A lexical hit on the
// owner often has no matches in its methods. Use only direct, public API
// examples in the same module, leaving room for lexical alternatives.
fn methods(
    hits: &mut Vec<SearchResult>,
    path: &Path,
    tree: &tree_sitter::Tree,
    name: &str,
    src: &str,
    options: &SearchOptions<'_>,
) {
    let mut remaining = (options.max_tokens.unwrap_or(2000) / 3)
        .min(512)
        .saturating_sub(count_block_tokens(&hits[0].code));
    let root = tree.root_node();
    let mut bodies = vec![];
    let mut cur = root.walk();
    for item in root
        .named_children(&mut cur)
        .filter(|n| n.kind() == "impl_item")
    {
        let Some(mut ty) = item.child_by_field_name("type") else {
            continue;
        };
        if ty.kind() == "generic_type" {
            let Some(base) = ty.child_by_field_name("type") else {
                continue;
            };
            ty = base;
        }
        if ty.kind() == "type_identifier"
            && text(ty, src) == name
            && related::unconditional(path, item, src)
        {
            if let Some(body) = item.child_by_field_name("body") {
                bodies.push((body, item.child_by_field_name("trait").is_none()));
            }
        }
    }

    let Some(lang) = path
        .extension()
        .and_then(|s| s.to_str())
        .and_then(get_language_impl)
    else {
        return;
    };
    for (body, public) in bodies {
        let mut cur = body.walk();
        for n in body.named_children(&mut cur) {
            if remaining < 12 || hits.len() >= options.max_results.unwrap_or(9).min(9) {
                return;
            }
            if n.kind() != "function_item" || deprecated(n, src) {
                continue;
            }
            let (lo, hi) = range(n);
            if lo <= hits[0].lines.1
                || hi - lo > 48
                || n.end_byte() - n.start_byte() > 2304
                || !related::unconditional(path, n, src)
                || (public && !text(n, src).starts_with("pub "))
                || !isolated(n, src)
            {
                continue;
            }
            let start = n.start_byte() - n.start_position().column;
            let code = &src[start..n.end_byte()];
            if code.len() > 2304 {
                continue;
            }
            let tokens = count_block_tokens(code);
            if tokens > remaining
                || (!options.allow_tests && !test_free(tree, src, lang.as_ref(), (lo, hi)))
            {
                continue;
            }
            let method = SearchResult {
                file: hits[0].file.clone(),
                lines: (lo, hi),
                node_type: n.kind().into(),
                context_role: Some(ContextRole::Support),
                code: code.to_string(),
                ..Default::default()
            };
            if prepared_lines(&method).any(|(n, _)| n.is_none()) {
                continue;
            }
            hits.push(method);
            remaining -= tokens;
        }
    }
}

fn deprecated(node: Node, src: &str) -> bool {
    let mut prev = node.prev_named_sibling();
    while let Some(p) = prev {
        match p.kind() {
            "line_comment" | "block_comment" => {}
            "attribute_item" => {
                if p.named_child(0)
                    .and_then(|a| a.named_child(0))
                    .is_some_and(|id| text(id, src) == "deprecated")
                {
                    return true;
                }
            }
            _ => break,
        }
        prev = p.prev_named_sibling();
    }
    false
}

// Common lower-case words can also be precise property names. If all
// matching declarations are small getters, show them together as candidates.
// Keep ordinary references available through the normal session page.
pub(super) fn accessors(
    name: &str,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
) -> Option<Selection> {
    if options.session.is_none()
        || options.lsp
        || options.max_bytes.is_some()
        || options.max_results.is_some()
    {
        return None;
    }
    let mut hits = Vec::new();
    let mut owners = HashSet::new();
    let mut headers = Vec::new();
    for d in docs.iter().filter(|d| d.exact_name) {
        if d.name != name
            || d.ambiguous
            || d.test
            || !d.eligible
            || d.owner.is_empty()
            || d.lexical_owner
            || !owners.insert(&d.owner)
            || hits.len() >= 4
            || d.lines.1 - d.lines.0 > 16
            || d.code.len() > 1024
        {
            return None;
        }
        d.with_body(|body, src| {
            let method = body.parent()?;
            let getter = match method.kind() {
                "function_definition" => {
                    let wrapper = method.parent()?;
                    wrapper.kind() == "decorated_definition"
                        && wrapper.named_child_count() == 2
                        && text(wrapper.named_child(0)?, src).trim() == "@property"
                }
                "method_definition" => {
                    let mut cursor = method.walk();
                    let getter = method.children(&mut cursor).any(|n| n.kind() == "get");
                    getter
                }
                _ => false,
            };
            (getter && isolated(super::wrapper(method), src)).then_some(())
        })?;
        hits.push(result(d, ContextRole::Candidate, intent));
        if let Some(header) = heritage::declaring_class(d) {
            headers.push(header);
        }
    }
    if hits.len() < 2 {
        return None;
    }
    // Keep evidence in the files defining types the getters mention.
    // Use owners in the current shortlist, with no extra source reads.
    let names: HashSet<_> = hits.iter().flat_map(|hit| capitals(&hit.code)).collect();
    let related = docs
        .iter()
        .filter(|d| names.contains(d.owner.as_str()))
        .map(|d| d.path.to_string_lossy().into_owned())
        .collect();
    heritage::append_headers(&mut hits, headers, options);
    (hits
        .iter()
        .map(|h| count_block_tokens(&h.code))
        .sum::<usize>()
        <= options.max_tokens.unwrap_or(2000) / 2)
        .then_some(Selection::Accessors(hits, related))
}

fn split(c: char) -> bool {
    !c.is_alphanumeric() && c != '_' && c != '$'
}

pub(in crate::search) fn mentions(code: &str, spelling: &str) -> bool {
    code.split(split).any(|s| s == spelling)
}

fn capitals(s: &str) -> impl Iterator<Item = &str> {
    s.split(split)
        .filter(|s| s.starts_with(char::is_uppercase) && s.len() >= 3)
}

// Keep files intact for exact spellings and related declarations. Defer
// after limiting so lower-ranked blocks cannot refill the page and displace
// stronger hits. The next session read uses the ordinary lexical ranking.
pub(in crate::search) fn defer(
    page: &mut crate::models::LimitedSearchResults,
    name: &str,
    accessor_files: Option<HashSet<String>>,
) {
    if accessor_files.is_some() && page.limits_applied.is_none() {
        return;
    }
    let kept = if let Some(related) = accessor_files {
        if !page
            .results
            .iter()
            .any(|r| r.context_role == Some(ContextRole::Candidate))
        {
            return;
        }
        related
    } else {
        let Some(head) = page
            .results
            .first()
            .filter(|h| h.context_role == Some(ContextRole::Primary))
        else {
            return;
        };
        let mut names = HashSet::from([name]);
        names.extend(capitals(head.code.lines().next().unwrap_or_default()));
        let mut files = HashSet::from([head.file.clone()]);
        for hit in &page.results {
            if !files.contains(&hit.file) && hit.code.split(split).any(|s| names.contains(s)) {
                files.insert(hit.file.clone());
            }
        }
        files
    };
    let (visible, mut later): (Vec<_>, Vec<_>) = std::mem::take(&mut page.results)
        .into_iter()
        .partition(|h| h.context_role.is_some() || kept.contains(&h.file));
    page.results = visible;
    if later.is_empty() {
        return;
    }
    // A search without explicit limits still needs an accurate count
    // and a continuation hint if we move any blocks off this page.
    let limits = page
        .limits_applied
        .get_or_insert(crate::models::SearchLimits {
            max_results: None,
            max_bytes: None,
            max_tokens: None,
            total_bytes: 0,
            total_tokens: 0,
        });
    limits.total_bytes = page.results.iter().map(|h| h.code.len()).sum();
    if limits.max_tokens.is_some() {
        limits.total_tokens = page
            .results
            .iter()
            .map(|h| count_block_tokens(&h.code))
            .sum();
    }
    limits.max_results = Some(page.results.len());
    later.append(&mut page.skipped_files);
    page.skipped_files = later;
}

// This is a lexical ranking hint. Keep attributes and preprocessor
// directives eligible. Comment hits are still available as lexical results.
fn use_line(line: &str, name: &str) -> bool {
    let text = line.trim_start();
    if ["/*", "* ", "*/", "# "]
        .iter()
        .any(|prefix| text.starts_with(prefix))
    {
        return false;
    }
    let code = text.split_once("//").map_or(text, |(before, _)| before);
    mentions(code, name)
}

// Protect the highest ranked use. Then favor files with multiple references.
// Multiple hits on one physical line are still just one reference.
pub(in crate::search) fn prioritize(hits: &mut [SearchResult], name: &str) {
    const SATURATION: usize = 4;
    let mut by_file: HashMap<String, HashSet<usize>> = HashMap::new();
    let mut first = None;
    for (i, hit) in hits.iter().enumerate() {
        if hit.code.contains(name) {
            let rows = by_file.entry(hit.file.clone()).or_default();
            if rows.len() == SATURATION {
                continue;
            }
            for (offset, line) in hit.code.lines().enumerate() {
                if use_line(line, name) {
                    first.get_or_insert(i);
                    rows.insert(hit.lines.0 + offset);
                    if rows.len() == SATURATION {
                        break;
                    }
                }
            }
        }
    }
    let Some(i) = first else {
        return;
    };
    hits[..=i].rotate_right(1);
    hits[1..].sort_by_cached_key(|hit| {
        let weight = by_file
            .get(&hit.file)
            .filter(|_| hit.code.lines().any(|line| use_line(line, name)))
            .map_or(0, HashSet::len);
        std::cmp::Reverse(weight)
    });
}

// An oversized reference (such as a nested method of a module factory)
// can stop the raw limiter before the first caller reaches the renderer.
pub(in crate::search) fn fit(
    page: &crate::models::LimitedSearchResults,
    options: &SearchOptions<'_>,
    xml: bool,
    scoped: Option<&str>,
) -> Option<Vec<SearchResult>> {
    let [query] = options.queries else {
        return None;
    };
    let name = scoped.unwrap_or_else(|| query.trim());
    let head = page.results.first()?;
    if options.max_results.is_some()
        || match scoped {
            Some(_) => page
                .results
                .iter()
                .any(|h| h.context_role.is_some() || h.file != head.file),
            None => head.context_role != Some(ContextRole::Primary),
        }
        || page.skipped_files.is_empty()
    {
        return None;
    }
    let cap = options.max_tokens?;
    // Reserve this retry for large raw blocks. The actual admission check
    // below uses the combined rendered cost of all blocks on the page.
    const MAX_BYTES: usize = 512 * 1024;
    let first = &page.skipped_files[0];
    if first.code.len() > MAX_BYTES
        || !mentions(&first.code, name)
        || count_block_tokens(&first.code) < cap.div_ceil(4)
    {
        return None;
    }
    let mut focus = Vec::new();
    let mut left = MAX_BYTES;
    for hit in page.skipped_files.iter().take(8) {
        let Some(next) = left.checked_sub(hit.code.len()) else {
            break;
        };
        if hit.context_role.is_some()
            || match scoped {
                Some(_) => hit.file != head.file,
                None => page.results.iter().any(|h| h.file == hit.file),
            }
            || !mentions(&hit.code, name)
        {
            break;
        }
        left = next;
        let mut one = hit.clone();
        let Some(original) = one.matched_lines.as_mut() else {
            break;
        };
        // Keep nearby lexical matches on ordinary outlines. In a broad
        // block, seed the existing AST renderer only at actual spellings.
        if original.len() > 8 {
            let offsets: HashSet<_> = hit
                .code
                .lines()
                .enumerate()
                .filter_map(|(i, row)| mentions(row, name).then_some(i))
                .collect();
            original.retain(|n| offsets.contains(n));
            if original.is_empty() {
                break;
            }
        }
        focus.push(one);
    }
    // A compacted method can leave room for several small split-word
    // matches. Admit the complete adjacent tail only if its *combined*
    // outline fits. Never displace a direct hit to make room for it.
    if scoped.is_some() && !focus.is_empty() {
        let rest = &page.skipped_files[focus.len()..];
        if !rest.is_empty()
            && rest.len() <= 8
            && rest.iter().all(|r| {
                r.file == head.file
                    && r.context_role.is_none()
                    && r.matched_by_filename != Some(true)
                    && r.code.len() <= 1024
                    && !mentions(&r.code, name)
            })
        {
            let direct = focus.len();
            focus.extend_from_slice(rest);
            let trial =
                crate::search::search_output::type_page(&page.results, &focus, options, xml);
            if trial
                .as_ref()
                .is_some_and(|v| v.len() == page.results.len() + focus.len())
            {
                return trial;
            }
            focus.truncate(direct);
        }
    }
    crate::search::search_output::type_page(&page.results, &focus, options, xml)
}
