//! Connect visible calls to ranked candidates, including when lexical
//! selection supplied the visible source. A match suggests related source
//! without attributing a particular runtime dispatch.
use super::super::search_output::{
    binding, compact_caller, compact_rows, focused_rows, guard_input, is_function, is_guard,
    local_dependencies, prepared_lines,
};
use super::*;
use support::{range, text};

// Keep the original ranking until lexical selection has chosen its visible
// rows. A truncated pool could make an ambiguous call look unique.
pub(in crate::search) struct Pool(pub(super) Vec<Candidate>);

impl Pool {
    pub(in crate::search) fn complete(
        &self,
        out: &mut Vec<SearchResult>,
        intent: &Intent,
        options: &SearchOptions<'_>,
        allowed: &HashSet<PathBuf>,
    ) {
        complete(out, &self.0, intent, options, allowed, true);
    }
}

pub(super) struct Call<'a> {
    pub(super) name: &'a str,
    pub(super) receiver: &'a str,
    declared: Option<&'a str>,
    terms: u16,
    compared_inputs: bool,
    line: usize,
    chain: Option<usize>,
}

// Group consecutive statements of the form v = receiver.stage(v, ...).
// An intervening write or discarded return starts a different chain.
fn assignment(call: Node, src: &str, input: &str) -> Option<(usize, Option<usize>, bool)> {
    let mut rhs = call;
    if matches!(rhs.parent()?.kind(), "expression_list" | "argument_list")
        && rhs.parent()?.named_child_count() == 1
    {
        rhs = rhs.parent()?;
    }
    let assign = rhs.parent()?;
    let terminal = matches!(
        assign.kind(),
        "return_statement" | "return" | "return_expression"
    );
    if !terminal
        && (!matches!(
            assign.kind(),
            "assignment" | "assignment_expression" | "assignment_statement"
        ) || assign.child_by_field_name("right")? != rhs
            || text(assign.child_by_field_name("left")?, src) != input)
    {
        return None;
    }
    let stmt = assign
        .parent()
        .filter(|p| p.kind() == "expression_statement")
        .unwrap_or(assign);
    Some((
        stmt.start_byte(),
        stmt.prev_named_sibling().map(|p| p.start_byte()),
        terminal,
    ))
}

const MAX_CALLS: usize = 64;

pub(super) fn calls<'a>(
    d: &'a Candidate,
    rows: Option<&HashSet<usize>>,
    intent: &Intent,
) -> Vec<Call<'a>> {
    let Some((src, tree)) = d.snapshot() else {
        return vec![];
    };
    let Some(node) = support::focus_node(tree.root_node(), d.lines)
        .filter(|n| !n.has_error() && text(wrapper(*n), src) == d.code)
    else {
        return vec![];
    };
    let Some(body) = node.child_by_field_name("body") else {
        return vec![];
    };
    if body.descendant_count() > 6000 {
        return vec![];
    }
    // An unranked method can exist on a different receiver. Do not
    // infer a chain through a local binding or a contrary type annotation.
    let mut parameters = HashMap::new();
    if let Some(params) = node.child_by_field_name("parameters") {
        let mut cursor = params.walk();
        for p in params.named_children(&mut cursor) {
            if let (Some(id), Some(ty)) = (
                p.child_by_field_name("name")
                    .or_else(|| p.child_by_field_name("pattern"))
                    .or_else(|| p.named_child(0)),
                p.child_by_field_name("type"),
            ) {
                parameters.insert(text(id, src), text(ty, src));
            }
        }
    }
    let mut assigned = HashSet::new();
    let mut stack = vec![body];
    let mut cursor = body.walk();
    let mut result = vec![];
    let mut chain = None;
    while let Some(n) = stack.pop() {
        if n != body
            && (within::nested_function(n)
                || n.kind().contains("lambda")
                || n.kind().contains("class"))
        {
            continue;
        }
        let at = stack.len();
        stack.extend(n.named_children(&mut cursor));
        stack[at..].reverse();
        if let Some(id) = binding(n) {
            assigned.insert(text(id, src));
        }
        let Some(id) = local_ops::invoked_name(n) else {
            continue;
        };
        let name = text(id, src);
        if name.len() < 3 || rows.is_some_and(|r| !r.contains(&range(id).0)) {
            continue;
        }
        let recv = n
            .child_by_field_name("receiver")
            .or_else(|| n.child_by_field_name("object"))
            .or_else(|| {
                let f = n.child_by_field_name("function")?;
                f.child_by_field_name("object")
                    .or_else(|| f.child_by_field_name("operand"))
                    .or_else(|| f.child_by_field_name("value"))
            })
            .map(|v| text(v, src))
            .unwrap_or("");
        let input = n
            .child_by_field_name("arguments")
            .and_then(|a| a.named_child(0))
            .filter(|a| a.kind() == "identifier" && rows.is_none_or(|r| r.contains(&range(*a).0)))
            .map(|a| text(a, src));
        let shown = rows.is_none_or(|r| (range(n).0..=range(n).1).all(|i| r.contains(&i)));
        let terms = if shown && n.end_byte() - n.start_byte() <= 512 {
            coverage::coverage(text(n, src), intent)
        } else {
            coverage::coverage(name, intent)
        };
        let group = input.and_then(|name| {
            if assigned.contains(recv) || !recv.chars().all(|c| c.is_alphanumeric() || c == '_') {
                return None;
            }
            let (stmt, prev, terminal) = assignment(n, src, name)?;
            if !shown {
                return None;
            }
            let start = match chain {
                Some((end, owner, arg, start))
                    if Some(end) == prev && owner == recv && arg == name =>
                {
                    start
                }
                _ => stmt,
            };
            chain = (!terminal).then_some((stmt, recv, name, start));
            Some(start)
        });
        // A type-qualified utility can help explain a choice between
        // inputs. A getter or unary conversion needs stronger evidence.
        let compared_inputs = shown
            && !assigned.contains(recv)
            && n.child_by_field_name("arguments").is_some_and(|args| {
                args.named_child_count() >= 2
                    && args.end_byte() - args.start_byte() <= 512
                    && coverage::coverage(text(args, src), intent) != 0
            });
        result.push(Call {
            compared_inputs,
            chain: group,
            name,
            receiver: recv,
            declared: parameters.get(recv).copied(),
            terms,
            line: range(id).0,
        });
        if result.len() == MAX_CALLS {
            break;
        }
    }
    result
}

pub(super) struct Scope<'q, 'p> {
    pub(super) may_replace: bool,
    module: &'q str,
    names: Vec<&'q str>,
    files: Vec<&'p EarlyRankResult>,
}

impl Scope<'_, '_> {
    pub(super) fn named_pair(&self, docs: &[Candidate]) -> bool {
        docs.first().is_some_and(|d| {
            self.names.contains(&d.name.as_str())
                && docs.iter().any(|p| {
                    d.name != p.name && self.names.contains(&p.name.as_str()) && d.same_type(p)
                })
        })
    }
    pub(super) fn declares(&self, d: &Candidate) -> bool {
        !d.test
            && (d.name == self.module || self.names.contains(&d.name.as_str()))
            && self.files.iter().any(|file| file.path == *d.path)
    }
}

pub(super) fn scoped_files<'q, 'p>(
    query: &'q str,
    pool: &[&'p EarlyRankResult],
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) -> Option<Scope<'q, 'p>> {
    let words: Vec<_> = query.split_whitespace().take(6).collect();
    let (&scope, names) = words.split_first()?;
    if options.lsp
        || options.exclude_filenames
        || !(2..=4).contains(&names.len())
        || query.len() > 2048
        || !words.iter().all(|w| pair::operand(w))
        || words.iter().collect::<HashSet<_>>().len() != words.len()
    {
        return None;
    }

    // The ranked declarations can omit an entire competing file. A
    // directory name can also match many files without any requested
    // operations. Check all matching lexical files before narrowing.
    let mut files = Vec::new();
    let mut module = None;
    let mut covered = true;
    for (i, &file) in pool.iter().enumerate() {
        let path = file.path.as_path();
        let parent = path.parent()?;
        let key = if parent.file_name().is_some_and(|s| s == scope) {
            parent
        } else if path.file_stem().is_some_and(|s| s == scope) {
            path
        } else {
            continue;
        };
        if module.replace(key).is_some_and(|prev| prev != key)
            || !allowed.contains(path)
            || !safe_target(path)
        {
            return None;
        }
        covered &= i < CANDIDATE_FILES || is_test_file(path);
        files.push(file);
    }
    (!files.is_empty()).then(|| Scope {
        may_replace: covered,
        module: scope,
        names: names.to_vec(),
        files,
    })
}

// Keep the control statement as a unit. An isolated else or catch loses
// the condition that led to these operations.
fn enclosing_decision<'t>(host: Node<'t>, first: Node, last: Node) -> Option<Node<'t>> {
    let mut block = host.named_descendant_for_byte_range(first.start_byte(), last.end_byte())?;
    while block != host {
        if is_guard(block.kind())
            && !matches!(
                block.kind(),
                "else"
                    | "else_clause"
                    | "catch_clause"
                    | "except_clause"
                    | "finally_clause"
                    | "case_clause"
                    | "switch_case"
                    | "match_arm"
            )
        {
            break;
        }
        block = block.parent()?;
    }
    Some(block)
}

struct Region<'t> {
    host: Node<'t>,
    rows: HashSet<usize>,
    anchors: Vec<usize>,
}

impl Region<'_> {
    fn include(&mut self, block: Node, src: &str) {
        let (lo, hi) = range(block);
        // Fall back to ordinary AST compaction for long bodies. A short
        // guard can have many blank lines and still be cheap to read.
        if self.rows.contains(&lo) && self.rows.contains(&hi)
            || hi - lo >= FULL_LINES
                && (block == self.host || block.end_byte() - block.start_byte() > 1600)
        {
            return;
        }
        self.rows.extend(lo..=hi);
        if let Some(input) = guard_input(block) {
            let mut inputs = HashSet::new();
            local_dependencies(input, src.as_bytes(), &mut inputs, true, true);
            let (start, end) = range(self.host);
            inputs.retain(|line| (start..=end).contains(line));
            if self.rows.union(&inputs).count() <= FULL_LINES {
                self.rows.extend(inputs);
            }
        }
    }

    fn render(mut self, path: &Path, src: &str) -> Option<SearchResult> {
        let span = range(self.host);
        let mut hit = SearchResult {
            file: path.to_str()?.to_owned(),
            lines: span,
            node_type: self.host.kind().to_owned(),
            context_role: Some(ContextRole::Focused),
            ..Default::default()
        };
        let source: Vec<_> = src.lines().collect();
        let whole = span.1 - span.0 < 24
            || span.1 - span.0 < FULL_LINES && !self.anchors.iter().all(|n| self.rows.contains(n));
        if whole {
            self.rows.extend(span.0..=span.1);
        }
        if !self.rows.is_empty() {
            self.rows.insert(span.0);
            self.rows.extend(&self.anchors);
            let lines = source
                .iter()
                .enumerate()
                .filter_map(|(i, &line)| self.rows.contains(&(i + 1)).then_some((i + 1, line)));
            if lines
                .clone()
                .filter(|(_, line)| !line.trim().is_empty())
                .count()
                <= FULL_LINES
            {
                hit.code = compact_rows(span, lines);
            }
        }
        if hit.code.is_empty() || hit.code.len() > FULL_BYTES {
            hit.code = text(self.host, src).to_owned();
            hit.matched_lines = Some(self.anchors.iter().map(|n| n - span.0).collect());
            hit.code = compact_caller(&hit, FULL_LINES, FULL_BYTES)?;
            hit.matched_lines = None;
        }
        // An outline has gaps. Check the actual mapping before letting
        // this evidence replace the normal page.
        let mut shown = HashSet::new();
        for (line, code) in prepared_lines(&hit) {
            if let Some(n) = line {
                if source.get(n - 1) != Some(&code) {
                    return None;
                }
                shown.insert(n);
            }
        }
        self.anchors
            .iter()
            .all(|n| shown.contains(n))
            .then_some(hit)
    }
}

// Use source order to find a likely caller, without claiming an execution
// order or a runtime dispatch edge. Never join calls across callbacks.
fn regions<'t>(
    root: Node<'t>,
    src: &str,
    first: &str,
    second: &str,
    may_replace: &mut bool,
) -> Option<Vec<Region<'t>>> {
    if root.has_error() || root.descendant_count() > 40_000 {
        return None;
    }
    let mut stack = vec![(root, None)];
    let mut cursor = root.walk();
    let mut calls = Vec::new();
    while let Some((node, outer)) = stack.pop() {
        // Keyword retrieval omits some nested and assigned declarations.
        // The use site is still relevant but must not displace those names.
        let binding = match node.kind() {
            "assignment" | "assignment_expression" => node.child_by_field_name("left"),
            "variable_declarator" => node.child_by_field_name("name"),
            _ => function_name(node),
        };
        if binding.is_some_and(|id| [first, second].contains(&text(id, src))) {
            *may_replace = false;
        }
        if is_function(node.kind()) {
            // Exclude default arguments, annotations and decorators.
            if let Some(body) = node.child_by_field_name("body") {
                stack.push((body, Some(node)));
            }
            continue;
        }
        if edges::skip(node.kind()) || matches!(node.kind(), "annotation" | "decorator") {
            continue;
        }
        if let (Some(host), Some(id)) = (outer, local_ops::invoked_name(node)) {
            let name = text(id, src);
            if name == first || name == second {
                if calls.len() >= MAX_CALLS {
                    return None;
                }
                calls.push((id, host, name));
            }
        }
        stack.extend(node.named_children(&mut cursor).map(|n| (n, outer)));
    }
    calls.sort_by_key(|(id, _, _)| id.start_byte());
    let mut groups: Vec<Region> = Vec::new();
    for pair in calls.windows(2) {
        let (a, host, name) = pair[0];
        let (b, other, next) = pair[1];
        if name != first || next != second || host != other {
            continue;
        }
        if groups.last().is_none_or(|g| g.host != host) {
            // Allow two competing callers in one file, never a usage list.
            if groups.len() >= 2 {
                return None;
            }
            let mut anchors: Vec<_> = calls
                .iter()
                .filter(|(_, f, _)| *f == host)
                .map(|(id, _, _)| range(*id).0)
                .collect();
            anchors.dedup();
            groups.push(Region {
                host,
                rows: HashSet::new(),
                anchors,
            });
        }
        groups
            .last_mut()?
            .include(enclosing_decision(host, a, b)?, src);
    }
    Some(groups)
}

pub(super) fn decisions(
    scope: &mut Scope<'_, '_>,
    options: &SearchOptions<'_>,
) -> Option<Vec<SearchResult>> {
    let &[first, second] = scope.names.as_slice() else {
        return None;
    };
    let mut found = Vec::new();
    for (i, src) in retrieval::operation_sources(&scope.files)? {
        let path = &scope.files[i].path;
        if (!src.contains(first) && !src.contains(second)) || is_test_file(path) {
            continue;
        }
        let ext = path.extension()?.to_str()?;
        let lang = get_language_impl(ext)?;
        let tree = get_or_parse_tree_pooled(path.to_str()?, &src, ext).ok()?;
        let groups = regions(
            tree.root_node(),
            &src,
            first,
            second,
            &mut scope.may_replace,
        )?;
        if !groups.is_empty() && !found.is_empty() {
            return None;
        }
        for group in groups {
            let span = range(group.host);
            if !navigation::test_free(&tree, &src, lang.as_ref(), span)
                || found.len() >= options.max_results.unwrap_or(usize::MAX)
                || found.iter().any(|h| roots::overlaps(h, path, span))
            {
                return None;
            }
            let mut hit = group.render(path, &src)?;
            if !fits_page(&found, None, &hit.code, options) {
                return None;
            }
            hit.rank = Some(found.len() + 1);
            found.push(hit);
        }
    }
    (!found.is_empty()).then_some(found)
}

// A module followed by operation names can identify callers better than
// a declaration elsewhere. Require every literal invocation in one file.
pub(super) fn scoped_calls(
    module: &Scope<'_, '_>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
) -> Option<Vec<SearchResult>> {
    let best = docs.first()?;
    let scope = module.module;
    let files = &module.files;
    let names = module.names.as_slice();
    if !names.iter().all(|w| pair::distinctive(w))
        || !names.contains(&best.name.as_str())
        || names.iter().all(|w| best.code.contains(w))
        || docs.iter().any(|d| {
            !d.test
                && (d.name == scope
                    || qualified::owner(d) == scope && names.contains(&d.name.as_str()))
        })
    {
        return None;
    }
    let path = match files.as_slice() {
        [] => return None,
        [file] => file.path.as_path(),
        _ => {
            let (i, _) = related::commonjs::single(
                retrieval::operation_sources(files)?
                    .into_iter()
                    .filter(|(_, src)| names.iter().any(|name| src.contains(name))),
            )?;
            files[i].path.as_path()
        }
    };
    if is_test_file(path) {
        return None;
    }

    let mut candidates = Vec::new();
    for d in docs.iter().filter(|d| !d.test && d.path.as_path() == path) {
        let body = d.code.strip_prefix(&d.signature)?;
        if !names.iter().any(|w| body.contains(w)) {
            // A declaration in the requested scope is already a match.
            // Never replace it with an unrelated caller in the same file.
            if names.contains(&d.name.as_str()) {
                return None;
            }
            continue;
        }
        if d.ambiguous || d.lexical_owner || candidates.len() >= names.len() {
            return None;
        }
        candidates.push(d);
    }
    if candidates.is_empty() || candidates.len() > options.max_results.unwrap_or(usize::MAX) {
        return None;
    }

    candidates.sort_by_key(|d| d.lines.0);
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for d in candidates {
        let invoked = calls(d, None, intent);
        if invoked.len() == MAX_CALLS {
            return None;
        }
        let mut rows = Vec::new();
        for call in invoked.into_iter().filter(|c| names.contains(&c.name)) {
            if !seen.insert(call.name) {
                return None;
            }
            rows.push(call.line - d.lines.0);
        }
        if rows.is_empty() || cooccurrence::overlap(d, &out) {
            return None;
        }
        let mut hit = render_caller(d, &rows, intent)?;
        hit.context_role = Some(ContextRole::Focused);
        let shown = within::visible(&hit, d)?;
        if !rows.iter().all(|r| shown.contains(&(d.lines.0 + r)))
            || !fits_page(&out, None, &hit.code, options)
        {
            return None;
        }
        hit.rank = Some(out.len() + 1);
        out.push(hit);
    }
    (seen.len() == names.len()).then_some(out)
}

// Only expand an imported helper when it can change the returned
// outcome. A routine update or conversion often adds no decision evidence.
fn branches(d: &Candidate) -> bool {
    d.with_body(|body, _| {
        let mut cursor = body.walk();
        let mut pending = vec![body];
        let mut returned = false;
        while let Some(n) = pending.pop() {
            if n != body && within::nested_function(n) {
                continue;
            }
            if matches!(
                n.kind(),
                "return_statement" | "return_expression" | "return"
            ) {
                if returned {
                    return Some(());
                }
                returned = true;
            }
            pending.extend(n.named_children(&mut cursor));
        }
        None
    })
    .is_some()
}

fn visible(h: &SearchResult, d: &Candidate, lexical: bool) -> Option<HashSet<usize>> {
    if h.context_role == Some(ContextRole::Alternative) || !roots::overlaps(h, &d.path, d.lines) {
        return None;
    }
    let rows = if lexical {
        if h.lines.1 <= d.lines.0 + d.header_lines {
            return None;
        }
        focused_rows(h, &d.snapshot()?.0)
    } else {
        within::visible(h, d)?
    };
    rows.iter()
        .any(|i| *i > d.name_row + 1 && *i <= d.lines.1)
        .then_some(rows)
}

// A visible other.run() does not establish a link to self.run() on an
// omitted row. Parameter types are checked before this fallback.
fn on_caller_type(c: &Call<'_>, caller: &Candidate, target: &Candidate) -> bool {
    caller.same_type(target)
        && (c.receiver.is_empty()
            || c.declared.is_some()
            || c.receiver == qualified::owner(target)
            || caller.direct.iter().any(|&i| {
                let (name, member, offset) = &caller.calls[i];
                *member && name == c.name && caller.lines.0 + offset == c.line
            }))
}

pub(super) fn complete(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
    lexical: bool,
) {
    if out.is_empty() || options.lsp {
        return;
    }
    let Some(names) = roots::query_words(options) else {
        return;
    };
    let usable = |d: &Candidate| {
        d.eligible
            && !d.test
            && !d.ambiguous
            && !d.lexical_owner
            && allowed.contains(d.path.as_ref())
    };
    let mut lookup = HashMap::new();
    for (j, d) in docs.iter().enumerate() {
        if !d.test {
            lookup
                .entry(d.name.as_str())
                .and_modify(|e| *e = None)
                .or_insert(Some(j));
        }
    }
    let mut seeds = Vec::new();
    for (i, d) in docs.iter().take(32).enumerate().filter(|(_, d)| usable(d)) {
        if let Some(rows) = out.iter().find_map(|h| visible(h, d, lexical)) {
            seeds.push((i, calls(d, Some(&rows), intent)));
        }
    }
    let mut downstream = HashMap::new();
    let mut scores = vec![0; docs.len().min(32)];
    for (i, edges) in &seeds {
        for c in edges {
            let Some(&Some(j)) = lookup.get(c.name) else {
                continue;
            };
            if j >= scores.len()
                || i == &j
                || !usable(&docs[j])
                || seeds.iter().any(|(s, _)| *s == j)
            {
                continue;
            }
            let d = &docs[j];
            let caller = &docs[*i];
            if d.path.extension() != caller.path.extension()
                && !(heritage::language(&d.path) == Some(false)
                    && heritage::language(&caller.path) == Some(false))
            {
                continue;
            }
            // A value pipeline or a missing bridge between two shown
            // definitions takes precedence over a single visible edge.
            let mut points = 0;
            if c.declared
                .is_some_and(|ty| !roots::words_of(ty).contains(&qualified::owner(d)))
            {
                continue;
            }
            if c.chain.is_some()
                && edges.iter().any(|e| {
                    e.name != c.name
                        && e.chain == c.chain
                        && lookup.get(e.name).copied().flatten().is_some_and(|k| {
                            seeds.iter().any(|(s, _)| *s == k)
                                && docs[k].path == d.path
                                && (docs[k].same_type(d)
                                    || d.owner.is_empty()
                                        && docs[k].owner.is_empty()
                                        && docs[k].same_scope(d))
                        })
                })
            {
                points = 2;
            }
            let named_type = !d.owner.is_empty() && names.contains(&qualified::owner(d));
            if named_type
                && !d.same_type(caller)
                && !c.receiver.is_empty()
                && downstream
                    .entry(j)
                    .or_insert_with(|| calls(d, None, intent))
                    .iter()
                    .any(|e| {
                        seeds.iter().any(|(k, _)| {
                            *k != *i
                                && docs[*k].name == e.name
                                && names.contains(&e.name)
                                && d.same_type(&docs[*k])
                        })
                    })
            {
                points = 2;
            }
            // Leave field dispatch to the receiver resolver. An explicit
            // spelling cannot override a failed import or type check.
            if !intent.question
                && !c.receiver.contains('.')
                && names.contains(&c.name)
                && d.name_hits > 0.
                && (names.contains(&caller.name.as_str()) && on_caller_type(c, caller, d)
                    || edges.iter().any(|other| {
                        other.name != c.name
                            && !other.receiver.contains('.')
                            && names.contains(&other.name)
                            && lookup
                                .get(other.name)
                                .copied()
                                .flatten()
                                .is_some_and(|k| d.same_type(&docs[k]))
                    }))
            {
                points = points.max(1);
            }
            if c.receiver.is_empty()
                && caller.path != d.path
                && d.owner.is_empty()
                && c.terms.count_ones() >= 2
                && d.name_hits > 0.
                && selector::connected::import_site(caller, d, allowed)
                    .is_some_and(|site| caller.lines.0 + caller.calls[site].2 == c.line)
                && branches(d)
            {
                points = points.max(1);
            }
            if c.compared_inputs
                && c.receiver.starts_with(char::is_uppercase)
                && qualified::owner(d) == c.receiver
                && c.terms.count_ones() >= 2
                && (lexical || d.name_hits > 0.)
                && !caller.same_type(d)
                && !names.contains(&c.receiver)
                && !roots::words_of(&caller.signature).contains(&c.receiver)
            {
                points = points.max(1);
            }
            scores[j] = scores[j].max(points);
        }
    }
    let mut choices: Vec<_> = scores
        .into_iter()
        .enumerate()
        .filter(|(_, s)| *s > 0)
        .collect();
    choices.sort_by_key(|&(_, score)| std::cmp::Reverse(score));
    let mut tokens = 600;
    for (j, _) in choices.into_iter().take(4) {
        let d = &docs[j];
        if out.len() >= options.max_results.unwrap_or(usize::MAX) {
            break;
        }
        let Some((mut h, cost)) = sections::prepare(d, intent, tokens, FULL_BYTES) else {
            continue;
        };
        if !navigation::readable(d, d.lines, false) {
            continue;
        }
        // Lexical results can already show a callee's header and matching
        // comments. Preserve the original hit and its metadata. Add only
        // contiguous, unseen source after the header, never a torn slice.
        if lexical {
            let mut overlaps = out.iter().filter(|r| roots::overlaps(r, &d.path, d.lines));
            if let Some(r) = overlaps.next() {
                if overlaps.next().is_some()
                    || h.code != d.code
                    || r.lines.0 > d.lines.0
                    || r.lines.1 > d.lines.0 + d.header_lines
                    || r.lines.1 >= h.lines.1
                {
                    continue;
                }
                let Some((src, _)) = d.snapshot() else {
                    continue;
                };
                let visible = focused_rows(r, src);
                if !visible.contains(&(d.name_row + 1)) {
                    continue;
                }
                h.lines.0 = r.lines.1 + 1;
                h.code = h
                    .code
                    .lines()
                    .skip(h.lines.0 - d.lines.0)
                    .collect::<Vec<_>>()
                    .join("\n");
            }
        } else if cooccurrence::overlap(d, out) {
            continue;
        }
        if fits_page(out, None, &h.code, options) {
            roots::refresh_reads(out, std::slice::from_ref(&h));
            out.push(h);
            tokens -= cost;
        }
    }
}
