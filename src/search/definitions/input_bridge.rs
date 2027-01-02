//! Supply a missing implementation between two displayed definitions. Input
//! alignment plus a local use can identify related source even when a dynamic
//! receiver precludes a dispatch claim. Never annotate a call site here.
use super::super::search_output::binding;
use super::*;
use related::commonjs::named;
use support::{range, text};

fn walk(body: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    let mut pending = vec![body];
    std::iter::from_fn(move || {
        while let Some(n) = pending.pop() {
            if n != body && within::nested_function(n)
                || n.kind().contains("lambda")
                || matches!(n.kind(), "class" | "class_definition" | "class_declaration")
            {
                continue;
            }
            pending.extend(named(n));
            return Some(n);
        }
        None
    })
}

// Return a receiver only for a syntactic invocation. Nested member chains,
// computed names, data fields and mentions in comments cannot qualify.
fn receiver<'a>(n: Node<'a>, src: &str, name: &str) -> Option<Option<Node<'a>>> {
    if !matches!(n.kind(), "call" | "call_expression" | "method_invocation") {
        return None;
    }
    let f = n
        .child_by_field_name("function")
        .or_else(|| n.child_by_field_name("method"))
        .or_else(|| n.child_by_field_name("name"))?;
    let id = ["attribute", "property", "field"]
        .into_iter()
        .find_map(|k| f.child_by_field_name(k))
        .unwrap_or(f);
    if text(id, src) != name {
        return None;
    }
    let recv = n
        .child_by_field_name("receiver")
        .or_else(|| n.child_by_field_name("object"))
        .or_else(|| f.child_by_field_name("object"))
        .or_else(|| f.child_by_field_name("operand"))
        .or_else(|| f.child_by_field_name("value"));
    (recv.is_some() || f == id).then_some(recv)
}

pub(super) fn formals<'a>(decl: Node, src: &'a str) -> Option<(Vec<&'a str>, usize)> {
    if !matches!(decl.kind(), "method" | "singleton_method") {
        let names = arguments::formals(decl, src, true)?;
        return Some((names, usize::MAX));
    }
    let mut names = vec![];
    let mut positional = 0;
    for p in named(decl.child_by_field_name("parameters")?).filter(|n| !n.is_extra()) {
        let id = match p.kind() {
            "identifier" => p,
            "optional_parameter" | "keyword_parameter" => p.child_by_field_name("name")?,
            _ => return None,
        };
        if p.kind() != "keyword_parameter" {
            if names.len() != positional {
                return None;
            }
            positional += 1;
        }
        names.push(text(id, src));
    }
    Some((names, positional))
}

// Require a single visible forwarding site. Do not pool identifiers from
// different calls, reorder positional arguments, or guess through spreads.
fn inputs<'a>(
    caller: &Candidate,
    rows: &HashSet<usize>,
    target: &Candidate,
    params: &[&'a str],
    positional: usize,
    words: &[&str],
) -> Option<HashSet<&'a str>> {
    caller.with_body(|body, src| {
        let mut sites = walk(body).filter_map(|n| Some((n, receiver(n, src, &target.name)?)));
        let (call, recv) = sites.next()?;
        if sites.next().is_some() {
            return None;
        }
        match recv {
            Some(r) if r.kind() == "identifier" && !matches!(text(r, src), "self" | "cls") => {
                let name = text(r, src);
                // The receiver may be dynamic. Reject contrary evidence
                // even when the middle method matches every input name.
                if walk(body).any(|n| {
                    binding(n).is_some_and(|b| roots::words_of(text(b, src)).contains(&name))
                }) {
                    return None;
                }
                if let Some(params) = body.parent()?.child_by_field_name("parameters") {
                    for p in named(params) {
                        if let Some(ty) = p.child_by_field_name("type") {
                            let id = p
                                .child_by_field_name("name")
                                .or_else(|| p.child_by_field_name("pattern"))
                                .or_else(|| p.named_child(0))?;
                            if text(id, src) == name
                                && !roots::words_of(text(ty, src))
                                    .contains(&qualified::owner(target))
                            {
                                return None;
                            }
                        }
                    }
                }
            }
            None if caller.name != target.name
                && target.owner.is_empty()
                && caller.same_scope(target) =>
            {
                ()
            }
            _ => return None,
        }
        let args = call.child_by_field_name("arguments")?;
        if !(range(call).0..=range(args).1).all(|r| rows.contains(&r)) {
            return None;
        }
        let mut found = HashSet::new();
        for (i, arg) in named(args).filter(|n| !n.is_extra()).enumerate() {
            let (key, value) = match arg.kind() {
                "identifier" if i < positional => (*params.get(i)?, arg),
                "pair" | "keyword_argument" => {
                    let key = arg
                        .child_by_field_name("key")
                        .or_else(|| arg.child_by_field_name("name"))?;
                    let index = params.iter().position(|&p| p == text(key, src))?;
                    if arg.kind() == "pair"
                        && (key.kind() != "hash_key_symbol" || index < positional)
                    {
                        return None;
                    }
                    (params[index], arg.child_by_field_name("value")?)
                }
                "hash_splat_argument" | "dictionary_splat" => break,
                _ => return None,
            };
            if key.len() >= 3
                && words.contains(&key)
                && value.kind() == "identifier"
                && text(value, src) == key
                && !found.insert(key)
            {
                return None;
            }
        }
        Some(found)
    })
}

fn in_guard(call: Node, src: &str, values: &HashSet<&str>) -> bool {
    std::iter::successors(call.parent(), |p| p.parent()).any(|p| {
        p.child_by_field_name("condition").is_some_and(|cond| {
            cond.start_byte() <= call.start_byte()
                && call.end_byte() <= cond.end_byte()
                && walk(cond).any(|n| {
                    n.kind() == "identifier"
                        && values.contains(text(n, src))
                        && n.parent().is_some_and(|p| {
                            ![
                                "method",
                                "attribute",
                                "property",
                                "name",
                                "function",
                                "field",
                            ]
                            .into_iter()
                            .any(|k| p.child_by_field_name(k) == Some(n))
                        })
                })
        })
    })
}

fn bridges(
    caller: &Candidate,
    rows: &HashSet<usize>,
    d: &Candidate,
    helper: &Candidate,
    words: &[&str],
) -> Option<bool> {
    let requested = |c: &Candidate| words.contains(&c.name.trim_end_matches(['!', '?']));
    let endpoints = requested(caller) && requested(helper);
    let forwards = requested(d) && d.name == caller.name;
    if !endpoints && !forwards {
        return None;
    }
    d.with_body(|body, src| {
        let decl = body.parent()?;
        if !related::unconditional(&d.path, decl, src) {
            return None;
        }
        let (params, positional) = formals(decl, src)?;
        let values = inputs(caller, rows, d, &params, positional, words)?;
        if values.is_empty()
            || (!endpoints && values.len() < 2)
            || params.contains(&helper.name.as_str())
        {
            return None;
        }
        let local = support::receiver_binding(decl, src).map(|n| text(n, src));
        // The same helper can check two bounds separately. Require either
        // one invocation with both values or an identical argument slot.
        let mut slots = HashMap::new();
        let mut forwarded = false;
        let mut guarded = false;
        for n in walk(body) {
            let bind = if n.kind() == "block_parameters" {
                Some(n)
            } else {
                binding(n)
            };
            if bind.is_some_and(|b| {
                roots::words_of(text(b, src))
                    .iter()
                    .any(|v| values.contains(v) || *v == helper.name || Some(*v) == local)
            }) {
                return None;
            }
            // In Ruby an unqualified predicate ending in ? is a call
            // even without parentheses. It cannot name a local variable.
            if endpoints
                && n.kind() == "identifier"
                && helper.name.ends_with('?')
                && matches!(decl.kind(), "method" | "singleton_method")
                && text(n, src) == helper.name
                && n.parent()?.kind() != "call"
            {
                guarded |= in_guard(n, src, &values);
                continue;
            }
            match receiver(n, src, &helper.name) {
                Some(None) if d.owner.is_empty() || d.implicit_receiver() => (),
                Some(Some(r))
                    if matches!(r.kind(), "self" | "this") || Some(text(r, src)) == local =>
                {
                    ()
                }
                _ => continue,
            }
            guarded |= endpoints && in_guard(n, src, &values);
            if let Some(args) = n.child_by_field_name("arguments") {
                let mut passed = HashSet::new();
                for (slot, a) in named(args).filter(|a| !a.is_extra()).enumerate() {
                    if a.kind() == "identifier" && values.contains(text(a, src)) {
                        passed.insert(text(a, src));
                        forwarded |= slots
                            .insert(slot, text(a, src))
                            .is_some_and(|prev| prev != text(a, src));
                    }
                }
                forwarded |= passed.len() >= 2;
            }
        }
        Some(guarded || forwards && forwarded)
    })
}

pub(super) fn follow(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) -> Option<()> {
    let words = roots::query_words(options)?;
    if intent.forced
        || intent.identifier.is_some()
        || out.len() < 2
        || out.len() >= options.max_results.unwrap_or(usize::MAX)
    {
        return None;
    }
    if !docs
        .iter()
        .take(48)
        .any(|d| words.contains(&d.name.trim_end_matches(['!', '?'])))
    {
        return None;
    }
    let usable = |d: &Candidate| {
        d.eligible
            && !d.test
            && !d.lexical_owner
            && evidence::linkable(d)
            && d.name.len() >= 3
            && allowed.contains(d.path.as_ref())
    };
    let shown: Vec<_> = docs
        .iter()
        .take(48)
        .filter(|d| usable(d))
        .filter_map(|d| {
            let h = out.iter().find(|h| {
                h.lines == d.lines
                    && Path::new(&h.file) == d.path.as_path()
                    && matches!(
                        h.context_role,
                        Some(ContextRole::Primary | ContextRole::Support | ContextRole::Related)
                    )
            })?;
            let rows = within::visible(h, d)?;
            (rows.contains(&(d.name_row + 1)) && rows.len() >= d.header_lines).then_some((d, rows))
        })
        .collect();
    if shown.len() < 2 {
        return None;
    }
    let mut checks = 0;
    let mut winner = None;
    for d in docs.iter().take(32) {
        if !usable(d)
            || d.lines.1 - d.lines.0 >= FULL_LINES
            || d.code.len() > 2400
            || cooccurrence::overlap(d, out)
        {
            continue;
        }
        let found = shown.iter().any(|&(helper, _)| {
            d.path == helper.path
                && d.kind == helper.kind
                && d.static_method == helper.static_method
                && d.name != helper.name
                && d.code.contains(&helper.name)
                && (d.same_type(helper)
                    || d.owner.is_empty() && helper.owner.is_empty() && d.same_scope(helper))
                && shown.iter().any(|(a, rows)| {
                    !std::ptr::eq(*a, helper) && a.code.contains(&d.name) && {
                        checks += 1;
                        checks <= 32 && bridges(a, rows, d, helper, &words) == Some(true)
                    }
                })
        });
        if found && winner.replace(d).is_some() {
            return None;
        }
    }
    let d = winner?;
    if checks <= 32 && count_block_tokens(&d.code) <= 420 {
        requested::show_related(out, d, intent, options);
    }
    Some(())
}
