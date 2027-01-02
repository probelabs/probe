//! Recover independently corroborated definitions from the ranked pool.
//! Only consider the first page. Pack the definition and its direct support
//! together so caching the former cannot strand the latter on the next page.
use super::*;
use crate::models::DeferredRead;

// Never split paired actions, overwrite an explicit call hint or retire
// an option whose range extends outside the proposed definition.
pub(super) fn previewable(d: &Candidate, read: &DeferredRead) -> bool {
    let DeferredRead::Candidate {
        paired: false,
        target,
        range,
        ..
    } = read
    else {
        return false;
    };
    Path::new(target) == d.path.as_path() && range.0 >= d.lines.0 && range.1 <= d.lines.1
}

// Signatures and compact excerpts can keep the original source span. Only
// reuse support when the requested text is visible at its source position.
fn covers(hit: &SearchResult, support: &SearchResult) -> bool {
    hit.context_role != Some(ContextRole::Alternative)
        && !(hit.context_role == Some(ContextRole::Focused) && hit.matched_lines.is_some())
        && hit.lines.0 <= support.lines.0
        && hit.lines.1 >= support.lines.1
        && hit.code.lines().count() == hit.lines.1 - hit.lines.0 + 1
        && hit
            .code
            .lines()
            .skip(support.lines.0 - hit.lines.0)
            .take(support.lines.1 - support.lines.0 + 1)
            .eq(support.code.lines())
}

fn invokes(a: &Candidate, b: &Candidate, shown: Option<&HashSet<usize>>) -> bool {
    if a.path != b.path || !evidence::linkable(a) || !evidence::linkable(b) {
        return false;
    }
    a.direct.iter().any(|&i| {
        let (name, member, offset) = &a.calls[i];
        *name == b.name
            && shown.is_none_or(|rows| rows.contains(&(a.lines.0 + offset)))
            && evidence::invocation(a, b, i, *member)
    }) && a.same_scope(b)
}

// Query identifiers in executable syntax. Ignore comments, strings, and
// independent nested scopes when deciding whether two terms corroborate.
fn mentions<'a>(d: &Candidate, query: &HashSet<&'a str>) -> HashSet<&'a str> {
    d.with_body(|body, src| {
        let mut ids = HashSet::new();
        let mut todo = vec![body];
        let mut cursor = body.walk();
        while let Some(node) = todo.pop() {
            let kind = node.kind();
            if kind.contains("string")
                || kind.contains("comment")
                || super::super::search_output::is_function(kind)
            {
                continue;
            }
            if kind.ends_with("identifier") {
                if let Some(&id) = query.get(support::text(node, src)) {
                    ids.insert(id);
                }
            } else {
                todo.extend(node.named_children(&mut cursor));
            }
        }
        Some(ids)
    })
    .unwrap_or_default()
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) {
    let Some(words) = roots::request(options) else {
        return;
    };
    // Leave the four slots reserved for navigation and exact reads.
    let max = options.max_results.unwrap_or(usize::MAX).saturating_sub(4);
    if out.is_empty()
        || out.len() >= max
        || docs.len() > 2048
        || options.max_bytes.is_some()
        || options.max_tokens.is_some_and(|n| n < 2000)
    {
        return;
    }
    let query = words
        .into_iter()
        .filter(|s| s.len() >= 3)
        .collect::<HashSet<_>>();
    if query.len() < 2 {
        return;
    }

    let choices = rank(out, docs, allowed, &query);
    let mut left = 800usize;
    let start = out.len();
    for (d, anchored) in choices.into_iter().take(8) {
        if out.len() >= max || out.len() - start >= 3 {
            break;
        }
        if cooccurrence::overlap(d, out)
            || !navigation::readable(d, d.lines, false)
            || chain::forwards(d, None).is_some()
        {
            continue;
        }
        // Incidental mentions within an already visible file may use at
        // most a fifth of the extra budget, including support.
        let budget = if anchored { left } else { left.min(160) };
        let Some((hit, cost)) = sections::prepare(d, intent, budget.min(540), 3600) else {
            continue;
        };
        // Check the proposed bundle against the same limits as its root.
        let initial = out.len();
        if !fits_page(out, None, &hit.code, options) {
            continue;
        }
        let mut remaining = budget - cost;
        let local = support::supporting_context_with_ranking(
            &d.path,
            d.lines,
            false,
            None,
            true,
            intent.question,
        );
        let imports =
            related::dependencies_with_local(&hit, None, allowed, false, &intent.terms, &local);
        out.push(hit);
        let mut complete = true;
        for r in local.into_iter().chain(imports) {
            if let Some(existing) = out
                .iter()
                .find(|x| x.file == r.file && x.lines.0 <= r.lines.1 && r.lines.0 <= x.lines.1)
            {
                if !covers(existing, &r) {
                    complete = false;
                    break;
                }
                continue;
            }
            let cost = count_block_tokens(&r.code);
            if out.len() >= max
                || cost > remaining
                || r.lines.1.saturating_sub(r.lines.0) >= FULL_LINES
                || r.code.len() > FULL_BYTES
                || !allowed.contains(Path::new(&r.file))
                || explicit::pending_except(&out[..initial], Path::new(&r.file), r.lines, |_| false)
                || !fits_page(out, None, &r.code, options)
            {
                complete = false;
                break;
            }
            remaining -= cost;
            out.push(r);
        }
        if !complete {
            out.truncate(initial);
            continue;
        }
        left -= budget - remaining;
        for hit in &mut out[..initial] {
            if hit.deferred_reads.iter().any(|r| previewable(d, r)) {
                let mut keep = std::mem::take(&mut hit.deferred_reads).into_vec();
                keep.retain(|read| !previewable(d, read));
                hit.deferred_reads = keep.into_boxed_slice();
            }
        }
    }
}

// Work only with the bounded pool already ranked for this query. Use the
// original order for ties and do not use new additions as further seeds.
fn rank<'a>(
    out: &[SearchResult],
    docs: &'a [Candidate],
    allowed: &HashSet<PathBuf>,
    query: &HashSet<&str>,
) -> Vec<(&'a Candidate, bool)> {
    let mut seen = HashSet::new();
    let mut current = Vec::new();
    for hit in out
        .iter()
        .filter(|h| h.context_role != Some(ContextRole::Alternative))
    {
        let matching = docs
            .iter()
            .take(48)
            .enumerate()
            .find(|(_, d)| d.lines == hit.lines && Path::new(&hit.file) == d.path.as_path());
        let rows = matching.and_then(|(_, d)| within::visible(hit, d));

        for (row, line) in super::super::search_output::prepared_lines(hit) {
            let Some(row) = row else { continue };
            if hit.context_role == Some(ContextRole::Focused)
                && hit.matched_lines.is_some()
                && !rows.as_ref().is_some_and(|set| set.contains(&row))
            {
                continue;
            }
            for word in line.split(|c: char| !c.is_alphanumeric() && c != '_') {
                if query.contains(word) {
                    seen.insert(word);
                }
            }
        }
        if let (Some((index, d)), Some(shown)) = (matching, rows) {
            current.push((index, d, shown));
        }
    }
    let mut choices = Vec::new();
    let mut names = HashMap::new();
    for d in docs.iter().filter(|d| !d.test) {
        *names
            .entry(d.name.trim_start_matches('.'))
            .or_insert(0usize) += 1;
    }
    current.sort_by_key(|(index, _, _)| *index);
    for (i, d) in docs.iter().take(48).enumerate() {
        if !d.eligible
            || d.test
            || d.ambiguous
            || d.lexical_owner
            || d.code.len() > FULL_BYTES
            || d.lines.1 - d.lines.0 >= FULL_LINES
            || !allowed.contains(d.path.as_ref())
            || cooccurrence::overlap(d, out)
            || !evidence::linkable(d)
            || explicit::pending_except(out, &d.path, d.lines, |r| previewable(d, r))
        {
            continue;
        }
        let name = d.name.trim_start_matches('.');
        let owner = qualified::owner(d);
        let typed = query.contains(owner)
            && docs
                .iter()
                .filter(|a| {
                    !a.test
                        && qualified::owner(a) == owner
                        && a.name.trim_start_matches('.') == name
                })
                .count()
                == 1;
        let named = query.contains(name) && (names.get(name) == Some(&1) || typed);
        let strong = named && (compound(name) || name.starts_with(char::is_uppercase));
        let terms = d.frequency.iter().filter(|v| **v > 0.).count();
        if !named
            && !query.contains(owner)
            && !d
                .code
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|s| query.contains(s))
            && !explicit::pending(out, d)
        {
            continue;
        }
        let mut ids = mentions(d, query);
        if named {
            ids.insert(name);
        }
        if query.contains(owner) {
            ids.insert(owner);
        }
        let extra = ids.iter().filter(|id| !seen.contains(**id)).count();
        let rare = ids
            .iter()
            .any(|id| compound(id) || id.starts_with(char::is_uppercase));
        let downstream = current
            .iter()
            .take(6)
            .any(|(_, seed, rows)| invokes(seed, d, Some(rows)));
        let upstream = current
            .iter()
            .take(6)
            .any(|(_, seed, _)| invokes(d, seed, None));
        let linked = downstream || upstream;
        let novel = !out.iter().any(|r| Path::new(&r.file) == d.path.as_path());
        let anchored = named || downstream;
        if novel && !anchored {
            continue;
        }
        let pending = explicit::pending(out, d);
        let fresh = extra > 0;
        let independent = rare && ids.len() >= 2;
        let target = downstream && (terms >= 2 || strong || independent);

        if named && seen.contains(name) && !downstream && !typed && !independent {
            continue;
        }
        // Repeated arguments are not evidence for a second receiver.
        // Once a namesake is shown, a different owner needs an explicit
        // request, a real edge, or additional query evidence.
        if !d.owner.is_empty()
            && !typed
            && !linked
            && !fresh
            && current.iter().any(|(_, seed, _)| {
                seed.name == d.name && !seed.owner.is_empty() && seed.owner != d.owner
            })
        {
            continue;
        }
        // A compound spelling can identify a sibling, but cannot establish
        // a new receiver on its own. Keep the optional read in that case.
        if !d.owner.is_empty()
            && !typed
            && !linked
            && !independent
            && !(compound(name) && current.iter().any(|(_, seed, _)| d.same_type(seed)))
        {
            continue;
        }
        let tagged = out[0].deferred_reads.iter().any(|r| {
            previewable(d, r)
                && matches!(
                    r,
                    DeferredRead::Candidate {
                        reason: "matching call name" | "requested type",
                        ..
                    }
                )
        });
        if tagged && !downstream && (!d.owner.is_empty() || !independent) {
            continue;
        }
        let direct = strong || independent || named && typed;
        // A downstream definition can answer a query even when its
        // caller already showed its name. An upstream caller must add a
        // requested identifier or have its own independent name match.
        let nominated = pending && (fresh || independent || downstream && terms >= 2);
        if !(nominated || direct && (fresh || named) || target && (fresh || rare)) {
            continue;
        }
        // The state selector already checked which factory initializes the
        // field. Mentioning a helper from its module cannot resolve a tie
        // or turn an unrelated call into that initializer.
        if !anchored
            && d.owner.is_empty()
            && current.iter().any(|(_, caller, rows)| {
                query.contains(qualified::owner(caller))
                    && d.same_scope(caller)
                    && selector::connected::typed(d, &caller.owner)
                    && current.iter().any(|(_, method, _)| {
                        !method.owner.is_empty()
                            && query.contains(method.name.as_str())
                            && d.links.iter().any(|(path, ..)| *path == method.path)
                            && selector::connected::uses_state(caller, rows, method, allowed)
                    })
            })
        {
            continue;
        }
        if named
            && current
                .iter()
                .any(|(_, c, _)| competition::parameter(c, name))
        {
            continue;
        }
        let weight = 6 * usize::from(strong)
            + 4 * usize::from(linked)
            + 2 * ids.len()
            + 3 * extra
            + terms.min(5)
            + usize::from(novel);
        choices.push((std::cmp::Reverse(weight), i, anchored));
    }
    choices.sort_unstable();
    choices
        .into_iter()
        .map(|(_, i, anchored)| (&docs[i], anchored))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_outside_the_rendered_rows_cannot_anchor_a_helper() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queue.js");
        let source = format!(
            "function flush(batch) {{\n{}  deliver(batch);\n}}\nfunction deliver(batch) {{\n  return batch.length;\n}}\n",
            "  batch.pop();\n".repeat(60)
        );
        std::fs::write(&path, &source).unwrap();
        let intent = Intent {
            terms: vec![term("flush"), term("deliver")],
            related: HashMap::new(),
            identifier: None,
            forced: false,
            question: false,
            plain_name: false,
            actions: HashSet::new(),
        };
        let pool = collect_definitions(&path, &source, &intent, false, None);
        let caller = pool.iter().find(|d| d.name == "flush").unwrap();
        let helper = pool.iter().find(|d| d.name == "deliver").unwrap();
        let mut hit = result(caller, ContextRole::Focused, &intent);
        hit.matched_lines = Some(vec![1]);
        let rows = within::visible(&hit, caller).unwrap();
        assert!(!invokes(caller, helper, Some(&rows)));
        hit.matched_lines = Some(vec![61]);
        let rows = within::visible(&hit, caller).unwrap();
        assert!(invokes(caller, helper, Some(&rows)));
    }

    #[test]
    fn support_must_be_visible_at_its_actual_position() {
        let helper = SearchResult {
            lines: (4, 5),
            code: "def helper():\n    return 42".into(),
            ..Default::default()
        };
        let mut page = helper.clone();
        page.context_role = Some(ContextRole::Alternative);
        assert!(!covers(&page, &helper));
        page.context_role = Some(ContextRole::Focused);
        page.matched_lines = Some(vec![0]);
        assert!(!covers(&page, &helper));
        page.matched_lines = None;
        page.context_role = Some(ContextRole::Related);
        page.code = "def helper():".into();
        assert!(!covers(&page, &helper));
        page.code.push_str("\n    # omitted ...");
        assert!(!covers(&page, &helper));
        page.lines = (3, 5);
        page.code = format!("# helper\n{}", helper.code);
        assert!(covers(&page, &helper));
        page.lines = (3, 4);
        assert!(!covers(&page, &helper));
    }
}
