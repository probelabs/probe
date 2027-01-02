//! Show one small implementation selected by an explicitly requested branch.
//! Use the rows left by compaction and flow selection, including their guards.
use super::*;
use related::commonjs::single;

fn requested(
    call: Node,
    name: &str,
    src: &str,
    body: Node,
    shown: &HashSet<usize>,
    names: &[&str],
) -> bool {
    let visible = |n: Node| shown.contains(&range(n).0);
    let Some(fun) = call.child_by_field_name("function") else {
        return false;
    };
    if !visible(call) || !shown.contains(&range(fun).1) {
        return false;
    }
    for parent in std::iter::successors(call.parent(), |n| n.parent())
        .take(16)
        .take_while(|n| *n != body)
    {
        let label = match parent.kind() {
            "expression_case" | "switch_case" | "case_statement" => {
                parent.child_by_field_name("value")
            }
            "default_case" | "switch_default" => return false,
            "match_arm" => parent.child_by_field_name("pattern"),
            "ternary_expression" | "conditional_expression" => {
                // A requested flag changes the arguments but both paths
                // return the same operation. Neither arm can be dropped.
                return parent
                    .parent()
                    .is_some_and(|n| n.kind() == "return_statement")
                    && parent.child_by_field_name("condition").is_some_and(|cond| {
                        let left = cond.child_by_field_name("left").unwrap_or(cond);
                        (range(cond).0..=range(cond).1).all(|row| shown.contains(&row))
                            && left.kind() == "identifier"
                            && visible(left)
                            && names.contains(&text(left, src))
                    })
                    && parent
                        .child_by_field_name("consequence")
                        .map(|n| text(n, src))
                        != parent
                            .child_by_field_name("alternative")
                            .map(|n| text(n, src))
                    && ["consequence", "alternative"].iter().all(|side| {
                        parent.child_by_field_name(side).is_some_and(|c| {
                            bare(c)
                                && visible(c)
                                && c.child_by_field_name("function")
                                    .is_some_and(|id| text(id, src) == name)
                        })
                    });
            }
            _ => continue,
        };
        return label.is_some_and(|n| {
            let key = text(n, src);
            if !visible(n) || !names.contains(&key) {
                return false;
            }
            // A returned call is the result of this arm even when the
            // implementation and case have entirely different names.
            let mut expr = call;
            if let Some(list) = call
                .parent()
                .filter(|p| p.kind() == "expression_list" && p.named_child_count() == 1)
            {
                expr = list;
            }
            if expr
                .parent()
                .is_some_and(|n| n.kind() == "return_statement" && visible(n))
                || parent.child_by_field_name("value") == Some(call) && parent.kind() == "match_arm"
            {
                return true;
            }
            let mut first = None;
            words(name, |w| {
                first.get_or_insert_with(|| w.eq_ignore_ascii_case(key));
            });
            name.eq_ignore_ascii_case(key) || first == Some(true)
        });
    }
    false
}

// A Go range value inherits the element type of a slice parameter.
// Require the entire binding to be visible and reject any intervening
// mention of the receiver or the parameter that could shadow it.
fn element(call: Node, body: Node, src: &str, shown: &HashSet<usize>, owner: &str) -> Option<()> {
    let fun = call.child_by_field_name("function")?;
    let value = fun.child_by_field_name("operand")?;
    let loop_node = std::iter::successors(call.parent(), |n| n.parent())
        .take_while(|n| *n != body)
        .find(|n| n.kind() == "for_statement")?;
    let clause = loop_node.named_child(0)?;
    if clause.kind() != "range_clause"
        || !(range(clause).0..=range(clause).1).all(|r| shown.contains(&r))
        || !(0..clause.child_count()).any(|i| clause.child(i).is_some_and(|n| n.kind() == ":="))
    {
        return None;
    }
    let left = clause.child_by_field_name("left")?;
    let right = clause.child_by_field_name("right")?;
    if left.named_child_count() != 2
        || right.kind() != "identifier"
        || value.kind() != "identifier"
        || text(left.named_child(1)?, src) != text(value, src)
    {
        return None;
    }
    let param = named(body.parent()?.child_by_field_name("parameters")?).find(|p| {
        p.child_by_field_name("name")
            .is_some_and(|id| text(id, src) == text(right, src))
    })?;
    let ty = param.child_by_field_name("type")?;
    if !(range(param).0..=range(param).1).all(|r| shown.contains(&r))
        || selector::connected::shadowed(body, src, owner)
        || ty.kind() != "slice_type"
        || text(ty.child_by_field_name("element")?, src) != owner
    {
        return None;
    }
    let mut todo = vec![body];
    while let Some(n) = todo.pop() {
        if n.start_byte() >= value.start_byte() {
            continue;
        }
        if n.kind() == "identifier"
            && n != left.named_child(1)?
            && n != right
            && [text(value, src), text(right, src)].contains(&text(n, src))
        {
            return None;
        }
        todo.extend(named(n));
    }
    Some(())
}

fn target<'a>(
    a: &Candidate,
    candidates: impl Fn() -> Option<&'a [Candidate]>,
    shown: &HashSet<usize>,
    names: &[&str],
    allowed: &HashSet<PathBuf>,
) -> Option<&'a Candidate> {
    a.with_body(|body, src| {
        let mut choice: Option<&Candidate> = None;
        let sites = collect(body, src, false).0;
        if sites.len() > 96 {
            return None;
        }
        for &(call, name) in &sites {
            if !requested(call, name, src, body, shown, names) {
                continue;
            }
            let go = a.path.extension().is_some_and(|s| s == "go");
            // Indexed calls record only the row. A different invocation
            // on that same row cannot prove this receiver.
            let row = |n: Node| n.child_by_field_name("function").map(|f| range(f).1);
            let site = row(call)?;
            let unique = sites
                .iter()
                .filter(|(c, id)| *id == name && row(*c) == Some(site))
                .take(2)
                .count()
                == 1;
            let docs = candidates()?;
            let mut matches = docs.iter().filter(|d| !d.test && d.name == name);
            let Some(d) = matches.next() else {
                continue;
            };
            let d = if matches.next().is_some() {
                let Some(method) = single(docs.iter().filter(|m| {
                    !m.test && m.name == name && !a.owner.is_empty() && m.owner == a.owner
                })) else {
                    continue;
                };
                method
            } else {
                d
            };
            let imported = bare(call)
                && d.owner.is_empty()
                && d.named_export
                && a.imported.iter().any(|&i| {
                    let (id, member, offset) = &a.calls[i];
                    !*member && id == name && a.lines.0 + offset == site
                })
                && related::imports(&a.path, allowed)
                    .iter()
                    .any(|i| i.local == name && i.symbol == name && i.file == *d.path);
            let bound = (a.same_scope(d) || go && selector::connected::local(a, d))
                && (bare(call) || unique)
                && a.direct.iter().any(|&i| {
                    let (id, member, offset) = &a.calls[i];
                    id == name
                        && a.lines.0 + offset == site
                        && *member != bare(call)
                        && (!*member || !a.owner.is_empty())
                        && a.can_call(d, *member)
                });
            if !(bound
                || imported
                || go
                    && selector::connected::local(a, d)
                    && !d.owner.is_empty()
                    && element(call, body, src, shown, &d.owner).is_some())
            {
                continue;
            }
            if choice.is_some_and(|prev| !std::ptr::eq(prev, d)) {
                return None;
            }
            choice = Some(d);
        }
        let d = choice?;
        if d.owner.is_empty()
            && support::uncertain_callable(a.snapshot()?.1.root_node(), src, &d.name)
        {
            return None;
        }
        Some(d)
    })
}

// In a switch where every arm is a single returned call, the bodies of
// other arms can dominate the reply. Keep the dispatch table. Drop only
// support attached to a unique unrequested call in that same switch.
fn sibling_rows(
    a: &Candidate,
    d: &Candidate,
    shown: &HashSet<usize>,
    names: &[&str],
) -> HashSet<usize> {
    a.with_body(|body, src| {
        let calls = collect(body, src, false).0;
        let &(chosen, _) = single(calls.iter().filter(|(_, name)| *name == d.name))?;
        fn arm(p: Node) -> Option<Node> {
            let mut stmt = p.parent()?;
            if stmt.kind() == "expression_list" && stmt.named_child_count() == 1 {
                stmt = stmt.parent()?;
            }
            let case = stmt.parent()?;
            (stmt.kind() == "return_statement"
                && matches!(
                    case.kind(),
                    "expression_case" | "switch_case" | "default_case" | "switch_default"
                ))
            .then_some(case)
        }
        let selected = arm(chosen)?;
        let switch = selected.parent()?;
        let mut others = HashSet::new();
        for branch in named(switch)
            .filter(|n| !n.is_extra() && Some(*n) != switch.child_by_field_name("value"))
        {
            let label = branch.child_by_field_name("value");
            let &(call, name) = single(calls.iter().filter(|(c, _)| arm(*c) == Some(branch)))?;
            let row = range(call).0;
            if label.is_some_and(|v| v.kind() == "expression_list" && v.named_child_count() != 1)
                || !(row..=range(call.child_by_field_name("function")?).1)
                    .all(|r| shown.contains(&r))
                || !shown.contains(&range(branch).0)
                || calls
                    .iter()
                    .any(|(c, id)| *c != call && (*id == name || range(*c).0 == row))
                || named(branch)
                    .filter(|n| !n.is_extra() && Some(*n) != label)
                    .count()
                    != 1
            {
                return None;
            }
            if branch != selected
                && !names.contains(&name)
                && !label.is_some_and(|v| names.contains(&text(v, src)))
            {
                others.insert(row);
            }
        }
        Some(others)
    })
    .unwrap_or_default()
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions,
    allowed: &HashSet<PathBuf>,
    names: &[&str],
) {
    if intent.question
        || intent.forced
        || intent.identifier.is_some()
        || names.len() < 3
        || docs.len() > 2048
        || options.max_bytes.is_some()
        || options.max_tokens.is_some_and(|n| n < 2000)
        || out.len() + 4 >= options.max_results.unwrap_or(usize::MAX)
    {
        return;
    }
    let package = std::cell::OnceCell::new();
    for hit in out.iter().take(12) {
        if !matches!(
            hit.context_role,
            Some(
                ContextRole::Primary
                    | ContextRole::Focused
                    | ContextRole::Related
                    | ContextRole::Support
            )
        ) {
            continue;
        }
        let Some(a) = docs.iter().take(48).find(|a| {
            a.lines == hit.lines
                && a.path.as_path() == Path::new(&hit.file)
                && a.eligible
                && !a.test
                && evidence::linkable(a)
                && names.iter().any(|n| *n != a.name && a.code.contains(n))
        }) else {
            continue;
        };
        let Some(rows) = within::visible(hit, a) else {
            continue;
        };
        // A case label need not occur anywhere in the chosen helper's
        // file. Resolve at most one bounded package, lazily, after seeing
        // a requested branch and its visible call.
        let candidates = || {
            if !a.path.extension().is_some_and(|s| s == "go") {
                return Some(docs);
            }
            let (directory, pool) = package.get_or_init(|| {
                (
                    a.path.parent(),
                    selector::connected::package(a, allowed, intent),
                )
            });
            if *directory != a.path.parent() {
                return None;
            }
            pool.as_deref()
        };
        let found = target(a, candidates, &rows, names, allowed);
        let Some(d) = found.or_else(|| associated::returned(a, hit, docs, names, allowed)) else {
            continue;
        };
        if d.lexical_owner
            || !d.eligible
            || !evidence::linkable(d)
            || !allowed.contains(d.path.as_path())
            || d.lines.1 - d.lines.0 >= 24
            || d.code.len() > 1600
            || cooccurrence::overlap(d, out)
            || explicit::pending_except(out, &d.path, d.lines, |r| neighborhood::previewable(d, r))
            || !navigation::readable(d, d.lines, false)
            || !fits_page(out, None, &d.code, options)
        {
            continue;
        }
        let added = result(d, ContextRole::Related, intent);
        let others = sibling_rows(a, d, &rows, names);
        if !others.is_empty() {
            let requested: Vec<_> = names
                .iter()
                .filter(|n| !competition::parameter(a, n))
                .collect();
            out.retain(|r| {
                !(r.context_role == Some(ContextRole::Support)
                    && r.deferred_reads.is_empty()
                    && !requested.iter().any(|n| r.code.contains(**n))
                    && r.call_site.as_ref().is_some_and(|site| {
                        Path::new(&site.file) == a.path.as_path()
                            && site.omitted_decision.is_none()
                            && others.contains(&site.line)
                    }))
            });
        }
        roots::refresh_reads(out, std::slice::from_ref(&added));
        out.push(added);
        break;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn follows(file: &str, src: &str, hidden: usize) -> bool {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(file);
        std::fs::write(&path, src).unwrap();
        let names = ["route", "Flush", "mode"];
        let intent = Intent {
            terms: names.iter().map(|n| term(n)).collect(),
            related: HashMap::new(),
            identifier: None,
            forced: false,
            question: false,
            plain_name: false,
            actions: HashSet::new(),
        };
        let docs = collect_definitions(&path, src, &intent, false, None);
        let a = docs.iter().find(|a| a.name == "route").unwrap();
        let shown = (a.lines.0..=a.lines.1).filter(|i| *i != hidden).collect();
        target(a, || Some(&docs), &shown, &names, &HashSet::new()).is_some()
    }

    #[test]
    fn both_returned_calls_must_be_visible_and_local() {
        let src = "function route(mode, items) {
  return mode
    ? store(items)
    : store([]);
}
function store(items) { return items.length; }
";
        assert!(follows("queue.js", src, 0));
        for row in [2, 3, 4] {
            assert!(!follows("queue.js", src, row));
        }
        for other in [
            src.replace("store([])", "drop([])"),
            src.replace("mode, items", "mode, store, items"),
            src.replace("store([])", "external.store([])"),
            src.replace("return mode", "return items"),
        ] {
            assert!(!follows("queue.js", &other, 0), "{other}");
        }
    }

    #[test]
    fn a_case_must_select_a_visible_bound_call() {
        let src = "package queue
func route(mode int) int {
  switch mode {
  case Flush:
    return FlushBatch()
  }
  return 0
}
func FlushBatch() int { return 42 }
";
        assert!(follows("queue.go", src, 0));
        let js = "function route(mode) { switch (mode) { case Flush: return FlushBatch(); } }\nfunction FlushBatch() { return 4; }";
        assert!(follows("route.js", js, 0));
        assert!(!follows(
            "route.js",
            &js.replace("case Flush:", "case 2:"),
            0
        ));
        assert!(follows("queue.go", &src.replace("FlushBatch", "drain"), 0));
        for row in [4, 5] {
            assert!(!follows("queue.go", src, row));
        }
        for other in [
            src.replace("case Flush", "case Other"),
            src.replace("return FlushBatch", "return external.FlushBatch"),
            src.replace("return FlushBatch()", "return other(FlushBatch())")
                .replace("FlushBatch", "Flushed"),
            src.replace(
                "return FlushBatch()",
                "f := func() int { return FlushBatch() }\n    return f()",
            ),
        ] {
            assert!(!follows("queue.go", &other, 0), "{other}");
        }
    }

    #[test]
    fn multiline_calls_use_the_method_row_and_an_actual_owner() {
        let src = "class Queue {
  route(mode) {
    switch (mode) { case Flush: return this.
      FlushBatch(); }
  }
  FlushBatch() { return 42; }
}";
        assert!(follows("queue.js", src, 0));
        assert!(!follows("queue.js", src, 4));
        let unrelated = src.replace(
            "switch (mode) { case Flush: return this.\n      FlushBatch();",
            "this.\n      FlushBatch(); switch (mode) { case Flush: return other.FlushBatch();",
        );
        assert!(!follows("queue.js", &unrelated, 0));
        let free="function route(mode) {switch(mode) {case Flush: return this.FlushBatch();}}\nfunction FlushBatch() {return 42;}";
        assert!(!follows("queue.js", free, 0));
    }

    #[test]
    fn range_binding_must_match_the_declared_element() {
        let src = "package queue
type Item struct{}
func route(mode int, items []Item) int {
  for _, item := range items {
    switch mode {
    case Flush:
      return item.flush()
    }
  }
  return 0
}
func (i Item) flush() int { return 7 }
";
        assert!(follows("queue.go", src, 0));
        for row in [3, 4, 6, 7] {
            assert!(!follows("queue.go", src, row));
        }
        for other in [
            src.replace("[]Item", "[]Other"),
            src.replace("case Flush:", "case Flush:\n      item := Other{}"),
            src.replace("item.flush()", "other.flush()"),
            src.replace("_, item :=", "item :="),
        ] {
            assert!(!follows("queue.go", &other, 0), "{other}");
        }
    }
}
