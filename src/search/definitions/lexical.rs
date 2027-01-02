//! A lexical page can contain many uses of a requested name but miss
//! its definition in the very same file. Look for short definitions and
//! their immediate local calls, without changing how the query is matched.
use super::super::{
    search_output::{completion::isolated, is_function, secondary},
    tokenization,
};
use super::*;
use support::{range, text};

const MAX_SPANS: usize = 5;
const PREFIX: usize = 20;

fn question_syntax(q: &str) -> Option<()> {
    if q.len() > 2048 || !q.ends_with('?') || asks_for_usage(q, true) {
        return None;
    }
    // Evaluate query syntax outside balanced inline examples. The original
    // lexical plan and filters have already run on the unmodified text.
    let mut literal = false;
    for segment in q.split('`') {
        if literal {
            if segment.is_empty() || segment.len() > 128 || segment.contains(['\n', '\r']) {
                return None;
            }
        } else if segment.contains([
            '"', ':', '|', '*', '!', '/', '\\', '<', '>', '+', '~', '^', '&',
        ]) || segment.split_whitespace().any(|w| {
            w.starts_with('-')
                || !matches!(w, "or" | "and" | "not")
                    && matches!(w.to_ascii_uppercase().as_str(), "OR" | "AND" | "NOT")
        }) || segment.split('(').skip(1).any(|rest| {
            !rest.split_once(')').is_some_and(|(tuple, _)| {
                tuple
                    .split(',')
                    .all(|s| !s.trim().is_empty() && s.trim().bytes().all(|b| b.is_ascii_digit()))
            })
        }) {
            return None;
        }
        literal = !literal;
    }
    if !literal {
        return None;
    }
    Some(())
}

pub(in crate::search) fn plain_question(q: &str) -> bool {
    question_syntax(q).is_some() && subject(q).is_none()
}

fn subject(q: &str) -> Option<&str> {
    question_syntax(q)?;
    // Only use a leading identifier. For a plain word, require a
    // separate sentence start and a case-sensitive declaration match.
    let mut parts = q.split_whitespace();
    let name = parts.next()?;
    let second = parts.next()?;
    if name.len() < 3
        || name.len() > 100
        || !name.chars().any(char::is_alphabetic)
        || !name.chars().all(|c| c.is_alphanumeric() || c == '_')
        || tokenization::is_stop_word(&name.to_lowercase())
        || parts.count() < 6
        || !(compound(name) || second.starts_with(char::is_uppercase))
    {
        return None;
    }
    Some(name)
}

struct Span {
    affinity: usize,
    helper: bool,
    present: bool,
    alternate: bool,
    forwards: bool,
    hit: SearchResult,
}

fn collect(
    file: &str,
    relative: &Path,
    name: &str,
    query: &HashSet<String>,
    prefix: &[SearchResult],
) -> Option<Vec<Span>> {
    let path = Path::new(file);
    if !safe_target(path) || std::fs::metadata(path).ok()?.len() > 256 * 1024 {
        return None;
    }
    let ext = path.extension()?.to_str()?;
    let lang = get_language_impl(ext)?;
    let src = std::fs::read_to_string(path).ok()?;
    if !src.contains(name) {
        return None;
    }
    let tree = get_or_parse_tree_pooled(file, &src, ext).ok()?;
    let root = tree.root_node();
    if root.has_error() || root.descendant_count() > 32000 {
        return None;
    }
    let mut stack = vec![root];
    let mut cursor = root.walk();
    let mut funcs = HashMap::new();
    let mut anchors = Vec::new();
    while let Some(node) = stack.pop() {
        if !is_function(node.kind()) {
            stack.extend(node.named_children(&mut cursor));
            continue;
        }
        if let Some(id) = function_name(node) {
            if text(id, &src) == name {
                anchors.push(node);
            }
            // A homonym in another scope makes a name-only lookup ambiguous.
            funcs
                .entry(text(id, &src))
                .and_modify(|slot| *slot = None)
                .or_insert(Some(node));
        }
    }
    let anchor = *anchors.first()?;
    if anchors.len() > 1 {
        let mut owners = HashSet::new();
        for node in &anchors {
            if !owners.insert(lang.get_receiver_type(node, src.as_bytes())?) {
                return None;
            }
        }
    }
    let bindings = support::module_bindings(root, &src);
    let eligible = |node: Node| {
        let (a, b) = range(node);
        b - a < FULL_LINES
            && node.byte_range().len() <= FULL_BYTES
            && node.child_by_field_name("body").is_some()
            // A variable or class field can own the identifier outside
            // the function expression. Never strip its binding or a peer
            // statement from an existing lexical match.
            && isolated(node, &src)
            && function_name(node).is_some_and(|id| {
                let name = text(id, &src);
                node.byte_range().contains(&id.start_byte())
                    && (node.parent() != Some(root)
                        || !bindings.contains_key(name)
                            && !support::uncertain_callable(root, &src, name))
            })
            && test_free(&tree, &src, lang.as_ref(), (a, b))
    };
    if anchors.len() > MAX_SPANS || !anchors.iter().copied().all(eligible) {
        return None;
    }
    let mut affinity = HashSet::new();
    words(relative.to_str()?, |w| {
        if query.contains(&w.to_lowercase()) {
            affinity.insert(w.to_lowercase());
        }
    });
    let mut local = anchors.clone();
    if anchors.len() == 1 {
        let (_, calls) = support::references_with_sites(anchor, &src, None, |_, _| {});
        if calls.len() > 32 {
            return None;
        }

        for &(other, method) in calls.keys() {
            let Some(&Some(target)) = funcs.get(other) else {
                continue;
            };
            if target == anchor {
                continue;
            }
            if method {
                if anchor.parent() != target.parent()
                    || lang.get_receiver_type(&anchor, src.as_bytes())
                        != lang.get_receiver_type(&target, src.as_bytes())
                {
                    continue;
                }
            } else if target.parent() != Some(root)
                || target.child_by_field_name("receiver").is_some()
            {
                continue;
            }
            if eligible(target) {
                local.push(target);
            }
            if local.len() > MAX_SPANS {
                return None;
            }
        }
    }
    local.sort_by_key(|n| (!anchors.contains(n), n.start_byte()));
    local.dedup();
    let mut matches = Vec::new();
    for node in local {
        let lines = range(node);
        let mut present = false;
        let mut overlaps = false;
        for r in prefix
            .iter()
            .filter(|r| r.file == file && r.lines.0 <= lines.1 && r.lines.1 >= lines.0)
        {
            present |= r.lines == lines;
            overlaps |= r.lines != lines;
        }
        if overlaps {
            continue;
        }
        let returned = terminal::returned(node)
            .and_then(|call| call.child_by_field_name("function"))
            .and_then(|f| text(f, &src).rsplit_once('.'))
            .map(|(_, target)| target);
        let alternate = anchors.contains(&node)
            && returned.is_some_and(|target| target != name && target == name.to_ascii_lowercase());
        // Different owners with the same operation name are common.
        // Only admit an ambiguous method as a forwarding candidate.
        if anchors.len() > 1 && !alternate {
            continue;
        }
        matches.push(Span {
            affinity: affinity.len(),
            helper: !anchors.contains(&node),
            present,
            alternate,
            forwards: returned == Some(name),
            hit: SearchResult {
                file: file.to_owned(),
                code: text(node, &src).to_owned(),
                lines,
                node_type: node.kind().to_owned(),
                context_role: Some(ContextRole::Related),
                ..Default::default()
            },
        });
    }
    Some(matches)
}

mod calls;
pub(in crate::search) mod neighbors;
mod scope;

// Keep alternate cases and underscore spellings together. Treat sigils
// such as PHP's '$' as a boundary, as the bare identifier parser does.
pub(in crate::search) fn mentions(code: &str, name: &str) -> bool {
    fn folded(word: &str) -> impl Iterator<Item = u8> + '_ {
        word.bytes()
            .filter(|&b| b != b'_')
            .map(|b| b.to_ascii_lowercase())
    }
    code.split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|word| {
            word.eq_ignore_ascii_case(name)
                || (word.contains('_') || name.contains('_')) && folded(word).eq(folded(name))
        })
}

// A bare symbol may have no declaration at all, e.g. a key passed to
// library code. Keep whole references ahead of unrelated word hits.
pub(in crate::search) fn references(options: &SearchOptions<'_>, hits: &mut [SearchResult]) {
    let ([query], Some(tokens)) = (options.queries, options.max_tokens) else {
        return;
    };
    let name = query.trim();
    if options.exact
        || options.files_only
        || options.dry_run
        || options.no_merge
        || options.lsp
        || options.reranker != "bm25"
        || options.max_bytes.is_some()
        || !(bare_compound(name) || numbered_name(name))
        || hits.len() < 2
        || hits.iter().any(|r| r.context_role.is_some())
    {
        return;
    }
    // Keep the ranking within a file named for the query. Its methods
    // often never repeat their enclosing type's name.
    let owner = |r: &SearchResult| {
        !options.exclude_filenames
            && std::path::Path::new(&r.file)
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| mentions(s, name))
    };
    // A leading result can be rendered even when its raw block exceeds
    // the budget. Protect it under an explicit result count, and never
    // demote leading references on the basis of raw size.
    let n = hits.len().min(64);
    let first = usize::from(options.max_results.is_some());
    let Some(gap) = hits[first..n]
        .iter()
        .position(|r| !owner(r) && !mentions(&r.code, name))
    else {
        return;
    };
    let start = first + gap;
    // A field can be declared on a single line and used in a longer
    // block. Promote at most one of each per file so repeated references
    // in one module don't push out the rest of the implementation.
    let mut next = start;
    let mut last = start;
    for i in start + 1..n {
        let hit = &hits[i];
        let single = |r: &SearchResult| r.lines.0 == r.lines.1;
        if !owner(hit)
            && (hits[start..next]
                .iter()
                .any(|r| r.file == hit.file && single(r) == single(hit))
                || !mentions(&hit.code, name))
        {
            continue;
        }
        if hit.code.len() > tokens
            && crate::search::search_tokens::count_block_tokens(&hit.code) > tokens
        {
            continue;
        }
        hits[next..=i].rotate_right(1);
        next += 1;
        last = i + 1;
    }
    for (i, hit) in hits[start..last].iter_mut().enumerate() {
        hit.rank = Some(start + i + 1);
    }
}

pub(in crate::search) struct Page<'a> {
    root: PathBuf,
    name: &'a str,
    query: &'a str,
    cap: usize,
    tokens: usize,
}

impl<'a> Page<'a> {
    pub(in crate::search) fn new(
        o: &'a SearchOptions<'_>,
        session: Option<&str>,
        out: &[SearchResult],
    ) -> Option<Self> {
        if out.is_empty() {
            return None;
        }

        let [q] = o.queries else { return None };
        let cap = o.max_results?;
        let tokens = o.max_tokens?;
        if cap < 6
            || tokens < 2000
            || o.exact
            || o.files_only
            || o.dry_run
            || o.no_merge
            || o.lsp
            || o.reranker != "bm25"
            || o.max_bytes.is_some()
        {
            return None;
        }
        let name = subject(q)?;
        if cache::SessionCache::get_cache_path(session?, &cache::hash_query(q)).exists() {
            return None;
        }
        let root = o.path.canonicalize().ok()?;
        if !root.is_dir()
            || root.file_name().and_then(|v| v.to_str()).is_some_and(|s| {
                matches!(
                    s,
                    "tests" | "test" | "examples" | "fixtures" | "spec" | "benches"
                )
            })
        {
            return None;
        }
        Some(Self {
            root,
            name,
            query: q,
            cap,
            tokens,
        })
    }

    pub(in crate::search) fn prioritize(
        &self,
        out: &mut Vec<SearchResult>,
        ranked: &[EarlyRankResult],
    ) -> Option<usize> {
        promote(out, ranked, self)
    }
}

fn promote(
    out: &mut Vec<SearchResult>,
    ranked: &[EarlyRankResult],
    page: &Page<'_>,
) -> Option<usize> {
    let Page {
        ref root,
        name,
        query: q,
        cap,
        tokens,
    } = *page;
    let mut query = HashSet::new();
    words(q, |s| {
        if s.len() >= 2 {
            query.insert(s.to_lowercase());
        }
    });
    let n = out.len().min(cap).min(PREFIX);
    let prefix = &out[..n];
    let mut seen = HashSet::new();
    let mut extra = Vec::new();
    for hit in prefix {
        if hit.matched_by_filename == Some(true)
            || !seen.insert(hit.file.as_str())
            || !secondary::source(root, &hit.file)
        {
            continue;
        }
        let Ok(relative) = Path::new(&hit.file).strip_prefix(root) else {
            continue;
        };
        if let Some(found) = collect(&hit.file, relative, name, &query, prefix) {
            extra.extend(found);
        }
    }
    // For distinctive names, a sibling in an already matched file can
    // disappear during block ranking. Bound the look-up to the directories
    // of confirmed definitions and files with actual content matches.
    if compound(name) && !extra.is_empty() {
        let dirs: HashSet<_> = extra
            .iter()
            .filter_map(|s| Path::new(&s.hit.file).parent().map(Path::to_owned))
            .collect();
        for entry in ranked.iter().take(128) {
            if seen.len() >= 2 * PREFIX {
                break;
            }
            let path = &entry.path;
            if entry.match_info.content_matches.is_empty()
                || !path.parent().is_some_and(|p| dirs.contains(p))
            {
                continue;
            }
            let Some(file) = path.to_str() else { continue };
            if seen.insert(file) && secondary::source(root, file) {
                extra.extend(
                    collect(file, path.strip_prefix(root).ok()?, name, &query, prefix)
                        .into_iter()
                        .flatten(),
                );
            }
        }
    }
    // Returning obj.operation(...) from Operation is evidence for an
    // alternate spelling. Require one local declaration in the candidate
    // set. This is not proof of dispatch through obj.
    if extra.iter().any(|s| s.alternate) {
        let lower = name.to_ascii_lowercase();
        let mut related = Vec::new();
        for file in seen {
            let path = Path::new(file);
            if secondary::source(root, file)
                && extra
                    .iter()
                    .any(|s| s.alternate && Path::new(&s.hit.file).parent() == path.parent())
            {
                if let Some(found) =
                    collect(file, path.strip_prefix(root).ok()?, &lower, &query, prefix)
                {
                    if found.iter().any(|s| !s.helper) {
                        related.extend(found);
                    }
                }
            }
        }
        if related.iter().filter(|s| !s.helper).count() == 1 {
            extra.extend(related);
        }
    }
    // When many implementations match, require path corroboration.
    extra.sort_by_key(|s| (std::cmp::Reverse(s.affinity), s.helper));
    // A local helper can also be the alternate spelling of the requested
    // operation. Charge and render its source coordinates only once.
    let mut unique = HashSet::new();
    extra.retain(|s| unique.insert((s.hit.file.clone(), s.hit.lines)));
    if extra.len() > MAX_SPANS {
        let best = extra[0].affinity;
        extra.retain(|s| s.affinity == best);
    }
    // A forwarding wrapper alone cannot explain the operation. Keep the
    // original lexical page if the implementation was too large or missing.
    if extra.len() > MAX_SPANS
        || extra.iter().all(|s| s.present)
        || extra.iter().all(|s| s.forwards || s.alternate)
    {
        return None;
    }
    let cost: usize = extra.iter().map(|s| count_block_tokens(&s.hit.code)).sum();
    if cost > tokens.min(6000) / 3 {
        return None;
    }
    // A confirmed declaration can outrank a large incidental hit. Helpers
    // on their own may never price the first lexical hit out of the page.
    if extra.iter().all(|s| s.helper) && count_block_tokens(&out[0].code) + cost > tokens {
        return None;
    }
    let mut new = extra.into_iter().map(|s| s.hit).collect::<Vec<_>>();
    let same = |r: &SearchResult| new.iter().any(|s| s.file == r.file && s.lines == r.lines);
    out.retain(|r| !same(r));
    // Keep the original lexical leaders. On a crowded first page, prefer
    // files sharing a compound identifier with a selected declaration.
    // A shared spelling is a ranking feature, never a call edge. Preserve
    // the entire tail for normal paging and skipped-file hints.
    let mut links = HashSet::new();
    for hit in &new {
        links.extend(
            hit.code
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .filter(|w| compound(w)),
        );
    }
    let n = n.min(out.len());
    let mut linked = HashSet::new();
    for hit in &out[..n] {
        if new.iter().any(|s| s.file == hit.file)
            || hit
                .code
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|s| links.contains(s))
        {
            linked.insert(hit.file.clone());
        }
    }
    let first = n.min(2);
    out[first..n].sort_by_key(|r| !linked.contains(&r.file));
    let keep = first
        + out[first..n]
            .iter()
            .take_while(|r| linked.contains(&r.file))
            .count();
    let page = if cap <= PREFIX && out.len() + new.len() > cap {
        cap.min((keep + new.len()).max(6))
    } else {
        cap
    };
    new.append(out);
    *out = new;
    for (i, r) in out.iter_mut().enumerate() {
        r.rank = Some(i + 1);
    }
    Some(page)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_punctuation_never_rewrites_or_masks_operators_outside_it() {
        let q =
            "renderRow How does the worker handle `name: \"pending\"` before committing the row?";
        assert_eq!(subject(q), Some("renderRow"));
        for operand in ["AND", "Or", "-state", "(open closed)", "lang:go", "`broken"] {
            assert_eq!(subject(&q.replace("worker", operand)), None, "{operand}");
        }
    }

    #[test]
    fn ambiguous_receivers_need_a_returned_call_not_a_string() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("worker.go");
        std::fs::write(
            &path,
            r#"package work
func (p *Plan) Cost() string { return p.tier.cost() }
func (r *Receipt) Cost() string { return ".cost()" }
"#,
        )
        .unwrap();
        let spans = collect(
            path.to_str().unwrap(),
            Path::new("worker.go"),
            "Cost",
            &HashSet::new(),
            &[],
        )
        .unwrap();
        assert_eq!(spans.len(), 1);
        assert!(spans[0].alternate);
        assert_eq!(spans[0].hit.lines, (2, 2));
    }
}

// Even when a declaration cannot be safely rendered as a prepared
// body, its matched signature is useful for a follow-up extraction.
// Keep these lexical hits unverified and preserve their original spans.
#[derive(Default)]
pub(in crate::search) struct Alternatives(HashMap<PathBuf, Vec<usize>>);

impl Alternatives {
    pub(in crate::search) fn promote(&self, hits: &mut [SearchResult]) -> usize {
        let mut next = 0;
        for i in 0..hits.len() {
            let hit = &hits[i];
            if self.0.get(Path::new(&hit.file)).is_some_and(|lines| {
                lines
                    .iter()
                    .any(|line| (hit.lines.0..=hit.lines.1).contains(line))
            }) {
                hits[next..=i].rotate_right(1);
                next += 1;
                if next == PREFIX {
                    break;
                }
            }
        }
        next
    }
}

// A common word may have multiple owners even when it is long enough
// to qualify for definition ranking. Keep the lexical pass and reserve
// part of a fresh outline for verified callable declarations.
pub(in crate::search) fn declarations(
    o: &SearchOptions<'_>,
    session: Option<&str>,
    files: &[EarlyRankResult],
    ranked: &[SearchResult],
    alternatives: &mut Alternatives,
) -> Option<Vec<SearchResult>> {
    let [q] = o.queries else { return None };
    let name = q.trim();
    if name.len() < 3
        || !name.bytes().all(|c| c.is_ascii_lowercase())
        || o.reranker != "bm25"
        || o.exact
        || o.lsp
        || o.dry_run
        || o.no_merge
        || o.files_only
        || o.max_results.is_some()
        || o.max_bytes.is_some()
        || session.is_some_and(|id| {
            cache::SessionCache::get_cache_path(id, &cache::hash_query(q)).exists()
        })
    {
        return None;
    }
    let limit = o.max_tokens.unwrap_or(usize::MAX);
    let allowance = limit / 3;
    let mut remaining = allowance;
    let intent = Intent::classify(
        &SearchOptions {
            reranker: "definitions",
            ..*o
        },
        false,
    )?;
    let pool: Vec<_> = files
        .iter()
        .take(retrieval::SCAN_FILES)
        .filter(|f| {
            !f.match_info.content_matches.is_empty()
                && !is_test_file(&f.path)
                && f.path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .filter(|ext| {
                        !matches!(*ext, "md" | "markdown" | "yml" | "yaml" | "html" | "htm")
                    })
                    .and_then(get_language_impl)
                    .is_some()
        })
        .collect();
    // Keep the file order from the lexical pass. A header is only a
    // shortlist hint. The AST, spelling and original source must agree.
    let sources: Vec<_> = retrieval::declaration_sources(&pool, [name])
        .take(CANDIDATE_FILES)
        .collect();
    let docs: Vec<_> = sources
        .par_iter()
        .flat_map_iter(|(file, src)| {
            candidates_in_source(file, src, &intent, false)
                .into_iter()
                .filter(|d| {
                    d.eligible
                        && !d.test
                        && d.runtime_row.is_none()
                        && (d.name == name || qualified::named_leaf(d, name))
                })
                .map(move |doc| (*file, doc))
        })
        .collect();
    // A generic spelling can belong to many receivers. Rank the bounded
    // declaration pool before spending the preview budget. Prefer bodies
    // with several operations over single-statement accessors.
    let mut choices: Vec<_> = docs.iter().take(retrieval::SCAN_FILES).collect();
    choices.sort_by_cached_key(|(_, doc)| {
        let node = owner_context::declaration_node(doc);
        let operations = node
            .and_then(|(n, _)| n.child_by_field_name("body"))
            .map_or(0, |b| b.named_child_count().min(4));
        let owner = doc
            .name
            .rsplit_once("::")
            .map_or(doc.owner.as_str(), |(s, _)| {
                s.rsplit("::").next().unwrap_or(s)
            });
        let local = !owner.is_empty()
            && doc
                .path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|stem| {
                    stem.split(['-', '.'])
                        .any(|part| part.eq_ignore_ascii_case(owner))
                });
        std::cmp::Reverse((operations, local))
    });
    // Do not let a single class consume all preview slots with its overloads.
    // Rank siblings by body size after choosing one method per owner.
    // A C++ definition outside its class has an explicit declarator scope.
    let mut seen = HashSet::new();
    let (first, mut siblings): (Vec<_>, Vec<_>) = choices.into_iter().partition(|(_, d)| {
        let scope = d
            .name
            .rsplit_once("::")
            .map_or(d.owner.as_str(), |(s, _)| s);
        seen.insert((d.path.as_path(), scope))
    });
    siblings.sort_by_cached_key(|(_, d)| {
        std::cmp::Reverse(
            owner_context::method(d)
                .and_then(|(n, _)| n.child_by_field_name("body"))
                .map_or(0, |b| b.named_child_count().min(6)),
        )
    });
    let choices = first.into_iter().chain(siblings);
    let mut hits: Vec<SearchResult> = Vec::new();
    for (file, doc) in choices.take(16) {
        // An exact declaration can rank many pages below its callers.
        // Enclosed lexical blocks are removed when the prefix is merged.
        if hits.iter().any(|r| {
            Path::new(&r.file) == doc.path.as_path()
                && r.lines.0 <= doc.lines.1
                && doc.lines.0 <= r.lines.1
        }) {
            continue;
        }
        let Some(hit) =
            declaration(file, doc, &intent).or_else(|| qualified::preview(doc, name, &intent))
        else {
            continue;
        };
        let cost = count_block_tokens(&hit.code);
        if cost > remaining {
            continue;
        }
        remaining -= cost;
        hits.push(hit);
        if hits.len() == 3 {
            break;
        }
    }
    if hits.is_empty() {
        return None;
    }
    for (_, d) in docs.iter().take(retrieval::SCAN_FILES) {
        let line = d.name_row + 1;
        if !hits.iter().any(|h| {
            Path::new(&h.file) == d.path.as_path() && (h.lines.0..=h.lines.1).contains(&line)
        }) {
            alternatives
                .0
                .entry((*d.path).clone())
                .or_default()
                .push(line);
        }
    }
    preserves_lead(&hits, ranked, limit - (allowance - remaining)).then_some(hits)
}

pub(in crate::search) fn preserves_lead(
    hits: &[SearchResult],
    ranked: &[SearchResult],
    spare: usize,
) -> bool {
    ranked
        .iter()
        .find(|r| {
            !hits
                .iter()
                .any(|p| p.file == r.file && p.lines.0 <= r.lines.0 && r.lines.1 <= p.lines.1)
        })
        .is_none_or(|first| count_block_tokens(&first.code) <= spare)
}

// A prepared outline consumes its span in the session. Preserve every
// lexical match in that span or leave the original lexical blocks alone.
pub(super) fn matching_rows(file: &EarlyRankResult, doc: &Candidate) -> Vec<usize> {
    file.match_info
        .content_matches
        .values()
        .flatten()
        .copied()
        .filter(|n| (doc.lines.0..=doc.lines.1).contains(n))
        .collect()
}

pub(super) fn keeps_rows(hit: &SearchResult, required: &[usize]) -> bool {
    let shown: HashSet<_> = super::super::search_output::prepared_lines(hit)
        .filter_map(|(n, _)| n)
        .collect();
    required.iter().all(|n| shown.contains(n))
}

fn declaration(file: &EarlyRankResult, doc: &Candidate, intent: &Intent) -> Option<SearchResult> {
    let required = matching_rows(file, doc);
    if !required.contains(&(doc.name_row + 1)) {
        return None;
    }
    let mut hit = owner_context::member_preserving(doc, intent, &required)?;
    hit.context_role = Some(if hit.code == doc.code {
        ContextRole::Candidate
    } else {
        if !keeps_rows(&hit, &required) {
            return None;
        }
        ContextRole::CandidateOutline
    });
    Some(hit)
}

// Split terms can crowd an outline when a field has many weak matches.
// Preserve each tier's order and keep the first two lexical neighbours
// for related callers. Only defer hits on a page already over budget.
pub(in crate::search) fn scoped_page(
    options: &SearchOptions<'_>,
    hits: &mut [SearchResult],
    name: &str,
) -> Option<usize> {
    let cap = options
        .max_tokens
        .unwrap_or(crate::search::search_output::DEFAULT_OUTLINE_TOKENS);
    if cap < 2000 || hits.len() < 2 {
        return None;
    }
    if hits.len() > 64 {
        references(options, hits);
        return None;
    }
    let mut bytes = 0usize;
    let mut intact = 0;
    let mut evidence = 0;
    for hit in hits.iter().take(64) {
        bytes = bytes.checked_add(hit.code.len())?;
        if bytes > 512 * 1024 {
            return None;
        }
        if super::types::mentions(&hit.code, name) {
            intact += 1;
            if hit.matched_by_filename != Some(true)
                && hit.code.lines().any(|line| {
                    // Filename, obvious comment and quoted matches alone
                    // should not trigger a shorter page.
                    let code = line.trim_start();
                    !code.starts_with(['/', '#', '*'])
                        && super::types::mentions(
                            code.split(['"', '\'']).next().unwrap_or_default(),
                            name,
                        )
                })
            {
                evidence += 1;
            }
        }
    }
    if evidence < 2 {
        references(options, hits);
        return None;
    }
    if intact == hits.len() {
        return None;
    }
    hits.sort_by_cached_key(|h| !super::types::mentions(&h.code, name));
    for (i, h) in hits.iter_mut().enumerate() {
        h.rank = Some(i + 1);
    }
    if hits.len() - intact < 4 || bytes <= cap {
        return None;
    }
    // A large *direct* block may cost very little once compacted. Do
    // not cap its follow-ups on the strength of that raw size alone.
    let mut left = cap;
    for hit in &hits[intact..] {
        let raw = crate::search::search_tokens::count_block_tokens(&hit.code);
        if raw > left {
            return Some(intact + 2);
        }
        left -= raw;
    }
    None
}

// A line-based deduplication key cannot distinguish a declaration ending
// mid-line from the invocation immediately following it. Keep the fuller
// lexical span once, provided the leading declarations still fit.
pub(in crate::search) fn preserve_shared_lines(
    page: &mut [SearchResult],
    lexical: &mut [SearchResult],
    spelling: &str,
    options: &SearchOptions<'_>,
) {
    let mut bytes = options.max_bytes.unwrap_or(usize::MAX);
    let mut tokens = options.max_tokens.unwrap_or(usize::MAX);
    for item in page.iter() {
        bytes = bytes.saturating_sub(item.code.len());
        if options.max_tokens.is_some() {
            tokens = tokens.saturating_sub(count_block_tokens(&item.code));
        }
    }
    for item in page {
        let Some(index) = lexical.iter().position(|hit| {
            if hit.file != item.file
                || hit.lines != item.lines
                || hit.code.len() <= item.code.len()
                || hit.code.len() - item.code.len() > bytes
            {
                return false;
            }
            let Some((before, after)) = hit.code.split_once(item.code.trim()) else {
                return false;
            };
            // A following definition can begin on the closing line.
            // Keeping that physical line verbatim lets the outline skip
            // its duplicate when showing context for a later use.
            types::mentions(before, spelling)
                || types::mentions(after, spelling)
                || (!after.trim().is_empty()
                    && after.len() <= 256
                    && lexical
                        .iter()
                        .any(|next| next.file == hit.file && next.lines.0 > hit.lines.1))
        }) else {
            continue;
        };
        let full = &mut lexical[index];
        if options.max_tokens.is_some() {
            let extra =
                count_block_tokens(&full.code).saturating_sub(count_block_tokens(&item.code));
            if extra > tokens {
                continue;
            }
            tokens -= extra;
        }
        bytes -= full.code.len() - item.code.len();
        std::mem::swap(&mut item.code, &mut full.code);
    }
}
