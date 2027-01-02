//! Add a bounded call path after ranking. Only evidence reachable from a
//! visible statement counts. Never infer a binding from a matching name alone.
use super::*;

fn present(out: &[SearchResult], hit: &SearchResult) -> bool {
    out.iter()
        .any(|r| r.file == hit.file && r.lines.0 == hit.lines.0)
}

pub(super) fn callable(r: &SearchResult) -> bool {
    r.node_type.contains("function")
        || r.node_type.contains("method")
        || matches!(
            r.node_type.as_str(),
            "export_statement" | "lexical_declaration" | "decorated_definition"
        )
}

// The binder has established the edge. Check the actual call, since
// a value-producing function can also be invoked in a discarded statement.
pub(super) fn value_call(
    seed: &Candidate,
    via: &SearchResult,
    target: &SearchResult,
) -> Option<bool> {
    let line = target.call_site.as_ref()?.line;
    if Path::new(&via.file) != seed.path.as_path() || via.file != target.file {
        return None;
    }
    let (src, tree) = seed.snapshot()?;
    let caller = support::focus_node(tree.root_node(), via.lines)?;
    let callee = support::focus_node(tree.root_node(), target.lines)?;
    if caller.has_error()
        || callee.has_error()
        || !via.code.contains(support::text(caller, src))
        || !target.code.contains(support::text(callee, src))
    {
        return None;
    }
    let name = support::text(function_name(callee)?, src);
    let body = caller.child_by_field_name("body")?;
    let mut stack = vec![body];
    let mut found = None;
    while let Some(n) = stack.pop() {
        let (start, end) = support::range(n);
        if line < start || line > end || n != body && within::nested_function(n) {
            continue;
        }
        if matches!(n.kind(), "call_expression" | "call")
            && start == line
            && n.child_by_field_name("function")
                .is_some_and(|f| support::text(f, src) == name)
        {
            if found.replace(n).is_some() {
                return None;
            }
        }
        stack.extend(related::commonjs::named(n));
    }
    consumed(found?, body, src, true)
}

// Follow at most one local initializer, and only through immutable bindings.
// An identifier inside a nested callback or a later assignment is insufficient.
fn consumed(mut expr: Node, body: Node, src: &str, local: bool) -> Option<bool> {
    while expr != body {
        let parent = expr.parent()?;
        if parent.child_by_field_name("condition") == Some(expr)
            || matches!(parent.kind(), "return_statement" | "return_expression")
            || parent == body
                && body.parent()?.kind() == "function_item"
                && expr.next_named_sibling().is_none()
                && expr.kind() != "expression_statement"
        {
            return Some(true);
        }
        match parent.kind() {
            "binary_expression"
            | "unary_expression"
            | "expression_list"
            | "not_operator"
            | "boolean_operator"
            | "comparison_operator"
            | "await"
            | "parenthesized_expression"
            | "try_expression"
            | "await_expression" => expr = parent,
            "let_declaration" | "variable_declarator"
                if local && parent.child_by_field_name("value") == Some(expr) =>
            {
                let (id, decl) = if parent.kind() == "let_declaration" {
                    if related::commonjs::named(parent).any(|n| n.kind() == "mutable_specifier") {
                        return None;
                    }
                    (parent.child_by_field_name("pattern")?, parent)
                } else {
                    let decl = parent.parent()?;
                    if decl.child(0)?.kind() != "const" {
                        return None;
                    }
                    (parent.child_by_field_name("name")?, decl)
                };
                if decl.parent() != Some(body) || id.kind() != "identifier" {
                    return None;
                }
                // Only a direct guard or returned expression in this block
                // may consume the binding. Do not cross a second declaration.
                let mut stack = related::commonjs::named(body)
                    .filter(|n| n.start_byte() >= decl.end_byte())
                    .collect::<Vec<_>>();
                stack.reverse();
                while let Some(n) = stack.pop() {
                    if n.kind() == "identifier" && support::text(n, src) == support::text(id, src) {
                        return consumed(n, body, src, false);
                    }
                    if !within::nested_function(n)
                        && !matches!(n.kind(), "block" | "statement_block")
                    {
                        let start = stack.len();
                        stack.extend(related::commonjs::named(n));
                        stack[start..].reverse();
                    }
                }
                return None;
            }
            _ => return None,
        }
    }
    Some(matches!(body.parent()?.kind(), "arrow_function" | "lambda"))
}

pub(super) fn complete(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    allowed: &HashSet<PathBuf>,
    allow_tests: bool,
    primary: u16,
    visible: Option<&[usize]>,
) {
    if !intent.question || intent.identifier.is_some() {
        return;
    }
    let covered = out[1..]
        .iter()
        .fold(primary, |bits, r| bits | term_mask(&r.code, &intent.terms));
    let mut seen = covered;
    let uncovered = |code: &str| term_mask(code, &intent.terms) & !seen;
    let best = &docs[0];

    // A local wrapper may cross an import, and an imported wrapper can
    // delegate to a second module. Visit at most two short, intact wrappers,
    // keep one further definition and never recurse from it.
    let next = out[1..]
        .iter()
        .filter(|r| {
            callable(r)
                && r.lines.1 - r.lines.0 < 12
                && r.code.lines().count() == r.lines.1 - r.lines.0 + 1
                && r.code.contains('(')
                && !r.code.contains(" omitted ...")
        })
        .take(2)
        .flat_map(|wrapper| {
            related::dependencies_with_local(
                wrapper,
                None,
                allowed,
                allow_tests,
                &intent.terms,
                &[],
            )
        })
        .filter(|r| {
            // A guard may use only concepts already named by the call.
            // Keep a short implementation when its public name repeats
            // several query terms and the body actually branches.
            if r.node_type == "var_declaration" && r.file.ends_with(".go") {
                return !present(out, r) && r.code.len() <= 512 && r.lines.1 - r.lines.0 < 8;
            }
            callable(r)
                && !present(out, r)
                && r.code.len() <= FULL_BYTES
                && (uncovered(&r.code) != 0
                    || r.lines.1 - r.lines.0 <= 8
                        && term_mask(r.code.lines().next().unwrap_or_default(), &intent.terms)
                            .count_ones()
                            >= 2
                        && r.code.lines().any(|l| l.trim_start().starts_with("if ")))
        })
        .max_by_key(|r| {
            (
                uncovered(&r.code).count_ones(),
                std::cmp::Reverse(r.code.len()),
            )
        });
    if let Some(r) = next {
        seen |= term_mask(&r.code, &intent.terms);
        out.push(r);
    }
    let uncovered = |code: &str| term_mask(code, &intent.terms) & !seen;

    // Receiver calls within the same package have no import declaration.
    // Require the visible selector, its concrete receiver and an unambiguous
    // method in the filtered package. Never connect an interface by name.
    if best.path.extension().is_some_and(|e| e == "go") && !best.owner.is_empty() {
        let peer = docs
            .iter()
            .skip(1)
            .take(CANDIDATE_FILES)
            .filter(|d| {
                !d.test
                    && !d.ambiguous
                    && d.path != best.path
                    && d.owner == best.owner
                    && d.path.parent() == best.path.parent()
                    && d.code.len() <= FULL_BYTES
                    && uncovered(&d.code) != 0
                    // A long implementation may mention a term only in an
                    // incidental branch. Require an explicit operation match.
                    && (d.lines.1-d.lines.0 < 12 || term_mask(&d.name, &intent.terms) != 0)
                    && best.calls.iter().any(|(name, member, line)| {
                        *member
                            && name == &d.name
                            && visible.is_none_or(|lines| lines.contains(line))
                    })
            })
            .take(2)
            .find(|d| {
                related::peer::go_method(
                    &best.path,
                    best.lines,
                    &d.path,
                    d.lines,
                    allowed,
                    allow_tests,
                )
            });
        if let Some(doc) = peer {
            let hit = result(doc, ContextRole::Support, intent);
            if !present(out, &hit) {
                seen |= term_mask(&hit.code, &intent.terms);
                out.push(hit);
            }
        }
    }

    caller(out, docs, intent, allowed, allow_tests, best, seen);
}

pub(super) fn caller(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    allowed: &HashSet<PathBuf>,
    allow_tests: bool,
    best: &Candidate,
    seen: u16,
) {
    // Look upstream for a compact policy in another file. Resolve the
    // candidate's import back to this exact declaration before including it.
    if best.test || best.ambiguous || best.name.is_empty() {
        return;
    }
    let uncovered = |code: &str| term_mask(code, &intent.terms) & !seen;
    let mut callers = docs
        .iter()
        .skip(1)
        .take(CANDIDATE_FILES)
        .filter(|d| {
            !d.test
                && !d.ambiguous
                && d.path != best.path
                && d.code.len() <= FULL_BYTES
                && !out
                    .iter()
                    .any(|r| Path::new(&r.file) == d.path.as_path() && r.lines.0 == d.lines.0)
                && d.calls
                    .iter()
                    .any(|(name, member, _)| name == &best.name && d.can_call(best, *member))
        })
        .filter(|d| {
            // A policy must add evidence in its own name or a guard.
            // A coincidental occurrence in its setup is insufficient.
            uncovered(&d.name) != 0
                || d.code.lines().any(|l| {
                    let l = l.trim_start();
                    ["if ", "if(", "match ", "switch ", "case ", "elif "]
                        .iter()
                        .any(|prefix| l.starts_with(prefix))
                        && uncovered(l) != 0
                })
        })
        .take(2);
    if let Some(caller) = callers.find(|d| {
        if !best.owner.is_empty()
            && best.path.extension().is_some_and(|e| e == "go")
            && d.path.parent() == best.path.parent()
            && best.owner == d.owner
            && d.calls
                .iter()
                .any(|(name, member, _)| *member && name == &best.name)
        {
            return related::peer::go_method(
                &d.path,
                d.lines,
                &best.path,
                best.lines,
                allowed,
                allow_tests,
            );
        }
        let source = result(d, ContextRole::Support, intent);
        related::dependencies_with_local(&source, None, allowed, allow_tests, &intent.terms, &[])
            .iter()
            .any(|r| Path::new(&r.file) == best.path.as_path() && r.lines.0 == best.lines.0)
    }) {
        let mut hit = result(caller, ContextRole::Support, intent);
        // A broad policy can contain unrelated operations. Anchor on the
        // verified calls and let the existing dependency walk recover guards.
        if caller.lines.1 - caller.lines.0 >= 24 || caller.code.len() > 1600 {
            let mut lines = vec![0];
            lines.extend(
                caller
                    .calls
                    .iter()
                    .filter_map(|(name, _, line)| (name == &best.name).then_some(*line)),
            );
            lines.extend(
                caller
                    .code
                    .lines()
                    .enumerate()
                    .filter_map(|(i, l)| {
                        let l = l.trim_start();
                        (!l.starts_with(['/', '#', '*']) && uncovered(l) != 0).then_some(i)
                    })
                    .take(2),
            );
            lines.sort_unstable();
            lines.dedup();
            hit.context_role = Some(ContextRole::Focused);
            hit.matched_lines = Some(lines);
            hit.code = super::super::search_output::compact_outline(&hit, true);
            // Stop if a distant caller still needs an entire page after
            // compaction. It remains eligible for a later search.
            if hit.code.lines().count() > FULL_LINES || hit.code.len() > FULL_BYTES {
                return;
            }
            hit.context_role = Some(ContextRole::Support);
            hit.matched_lines = None;
        }
        out.push(hit);
    }
}

// Distinguish a file chosen for its own evidence from an actual resolved
// dependency. A visible name or type is a ranking feature only.
struct Secondary<'a> {
    doc: &'a Candidate,
    body: u16,
    signature: u16,
    owner: u16,
    named: bool,
    type_hit: bool,
    branch: bool,
    guards: usize,
}

impl Secondary<'_> {
    fn utility(&self, best: &Candidate, covered: u16, round: usize) -> Option<f64> {
        let Self {
            doc,
            body,
            signature,
            named,
            branch,
            guards,
            type_hit,
            owner,
        } = *self;
        let novel = (body & !covered).count_ones();
        let agreement = (body | signature).count_ones();
        let new_terms = ((body | signature) & !covered).count_ones();
        // A compound question may score one policy much higher than
        // the other. Require two independent new concepts and an
        // actual decision before admitting a lower-ranked body.
        if !named
            && (doc.score < best.score * 0.60 || doc.path.parent() != best.path.parent())
            && owner == 0
            && !(branch && new_terms >= 2 && agreement >= 3)
        {
            return None;
        }
        if !named
            && ((!branch || round > 0) && novel < 2
                || doc.name_hits < 1. && agreement < 4 && owner == 0)
        {
            return None;
        }
        if novel == 0
            && (round > 0
                || !(type_hit && agreement >= 3
                    || named && branch
                    || doc.distinguishes_cases
                    || doc.name_hits >= 2.
                        && agreement >= 3
                        && branch
                        && doc.score >= best.score * 0.75))
        {
            return None;
        }
        if !named && !doc.distinguishes_cases && doc.name == best.name && doc.scope_score < 1. {
            return None;
        }
        let value = (2 * novel + agreement.min(5) + 3 * u32::from(named) + u32::from(branch))
            as f64
            + 3. * doc.score / best.score.max(1.);
        // Once there is a matching selector, prefer its substantive
        // implementation over a short accessor that repeats the name.
        let boost = if type_hit && agreement >= 3 {
            2.5
        } else if named && branch {
            1.6 + guards as f64 * 0.2
        } else {
            1.
        };
        let cost = 1. + doc.code.len().min(FULL_BYTES) as f64 / 6000.;
        Some(boost * value / cost)
    }
}

// Prose questions often describe both sides of a boundary. Search the ranked
// pool for a second implementation with independent evidence. This is a
// retrieval decision only: a shared name does not establish a call edge.
pub(super) fn expand_files(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    allowed: &HashSet<PathBuf>,
    options: &SearchOptions<'_>,
    visible: Option<&[usize]>,
    mut covered: u16,
    origins: Option<&mut Vec<selector::Origin>>,
) -> (u16, Option<adjacent::Targets>) {
    let joint = origins.is_some();
    let best = &docs[0];
    if best.test || intent.terms.len() < 3 || intent.identifier.is_some() || intent.forced {
        return (covered, None);
    }
    let mut available = if joint {
        4
    } else {
        options
            .max_results
            .unwrap_or(usize::MAX)
            .saturating_sub(out.len())
    };
    if available == 0 {
        return (covered, None);
    }
    let names = adjacent::targets(best, visible);
    if let Some(hit) = adjacent::neighboring_function(best, &names, intent, allowed, out) {
        covered |= term_mask(&hit.code, &intent.terms);
        out.push(hit);
        available -= 1;
        if let Some(tags) = origins {
            tags.push(selector::Origin::Related);
        }
    }
    let mut candidates = Vec::new();
    for doc in docs.iter().skip(1).take(96) {
        if doc.test
            || doc.ambiguous
            || doc.path == best.path
            || doc.code.len() > 24 * 1024
            || doc.lines.1 - doc.lines.0 > 300
            || !allowed.contains(doc.path.as_path())
            || out.iter().any(|r| {
                Path::new(&r.file) == doc.path.as_path()
                    && (!joint || r.lines.0 <= doc.lines.1 && doc.lines.0 <= r.lines.1)
            })
        {
            continue;
        }
        // Leave competing implementations to the alternative renderer,
        // which preserves ambiguity and the navigation target.
        if doc.name == best.name && doc.owner == best.owner {
            continue;
        }
        let owner = term_mask(&doc.owner, &intent.terms);
        let type_hit = names.types.contains(doc.owner.as_str()) && doc.owner != best.owner;
        let named = names.calls.contains(doc.name.as_str()) && doc.name != best.name || type_hit;
        if !named
            && (doc.score < best.score * 0.38
                || doc.path.extension() != best.path.extension()
                    && doc.path.parent() != best.path.parent())
        {
            continue;
        }
        let (body, branch) = siblings::body_evidence(doc, intent);
        if body == 0 {
            continue;
        }
        let signature = term_mask(&doc.signature, &intent.terms) | owner;
        let topical = doc.name_hits >= 1. || doc.scope_score >= 1. || doc.doc_hits >= 2;
        if !(type_hit && (body | owner).count_ones() >= 2
            || named && topical
            || branch && (owner != 0 || topical) && (signature | body).count_ones() >= 2
            || doc.distinguishes_cases
            || doc.name_hits >= 2. && body.count_ones() >= 2)
        {
            continue;
        }
        // Prefer a rule with several independent outcomes over an accessor
        // checking all of the same fields in one expression.
        let guards = doc
            .code
            .lines()
            .filter(|l| {
                let text = l.trim_start();
                ["if ", "case ", "elif ", "else if "]
                    .iter()
                    .any(|p| text.starts_with(p))
            })
            .take(4)
            .count();
        candidates.push(Secondary {
            doc,
            body,
            signature,
            named,
            branch,
            guards,
            type_hit,
            owner,
        });
    }
    // Bounded marginal gain. The first file can explain an already mentioned
    // predicate. A third file must contribute a new term to the visible body.
    let mut added = Vec::new();
    for round in 0..2.min(available) {
        let selected = candidates
            .iter()
            .filter(|c| {
                !out.iter().any(|r| {
                    Path::new(&r.file) == c.doc.path.as_path()
                        && (!joint || r.lines.0 <= c.doc.lines.1 && c.doc.lines.0 <= r.lines.1)
                })
            })
            .filter_map(|c| Some((c.utility(best, covered, round)?, c.doc)))
            .max_by(|a, b| a.0.total_cmp(&b.0));
        let Some((_, doc)) = selected else { break };
        let mut hit = result(doc, ContextRole::Support, intent);
        // Materialize a real outline before counting new terms, so that a
        // distant, hidden mention cannot suppress the next decision.
        if hit.code.len() > FULL_BYTES || hit.lines.1 - hit.lines.0 >= FULL_LINES {
            let mut hits = vec![hit];
            budget_context(&mut hits, options, intent);
            let Some(excerpt) = hits.pop() else { break };
            hit = excerpt;
        }
        covered |= term_mask(&hit.code, &intent.terms);
        added.push(out.len());
        out.push(hit);
        available -= 1;
    }
    if available == 0 || added.is_empty() {
        return (covered, Some(names));
    }
    // Expand one more verified edge from an intact secondary seed. Never
    // resolve from a synthetic outline whose offsets no longer map to source.
    let next = added
        .into_iter()
        .map(|i| &out[i])
        .filter(|r| {
            r.lines.1 - r.lines.0 < FULL_LINES
                && r.code.lines().count() == r.lines.1 - r.lines.0 + 1
        })
        .flat_map(|r| {
            let mut local = support::supporting_context_with_ranking(
                Path::new(&r.file),
                r.lines,
                options.allow_tests,
                None,
                true,
                true,
            );
            let imports = related::dependencies_with_local(
                r,
                None,
                allowed,
                options.allow_tests,
                &intent.terms,
                &local,
            );
            local.extend(imports);
            local
        })
        .filter(|r| {
            !present(out, r) && r.code.len() <= FULL_BYTES && r.lines.1 - r.lines.0 < FULL_LINES
        })
        .filter_map(|r| {
            let bits = term_mask(&r.code, &intent.terms);
            let new = (bits & !covered).count_ones();
            (new > 0
                || bits.count_ones() >= 2 && r.lines.1 - r.lines.0 < 12
                || r.call_site.is_some()
                    && r.lines.1 - r.lines.0 < 24
                    && r.code.lines().any(|l| l.trim_start().starts_with("throw ")))
            .then_some((new, bits, r))
        })
        .max_by_key(|(new, bits, r)| (*new, bits.count_ones(), std::cmp::Reverse(r.code.len())));
    if let Some((_, bits, hit)) = next {
        covered |= bits;
        out.push(hit);
    }
    (covered, Some(names))
}

// An identifier broken into words must not corroborate itself. Once the
// requested operation and its call are visible, a lexical match in another
// file needs independent evidence before it can seed a second neighborhood.
pub(super) struct Focus<'a> {
    words: Vec<&'a str>,
    names: adjacent::Targets,
}

impl<'a> Focus<'a> {
    pub(super) fn new(
        best: &Candidate,
        names: adjacent::Targets,
        options: &'a SearchOptions<'_>,
    ) -> Option<Self> {
        let [q] = options.queries else { return None };
        let words = roots::words_of(q);
        if !words.contains(&best.name.as_str())
            || !words.iter().any(|&word| {
                word != best.name
                    && names.calls.contains(word)
                    && (pair::distinctive(word) || pair::distinctive(&best.name))
            })
        {
            return None;
        }
        Some(Self { words, names })
    }

    pub(super) fn independent(&self, primary: &Candidate, other: &Candidate) -> bool {
        primary.path == other.path
            || self.names.calls.contains(&other.name)
            || self.names.types.contains(&other.owner)
            || self.words.contains(&other.name.as_str())
            || self.words.contains(&other.owner.as_str())
            || other.code.contains(&primary.name)
            || primary
                .links
                .iter()
                .any(|(p, n, _)| p == &other.path && *n == other.lines.0)
    }
}

// Small adapters often implement the behavior with one expression. They lack
// guards and can trail a much longer caller in BM25. Sample distinct operations
// in rank order. Do not turn a matching name into a claimed graph edge.
pub(super) fn short_operations(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
    mut covered: u16,
    joint: bool,
    focus: Option<&Focus<'_>>,
) -> u16 {
    if !intent.question || intent.identifier.is_some() || intent.terms.len() < 3 || docs[0].test {
        return covered;
    }
    let mut remaining = if joint {
        4
    } else {
        options
            .max_results
            .unwrap_or(usize::MAX)
            .saturating_sub(out.len())
            .min(4)
    };
    let mut lines_left = 24;
    for (i, d) in docs.iter().take(12).enumerate().skip(1) {
        if remaining == 0 {
            break;
        }
        let size = d.lines.1 - d.lines.0 + 1;
        if d.test
            || d.ambiguous
            || size > 10
            || size > lines_left
            || d.code.len() > 900
            // A qualified out-of-line implementation needs independent
            // declaration resolution. Preserve reverse edges for the
            // continuation that can include the importing caller.
            || d.name.contains("::")
            || d.name == docs[0].name
            || d.path == docs[0].path && d.calls.iter().any(|(name, _, _)| name == &docs[0].name)
            || d.score <= 0.
            || docs[..i]
                .iter()
                .any(|earlier| earlier.name == d.name)
            || out.iter().any(|r| {
                Path::new(&r.file) == d.path.as_path()
                    && r.lines.0 <= d.lines.1
                    && d.lines.0 <= r.lines.1
            })
        {
            continue;
        }
        let (body, _) = siblings::body_evidence(d, intent);
        let terms =
            body | term_mask(&d.signature, &intent.terms) | term_mask(&d.owner, &intent.terms);
        if terms == 0
            || body == 0 && d.name_hits < 1. && d.doc_hits < 2
            || terms.count_ones() < 2 && d.name_hits < 1. && d.scope_hits == 0 && d.doc_hits < 2
        {
            continue;
        }
        if terms & !covered == 0
            && (focus.is_some_and(|f| !f.independent(&docs[0], d))
                || d.score < docs[0].score * 0.32
                || terms.count_ones() == 1 && d.name_hits < 1.0)
        {
            continue;
        }
        out.push(result(d, ContextRole::Support, intent));
        remaining -= 1;
        lines_left -= size;
        covered |= terms;
    }
    covered
}
// Two implementations can share a signature yet have different defaults.
// Include the last outcome of a close alternative, preserving its role and
// source coordinates so the complete body stays available for extraction.
pub(super) fn outcome(hit: &mut SearchResult, doc: &Candidate) {
    let size = doc.lines.1 - doc.lines.0 + 1;
    if size <= 6 && doc.code.len() <= 480 {
        hit.code.clone_from(&doc.code);
        hit.matched_lines = Some(Vec::new());
        return;
    }
    if !(7..=300).contains(&size) || doc.code.len() > 24 * 1024 {
        return;
    }
    let rows: Vec<_> = doc.code.lines().collect();
    let Some(exit) = rows.iter().rposition(|s| {
        let s = s.trim_start();
        matches!(s.trim_end(), "return" | "return;")
            || ["return ", "return(", "throw ", "raise ", "yield "]
                .iter()
                .any(|p| s.starts_with(p))
    }) else {
        return;
    };
    if exit + 8 < size {
        return;
    }
    // Show a contiguous exit including its guard and any closing braces.
    // Do not reparse an incomplete snippet or expand dependencies from a
    // competing definition. A large or unterminated tail stays a signature.
    let header = doc.signature.lines().count();
    if header == 0 || header > 10 || rows.len() != size {
        return;
    }
    let start = exit.saturating_sub(3);
    let code = if start <= header + 1 {
        doc.code.clone()
    } else {
        format!(
            "{}\n... {} lines omitted ...\n{}",
            rows[..header].join("\n"),
            start - header,
            rows[start..].join("\n")
        )
    };
    if code.len() <= 1200 {
        if code == doc.code {
            hit.matched_lines = Some(Vec::new());
        }
        hit.code = code;
    }
}

// A question can ask when an operation is invoked as well as what it does.
// Find one independently relevant use, including calls in bodies too large
// for the ordinary local binding pass. A selector can be ambiguous, so this
// is never labeled as a resolved caller. Anchor the excerpt on the actual
// AST invocation and let the outline recover its guard and arguments.
pub(super) fn upstream(out: &mut Vec<SearchResult>, docs: &[Candidate], intent: &Intent) {
    let best = &docs[0];
    if best.name.len() < 7 || best.ambiguous || intent.terms.len() < 3 {
        return;
    }
    let candidates = docs.iter().skip(1).take(48).filter(|d| {
        !d.test
            && !d.ambiguous
            // Local low-evidence wrappers belong with their importing
            // caller on continuation. Avoid consuming their session entry.
            && (d.path!=best.path || d.name_hits>=2. || d.distinguishes_cases)
            && d.score >= best.score * 0.30
            && d.path.extension() == best.path.extension()
            && d.frequency.iter().filter(|&&f| f > 0.).count() >= 3
            && d.code.len() <= 96 * 1024
            && d.code
                .strip_prefix(&d.signature)
                .is_some_and(|s| s.split(|c:char| !c.is_alphanumeric() && c!='_').any(|word|word==best.name))
            && !out.iter().any(|r| {
                Path::new(&r.file) == d.path.as_path()
                    && r.lines.0 <= d.lines.1
                    && d.lines.0 <= r.lines.1
            })
    });
    let mut candidates: Vec<_> = candidates.collect();
    // A same-named wrapper can forward from a public API to a method.
    candidates.sort_by_key(|d| d.name != best.name);
    if candidates.len() > 3 && candidates[0].name != best.name {
        return;
    }
    for d in candidates.into_iter().take(3) {
        let targets = adjacent::targets(d, None);
        let mut lines: Vec<_> = targets
            .offsets
            .iter()
            .filter_map(|(n, l)| (n == &best.name).then_some(*l))
            .collect();
        if lines.is_empty() || lines.len() > 3 {
            continue;
        }
        let mut hit = result(d, ContextRole::Support, intent);
        if d.lines.1 - d.lines.0 >= FULL_LINES
            || hit.code.len() > FULL_BYTES
            || d.lines.1 - d.lines.0 >= 16
                && d.name != best.name
                && !d.calls.iter().any(|(name, _, _)| name == &best.name)
        {
            lines.push(0);
            lines.sort_unstable();
            lines.dedup();
            hit.context_role = Some(ContextRole::Focused);
            hit.matched_lines = Some(lines);
            let Some(excerpt) =
                super::super::search_output::compact_caller(&hit, FULL_LINES, FULL_BYTES)
            else {
                continue;
            };
            hit.code = excerpt;
            hit.context_role = Some(ContextRole::Support);
            hit.matched_lines = None;
        }
        out.push(hit);
        break;
    }
}

// When a visible import only forwards its arguments, the answer may be
// another import away and share no words with the original query. Follow
// one proven return edge, without chasing callbacks or incidental calls.
pub(super) fn forwarded(
    out: &mut Vec<SearchResult>,
    allowed: &HashSet<PathBuf>,
    options: &SearchOptions<'_>,
    intent: &Intent,
) {
    if out.len() < 2 || out.len() >= options.max_results.unwrap_or(usize::MAX) {
        return;
    }
    let root = &out[0];
    let mut wrappers = out[1..].iter().filter(|hit| {
        hit.context_role == Some(ContextRole::Support)
            && callable(hit)
            && hit.lines.1 - hit.lines.0 < 12
            && hit.code.lines().count() == hit.lines.1 - hit.lines.0 + 1
            && hit.call_site.as_ref().is_some_and(|site| {
                site.file == root.file && (root.lines.0..=root.lines.1).contains(&site.line)
            })
            && allowed.contains(Path::new(&hit.file))
    });
    if let Some(hit) = wrappers.by_ref().take(2).find_map(|wrapper| {
        let path = Path::new(&wrapper.file);
        let (src, tree) = related::parse(path)?;
        let decl = support::focus_node(tree.root_node(), wrapper.lines)?;
        if tree.root_node().has_error()
            || decl.parent()?.kind() == "decorated_definition"
            || !wrapper.code.contains(support::text(decl, &src))
        {
            return None;
        }
        let body = decl.child_by_field_name("body")?;
        if body
            .named_children(&mut body.walk())
            .filter(|n| !n.is_extra())
            .count()
            != 1
        {
            return None;
        }
        let op = terminal::returned(decl)?;
        let mut cursor = decl.walk();
        let function = op.child_by_field_name("function")?;
        let (id, package) = match function.kind() {
            "identifier" => (function, None),
            "selector_expression"
                if path.extension().is_some_and(|ext| ext == "go")
                    && decl.kind() == "function_declaration" =>
            {
                let pkg = function.child_by_field_name("operand")?;
                let field = function.child_by_field_name("field")?;
                if pkg.kind() != "identifier"
                    || !support::text(field, &src).starts_with(|c: char| c.is_ascii_uppercase())
                {
                    return None;
                }
                (field, Some(pkg))
            }
            _ => return None,
        };
        // A second call could share the same source row and produce an
        // equally plausible but unrelated dependency.
        let mut todo = vec![decl];
        while let Some(n) = todo.pop() {
            // Go can hide the import with a parameter, named result or
            // local. Require the qualifier's sole use in this wrapper.
            if let Some(pkg) = package {
                if (n.kind() == "statement_list" && n.named_child_count() != 1)
                    || (n != pkg
                        && n.kind().ends_with("identifier")
                        && support::text(n, &src) == support::text(pkg, &src))
                {
                    return None;
                }
            }
            if (n != op && n.child_by_field_name("function").is_some())
                || (n != decl && within::nested_function(n))
            {
                return None;
            }
            todo.extend(n.named_children(&mut cursor));
        }
        let line = id.start_position().row + 1;
        let targets = if package.is_some() {
            // Only the qualified resolver follows imports through go.mod.
            // A same-package peer cannot establish a package selector.
            related::dependencies_with_local(
                wrapper,
                Some(&[line.checked_sub(wrapper.lines.0)?]),
                allowed,
                options.allow_tests,
                &intent.terms,
                &[],
            )
        } else {
            let mut hits = related::delegates(
                path,
                &src,
                decl,
                HashSet::from([line - 1]),
                allowed,
                options.allow_tests,
                &intent.terms,
            );
            hits.extend(support::forwarding_delegates(
                path,
                wrapper.lines,
                options.allow_tests,
            ));
            hits
        };
        let mut resolved = targets.into_iter().filter(|h| {
            callable(h)
                && h.call_site
                    .as_ref()
                    .is_some_and(|s| s.file == wrapper.file && s.line == line)
        });
        let target = resolved.next()?;
        if resolved.next().is_some()
            || target.lines.1 - target.lines.0 >= FULL_LINES
            || target.code.len() > FULL_BYTES
            || out.iter().any(|h| {
                h.file == target.file && h.lines.0 <= target.lines.1 && target.lines.0 <= h.lines.1
            })
            || !fits_page(out, None, &target.code, options)
        {
            return None;
        }
        // A decorated callable can return a replacement. A malformed
        // module may hide conflicting definitions elsewhere.
        let (text, syntax) = related::parse(Path::new(&target.file))?;
        let root = syntax.root_node();
        let callee = support::focus_node(root, target.lines)?;
        if package.is_some()
            && (Path::new(&target.file).parent() == path.parent()
                || callee.kind() != "function_declaration"
                || support::text(callee.child_by_field_name("name")?, &text)
                    != support::text(id, &src))
        {
            return None;
        }
        if root.has_error()
            || callee.parent()?.kind() == "decorated_definition"
            || !target.code.contains(support::text(callee, &text))
        {
            return None;
        }
        Some(target)
    }) {
        out.push(hit);
    }
}

#[cfg(test)]
mod checks {
    use super::*;

    fn used(ext: &str, src: &str) -> bool {
        let tree = get_or_parse_tree_pooled(&format!("flow.{ext}"), src, ext).unwrap();
        let root = tree.root_node();
        assert!(!root.has_error(), "{src}");
        let index = src.find("decode(").unwrap();
        let call = root
            .named_descendant_for_byte_range(index, index + 7)
            .unwrap();
        let body = std::iter::successors(call.parent(), |n| n.parent())
            .find_map(|n| n.child_by_field_name("body"))
            .unwrap();
        consumed(call, body, src, true) == Some(true)
    }

    #[test]
    fn follow_a_used_value_across_one_immutable_assignment() {
        for (ext, src) in [
            (
                "js",
                "function f(v) { const x=decode(v); if (!x) return 0; return x*2; }",
            ),
            ("go", "package p\nfunc f(v int) int { return decode(v) }\n"),
            ("py", "def f(v):\n    return not decode(v)\n"),
            ("rs", "fn f(v:i32)->bool { let x=decode(v); x!=0 }"),
        ] {
            assert!(used(ext, src), "{src}");
        }
        for (ext, src) in [
            ("js", "function f(v) { decode(v); return true; }"),
            ("js", "function f(v) { const x=decode(v); return () => x; }"),
            (
                "js",
                "function f(v) { const x=decode(v); {const x=1;return x;} }",
            ),
            ("rs", "fn f(v:i32)->bool { let mut x=decode(v); x=0; x!=0 }"),
            ("rs", "fn f(v:i32)->bool { let x=decode(v); let x=0; x!=0 }"),
        ] {
            assert!(!used(ext, src), "{src}");
        }
    }
}
