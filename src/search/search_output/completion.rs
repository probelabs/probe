//! Close small holes in the delivered outline. Only use remaining space
//! after every ranked match, continuation and primary hint has had priority.
use super::super::{definitions, support};
use super::*;

#[path = "initial.rs"]
mod initial;
#[path = "interaction.rs"]
mod interaction;
#[path = "regional.rs"]
mod regional;
#[path = "state_reads.rs"]
mod state_reads;

#[path = "pair_fill.rs"]
mod pair_fill;
pub(super) use pair_fill::{complete_pair, inline_pair};

const MAX_EXTRA: usize = 750;
// Leave room for the SDK's numbering, file headers and navigation metadata
// on small pages. Source tokens and delivered tokens have different costs.
const SMALL_PAGE: usize = 3000;
// The shortest standard SDK response allows 5000 tokens. Reserve at
// least a fifth for line numbers, read targets and the search summary.
const BINDING_PAGE: usize = 4000;

pub(super) struct Fill {
    pub(super) path: String,
    pub(super) rows: Vec<OutlineRow>,
    pub(super) ranges: Vec<(usize, usize)>,
    pub(super) tokens: usize,
}

// A physical row can contain several statements. Decline a span if printing
// its boundary would also disclose another statement.
pub(in crate::search) fn isolated(node: Node, text: &str) -> bool {
    let prefix = text[..node.start_byte()]
        .rsplit('\n')
        .next()
        .unwrap_or_default();
    let suffix = text[node.end_byte()..]
        .split('\n')
        .next()
        .unwrap_or_default();
    prefix.trim().is_empty() && matches!(suffix.trim(), "" | ";")
}

pub(super) fn propose(
    q: &supplement::Query,
    file: &str,
    src: &OutlineSource<'_>,
    seen: &HashSet<usize>,
    indented: Option<&HashSet<usize>>,
    sources: &mut HashSet<u64>,
) -> Option<Fill> {
    let path = Path::new(file);
    if crate::language::is_test_file(path) || !definitions::safe_target(path) {
        return None;
    }
    let mut shown = seen.clone();
    shown.extend(indented.into_iter().flatten());
    if src.text.len() > 256 * 1024 {
        return None;
    }
    // Generated copies of the same module can consume every slot. The
    // first ranked copy had its own chance to show the requested body.
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut fingerprint = DefaultHasher::new();
    src.text.hash(&mut fingerprint);
    if !sources.insert(fingerprint.finish()) {
        return None;
    }
    if let Some(spans) = interaction::spans(q, src, &shown) {
        if let Some(fill) = materialize(src, file, shown.clone(), spans) {
            return Some(fill);
        }
    }
    if src.lines.len() > 400 || src.text.len() > 24000 {
        return None;
    }
    let tree = src.tree.as_ref()?;
    let lang = src.language.as_deref()?;
    let root = tree.root_node();
    if root.has_error()
        || root.descendant_count() > 6000
        || !definitions::test_free(tree, src.text, lang, (1, src.lines.len()))
    {
        return None;
    }
    // Tree-sitter anchors are zero based. The outline is one based.
    let anchors = shown.iter().map(|i| i - 1).collect::<HashSet<_>>();
    let mut stack = vec![root];
    let mut cursor = root.walk();
    let mut visible_calls = Vec::new();
    let mut live = HashSet::new();
    let mut counts = HashMap::new();
    let mut functions = Vec::new();
    while let Some(node) = stack.pop() {
        if !is_function(node.kind()) {
            stack.extend(node.named_children(&mut cursor));
            continue;
        }
        // Never promote a nested function out of a compacted parent.
        let Some(id) = function_name(node) else {
            continue;
        };
        let name = support::text(id, src.text);
        *counts.entry(name).or_insert(0usize) += 1;
        let (a, b) = support::range(node);
        let visible = (a..=b).any(|i| shown.contains(&i));
        let requested = q.names.contains(name);
        if visible {
            let (refs, sites) =
                support::references_with_sites(node, src.text, Some(&anchors), |_, _| {});
            live.extend(refs.keys().filter_map(|&(s, m)| (!m).then_some(s)));
            if requested {
                visible_calls.push((node, sites));
            }
        }
        functions.push((node, name, requested, visible));
    }
    // A visible call alone cannot establish a link to a local definition
    // if a later import or assignment can replace that definition.
    let bound = support::module_bindings(root, src.text);
    let mut called = HashSet::new();
    for (caller, sites) in visible_calls {
        let mut targets = sites
            .iter()
            .filter(|&(&(name, method), _)| !method && q.names.contains(name));
        let excluded = targets
            .next()
            .and_then(|(&(name, _), &line)| {
                (targets.next().is_none()
                    && counts.get(name) == Some(&1)
                    && !bound.contains_key(name)
                    && functions.iter().any(|&(n, id, _, visible)| {
                        id == name
                            && visible
                            && n.parent() == Some(root)
                            && n.child_by_field_name("receiver").is_none()
                    }))
                .then(|| definitions::flow::excluded(caller, src.text, name, line))
            })
            .unwrap_or_default();
        called.extend(
            sites
                .iter()
                .filter_map(|(&(s, m), line)| (!m && !excluded.contains(line)).then_some(s)),
        );
    }
    let mut choices = Vec::new();
    for &(node, name, requested, visible) in &functions {
        let (a, b) = support::range(node);
        if b - a >= FULL_LINES
            || node.byte_range().len() > FULL_BYTES
            || name.len() < 3
            || !isolated(node, src.text)
        {
            continue;
        }
        // A bare word in a question is weak evidence for an unseen method.
        // Require a second requested declaration under the same owner, or
        // an actual free call in the visible lines of a requested operation.
        let sibling = || {
            functions.iter().any(|&(other, id, asked, seen)| {
                asked
                    && (seen && definitions::compound(name) || q.invoked.contains(name))
                    && id != name
                    && other.parent() == node.parent()
                    && lang.get_receiver_type(&other, src.text.as_bytes())
                        == lang.get_receiver_type(&node, src.text.as_bytes())
            })
        };
        if visible && requested
            || !visible
                && counts[name] == 1
                && (node.parent() == Some(root)
                    && node.child_by_field_name("receiver").is_none()
                    && called.contains(name)
                    && !bound.contains_key(name)
                    && !support::uncertain_callable(root, src.text, name)
                    || requested && sibling())
        {
            choices.push((a, b));
        }
    }
    // A later assignment can change the value seen at call time. Keep both
    // bindings, only for a named value read by visible code.
    let mut writes = Vec::new();
    let mut bindings = HashMap::new();
    let mut incomplete = HashSet::new();
    for node in root.named_children(&mut cursor) {
        let Some(lhs) = single_binding(node) else {
            continue;
        };
        let name = support::text(lhs, src.text);
        if lhs.kind() != "identifier" || !q.names.contains(name) || !live.contains(name) {
            continue;
        }
        *bindings.entry(name).or_insert(0usize) += 1;
        let (a, b) = support::range(node);
        if (a..=b).all(|i| shown.contains(&i)) {
            continue;
        }
        if b - a >= 6 || !isolated(node, src.text) {
            // A partial history can make an obsolete value look current.
            incomplete.insert(name);
        } else {
            writes.push((name, (a, b)));
        }
    }
    choices.extend(writes.into_iter().filter_map(|(name, span)| {
        (bindings[name] > 1 && !incomplete.contains(name)).then_some(span)
    }));
    if let Some(fill) = materialize(src, file, shown.clone(), choices) {
        return Some(fill);
    }
    let mut gaps = regional::spans(q, src, &shown);
    if gaps.is_empty() {
        gaps = initial::spans(src, &shown);
    }
    materialize(src, file, shown, gaps)
}

fn materialize(
    src: &OutlineSource<'_>,
    file: &str,
    mut shown: HashSet<usize>,
    mut choices: Vec<(usize, usize)>,
) -> Option<Fill> {
    choices.sort_unstable();
    let mut rows = Vec::new();
    let mut tokens = 0;
    let mut ranges = Vec::new();
    let mut last = 0;
    for (a, b) in choices {
        let start = rows.len();
        let before = last;
        let mut cost = 0;
        for i in a..=b {
            let line = src.lines.get(i - 1)?;
            if shown.contains(&i) || line.trim().is_empty() {
                continue;
            }
            if line.len() > 260 {
                return None;
            }
            cost += count_tokens(line) + 3;
            if last > 0 && last + 1 != i {
                rows.push(OutlineRow {
                    number: None,
                    text: "...".into(),
                    kind: OutlineLineType::NestedContext,
                });
            }
            last = i;
            rows.push(OutlineRow {
                number: Some(i),
                text: line.to_string(),
                kind: OutlineLineType::NestedContext,
            });
        }
        if !rows[start..].iter().any(|r| {
            let line = r.text.trim_start();
            !["//", "/*", "#"].iter().any(|p| line.starts_with(p))
                && line.chars().any(char::is_alphanumeric)
        }) {
            rows.truncate(start);
            last = before;
            continue;
        }
        tokens += cost;
        if tokens > MAX_EXTRA {
            return None;
        }
        shown.extend(a..=b);
        ranges.push((a, b));
    }
    (!rows.is_empty()).then(|| Fill {
        path: file.to_owned(),
        rows,
        ranges,
        tokens,
    })
}

pub(super) fn finish(budget: &mut OutlineBudget, xml: bool, query: Option<&declarations::Query>) {
    if budget.truncated || budget.page.deferred_matches {
        return;
    }
    let mut left = MAX_EXTRA.min(SMALL_PAGE.saturating_sub(budget.tokens));
    if budget.fills.is_empty() {
        if let Some(q) = query {
            let available = budget
                .max_tokens
                .unwrap_or(usize::MAX)
                .saturating_sub(budget.tokens);
            // On a larger page allow only directly referenced single-line
            // declarations. Leave room for SDK numbering and metadata.
            let bindings_only = left == 0;
            if bindings_only {
                left = 120.min(BINDING_PAGE.saturating_sub(budget.tokens));
            }
            budget.fills = budget
                .declarations
                .select(q, left.min(available), bindings_only);
        }
    }
    if let Some(fill) = budget
        .pair_fill
        .take()
        .filter(|_| budget.tokens < SMALL_PAGE)
    {
        if !budget.fills.iter().any(|f| {
            f.path == fill.path
                && f.ranges
                    .iter()
                    .any(|&(a, b)| fill.ranges.iter().any(|&(c, d)| c <= b && a <= d))
        }) {
            budget.fills.push(fill);
        }
    }
    // A single compact gap can straddle the soft page target. Finish
    // it only if the larger response still reserves room for formatting.
    if let [fill] = budget.fills.as_slice() {
        if !xml
            && fill.ranges.len() == 1
            && fill.rows.len() <= 24
            && budget.tokens < SMALL_PAGE
            && budget.max_bytes.is_none()
            && budget.max_tokens.is_none_or(|t| t >= 5000)
        {
            left = MAX_EXTRA.min(BINDING_PAGE.saturating_sub(budget.tokens));
        }
    }
    emit(budget, xml, left, "Additional context");
}

fn emit(budget: &mut OutlineBudget, xml: bool, mut left: usize, title: &str) {
    for f in std::mem::take(&mut budget.fills) {
        if f.tokens > left {
            continue;
        }
        let mut trial = OutlineBudget {
            max_bytes: budget.max_bytes,
            max_tokens: budget.max_tokens,
            implicit_limit: true,
            bytes: budget.bytes,
            tokens: budget.tokens,
            ..Default::default()
        };
        let block = trial.render(&f.rows, xml, false, true);
        if !trial.dropped.is_empty() || trial.truncated {
            continue;
        }
        if let Some(batch) = budget.batch.as_mut() {
            batch.observe(&f.path, &f.rows, &trial.shown);
        }
        if let Some(seen) = budget.read_rows.get_mut(&f.path) {
            seen.extend(&trial.shown);
        }
        left -= f.tokens;
        budget.tokens = trial.tokens;
        budget.bytes = trial.bytes;
        if !budget.page.continuation.replay {
            if xml {
                println!("\n<file path=\"{}\">", escape_xml(&f.path));
            } else {
                budget
                    .page
                    .continuation
                    .line(format_args!("\n---\nFile: {}\n", f.path));
            }
            budget.page.continuation.line(format_args!("{title}"));
        }
        budget.page.continuation.block(&f.path, &block);
        if xml {
            println!("</file>");
        }
        for range in f.ranges {
            budget.menu.completed(&f.path, range);
            budget.page.ranges.push((f.path.clone(), range));
        }
    }
}

// A compact helper can cross several rendered runs, including pieces of a
// previous preview. Restore a few internal comment lines only when that
// would finish the whole declaration. Never infer coverage across a gap.
fn finish_helpers(
    src: &OutlineSource,
    selected: &mut Vec<usize>,
    seen: &HashSet<usize>,
    room: usize,
    tokens: usize,
    proposed: impl Fn((usize, usize)) -> bool,
) -> (Vec<(usize, usize)>, usize) {
    let mut spans = std::collections::BTreeSet::new();
    let mut done = vec![];
    let mut extra = vec![];
    let mut cost = 0;
    for &line in selected.iter() {
        let Some(node) = src.node_at(line) else {
            continue;
        };
        let Some(helper) = std::iter::successors(Some(node), |n| n.parent())
            .take(32)
            .find(|n| is_function(n.kind()))
        else {
            continue;
        };
        let (a, b) = support::range(helper);
        if b - a >= 48
            || !spans.insert((a, b))
            || helper.has_error()
            || function_name(helper).is_none()
            || !isolated(helper, src.text)
            || b > src.lines.len()
        {
            continue;
        }
        let missing: Vec<_> = (a..=b)
            .filter(|i| {
                !seen.contains(i)
                    && selected.binary_search(i).is_err()
                    && !src.lines[i - 1].trim().is_empty()
            })
            .collect();
        // Only spend additional rows if the menu would offer this whole
        // helper again. A complete preview needs no such eligibility check.
        if missing.len() > 6
            || missing.len() + extra.len() > room
            || !missing.is_empty() && !proposed((a, b))
            || !missing.iter().all(|&i| {
                src.node_at(i).is_some_and(|n| {
                    let line = src.lines[i - 1];
                    is_comment_node(&n)
                        && support::range(n) == (i, i)
                        && line.trim() == support::text(n, src.text).trim()
                        && line.len() <= 200
                        && !line.chars().any(|c| c.is_control() && c != '\t')
                })
            })
        {
            continue;
        }
        let charge: usize = missing
            .iter()
            .map(|&i| count_tokens(src.lines[i - 1]))
            .sum();
        if cost + charge > tokens.min(100) {
            continue;
        }
        cost += charge;
        extra.extend(missing);
        done.push((a, b));
    }
    if !extra.is_empty() {
        selected.extend(extra);
        selected.sort_unstable();
        selected.dedup();
    }
    (done, cost)
}

// Leave the ranked outline and its normal gap repairs intact. Restrict this
// pass to immutable snapshots the renderer already used on this page.
pub(super) fn dependencies(
    budget: &mut OutlineBudget,
    pair: &[String; 2],
    results: &[&SearchResult],
) {
    if budget.truncated || budget.page.deferred_matches || !budget.fills.is_empty() {
        return;
    }
    let available = budget
        .max_tokens
        .unwrap_or(SMALL_PAGE)
        .min(SMALL_PAGE)
        .saturating_sub(budget.tokens);
    // On a short opening leave room for two compact helpers, or for
    // a single requested declaration that was hidden behind a wrapper.
    let short = budget.tokens < 1000;
    let mut left = available.min(if short { 600 } else { 400 });
    let mut remaining = if short { 48 } else { 32 };
    use super::super::context_graph::{forward, opening};
    let sources = std::mem::take(&mut budget.dependency_sources);
    let visible_rows = |path: &str| {
        let mut rows = budget.read_rows.get(path)?.clone();
        // Prepared declarations can lose indentation at the AST boundary.
        rows.extend(budget.indented.get(path).into_iter().flatten());
        Some(rows)
    };
    let mut resolved = false;
    let mut forwarded = None;
    let mut candidates = vec![];
    let mut delegates = HashMap::new();
    let mut planned = vec![];
    for (idx, (path, text)) in sources.iter().enumerate() {
        if left == 0 || remaining == 0 {
            break;
        }
        if resolved && Some(idx) != forwarded {
            continue;
        }
        let file = Path::new(path);
        if text.len() > 256_000
            || !definitions::safe_target(file)
            || crate::language::is_test_file(file)
        {
            continue;
        }
        let (Some(printed), Some(visible)) =
            (budget.declarations.emitted.get(path), visible_rows(path))
        else {
            continue;
        };
        let result = opening(file, text, pair, printed, &visible);
        let (both, runs) = (result.both, result.runs);
        // Only follow one delegate, in an already displayed source. Do not
        // pick between multiple equally plausible destination definitions.
        if both && !resolved && idx + 1 < sources.len() {
            if let Some(owner) = forward::target(file, text, pair, &visible) {
                let mut matches =
                    sources
                        .iter()
                        .enumerate()
                        .skip(idx + 1)
                        .filter_map(|(i, (dest, src))| {
                            // Only snapshots admitted by declarations::accepts
                            // enter this list (safe, non-test source files).
                            (src.len() <= 256_000
                                && forward::matches(
                                    Path::new(dest),
                                    src,
                                    file,
                                    text,
                                    pair,
                                    &visible_rows(dest)?,
                                    &owner,
                                ))
                            .then_some(i)
                        });
                forwarded = matches.next().filter(|_| matches.next().is_none());
            }
        }
        resolved |= both;
        let raw: Vec<_> = text.lines().collect();
        let mut selected = Vec::new();
        let mut cost = 0;
        for candidate in runs {
            let run = candidate.rows;
            let anchored = candidate.anchored || (Some(idx) == forwarded && run.len() <= 24);
            // Reserve extra room for an already visible or explicitly
            // requested declaration. Entirely new helpers get less space
            // as the visible reply grows.
            let limit = if short { 18 } else { 12 };
            let tail = if short && !anchored { 16 } else { 0 };
            if !anchored && run.len() > limit {
                continue;
            }
            if run.len() + tail > remaining
                || !run
                    .iter()
                    .any(|&n| raw[n - 1].chars().any(char::is_alphanumeric))
            {
                continue;
            }
            let tokens = run.iter().map(|&n| count_tokens(raw[n - 1])).sum::<usize>();
            if tokens <= left {
                left -= tokens;
                cost += tokens;
                remaining -= run.len();
                selected.extend(run);
            }
        }
        // Preserve ranked helpers and charge any guard repair to the same
        // allowance. Never emit half a repair when a method will not fit.
        if both && remaining > 0 && left > 0 {
            if let Some(mut missing) = state_reads::missing(path, text, pair, &visible, printed) {
                missing.retain(|n| !selected.contains(n) && !raw[n - 1].trim().is_empty());
                let tokens = missing
                    .iter()
                    .map(|&n| count_tokens(raw[n - 1]))
                    .sum::<usize>();
                if missing.len() <= remaining.min(20) && tokens <= left.min(300) {
                    remaining -= missing.len();
                    selected.extend(missing);
                    left -= tokens;
                    cost += tokens;
                }
            }
        }
        // Only the nested implementation can use the additional allowance.
        let first_nested = result.extra.len() - result.nested;
        for (index, mut rows) in result.extra.into_iter().enumerate() {
            if index == first_nested && !short && budget.tokens < 2000 {
                left += available.min(600) - available.min(400);
                remaining += 16;
            }
            rows.retain(|n| !selected.contains(n));
            if rows.len() > remaining {
                continue;
            }
            let tokens = rows
                .iter()
                .map(|&n| count_tokens(raw[n - 1]))
                .sum::<usize>();
            if tokens <= left {
                remaining -= rows.len();
                selected.extend(rows);
                left -= tokens;
                cost += tokens;
            }
        }
        // Resolve operands first. Then follow uses in the rows that
        // actually fit, leaving room for an agent to request more context.
        if let Some(source) = result.source {
            for members in [false, true] {
                if remaining == 0 || left == 0 || budget.tokens + cost >= SMALL_PAGE / 2 {
                    break;
                }
                let groups = if members {
                    source.members(text, pair, &visible, printed, &selected)
                } else {
                    source.operands(text, &visible, printed, &selected, short)
                };
                for rows in groups {
                    let tokens = rows
                        .iter()
                        .map(|&n| count_tokens(raw[n - 1]))
                        .sum::<usize>();
                    if rows.len() <= remaining && tokens <= left {
                        remaining -= rows.len();
                        selected.extend(rows);
                        left -= tokens;
                        cost += tokens;
                    }
                }
            }
            let gaps = source.statement_gaps(text, pair, &visible, printed, &selected);
            let gap_cost = gaps
                .iter()
                .map(|&n| count_tokens(raw[n - 1]))
                .sum::<usize>();
            if gaps.len() <= remaining && gap_cost <= left {
                left -= gap_cost;
                cost += gap_cost;
                remaining -= gaps.len();
                selected.extend(gaps);
            }
            // A delegate can only support a second path when we saw the
            // first call inside the other requested operation. Do not open
            // another file or treat its name alone as an edge.
            for result in results
                .iter()
                .filter(|r| {
                    matches!(
                        r.context_role,
                        Some(ContextRole::Support | ContextRole::Related)
                    )
                })
                .take(32)
            {
                let Some(site) = result
                    .call_site
                    .as_deref()
                    .filter(|s| s.file == *path && visible.contains(&s.line))
                else {
                    continue;
                };
                if let Some((index, callee)) =
                    source.requested_call(text, pair, &visible, site.line)
                {
                    delegates.insert((result.file.as_str(), result.lines.0, index), callee);
                }
            }
            candidates.push((path, text, source, visible, printed));
        }
        if selected.is_empty() {
            continue;
        }
        selected.sort_unstable();
        selected.dedup();
        planned.push((path, text, selected, cost));
    }
    // Resolve only after collecting the call sites in every admitted
    // snapshot. The target may have ranked ahead of its caller.
    let connection = candidates
        .into_iter()
        .find_map(|(path, text, source, visible, printed)| {
            let mut rows =
                source.connection(text, pair, &visible, printed, |row, index, name| {
                    delegates
                        .get(&(path.as_str(), row, index))
                        .is_some_and(|n| n == name)
                })?;
            if let Some((_, _, selected, _)) = planned.iter().find(|(p, _, _, _)| *p == path) {
                rows.retain(|n| selected.binary_search(n).is_err());
            }
            (!rows.is_empty()).then_some((path, text, rows))
        });
    // Rank existing repairs first. Spend only the unused portion of a
    // single 48-row allowance on a complete connection. Keep this as a
    // separate fill so a byte or token cutoff cannot drop earlier repairs.
    if let Some((path, text, rows)) = connection {
        let used: usize = planned.iter().map(|(_, _, v, _)| v.len()).sum();
        let charged: usize = planned.iter().map(|(_, _, _, cost)| cost).sum();
        if used + rows.len() <= 48 {
            let raw: Vec<_> = text.lines().collect();
            let tokens = rows
                .iter()
                .map(|&n| count_tokens(raw[n - 1]))
                .sum::<usize>();
            if charged + tokens <= available.min(MAX_EXTRA) {
                remaining = remaining.min(48 - used - rows.len());
                left = left.min(available.min(MAX_EXTRA) - charged - tokens);
                planned.push((path, text, rows, tokens));
            }
        }
    }
    let mut helpers = vec![];
    for (path, text, mut selected, mut cost) in planned {
        let src = OutlineSource::new(path, text);
        let raw = &src.lines;
        if let Some(seen) = budget.read_rows.get(path) {
            let count = selected.len();
            let room = if budget.max_bytes.is_none()
                && budget.max_tokens.is_none_or(|t| t >= SMALL_PAGE)
            {
                remaining
            } else {
                0
            };
            let (spans, charge) = finish_helpers(&src, &mut selected, seen, room, left, |span| {
                budget.menu.proposes_whole(path, span)
            });
            helpers.extend(spans.into_iter().map(|span| (path, span)));
            remaining -= selected.len() - count;
            left -= charge;
            cost += charge;
        }
        // A compact supplement omits whitespace. Blank separators cannot
        // justify telling the agent to request that code again.
        budget.blank.entry(path.clone()).or_default().extend(
            raw.iter()
                .enumerate()
                .filter_map(|(i, s)| s.trim().is_empty().then_some(i + 1)),
        );
        let mut rows = Vec::new();
        let mut ranges = Vec::new();
        for n in selected {
            if let Some((_, last)) = ranges.last_mut() {
                if *last + 1 == n {
                    *last = n;
                } else {
                    // Preserve a gap marker even across blank lines. SDK
                    // overlap checks require consecutive numbered rows
                    // inside a run to trust a future match.
                    rows.push(OutlineRow {
                        number: None,
                        text: "...".into(),
                        kind: OutlineLineType::NestedContext,
                    });
                    ranges.push((n, n));
                }
            } else {
                ranges.push((n, n));
            }
            rows.push(OutlineRow {
                number: Some(n),
                text: raw[n - 1].to_owned(),
                kind: OutlineLineType::NestedContext,
            });
        }
        budget.fills.push(Fill {
            path: path.clone(),
            rows,
            ranges,
            tokens: cost,
        });
    }
    let before = budget.page.ranges.len();
    emit(
        budget,
        false,
        available,
        "Supporting context · local dependencies",
    );
    for (path, span) in helpers {
        budget.acknowledge_helper(path, span, before);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_whole_comment_rows_can_close_a_helper() {
        let mut rows = vec![1, 4];
        for gap in ["// note", "/* note */"] {
            let text = format!("function helper() {{\n  {gap}\n\n}}");
            let src = OutlineSource::new("actions.js", &text);
            assert!(
                finish_helpers(&src, &mut rows, &HashSet::new(), 0, 100, |_| true)
                    .0
                    .is_empty()
            );
            assert!(
                finish_helpers(&src, &mut rows, &HashSet::new(), 1, 0, |_| true)
                    .0
                    .is_empty()
            );
            assert!(
                finish_helpers(&src, &mut rows, &HashSet::new(), 1, 100, |span| span
                    == (2, 4))
                .0
                .is_empty()
            );
            assert_eq!(rows, [1, 4]);
            let mut fresh = rows.clone();
            let (done, cost) = finish_helpers(&src, &mut fresh, &HashSet::new(), 1, 100, |span| {
                span == (1, 4)
            });
            assert_eq!(done, [(1, 4)]);
            assert_eq!(fresh, [1, 2, 4]);
            assert!(cost > 0);
        }
        for gap in ["/* note */ run();", "run(); // note", "return '// note';"] {
            let text = format!("function helper() {{\n  {gap}\n\n}}");
            let src = OutlineSource::new("actions.js", &text);
            assert!(
                finish_helpers(&src, &mut rows, &HashSet::new(), 8, 100, |_| true)
                    .0
                    .is_empty(),
                "{gap}"
            );
            assert_eq!(rows, [1, 4]);
        }
    }

    #[test]
    fn helper_never_bridges_an_unshown_sibling_or_a_long_body() {
        let text = format!(
            "function one() {{\nrun();\n}}\nother();\nfunction two() {{\n{}run();\n}}",
            "\n".repeat(48)
        );
        let src = OutlineSource::new("actions.js", &text);
        let mut rows = vec![2, 5, 54, 55];
        let seen = HashSet::from([1, 3]);
        assert_eq!(
            finish_helpers(&src, &mut rows, &seen, 6, 100, |_| false).0,
            [(1, 3)]
        );
    }
}
