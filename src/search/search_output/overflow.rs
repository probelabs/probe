//! Focus a broad lexical continuation after a definition page. Keep the
//! renderer's own AST rows as the only possible source of numbered lines.
use super::super::{cache, SearchOptions};
use super::*;

#[derive(Default)]
pub(super) struct Paging {
    pub(super) omitted_preview: Option<String>,
    pub(super) continuation: continuation::Continuation,
    pub(super) shown_declarations: cache::ShownRanges,
    pub(super) printed: cache::Printed,
    pub(super) remember_rows: bool,
    pub(super) use_cues: bool,
    pub(super) disjoint: super::super::block_merging::DisjointBlocks,
    pub(super) instance: Option<String>,
    pub(super) preferred_methods: Vec<SearchResult>,
    pub(super) member_choices: Vec<SearchResult>,
    pub(super) files_only: bool,
    pub(super) site_outline: bool,
    pub(super) limited_results: bool,
    pub(super) usage: Option<super::super::definitions::CallerRequest>,
    pub(super) unresolved: Vec<String>,
    pub(super) hidden: HashMap<PathBuf, Vec<usize>>,
    pub(super) original_hashes: HashMap<PathBuf, String>,
    pub(super) batch: Option<plan::Request>,
    pub(super) by_file: bool,
    pub(super) compact_first: bool,
    pub(super) direct_names: Vec<String>,
    pub(super) direct_lines: HashMap<String, String>,
    pub(super) exclude_tests: bool,
    pub(super) quoted_tail: Option<Arc<Vec<SearchResult>>>,
    pub(super) supplemental: bool,
    pub(super) repair_decisions: Option<decision_gaps::Request>,
    pub(super) bare_name: Option<String>,
    pub(super) scoped_name: Option<String>,
    pub(super) alternatives: Vec<String>,
    pub(super) requested_names: Vec<String>,
    pub(super) mixed_names: bool,
    pub(super) continuing_alternatives: bool,
    pub(super) more_quoted: bool,
    pub(super) focused_member: Option<String>,
    pub(super) qualified_literal: Option<String>,
    pub(super) declarations: Option<declarations::Query>,
    pub(super) secondary: Option<secondary::Plan>,
    names: HashSet<String>,
    pub(super) anchors: Vec<String>,
    linked: Vec<cache::Coverage>,
    previous_rust: Option<(String, usize, HashSet<usize>)>,
    pub(super) requested: Option<continuity::Request>,
    pub(super) dependencies: Option<[String; 2]>,
    pub(super) named_pair: Option<[String; 2]>,
    pub(super) operations: Vec<String>,
    pub(super) supplement: Option<supplement::Query>,
}

fn complete_link(c: &cache::Coverage) -> bool {
    c.linked && c.shown.iter().copied().eq(c.span.0..=c.span.1)
}

impl Paging {
    pub(super) fn new(
        options: &SearchOptions<'_>,
        by_file: bool,
        results: &[SearchResult],
        roots: &[PathBuf],
    ) -> Self {
        if options.files_only {
            return Self {
                files_only: true,
                ..Self::default()
            };
        }
        let mut paging = Self {
            limited_results: options.max_results.is_some(),
            batch: plan::Request::new(options, roots),
            by_file,
            declarations: declarations::Query::new(options, results),
            secondary: secondary::Plan::new(options, results),
            requested: continuity::Request::new(options),
            supplement: supplement::Query::new(options, results),
            ..Self::default()
        };
        if let [query] = options.queries {
            if !options.exact && !options.dry_run && options.reranker == "bm25" && !options.no_merge
            {
                if options.max_results.is_none() && query.contains("OR") {
                    use super::super::search_runner::oversized;
                    // A simple method can be part of a list of precise names.
                    // Only compound lists affect file selection or pagination.
                    let compound = oversized::compound_alternatives(options);
                    let all_compound = compound.is_some();
                    let names = compound
                        .map(|v| v.into_iter().map(str::to_owned).collect::<Vec<_>>())
                        .or_else(|| {
                            if options.question.is_some()
                                || !query.split_whitespace().any(|word| word == "OR")
                            {
                                return None;
                            }
                            let v = oversized::direct_names(options)?;
                            (v.len() >= 2
                                && v.iter().all(|n| n.chars().count() > 1)
                                && v.iter()
                                    .any(|n| super::super::definitions::bare_compound(n)))
                            .then_some(v)
                        });
                    if let Some(names) = names {
                        let continuing = options.session.is_some_and(|id| {
                            cache::SessionCache::get_cache_path(id, &cache::hash_query(query))
                                .exists()
                        });
                        paging.continuing_alternatives = all_compound && continuing;
                        if all_compound
                            && options.max_tokens.is_some()
                            && !query.contains('"')
                            && results.len() > FILES_PER_PAGE
                            && results.iter().all(|r| r.context_role.is_none())
                        {
                            paging.alternatives.clone_from(&names);
                        }
                        if !continuing {
                            paging.mixed_names = !all_compound;
                            paging.requested_names = names;
                        }
                    }
                }
                if super::super::definitions::bare_name(query.trim())
                    && !options.files_only
                    && !options.lsp
                    && (super::super::definitions::bare_compound(query.trim())
                        // Plan optional reads from the same short bodies as ordinary search.
                        || results.iter().any(invocation::possible_assignment)
                        || results
                            .iter()
                            .any(|r| r.context_role == Some(ContextRole::Focused) && !prepared(r)))
                    && options.session.is_none_or(|id| {
                        !cache::SessionCache::get_cache_path(id, &cache::hash_query(query)).exists()
                    })
                {
                    paging.bare_name = Some(query.trim().to_owned());
                }
                if !options.lsp
                    && results
                        .iter()
                        .any(|r| r.context_role == Some(ContextRole::Focused) && !prepared(r))
                {
                    paging.focused_member =
                        super::super::definitions::qualified::member(query.trim())
                            .filter(|m| m.token == query.trim())
                            .map(|m| m.name.to_owned());
                }
                if let Some(names) = super::super::definitions::pair::identifiers(query) {
                    paging.operations = names
                        .into_iter()
                        .filter(|s| {
                            s.len() >= 3
                                && (super::super::definitions::compound(s)
                                    || s.starts_with(char::is_uppercase))
                        })
                        .map(str::to_owned)
                        .collect();
                }
            }
        }
        if results
            .iter()
            .any(|r| r.context_role.is_none() && r.file.ends_with(".rs"))
        {
            if let Some(words) = super::super::definitions::binding_operands(options) {
                if options.session.is_none_or(|id| {
                    !cache::SessionCache::get_cache_path(
                        id,
                        &cache::hash_query(&options.queries[0]),
                    )
                    .exists()
                }) {
                    paging.anchors = words.into_iter().map(str::to_owned).collect();
                }
            }
        }
        if let [query] = options.queries {
            if !options.lsp
                && !options.exact
                && !options.dry_run
                && !options.no_merge
                && options.reranker == "bm25"
                && options.max_bytes.is_none()
                && options.max_tokens.is_none_or(|n| n >= 2000)
                && options.max_results.is_none()
                && options.question.is_none()
                && options.language.is_none()
                && options.custom_ignores.is_empty()
                && !options.no_gitignore
                && !options.exclude_filenames
                && query.len() <= 2048
            {
                paging.dependencies = super::super::definitions::pair::identifiers(query)
                    .filter(|names| names.iter().all(|s| (2..=80).contains(&s.len())))
                    .filter(|_| {
                        options.session.is_none_or(|id| {
                            !cache::SessionCache::get_cache_path(id, &cache::hash_query(query))
                                .exists()
                        })
                    })
                    .map(|names| names.map(str::to_owned));
            }
        }
        let (Some(session), [query]) = (options.session, options.queries) else {
            return paging;
        };
        let rust = super::super::definitions::binding_operands(options).is_some()
            && results
                .iter()
                .any(|r| r.context_role.is_none() && r.file.ends_with(".rs"));
        if !options.lsp
            && !options.exact
            && !options.files_only
            && !options.dry_run
            && !options.no_merge
            && options.reranker == "bm25"
            && options.max_bytes.is_none()
            && options.max_tokens.is_none_or(|n| n >= 2000)
            && query.len() <= 2048
        {
            let lexical = results.iter().any(|r| r.context_role.is_none());
            // Only repair the opening. Use the pair path's existing page
            // check for plain descriptions too, without loading and validating
            // every previously seen file a second time on continuations.
            let opening = || {
                !cache::SessionCache::get_cache_path(session, &cache::hash_query(query)).exists()
            };
            if let Some(names) = super::super::definitions::pair::identifiers(query)
                .filter(|pair| pair.iter().all(|s| s.len() >= 3))
                .filter(|_| opening())
            {
                let names = names.map(str::to_owned);
                if options.max_results.is_none_or(|n| n > results.len())
                    && names.iter().all(|s| s.len() <= 80)
                {
                    paging.named_pair = Some(names.clone());
                }
                if lexical {
                    paging.requested = Some(continuity::Request::pair(&names));
                    paging.repair_decisions = Some(decision_gaps::Request::Pair(names));
                }
            } else if lexical
                && paging.requested.is_some()
                && !query.trim_end().ends_with('?')
                && opening()
            {
                paging.repair_decisions = Some(decision_gaps::Request::Coupled);
            }
        }
        if query.trim_end().ends_with('?') {
            if !options.exact
                && !options.dry_run
                && results.iter().any(|r| r.context_role.is_none())
            {
                if let Ok(prior) = cache::SessionCache::load(session, &cache::hash_query(query)) {
                    paging.repair_decisions = (paging.requested.is_some()
                        && !options.lsp
                        && prior.block_identifiers.is_empty()
                        && prior.coverage.is_empty()
                        && super::super::definitions::lexical::plain_question(query.trim()))
                    .then_some(decision_gaps::Request::Coupled);
                    paging.linked = prior.coverage.into_iter().filter(complete_link).collect();
                }
            }
            return paging;
        }
        if (!by_file && !rust) || query.split_whitespace().count() > 12 {
            return paging;
        }
        // Only a previous, actually delivered definition can trigger this.
        // Committing this lexical page clears coverage. Another continuation
        // therefore gets the ordinary renderer, including deferred matches.
        let Ok(prior) = cache::SessionCache::load(session, &cache::hash_query(query)) else {
            return paging;
        };
        if !prior.first_definition_page || prior.coverage.is_empty() {
            return paging;
        }
        let scope: Vec<_> = if roots.is_empty() {
            options.path.canonicalize().into_iter().collect()
        } else {
            roots.iter().filter_map(|r| r.canonicalize().ok()).collect()
        };
        if scope.is_empty()
            || prior.coverage.iter().any(|c| {
                !scope
                    .iter()
                    .any(|root| Path::new(&c.file).starts_with(root))
            })
        {
            return paging;
        }
        if rust {
            let primary = &prior.coverage[0];
            if primary.file.ends_with(".rs") && prior.block_identifiers.len() <= 32 {
                let prefix = format!("{}:", primary.file);
                let shown = prior
                    .block_identifiers
                    .iter()
                    .filter_map(|key| {
                        let (lo, hi) = key.strip_prefix(&prefix)?.split_once('-')?;
                        let (lo, hi) = (lo.parse::<usize>().ok()?, hi.parse::<usize>().ok()?);
                        (hi.saturating_sub(lo) < 256).then_some(lo..=hi)
                    })
                    .flatten()
                    .collect();
                paging.previous_rust = Some((primary.file.clone(), primary.span.0, shown));
            }
        }
        if !by_file {
            return paging;
        }
        paging.focus_names(query);
        paging
    }

    pub(super) fn focus_names(&mut self, query: &str) {
        self.names = query
            .split_whitespace()
            .filter(|s| self.compact_first || s.len() >= 3)
            .map(str::to_owned)
            .collect();
    }

    // Lexical windows surrounding the next invocation can reconstruct the
    // preceding rule. Exclude only rows actually delivered on the first page.
    pub(super) fn omit_previous_rule(
        &self,
        file: &str,
        src: &OutlineSource<'_>,
        lines: &mut Vec<(usize, OutlineLineType)>,
    ) {
        // A bare declaration preview may have been delivered several pages
        // before its leading comment. Keep that comment on its lexical page.
        if let Some(shown) = self.shown_declarations.get(file) {
            lines.retain(|(n, _)| !shown.contains(*n));
        }
        // A lexical hit in leading docs can re-expand the entire linked
        // declaration. Remove only complete bodies already shown, leaving
        // the comments and any other matches on this page.
        for c in self.linked.iter().filter(|c| c.file == file) {
            let (lo, hi) = c.span;
            if lines.iter().any(|&(n, _)| {
                n.checked_add(1) == Some(lo)
                    && src.lines.get(n.saturating_sub(1)).is_some_and(|s| {
                        let s = s.trim_start();
                        s.starts_with("//") || file.ends_with(".py") && s.starts_with('#')
                    })
            }) {
                lines.retain(|(n, _)| !(lo..=hi).contains(n));
            }
        }
        let Some((path, first, shown)) = &self.previous_rust else {
            return;
        };
        if file != path {
            return;
        }
        let Some(node) = src.node_at(*first) else {
            return;
        };
        if std::iter::successors(Some(node), |n| n.parent()).any(|n| n.kind() == "macro_invocation")
            && lines
                .iter()
                .any(|(n, kind)| *kind == OutlineLineType::MatchedLine && !shown.contains(n))
        {
            lines.retain(|(n, _)| !shown.contains(n));
        }
    }

    pub(super) fn resuming(&self) -> bool {
        // An empty first page can use the same name filter without
        // having seen the surrounding declarations on an earlier page.
        !self.compact_first && !self.names.is_empty()
    }

    // Choose intervals in original coordinates. Do not rebuild the body
    // from disk or fill any internal gaps left by ordinary AST compaction.
    pub(super) fn focus(
        &self,
        src: &OutlineSource<'_>,
        lines: &mut Vec<(usize, OutlineLineType)>,
        removed: &mut Vec<usize>,
    ) -> bool {
        if self.names.is_empty() || !self.supplemental && lines.len() <= FULL_LINES {
            return false;
        }
        let mut keep = HashSet::new();
        let mut anchors = 0;
        let mut callers = HashMap::new();
        let mut definitions = Vec::new();
        let mut declared = HashSet::new();
        for &(n, kind) in lines.iter() {
            let Some(line) = src.lines.get(n - 1) else {
                return false;
            };
            let mut matched = false;
            let mut call = None;
            static WORD: std::sync::LazyLock<regex::Regex> =
                std::sync::LazyLock::new(|| regex::Regex::new(r"[\p{Alphabetic}\p{N}_]+").unwrap());
            for word in WORD.find_iter(line) {
                if !self.names.contains(word.as_str()) {
                    continue;
                }
                matched = true;
                if line[word.end()..].trim_start().starts_with('(') {
                    // A call-like token in an example or a string is still
                    // a lexical hit, but does not warrant a wider window.
                    if src
                        .tree
                        .as_ref()
                        .and_then(|tree| {
                            tree.root_node().named_descendant_for_point_range(
                                Point::new(n - 1, word.start()),
                                Point::new(n - 1, word.end()),
                            )
                        })
                        .is_some_and(|node| node.kind().ends_with("identifier"))
                    {
                        call = Some(word.as_str());
                    }
                }
            }
            if !matched {
                continue;
            }
            anchors += 1;
            if anchors > 256 {
                return false;
            }
            let mut wide = call.is_some() || kind == OutlineLineType::FunctionSignature;
            let mut declaration = None;
            if let Some(node) = src.node_at(n) {
                for parent in std::iter::successors(Some(node), |p| p.parent()).take(32) {
                    if self.compact_first && parent.start_position().row + 1 == n {
                        let assigned = ["right", "value"]
                            .into_iter()
                            .find_map(|field| parent.child_by_field_name(field))
                            .filter(|node| is_function(node.kind()));
                        if let Some(function) = assigned {
                            declaration = Some(end_line(function));
                            break;
                        }
                    }
                    if is_guard(parent.kind()) || is_function(parent.kind()) {
                        let first = parent.start_position().row + 1;
                        let last = header_end(parent, src.text.as_bytes()).min(first + 8);
                        keep.extend(first..=last);
                        keep.insert(end_line(parent));
                        if is_function(parent.kind()) {
                            // A short dispatcher can decide whether either call
                            // runs well before the matching branches. Preserve
                            // its already compacted rows for distinct calls.
                            if let Some(name) = call.filter(|_| n > last) {
                                let end = end_line(parent);
                                if end.saturating_sub(first) < 2 * FULL_LINES
                                    && *callers.entry((first, end)).or_insert(name) != name
                                {
                                    keep.extend(first..=end);
                                }
                            }
                            if n <= last {
                                declaration = Some(end_line(parent));
                            }
                            wide |= n <= last;
                            break;
                        }
                    }
                }
            }
            let (before, after) = if self.compact_first {
                // A use in a very large block shouldn't pull in a long
                // stretch of the next unrelated declaration or branch.
                if let Some(end) = declaration {
                    definitions.push((n, end));
                    declared.extend(
                        WORD.find_iter(line)
                            .map(|w| w.as_str())
                            .filter(|word| self.names.contains(*word)),
                    );
                    (2, end.saturating_sub(n).min(48))
                } else if wide {
                    (2, 6)
                } else {
                    (2, 2)
                }
            } else if wide {
                (8, 40)
            } else {
                (6, 6)
            };
            keep.extend(n.saturating_sub(before)..=n + after);
        }
        // A module can contain several requested definitions mixed with
        // their uses. Keep their already compacted bodies together and
        // defer outside uses to a subsequent page.
        // A name appearing only at a call site still needs its evidence.
        if definitions.len() >= 2 && declared.len() >= 2 && declared.len() == self.names.len() {
            let mut bodies = HashSet::new();
            for (first, end) in definitions {
                bodies.extend(first..=end.min(first + 64));
                bodies.insert(end);
            }
            if lines
                .iter()
                .any(|(n, k)| *k == OutlineLineType::MatchedLine && bodies.contains(n))
            {
                keep = bodies;
            }
        }
        // Leave at least one original match to advance session state, and
        // avoid shaving isolated context rows off an otherwise useful page.
        if !lines
            .iter()
            .any(|(n, k)| *k == OutlineLineType::MatchedLine && keep.contains(n))
            || !self.supplemental && lines.iter().filter(|(n, _)| !keep.contains(n)).count() < 12
        {
            return false;
        }
        lines.retain(|(n, _)| {
            if keep.contains(n) {
                true
            } else {
                removed.push(*n);
                false
            }
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suppress_only_a_linked_body_that_was_entirely_visible() {
        let src = OutlineSource::new(
            "driver.go",
            "package run\n// Compute the cost.\nfunc cost() int {\n return 7\n}\n",
        );
        for (linked, shown, expected) in [
            (true, vec![3, 4, 5], 1),
            (false, vec![3, 4, 5], 4),
            (true, vec![3, 5], 4),
        ] {
            let page = Paging {
                linked: vec![cache::Coverage {
                    linked,
                    supporting: true,
                    file: "driver.go".into(),
                    span: (3, 5),
                    shown,
                }]
                .into_iter()
                .filter(complete_link)
                .collect(),
                ..Default::default()
            };
            let mut rows = (2..=5)
                .map(|n| (n, OutlineLineType::MatchedLine))
                .collect::<Vec<_>>();
            page.omit_previous_rule("other.go", &src, &mut rows);
            assert_eq!(rows.len(), 4);
            page.omit_previous_rule("driver.go", &src, &mut rows);
            assert_eq!(rows.len(), expected);
            assert_eq!(rows[0].0, 2);
        }
    }

    #[test]
    fn a_guard_before_two_distinct_calls_stays_visible() {
        let mut text = String::from("def route(item):\n    if bypass(item):\n        return\n");
        text.push_str(&"    check(item)\n".repeat(32));
        text.push_str("    first_path(item)\n    other_path(item)\n");
        text.push_str(&"trailing_result = None\n".repeat(80));
        let src = OutlineSource::new("dispatcher.py", &text);
        let page = Paging {
            names: HashSet::from(["first_path".to_owned(), "other_path".to_owned()]),
            ..Default::default()
        };
        // A gap already made by compaction must not be filled.
        let mut lines = (1..=src.lines.len())
            .filter(|&n| n != 4)
            .map(|n| (n, OutlineLineType::MatchedLine))
            .collect::<Vec<_>>();
        let mut removed = Vec::new();
        assert!(page.focus(&src, &mut lines, &mut removed));
        assert!(lines.iter().any(|&(n, _)| n == 2));
        assert!(!lines.iter().any(|&(n, _)| n == 4));
        assert!(removed.contains(&100));
    }

    #[test]
    fn a_requested_use_outside_named_bodies_survives_focus() {
        let mut text =
            String::from("def make_invoice():\n    return 1\ndef close_ledger():\n    return 2\n");
        text.push_str(&"process_invoice()\n".repeat(150));
        text.push_str("audit_event(3)\n");
        let src = OutlineSource::new("billing.py", &text);
        for (query, include_use) in [
            ("make_invoice close_ledger", false),
            ("make_invoice close_ledger audit_event", true),
        ] {
            let mut page = Paging {
                compact_first: true,
                ..Default::default()
            };
            page.focus_names(query);
            let mut lines = (1..=src.lines.len())
                .map(|n| (n, OutlineLineType::MatchedLine))
                .collect::<Vec<_>>();
            let mut removed = Vec::new();
            assert!(page.focus(&src, &mut lines, &mut removed));
            assert!(lines.iter().any(|&(n, _)| n == 1));
            assert!(lines.iter().any(|&(n, _)| n == 3));
            assert_eq!(lines.iter().any(|&(n, _)| n == 155), include_use);
            assert_eq!(removed.contains(&155), !include_use);
        }
    }
}
