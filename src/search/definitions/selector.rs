//! Compare evidence from all proposal sources against what is actually visible.
//! Edges are local to this query. Never promote a spelling match to a call.
use super::super::search_output::{compact_support, prepared_lines, record_omitted_decision};
use super::*;
pub(super) mod connected;

// A local match, state assignment or possible caller has independent
// evidential value. Only an actual call_site can add a resolved edge.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Origin {
    Local,
    Related,
    Lexical,
}

struct View {
    hit: SearchResult,
    terms: u16,
    tokens: usize,
    sliced: bool,
}

impl View {
    fn new(hit: SearchResult, intent: &Intent, sliced: bool) -> Self {
        let terms = prepared_lines(&hit)
            .filter(|(row, s)| {
                row.is_some()
                    && !["//", "#", "/*", "* "]
                        .iter()
                        .any(|p| s.trim_start().starts_with(p))
            })
            .fold(0, |bits, (_, line)| bits | coverage::coverage(line, intent));
        Self {
            terms,
            tokens: count_block_tokens(&hit.code),
            hit,
            sliced,
        }
    }
}

// Keep the bindings and coordinates of the original declaration. Never
// reparse a prepared excerpt or compact a signature into another signature.
fn views(hit: SearchResult, intent: &Intent, tight: bool) -> Vec<View> {
    let mut choices = Vec::new();
    if let Some(focused) = slice_hit(&hit, intent, tight) {
        choices.push(View::new(focused, intent, true));
    }
    choices.push(View::new(hit, intent, false));
    choices
}

pub(super) fn slice_hit(hit: &SearchResult, intent: &Intent, tight: bool) -> Option<SearchResult> {
    slice_preserving(hit, intent, tight, &[])
}

pub(super) fn slice_preserving(
    hit: &SearchResult,
    intent: &Intent,
    tight: bool,
    required: &[usize],
) -> Option<SearchResult> {
    let height = hit.lines.1 - hit.lines.0 + 1;
    if hit.context_role == Some(ContextRole::Support)
        && (height > FULL_LINES || tight && height > 6)
        && height == hit.code.lines().count()
        // Only a complete renderer marker represents a gap. A string
        // literal or a comment containing the same words is still source.
        && prepared_lines(hit).all(|(line, _)| line.is_some())
        && graph::callable(hit)
    {
        let mut focused = hit.clone();
        focused.context_role = Some(ContextRole::Focused);
        let slice = slicing::Slice::for_body(Path::new(&hit.file), hit.lines, &hit.code, intent);
        focused.matched_lines = Some(code_anchors(
            &hit.code,
            1,
            intent,
            if tight { 2 } else { 4 },
            slice.as_ref(),
        ));
        if !required.is_empty() {
            let anchors = focused.matched_lines.as_mut()?;
            anchors.extend(required.iter().map(|row| row - hit.lines.0));
            anchors.sort_unstable();
            anchors.dedup();
        }
        let code = compact_support(&focused, true);
        if code.len() < hit.code.len() {
            focused.code = code;
            if !prepared_lines(&focused).any(|(line, _)| line.is_none()) {
                return None;
            }
            focused.matched_lines = None;
            focused.context_role = hit.context_role;
            if focused.call_site.is_some() {
                record_omitted_decision(&mut focused, &hit.code, &intent.terms);
            }
            return Some(focused);
        }
    }
    None
}

// Distribute a fraction of lexical relevance along resolved edges. Two
// steps suffice for a wrapper and its delegate. Disconnected hits retain
// their independent lexical evidence.
fn propagate(prior: &[f64], edges: &[Vec<usize>]) -> Vec<f64> {
    let mut rank = prior.to_vec();
    for _ in 0..2 {
        let mut next = prior.to_vec();
        for (i, links) in edges.iter().enumerate() {
            for &j in links {
                next[j] += 0.5 * rank[i] / links.len() as f64;
            }
        }
        rank = next;
    }
    rank
}

// Before packing, compare related operations across the lexical shortlist.
// A secondary implementation may explain another strong candidate even if
// neither has made it into the response yet. Restrict already selected callers
// to their shown statements. Re-evaluate after compaction changes that set.
#[derive(Default)]
pub(super) struct Collective<'a> {
    bonuses: HashMap<(&'a Path, usize), f64>,
}

impl<'a> Collective<'a> {
    pub(super) fn new(
        docs: &'a [Candidate],
        out: &[SearchResult],
        visible: Option<&[usize]>,
    ) -> Self {
        let docs = &docs[..docs.len().min(96)];
        if docs.iter().all(|d| d.links.is_empty()) {
            return Self::default();
        }
        let index: HashMap<_, _> = docs
            .iter()
            .enumerate()
            .filter(|(_, d)| d.linkable)
            .map(|(i, d)| ((d.path.as_path(), d.lines.0), i))
            .collect();
        let mut edges = vec![Vec::new(); docs.len()];
        for (i, d) in docs.iter().enumerate().filter(|(_, d)| !d.links.is_empty()) {
            let shown = out
                .iter()
                .find(|h| h.lines.0 == d.lines.0 && Path::new(&h.file) == d.path.as_path());
            for (path, line, offset) in &d.links {
                let Some(&j) = index.get(&(path.as_path(), *line)) else {
                    continue;
                };
                if i == j
                    || edges[i].contains(&j)
                    || i == 0 && visible.is_some_and(|rows| !rows.contains(offset))
                    || shown.is_some_and(|h| {
                        h.context_role == Some(ContextRole::Alternative)
                            || !prepared_lines(h).any(|(n, _)| n == Some(d.lines.0 + offset))
                    })
                {
                    continue;
                }
                edges[i].push(j);
                edges[j].push(i);
            }
        }
        let top = docs[0].score.max(0.01);
        let prior: Vec<_> = docs.iter().map(|d| (d.score / top).clamp(0., 1.)).collect();
        let rank = propagate(&prior, &edges);
        // Use connectivity to break close contests only. Scale the propagated
        // vote down before capping it at 8% of independent relevance, so that
        // even a widely called utility cannot overtake a stronger subject.
        let bonuses = index
            .into_iter()
            .filter(|(_, i)| *i != 0 && !edges[*i].is_empty())
            .map(|(key, i)| (key, (0.125 * (rank[i] - prior[i])).min(prior[i] * 0.08)))
            .collect();
        Self { bonuses }
    }

    pub(super) fn bonus(&self, d: &Candidate) -> f64 {
        self.bonuses
            .get(&(d.path.as_path(), d.lines.0))
            .copied()
            .unwrap_or_default()
    }
}

pub(super) fn pack(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
    primary: u16,
    visible: Option<&[usize]>,
    origins: &[Origin],
) {
    debug_assert_eq!(out.len(), origins.len());
    if out.len() < 2 {
        return;
    }
    let mut edges = vec![Vec::new(); out.len()];
    let mut prior = vec![1.0];
    let mut named = vec![false];
    let selected: Vec<_> = out
        .iter()
        .map(|hit| {
            docs.iter()
                .find(|d| d.lines.0 == hit.lines.0 && d.path.as_path() == Path::new(&hit.file))
        })
        .collect();
    let mut names = HashSet::new();
    for (j, doc) in selected
        .iter()
        .enumerate()
        .filter(|(i, _)| origins[*i] != Origin::Lexical)
    {
        if let Some(doc) = doc {
            if doc.calls.is_empty() {
                continue;
            }
            let shown: HashSet<_> = prepared_lines(&out[j]).filter_map(|(n, _)| n).collect();
            for (name, _, offset) in &doc.calls {
                // A recursive reference cannot corroborate its own definition.
                if name.len() >= 5
                    && name != &doc.name
                    && name != &doc.owner
                    && (j != 0 || visible.is_none_or(|rows| rows.contains(offset)))
                    && shown.contains(&(doc.lines.0 + offset))
                {
                    names.insert(name.as_str());
                }
            }
        }
    }
    let mut weights = vec![1.; intent.terms.len()];
    let sample = docs.iter().take(96);
    for (i, weight) in weights.iter_mut().enumerate() {
        let freq = sample.clone().filter(|d| d.frequency[i] > 0.).count();
        *weight += ((1. + sample.len() as f64) / (1. + freq as f64)).ln();
    }
    let value = |bits: u16| {
        weights
            .iter()
            .enumerate()
            .filter(|(i, _)| bits & (1 << i) != 0)
            .map(|(_, w)| *w)
            .sum::<f64>()
    };
    for (i, hit) in out.iter().enumerate().skip(1) {
        let score = selected[i]
            .map(|d| d.score)
            .or(hit.score)
            .unwrap_or_default()
            / docs[0].score.max(0.01);
        named.push(
            selected[i].is_some_and(|d| {
                names.contains(d.name.as_str()) || names.contains(d.owner.as_str())
            }),
        );
        prior.push(score.clamp(0., 1.));
        if let Some(site) = &hit.call_site {
            if let Some(j) = out.iter().position(|p| {
                p.file == site.file
                    && (p.lines.0..=p.lines.1).contains(&site.line)
                    && (p.lines.0 != out[0].lines.0
                        || p.file != out[0].file
                        || visible.is_none_or(|rows| rows.contains(&(site.line - p.lines.0))))
                    && prepared_lines(p).any(|(n, _)| n == Some(site.line))
            }) {
                if i == j || edges[i].contains(&j) {
                    continue;
                }
                edges[i].push(j);
                edges[j].push(i);
            }
        }
    }
    let rank = propagate(&prior, &edges);
    let collective = Collective::new(docs, out, visible);
    // Both passes may have seen the same edge. Use the stronger evidence
    // once, without treating a ranking hint as a rendered call site.
    let relevance: Vec<_> = selected
        .iter()
        .enumerate()
        .map(|(i, d)| rank[i].max(prior[i] + d.map_or(0., |doc| collective.bonus(doc))))
        .collect();
    let rich_primary = edges[0].len() >= 3;

    let mut used = vec![false; out.len()];
    let mut admitted = used.clone();
    admitted[0] = true;
    used[0] = true;
    let mut covered = primary;
    let mut tokens = options
        .max_tokens
        .unwrap_or(usize::MAX)
        .saturating_sub(count_block_tokens(&out[0].code));
    let mut bytes = options
        .max_bytes
        .unwrap_or(usize::MAX)
        .saturating_sub(out[0].code.len());
    let page = || {
        out.iter()
            .skip(1)
            .take(options.max_results.unwrap_or(usize::MAX).saturating_sub(1))
    };
    let tight = page().map(|h| h.code.len()).sum::<usize>() > bytes
        || page().map(|h| count_block_tokens(&h.code)).sum::<usize>() > tokens;
    let mut pool: Vec<_> = out
        .drain(1..)
        .map(|hit| views(hit, intent, tight))
        .collect();
    // Keep ordered overflow for the normal page preview and continuation.
    // A candidate only covers terms once its visible representation fits.
    while out.len() < options.max_results.unwrap_or(usize::MAX) {
        let mut best = None;
        for (idx, variants) in pool.iter().enumerate() {
            let i = idx + 1;
            if used[i] {
                continue;
            }
            let connected = edges[i].iter().any(|&j| admitted[j]);
            let core = origins[i] != Origin::Lexical || named[i];
            for (v, view) in variants.iter().enumerate() {
                let alternative = view.hit.context_role == Some(ContextRole::Alternative);
                let novel = view.terms & !covered;
                let size = view.hit.code.lines().count();
                let fits = view.tokens <= tokens && view.hit.code.len() <= bytes;
                // A commonly called accessor can match one incidental word.
                // Require independent agreement in the actual excerpt before
                // letting its wider neighborhood break a tie.
                let evidence = if view.terms.count_ones() >= 2 && (novel != 0 || connected) {
                    relevance[i]
                } else {
                    rank[i]
                };
                let strength = value(novel)
                    + 0.25 * value(view.terms)
                    + 2. * evidence
                    + if connected {
                        4.
                    } else if origins[i] == Origin::Local {
                        2.
                    } else if core {
                        1.
                    } else {
                        0.
                    };
                // Tiny adapters may implement the entire behavior in a
                // single expression. Longer unlinked matches need either
                // fresh information or strong independent evidence.
                if !alternative
                    && !connected
                    && !named[i]
                    && novel == 0
                    && origins[i] == Origin::Local
                    && size > 10
                    && out.len() >= 3
                {
                    continue;
                }
                if !alternative && !core && !connected {
                    if rich_primary && novel.count_ones() < 2 {
                        continue;
                    }
                    if size > 10 && novel.count_ones() < 2 && (rich_primary || rank[i] < 0.8) {
                        continue;
                    }
                    if size <= 10 && novel == 0 && view.terms.count_ones() < 2 && rank[i] < 0.5 {
                        continue;
                    }
                }
                // Keep a preference for complete implementations. Reduce
                // that premium when the excerpt preserves every query term.
                let weight = if !view.sliced {
                    1.0
                } else if view.terms.count_ones() >= 2
                    && variants
                        .iter()
                        .any(|full| !full.sliced && full.terms == view.terms)
                {
                    0.95
                } else {
                    0.87
                };
                let score = strength / (1. + view.tokens as f64 / 450.) * weight;
                let utility = (fits, score * if alternative { 0.65 } else { 1. });
                if best.is_none_or(|(_, _, s)| utility > s) {
                    best = Some((idx, v, utility));
                }
            }
        }
        let Some((idx, v, _)) = best else { break };
        let mut view = pool[idx].swap_remove(v);
        // A prepared excerpt cannot be sliced a second time. If this
        // delegate still overflows, give the final budget pass its original
        // source so it can retry with fewer anchors and record any gap.
        if view.sliced
            && view.hit.call_site.is_some()
            && (view.tokens > tokens || view.hit.code.len() > bytes)
        {
            if let Some(full) = pool[idx].pop().filter(|v| !v.sliced) {
                view = full;
            }
        }
        used[idx + 1] = true;
        if view.tokens <= tokens && view.hit.code.len() <= bytes {
            admitted[idx + 1] = true;
            tokens -= view.tokens;
            bytes -= view.hit.code.len();
            covered |= view.terms;
        }
        out.push(view.hit);
    }
    // apply_limits uses real overflow for previews. It cannot consume the
    // terms or budget of results beyond the requested page.
    if out.len() >= options.max_results.unwrap_or(usize::MAX) {
        for (i, mut variants) in pool.into_iter().enumerate() {
            if !used[i + 1] {
                if let Some(full) = variants.pop() {
                    out.push(full.hit);
                }
            }
        }
        siblings::preserve_decision(out, docs, intent, options);
    }
}

#[cfg(test)]
mod collective_tests {
    use super::*;
    use crate::search::early_ranker::FileMatchInfo;

    fn connected(files: &[(&str, &str)]) -> Vec<Candidate> {
        let dir = tempfile::tempdir().unwrap();
        let intent = Intent {
            terms: vec![term("queue")],
            related: HashMap::new(),
            identifier: None,
            forced: false,
            question: true,
            plain_name: false,
            actions: HashSet::new(),
        };
        let mut docs = Vec::new();
        let mut allowed = HashSet::new();
        for &(file, source) in files {
            let path = dir.path().join(file);
            std::fs::write(&path, source).unwrap();
            allowed.insert(path.clone());
            let rows = source.lines().count();
            let file = EarlyRankResult {
                match_info: FileMatchInfo {
                    path: path.clone(),
                    content_matches: HashMap::from([(0, (1..=rows).collect())]),
                    filename_matched_terms: HashSet::new(),
                    estimated_lines: rows,
                },
                path,
                score: 1.,
            };
            docs.extend(candidates_in_source(&file, source, &intent, false));
        }
        docs.sort_by_key(|d| d.lines.0);
        for d in &mut docs {
            d.score = 1.;
        }
        evidence::connect(&mut docs, &allowed, &intent);
        docs
    }

    #[test]
    fn omitted_call_rows_cannot_vote_and_repeated_calls_count_once() {
        let docs = connected(&[("queue.py", "def dispatch(queue):\n    send(queue)\n    send(queue)\n\ndef send(queue):\n    return queue.pop()\n")]);
        assert_eq!(docs[0].links.len(), 2);
        let bonus = |visible: &[usize]| Collective::new(&docs, &[], Some(visible)).bonus(&docs[1]);
        assert_eq!(bonus(&[0]), 0.);
        assert_eq!(bonus(&[0, 1]), 0.08);
        assert_eq!(bonus(&[0, 2]), bonus(&[0, 1, 2]));
        let excerpt = SearchResult {
            file: docs[0].path.to_string_lossy().into_owned(),
            lines: docs[0].lines,
            code: "def dispatch(queue):\n... 2 lines omitted ...".into(),
            context_role: Some(ContextRole::Support),
            ..Default::default()
        };
        assert_eq!(Collective::new(&docs, &[excerpt], None).bonus(&docs[1]), 0.);
    }

    #[test]
    fn a_rust_member_call_does_not_bind_to_a_free_function() {
        let docs = connected(&[
            (
                "run.rs",
                "fn dispatch(queue: &mut Queue) { queue.reset(); }\n",
            ),
            (
                "policy.rs",
                "pub fn reset(queue: &mut Queue) { queue.clear(); }\n",
            ),
        ]);
        let caller = docs.iter().find(|d| d.name == "dispatch").unwrap();
        assert!(caller.links.is_empty());
    }

    #[test]
    fn only_a_direct_invocation_of_a_named_export_links_typescript_files() {
        let policy = "export function decide(queue: Queue) { return queue.ready; }\n";
        let check = |body, target| {
            let source = format!("import {{ decide as choose }} from './policy';\nexport function run(queue: Queue) {{ {body} }}\n");
            let docs = connected(&[("run.ts", &source), ("policy.ts", target)]);
            docs.iter().find(|d| d.name == "run").unwrap().links.len()
        };
        assert_eq!(check("return choose(queue);", policy), 1);
        assert_eq!(check("return queue.map(choose);", policy), 0);
        assert_eq!(check("return queue.map(x => choose(x));", policy), 0);
        assert_eq!(check("return queue.choose(queue);", policy), 0);
        assert_eq!(
            check(
                "return choose(queue);",
                policy.trim_start_matches("export ")
            ),
            0
        );
        assert_eq!(
            check(
                "return choose(queue);",
                &policy.replace("export ", "export default ")
            ),
            0
        );
    }
}
