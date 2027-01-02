//! A prose question can leave a decision out of the selected outline.
//! Use spare space for small gaps or short related declarations, only
//! when a missing code identifier occurs literally in the question.
use super::super::search_output::{compact_rows, is_guard};
use super::*;

const ROWS: usize = 20;

// Fill small gaps only. The AST renderer keeps control of large bodies.
fn supplement(
    d: &Candidate,
    shown: &HashSet<usize>,
    names: &HashSet<&str>,
    peer_only: bool,
) -> Option<String> {
    let source: Vec<_> = d.code.lines().collect();
    let mut missing = Vec::new();
    for (i, line) in source.iter().enumerate() {
        let s = line.trim();
        let line = d.lines.0 + i;
        if s.is_empty()
            || shown.contains(&line)
            || d.docstring.is_some_and(|(a, b)| (a..=b).contains(&line))
            || s.starts_with("//")
            || s.starts_with('#')
                && d.path
                    .extension()
                    .is_some_and(|ext| ext == "py" || ext == "rb")
        {
            continue;
        }
        missing.push(i);
    }
    if !(2..=ROWS).contains(&missing.len())
        || !shown.is_empty() && missing.len() > (shown.len() * 2).max(8)
    {
        return None;
    }
    let mut literal = false;
    let mut guard = false;
    d.with_body(|body, src| {
        let declaration = body.parent()?;
        let mut pending = vec![declaration];
        let mut cursor = body.walk();
        while let Some(node) = pending.pop() {
            let kind = node.kind();
            if kind.contains("comment")
                || kind.contains("string")
                || node != declaration && within::nested_function(node)
            {
                continue;
            }
            let row = node.start_position().row + 1;
            if row >= d.lines.0 && missing.binary_search(&(row - d.lines.0)).is_ok() {
                literal |= kind.ends_with("identifier") && names.contains(support::text(node, src));
                guard |= is_guard(kind);
                if literal && (!peer_only || guard) {
                    return Some(());
                }
            }
            pending.extend(node.named_children(&mut cursor));
        }
        None
    })?;
    let keep = |i: usize| shown.contains(&(d.lines.0 + i)) || missing.binary_search(&i).is_ok();
    Some(compact_rows(
        d.lines,
        source
            .iter()
            .enumerate()
            .filter(|(i, s)| {
                keep(*i) || s.trim().is_empty() && *i > 0 && keep(*i - 1) && keep(*i + 1)
            })
            .map(|(i, s)| (i + d.lines.0, *s)),
    ))
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
    allowed: &HashSet<PathBuf>,
) {
    let [query] = options.queries else { return };
    let limit = options.max_results.unwrap_or(usize::MAX);
    if !intent.question
        || intent.identifier.is_some()
        || intent.forced
        || options.exact
        || options.dry_run
        || out.is_empty()
        || out.len() > limit
        || options.reranker != "bm25"
        || !query
            .chars()
            .all(|c| c.is_alphanumeric() || c.is_whitespace() || "_?,.'’‐-".contains(c))
    {
        return;
    }
    let names: HashSet<_> = query
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        // A two-character identifier by itself is weak evidence for
        // reopening a compacted body (e.g. a common type abbreviation).
        .filter(|s| s.chars().count() >= 3 && intent.terms.contains(&term(s)))
        .collect();
    let mut anchors = Vec::new();
    for hit in out
        .iter()
        .filter(|h| h.context_role != Some(ContextRole::Alternative))
    {
        if let Some(d) = docs
            .iter()
            .find(|d| d.lines == hit.lines && d.path.as_path() == Path::new(&hit.file))
        {
            if let Some(shown) = within::visible(hit, d) {
                anchors.push((
                    d,
                    shown,
                    matches!(
                        hit.context_role,
                        Some(ContextRole::Primary | ContextRole::Focused)
                    ),
                ));
            }
        }
    }
    let mut used = HashSet::new();
    for d in docs.iter().take(6) {
        if !d.eligible
            || d.test
            || d.ambiguous
            || d.code.len() > 24000
            || d.lines.1 - d.lines.0 >= 300
            || !allowed.contains(&*d.path)
            || used.contains(&d.name)
        {
            continue;
        }
        let overlaps = |h: &SearchResult| {
            Path::new(&h.file) == d.path.as_path()
                && h.lines.0 <= d.lines.1
                && d.lines.0 <= h.lines.1
        };
        let existing = out.iter().position(overlaps);
        let (shown, peer_only) = if let Some(index) = existing {
            let hit = &out[index];
            if hit.context_role == Some(ContextRole::Alternative)
                || out[index + 1..].iter().any(overlaps)
            {
                continue;
            }
            let Some(shown) = within::visible(hit, d) else {
                continue;
            };
            if shown.iter().any(|n| *n < d.lines.0 || *n > d.lines.1) {
                continue;
            }
            (shown, false)
        } else {
            // Sharing a file or a method spelling cannot distinguish shadowed
            // receivers. Use a visible resolved invocation, or a small peer
            // in exactly the same owner and lexical scope.
            let linked = anchors.iter().any(|(caller, rows, primary)| {
                *primary
                    && caller.links.iter().any(|(file, start, offset)| {
                        file == &d.path
                            && *start == d.lines.0
                            && rows.contains(&(caller.lines.0 + offset))
                    })
            });
            let peer = !d.owner.is_empty()
                && d.lines.1 - d.lines.0 < ROWS
                && anchors
                    .iter()
                    .any(|(a, _, _)| a.owner == d.owner && a.same_scope(d));
            if out.len() >= limit || !(linked || peer) {
                continue;
            }
            (HashSet::new(), !linked)
        };
        let Some(code) = supplement(d, &shown, &names, peer_only) else {
            continue;
        };
        let prior = existing.map(|i| out[i].code.as_str()).unwrap_or_default();
        if code.len() > prior.len() + 3200
            || count_block_tokens(&code) > count_block_tokens(prior) + 520
            || !fits_page(out, existing, &code, options)
        {
            continue;
        }
        if let Some(i) = existing {
            out[i].code = code;
            out[i].matched_lines = None;
        } else {
            let mut hit = result(d, ContextRole::Related, intent);
            hit.code = code;
            out.push(hit);
        }
        used.insert(&d.name);
        if used.len() == 2 {
            break;
        }
    }
}
