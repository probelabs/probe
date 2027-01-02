//! Follow the input of a requested operation back into its caller.
//! Resolve the selected occurrences before deduplicating helper bodies.
use super::super::search_output::{compact_rows, guard_input, local_dependencies};
use super::*;
use related::commonjs::named;
use support::{range, text};

mod branches;
mod chain;
pub(super) mod checked;
mod observed;
mod paths;

type Calls<'t, 's> = Vec<(Node<'t>, &'s str)>;

pub(super) fn collect<'t, 's>(
    body: Node<'t>,
    src: &'s str,
    follow_inputs: bool,
) -> (Calls<'t, 's>, HashSet<usize>) {
    let mut stack = vec![body];
    let mut calls = Vec::new();
    let mut returned = HashSet::new();
    let mut exits = 0;
    while let Some(n) = stack.pop() {
        if n != body && within::nested_function(n) {
            continue;
        }
        if follow_inputs && matches!(n.kind(), "return_statement" | "return_expression") {
            exits += 1;
            if exits > 8 {
                return (Vec::new(), HashSet::new());
            }
            local_dependencies(n, src.as_bytes(), &mut returned, false, false);
        }
        if let Some(f) = n.child_by_field_name("function") {
            let id = ["attribute", "field", "property", "name"]
                .iter()
                .find_map(|field| f.child_by_field_name(field))
                .unwrap_or(f);
            calls.push((n, text(id, src)));
        }
        stack.extend(named(n));
    }
    (calls, returned)
}

fn bare(call: Node) -> bool {
    call.child_by_field_name("function")
        .is_some_and(|n| n.kind() == "identifier")
}

struct Plan {
    rows: HashSet<usize>,
    hits: Vec<SearchResult>,
    other: HashSet<usize>,
    sinks: HashSet<usize>,
}

fn dependencies(sink: Node, body: Node, src: &str) -> Option<HashSet<usize>> {
    let mut rows = HashSet::new();
    local_dependencies(sink, src.as_bytes(), &mut rows, false, false);
    for parent in std::iter::successors(Some(sink), |n| n.parent()).take_while(|n| *n != body) {
        if parent != sink && !super::super::search_output::is_guard(parent.kind()) {
            continue;
        }
        let node = if parent == sink {
            sink
        } else {
            guard_input(parent)?
        };
        let (lo, hi) = range(node);
        if hi - lo > 8 {
            return None;
        }
        rows.extend(lo..=hi);
    }
    Some(rows)
}

// Two guarded consumers may use the same function with different inputs.
// Drop extra helper bodies only for the other consumer, keeping shared
// dependencies and the actual statements in the original caller.
fn competing(
    sink: Node,
    body: Node,
    src: &str,
    rows: &HashSet<usize>,
    calls: &[(Node, &str)],
) -> HashSet<usize> {
    if !bare(sink)
        || calls.len() > 48
        || calls
            .iter()
            .filter(|(c, _)| range(*c).0 == range(sink).0)
            .count()
            != 1
    {
        return HashSet::new();
    }
    let guard = |call: Node| {
        std::iter::successors(call.parent(), |n| n.parent())
            .take_while(|n| *n != body)
            .find(|n| matches!(n.kind(), "if_statement" | "if_expression"))
            .filter(|n| {
                // Independent conditions can both run. A preceding branch
                // that assigns a value may itself feed the selected call.
                // Only compare guards whose whole body is one simple call.
                if n.child_by_field_name("alternative").is_some() {
                    return false;
                }
                let Some(mut stmt) = n.child_by_field_name("consequence") else {
                    return false;
                };
                while matches!(
                    stmt.kind(),
                    "block" | "statement_block" | "statement_list" | "expression_statement"
                ) && stmt.named_child_count() == 1
                {
                    stmt = stmt.named_child(0).unwrap();
                }
                stmt == call
            })
            .map(|n| {
                // Rust wraps an if-expression in an expression statement.
                let block = n.parent().and_then(|p| {
                    if p.kind() == "expression_statement" {
                        p.parent()
                    } else {
                        Some(p)
                    }
                });
                (n.id(), block.map(|p| p.id()))
            })
    };
    let Some((selected, scope)) = guard(sink) else {
        return HashSet::new();
    };
    let mut other = HashSet::new();
    for &(call, _) in calls {
        if !bare(call)
            || !call
                .parent()
                .is_some_and(|p| p.kind() == "expression_statement")
            || !guard(call).is_some_and(|(g, block)| g != selected && block == scope)
        {
            continue;
        }
        let Some(mut peers) = dependencies(call, body, src) else {
            continue;
        };
        peers.retain(|n| !rows.contains(n));
        // Parallel uses of one transform with distinct inputs. If the same
        // helper has another use, its body might explain both branches.
        if calls.iter().any(|(c, name)| {
            rows.contains(&range(*c).0)
                && calls
                    .iter()
                    .any(|(f, n)| name == n && peers.contains(&range(*f).0))
        }) {
            other.extend(peers);
        }
    }
    other.retain(|row| {
        calls
            .iter()
            .filter(|(c, _)| range(*c).0 == *row)
            .all(|(c, name)| {
                bare(*c)
                    && !calls
                        .iter()
                        .any(|(f, n)| name == n && f != c && !rows.contains(&range(*f).0))
            })
    });
    other
}

// The last outline pass can otherwise restore a competing helper that
// selection already discarded. Require a unique, visible local consumer.
pub(in crate::search) fn excluded(
    node: Node,
    src: &str,
    sink: &str,
    line: usize,
) -> HashSet<usize> {
    let Some(body) = node.child_by_field_name("body") else {
        return HashSet::new();
    };
    let (calls, _) = collect(body, src, false);
    let mut targets = calls.iter().filter(|(_, name)| *name == sink);
    let Some(&(target, _)) = targets.next() else {
        return HashSet::new();
    };
    if targets.next().is_some() || range(target).0 != line {
        return HashSet::new();
    }
    dependencies(target, body, src)
        .map(|rows| competing(target, body, src, &rows, &calls))
        .unwrap_or_default()
}

fn plan(
    d: &Candidate,
    follow_inputs: bool,
    names: &[&str],
    allowed: &HashSet<PathBuf>,
    intent: &Intent,
    scans: &mut usize,
) -> Option<Plan> {
    d.with_body(|body, src| {
        if !evidence::linkable(d) || !related::unconditional(&d.path, body.parent()?, src) {
            return None;
        }
        let (calls, returned) = collect(body, src, follow_inputs);
        let params = arguments::formals(body.parent()?, src, true).unwrap_or_default();
        let mut targets = Vec::new();
        for &(call, name) in &calls {
            let Some(args) = call.child_by_field_name("arguments") else {
                continue;
            };
            let selected = if follow_inputs {
                // Past the named call, follow only a direct unary transform
                // of a formal. A sibling field in a returned aggregate or
                // a multi-input dispatch can open an unrelated operation.
                let parent = call.parent()?;
                let stmt = if parent.kind() == "expression_list" && parent.named_child_count() == 1
                {
                    parent.parent()?
                } else {
                    parent
                };
                (matches!(stmt.kind(), "return_statement" | "return_expression")
                    || super::super::search_output::binding(stmt).is_some())
                    && bare(call)
                    && returned.contains(&range(call).0)
                    && args.named_child_count() == 1
                    && args.named_child(0).is_some_and(|arg| {
                        arg.kind() == "identifier" && params.contains(&text(arg, src))
                    })
            } else {
                name != d.name && names.contains(&name)
            };
            if selected {
                targets.push(call);
            }
        }
        if targets.is_empty() || targets.len() > 4 {
            return None;
        }
        let sinks: HashSet<_> = targets
            .iter()
            .filter(|n| {
                bare(**n)
                    && calls
                        .iter()
                        .filter(|(c, _)| range(*c).0 == range(**n).0)
                        .count()
                        == 1
            })
            .map(|n| range(*n).0)
            .collect();
        let mut rows = HashSet::new();
        for &sink in &targets {
            rows.extend(dependencies(sink, body, src)?);
        }
        let mut other = if !follow_inputs && targets.len() == 1 && !sinks.is_empty() {
            competing(targets[0], body, src, &rows, &calls)
        } else {
            HashSet::new()
        };
        // Row anchors cannot distinguish two statements on a line.
        if !rows.iter().any(|r| !sinks.contains(r)) && !follow_inputs {
            return None;
        }
        if rows.len() > 32
            || rows.iter().any(|n| !(d.lines.0..=d.lines.1).contains(n))
            || d.code.lines().enumerate().any(|(i, line)| {
                rows.contains(&(d.lines.0 + i))
                    && line.trim_end().trim_end_matches(';').contains(';')
            })
        {
            return None;
        }
        let mut offsets: Vec<_> = rows.iter().map(|n| n - d.lines.0).collect();
        offsets.sort_unstable();
        // A package lookup can read multiple siblings. Share a single
        // request allowance between wrapper and consumer lookups.
        *scans = scans.checked_sub(1)?;
        let mut hits = related::flow_delegates(
            &d.path,
            src,
            body.parent()?,
            rows.iter().map(|n| n - 1).collect(),
            allowed,
            &intent.terms,
        );
        hits.extend(support::supporting_context_with_ranking(
            &d.path,
            d.lines,
            false,
            Some(&offsets),
            true,
            true,
        ));
        let root = d.snapshot()?.1.root_node();
        hits.retain(|h| {
            if Path::new(&h.file) == d.path.as_path()
                && !support::focus_node(root, h.lines)
                    .is_some_and(|n| related::unconditional(&d.path, n, src))
            {
                return false;
            }
            graph::callable(h)
                && allowed.contains(Path::new(&h.file))
                && h.call_site.as_ref().is_some_and(|s| {
                    Path::new(&s.file) == d.path.as_path() && rows.contains(&s.line)
                })
        });
        // A qualified name alone does not establish a target. Keep
        // verified dependencies of its receiver in the compacted caller,
        // without appending their bodies as if dispatch were settled.
        if !follow_inputs
            && targets.iter().all(|n| !bare(*n))
            && !hits.iter().any(|h| {
                h.call_site
                    .as_ref()
                    .is_some_and(|s| targets.iter().any(|n| range(*n).0 == s.line))
            })
        {
            hits.clear();
        }
        if hits.is_empty() && (follow_inputs || targets.iter().any(|n| bare(*n))) {
            return None;
        }
        if !hits.iter().any(|h| {
            h.call_site
                .as_ref()
                .is_some_and(|s| sinks.contains(&s.line))
        }) {
            other.clear();
        }
        Some(Plan {
            rows,
            hits,
            other,
            sinks,
        })
    })
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions,
    allowed: &HashSet<PathBuf>,
) {
    let [query] = options.queries else { return };
    if options.lsp
        || options.reranker != "bm25"
        || options.exact
        || options.dry_run
        || options.no_merge
        || query.len() > 2048
    {
        return;
    }
    observed::append(out, docs, intent, options, allowed);
    let names: Vec<_> = query.split_whitespace().collect();
    if !(2..=5).contains(&names.len()) || !names.iter().all(|n| pair::operand(n)) {
        return;
    }
    if names.len() == 2 && names[0] != names[1] && names.iter().all(|w| pair::distinctive(w)) {
        if let Some(page) = chain::follow(out, docs, intent, options, allowed, &names) {
            *out = page;
            return;
        }
    }
    associated::append(out, docs, intent, options, allowed, &names);
    paths::connect(out, docs, intent, options, allowed, &names);
    if options.session.is_none() {
        return;
    }
    let mut consumers = HashSet::new();
    let mut remove = HashSet::new();
    let mut room = 600;
    let mut candidates = Vec::new();
    for index in 0..out.len().min(12) {
        let h = &out[index];
        if matches!(
            h.context_role,
            Some(ContextRole::Alternative | ContextRole::Candidate | ContextRole::CandidateOutline)
        ) {
            continue;
        }
        let linked = h.call_site.as_ref().is_some_and(|site| {
            docs.iter().any(|c| {
                !c.test
                    && c.path.as_path() == Path::new(&site.file)
                    && names.contains(&c.name.as_str())
                    && (c.lines.0..=c.lines.1).contains(&site.line)
            })
        });
        let Some(d) = docs.iter().find(|d| {
            !d.test
                && !d.ambiguous
                && d.eligible
                && d.lines == h.lines
                && Path::new(&h.file) == d.path.as_path()
                && d.code.len() <= 32768
                && d.lines.1 - d.lines.0 < 400
                && (names.contains(&d.name.as_str()) || linked)
                && allowed.contains(d.path.as_ref())
        }) else {
            continue;
        };
        candidates.push((index, d));
    }
    let mut plans = Vec::new();
    let mut scans = 2;
    for &(i, d) in &candidates {
        if !names
            .iter()
            .any(|&name| name != d.name && d.code.contains(name))
        {
            continue;
        }
        let Some(flow) = plan(d, false, &names, allowed, intent, &mut scans) else {
            continue;
        };
        for hit in &flow.hits {
            if hit
                .call_site
                .as_ref()
                .is_some_and(|s| flow.sinks.contains(&s.line))
            {
                consumers.insert((hit.file.clone(), hit.lines));
            }
        }
        plans.push((i, d, flow));
    }
    for &(i, d) in &candidates {
        if consumers.contains(&(out[i].file.clone(), d.lines))
            && names.contains(&d.name.as_str())
            && plans.iter().all(|(j, _, _)| i != *j)
        {
            if let Some(flow) = plan(d, true, &names, allowed, intent, &mut scans) {
                plans.push((i, d, flow));
            }
        }
    }
    // Later expansion must respect the branches intentionally omitted
    // here, even if their call sites remain visible in the outline.
    let has_competition = plans.iter().any(|(_, _, p)| !p.other.is_empty());
    let keep: HashSet<_> = plans
        .iter()
        .flat_map(|(_, _, p)| p.hits.iter().map(|h| (h.file.clone(), h.lines)))
        .collect();
    let mut pending = Vec::new();
    for (
        index,
        d,
        Plan {
            rows, hits, other, ..
        },
    ) in plans
    {
        let h = &out[index];
        let Some(mut visible) = within::visible(h, d) else {
            continue;
        };
        let role = h.context_role;
        if !rows.is_subset(&visible) {
            visible.extend(&rows);
            let code = compact_rows(
                d.lines,
                d.code.lines().enumerate().filter_map(|(i, s)| {
                    let n = i + d.lines.0;
                    visible.contains(&n).then_some((n, s))
                }),
            );
            if code.len() > FULL_BYTES || !fits_page(out, Some(index), &code, options) {
                continue;
            }
            out[index].code = code;
            if role == Some(ContextRole::Focused) {
                out[index].matched_lines = None;
            }
        }
        for r in out.iter() {
            if r.context_role == Some(ContextRole::Support)
                && r.call_site
                    .as_ref()
                    .is_some_and(|s| s.file == out[index].file && other.contains(&s.line))
                && !keep.contains(&(r.file.clone(), r.lines))
                && !names.iter().any(|name| r.code.contains(name))
            {
                remove.insert((r.file.clone(), r.lines));
            }
        }
        pending.push((rows, hits));
    }
    // Reserve space against the retained page. Until all plans have
    // updated their callers, the saved result indices must stay stable.
    if !remove.is_empty() {
        out.retain(|h| !remove.contains(&(h.file.clone(), h.lines)));
    }
    for (rows, hits) in pending {
        for hit in hits {
            let site = hit.call_site.as_ref().unwrap();
            if let Some(existing) = out.iter_mut().find(|r| {
                r.file == hit.file && r.lines.0 <= hit.lines.1 && r.lines.1 >= hit.lines.0
            }) {
                if existing.lines == hit.lines {
                    if let Some(current) = existing.call_site.as_mut() {
                        if current.file == site.file && !rows.contains(&current.line) {
                            current.line = site.line;
                        }
                    }
                }
                continue;
            }
            if out.len() >= options.max_results.unwrap_or(usize::MAX)
                || hit.code.len() > FULL_BYTES
                || hit.lines.1 - hit.lines.0 >= FULL_LINES
            {
                continue;
            }
            let cost = count_block_tokens(&hit.code);
            if cost <= room && fits_page(out, None, &hit.code, options) {
                room -= cost;
                roots::refresh_reads(out, std::slice::from_ref(&hit));
                out.push(hit);
            }
        }
    }
    roots::append_called(out, docs, intent, options, allowed, &names);
    if !has_competition {
        local_steps::append(out, &candidates, docs, &names, options, allowed);
        branches::append(out, docs, intent, options, allowed, &names);
    }
}
