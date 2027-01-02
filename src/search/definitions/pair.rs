//! Bare identifier pairs often specify an operation and its context. Keep
//! explicit syntax, references and ordinary prose on their existing paths.

use super::*;
use crate::search::search_output::{focused_rows, prepared, prepared_lines};
use std::io::Read;
mod site;

const SOURCE_LIMIT: u64 = 512 * 1024;
const MAX_SUPPLEMENT_ROWS: usize = 128;
const MAX_SUPPLEMENT_TOKENS: usize = 1800;

pub(super) fn names(query: &str) -> Option<[&str; 2]> {
    let pair = identifiers(query)?;
    pair.iter().any(|w| distinctive(w)).then_some(pair)
}

// A type and a field are not a pair of callable declarations. A method on
// that type reading the requested field is stronger evidence than another
// helper connected only to the primary. Inspect executable syntax only.
fn uses_member(doc: &Candidate, name: &str) -> bool {
    if !doc.code.contains(name) || doc.static_method {
        return false;
    }
    doc.with_body(|body, src| member_access(body, src, name)) == Some(true)
}

// Only unwrapped field reads nominate a method. A projected function can
// sit inside parentheses or a non-null assertion before the invocation.
fn called_member(mut access: Node<'_>) -> bool {
    while let Some(parent) = access.parent() {
        if matches!(
            parent.kind(),
            "parenthesized_expression" | "non_null_expression"
        ) {
            access = parent;
            continue;
        }
        return ["function", "callee", "constructor", "macro"]
            .iter()
            .any(|field| parent.child_by_field_name(field) == Some(access))
            || (parent.kind().contains("call") || parent.kind().contains("invocation"))
                && parent.named_child(0) == Some(access);
    }
    false
}

// A local binding with the same spelling is not the method receiver.
// Decline this optional promotion on ambiguity anywhere in the short body,
// including a comprehension whose binding follows the access in the source.
fn receiver_rebound(body: Node<'_>, src: &str, name: &str) -> bool {
    let binds = |id: Node<'_>| id.kind() == "identifier" && support::text(id, src) == name;
    let mut stack = vec![body];
    let mut cursor = body.walk();
    while let Some(n) = stack.pop() {
        if super::super::search_output::is_function(n.kind()) || n.kind() == "class_definition" {
            if n.child_by_field_name("name").is_some_and(binds) {
                return true;
            }
            continue;
        }
        let target = match n.kind() {
            "for_statement" | "for_in_clause" | "range_clause" | "receive_statement" => {
                n.child_by_field_name("left")
            }
            "type_switch_statement" | "as_pattern" => n.child_by_field_name("alias"),
            "named_expression" => n.child_by_field_name("name"),
            "as_pattern_target" if support::text(n, src) == name => return true,
            "var_spec" | "const_spec" => {
                if n.children_by_field_name("name", &mut cursor).any(binds) {
                    return true;
                }
                None
            }
            _ => super::super::search_output::binding(n),
        };
        if let Some(lhs) = target {
            // Go groups assignment targets into an expression list, even
            // for one name. Writing through a field does not rebind its base.
            if lhs.kind() == "expression_list" {
                if lhs.named_children(&mut cursor).any(binds) {
                    return true;
                }
            } else if support::assignment_targets(lhs).any(binds) {
                return true;
            }
        }
        stack.extend(n.named_children(&mut cursor));
    }
    false
}

fn member_access(body: Node<'_>, src: &str, name: &str) -> Option<bool> {
    let receiver = support::receiver_binding(body.parent()?, src).map(|n| support::text(n, src));
    if receiver.is_some_and(|r| receiver_rebound(body, src, r)) {
        return Some(false);
    }
    for id in support::occurrences(body, src, name) {
        let access = id.parent()?;
        let Some((mut base, field)) = field::member(access) else {
            continue;
        };
        if field != id || called_member(access) {
            continue;
        }
        while let Some((parent, _)) = field::member(base) {
            base = parent;
        }
        let root = support::text(base, src);
        // Without an explicit binding, require a receiver keyword in the
        // grammar. An ordinary identifier named self is not proof.
        if !receiver.map_or_else(|| matches!(base.kind(), "this" | "self"), |r| root == r) {
            continue;
        }
        let nested = std::iter::successors(access.parent(), |n| n.parent())
            .take_while(|n| *n != body)
            .any(|n| {
                super::super::search_output::is_function(n.kind())
                    || matches!(n.kind(), "class_body" | "class_definition")
                    || n.kind().contains("string")
                    || n.kind().contains("comment")
            });
        if !nested {
            return Some(true);
        }
    }
    Some(false)
}

// The selector retains ranked overflow for the next page. Bound the
// visible prefix using both the raw limiter and the outline row costs.
fn visible_prefix(out: &[SearchResult], options: &SearchOptions<'_>) -> usize {
    let mut high = out.len().min(options.max_results.unwrap_or(usize::MAX));
    if identifiers::fits(&out[..high], options) {
        return high;
    }
    let mut low = 0;
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        if identifiers::fits(&out[..mid], options) {
            low = mid;
        } else {
            high = mid;
        }
    }
    low
}

pub(super) fn prioritize_member(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
) {
    let [query] = options.queries else { return };
    let Some(pair) = names(query) else { return };
    let Some(first) = out.first() else { return };
    if options.reranker != "bm25"
        || options.no_merge
        || options.exact
        || options.lsp
        || options.max_results.is_some_and(|cap| cap < 2)
        || !pair.iter().all(|name| distinctive(name))
        || docs
            .iter()
            .any(|d| !d.test && pair.contains(&d.name.as_str()))
    {
        return;
    }
    let mut uses = docs.iter().filter(|d| {
        if d.test
            || !d.eligible
            || !evidence::linkable(d)
            || d.lexical_owner
            || d.path.as_path() != Path::new(&first.file)
            || d.code.len() > FULL_BYTES
        {
            return false;
        }
        let Some(i) = pair.iter().position(|name| *name == d.owner) else {
            return false;
        };
        uses_member(d, pair[1 - i])
    });
    let Some(mut current) = uses.next() else {
        return;
    };
    if uses.next().is_some() {
        return;
    }

    // Keep the primary. Follow at most two unique, previously resolved
    // same-owner caller links. Never manufacture an edge from shared text.
    let limit = options.max_results.unwrap_or(usize::MAX);
    let mut visible = visible_prefix(out, options);
    let mut position = 1;
    for depth in 0..=2 {
        if position > visible || position >= limit {
            break;
        }
        let overlap = out.iter().position(|h| {
            Path::new(&h.file) == current.path.as_path()
                && h.lines.0 <= current.lines.1
                && current.lines.0 <= h.lines.1
        });
        if overlap.is_some_and(|index| index < position) {
            if depth > 0 {
                break;
            }
        } else {
            if let Some(index) = overlap {
                out[position..=index].rotate_right(1);
            } else {
                out.insert(position, result(current, ContextRole::Support, intent));
            }
            // A reorder within the page costs nothing. A new member must
            // fit alongside all visible helpers unless the count is full.
            let shown = if overlap.is_some_and(|index| index < visible) {
                visible
            } else {
                (visible + 1).min(limit)
            };
            if !identifiers::fits(&out[..shown], options) {
                if let Some(index) = overlap {
                    out[position..=index].rotate_left(1);
                } else {
                    out.remove(position);
                }
                break;
            }
            visible = shown;
            position += 1;
        }
        if depth == 2 {
            break;
        }
        let mut callers = docs.iter().filter(|d| {
            !d.test
                && d.eligible
                && d.code.len() <= FULL_BYTES
                && d.links
                    .iter()
                    .any(|(p, line, _)| *p == current.path && *line == current.lines.0)
                && d.same_type(current)
        });
        let Some(caller) = callers.next() else { break };
        if callers.next().is_some() {
            break;
        }
        current = caller;
    }
}

// A common operand may have no lexical rows even though the shortlist
// contains its definition. Recover it before ranking discards that metadata.
// Never add a broad lexical search for a stop word or infer a call edge.
pub(super) struct Missing {
    anchor: (Arc<PathBuf>, (usize, usize)),
    hit: SearchResult,
}

impl Missing {
    pub(super) fn find(
        docs: &[Candidate],
        intent: &Intent,
        options: &SearchOptions<'_>,
        allowed: &HashSet<PathBuf>,
    ) -> Option<Self> {
        let [query] = options.queries else {
            return None;
        };
        if options.lsp
            || options.exact
            || options.dry_run
            || options.no_merge
            || options.reranker != "bm25"
            || options.max_results.is_some_and(|n| n < 2)
            || query.len() > 2048
            || intent.forced
            || intent.identifier.is_some()
        {
            return None;
        }
        let [a, b] = names(query)?;
        let unique = |name: &str| {
            let mut matches = docs.iter().filter(|d| !d.test && d.name == name);
            let d = matches.next()?;
            (matches.next().is_none()
                && !d.ambiguous
                && !d.lexical_owner
                && safe_target(&d.path)
                && allowed.contains(d.path.as_ref()))
            .then_some(d)
        };
        let (a, b) = (unique(a)?, unique(b)?);
        let (anchor, omitted) = match (a.eligible, b.eligible) {
            (true, false) => (a, b),
            (false, true) => (b, a),
            _ => return None,
        };
        let lower = omitted.name.to_lowercase();
        if !anchor.linkable
            || omitted.path.parent() != anchor.path.parent()
            || omitted.path.extension() != anchor.path.extension()
            || anchor
                .code
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|name| name == omitted.name)
            || crate::search::tokenization::tokenize(&omitted.name)
                .iter()
                .any(|stem| !stem.is_empty() && lower.contains(stem))
        {
            return None;
        }
        // Ineligible declarations have no linkability metadata. Check the
        // original declaration boundary before rendering its source rows.
        let (node, src) = owner_context::method(omitted)?;
        let unit = wrapper(node);
        if unit.has_error() || !super::super::search_output::completion::isolated(unit, src) {
            return None;
        }
        let hit = owner_context::member_hit(omitted, intent)?;
        (count_block_tokens(&hit.code) <= 600).then(|| Self {
            anchor: (anchor.path.clone(), anchor.lines),
            hit,
        })
    }

    pub(super) fn append(self, out: &mut Vec<SearchResult>, options: &SearchOptions<'_>) {
        if options.max_results.is_some_and(|n| out.len() >= n)
            || !out.iter().any(|r| {
                r.context_role == Some(ContextRole::Primary)
                    && r.lines == self.anchor.1
                    && Path::new(&r.file) == self.anchor.0.as_path()
            })
            || out.iter().any(|r| {
                r.file == self.hit.file
                    && r.lines.0 <= self.hit.lines.1
                    && r.lines.1 >= self.hit.lines.0
            })
            || !fits_page(out, None, &self.hit.code, options)
        {
            return;
        }
        out.push(self.hit);
    }
}

pub(in crate::search) fn identifiers(query: &str) -> Option<[&str; 2]> {
    let mut words = query.split_whitespace();
    let pair = [words.next()?, words.next()?];
    if words.next().is_some() || pair[0].to_lowercase() == pair[1].to_lowercase() {
        return None;
    }
    pair.iter().all(|w| operand(w)).then_some(pair)
}

pub(super) fn operand(word: &str) -> bool {
    !(word.trim_matches('_').is_empty()
        || !word.starts_with(|c: char| c.is_alphabetic() || c == '_')
        || !word.chars().all(|c| c.is_alphanumeric() || c == '_')
        || matches!(
            word.to_ascii_lowercase().as_str(),
            "and"
                | "or"
                | "not"
                | "list"
                | "usage"
                | "usages"
                | "uses"
                | "caller"
                | "callers"
                | "calls"
                | "call"
                | "called"
                | "references"
                | "reference"
                | "all"
                | "every"
                | "throughout"
                | "examples"
                | "example"
                | "imports"
                | "import"
                | "who"
        ))
}

pub(super) fn distinctive(word: &str) -> bool {
    let bytes = word.as_bytes();
    word.trim_matches('_').contains('_')
        || bytes
            .windows(2)
            .any(|p| p[0].is_ascii_lowercase() && p[1].is_ascii_uppercase())
        || bytes.windows(3).any(|p| {
            p[0].is_ascii_uppercase() && p[1].is_ascii_uppercase() && p[2].is_ascii_lowercase()
        })
}

// Rescue a lexical fallback only when the requested methods themselves
// supply the evidence. A name in prose, a callback or a call through a
// different receiver cannot nominate a caller. Keep ordinary rendering and
// its compaction, dependency and budget checks.
pub(super) fn caller(docs: &[Candidate], options: &SearchOptions<'_>) -> Option<usize> {
    let [query] = options.queries else {
        return None;
    };
    let pair = names(query)?;
    if options.dry_run
        || options.reranker != "bm25"
        || options.max_results.is_some_and(|n| n < 2)
        || overloads::asks_for_types(query)
        || pair.contains(&docs.first()?.name.as_str())
    {
        return None;
    }
    let requested: Vec<_> = docs
        .iter()
        .enumerate()
        .filter(|(_, d)| pair.contains(&d.name.as_str()))
        .take(CANDIDATE_FILES + 1)
        .collect();
    if requested.len() > CANDIDATE_FILES {
        return None;
    }
    let mut found = None;
    for &(i, d) in &requested {
        let target = if d.name == pair[0] { pair[1] } else { pair[0] };
        if !d.eligible
            || d.test
            || d.lexical_owner
            || d.owner.is_empty()
            || !d.linkable
            || !d.direct.iter().any(|&j| {
                let (name, member, _) = &d.calls[j];
                *member && name == target
            })
        {
            continue;
        }
        // A verified typing signature can precede the executable method.
        // Do not erase ambiguity or add any call edges to the graph.
        let mut signatures = false;
        for &(j, other) in &requested {
            if j != i && other.name == d.name {
                if other.path != d.path || other.runtime_row != Some(d.name_row) {
                    return None;
                }
                signatures = true;
            }
        }
        if d.ambiguous
            && !(signatures
                && d.with_body(|body, src| {
                    let scope = wrapper(body.parent()?).parent()?;
                    Some(!support::member_writes(scope, src).contains(d.name.as_str()))
                }) == Some(true))
        {
            return None;
        }
        if requested.iter().any(|(_, other)| {
            other.name == target
                && other.eligible
                && !other.test
                && !other.lexical_owner
                && d.can_call(other, true)
                && d.same_type(other)
        }) && found.replace(i).is_some()
        {
            return None;
        }
    }
    found
}

// Two ordinary words are usually a keyword query. Only change the result
// when both spellings identify executable declarations in the same scope.
// Co-location is evidence for showing both, not for claiming a call edge.
pub(in crate::search) fn co_declared(
    files: &[EarlyRankResult],
    options: &SearchOptions<'_>,
) -> Option<Selection> {
    let [q] = options.queries else { return None };
    if options.reranker != "bm25"
        || options.dry_run
        || options.no_merge
        || options.max_results.is_some_and(|n| n < 2)
    {
        return None;
    }
    let pair = identifiers(q)?;
    if pair.iter().any(|w| distinctive(w)) {
        return None;
    }
    let mut out = Vec::new();
    // The lexical pass drops common words. A file hit on the remaining
    // term can still contain both declarations. Keep all scan bounds.
    let common_name = pair
        .into_iter()
        .find(|w| crate::search::tokenization::is_stop_word(&w.to_lowercase()));
    let intent = Intent::classify_with_common(options, true, common_name)?;
    let required = if common_name.is_some() { 1 } else { 2 };
    let pool: Vec<_> = files
        .iter()
        .take(CANDIDATE_FILES)
        .filter(|f| f.match_info.content_matches.len() >= required && !is_test_file(&f.path))
        .collect();
    for (file, source) in retrieval::declaration_sources(&pool, pair) {
        let Some(lang) = file
            .path
            .extension()
            .and_then(|e| e.to_str())
            .and_then(get_language_impl)
        else {
            continue;
        };
        let mut docs = collect_definitions(
            &file.path,
            &source,
            &intent,
            false,
            Some(RankedFile {
                common_name,
                matches: &file.match_info,
                requested_names: &[],
            }),
        );
        docs.retain(|d| !d.test && pair.contains(&d.name.as_str()));
        if docs.len() < 2 || docs.len() > CANDIDATE_FILES {
            continue;
        }
        // A verified overload stub and its unmodified implementation
        // form one choice for execution queries. Leave other duplicates
        // visible to the ambiguity check below.
        if !overloads::asks_for_types(q) && docs.iter().any(|d| d.runtime_row.is_some()) {
            let implementations: HashSet<_> = docs
                .iter()
                .filter(|d| {
                    d.runtime_row.is_none()
                        && d.eligible
                        && !d.owner.is_empty()
                        && d.with_body(|body, src| {
                            let scope = wrapper(body.parent()?).parent()?;
                            Some(!support::member_writes(scope, src).contains(d.name.as_str()))
                        }) == Some(true)
                })
                .map(|d| (d.name_row, d.owner_range, d.name.clone()))
                .collect();
            docs.retain(|d| {
                !d.runtime_row.is_some_and(|row| {
                    implementations.contains(&(row, d.owner_range, d.name.clone()))
                })
            });
        }
        // Check uniqueness before looking for uses. A second declaration
        // can shadow a name even if only one definition has a matching call.
        let mentions = |a: &Candidate, b: &Candidate| {
            a.calls
                .iter()
                .any(|(id, member, _)| !member && id == &b.name)
        };
        let siblings = |a: &Candidate, b: &Candidate| {
            // Methods on unrelated anonymous objects can both lack owners.
            a.same_type(b)
                || a.owner.is_empty()
                    && b.owner.is_empty()
                    && !a.kind.contains("method")
                    && !b.kind.contains("method")
                    && a.same_scope(b)
        };
        for a in docs.iter().filter(|d| d.name == pair[0]) {
            let mut matches = docs.iter().filter(|b| b.name == pair[1] && siblings(a, b));
            let Some(b) = matches.next() else { continue };
            if matches.next().is_some()
                || a.owner.is_empty() && !mentions(a, b) && !mentions(b, a)
                || docs
                    .iter()
                    .any(|d| d.name == a.name && !std::ptr::eq(a, d) && siblings(d, b))
            {
                continue;
            }
            if ![a, b].iter().all(|d| {
                d.snapshot().is_some_and(|(src, tree)| {
                    navigation::test_free(tree, src, lang.as_ref(), d.lines)
                })
            }) {
                continue;
            }
            let mut hits: Vec<_> = [a, b]
                .iter()
                .map(|d| result(d, ContextRole::Support, &intent))
                .collect();
            if !hits.iter().all(graph::callable) {
                continue;
            }
            budget_context(&mut hits, options, &intent);
            if hits.len() < 2 {
                continue;
            }
            // Both are requested implementations. Prepared helper slices
            // are normally left uncached, which would repeat a compact pair.
            for (hit, doc) in hits.iter_mut().zip([a, b]) {
                hit.context_role = Some(if hit.code == doc.code {
                    ContextRole::Primary
                } else {
                    ContextRole::Focused
                });
            }
            let start = out.len();
            out.extend(hits);
            if options.max_results.is_some_and(|max| out.len() > max)
                || !fits_page(&out, None, "", options)
            {
                out.truncate(start);
                break;
            }
        }
    }
    (!out.is_empty()).then_some(Selection::Ranked(out))
}

struct Anchors {
    sites: Vec<(usize, HashSet<usize>)>,
    literal: Vec<(usize, u8)>,
    partial: Vec<usize>,
    hidden: HashSet<usize>,
    declared: HashSet<usize>,
}

// A line hit can come from a test, a comment, or a string in a different
// scope. Only real identifiers can anchor the supplemental outline.
fn code_anchors(
    file: &EarlyRankResult,
    source: &str,
    names: [&str; 2],
    stems: &[Vec<String>; 2],
    allow_tests: bool,
    selected: u8,
    outer: Option<&str>,
) -> Option<Anchors> {
    let mut sites = Vec::new();
    let ext = file.path.extension()?.to_str()?;
    let language = get_language_impl(ext)?;
    let tree = get_or_parse_tree_pooled(&file.path.to_string_lossy(), source, ext).ok()?;
    let mut pending = vec![(tree.root_node(), false)];
    let mut cursor = tree.walk();
    let mut declared = HashSet::new();
    let mut hidden = HashSet::new();
    let mut by_line = std::collections::BTreeMap::<usize, u8>::new();
    let mut exact = std::collections::BTreeMap::<usize, u8>::new();
    let mut owners = Vec::new();
    let mut tests = Vec::new();
    let test_file = is_test_file(&file.path);
    let mut visited = 0;
    while let Some((node, mut in_test)) = pending.pop() {
        visited += 1;
        if visited > 100000 {
            return None;
        }
        let kind = node.kind();
        if !in_test && (!allow_tests || selected != 0) {
            let marked = language.is_test_node(&node, source.as_bytes());
            if marked && !allow_tests {
                let (lo, hi) = support::range(node);
                hidden.extend(lo..=hi);
                continue;
            }
            if marked || test_file && crate::search::search_output::is_function(kind) {
                let unit = if selected == 3 { wrapper(node) } else { node };
                tests.push(support::range(unit));
                // A nested helper or assertion belongs to the same example.
                // Keep test suites open so sibling cases are checked separately.
                in_test = selected == 3
                    && (crate::search::search_output::is_function(kind)
                        && !node
                            .parent()
                            .and_then(|args| args.parent())
                            .and_then(|call| call.child_by_field_name("function"))
                            .is_some_and(|name| {
                                support::text(name, source).split(['.', '(']).next()
                                    == Some("describe")
                            })
                        || kind == "call_expression"
                            && node.child_by_field_name("function").is_some_and(|n| {
                                matches!(support::text(n, source), "it" | "test")
                            }));
            }
        }
        if kind.contains("comment") || kind.contains("string") && !in_test {
            continue;
        }
        if let Some(name) = outer.filter(|_| !test_file && !in_test) {
            site::collect(node, source, name, &mut sites);
        }
        if crate::search::search_output::is_function(kind)
            && node.child_by_field_name("name").is_some()
        {
            owners.push(support::range(node));
        }
        if kind.ends_with("identifier") || kind == "name" {
            let n = node.start_position().row + 1;
            if !file
                .match_info
                .content_matches
                .values()
                .any(|lines| lines.binary_search(&n).is_ok())
            {
                continue;
            }
            let text = support::text(node, source);
            if text.len() > 256 {
                continue;
            }
            for (i, parts) in stems.iter().enumerate() {
                let bits = if !parts.is_empty() && parts.len() <= 16 {
                    term_mask(text, parts).count_ones() as usize
                } else {
                    0
                };
                let literal = text.eq_ignore_ascii_case(names[i]);
                if !literal && bits == 0 {
                    continue;
                }
                let mask = by_line.entry(n).or_default();
                if selected == 3 && text == names[i] {
                    *exact.entry(n).or_default() |= 1 << i;
                }
                if literal || bits == parts.len() {
                    *mask |= 1 << i;
                }
                if literal
                    && node.parent().is_some_and(|outer| {
                        crate::search::search_output::is_function(outer.kind())
                            && outer.child_by_field_name("name") == Some(node)
                    })
                {
                    declared.insert(n);
                }
            }
        } else {
            pending.extend(
                node.named_children(&mut cursor)
                    .map(|child| (child, in_test)),
            );
        }
    }
    if let Some(name) = outer {
        sites.retain(|(n, _)| {
            file.match_info
                .content_matches
                .values()
                .any(|lines| lines.binary_search(n).is_ok())
        });
        for &(n, _) in &sites {
            *by_line.entry(n).or_default() |= if name == names[0] { 1 } else { 2 };
        }
    }
    for (lo, hi) in tests {
        // Once both declarations are visible, a test only adds evidence
        // about the pair when it actually names both. Stemming can make
        // a single call appear to match both singular and plural APIs.
        let mentions = if selected == 3 { &exact } else { &by_line };
        let mask = mentions.range(lo..=hi).fold(0, |acc, (_, m)| acc | m);
        if mask != 3 && mask & !selected == 0 {
            hidden.extend(lo..=hi);
        }
    }
    // A short outline may include the beginning and end of a neighboring
    // function. A match elsewhere in the file cannot justify that context.
    owners.sort_unstable();
    let mut end = 0;
    for (lo, hi) in owners {
        if lo <= hi && hi > end && by_line.range(lo..=hi).next().is_none() {
            hidden.extend(lo.max(end + 1)..=hi);
            end = hi;
        }
    }
    let mut literal = Vec::new();
    let mut partial = Vec::new();
    for (n, mask) in by_line {
        if !hidden.contains(&n) {
            if mask == 0 {
                partial.push(n);
            } else {
                literal.push((n, mask));
            }
        }
    }
    Some(Anchors {
        sites,
        literal,
        partial,
        hidden,
        declared,
    })
}

// Rank lexical evidence by proximity to an independent spelling. Maintain
// source coordinates so a second search can skip just the ranges shown.
pub(super) fn extend(
    out: &mut Vec<SearchResult>,
    pool: &[&EarlyRankResult],
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    names: [&str; 2],
    can_trim: bool,
) {
    let mut choices = Vec::new();
    let mut contexts = Vec::new();
    let outer = site::outer(names, docs);
    let initially = out.len();
    if can_trim && outer.is_some() && options.max_results.is_some_and(|n| n <= initially) {
        named_units::trim_pair(out, docs, options);
    }
    let reclaimed = out.len() < initially;
    if trace::enabled() {
        trace::emit("pair_direction", outer.map(|name| name == names[0]));
    }
    let stems = names.map(|name| {
        downstream::parts(name)
            .into_iter()
            .map(|w| term(&w))
            .collect::<Vec<_>>()
    });
    // Skip test examples that just repeat the selected operation. A
    // test mentioning the second name can itself explain the connection.
    let mut selected = 0u8;
    if options.allow_tests || outer.is_some() {
        for d in docs.iter().filter(|d| !d.test) {
            if let Some(i) = names.iter().position(|&name| name == d.name) {
                if out.iter().any(|r| {
                    Path::new(&r.file) == d.path.as_path()
                        && r.lines.0 == d.lines.0
                        && r.lines.1 >= d.name_row + 1
                }) {
                    selected |= 1 << i;
                }
            }
        }
    }
    let complete = selected == 3;
    if !options.allow_tests {
        selected = 0;
    }
    // An explicit test keyword still requests examples. A component of
    // an already selected API name (e.g. a type ending in Spec) does not.
    if stems.iter().any(|parts| {
        (selected != 3 || parts.len() == 1)
            && parts.iter().any(|s| {
                matches!(
                    s.as_str(),
                    "test" | "spec" | "exampl" | "bench" | "mock" | "fixtur"
                )
            })
    }) {
        selected = 0;
    }
    let priority: HashSet<_> = docs
        .iter()
        .take(CANDIDATE_FILES)
        .map(|d| d.path.as_path())
        .collect();
    let files = pool
        .iter()
        .filter(|f| priority.contains(f.path.as_path()))
        .chain(pool.iter().filter(|f| !priority.contains(f.path.as_path())));
    for file in files.take(CANDIDATE_FILES) {
        let path = &file.path;
        if !options.allow_tests && is_test_file(path)
            || std::fs::symlink_metadata(path)
                .ok()
                .is_none_or(|m| !m.is_file() || m.len() > SOURCE_LIMIT)
        {
            continue;
        }
        let Ok(input) = std::fs::File::open(path) else {
            continue;
        };
        let mut source = String::new();
        if input
            .take(SOURCE_LIMIT + 1)
            .read_to_string(&mut source)
            .is_err()
            || source.len() as u64 > SOURCE_LIMIT
        {
            continue;
        }
        let rows = source.lines().collect::<Vec<_>>();
        let Some(Anchors {
            sites,
            mut literal,
            partial,
            hidden,
            declared,
        }) = code_anchors(
            file,
            &source,
            names,
            &stems,
            options.allow_tests,
            selected,
            outer,
        )
        else {
            continue;
        };
        if literal.is_empty() {
            continue;
        }
        let paths = path.to_string_lossy();
        // Once both definitions are on the page, references to just the
        // inner operation in a third file rarely clarify this pair.
        if complete
            && declared.is_empty()
            && !out.iter().any(|h| h.file == paths)
            && outer.is_some_and(|op| {
                let mask = if op == names[0] { 1 } else { 2 };
                literal.iter().all(|(_, m)| m & mask == 0)
            })
        {
            continue;
        }
        let mut seen = HashSet::new();
        for h in out.iter().filter(|r| r.file == paths) {
            if prepared(h) {
                seen.extend(prepared_lines(h).filter_map(|(n, _)| n));
            } else {
                seen.extend(focused_rows(h, &source));
            }
        }
        if literal.len() > 64 {
            // Keep both names represented even when one spelling dominates the file.
            let mask = literal.iter().fold(0, |a, (_, m)| a | m);
            let first = literal.iter().take(63).fold(0, |a, (_, m)| a | m);
            if let Some(entry) = literal
                .iter()
                .copied()
                .find(|(_, m)| m & (mask & !first) != 0)
            {
                literal[63] = entry;
            }
            literal.truncate(64);
        }
        let mut marks = literal.iter().map(|(n, _)| n - 1).collect::<Vec<_>>();
        let best = docs
            .iter()
            .take(8)
            .filter(|d| d.path.as_path() == path)
            .map(|d| d.lines)
            .collect::<Vec<_>>();
        if !seen.is_empty() {
            marks.extend(
                partial
                    .iter()
                    .filter(|&&n| literal.iter().any(|&(m, _)| m.abs_diff(n) <= 20))
                    .take(48)
                    .map(|n| n - 1),
            );
        }
        // A ranked definition can be in the secondary shortlist, beyond
        // the lexical prefix. Restore its header with a matching body hit.
        for &(lo, hi) in &best {
            if literal.iter().any(|(n, _)| (lo..=hi).contains(n)) {
                marks.push(lo - 1);
            }
        }
        marks.sort_unstable();
        marks.dedup();
        let lexical = SearchResult {
            file: paths.into_owned(),
            lines: (1, rows.len()),
            matched_lines: Some(marks),
            matched_keywords: Some(names.iter().map(|w| w.to_string()).collect()),
            rank: Some(1),
            ..Default::default()
        };
        let mut evidence = HashSet::new();
        for (line, context) in sites
            .iter()
            .rev()
            .filter(|(n, _)| !hidden.contains(n))
            .take(3)
        {
            evidence.extend(context);
            evidence.insert(*line);
            if options.max_results.is_none()
                || context
                    .iter()
                    .any(|&n| rows.get(n - 1).is_none_or(|s| s.len() > 800))
            {
                continue;
            }
            // Retain the originating call until the page is packed. The
            // first pass still ranks continuous runs by their own merits.
            let slice: std::collections::BTreeMap<_, _> = context
                .iter()
                .copied()
                .filter(|n| {
                    !seen.contains(n) && !hidden.contains(n) && (1..=rows.len()).contains(n)
                })
                .map(|n| (n, rows[n - 1].to_owned()))
                .collect();
            if slice.contains_key(line) && slice.len() > 1 {
                contexts.push((path, *line, slice));
            }
        }
        if trace::enabled() && !evidence.is_empty() {
            trace::emit("pair_context", (path, &evidence));
        }
        let mut selected = focused_rows(&lexical, &source)
            .into_iter()
            .chain(evidence.iter().copied())
            .filter(|&n| n > 0 && n <= rows.len() && !seen.contains(&n) && !hidden.contains(&n))
            .collect::<Vec<_>>();
        selected.sort_unstable();
        selected.dedup();
        let has_both = literal.iter().fold(0, |acc, (_, mask)| acc | mask) == 3;
        for run in selected.chunk_by(|a, b| a + 1 == *b) {
            // Released slots are for uses of the selected operation. Avoid
            // refilling them with unrelated declarations or a whole body.
            let run = if reclaimed {
                let Some(slice) = around_call(run, &rows, &evidence) else {
                    continue;
                };
                slice
            } else {
                run
            };
            let start = run[0];
            let last = run[run.len() - 1];
            let distance = |n: usize| n.abs_diff(n.clamp(start, last));
            let nearest = literal.iter().map(|&(n, _)| distance(n)).min().unwrap();
            let mask = literal
                .iter()
                .filter(|&&(n, _)| distance(n) <= 3)
                .fold(0, |a, (_, m)| a | m);
            let specific = names
                .iter()
                .enumerate()
                .any(|(i, w)| mask & (1 << i) != 0 && distinctive(w));
            let named = run.iter().any(|n| declared.contains(n));
            let use_site = run.iter().any(|n| evidence.contains(n));
            if !use_site && !has_both && !specific && !named && (seen.is_empty() || nearest > 4) {
                continue;
            }
            if (!use_site && nearest > 20)
                || run.len() > 64
                || run
                    .iter()
                    .all(|&n| !rows[n - 1].chars().any(char::is_alphanumeric))
            {
                continue;
            }
            let priority = std::cmp::Reverse((
                !is_test_file(path),
                outer.is_some()
                    && nearest == 0
                    && docs.iter().any(|d| {
                        names.contains(&d.name.as_str())
                            && d.path.as_path() == path
                            && d.lines.0 <= last
                            && d.lines.1 >= start
                    }),
                use_site && nearest == 0,
                nearest == 0,
                use_site,
                mask == 3,
                best.iter().any(|&(lo, hi)| lo <= last && hi >= start),
                named,
                specific,
                has_both,
                std::cmp::Reverse(nearest),
            ));
            let code = rows[start - 1..last].join("\n");
            if !code.trim().is_empty() && code.len() <= 8192 {
                choices.push((priority, path, (start, last), code, !has_both && !named));
            }
        }
    }
    choices.sort_by_key(|x| x.0);
    let mut remaining = MAX_SUPPLEMENT_ROWS;
    let mut tokens = MAX_SUPPLEMENT_TOKENS;
    let mut used = HashMap::<&PathBuf, usize>::new();
    let mut secondary = HashSet::new();
    let first = out.len();
    for (_, path, (start, last), code, weak) in choices {
        if out.len() >= options.max_results.unwrap_or(usize::MAX) || remaining == 0 {
            break;
        }
        let count = last - start + 1;
        let file_rows = used.entry(path).or_default();
        if count > remaining || *file_rows + count > 80 {
            continue;
        }
        let hit = SearchResult {
            file: path.to_string_lossy().into_owned(),
            lines: (start, last),
            code,
            context_role: Some(ContextRole::Support),
            ..Default::default()
        };
        if prepared_lines(&hit).any(|(row, _)| row.is_none()) {
            continue;
        }
        let cost = count_block_tokens(&hit.code);
        if cost > tokens || !fits_page(out, None, &hit.code, options) {
            continue;
        }
        if weak && !secondary.insert(hit.code.clone()) {
            continue;
        }
        tokens -= cost;
        remaining -= count;
        *file_rows += count;
        out.push(hit);
    }

    // Do not let a result-count boundary strand a call without its input
    // or consumer. Use only residual source budget and no additional slot.
    if options.max_results.is_none_or(|cap| out.len() < cap) {
        return;
    }
    for (path, line, mut slice) in contexts {
        let Some(i) = (first..out.len()).find(|&i| {
            Path::new(&out[i].file) == path && (out[i].lines.0..=out[i].lines.1).contains(&line)
        }) else {
            continue;
        };
        let hit = &out[i];
        if hit.matched_lines.is_some() {
            continue;
        }
        let (lo, hi) = hit.lines;
        // A sparse excerpt must not interleave with a separate result.
        for (j, other) in out.iter().enumerate() {
            if j == i || other.file != hit.file {
                continue;
            }
            let (a, b) = other.lines;
            if b < lo {
                slice.retain(|&n, _| n > b);
            } else if a > hi {
                slice.retain(|&n, _| n < a);
            } else {
                slice.clear();
                break;
            }
        }
        slice.retain(|&n, _| n < lo || n > hi);
        let extra = slice.len();
        let file_rows = used.entry(path).or_default();
        if extra == 0 || extra > remaining || *file_rows + extra > 80 {
            continue;
        }
        for (offset, row) in hit.code.lines().enumerate() {
            slice.insert(lo + offset, row.to_owned());
        }
        let Some(excerpt) = call_excerpt(&slice, line, &hit.file) else {
            continue;
        };
        let cost = count_block_tokens(&excerpt.code).saturating_sub(count_block_tokens(&hit.code));
        if cost > tokens || !fits_page(out, Some(i), &excerpt.code, options) {
            continue;
        }
        tokens -= cost;
        remaining -= extra;
        *file_rows += extra;
        out[i] = excerpt;
    }
}

// Keep a short block intact. In a longer block, retain the preceding
// paragraph (often validation or input setup) if it fits the same bound.
fn around_call<'a>(
    run: &'a [usize],
    rows: &[&str],
    evidence: &HashSet<usize>,
) -> Option<&'a [usize]> {
    let lo = run.iter().position(|n| evidence.contains(n))?;
    if run.len() <= 16 {
        return Some(run);
    }
    let hi = run.iter().rposition(|n| evidence.contains(n))?;
    let to = run[hi + 1..]
        .iter()
        .position(|&n| rows[n - 1].trim().is_empty())
        .map_or(run.len(), |i| hi + 1 + i);
    let mut breaks = run[..lo]
        .iter()
        .enumerate()
        .rev()
        .filter_map(|(i, &n)| rows[n - 1].trim().is_empty().then_some(i + 1));
    let from = breaks.next().unwrap_or(0);
    let previous = breaks.next().unwrap_or(0);
    let start = if to - previous <= 16 { previous } else { from };
    Some(&run[start..to])
}

pub(super) fn call_excerpt(
    slice: &std::collections::BTreeMap<usize, String>,
    line: usize,
    file: &str,
) -> Option<SearchResult> {
    let span = (*slice.first_key_value()?.0, *slice.last_key_value()?.0);
    let source = || slice.iter().map(|(&n, s)| (n, s.as_str()));
    let code = crate::search::search_output::compact_rows(span, source());
    if code.len() > 8192 || !slice.contains_key(&line) {
        return None;
    }
    let excerpt = SearchResult {
        file: file.to_owned(),
        lines: span,
        code,
        node_type: crate::search::search_output::CALL_EXCERPT.into(),
        context_role: Some(ContextRole::Support),
        matched_lines: Some(vec![line - span.0]),
        ..Default::default()
    };
    // Real source in a string or comment can look like a synthetic gap.
    // Refuse to change coordinates, including in the pagination cache.
    let faithful = prepared_lines(&excerpt)
        .filter_map(|(n, text)| n.map(|row| (row, text)))
        .eq(source());
    faithful.then_some(excerpt)
}

#[cfg(test)]
mod tests {
    use super::{get_or_parse_tree_pooled, member_access, names};

    #[test]
    fn literal_gap_markers_never_shift_a_call() {
        for marker in [
            "... 5 lines omitted ...",
            "... 1 line omitted ...",
            "... 4 docstring lines folded ...",
        ] {
            let rows = [
                (2, marker.to_owned()),
                (8, "return fetchValue(data)".to_owned()),
            ]
            .into();
            assert!(super::call_excerpt(&rows, 8, "test.py").is_none());
        }
    }

    #[test]
    fn receiver_member_uses_require_executable_access() {
        for (lang, source, expected) in [
            (
                "go",
                "package p\nfunc (s *Store) capacity() int { return s.policy.BatchSize }",
                true,
            ),
            (
                "py",
                "class Store:\n    def capacity(self):\n        return self.policy.BatchSize",
                true,
            ),
            (
                "ts",
                "class Store { capacity() { return this.BatchSize; } }",
                true,
            ),
            (
                "go",
                "package p\nfunc (s *Store) capacity(xs []*Other) int { for _, s := range xs { return s.BatchSize }; return 0 }",
                false,
            ),
            (
                "go",
                "package p\nfunc (s *Store) capacity() int { if s := other(); s != nil { return s.BatchSize }; return 0 }",
                false,
            ),
            (
                "go",
                "package p\nfunc (s *Store) capacity() int { s = other(); return s.BatchSize }",
                false,
            ),
            (
                "go",
                "package p\nfunc (s *Store) capacity() int { s.ready = true; return s.BatchSize }",
                true,
            ),
            (
                "py",
                "class Store:\n    def capacity(self, xs):\n        return [self.BatchSize for self in xs]",
                false,
            ),
            (
                "py",
                "class Store:\n    def capacity(obj, xs):\n        x, obj = xs\n        return obj.BatchSize",
                false,
            ),
            (
                "py",
                "class Store:\n    def capacity(self):\n        with other() as self:\n            return self.BatchSize",
                false,
            ),
            (
                "py",
                "class Store:\n    def capacity(self):\n        self.ready = True\n        return self.BatchSize",
                true,
            ),
            (
                "ts",
                "class Store { capacity() { return class Inner { x = this.BatchSize; }; } }",
                false,
            ),
            (
                "ts",
                "class Store { capacity() { return other.BatchSize; } }",
                false,
            ),
            (
                "ts",
                "class Store { capacity() { return this.BatchSize(); } }",
                false,
            ),
            (
                "ts",
                "class Store { capacity(self: Store) { return self.BatchSize; } }",
                false,
            ),
            (
                "ts",
                "class Store { capacity() { return (this.BatchSize)(); } }",
                false,
            ),
            (
                "ts",
                "class Store { capacity() { return new this.BatchSize(); } }",
                false,
            ),
            (
                "ts",
                "class Store { capacity() { return valueOf(this.BatchSize); } }",
                true,
            ),
            (
                "py",
                "class Store:\n    def capacity(self):\n        return (self.BatchSize)()",
                false,
            ),
            (
                "ts",
                "class Store { capacity() { return () => this.BatchSize; } }",
                false,
            ),
            (
                "go",
                "package p\nfunc (s *Store) capacity() string { return \"s.BatchSize\" }",
                false,
            ),
        ] {
            let tree = get_or_parse_tree_pooled(&format!("case.{lang}"), source, lang).unwrap();
            let mut node = tree.root_node();
            assert!(!node.has_error(), "{source}");
            let line = source.find("capacity").unwrap();
            node = node
                .named_descendant_for_byte_range(line, line + 1)
                .unwrap();
            while !crate::search::search_output::is_function(node.kind()) {
                node = node.parent().unwrap();
            }
            let body = node.child_by_field_name("body").unwrap();
            assert_eq!(
                member_access(body, source, "BatchSize"),
                Some(expected),
                "{source}"
            );
        }
    }

    #[test]
    fn pairs_require_independent_names_and_implicit_intent() {
        for q in ["HTTPClient request", "request\tparse_请求", "parseItem ID"] {
            assert!(names(q).is_some(), "{q}");
        }
        for q in [
            "parseItem",
            "parse item",
            "parseItem ___",
            "parseItem parseitem",
            "parseItem callers",
            "who parseItem",
            "list parse_item",
            "parseItem OR",
            "file:util parseItem",
            "parseItem another?",
            "parseItem \"value\"",
            "parseItem -value",
            "parseItem 2",
            "parseItem a b",
        ] {
            assert!(names(q).is_none(), "{q}");
        }
    }
}
