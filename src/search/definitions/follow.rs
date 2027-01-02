//! Private native-agent handoff. A previous ranking can prioritize a location,
//! never admit a file. Only open current search hits, using their current paths.
use super::Candidate;
use crate::models::{ContextRole, SearchResult};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_SPANS: usize = 512;
const MAX_FILE: u64 = 2 * 1024 * 1024;

pub(super) fn fingerprint(source: &str) -> Option<blake3::Hash> {
    (source.len() <= MAX_FILE as usize
        && std::env::var_os("PROBE_CAPTURE_SPANS").is_some_and(|v| v == "1"))
    .then(|| blake3::hash(source.as_bytes()))
}

pub(super) fn emit(docs: &[Candidate]) {
    let mut ids = HashMap::new();
    let mut files = Vec::new();
    let mut spans = Vec::new();
    for d in docs.iter().take(MAX_SPANS) {
        let Some(hash) = d.fingerprint else { continue };
        // Only plain identifiers can use this handoff. A qualified C++
        // name or Ruby predicate would otherwise match a shorter prefix at
        // the same byte column. Property keys carry a synthetic leading dot.
        if !plain_name(d.name.strip_prefix('.').unwrap_or(&d.name)) {
            continue;
        }
        let Some(path) = d.path.to_str() else {
            continue;
        };
        let id = *ids.entry(path).or_insert_with(|| {
            files.push((path, hash.to_hex().to_string()));
            files.len() - 1
        });
        spans.push((id, d.lines.0, d.lines.1, d.name_row + 1, d.name_column));
    }
    if !spans.is_empty() {
        if let Ok(data) = serde_json::to_string(&(files, spans)) {
            if data.len() <= 16384 {
                eprintln!("PROBE_CANDIDATES {data}");
            }
        }
    }
}

type Span = (usize, usize, usize);
type Ranked = (usize, usize, usize, usize, usize);
type Plan = (Vec<(PathBuf, String)>, Vec<Ranked>, Vec<Span>);

pub(in crate::search) fn lookup(
    root: &Path,
    files: &HashSet<PathBuf>,
    symbol: &str,
    limit: Option<usize>,
) -> Option<SearchResult> {
    let data = std::env::var("PROBE_FOLLOW_SPANS").ok()?;
    if data.len() > 24576 || !plain_name(symbol) {
        return None;
    }
    let mut hit = find(root, files, symbol, serde_json::from_str(&data).ok()?)?;
    if let Some(cap) = limit {
        // A prefix cut can drop the requested occurrence entirely. Narrow
        // around that occurrence before handing off to the outline renderer.
        let row = *hit.matched_lines.as_ref()?.first()?;
        while crate::search::search_tokens::count_block_tokens(&hit.code) > cap {
            let (a, b) = hit.lines;
            if a == b {
                return None;
            }
            let size = (b - a).div_ceil(2);
            let lo = a.max(row.saturating_sub(size / 3)).min(b + 1 - size);
            hit.code = hit
                .code
                .lines()
                .skip(lo - a)
                .take(size)
                .collect::<Vec<_>>()
                .join("\n");
            hit.lines = (lo, lo + size - 1);
            hit.context_role = Some(ContextRole::CandidateOutline);
        }
    }
    // This is already a bounded excerpt with verified source coordinates.
    // Leaving matched_lines set asks the renderer to compact it a second time.
    hit.matched_lines = None;
    // A literal marker in a string must not be mistaken for a formatting
    // directive and shift every subsequent source coordinate.
    if hit.context_role == Some(ContextRole::CandidateOutline)
        && crate::search::search_output::prepared_lines(&hit).any(|(line, _)| line.is_none())
    {
        return None;
    }
    Some(hit)
}

fn plain_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 256 && name.chars().all(identifier)
}

fn identifier(c: char) -> bool {
    c == '_' || c == '$' || c.is_alphanumeric()
}

/// A verified suffix follow-up uses exact search to preserve punctuation.
/// Its raw matches also include case variants and identifier substrings.
/// A header hint can nominate a file for parsing. Only an AST-backed
/// declaration that fits the requested budget can change the response.
pub(in crate::search) struct Literal {
    header: regex::Regex,
    hits: HashSet<PathBuf>,
    cap: Option<usize>,
    bytes: Option<usize>,
    token: regex::Regex,
}

impl Literal {
    pub(in crate::search) fn new(
        name: &str,
        cap: Option<usize>,
        bytes: Option<usize>,
    ) -> Option<Self> {
        let stem = name.strip_suffix(['?', '!'])?;
        if name.chars().count() > 128
            || !stem.starts_with(|c: char| c.is_alphabetic() || matches!(c, '_' | '$'))
            || !stem.chars().all(identifier)
        {
            return None;
        }
        let escaped = regex::escape(name);
        Some(Self {
            hits: HashSet::new(),
            cap,
            bytes,
            header: regex::Regex::new(&format!(
                r"^[ \t]*def[ \t]+(?:(?:[\w:]+|\([^;\r\n]*\))(?:\.|::))?{escaped}(?:$|[\s(#;])"
            ))
            .ok()?,
            token: regex::Regex::new(&format!(r"(?:^|[^\w$]){escaped}(?:$|[^\w$])")).ok()?,
        })
    }

    pub(in crate::search) fn header(&self) -> &regex::Regex {
        &self.header
    }

    // Strip the scan-only tag before the query sees the matches.
    pub(in crate::search) fn collect(
        &mut self,
        files: &mut crate::search::search_runner::FileMatches,
        marker: usize,
    ) {
        files.retain(|file, matches| {
            if matches.remove(&marker).is_some() {
                self.hits.insert(file.clone());
            }
            !matches.is_empty()
        });
    }

    pub(in crate::search) fn is_empty(&self) -> bool {
        self.hits.is_empty()
    }

    pub(in crate::search) fn additional<'a>(
        &'a self,
        tail: &'a [super::EarlyRankResult],
    ) -> impl Iterator<Item = &'a super::EarlyRankResult> {
        // Bound extra parsing even when a common name has many owners.
        const MAX_EXTRA_FILES: usize = 2;
        tail.iter()
            .filter(|r| self.hits.contains(&r.path))
            .take(MAX_EXTRA_FILES)
    }

    // The exact limiter stops on an oversized first block without a compact retry.
    pub(in crate::search) fn fits(&self, r: &SearchResult) -> bool {
        matches!(r.node_type.as_str(), "method" | "singleton_method")
            && self.header.is_match(&r.code)
            && self.bytes.is_none_or(|n| r.code.len() <= n)
            && !self.cap.is_some_and(|n| {
                r.code.len() > n && crate::search::search_tokens::count_block_tokens(&r.code) > n
            })
    }

    pub(in crate::search) fn order(&self, results: &mut Vec<SearchResult>) {
        if !results.iter().any(|r| self.fits(r)) {
            return;
        }
        // Keep indirect definitions, other owners and calls, including uses
        // immediately followed by an operator.
        results.retain(|r| self.token.is_match(&r.code));
        results.sort_by_cached_key(|r| (!self.fits(r), r.node_type.contains("comment")));
        for (i, r) in results.iter_mut().enumerate() {
            r.rank = Some(i + 1);
        }
    }
}

struct Source {
    text: String,
    starts: Vec<usize>,
}

impl Source {
    fn read(path: &Path, hash: &str, remaining: &mut u64) -> Option<Self> {
        let info = path.symlink_metadata().ok()?;
        if !info.is_file() || info.len() > MAX_FILE || path.canonicalize().ok()?.as_path() != path {
            return None;
        }
        *remaining = remaining.checked_sub(info.len())?;
        let mut text = String::new();
        std::fs::File::open(path)
            .ok()?
            .take(info.len() + 1)
            .read_to_string(&mut text)
            .ok()?;
        if text.len() as u64 != info.len()
            || blake3::hash(text.as_bytes()).to_hex().as_str() != hash
        {
            return None;
        }
        let mut starts = vec![0];
        for (i, _) in text.match_indices('\n') {
            if starts.len() >= 65_536 {
                return None;
            }
            starts.push(i + 1);
        }
        if starts.last() != Some(&text.len()) {
            starts.push(text.len())
        }
        Some(Self { text, starts })
    }
    fn slice(&self, start: usize, end: usize) -> Option<&str> {
        self.text
            .get(*self.starts.get(start.checked_sub(1)?)?..*self.starts.get(end)?)
    }
}

fn find(
    root: &Path,
    files: &HashSet<PathBuf>,
    symbol: &str,
    (paths, spans, seen): Plan,
) -> Option<SearchResult> {
    if spans.len() > MAX_SPANS || paths.len() > 64 || seen.len() > 1024 {
        return None;
    }
    let mut remaining = 8 * 1024 * 1024u64;
    let mut sources = HashMap::new();
    for (id, start, end, name_row, name_col) in spans {
        let (file, hash) = paths.get(id)?;
        let Some(path) = files.get(file) else {
            continue;
        };
        if !path.starts_with(root) || start == 0 || end < start {
            continue;
        }
        if !(start..=end).contains(&name_row)
            || seen
                .iter()
                .any(|&(i, a, b)| i == id && a <= name_row && name_row <= b)
        {
            continue;
        }
        let Some(source) = sources
            .entry(id)
            .or_insert_with(|| Source::read(path, hash, &mut remaining))
        else {
            continue;
        };
        // A prior candidate replaces the whole new lookup. Only reuse it
        // for its own declared name, never a receiver, argument or body use.
        // Tree-sitter columns count bytes, including on multiline headers.
        let row = name_row;
        let Some(line) = source.slice(row, row) else {
            continue;
        };
        let Some((before, name)) = line.split_at_checked(name_col) else {
            continue;
        };
        let Some(after) = name.strip_prefix(symbol) else {
            continue;
        };
        if before.chars().next_back().is_some_and(identifier)
            || after.chars().next().is_some_and(identifier)
        {
            continue;
        }
        let (lo, hi) = if end - start < 100 {
            (start, end)
        } else {
            let a = start.max(row.saturating_sub(20));
            (a, end.min(a + 99))
        };
        let code = source.slice(lo, hi)?.lines().collect::<Vec<_>>().join("\n");
        return Some(SearchResult {
            file: path.to_str()?.to_owned(),
            lines: (lo, hi),
            code,
            context_role: Some(if (lo, hi) == (start, end) {
                ContextRole::Candidate
            } else {
                ContextRole::CandidateOutline
            }),
            matched_lines: Some(vec![row]),
            ..Default::default()
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(node_type: &str, code: &str) -> SearchResult {
        SearchResult {
            node_type: node_type.into(),
            code: code.into(),
            ..Default::default()
        }
    }

    #[test]
    fn scan_hints_are_removed_before_scoring() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real.rb");
        let caller = tmp.path().join("caller.rb");
        let other = tmp.path().join("other.py");
        std::fs::write(&real, "class A\n  def ready?\n  end\nend\n").unwrap();
        std::fs::write(&caller, "user.ready?\n").unwrap();
        std::fs::write(&other, "# ready?\n").unwrap();
        let files = [real.clone(), caller, other];
        let mut searcher =
            crate::search::ripgrep_searcher::RipgrepSearcher::new(&[regex::escape("ready?")], true)
                .unwrap();
        let terms = [HashSet::from([0])];
        let baseline = searcher.search_files_parallel(&files, &terms).unwrap();
        let mut literal = Literal::new("ready?", Some(2000), None).unwrap();
        searcher.mark_headers(literal.header(), 1);
        let mut marked = searcher.search_files_parallel(&files, &terms).unwrap();
        literal.collect(&mut marked, 1);
        assert_eq!(baseline, marked);
        assert_eq!(literal.hits, HashSet::from([real]));
    }

    #[test]
    fn a_large_first_owner_does_not_hide_a_fitting_declaration() {
        let mut blocks = vec![
            block("method", "def ready?; complex_operation; end"),
            block("call", "owner.ready?"),
            block("method", "def ready?; end"),
        ];
        Literal::new("ready?", None, Some(18))
            .unwrap()
            .order(&mut blocks);
        assert_eq!(blocks[0].code, "def ready?; end");
        assert_eq!(blocks.len(), 3);
    }

    #[test]
    fn suffix_ranking_keeps_indirect_definitions_and_all_owners() {
        let mut blocks = vec![
            block("comment", "# ready?"),
            block("method", "def already?; end"),
            block("call", "alias_method :ready?, :valid?"),
            block("method", "def READY?; end"),
            block("method", "def ready?(arg); end"),
            block("call", "worker.ready?!=false"),
            block("singleton_method", "def self.ready?; end"),
            block("code", "defdelegate ready?(x), to: Worker"),
        ];
        Literal::new("ready?", Some(2000), None)
            .unwrap()
            .order(&mut blocks);
        let code: Vec<_> = blocks.iter().map(|r| r.code.as_str()).collect();
        assert_eq!(
            code,
            [
                "def ready?(arg); end",
                "def self.ready?; end",
                "alias_method :ready?, :valid?",
                "worker.ready?!=false",
                "defdelegate ready?(x), to: Worker",
                "# ready?",
            ]
        );
        assert!(blocks
            .iter()
            .enumerate()
            .all(|(i, r)| r.rank == Some(i + 1)));
    }

    #[test]
    fn suffix_ranking_requires_a_fitting_method_declaration() {
        for (node, code) in [
            ("comment", "def save!; end"),
            ("method", "def autosave!; end"),
            ("method", "def save!; perform_a_long_operation; end"),
        ] {
            let mut blocks = vec![block("call", "save!"), block(node, code)];
            Literal::new("save!", Some(2), None)
                .unwrap()
                .order(&mut blocks);
            assert_eq!(blocks.len(), 2);
            assert_eq!(blocks[0].code, "save!");
            assert!(blocks.iter().all(|r| r.rank.is_none()));
        }
    }

    fn fixture(text: &str) -> (tempfile::TempDir, PathBuf, HashSet<PathBuf>, Plan) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let path = root.join("delivery.rs");
        std::fs::write(&path, text).unwrap();
        let hash = blake3::hash(text.as_bytes()).to_hex().to_string();
        (
            tmp,
            root,
            HashSet::from([path.clone()]),
            (
                vec![(path, hash)],
                vec![(0, 1, 3, 1, 3), (0, 4, 5, 4, 3)],
                vec![],
            ),
        )
    }
    #[test]
    fn a_partial_name_cannot_enter_the_ranked_handoff() {
        assert!(plain_name("enqueue"));
        assert!(plain_name("$café_2"));
        for name in ["Worker::enqueue", "ready?", "save!", "load-item", ""] {
            assert!(!plain_name(name));
        }
    }

    #[test]
    fn a_ranked_call_cannot_replace_a_new_search_for_a_seen_declaration() {
        let (_dir, root, files, mut plan) =
            fixture("fn start(){\r\n reply();\r\n}\r\nfn reply(){\r\n}");
        let result = find(&root, &files, "reply", plan.clone()).unwrap();
        assert_eq!(result.lines, (4, 5));
        assert_eq!(result.code, "fn reply(){\n}");
        assert_eq!(result.context_role, Some(ContextRole::Candidate));
        plan.2.push((0, 4, 4));
        assert!(find(&root, &files, "reply", plan).is_none());
    }

    #[test]
    fn require_current_scope_current_bytes_and_whole_identifier() {
        let (_dir, root, files, plan) = fixture("fn notify_user() {\nstart\n}\nfn notify() {\n}");
        assert!(find(&root, &files, "notify_user", plan.clone()).is_some());
        assert!(find(&root, &files, "notify_us", plan.clone()).is_none());
        assert!(find(&root, &files, "user", plan.clone()).is_none());
        assert!(find(&root, &HashSet::new(), "notify_user", plan.clone()).is_none());
        assert!(find(&root.join("other"), &files, "notify_user", plan.clone()).is_none());
        std::fs::write(
            &plan.0[0].0,
            "fn notify_user() {\nother\n}\nfn notify() {\n}",
        )
        .unwrap();
        assert!(find(&root, &files, "notify_user", plan).is_none());
    }
    #[test]
    fn a_receiver_does_not_declare_the_requested_name() {
        let (_dir, root, files, mut plan) = fixture("func (x *Worker) enqueue() {\n return\n}");
        plan.1 = vec![(0, 1, 3, 1, "func (x *Worker) ".len())];
        assert!(find(&root, &files, "Worker", plan.clone()).is_none());
        assert!(find(&root, &files, "enqueue", plan).is_some());
    }

    #[test]
    fn an_argument_does_not_hide_a_later_declaration() {
        let (_dir, root, files, mut plan) =
            fixture("fn other(reply: i32){\n use_it(reply);\n}\nfn reply(){\n}");
        assert_eq!(
            find(&root, &files, "reply", plan.clone()).unwrap().lines,
            (4, 5)
        );
        plan.1.truncate(1);
        assert!(find(&root, &files, "reply", plan).is_none());
    }
    #[test]
    fn use_the_declaration_byte_column_even_on_a_later_line() {
        let (_dir, root, files, mut plan) =
            fixture("/* reply */\n/* café */ fn reply() {\n  finish();\n}");
        plan.1 = vec![(0, 1, 4, 2, "/* café */ fn ".len())];
        let hit = find(&root, &files, "reply", plan.clone()).unwrap();
        assert_eq!(hit.matched_lines, Some(vec![2]));
        assert!(find(&root, &files, "finish", plan.clone()).is_none());
        for col in [7, usize::MAX] {
            plan.1[0].4 = col;
            assert!(find(&root, &files, "reply", plan.clone()).is_none());
        }
    }

    #[test]
    fn late_identifier_keeps_context_and_actual_line_numbers() {
        let (_dir, root, files, mut plan) =
            fixture(&("item\n".repeat(179) + "finish()\n" + &"tail\n".repeat(30)));
        plan.1 = vec![(0, 1, 210, 180, 0)];
        let hit = find(&root, &files, "finish", plan).unwrap();
        assert_eq!(hit.lines, (160, 210));
        assert_eq!(hit.context_role, Some(ContextRole::CandidateOutline));
        assert_eq!(hit.code.lines().nth(20), Some("finish()"));
        assert_eq!(hit.matched_lines, Some(vec![180]));
    }
}
