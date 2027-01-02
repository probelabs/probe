//! Resolve callees of a visible named operation independently of lexical file rank.
use super::*;
use crate::models::LimitedSearchResults;
use crate::search::search_output::{focused_rows, prepared, prepared_lines};

// A standalone call or a predicate gating only standalone calls often
// explains logging rather than the result. Keep assignments, return paths,
// and predicates controlling a state change or exit.
#[derive(Clone, Copy, PartialEq)]
enum Use {
    Branch,
    Value,
    Other,
}

fn usage(n: Node, line: usize) -> Use {
    let mut nodes = vec![n];
    let mut cursor = n.walk();
    while let Some(child) = nodes.pop() {
        let (start, end) = range(child);
        if !(start..=end).contains(&line) || child != n && is_function(child.kind()) {
            continue;
        }
        match child.kind() {
            "return_statement"
            | "return_expression"
            | "short_var_declaration"
            | "declaration"
            | "variable_declarator"
            | "let_declaration"
            | "assignment"
            | "assignment_statement"
            | "assignment_expression" => return Use::Value,
            "if_statement" | "if_expression" | "while_statement" => {
                if child.child_by_field_name("condition").is_some_and(|c| {
                    let (a, b) = range(c);
                    (a..=b).contains(&line)
                }) {
                    let mut branch = vec![child];
                    while let Some(x) = branch.pop() {
                        if matches!(
                            x.kind(),
                            "return_statement"
                                | "return_expression"
                                | "assignment"
                                | "assignment_statement"
                                | "assignment_expression"
                                | "throw_statement"
                                | "raise_statement"
                                | "break_statement"
                                | "continue_statement"
                        ) {
                            return Use::Branch;
                        }
                        branch.extend(x.named_children(&mut cursor));
                    }
                }
            }
            _ => {}
        }
        nodes.extend(child.named_children(&mut cursor));
    }
    Use::Other
}

impl Page<'_> {
    pub(in crate::search) fn follow(
        &self,
        page: &mut LimitedSearchResults,
        allowed: &HashSet<PathBuf>,
        allow_tests: bool,
    ) {
        let tracing = trace::enabled();
        if tracing {
            trace::emit("op", (self.name, page.results.len(), allowed.len()));
        }
        let Some(limits) = page.limits_applied.as_mut() else {
            return;
        };
        if self.cap > PREFIX || page.results.len() >= self.cap || allowed.is_empty() {
            return;
        }
        let mut terms = Vec::new();
        words(self.query, |s| {
            let t = term(s);
            if terms.len() < 16
                && s.len() >= 3
                && !tokenization::is_stop_word(&s.to_lowercase())
                && !terms.contains(&t)
            {
                terms.push(t);
            }
        });
        let mut seen = HashSet::new();
        let mut attempts = 0;
        let mut proposals = Vec::new();
        let mut best = None;
        for hit in page.results.iter().take(12) {
            let path = Path::new(&hit.file);
            if !hit.code.contains(self.name)
                || hit.context_role == Some(ContextRole::Alternative)
                || !allowed.contains(path)
                || !related::direct_path(&self.root, path)
                || !secondary::source(&self.root, &hit.file)
                || !safe_target(path)
            {
                continue;
            }
            let Some((src, tree)) = related::parse(path) else {
                continue;
            };
            let root = tree.root_node();
            if root.has_error() || root.descendant_count() > 64000 {
                continue;
            }
            let visible: HashSet<_> = if prepared(hit) {
                prepared_lines(hit).filter_map(|x| x.0).collect()
            } else {
                focused_rows(hit, &src)
            };
            let mut stack = vec![root];
            let mut cursor = root.walk();
            while let Some(n) = stack.pop() {
                let (a, b) = range(n);
                if a > hit.lines.1 || b < hit.lines.0 {
                    continue;
                }
                if !is_function(n.kind()) {
                    stack.extend(n.named_children(&mut cursor));
                    continue;
                }
                let Some(id) = function_name(n) else { continue };
                if text(id, &src) != self.name
                    || !visible.contains(&range(id).0)
                    || b - a > 300
                    || !seen.insert((path, n.start_byte()))
                {
                    continue;
                }
                if tracing {
                    trace::emit("origin", (&hit.file, a, b));
                }
                attempts += 1;
                if attempts > 4 {
                    return;
                }
                let rows = visible
                    .iter()
                    .filter(|i| (a..=b).contains(*i))
                    .map(|i| i - 1)
                    .collect();
                let owner = evidence::owner(n, &src).0;
                let caller = term_mask(&owner, &terms)
                    | term_mask(
                        path.file_stem().and_then(|s| s.to_str()).unwrap_or(""),
                        &terms,
                    );
                // Compare whole caller/target pairs. Two implementations can
                // call the same helper with different constants.
                let mut batch = Vec::new();
                let mut preferred = None;
                let mut mentions = HashSet::new();
                words(&owner, |w| {
                    if w.len() >= 3
                        && self
                            .query
                            .split(|c: char| !c.is_alphanumeric())
                            .any(|t| t.eq_ignore_ascii_case(w))
                    {
                        mentions.insert(term(w));
                    }
                });
                for d in related::operation(path, &src, n, rows, allowed, allow_tests, &terms) {
                    if tracing {
                        trace::emit(
                            "target",
                            (&d.file, d.lines, d.call_site.as_ref().map(|s| s.line)),
                        );
                    }
                    if (d.node_type != "const_spec"
                        && d.call_site
                            .as_ref()
                            .is_none_or(|s| !visible.contains(&s.line)))
                        || d.lines.1.saturating_sub(d.lines.0) >= 120
                        || d.code.len() > 16384
                        || !safe_target(Path::new(&d.file))
                        || !related::direct_path(path, Path::new(&d.file))
                        || !allowed.contains(Path::new(&d.file))
                        || !secondary::source(&self.root, &d.file)
                        || page.results.iter().any(|r| {
                            r.file == d.file && r.lines.0 <= d.lines.1 && d.lines.0 <= r.lines.1
                        })
                    {
                        continue;
                    }
                    let header = d.code.lines().next().unwrap_or("");
                    let same = header
                        .split(|c: char| !c.is_alphanumeric() && c != '_')
                        .any(|word| word == self.name);
                    if let Some(site) = &d.call_site {
                        let use_of = usage(n, site.line);
                        if !same && use_of == Use::Other {
                            continue;
                        }
                        // Once the target file is already visible, prefer
                        // the decision itself over additional implementation
                        // detail. Allow a short expression or a predicate
                        // controlling a state change in the visible caller.
                        if page.results.iter().any(|r| r.file == d.file)
                            && use_of != Use::Branch
                            && d.code.lines().count() > 3
                        {
                            continue;
                        }
                        let priority = (
                            mentions.len(),
                            caller.count_ones(),
                            (term_mask(header, &terms) & !term_mask(self.name, &terms))
                                .count_ones(),
                            term_mask(&d.code, &terms).count_ones(),
                        );
                        if preferred
                            .as_ref()
                            .is_none_or(|(score, _)| priority > *score)
                        {
                            preferred = Some((priority, d.file.clone()));
                        }
                    }
                    batch.push(d);
                }
                let Some((priority, file)) = preferred else {
                    continue;
                };
                batch.retain(|p| p.file == file);
                batch.sort_by_key(|r| r.lines);
                batch.dedup_by_key(|r| r.lines);
                // On an exact tie, favor the call with supporting declarations
                // in that file, not a different candidate with a larger body.
                let score = (priority, batch.iter().any(|r| r.node_type == "const_spec"));
                if best.is_none_or(|prev| score > prev) {
                    best = Some(score);
                    proposals = batch;
                }
            }
        }
        let mut available = self
            .tokens
            .saturating_sub(limits.total_tokens)
            .min(self.tokens / 4)
            .min(1100);
        if proposals.len() > self.cap - page.results.len() {
            return;
        }
        let mut add = Vec::new();
        for mut d in proposals {
            if d.node_type == "var_spec" {
                d.call_site = None;
            }
            if tracing {
                trace::emit("best", (&d.file, d.lines, limits.total_tokens));
            }
            if d.lines.1 - d.lines.0 >= FULL_LINES || d.code.len() > FULL_BYTES {
                let Some(code) = compact_examples(&mut d, self.query) else {
                    return;
                };
                d.code = code;
                d.matched_lines = None;
            }
            let cost = count_block_tokens(&d.code);
            let Some(left) = available.checked_sub(cost) else {
                return;
            };
            available = left;
            add.push((d, cost));
        }
        for (mut d, cost) in add {
            d.context_role = Some(ContextRole::Related);
            d.rank = Some(
                page.results
                    .iter()
                    .filter_map(|h| h.rank)
                    .max()
                    .unwrap_or(0)
                    + 1,
            );
            limits.total_tokens += cost;
            limits.total_bytes += d.code.len();
            limits.max_results = Some(page.results.len() + 1);
            page.skipped_files
                .retain(|r| r.file != d.file || r.lines.0 < d.lines.0 || r.lines.1 > d.lines.1);
            page.results.push(d);
        }
    }
}

// A long delegate earns a focused excerpt only for explicit input examples.
// Reuse the renderer's ordinary compaction, with source-relative anchors.
fn compact_examples(d: &mut SearchResult, query: &str) -> Option<String> {
    let examples: Vec<_> = query
        .split('`')
        .skip(1)
        .step_by(2)
        .filter(|s| s.len() >= 3)
        .collect();
    let anchors: Vec<_> = d
        .code
        .lines()
        .enumerate()
        .filter_map(|(i, line)| {
            let line = line.trim_start();
            (!line.starts_with("//")
                && !line.starts_with('#')
                && examples.iter().any(|s| line.contains(s)))
            .then_some(i)
        })
        .collect();
    if anchors.is_empty() || anchors.len() > 6 {
        return None;
    }
    d.context_role = Some(ContextRole::Focused);
    d.matched_lines = Some(anchors);
    crate::search::search_output::compact_caller(d, 28, 2400)
}
