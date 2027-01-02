//! A visible expression can depend on a module-level literal.
//! Keep small data literals and their literal dependencies addressable.
use super::*;
use related::commonjs::named;
use support::range;

fn lookup<'a, 't>(root: Node<'t>, src: &'a str) -> HashMap<&'a str, Option<Node<'t>>> {
    let mut declarations = HashMap::new();
    let mut pending = vec![root];
    let mut scanned = 0;
    while let Some(node) = pending.pop() {
        scanned += 1;
        if scanned > 4096 {
            return HashMap::new();
        }
        let (name, value) = match node.kind() {
            "source_file"
            | "program"
            | "module"
            | "export_statement"
            | "lexical_declaration"
            | "variable_declaration"
            | "const_declaration"
            | "var_declaration"
            | "var_spec_list"
            | "expression_statement" => {
                pending.extend(named(node));
                continue;
            }
            "const_item" | "static_item" | "variable_declarator" | "const_spec" | "var_spec" => (
                node.child_by_field_name("name"),
                node.child_by_field_name("value"),
            ),
            "assignment" | "assignment_expression" => (
                node.child_by_field_name("left"),
                node.child_by_field_name("right"),
            ),
            _ => continue,
        };
        let Some(id) = name.filter(|n| n.kind() == "identifier") else {
            continue;
        };
        let key = text(id, src);
        let value = value.filter(|n| {
            !n.has_error() && n.byte_range().len() < 1024 && !text(*n, src).contains("iota")
        });
        let mut ok = value.is_some();
        let mut stack = Vec::from_iter(value);
        while let Some(n) = stack.pop() {
            if is_function(n.kind())
                || matches!(
                    n.kind(),
                    "call"
                        | "call_expression"
                        | "new_expression"
                        | "macro_invocation"
                        | "await_expression"
                        | "lambda"
                        | "assignment_expression"
                )
            {
                ok = false;
                break;
            }
            stack.extend(named(n));
        }
        declarations
            .entry(key)
            .and_modify(|v| *v = None)
            .or_insert(ok.then_some(node));
    }
    // A module initializer alone would be misleading after a conditional
    // reassignment. Scan once per file, only if it contains a JS pattern.
    let mut patterns: HashSet<_> = declarations
        .iter()
        .filter_map(|(&name, decl)| {
            (decl.as_ref()?.child_by_field_name("value")?.kind() == "regex").then_some(name)
        })
        .collect();
    if !patterns.is_empty() {
        let mut stack = vec![root];
        let mut cursor = root.walk();
        for _ in 0..16_384 {
            let Some(node) = stack.pop() else { break };
            let write = match node.kind() {
                "assignment_expression"
                | "augmented_assignment_expression"
                | "for_in_statement" => node.child_by_field_name("left"),
                "update_expression" => node.child_by_field_name("argument"),
                // A var inside a module-level conditional is still a
                // module binding. A function-local var cannot replace it.
                "variable_declarator"
                    if node
                        .parent()
                        .is_some_and(|n| n.kind() == "variable_declaration")
                        && !std::iter::successors(node.parent(), |n| n.parent())
                            .any(|n| is_function(n.kind())) =>
                {
                    node.child_by_field_name("name")
                }
                _ => None,
            };
            if let Some(target) = write {
                let mut targets = vec![target];
                while let Some(t) = targets.pop() {
                    match t.kind() {
                        "identifier" | "shorthand_property_identifier_pattern" => {
                            let name = text(t, src);
                            if !patterns.contains(name)
                                || declarations.get(name) == Some(&Some(node))
                            {
                                continue;
                            }
                            let parameter = std::iter::successors(node.parent(), |n| n.parent())
                                .filter(|n| is_function(n.kind()))
                                .any(|scope| {
                                    scope
                                        .child_by_field_name("parameter")
                                        .is_some_and(|p| text(p, src) == name)
                                        || scope.child_by_field_name("parameters").is_some_and(
                                            |params| {
                                                named(params).any(|p| {
                                                    p.kind() == "identifier" && text(p, src) == name
                                                })
                                            },
                                        )
                                });
                            if !parameter && patterns.remove(name) {
                                declarations.remove(name);
                            }
                        }
                        "member_expression" | "subscript_expression" => (),
                        _ => targets.extend(t.named_children(&mut cursor)),
                    }
                }
                if patterns.is_empty() {
                    break;
                }
            }
            stack.extend(node.named_children(&mut cursor));
        }
        if !stack.is_empty() {
            for name in patterns {
                declarations.remove(name);
            }
        }
    }
    declarations
}

pub(super) struct Inputs<'a> {
    caller: &'a Candidate,
    literals: HashSet<&'a str>,
    patterns: HashSet<&'a str>,
}

// A helper may apply a regular expression that defines the accepted input.
// Only a visible argument or method receiver can justify adding the pattern.
// Local bindings, even on omitted lines, shadow a file-level initializer.
pub(super) fn inputs<'a>(
    caller: &'a Candidate,
    facts: &Facts<'a>,
    rows: &HashSet<usize>,
    named: bool,
) -> Option<Inputs<'a>> {
    if caller.code.len() > FULL_BYTES {
        return None;
    }
    let mut literals = if named {
        facts.arguments.clone()
    } else {
        HashSet::new()
    };
    let mut patterns = HashSet::new();
    if matches!(
        caller.path.extension()?.to_str()?,
        "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx"
    ) {
        patterns.extend(facts.arguments.iter().copied());
        patterns.extend(facts.receivers.iter().map(|&(_, base)| base));
    }
    if literals.is_empty() && patterns.is_empty() {
        return None;
    }
    let (src, tree) = caller.snapshot()?;
    let node = support::focus_node(tree.root_node(), caller.lines)?;
    let anchors = rows.iter().map(|n| n - 1).collect();
    let refs = support::references(node, src, Some(&anchors));
    let free = |key: &&str| refs.get(&(*key, false)) == Some(&false);
    literals.retain(free);
    patterns.retain(free);
    (!literals.is_empty() || !patterns.is_empty()).then_some(Inputs {
        caller,
        literals,
        patterns,
    })
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    args: Vec<Inputs>,
    shown: &HashMap<&Path, HashSet<usize>>,
    options: &SearchOptions,
) {
    let mut budget = 280;
    let mut handled = HashSet::new();
    for group in args.iter().take(8) {
        let d = group.caller;
        if !handled.insert(d.path.as_path()) {
            continue;
        }
        let Some((src, tree)) = d.snapshot() else {
            continue;
        };
        let candidates = lookup(tree.root_node(), src);
        let mut selected = Vec::new();
        let mut inputs = HashSet::new();
        for input in args.iter().filter(|input| input.caller.path == d.path) {
            inputs.extend(input.literals.iter().copied());
            inputs.extend(input.patterns.iter().copied().filter(|key| {
                candidates
                    .get(key)
                    .copied()
                    .flatten()
                    .and_then(|node| node.child_by_field_name("value"))
                    .is_some_and(|value| value.kind() == "regex")
            }));
        }
        for _ in 0..2 {
            let mut next = HashSet::new();
            for name in inputs {
                let Some(Some(n)) = candidates.get(name) else {
                    continue;
                };
                // A source coordinate covers a full line. Never pull in a
                // second statement from a compressed or generated file.
                let decl = if n.kind() == "variable_declarator" {
                    n.parent().unwrap_or(*n)
                } else {
                    *n
                };
                let prefix = src[..decl.start_byte()]
                    .rsplit_once('\n')
                    .map_or(&src[..decl.start_byte()], |(_, s)| s);
                let suffix = src[decl.end_byte()..]
                    .split('\n')
                    .next()
                    .unwrap_or("")
                    .trim();
                let trailing_comment = decl.next_named_sibling().is_some_and(|comment| {
                    comment.kind() == "comment"
                        && comment.start_position().row == decl.end_position().row
                        && text(comment, src).trim_end() == suffix
                });
                if !prefix.trim().is_empty()
                    || !(matches!(suffix, "" | ";") || trailing_comment)
                    || n.kind() == "variable_declarator" && decl.named_child_count() != 1
                {
                    continue;
                }
                let (lo, hi) = range(*n);
                if hi - lo >= 8 || selected.contains(&(lo, hi)) {
                    continue;
                }
                selected.push((lo, hi));
                let mut pending = vec![*n];
                while let Some(q) = pending.pop() {
                    if q.kind() == "identifier" {
                        next.insert(text(q, src));
                    } else if !q.kind().contains("string") {
                        pending.extend(named(q));
                    }
                }
            }
            if next.len() > 64 {
                break;
            }
            inputs = next;
        }
        selected.sort_unstable();
        let mut rows = shown[d.path.as_path()].clone();
        let source = src.lines().collect::<Vec<_>>();
        for run in selected.chunk_by(|a, b| a.1 + 1 == b.0) {
            let (lo, hi) = (run[0].0, run[run.len() - 1].1);
            if lo == 0 || hi > source.len() || (lo..=hi).any(|n| rows.contains(&n)) {
                continue;
            }
            let code = source[lo - 1..hi].join("\n");
            let cost = count_block_tokens(&code);
            if cost > budget
                || out.len() >= options.max_results.unwrap_or(usize::MAX)
                || !fits_page(out, None, &code, options)
            {
                continue;
            }
            budget -= cost;
            rows.extend(lo..=hi);
            out.push(SearchResult {
                file: d.path.to_string_lossy().into_owned(),
                lines: (lo, hi),
                context_role: Some(ContextRole::Related),
                code,
                ..Default::default()
            });
        }
    }
}
