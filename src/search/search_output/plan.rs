//! Build one optional exact-lines batch from the question and the delivered
//! outline. Use the existing lexical shortlist for missing named declarations.
use super::super::{cache, definitions, SearchOptions};
use super::*;
use std::collections::{BTreeMap, BTreeSet, HashSet};
mod syntax;

const MAX_FILES: usize = 12;
const MAX_BYTES: usize = 2 * 1024 * 1024;
const MAX_ROWS: usize = 80;
const MAX_TARGETS: usize = 8;

#[derive(Default)]
pub(super) struct Request {
    pub(super) ranked: Vec<String>,
    terms: HashSet<String>,
    hints: HashSet<String>,
    invoked: HashSet<String>,
    observed: BTreeMap<String, HashMap<usize, String>>,
    menu: Vec<(String, usize, usize, f64)>,
    tests: bool,
    root: PathBuf,
    scan_root: PathBuf,
    additional_roots: Vec<(PathBuf, PathBuf)>,
    ignores: Vec<String>,
}

fn word(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$')
}

impl Request {
    pub(super) fn new(opts: &SearchOptions<'_>, roots: &[PathBuf]) -> Option<Self> {
        let ([q], Some(question)) = (opts.queries, opts.question.map(str::trim)) else {
            return None;
        };
        if opts.exact
            || opts.dry_run
            || opts.files_only
            || opts.no_merge
            || opts.lsp
            || opts.reranker != "bm25"
            || question.is_empty()
            || question.len() > 4096
            || q.len() > 1024
            || opts.session.is_some_and(|id| {
                cache::SessionCache::get_cache_path(id, &cache::hash_query(q)).exists()
            })
        {
            return None;
        }
        // A missing root must not suppress a read plan for other roots.
        let fallback = [opts.path.to_path_buf()];
        let roots = if roots.is_empty() {
            &fallback[..]
        } else {
            roots
        };
        let mut eligible = roots
            .iter()
            .filter_map(|path| Some((path.canonicalize().ok()?, std::path::absolute(path).ok()?)));
        let (root, scan_root) = eligible.next()?;
        let mut out = Self {
            tests: opts.allow_tests,
            root,
            scan_root,
            additional_roots: eligible.collect(),
            ignores: opts.custom_ignores.to_vec(),
            ..Self::default()
        };
        for name in q.split_whitespace() {
            if ["and", "or", "not"]
                .iter()
                .any(|op| name.eq_ignore_ascii_case(op))
                || !name.chars().all(word)
            {
                return None;
            }
            out.terms.insert(name.to_owned());
        }
        if !(1..=16).contains(&out.terms.len()) {
            return None;
        }
        for name in question.split(|c| !word(c)).filter(|s| s.len() >= 3) {
            if !out.terms.contains(name) {
                out.hints.insert(name.to_owned());
            }
        }
        for (i, _) in question.match_indices('(') {
            if let Some(name) = question[..i]
                .trim_end()
                .rsplit(|c| !word(c))
                .next()
                .filter(|s| !s.is_empty() && !out.terms.contains(*s))
            {
                out.invoked.insert(name.to_string());
            }
        }
        Some(out)
    }
    pub(super) fn observe(&mut self, file: &str, rows: &[OutlineRow], shown: &[usize]) {
        if self.observed.len() >= MAX_FILES && !self.observed.contains_key(file) {
            return;
        }
        let seen = self.observed.entry(file.into()).or_default();
        for row in rows {
            if let Some(n) = row
                .number
                .filter(|n| shown.binary_search(n).is_ok() && row.text.len() <= 1024)
            {
                seen.insert(n, row.text.trim().to_owned());
            }
        }
    }
    pub(super) fn offer(
        &mut self,
        file: &str,
        symbol: &str,
        reason: &str,
        spans: &[(usize, usize)],
    ) {
        let name = symbol.rsplit('.').next().unwrap_or(symbol);
        let weight =
            3.5 + match reason {
                "requested" | "requested type" => 6.,
                "partial body" => 5.,
                "matching call name" => 1.,
                _ => 0.,
            } + 2. * yes(self.terms.contains(name))
                + 2. * yes(self.hints.contains(name));
        self.menu.extend(
            spans
                .iter()
                .map(|&(lo, hi)| (file.to_string(), lo, hi, weight)),
        );
    }

    // A relative search root or a Windows drive root can have a different
    // spelling after canonicalization. Allow only that prefix to change,
    // never an alias below it, including a link into an ignored directory.
    fn direct_child_path(root: &Path, scan_root: &Path, path: &Path, real: &Path) -> bool {
        if path == real {
            return true;
        }
        let Ok(absolute) = std::path::absolute(path) else {
            return false;
        };
        let Ok(suffix) = absolute.strip_prefix(scan_root) else {
            return false;
        };
        suffix
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
            && root.join(suffix) == real
    }

    pub(super) fn render(
        &self,
        cache: &HashMap<PathBuf, Arc<String>>,
        hidden: &HashMap<PathBuf, Vec<usize>>,
    ) -> Option<String> {
        let mut available = MAX_BYTES;
        let mut loaded = HashSet::new();
        let mut load = |file: &str,
                        missing: Option<&HashSet<&str>>|
         -> Option<(Arc<String>, Vec<usize>)> {
            let path = Path::new(file);
            if loaded.contains(path) || loaded.len() >= MAX_FILES || !definitions::safe_target(path)
            {
                return None;
            }
            let real = crate::extract::suggested_path(path, &self.ignores).filter(|real| {
                let allowed = |root: &Path, scan: &Path| {
                    real.starts_with(root)
                        && (missing.is_none() || Self::direct_child_path(root, scan, path, real))
                };
                allowed(&self.root, &self.scan_root)
                    || self
                        .additional_roots
                        .iter()
                        .any(|(root, scan)| allowed(root, scan))
            })?;
            let size = available.min(512 * 1024);
            let src = match cache.get(path) {
                Some(text) if text.len() <= size => Arc::clone(text),
                None if real
                    .metadata()
                    .is_ok_and(|m| m.is_file() && m.len() <= size as u64) =>
                {
                    let Ok(raw) = std::fs::read_to_string(&real) else {
                        return None;
                    };
                    if raw.len() > size {
                        return None;
                    }
                    Arc::new(raw)
                }
                _ => return None,
            };
            available -= src.len();
            loaded.insert(path.to_owned());
            // Charge every file actually read. Skip the extra parse if the raw
            // file cannot contain a missing term.
            if missing
                .is_some_and(|terms| !src.split(|c| !word(c)).any(|name| terms.contains(name)))
            {
                return None;
            }
            // Files obtained from the outline cache are already filtered.
            // Apply the same masking to raw ranked files and prepared hits.
            if !self.tests && !cache.contains_key(path) {
                if let Some((visible, removed)) = mask_rust_tests(path, &src) {
                    return Some((Arc::new(visible), removed));
                }
            }
            Some((src, hidden.get(path).cloned().unwrap_or_default()))
        };
        // Finish the delivered page before any supplemental reads. The two
        // passes share the same file, byte and declaration work limits.
        let local: BTreeMap<_, _> = self
            .observed
            .keys()
            .chain(self.menu.iter().map(|(p, ..)| p))
            .filter_map(|p| Some((p.as_str(), load(p, None)?)))
            .collect();
        let mut index: Vec<_> = local
            .iter()
            .filter_map(|(&p, (text, blocked))| self.parse(p, text, false, blocked))
            .collect();
        let missing: HashSet<_> = self
            .terms
            .iter()
            .map(String::as_str)
            .filter(|name| {
                !index
                    .iter()
                    .any(|file| file.facts.defs.iter().any(|d| d.name == *name))
            })
            .collect();
        let mut others = Vec::new();
        // A lone unresolved name cannot satisfy the two-declaration rule.
        // In that case check for a visible call before opening more files.
        let eligible = self.terms.len() >= 2
            && !missing.is_empty()
            && index.iter().any(|file| {
                !file.seen.is_empty()
                    && (missing.len() >= 2
                        || file.seen.iter().any(|n| {
                            [&file.facts.calls, &file.facts.conversions]
                                .iter()
                                .any(|map| {
                                    map.get(n).is_some_and(|calls| !calls.is_disjoint(&missing))
                                })
                        }))
            });
        if eligible {
            for path in &self.ranked {
                if self.observed.contains_key(path) || self.menu.iter().any(|(p, ..)| p == path) {
                    continue;
                }
                if let Some((text, blocked)) = load(path, Some(&missing)) {
                    others.push((path, text, blocked));
                }
            }
        }
        index.extend(
            others
                .iter()
                .filter_map(|(p, text, blocked)| self.parse(p, text, true, blocked)),
        );
        let mut choices = self.candidates(&index);
        // Prefer a passage supported both by the ordinary menu and syntax.
        let mut supported = vec![false; choices.len()];
        for (i, a) in choices.iter().enumerate().filter(|(_, c)| c.menu) {
            for (j, b) in choices.iter().enumerate() {
                if !b.menu && a.path == b.path && a.start <= b.end && b.start <= a.end {
                    supported[i] = true;
                    supported[j] = true;
                }
            }
        }
        for (c, both) in choices.iter_mut().zip(supported) {
            let n = (c.end - c.start + 1) as f64;
            c.score = (c.score + 1.5 * yes(both)) * ((n / (n + 4.)) / (1. + n / 25.)).sqrt();
        }
        choices.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| (a.path, a.start, a.end).cmp(&(b.path, b.start, b.end)))
        });
        let mut selected = Vec::<Choice>::new();
        let mut targets = Vec::new();
        let cwd = std::env::current_dir().ok()?;
        let mut left = MAX_ROWS;
        for c in choices {
            let count = c.end - c.start + 1;
            if count > left
                || selected
                    .iter()
                    .any(|p| p.path == c.path && p.start <= c.end && c.start <= p.end)
            {
                continue;
            }
            let file = Path::new(c.path)
                .strip_prefix(&cwd)
                .ok()
                .and_then(Path::to_str)
                .unwrap_or(c.path);
            let Some(hint) = range_hint(file, c.start, c.end, "") else {
                continue;
            };
            let target = hint["arguments"]["targets"].as_str()?;
            if target.len() > 512 {
                continue;
            }
            targets.push(target.to_string());
            selected.push(c);
            left -= count;
            if selected.len() >= MAX_TARGETS {
                break;
            }
        }
        // A subset of whole existing options adds no information.
        if selected.iter().all(|c| {
            self.menu
                .iter()
                .any(|(p, a, b, _)| p == c.path && c.start == *a && c.end == *b)
        }) {
            return None;
        }
        let joined = targets.join(" ");
        if joined.len() > 1200 {
            return None;
        }
        Some(serde_json::json!({"tool":"extract","arguments":{"targets":joined,"exact_lines":true},"reason":format!("If still needed, read {} lines related to the question in one call",MAX_ROWS-left)}).to_string())
    }
}

fn yes(v: bool) -> f64 {
    f64::from(u8::from(v))
}
struct File<'a> {
    extra: bool,
    path: &'a str,
    lines: Vec<&'a str>,
    blocked: &'a [usize],
    seen: BTreeSet<usize>,
    facts: syntax::FileFacts<'a>,
}
impl File<'_> {
    fn available(&self, n: usize) -> bool {
        !self.seen.contains(&n)
            && self.blocked.binary_search(&n).is_err()
            && !self.facts.excluded(n)
    }
}
struct Choice<'a> {
    menu: bool,
    path: &'a str,
    start: usize,
    end: usize,
    score: f64,
}

impl Request {
    fn parse<'a>(
        &self,
        path: &'a str,
        text: &'a str,
        extra: bool,
        blocked: &'a [usize],
    ) -> Option<File<'a>> {
        let parsed = OutlineSource::new(path, text);
        let facts = syntax::collect(&parsed, self.tests)?;
        let mut seen = BTreeSet::new();
        if let Some(rows) = self.observed.get(path) {
            for (&n, row) in rows {
                if n > 0
                    && parsed.lines.get(n - 1).is_some_and(|line| {
                        line.trim() == row || (line.trim() == "}" && row.starts_with("} // "))
                    })
                {
                    seen.insert(n);
                }
            }
        }
        // Treat filtered rows as barriers, including for the menu's ranges.
        Some(File {
            extra,
            blocked,
            path,
            lines: parsed.lines,
            facts,
            seen,
        })
    }
    fn candidates<'a>(&'a self, files: &'a [File<'a>]) -> Vec<Choice<'a>> {
        let mut visible = HashSet::new();
        let mut active = HashSet::new();
        let mut called = HashSet::new();
        let mut conversions = HashSet::new();
        let mut owners = HashSet::new();
        let mut freq = HashMap::new();
        let mut external = HashMap::new();
        for file in files {
            for n in &file.seen {
                visible.extend(file.facts.ids.get(n).into_iter().flatten().copied());
                called.extend(file.facts.calls.get(n).into_iter().flatten().copied());
                conversions.extend(file.facts.conversions.get(n).into_iter().flatten().copied());
            }
            for d in &file.facts.defs {
                if d.property && !self.terms.contains(d.name) && !self.hints.contains(d.name) {
                    continue;
                }
                if file.extra {
                    if !self.terms.contains(d.name) {
                        continue;
                    }
                    external
                        .entry(d.name)
                        .or_insert_with(HashSet::new)
                        .insert((file.path, d.binding));
                } else {
                    *freq.entry(d.name).or_insert(0usize) += 1;
                }
                if file.seen.contains(&d.start)
                    || d.kind == 'f' && file.seen.range(d.start..=d.end).next().is_some()
                {
                    active.insert(d.name);
                    owners.insert((file.path, d.owner));
                }
            }
        }
        // Cap total work even for deeply nested, overlapping declarations.
        let mut remaining = 64_000usize;
        let mut out = Vec::new();
        for file in files {
            let extra = file.extra;
            let unique = |name: &str| {
                self.terms.contains(name)
                    && !freq.contains_key(name)
                    && external.get(name).is_some_and(|sites| sites.len() == 1)
            };
            let several = extra
                && file
                    .facts
                    .defs
                    .iter()
                    .map(|d| d.name)
                    .filter(|n| unique(n))
                    .collect::<HashSet<_>>()
                    .len()
                    >= 2;
            for (path, lo, hi, weight) in &self.menu {
                if path == file.path && *lo > 0 && *hi <= file.lines.len() {
                    let gaps = (*lo..=*hi).filter(|n| file.available(*n));
                    for (start, end) in split(gaps, 1, 400, file) {
                        out.push(Choice {
                            path,
                            start,
                            end,
                            menu: true,
                            score: *weight,
                        });
                    }
                }
            }
            for d in &file.facts.defs {
                if d.property && !self.terms.contains(d.name) && !self.hints.contains(d.name) {
                    continue;
                }
                let named = self.terms.contains(d.name);
                // Disambiguate a Go conversion only with a matching generic function.
                let call = called.contains(d.name)
                    || (d.generic_function
                        && file_extension(Path::new(file.path)) == "go"
                        && conversions.contains(d.name));
                if extra && !(unique(d.name) && (several || call)) {
                    continue;
                }
                let len = d.end - d.start + 1;
                if len
                    > match d.kind {
                        'a' => 60,
                        't' => 24,
                        _ => 500,
                    }
                {
                    continue;
                }
                if len > remaining || out.len() >= 4096 {
                    return out;
                }
                remaining -= len;
                let owner = self.terms.contains(d.owner);
                // A generic impl and its concrete type share the type name.
                let receiver = d.owner.split('<').next().unwrap_or_default();
                let mentioned = !extra
                    && d.kind == 'f'
                    && !named
                    && self.terms.contains(receiver)
                    && owners.contains(&(file.path, d.owner))
                    && self.hints.contains(d.name.trim_matches('_'));
                // Ordinary prose can match common method names. Require an
                // invocation, distinctive spelling or a visible helper call.
                let operation = mentioned
                    && (self.invoked.contains(d.name)
                        || d.name.contains('_')
                        || d.name.chars().skip(1).any(char::is_uppercase)
                        || (d.start..=d.end).any(|n| {
                            file.facts.calls.get(&n).is_some_and(|calls| {
                                calls.iter().any(|name| active.contains(*name))
                            })
                        }));
                let related = !d.owner.is_empty() && owners.contains(&(file.path, d.owner));
                let used = visible.contains(d.name);
                let task = self.hints.contains(d.name);
                let invoked = self.invoked.contains(d.name);
                let shown = file.seen.range(d.start..=d.end).next().is_some();
                if !(shown || named || owner || used || invoked || task || operation) {
                    continue;
                }
                let mut prior = 4. * yes(named)
                    + 2. * yes(owner)
                    + 5. * yes(operation)
                    + yes(related)
                    + 3. * yes(call)
                    + yes(used)
                    + 3. * yes(invoked)
                    + yes(task)
                    + yes(!file.seen.is_empty());
                if extra {
                    prior += 3. + 2. * yes(several);
                } else if !shown && !owner {
                    prior /= 1. + 0.5 * (freq[d.name] as f64).log2();
                    if active.contains(d.name) {
                        prior *= 0.5;
                    }
                }
                let fresh = (d.start..=d.end).filter(|n| {
                    file.available(*n)
                        && file.facts.code.contains(n)
                        && file.lines[n - 1].len() <= 300
                });
                for (start, mut end) in split(fresh, 3, 37, file) {
                    let mut ids = HashSet::new();
                    let mut calls = HashSet::new();
                    for n in start..=end {
                        ids.extend(file.facts.ids.get(&n).into_iter().flatten().copied());
                        calls.extend(file.facts.calls.get(&n).into_iter().flatten().copied());
                    }
                    ids.remove(d.name);
                    ids.remove(d.owner);
                    let linked = ids.iter().any(|s| active.contains(*s));
                    let overlap = ids.iter().filter(|s| self.terms.contains(**s)).count()
                        + calls.iter().filter(|s| self.terms.contains(**s)).count();
                    let relevance = ids.iter().filter(|s| self.hints.contains(**s)).count()
                        + 2 * calls.iter().filter(|s| self.invoked.contains(**s)).count();
                    if !(named || shown || call || invoked || used || overlap > 0 || operation) {
                        continue;
                    }
                    let mut score = prior
                        + (1.5 * overlap as f64).min(4.)
                        + 1.5 * yes(linked)
                        + (1.75 * relevance as f64).min(5.)
                        + 2. * yes(shown);
                    if !named
                        && !shown
                        && !call
                        && !invoked
                        && overlap == 0
                        && !linked
                        && !operation
                    {
                        continue;
                    }
                    if start == end && !named && !shown {
                        score *= 0.5;
                    }
                    if d.kind != 'f' {
                        score *= 0.85;
                    }
                    if end < d.end
                        && file.available(end + 1)
                        && matches!(file.lines[end].trim(), "}" | ");")
                    {
                        end += 1;
                    }
                    if score >= 2. * (1. + (end - start + 1) as f64 / 25.).powf(0.6) {
                        out.push(Choice {
                            path: file.path,
                            start,
                            end,
                            menu: false,
                            score,
                        });
                    }
                }
            }
        }
        out
    }
}

// Form bounded contiguous slices around lines absent from the rendered page.
fn split(
    rows: impl Iterator<Item = usize>,
    distance: usize,
    max: usize,
    file: &File<'_>,
) -> Vec<(usize, usize)> {
    let mut result = Vec::<(usize, usize)>::new();
    for n in rows {
        if let Some((start, end)) = result.last_mut() {
            if n - *end <= distance
                && n - *start < max
                && (*end + 1..n).all(|i| file.available(i) && file.lines[i - 1].len() <= 300)
            {
                *end = n;
                continue;
            }
        }
        result.push((n, n));
    }
    result
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    fn batch_declines_escaped_and_ignored_targets() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("src");
        std::fs::create_dir(&root).unwrap();
        let outside = dir.path().join("outside.py");
        let file = root.join("handler.py");
        std::fs::write(&outside, "def handle():\n    return retry()\n").unwrap();
        std::os::unix::fs::symlink(&outside, &file).unwrap();
        let mut req = Request {
            root: root.canonicalize().unwrap(),
            terms: HashSet::from(["handle".into()]),
            ..Default::default()
        };
        req.observed
            .insert(file.to_str().unwrap().into(), HashMap::new());
        let run = |r: &Request| r.render(&HashMap::new(), &HashMap::new());
        assert!(run(&req).is_none());
        std::fs::remove_file(&file).unwrap();
        std::fs::copy(&outside, &file).unwrap();
        assert!(run(&req).is_some());
        req.ignores.push("*handler.py".into());
        assert!(run(&req).is_none());
    }
    mod ranked_reads {
        use super::*;
        use std::{fs, os::unix::fs::symlink};

        const DEFINITION: &str = "def resolve(value):\n    return value + 1\n";

        fn fixture() -> (tempfile::TempDir, Request) {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("src");
            fs::create_dir(&root).unwrap();
            let root = root.canonicalize().unwrap();
            let caller = root.join("entry.py");
            let code = "def entry(value):\n    return resolve(value)\n";
            fs::write(&caller, code).unwrap();
            // Both caller lines have already been delivered. Only a ranked
            // declaration can contribute a new range.
            let seen = code
                .lines()
                .enumerate()
                .map(|(i, line)| (i + 1, line.trim().to_owned()))
                .collect();
            let req = Request {
                root,
                observed: BTreeMap::from([(caller.to_str().unwrap().to_owned(), seen)]),
                terms: HashSet::from(["entry".into(), "resolve".into()]),
                ..Default::default()
            };
            (dir, req)
        }

        fn rank(req: &mut Request, file: &str, code: &str) {
            let path = req.root.join(file);
            fs::write(&path, code).unwrap();
            req.ranked.push(path.to_str().unwrap().to_owned());
        }

        fn targets(req: &Request) -> Option<String> {
            let raw = req.render(&HashMap::new(), &HashMap::new())?;
            let hint: serde_json::Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(hint["tool"], "extract");
            assert_eq!(hint["arguments"]["exact_lines"], true);
            Some(hint["arguments"]["targets"].as_str().unwrap().to_owned())
        }

        #[test]
        fn conversions_cannot_suggest_a_function_in_another_language() {
            let (_dir, mut req) = fixture();
            let caller = req.root.join("run.go");
            let src = "package app\nfunc entry() int { return resolve[int](42) }";
            fs::write(&caller, src).unwrap();
            req.observed = BTreeMap::from([(
                caller.to_str().unwrap().to_owned(),
                HashMap::from([(2, src.lines().nth(1).unwrap().to_owned())]),
            )]);
            rank(
                &mut req,
                "logic.ts",
                "function resolve<T>(v:T) { return v; }",
            );
            assert_eq!(targets(&req), None);
        }

        #[test]
        fn ranked_binding_identity_is_independent_of_formatting() {
            for source in [
                "const resolve = value => value + 1;",
                "const resolve =\n    value => value + 1;",
            ] {
                let (_dir, mut req) = fixture();
                rank(&mut req, "logic.js", source);
                assert!(targets(&req).is_some());
            }
            for separator in [" ", "\n"] {
                let (_dir, mut req) = fixture();
                rank(
                    &mut req,
                    "logic.js",
                    &format!("class A {{ resolve() {{}} }}{separator}class B {{ resolve() {{}} }}"),
                );
                assert_eq!(targets(&req), None);
            }
        }

        #[test]
        fn tests_in_ranked_rust_files_are_barriers_not_file_exclusions() {
            let (_dir, mut req) = fixture();
            rank(&mut req,"logic.rs","fn resolve(x: i32) -> i32 { x + 1 }\n#[cfg(test)]\nmod tests { fn resolve() {} }\n");
            assert!(targets(&req).unwrap().ends_with("logic.rs:1-1"));
            for hidden in [
                "#[cfg(test)] fn resolve() {}",
                "fn resolve() {} #[cfg(test)] fn hidden() {}",
                "#![cfg(test)]\nfn resolve() {}",
            ] {
                let (_dir, mut req) = fixture();
                rank(&mut req, "logic.rs", hidden);
                assert_eq!(targets(&req), None);
            }
        }

        #[test]
        fn unique_called_definition_without_neighbors() {
            let (_dir, mut req) = fixture();
            rank(
                &mut req,
                "logic.py",
                &format!("{DEFINITION}\ndef unrelated(value):\n    return resolve(value)\n"),
            );
            rank(
                &mut req,
                "other.py",
                "def unrelated(value):\n    return resolve(value)\n",
            );
            let cwd = std::env::current_dir().unwrap();
            let file = req.root.join("logic.py");
            let file = file.strip_prefix(cwd).unwrap_or(&file).to_str().unwrap();
            let expected = range_hint(file, 1, 2, "").unwrap();
            assert_eq!(
                targets(&req).as_deref(),
                expected["arguments"]["targets"].as_str()
            );
        }

        #[test]
        fn a_single_uncalled_name_needs_more_than_rank() {
            let (_dir, mut req) = fixture();
            req.terms = HashSet::from(["entry".into(), "neighbor".into()]);
            rank(
                &mut req,
                "logic.py",
                "def neighbor(value):\n    return value\n",
            );
            assert_eq!(targets(&req), None);
        }

        #[test]
        fn duplicate_methods_in_one_ranked_file_are_ambiguous() {
            let (_dir, mut req) = fixture();
            rank(&mut req, "logic.py",
            "class Local:\n    def resolve(self, value):\n        return value + 1\n\nclass Remote:\n    def resolve(self, value):\n        return value - 1\n");
            assert_eq!(targets(&req), None);
        }

        #[test]
        fn rank_order_cannot_break_a_tie_between_files() {
            let (_dir, mut req) = fixture();
            rank(&mut req, "local.py", DEFINITION);
            assert!(targets(&req).is_some());
            rank(
                &mut req,
                "remote.py",
                "def resolve(value):\n    return value - 1\n",
            );
            assert_eq!(targets(&req), None);
            req.ranked.reverse();
            assert_eq!(targets(&req), None);
        }

        #[test]
        fn root_spelling_may_change_but_nested_aliases_may_not() {
            let (dir, mut req) = fixture();
            fs::create_dir(req.root.join("module")).unwrap();
            rank(&mut req, "module/logic.py", DEFINITION);
            let alias = dir.path().join("entry");
            symlink(&req.root, &alias).unwrap();
            req.scan_root = alias.clone();
            req.ranked = vec![alias.join("module/logic.py").to_str().unwrap().into()];
            assert!(targets(&req).is_some());
            symlink(req.root.join("module"), alias.join("hidden")).unwrap();
            req.ranked = vec![alias.join("hidden/logic.py").to_str().unwrap().into()];
            assert_eq!(targets(&req), None);
        }

        #[test]
        fn ranked_aliases_respect_ignores_and_root() {
            let (dir, mut req) = fixture();
            rank(&mut req, "logic.py", DEFINITION);
            assert!(targets(&req).is_some());
            req.ignores.push("*logic.py".into());
            assert_eq!(targets(&req), None);

            let alias = req.root.join("alias.py");
            symlink(req.root.join("logic.py"), &alias).unwrap();
            req.ranked = vec![alias.to_str().unwrap().to_owned()];
            assert_eq!(targets(&req), None);
            req.ignores = vec!["*alias.py".into()];
            assert_eq!(targets(&req), None);

            let escaped = dir.path().join("outside.py");
            fs::write(&escaped, DEFINITION).unwrap();
            fs::remove_file(&alias).unwrap();
            symlink(escaped, &alias).unwrap();
            req.ignores.clear();
            assert_eq!(targets(&req), None);
        }
    }
}
