//! Infer weak aliases from the current shortlist only. Never fetch a file,
//! change eligibility, or feed learned terms back into the observations.
use super::super::{retrieval, term_mask, FULL_BYTES};
use super::{tokens, Candidate, Intent};
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

// Track independent witnesses without storing a list per (alias, term).
// Copies of a doc, literal, signature, or wrapper cannot establish an alias.
#[derive(Default)]
struct Votes<'a> {
    count: usize,
    first: Option<(&'a Path, &'a str, &'a str)>,
    files: bool,
    names: bool,
    contexts: bool,
}

impl<'a> Votes<'a> {
    fn add(&mut self, d: &'a Candidate, context: &'a str) {
        let (path, name, text) = *self.first.get_or_insert((&d.path, &d.name, context));
        self.count += 1;
        self.files |= path != d.path.as_path();
        self.names |= name != d.name;
        self.contexts |= text != context;
    }
}

// Only an unambiguous local call on a decision line can transfer an exact
// name term from a caller. Use the AST call sites, never a textual call match.
fn decision_hints<'a>(docs: &'a [Candidate], q: &Intent) -> HashMap<usize, Vec<(u16, &'a str)>> {
    let mut hints = HashMap::<usize, Vec<_>>::new();
    let mut targets = HashMap::new();
    for (i, d) in docs
        .iter()
        .enumerate()
        .filter(|(_, d)| !d.test && !d.ambiguous)
    {
        targets.insert((d.path.as_path(), d.owner.as_str(), d.name.as_str()), i);
    }
    for d in docs
        .iter()
        .filter(|d| d.eligible && !d.test && !d.ambiguous && (1..=8).contains(&d.calls.len()))
    {
        let mask = term_mask(&d.name, &q.terms);
        if mask == 0 {
            continue;
        }
        let lines: Vec<_> = d.code.lines().collect();
        for (callee, member, row) in &d.calls {
            let owner = if *member || d.implicit_receiver() {
                &d.owner[..]
            } else {
                ""
            };
            let Some(&i) = targets.get(&(d.path.as_path(), owner, callee.as_str())) else {
                continue;
            };
            if d.name == *callee
                || *member && d.owner.is_empty()
                || d.calls
                    .iter()
                    .filter(|(_, _, offset)| row == offset)
                    .count()
                    != 1
                || !lines.get(*row).is_some_and(|line| {
                    let code = line.trim_start();
                    ["return ", "if ", "if(", "unless ", "guard "]
                        .iter()
                        .any(|s| code.starts_with(s))
                })
            {
                continue;
            }
            hints.entry(i).or_default().push((mask, d.name.as_str()));
        }
    }
    hints
}

// One vote per concept per definition, regardless of repetitions across
// fields. Only small functions contribute literals. Ignore prose in comments.
fn contexts<'a>(d: &'a Candidate, q: &Intent, hints: &[(u16, &'a str)]) -> [Option<&'a str>; 16] {
    static LITERAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r##"//|/\*|#|"([^"\\\n]{3,160})"|'([^'\\\n]{3,160})'"##).unwrap()
    });
    let mut proof = [None; 16];
    let mut seen = term_mask(&d.name, &q.terms);
    let mut observe = |mask: u16, text: &'a str| {
        let mut new = mask & !seen;
        seen |= mask;
        while new != 0 {
            proof[new.trailing_zeros() as usize] = Some(text);
            new &= new - 1;
        }
    };
    if d.documented && (d.eligible || !q.question) {
        observe(d.doc_mask, d.doc.trim());
    }
    if d.eligible && q.question {
        if let Some((_, args)) = d.signature.split_once('(') {
            if args.len() <= 1024 {
                observe(term_mask(args, &q.terms), args.trim());
            }
        }
        if d.code.len() <= FULL_BYTES {
            let body = d.code.strip_prefix(&d.signature).unwrap_or_default();
            for line in body
                .lines()
                .filter(|s| s.contains(['\'', '"']) && !s.trim_start().starts_with('*'))
            {
                for literal in LITERAL.find_iter(line) {
                    let quoted = literal.as_str();
                    if !quoted.starts_with(['\'', '"']) {
                        break;
                    }
                    let value = &quoted[1..quoted.len() - 1];
                    observe(term_mask(value, &q.terms), value);
                }
            }
        }
    }
    for &(mask, caller) in hints {
        observe(mask, caller);
    }
    proof
}

pub(super) fn learn(docs: &[Candidate], q: &Intent) -> HashMap<String, usize> {
    let mut aliases = retrieval::vocabulary(docs, q);
    if q.identifier.is_some() || docs.len() < 2 {
        return aliases;
    }
    let hints = if q.question {
        decision_hints(docs, q)
    } else {
        HashMap::new()
    };
    let mut df = HashMap::new();
    let mut mentions = [0usize; 16];
    let mut votes = HashMap::<(String, usize), Votes>::new();
    let mut files = HashSet::new();
    let mut n: usize = 0;
    for (i, d) in docs.iter().enumerate() {
        if d.test || d.ambiguous || d.name.len() > 128 || !q.question && !d.documented {
            continue;
        }
        files.insert(&d.path);
        n += 1;
        let proof = contexts(d, q, hints.get(&i).map_or(&[], Vec::as_slice));
        for (j, context) in proof.iter().enumerate() {
            mentions[j] += usize::from(context.is_some());
        }
        let parts: HashSet<_> = tokens(&d.name)
            .into_iter()
            .filter(|w| w.len() >= 3 && !q.terms.contains(w) && !q.related.contains_key(w))
            .collect();
        for part in parts {
            *df.entry(part.clone()).or_insert(0usize) += 1;
            for (j, context) in proof.iter().enumerate() {
                if let Some(text) = context {
                    votes.entry((part.clone(), j)).or_default().add(d, text);
                }
            }
        }
    }
    // A high rank in a long tail of unique identifiers alone does not
    // establish boilerplate. Require substantial prevalence in the sample.
    let mut counts: Vec<_> = df.values().copied().collect();
    counts.sort_unstable_by(|a, b| b.cmp(a));
    let common = counts
        .get(counts.len() / 20)
        .copied()
        .unwrap_or(0)
        .max(4)
        .max(n.div_ceil(4));
    let mut masks = HashMap::<String, u16>::new();
    for ((part, j), v) in votes {
        let freq = df[&part];
        if !v.names || !v.contexts || files.len() > 1 && !v.files || freq >= common {
            continue;
        }
        // Compare smoothed conditional and background probabilities directly
        // (PMI >= log(1.5)). Also require at least half the symbols bearing
        // this component to support the same concept.
        let reliable = if q.question {
            2 * v.count >= freq && 2 * (v.count + 1) * (n + 2) >= 3 * (freq + 2) * (mentions[j] + 1)
        } else {
            // Short keyword searches retain the documented-symbol rule:
            // strict majority in both directions, with no body or call hints.
            2 * v.count > freq && 2 * v.count > mentions[j]
        };
        if reliable {
            *masks.entry(part).or_default() |= 1 << j;
        }
    }
    for (part, mut mask) in masks {
        if let Some(j) = aliases.remove(&part) {
            mask |= 1 << j;
        }
        if mask.count_ones() == 1 {
            aliases.insert(part, mask.trailing_zeros() as usize);
        }
    }
    aliases
}

// A lowercase API may fuse a full term with an initialism. Accept the
// boundary only when the body spells the same identifier with a case break.
// Never generalize the short suffix to other symbols.
pub(super) fn compact_name(d: &mut Candidate, q: &Intent) {
    if d.name_len != 1
        || d.name_hits > 0.
        || !d.name.is_ascii()
        || !(6..=48).contains(&d.name.len())
        || d.code.len() > FULL_BYTES
    {
        return;
    }
    let raw = d.name.to_ascii_lowercase();
    let mut found = None;
    for (i, term) in q.terms.iter().enumerate() {
        let Some(tail) = raw.strip_prefix(term) else {
            continue;
        };
        if term.len() < 4
            || !(2..=3).contains(&tail.len())
            || q.terms.iter().any(|t| t == tail)
            || q.related.contains_key(tail)
        {
            continue;
        }
        for (start, phrase) in q.terms.windows(tail.len()).enumerate() {
            let range = start..start + tail.len();
            if range.contains(&i)
                || !phrase.iter().zip(tail.bytes()).all(|(t, initial)| {
                    t.len() >= 3 && initial.is_ascii_alphabetic() && t.as_bytes()[0] == initial
                })
            {
                continue;
            }
            if found.replace((i, range)).is_some() {
                return;
            }
        }
    }
    let Some((i, phrase)) = found else { return };
    if !d
        .frequency
        .iter()
        .enumerate()
        .any(|(j, &tf)| tf > 0. && j != i && !phrase.contains(&j))
    {
        return;
    }
    let body = d.code.strip_prefix(&d.signature).unwrap_or_default();
    let (head, suffix) = raw.split_at(q.terms[i].len());
    if body
        .split(|c: char| !c.is_alphanumeric())
        .any(|token| token.eq_ignore_ascii_case(&raw) && tokens(token) == [head, suffix])
    {
        // The expanded words are still absent from the source. Keep this
        // a name bonus so rare inferred words get no IDF or coverage credit.
        d.name_hits += 0.75 + 0.35 * phrase.len() as f64;
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{candidates_in_source, term};
    use super::*;
    use crate::search::early_ranker::{EarlyRankResult, FileMatchInfo};
    use std::path::PathBuf;

    fn intent(terms: &str) -> Intent {
        Intent {
            terms: terms.split_whitespace().map(term).collect(),
            related: HashMap::new(),
            identifier: None,
            forced: false,
            question: true,
            plain_name: false,
            actions: HashSet::new(),
        }
    }

    fn parse(file: &str, source: &str, q: &Intent) -> Vec<Candidate> {
        let path = PathBuf::from(file);
        let n = source.lines().count();
        let result = EarlyRankResult {
            match_info: FileMatchInfo {
                path: path.clone(),
                content_matches: HashMap::from([(0, (1..=n).collect())]),
                filename_matched_terms: HashSet::new(),
                estimated_lines: n,
            },
            path,
            score: 1.,
        };
        candidates_in_source(&result, source, q, false)
    }

    #[test]
    fn rare_error_alias_is_weak_and_boilerplate_is_ignored() {
        let q = intent("apply timeout budget");
        let mut src = String::from("fn take_quota() { panic!(\"budget exceeded\"); }\n");
        for i in 0..30 {
            src.push_str(&format!(
                "// timeout for task {i}\nfn handle_task{i}() {{}}\n"
            ));
        }
        let mut docs = parse("client.rs", &src, &q);
        docs.extend(parse(
            "service.js",
            r#"
            function applyReleaseQuota() { throw Error("expired budget"); }
            function applyQuota() { return 1; }
        "#,
            &q,
        ));
        let vocab = learn(&docs, &q);
        assert_eq!(vocab.get(&term("quota")), Some(&2));
        assert!(!vocab.contains_key(&term("handle")));
        docs.reverse();
        assert_eq!(learn(&docs, &q), vocab);
        super::super::enrich(&mut docs, &q, &[Path::new(".").to_owned()], false);
        let applied = docs.iter().find(|d| d.name == "applyQuota").unwrap();
        assert!((applied.name_hits - 1.35).abs() < 1e-6);
        let direct = docs.iter().find(|d| d.name == "applyReleaseQuota").unwrap();
        // Its error already covers the query term. No inferred bonus.
        assert_eq!(direct.name_hits, 1.);
    }

    #[test]
    fn a_sparse_gloss_survives_a_long_tail_of_unique_names() {
        let q = intent("budget timeout");
        let mut src = (0..26)
            .map(|i| format!("fn filler_{i}() {{}}\n"))
            .collect::<String>();
        src.push_str("fn reserve_quota() { log(\"request budget\"); }\nfn reset_quota() { log(\"daily budget\"); }\nfn spend_quota() { log(\"empty budget\"); }\nfn show_quota() { log(\"total budget\"); }");
        assert_eq!(
            learn(&parse("service.rs", &src, &q), &q).get(&term("quota")),
            Some(&0)
        );
    }

    #[test]
    fn repeated_or_ambiguous_proofs_do_not_vote() {
        let q = intent("budget timeout");
        for literals in [
            ("budget", "budget"),
            ("budget timeout", "timeout budget"),
            ("budget budget budget", "missing"),
        ] {
            let src = format!(
                r#"
                fn load_quota() {{ log("{}"); }}
                fn drop_quota() {{ log("{}"); }}
                fn read() {{}}
                fn write() {{}}
                fn delete() {{}}
            "#,
                literals.0, literals.1
            );
            let docs = parse("service.rs", &src, &q);
            assert_eq!(docs.len(), 5);
            assert!(!learn(&docs, &q).contains_key(&term("quota")));
        }
    }

    #[test]
    fn signature_evidence_requires_independent_files_in_a_larger_pool() {
        let mut q = intent("budget read");
        let mut docs = parse(
            "main.py",
            r#"
def fill_quota(budget_remaining): pass
def drop_quota(max_budget): pass
def add(): pass
def erase(): pass
def flush(): pass
"#,
            &q,
        );
        assert_eq!(learn(&docs, &q).get(&term("quota")), Some(&0));
        docs.extend(parse("peer.py", "def other(): pass", &q));
        assert!(!learn(&docs, &q).contains_key(&term("quota")));
        docs.extend(parse("extra.py", "def store_quota(old_budget): pass", &q));
        assert_eq!(learn(&docs, &q).get(&term("quota")), Some(&0));
        q.identifier = Some("store_quota".into());
        assert!(learn(&docs, &q).is_empty());
    }

    #[test]
    fn only_local_decision_calls_transfer_terms() {
        let q = intent("budget verify");
        let source = r#"
def open_window(): return True
def close_window(): return False
def budget_start():
    return open_window()
def budget_end():
    return close_window()
def other(): pass
"#;
        let docs = parse("guards.py", source, &q);
        assert_eq!(learn(&docs, &q).get(&term("window")), Some(&0));
        for replaced in ["value = ", "return remote.", "pass # return "] {
            let code = source.replace("    return ", &format!("    {replaced}"));
            let docs = parse("indirect.py", &code, &q);
            assert!(!learn(&docs, &q).contains_key(&term("window")));
        }
    }

    #[test]
    fn fused_initials_require_unique_phrase_boundary_and_extra_match() {
        for (query, body, expected) in [
            ("mesh cluster address key", "meshCA(key)", true),
            ("mesh cluster address key", "meshca(key)", false),
            ("mesh cluster address", "meshCA(key)", false),
            (
                "mesh cluster address client access key",
                "meshCA(key)",
                false,
            ),
        ] {
            let q = intent(query);
            let src = format!("fn meshca(key: usize) -> bool {{ {body} }}");
            let mut docs = parse("mesh.rs", &src, &q);
            let frequency = docs[0].frequency.clone();
            compact_name(&mut docs[0], &q);
            assert_eq!(docs[0].name_hits > 1., expected, "{query} / {body}");
            assert_eq!(docs[0].frequency, frequency);
        }
    }
}
