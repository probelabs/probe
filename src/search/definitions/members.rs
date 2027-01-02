//! A list such as "decode Header::read Body::read" names declarations.
//! Search the admitted files once, keeping each owner bound to its method.
use super::*;

pub(in crate::search) struct List<'a> {
    targets: Vec<Target<'a>>,
    tentative: bool,
}

#[derive(Clone, Copy)]
struct Target<'a> {
    token: &'a str,
    scope: Option<&'a str>,
    name: &'a str,
}

impl Target<'_> {
    fn lowercase(&self) -> bool {
        self.scope
            .is_some_and(|s| !s.starts_with(char::is_uppercase))
    }

    fn matches(&self, d: &Candidate) -> bool {
        d.name.trim_start_matches('.') == self.name
            && self.scope.is_none_or(|owner| qualified::owner(d) == owner)
    }

    fn unique<'d>(
        &self,
        docs: &'d [Candidate],
        pool: &[&EarlyRankResult],
        sources: &[(usize, String)],
    ) -> Option<&'d Candidate> {
        // A bare name beside a qualified namesake should resolve to a
        // free function when available. Do not count methods against it.
        let free = self.scope.is_none()
            && docs
                .iter()
                .any(|d| d.name == self.name && d.owner.is_empty());
        let mut matches = docs
            .iter()
            .filter(|d| self.matches(d) && (!free || d.owner.is_empty()));
        let d = matches.next()?;
        if matches.next().is_some() || d.ambiguous || d.lexical_owner {
            return None;
        }
        if let Some(scope) = self.scope {
            let m = qualified::Member {
                scope,
                name: self.name,
                token: self.token,
            };
            if !heritage::direct_member(d, &m, true, || {
                let Some(pattern) = retrieval::class_pattern(scope) else {
                    return false;
                };
                let mut files = sources.iter().filter(|(_, src)| pattern.is_match(src));
                files.next().is_some_and(|(i, _)| pool[*i].path == *d.path)
                    && files.next().is_none()
            }) {
                return None;
            }
        }
        Some(d)
    }
}

// Try folding documentation before dropping executable branches. Only
// remove complete syntax nodes on their own lines, never inline comments,
// string contents, attributes or partial block comments. A genuinely large
// body still uses the ordinary slice.
fn folded_body(d: &Candidate) -> Option<String> {
    if d.lines.1 - d.lines.0 < FULL_LINES || d.code.len() > FULL_BYTES {
        return None;
    }
    let mut omit = HashSet::new();
    if let Some((first, last)) = d.docstring {
        if first > d.lines.0 && last < d.lines.1 && last - first >= 4 {
            omit.extend(first..=last);
        }
    }
    let lines: Vec<_> = d.code.lines().collect();
    if lines.len() != d.lines.1 - d.lines.0 + 1 {
        return None;
    }
    if lines.len() - omit.len() + usize::from(!omit.is_empty()) > FULL_LINES {
        d.with_body(|body, src| {
            let mut stack = vec![body];
            while let Some(node) = stack.pop() {
                if matches!(node.kind(), "comment" | "line_comment" | "block_comment") {
                    let (first, last) = support::range(node);
                    if first > d.lines.0 && last < d.lines.1 {
                        let block = &lines[first - d.lines.0..=last - d.lines.0];
                        if block.join("\n").trim() == support::text(node, src).trim() {
                            omit.extend(first..=last);
                        }
                    }
                } else {
                    stack.extend(node.named_children(&mut node.walk()));
                }
            }
            Some(())
        })?;
    }
    if omit.is_empty() {
        return None;
    }
    let rows = (d.lines.0..).zip(lines).filter(|(n, _)| !omit.contains(n));
    let code = super::super::search_output::compact_rows(d.lines, rows);
    (code.lines().count() <= FULL_LINES && code.len() < d.code.len()).then_some(code)
}

impl<'a> List<'a> {
    pub(in crate::search) fn parse(options: &SearchOptions<'a>) -> Option<Self> {
        let [query] = options.queries else {
            return None;
        };
        if options.reranker != "bm25"
            || options.no_merge
            || options.dry_run
            || options.exact
            || options.files_only
            || options.lsp
        {
            return None;
        }
        Self::names(query).or_else(|| Self::instruction(query))
    }

    // Keep qualified names intact when a prose request enumerates
    // them. Extra conditions, callers and filters stay on their own paths.
    fn instruction(query: &'a str) -> Option<Self> {
        if query.len() > 2048 || !query.contains(['.', ':']) {
            return None;
        }
        let text = query.trim();
        let mut words = text
            .strip_suffix(['.', '?'])
            .unwrap_or(text)
            .split_whitespace();
        if !super::instruction(words.next()?) {
            return None;
        }
        let mut targets: Vec<Target<'_>> = Vec::new();
        let mut expect_member = true;
        while let Some(word) = words.next() {
            if targets.is_empty()
                && matches!(
                    word,
                    "how" | "what" | "the" | "behavior" | "of" | "between" | "implementations"
                )
            {
                continue;
            }
            if !expect_member {
                if targets.len() >= 2 && matches!(word, "do" | "work" | "differ") {
                    return words.next().is_none().then_some(Self {
                        targets,
                        tentative: false,
                    });
                }
                if !matches!(word, "and" | "with" | "versus" | "vs") {
                    return None;
                }
                expect_member = true;
                continue;
            }
            // This path already requires a type-like owner. Permit
            // compound lowercase owners even for simple method names.
            let m = qualified::parse(word)?;
            if m.token != word
                || !(m.scope.starts_with(char::is_uppercase) || pair::distinctive(m.scope))
                || targets.len() >= 3
                || targets
                    .iter()
                    .any(|t| t.scope == Some(m.scope) && t.name == m.name)
            {
                return None;
            }
            targets.push(Target {
                token: word,
                scope: Some(m.scope),
                name: m.name,
            });
            expect_member = false;
        }
        (!expect_member && targets.len() >= 2).then_some(Self {
            targets,
            tentative: false,
        })
    }

    fn names(query: &'a str) -> Option<Self> {
        if query.len() > 2048 || !query.contains(['.', ':']) {
            return None;
        }
        let mut targets: Vec<Target<'_>> = Vec::new();
        let words = query.split_whitespace();
        let long = words.clone().nth(3).is_some();
        for (i, word) in words.enumerate() {
            if i >= 12 {
                return None;
            }
            let (scope, name) = if word.contains(['.', ':']) {
                let m = qualified::parse(word)?;
                if m.token != word {
                    return None;
                }
                (Some(m.scope), m.name)
            } else {
                if !pair::operand(word)
                    || super::super::filters::is_filename_like(word)
                    || matches!(
                        word.to_ascii_lowercase().as_str(),
                        "where"
                            | "how"
                            | "why"
                            | "when"
                            | "which"
                            | "what"
                            | "does"
                            | "can"
                            | "is"
                            | "find"
                            | "locate"
                            | "show"
                            | "explain"
                            | "describe"
                    )
                {
                    return None;
                }
                (None, word)
            };
            if long
                && (!scope?.starts_with(char::is_uppercase)
                    || targets.first().is_some_and(|t| t.scope != scope)
                    || targets.iter().any(|t| t.name == name))
            {
                return None;
            }
            if !targets.iter().any(|t| t.scope == scope && t.name == name) {
                targets.push(Target {
                    token: word,
                    scope,
                    name,
                });
            }
        }
        if targets.len() < 2 || targets.iter().all(|t| t.scope.is_none()) {
            return None;
        }
        let tentative = targets.iter().any(Target::lowercase);
        if tentative {
            // Two lowercase properties can denote ordinary data. Require
            // the same explicit owner and both declarations before routing.
            let [a, b] = targets.as_slice() else {
                return None;
            };
            if a.scope? != b.scope? || a.scope?.len() < 3 || a.name.len() < 2 || b.name.len() < 2 {
                return None;
            }
        }
        Some(Self { targets, tentative })
    }

    // An exact declaration is useful even when the owner cannot be
    // verified across modules. Require evidence for BOTH operands. If a
    // method is overloaded across owners, only a unique class containing
    // the entire requested pair can distinguish it. Count all matches
    // before checking eligibility, so a hidden duplicate cannot decide it.
    fn declarations<'d>(
        &self,
        docs: &'d [Candidate],
        verified: &[Option<&'d Candidate>],
    ) -> Option<Vec<&'d Candidate>> {
        let [a, b] = self.targets.as_slice() else {
            return None;
        };
        let mut pair = Vec::new();
        for ((target, other), known) in [(a, b), (b, a)].into_iter().zip(verified) {
            if let Some(d) = known {
                pair.push(*d);
                continue;
            }
            let scope = target.scope?;
            let owners: HashSet<_> = docs
                .iter()
                .filter(|o| other.matches(o))
                .map(|o| (&o.path, o.owner_range))
                .collect();
            let mut matches = docs.iter().filter(|d| {
                target.matches(d)
                    && (other.scope != Some(scope) || owners.contains(&(&d.path, d.owner_range)))
            });
            let d = matches.next()?;
            if matches.next().is_some() {
                return None;
            }
            let member = qualified::Member {
                scope,
                name: target.name,
                token: target.token,
            };
            if !d.eligible
                || d.test
                || d.lexical_owner
                || d.ambiguous
                || !heritage::listed_member(d, &member)
            {
                return None;
            }
            pair.push(d);
        }
        if pair[0].path == pair[1].path
            && pair[0].lines.0 <= pair[1].lines.1
            && pair[1].lines.0 <= pair[0].lines.1
        {
            // The paging cache identifies a result by file and line range.
            // Do not lose a second method on the same line.
            return None;
        }
        Some(pair)
    }

    pub(in crate::search) fn plan(&self) -> (Intent, String) {
        let mut terms = Vec::new();
        let mut atoms = Vec::new();
        for &Target { scope, name, .. } in &self.targets {
            for id in scope.into_iter().chain([name]) {
                let atom = format!("\"{id}\"");
                if !atoms.contains(&atom) {
                    atoms.push(atom);
                }
                words(id, |word| {
                    let stem = term(word);
                    if terms.len() < 16 && !terms.contains(&stem) {
                        terms.push(stem);
                    }
                });
            }
        }
        (
            Intent {
                terms,
                identifier: None,
                forced: false,
                question: true,
                plain_name: false,
                actions: HashSet::new(),
                related: HashMap::new(),
            },
            atoms.join(" OR "),
        )
    }

    pub(in crate::search) fn select(
        &self,
        intent: &Intent,
        files: &[EarlyRankResult],
        indices: &HashMap<String, usize>,
        options: &SearchOptions<'_>,
        single_root: bool,
    ) -> Option<(Vec<SearchResult>, Vec<String>)> {
        // Require a hit on the owner (or the bare name) before spending
        // the bounded AST budget. Common methods alone can match thousands of files.
        let anchors: Vec<_> = self
            .targets
            .iter()
            .map(|target| {
                indices
                    .get(&target.scope.unwrap_or(target.name).to_lowercase())
                    .copied()
            })
            .collect::<Option<_>>()?;
        // Admit all the files for each name or none. Spend the existing
        // scan budget on the most specific owners first. A broad bare
        // operand must not displace an independently resolvable method.
        let mut per_target: Vec<_> = anchors
            .iter()
            .enumerate()
            .map(|(i, index)| {
                let matching: Vec<_> = files
                    .iter()
                    .filter(|file| {
                        file.match_info.content_matches.contains_key(index)
                            && file
                                .path
                                .extension()
                                .and_then(|s| s.to_str())
                                .is_some_and(|ext| get_language_impl(ext).is_some())
                    })
                    .collect();
                (i, matching)
            })
            .collect();
        per_target.sort_by_key(|(i, matches)| (self.targets[*i].scope.is_none(), matches.len()));
        let mut pool: Vec<&EarlyRankResult> = Vec::new();
        let mut admitted = vec![false; self.targets.len()];
        for (i, matches) in &per_target {
            let i = *i;
            let prior = pool.len();
            if matches.len() > retrieval::SCAN_FILES {
                continue;
            }
            for &file in matches {
                if !pool.iter().any(|f| f.path == file.path) {
                    pool.push(file);
                }
            }
            if !retrieval::can_scan_members(&pool) {
                pool.truncate(prior);
                continue;
            }
            admitted[i] = true;
        }
        let sources = retrieval::member_sources(&pool)?;
        let mut relevant = Vec::new();
        for (i, _) in &per_target {
            let i = *i;
            if !admitted[i] {
                continue;
            }
            let target = self.targets[i];
            let prior = relevant.len();
            for (index, src) in &sources {
                if src.contains(target.name)
                    && target.scope.is_none_or(|owner| src.contains(owner))
                    && !relevant.contains(index)
                {
                    relevant.push(*index);
                }
            }
            if relevant.len() > retrieval::IDENTIFIER_AST_FILES {
                admitted[i] = false;
                relevant.truncate(prior);
            }
        }
        let docs: Vec<_> = relevant
            .into_par_iter()
            .flat_map_iter(|i| {
                candidates_in_source(pool[i], &sources[i].1, intent, options.allow_tests)
            })
            .collect();

        let verified: Vec<_> = self
            .targets
            .iter()
            .zip(&admitted)
            .map(|(target, ok)| {
                (*ok && !self.tentative)
                    .then(|| target.unique(&docs, &pool, &sources))
                    .flatten()
                    .filter(|d| d.eligible)
            })
            .collect();
        let long = self.targets.len() > 3;
        let literal_use = || {
            sources.iter().any(|(_, src)| {
                self.targets
                    .iter()
                    .all(|t| src.contains(t.token.strip_suffix("()").unwrap_or(t.token)))
            })
        };
        // An inline method can have an out-of-class overload in the same
        // file or a sibling. A long list cannot safely use only the first
        // path, or skip the declaration check on a directory search.
        if long && (!single_root || !admitted.iter().all(|ok| *ok) || literal_use()) {
            return None;
        }
        if single_root
            && (long || options.path.is_file())
            && admitted.iter().all(|ok| *ok)
            && self
                .targets
                .iter()
                .all(|t| t.scope == self.targets[0].scope)
        {
            if let Some(scope) = self.targets[0].scope {
                let names: Vec<_> = self.targets.iter().map(|t| t.name).collect();
                let external = docs
                    .iter()
                    .any(|d| names.iter().any(|name| qualified::external(d, scope, name)));
                if (external || verified.iter().any(Option::is_none)) && (long || !literal_use()) {
                    if let Some(hits) =
                        qualified::declarations(&docs, scope, &names, intent, options)
                    {
                        return Some((hits, Vec::new()));
                    }
                }
                // Never silently present only an inline overload as verified.
                if external {
                    return None;
                }
            }
        }
        if long {
            // Individually unique methods can still belong to different
            // classes with the same name.
            let mut known = verified.iter().flatten();
            let first = known.next()?;
            if known.any(|other| !first.same_type(other)) {
                return None;
            }
        }
        let declarations = if admitted.iter().all(|ok| *ok) && verified.iter().any(Option::is_none)
        {
            self.declarations(&docs, &verified)
        } else {
            None
        };
        // An imported class or ordinary value may have the same spelling.
        // When neither binding is verified, keep a file using both literal
        // paths in the lexical results instead of replacing it with guesses.
        if declarations.is_some() && verified.iter().all(Option::is_none) && literal_use() {
            return None;
        }
        if self.tentative && declarations.is_none() {
            return None;
        }
        let mut expansions = Vec::new();
        let mut missing = Vec::new();
        let mut out = Vec::new();
        let mut delivered: Vec<&Candidate> = Vec::new();
        // A preview must not displace an already verified result on page one.
        let mut order: Vec<_> = (0..self.targets.len()).collect();
        order.sort_by_key(|&i| verified[i].is_none());
        for i in order {
            let Some(d) = verified[i].or_else(|| declarations.as_ref().map(|pair| pair[i])) else {
                missing.push(self.targets[i].token.to_owned());
                continue;
            };
            if delivered.iter().any(|other| std::ptr::eq(*other, d)) {
                // A bare and a qualified spelling can denote the same method.
                continue;
            }
            if out.iter().any(|hit| roots::overlaps(hit, &d.path, d.lines)) {
                // Two different methods can share one physical line. The
                // session has a single key for that range.
                missing.push(self.targets[i].token.to_owned());
                continue;
            }
            delivered.push(d);
            let mut hit = result(d, ContextRole::Support, intent);
            let tight = !fits(&hit.code, options);
            if let Some(slice) = selector::slice_hit(&hit, intent, tight) {
                if let Some(code) = folded_body(d) {
                    expansions.push((out.len(), code));
                }
                hit = slice;
                hit.context_role = Some(ContextRole::Focused);
            } else {
                hit.context_role = Some(ContextRole::Primary);
            }
            if verified[i].is_none() {
                qualified::mark_candidates(std::slice::from_mut(&mut hit));
            }
            hit.rank = Some(out.len() + 1);
            out.push(hit);
        }
        // Never spend another requested target's share of the page.
        for (index, code) in expansions {
            // A dense replacement may fit as raw source but consume the
            // rest of the rendered response. Limit this optional expansion
            // to one share of the requested source budget.
            if options
                .max_tokens
                .is_none_or(|n| count_block_tokens(&code) <= n / out.len())
                && options
                    .max_bytes
                    .is_none_or(|n| code.len() <= n / out.len())
                && fits_page(&out, Some(index), &code, options)
            {
                out[index].code = code;
            }
        }
        (!out.is_empty()).then_some((out, missing))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_identifiers_only() {
        assert_eq!(
            List::names("decode Header::read Body.read()")
                .unwrap()
                .targets
                .into_iter()
                .map(|t| (t.scope, t.name))
                .collect::<Vec<_>>(),
            vec![
                (None, "decode"),
                (Some("Header"), "read"),
                (Some("Body"), "read")
            ]
        );
        for q in [
            "Packet.read",
            "Header::read Header.read()",
            "decode bytes",
            "a.b c",
            "a.b C.read",
            "a::b C.read",
            "Owner.read NOT",
            "why Owner.read",
            "Owner.read callers",
            "Owner.read note.md",
            "Owner.read Foo.rs",
            "Owner.read lang:go",
            "Owner.read x()",
            "Owner.read x y z",
            "Owner.read 'x'",
            "Owner.read \"x\"",
            "A.run() B.run?",
            "Owner.run AND Other.call",
        ] {
            assert!(List::names(q).is_none(), "{q}");
        }
    }
}
