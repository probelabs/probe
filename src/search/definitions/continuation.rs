//! A follow-up can finish an earlier outline before moving on to unrelated
//! matches. The cache supplies coordinates only. All evidence comes from
//! freshly authorized files and the same ranked definition pool as page one.
use super::*;

const WINDOW: usize = 24;

fn executable(s: &str) -> bool {
    let s = s.trim_start();
    !s.is_empty()
        && !["//", "/*", "#", "* "]
            .iter()
            .any(|prefix| s.starts_with(prefix))
}

// Score contiguous, unseen source, never an inferred span between two visible
// matches. Prefer a condition or operation which supplies a missing term.
fn gap(lines: &[&str], shown: &[usize], start: usize, intent: &Intent) -> Option<(usize, usize)> {
    let mut visible = 0;
    for &n in shown {
        if let Some(s) = n.checked_sub(start).and_then(|i| lines.get(i)) {
            visible |= coverage::coverage(s, intent);
        }
    }
    let mut best = None;
    let mut i = 0;
    while i < lines.len() {
        if shown.binary_search(&(start + i)).is_ok() {
            i += 1;
            continue;
        }
        let first = i;
        while i < lines.len() && shown.binary_search(&(start + i)).is_err() {
            i += 1;
        }
        for (offset, line) in lines[first..i].iter().enumerate() {
            if !executable(line) {
                continue;
            }
            let mask = coverage::coverage(line, intent);
            let decision = line.contains('(')
                || line.contains('=')
                || line.trim_start().starts_with("return ");
            let score =
                (mask & !visible).count_ones() * 2 + mask.count_ones() + u32::from(decision);
            // A decision combining two known concepts can still be
            // the missing evidence even when neither term is new.
            if score < 3 {
                continue;
            }
            let lo = (first + offset)
                .saturating_sub(WINDOW / 3)
                .min(i.saturating_sub(WINDOW))
                .max(first);
            let hi = i.min(lo + WINDOW);
            if best.is_none_or(|(old, _, _)| score > old) {
                best = Some((score, lo, hi));
            }
        }
    }
    best.map(|(_, lo, hi)| (lo, hi))
}

pub(super) fn previous(
    cache: &cache::SessionCache,
    allowed: &HashSet<PathBuf>,
    intent: &Intent,
    options: &SearchOptions<'_>,
) -> Vec<SearchResult> {
    let mut extra: Vec<SearchResult> = Vec::new();
    for prior in cache.coverage.iter().take(3) {
        // Recheck scope for each seed. Two visible definitions may need
        // the same dependency, even when no fresh candidates remain.
        for hit in resume(prior, cache, allowed, intent, options) {
            if !extra
                .iter()
                .any(|old| old.file == hit.file && old.lines == hit.lines && old.code == hit.code)
            {
                extra.push(hit);
            }
        }
    }
    extra
}

pub(super) fn resume(
    prior: &cache::Coverage,
    cache: &cache::SessionCache,
    allowed: &HashSet<PathBuf>,
    intent: &Intent,
    options: &SearchOptions<'_>,
) -> Vec<SearchResult> {
    let mut extra = Vec::new();
    let path = Path::new(&prior.file);
    if !allowed.contains(path) || !options.allow_tests && is_test_file(path) {
        return extra;
    }
    let (lo, hi) = prior.span;
    if lo == 0
        || hi < lo
        || hi - lo >= 4096
        || prior.shown.is_empty()
        || prior.shown.len() > 256
        || !prior.shown.is_sorted()
        || prior.shown.iter().any(|n| !(lo..=hi).contains(n))
    {
        return extra;
    }
    let Ok(meta) = path.symlink_metadata() else {
        return extra;
    };
    if !meta.is_file() || meta.len() > 2 * 1024 * 1024 {
        return extra;
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return extra;
    };
    let lines: Vec<_> = text.lines().skip(lo - 1).take(hi - lo + 1).collect();
    if lines.len() != hi - lo + 1 {
        return extra;
    }
    if let Some((a, b)) = gap(&lines, &prior.shown, lo, intent) {
        let code = lines[a..b].join("\n");
        if code.len() <= 2400
            && fits(&code, options)
            && !cache.is_cached(&cache::range_key(&prior.file, (lo + a, lo + b - 1)))
        {
            extra.push(SearchResult {
                file: prior.file.clone(),
                lines: (lo + a, lo + b - 1),
                code,
                context_role: Some(ContextRole::Support),
                node_type: "source_range".into(),
                ..Default::default()
            });
        }
    }
    // Revisit one direct edge that did not fit on the previous page. Both
    // resolvers require a binding, and imports must be in the live scope.
    let anchor = SearchResult {
        file: prior.file.clone(),
        lines: prior.span,
        code: lines.join("\n"),
        ..Default::default()
    };
    let offsets: Vec<_> = prior
        .shown
        .iter()
        .filter_map(|line| line.checked_sub(lo))
        .collect();
    let local = support::supporting_context_with_ranking(
        path,
        prior.span,
        options.allow_tests,
        Some(&offsets),
        true,
        true,
    );
    let imported = related::dependencies_with_local(
        &anchor,
        Some(&offsets),
        allowed,
        options.allow_tests,
        &intent.terms,
        &local,
    );
    let shown = offsets
        .iter()
        .fold(0, |mask, &i| mask | coverage::coverage(lines[i], intent));
    let visible = extra
        .iter()
        .fold(shown, |mask, r| mask | coverage::coverage(&r.code, intent));
    let best = imported
        .into_iter()
        .chain(local)
        .filter(|r| {
            r.lines.1.saturating_sub(r.lines.0) < 32
                && r.code.len() <= 2400
                && fits(&r.code, options)
                && cache::cacheable(r)
                && !cache.is_cached(&cache::generate_cache_key(r))
                && (coverage::coverage(&r.code, intent) != 0
                    || prior.supporting
                        && hi - lo < 12
                        && r.code.len() <= 1200
                        && r.node_type.contains("function"))
        })
        .max_by_key(|r| {
            let mask = coverage::coverage(&r.code, intent);
            (
                (mask & !visible).count_ones(),
                mask.count_ones(),
                std::cmp::Reverse(r.code.len()),
            )
        });
    extra.extend(best);
    extra
}

// A second strong definition may resolve a different part of a multi-part
// question. Prefer unseen terms and distinct implementations. Do not promote
// a whole file on the strength of its name.
pub(super) fn alternative(
    docs: &[Candidate],
    out: &[SearchResult],
    intent: &Intent,
    cache: &cache::SessionCache,
) -> Option<SearchResult> {
    let best = docs.first()?;
    let visible = out
        .iter()
        .filter(|r| r.context_role != Some(ContextRole::Alternative))
        .fold(0, |m, r| m | coverage::coverage(&r.code, intent));
    // Tiny methods on the same receiver frequently implement the other
    // half of a state transition. Prefer a verified local caller or a
    // neighboring method sharing state to a remote keyword coincidence.
    let sibling = |d: &Candidate| {
        if best.path != d.path
            || best.owner.is_empty()
            || d.owner != best.owner
            || d.lines.1 - d.lines.0 >= 16
            || d.lines.0.abs_diff(best.lines.0) > 48
            || d.ambiguous
            || best.ambiguous
        {
            return false;
        }
        let caller = d
            .calls
            .iter()
            .any(|(name, member, _)| name == &best.name && d.can_call(best, *member));
        let related = d
            .calls
            .iter()
            .any(|(name, _, _)| best.calls.iter().any(|(other, _, _)| name == other));
        caller || related && coverage::coverage(&d.code, intent) != 0
    };
    let established = |doc: &Candidate| {
        cache
            .coverage
            .iter()
            .any(|c| Path::new(&c.file) == doc.path.as_path())
    };
    let candidate = docs
        .iter()
        .skip(1)
        .filter(|d| {
            (established(d) || out.iter().any(|r| Path::new(&r.file) == d.path.as_path()))
                && !d.test
                && d.lines.1 - d.lines.0 < 160
                && !cache.is_cached(&cache::range_key(&d.path.to_string_lossy(), d.lines))
                && !out.iter().any(|r| {
                    r.context_role != Some(ContextRole::Alternative)
                        && Path::new(&r.file) == d.path.as_path()
                        && r.lines.0 <= d.lines.1
                        && d.lines.0 <= r.lines.1
                })
        })
        .take(32)
        .filter_map(|doc| {
            if sibling(doc) {
                return Some((12, doc));
            }
            let offered = out.iter().any(|r| {
                r.context_role == Some(ContextRole::Alternative)
                    && Path::new(&r.file) == doc.path.as_path()
                    && r.lines.0 == doc.lines.0
            });
            // A competing short body in the same class is often the other
            // half of an operation, even when the method names differ.
            if offered
                && !best.owner.is_empty()
                && doc.owner == best.owner
                && best.path == doc.path
                && !doc.ambiguous
                && !best.ambiguous
                && doc.lines.1 - doc.lines.0 < 16
            {
                return Some((11, doc));
            }
            if doc.score < best.score * 0.55 {
                return None;
            }
            let mask = coverage::coverage(&doc.code, intent);
            let missing = (mask & !visible).count_ones();
            let same = established(doc);
            let hits = mask.count_ones();
            // Expand a strong navigation target when it supplies another
            // concept, or when it points back into the original source.
            let compact = doc.lines.1 - doc.lines.0 < 32 && doc.code.len() <= 2400;
            if offered && compact && (same || missing > 0 && (hits >= 2 || doc.name_hits > 0.)) {
                return Some((8 + missing, doc));
            }
            if offered && missing > 0 && hits >= 3 && doc.name_hits > 0. && doc.distinguishes_cases
            {
                return Some((7 + missing, doc));
            }
            (doc.lines.1 - doc.lines.0 < 72
                && hits >= 2
                && (missing > 0 || same && doc.name_hits > 0.))
                .then_some((3 * missing + hits + u32::from(same), doc))
        })
        .max_by_key(|(score, _)| *score)?
        .1;
    Some(result(candidate, ContextRole::Support, intent))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn intent() -> Intent {
        Intent {
            terms: vec!["cache".into(), "reject".into(), "quota".into()],
            related: HashMap::new(),
            identifier: None,
            forced: false,
            question: true,
            plain_name: false,
            actions: HashSet::new(),
        }
    }

    #[test]
    fn gap_uses_absolute_visible_rows_and_stays_in_one_unseen_run() {
        let lines = [
            "def cache():",
            "# reject quota",
            "cache()",
            "prepare()",
            "if quota == 0:",
            "    reject()",
            "return item",
        ];
        assert_eq!(gap(&lines, &[12, 15, 18], 12, &intent()), Some((4, 6)));
        assert_eq!(gap(&lines, &[12, 15, 16, 17, 18], 12, &intent()), None);
    }

    #[test]
    fn a_single_repeated_term_does_not_justify_another_window() {
        let lines = ["reject(quota)", "unrelated()", "reject()"];
        assert_eq!(gap(&lines, &[10], 10, &intent()), None);
    }

    #[test]
    fn gaps_have_a_fixed_bound_even_for_very_long_functions() {
        let mut lines = vec!["unrelated()"; 500];
        lines[493] = "reject(quota)";
        let (lo, hi) = gap(&lines, &[5, 502], 5, &intent()).unwrap();
        assert!(hi - lo <= WINDOW && hi <= 497 && (lo..hi).contains(&493));
    }
}
