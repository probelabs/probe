//! A second decision can use the same vocabulary as the first. Look only
//! inside represented files first, then follow one visible call to another
//! ranked body. Neither kind of evidence establishes a runtime binding.
use super::super::search_output::prepared_lines;
use super::*;

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
    visible: Option<&[usize]>,
) {
    let slots = options
        .max_results
        .unwrap_or(usize::MAX)
        .saturating_sub(out.len())
        .min(4);
    if slots == 0 || intent.terms.len() < 3 {
        return;
    }
    let mut remaining = options.max_tokens.unwrap_or(usize::MAX);
    let mut bytes = options.max_bytes.unwrap_or(usize::MAX);
    let mut files = HashSet::new();
    let mut covered = 0;
    let mut delegated = HashMap::<&Path, u16>::new();
    let mut calls = HashSet::new();
    let mut owners = HashSet::new();
    for (i, hit) in out.iter().enumerate() {
        remaining = remaining.saturating_sub(count_block_tokens(&hit.code));
        bytes = bytes.saturating_sub(hit.code.len());
        if remaining == 0 || bytes == 0 {
            return;
        }
        if hit.context_role == Some(ContextRole::Alternative) {
            continue;
        }
        let path = Path::new(&hit.file);
        files.insert(path);
        let doc = docs
            .iter()
            .find(|d| d.path.as_path() == path && d.lines == hit.lines);
        if let Some(d) = doc.filter(|d| !d.owner.is_empty()) {
            owners.insert((path, d.owner.as_str()));
        }
        let mut shown = HashSet::new();
        for (n, line) in prepared_lines(hit) {
            let Some(row) = n else { continue };
            let Some(offset) = row.checked_sub(hit.lines.0) else {
                continue;
            };
            if i == 0 && visible.is_some_and(|v| v.binary_search(&offset).is_err()) {
                continue;
            }
            shown.insert(offset);
            if !["//", "#", "/*", "* "]
                .iter()
                .any(|prefix| line.trim_start().starts_with(prefix))
            {
                let terms = coverage::coverage(line, intent);
                covered |= terms;
                if hit.call_site.is_some() && path != docs[0].path.as_path() {
                    *delegated.entry(path).or_default() |= terms;
                }
            }
        }
        if let Some(d) = doc {
            for (name, _, at) in &d.calls {
                if name.len() >= 4 && shown.contains(at) {
                    calls.insert((path, name.as_str()));
                }
            }
        }
    }
    // The same spelling on multiple receivers is not enough to choose an
    // implementation. Do not promote a competing overload as supporting code.
    let mut occurrences = HashMap::new();
    for d in docs.iter().filter(|d| files.contains(d.path.as_path())) {
        let key = (d.path.as_path(), d.name.as_str());
        *occurrences.entry(key).or_insert(0usize) += 1;
    }
    let overlaps = |d: &Candidate, hits: &[SearchResult]| {
        hits.iter().any(|h| {
            Path::new(&h.file) == d.path.as_path()
                && h.lines.0 <= d.lines.1
                && d.lines.0 <= h.lines.1
        })
    };
    let mut pool = Vec::new();
    for d in docs
        .iter()
        .skip(1)
        .filter(|d| files.contains(d.path.as_path()))
        .take(96)
    {
        if d.test
            || d.ambiguous
            || d.code.len() > 24 * 1024
            || d.name == docs[0].name
            || overlaps(d, out)
        {
            continue;
        }
        let (body, branch) = siblings::body_evidence(d, intent);
        let duplicate = occurrences[&(d.path.as_path(), d.name.as_str())] > 1;
        let named = !duplicate && calls.contains(&(d.path.as_path(), d.name.as_str()));
        let peer = owners.contains(&(d.path.as_path(), d.owner.as_str()));
        // The same operation can be performed once by the caller and
        // again on a different value in the delegated file. Allow one
        // local concept to count there when the short implementation
        // independently matches the question. This does not assert a call.
        let local = !duplicate
            && d.name_hits >= 1.
            && body.count_ones() >= 2
            && d.lines.1 - d.lines.0 < 16
            && delegated
                .get(d.path.as_path())
                .is_some_and(|mask| body & !mask != 0);
        let novel = (body & !covered).count_ones().max(u32::from(local));
        let agreement = (body | coverage::coverage(&d.signature, intent)).count_ones();
        // Independent decisions need two corroborating concepts. A
        // distinct guard can matter even if its vocabulary is familiar.
        if duplicate && !peer
            || body == 0
            || !named
                && (agreement < 2 && !(novel > 0 && peer && branch)
                    || novel == 0 && (!branch && !peer || d.lines.1 - d.lines.0 >= 24)
                    || d.lines.1 - d.lines.0 >= FULL_LINES && novel < 2)
        {
            continue;
        }
        // A low-ranked occurrence of familiar words alone is weak evidence.
        // Keep explicit call targets and bodies introducing new vocabulary.
        if novel == 0
            && !named
            && !(branch && body.count_ones() >= 2)
            && d.score < docs[0].score * 0.25
        {
            continue;
        }
        let value = (2 * novel
            + agreement.min(5)
            + 4 * u32::from(named)
            + u32::from(peer)
            + u32::from(branch)) as f64
            + 3. * d.score / docs[0].score.max(1.);
        pool.push((
            value / (1. + d.code.len().min(FULL_BYTES) as f64 / 4000.),
            d,
        ));
    }
    pool.sort_by(|a, b| b.0.total_cmp(&a.0));
    // Preserve the top results under pressure. Limit expansion even when
    // the caller supplied an unlimited token budget.
    let mut lexical = 500;
    // A visible operation takes precedence over the fourth lexical choice.
    // It can also use a slot left empty when a proposal did not fit.
    let base = out.len();
    let mut pool = pool.into_iter().take(slots);
    for (_, d) in pool.by_ref().take(3) {
        if overlaps(d, out) {
            continue;
        }
        if let Some((hit, cost)) = prepare(d, intent, remaining.min(lexical), bytes) {
            remaining -= cost;
            lexical -= cost;
            bytes -= hit.code.len();
            out.push(hit);
        }
    }
    if out.len() - base == slots
        || remaining == 0
        || bytes == 0
        || bridge::append(out, docs, intent, visible, remaining, bytes, pool.len() > 0)
    {
        return;
    }
    if let Some((_, d)) = pool.next().filter(|(_, d)| !overlaps(d, out)) {
        if let Some((hit, _)) = prepare(d, intent, remaining.min(lexical), bytes) {
            out.push(hit);
        }
    }
}

pub(super) fn prepare(
    d: &Candidate,
    intent: &Intent,
    tokens: usize,
    bytes: usize,
) -> Option<(SearchResult, usize)> {
    let mut hit = result(d, ContextRole::Support, intent);
    if let Some(slice) = selector::slice_hit(&hit, intent, false) {
        hit = slice;
    }
    hit.context_role = Some(ContextRole::Related);
    let cost = count_block_tokens(&hit.code);
    (cost <= tokens && hit.code.len() <= bytes).then_some((hit, cost))
}
