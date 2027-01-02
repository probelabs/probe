//! Restore small decisions about arguments of a visible, resolved call.
//! Only add exact source to an existing gap. Do not change the lexical rank
//! or assert which branch would execute.
use super::super::search_output::{compact_rows, prepared_lines, record_omitted_decision};
use super::*;
use related::commonjs::{named, single};
use support::{range, text};

pub(super) fn simple_name<'a>(param: Node, src: &'a str) -> Option<&'a str> {
    let id = match param.kind() {
        "identifier" => param,
        "typed_parameter" => param.named_child(0)?,
        "parameter" | "required_parameter" | "optional_parameter" => {
            param.child_by_field_name("pattern")?
        }
        "parameter_declaration"
        | "default_parameter"
        | "typed_default_parameter"
        | "formal_parameter" => param.child_by_field_name("name")?,
        _ => return None,
    };
    (id.kind() == "identifier").then(|| text(id, src))
}

pub(super) fn formals<'a>(method: Node, src: &'a str, complete: bool) -> Option<Vec<&'a str>> {
    let params = method.child_by_field_name("parameters")?;
    let mut names = vec![];
    for p in named(params).filter(|n| !n.is_extra()) {
        match p.kind() {
            "variadic_parameter_declaration" if !complete => break,
            "keyword_separator" if complete => return None,
            "keyword_separator" | "positional_separator" | "self_parameter" => continue,
            "parameter_declaration" => {
                p.child_by_field_name("name")?;
                let mut c = p.walk();
                for id in p.children_by_field_name("name", &mut c) {
                    names.push(text(id, src));
                }
            }
            _ => names.push(simple_name(p, src)?),
        }
    }
    if support::receiver_binding(method, src).is_some() && method.kind() == "function_definition" {
        names.remove(0);
    }
    Some(names)
}

fn call_at<'a>(caller: Node<'a>, src: &str, line: usize, name: &str) -> Option<Node<'a>> {
    let mut stack = vec![caller.child_by_field_name("body")?];
    let mut matched = None;
    while let Some(n) = stack.pop() {
        if within::nested_function(n) || n.kind().contains("lambda") {
            continue;
        }
        if matches!(n.kind(), "call" | "call_expression" | "method_invocation") {
            let callee = n
                .child_by_field_name("function")
                .or_else(|| n.child_by_field_name("name"))?;
            let id = ["attribute", "property", "field"]
                .into_iter()
                .find_map(|k| callee.child_by_field_name(k))
                .unwrap_or(callee);
            if text(id, src) == name && (range(id).0 != line || matched.replace(n).is_some()) {
                return None;
            }
        }
        stack.extend(named(n));
    }
    matched
}

pub(super) fn visible(hit: &SearchResult, src: &str) -> Option<HashSet<usize>> {
    if hit.matched_lines.is_some() || hit.lines.0 == 0 || hit.lines.1 < hit.lines.0 {
        return None;
    }
    let lines: Vec<_> = src
        .lines()
        .skip(hit.lines.0 - 1)
        .take(hit.lines.1 - hit.lines.0 + 1)
        .collect();
    let mut seen = HashSet::new();
    for (row, line) in prepared_lines(hit) {
        if let Some(n) = row {
            if lines.get(n.checked_sub(hit.lines.0)?)?.trim() != line.trim() {
                return None;
            }
            seen.insert(n);
        }
    }
    Some(seen)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Value<'a> {
    Bool(bool),
    Int(i64),
    Str(&'a str),
    Symbol(&'a str),
}

fn atom<'a>(n: Node, src: &'a str) -> Option<Value<'a>> {
    (n.kind() != "identifier")
        .then(|| literal(text(n, src)))
        .flatten()
}

// Compare inline choices at the same argument position, never variable names.
pub(super) fn contrasting_literals(left: Node, right: Node, src: &str) -> bool {
    let values = |args| {
        named(args)
            .filter(|n| !n.is_extra())
            .map(|n| {
                // After an unpacked argument the source position no
                // longer determines the formal parameter.
                (!matches!(
                    n.kind(),
                    "spread_element"
                        | "list_splat"
                        | "dictionary_splat"
                        | "variadic_argument"
                        | "keyword_argument"
                ))
                .then(|| atom(n, src))
            })
            .collect::<Option<Vec<_>>>()
    };
    let (Some(a), Some(b)) = (values(left), values(right)) else {
        return false;
    };
    a.len() == b.len()
        && a.into_iter()
            .zip(b)
            .any(|pair| matches!(pair, (Some(x), Some(y)) if x != y))
}

fn literal(s: &str) -> Option<Value<'_>> {
    match s {
        "true" | "True" => Some(Value::Bool(true)),
        "false" | "False" => Some(Value::Bool(false)),
        _ if s.len() >= 2
            && s.starts_with(['\'', '"'])
            && s.as_bytes().first() == s.as_bytes().last()
            && !s[1..s.len() - 1].contains(['\'', '"', '\\']) =>
        {
            Some(Value::Str(&s[1..s.len() - 1]))
        }
        _ => s.parse().ok().map(Value::Int),
    }
}

type Inputs<'a> = HashMap<&'a str, Value<'a>>;

// Return evidence for a guard, never a dispatch claim. An unknown operand
// cannot select an arm of a conjunction whose other operand is false.
fn condition(n: Node, src: &str, params: &Inputs, depth: u8) -> Option<bool> {
    let depth = depth.checked_sub(1)?;
    let test = |n| condition(n, src, params, depth);
    match n.kind() {
        "identifier" => match params.get(text(n, src))? {
            Value::Bool(v) => Some(*v),
            _ => None,
        },
        "parenthesized_expression" => test(n.named_child(0)?),
        "unary_expression" | "not_operator" if text(n, src).starts_with(['!', 'n']) => {
            test(n.named_child(0)?).map(|v| !v)
        }
        "binary_operator" | "binary_expression" | "comparison_operator" | "boolean_operator"
            if n.named_child_count() == 2 =>
        {
            let left = n.named_child(0)?;
            let right = n.named_child(1)?;
            let op = src[left.end_byte()..right.start_byte()].trim();
            if matches!(op, "and" | "&&" | "or" | "||") {
                let a = test(left);
                let b = test(right);
                let and = matches!(op, "and" | "&&");
                return match (a, b) {
                    (Some(x), Some(y)) => Some(if and { x && y } else { x || y }),
                    (Some(x), _) | (_, Some(x)) if x != and => Some(x),
                    _ => None,
                };
            }
            if ![left, right]
                .iter()
                .any(|&v| v.kind() == "identifier" && params.contains_key(text(v, src)))
            {
                return None;
            }
            let val = |v| {
                let key = text(v, src);
                params
                    .get(key)
                    .copied()
                    .or_else(|| atom(v, src))
                    .or_else(|| params.values().find(|x| **x == Value::Symbol(key)).copied())
            };
            let (a, b) = (val(left)?, val(right)?);
            if std::mem::discriminant(&a) != std::mem::discriminant(&b)
                || matches!(a, Value::Symbol(_)) && a != b
            {
                return None;
            }
            match (op, a, b) {
                ("==" | "===", _, _) => Some(a == b),
                ("!=" | "!==", _, _) => Some(a != b),
                ("is", Value::Bool(x), Value::Bool(y)) => Some(x == y),
                ("is not", Value::Bool(x), Value::Bool(y)) => Some(x != y),
                ("<", Value::Int(x), Value::Int(y)) => Some(x < y),
                (">", Value::Int(x), Value::Int(y)) => Some(x > y),
                ("<=", Value::Int(x), Value::Int(y)) => Some(x <= y),
                (">=", Value::Int(x), Value::Int(y)) => Some(x >= y),
                _ => None,
            }
        }
        _ => None,
    }
}

fn guards(
    body: Node,
    src: &str,
    mut params: Inputs,
    terms: &[String],
    selected: &mut HashSet<usize>,
) {
    let mut stack = vec![body];
    let mut tests = vec![];
    let mut exclude = HashSet::new();
    let mut callbacks = vec![];
    while let Some(n) = stack.pop() {
        if within::nested_function(n) || n.kind().contains("lambda") {
            // Registering a callback is not evidence of the decisions it
            // makes later. Avoid restoring the whole enclosing arm as well.
            callbacks.push(range(n).0);
            continue;
        }
        let write = match n.kind() {
            "range_clause" | "for_in_clause" | "for_in_statement" | "for_statement" => {
                n.child_by_field_name("left")
            }
            "named_expression" => n.child_by_field_name("name"),
            "for_expression" => n.child_by_field_name("pattern"),
            "as_pattern_target" | "inc_statement" | "dec_statement" | "update_expression" => {
                Some(n)
            }
            _ => super::super::search_output::binding(n),
        };
        if let Some(lhs) = write {
            for id in text(lhs, src).split(|c: char| !c.is_alphanumeric() && c != '_') {
                params.remove(id);
            }
        }
        if matches!(n.kind(), "if_statement" | "if_expression" | "elif_clause") {
            tests.push(n);
        }
        // If the question names a case, keep the switch and the requested
        // arm together. Do not expand sibling cases in the new excerpt.
        if matches!(n.kind(), "expression_switch_statement" | "switch_body")
            && !text(n, src).contains("fallthrough")
        {
            let cases: Vec<_> = named(n)
                .filter(|c| matches!(c.kind(), "expression_case" | "switch_case"))
                .collect();
            let relevant = |c: Node| {
                c.child_by_field_name("value")
                    .is_some_and(|v| term_mask(text(v, src), terms) != 0)
            };
            if cases.iter().any(|&c| relevant(c)) {
                for c in cases.into_iter().filter(|&c| !relevant(c)) {
                    let (lo, hi) = range(c);
                    exclude.extend(lo..=hi);
                }
            }
        }
        stack.extend(named(n));
    }
    let mut rows = vec![];
    for n in tests {
        let Some(check) = n.child_by_field_name("condition") else {
            continue;
        };
        let Some(active) = condition(check, src, &params, 8) else {
            continue;
        };
        // Exclude ruled-out arms from every proposed span, including
        // overlapping spans from a parent or a nested condition.
        let (lo, mut hi) = range(n);
        if !active {
            let fallback = n.next_named_sibling().filter(|v| {
                matches!(
                    v.kind(),
                    "return_statement" | "return_expression" | "raise_statement"
                )
            });
            if let Some(next) = fallback.filter(|_| {
                super::super::search_output::early_exit_guard(n)
                    && matches!(
                        check.kind(),
                        "identifier" | "not_operator" | "unary_expression"
                    )
            }) {
                hi = range(next).1;
                if hi - lo < 12 {
                    rows.push((lo, hi))
                }
            } else {
                exclude.extend(lo..=hi);
            }
            continue;
        }
        if let Some(other) = n.child_by_field_name("alternative") {
            let (a, b) = range(other);
            exclude.extend(a.max(range(check).1 + 1)..=b);
        }
        if hi - lo >= 12 || n.child_by_field_name("alternative").is_some() {
            let Some(arm) = n.child_by_field_name("consequence") else {
                continue;
            };
            hi = range(arm).1;
        }
        if hi - lo < 12 {
            rows.push((lo, hi));
        }
    }
    rows.sort_unstable();
    let mut spare = 16;
    for (lo, hi) in rows {
        if callbacks.iter().any(|line| (lo..=hi).contains(line)) {
            continue;
        }
        let kept = (lo..=hi).filter(|n| !exclude.contains(n));
        let cost = kept.clone().filter(|n| !selected.contains(n)).count();
        if cost <= spare {
            selected.extend(kept);
            spare -= cost;
        }
    }
}

fn proposal(
    caller: &SearchResult,
    hit: &SearchResult,
    terms: &[String],
    recovery: bool,
) -> Option<(String, String)> {
    let site = hit.call_site.as_ref()?;
    let (src, tree) = related::parse(Path::new(&caller.file))?;
    let outer = support::focus_node(tree.root_node(), caller.lines)?;
    let (target, parsed) = related::parse(Path::new(&hit.file))?;
    let decl = support::focus_node(parsed.root_node(), hit.lines)?;
    if outer.has_error() || decl.has_error() {
        return None;
    }
    let call = call_at(outer, &src, site.line, text(function_name(decl)?, &target))?;
    let seen = visible(caller, &src)?;
    let (lo, hi) = range(call);
    if !(lo..=hi).all(|n| seen.contains(&n)) {
        return None;
    }
    let formals = formals(decl, &target, false)?;
    let mut params = Inputs::new();
    let mut supplied = HashSet::new();
    for (i, arg) in named(call.child_by_field_name("arguments")?)
        .filter(|n| !n.is_extra())
        .enumerate()
    {
        if arg.kind() == "variadic_argument" && i == formals.len() {
            break; // Go's final slice cannot change preceding fixed arguments.
        }
        if matches!(
            arg.kind(),
            "dictionary_splat" | "list_splat" | "spread_element" | "variadic_argument"
        ) {
            return None;
        }
        let (id, value) = if arg.kind() == "keyword_argument" {
            let keyword = text(arg.child_by_field_name("name")?, &src);
            (
                *formals.iter().find(|&&p| p == keyword)?,
                arg.child_by_field_name("value")?,
            )
        } else {
            (*formals.get(i)?, arg)
        };
        if !supplied.insert(id) {
            return None;
        }
        let raw = text(value, &src);
        if let Some(v) = atom(value, &src).or_else(|| {
            (caller.file == hit.file
                && value.kind() == "identifier"
                && raw.chars().any(char::is_uppercase)
                && !raw.chars().any(char::is_lowercase)
                && single(named(tree.root_node()).filter(|&n| {
                    text(n, &src).starts_with("const ")
                        && support::declaration(n, &src).is_some_and(|(name, _)| name == raw)
                        && support::unwrap_declaration(n)
                            .child_by_field_name("value")
                            .and_then(|v| atom(v, &src))
                            .is_some()
                }))
                .is_some()
                && support::references(outer, &src, None).contains_key(&(raw, false))
                && support::references(decl, &target, None).contains_key(&(raw, false)))
            .then_some(Value::Symbol(raw))
        }) {
            params.insert(id, v);
        }
    }
    // The line filter is only a prefilter. A comment or string containing
    // a boolean must never trigger a new link.
    if recovery && !params.values().any(|v| matches!(v, Value::Bool(_))) {
        return None;
    }
    for p in named(decl.child_by_field_name("parameters")?) {
        if let Some(id) = simple_name(p, &target).filter(|id| !supplied.contains(id)) {
            if let Some(default) = p
                .child_by_field_name("value")
                .and_then(|v| atom(v, &target))
            {
                params.entry(id).or_insert(default);
            }
        }
    }
    if params.is_empty() {
        return None;
    }
    let mut selected = visible(hit, &target)?;
    let before = selected.len();
    guards(
        decl.child_by_field_name("body")?,
        &target,
        params,
        terms,
        &mut selected,
    );
    if selected.len() == before {
        return None;
    }
    let start = hit.lines.0;
    if recovery {
        let last = range(decl.child_by_field_name("parameters")?).1;
        if last.saturating_sub(start) >= 8 {
            return None;
        }
        selected.extend(start..=last);
    }
    let full = target
        .lines()
        .skip(start - 1)
        .take(hit.lines.1 - start + 1)
        .collect::<Vec<_>>();
    let code = compact_rows(
        hit.lines,
        full.iter()
            .enumerate()
            .map(|(i, &s)| (start + i, s))
            .filter(|(n, _)| selected.contains(n)),
    );
    Some((code, full.join("\n")))
}

fn recover(out: &mut Vec<SearchResult>, options: &SearchOptions, intent: &Intent) {
    // A long helper may be absent, or have surfaced without a link.
    let Some(first) = out.first() else { return };
    if first.context_role != Some(ContextRole::Primary)
        || first.lines.0 == 0
        || first.code.len() > FULL_BYTES
    {
        return;
    }
    let anchors: Vec<_> = prepared_lines(first)
        .filter(|(_, s)| {
            s.split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|w| matches!(w, "true" | "True" | "false" | "False"))
        })
        .filter_map(|(n, _)| n?.checked_sub(first.lines.0))
        .collect();
    if anchors.is_empty() {
        return;
    }
    let delegates = support::argument_delegates(
        Path::new(&first.file),
        first.lines,
        options.allow_tests,
        &anchors,
    );
    for mut d in delegates.into_iter().take(3) {
        let index = out
            .iter()
            .position(|r| r.file == d.file && r.lines.0 == d.lines.0);
        if let Some(i) = index {
            let h = &out[i];
            if h.lines != d.lines
                || h.context_role != Some(ContextRole::Support)
                || h.call_site.is_some()
                || !h.code.contains(" omitted ...")
            {
                continue;
            }
            d.code.clone_from(&h.code);
        } else {
            if out.len() >= options.max_results.unwrap_or(usize::MAX) {
                continue;
            }
            d.code = d.code.lines().next().unwrap_or_default().to_owned();
        }
        let Some((code, full)) = proposal(&out[0], &d, &intent.terms, true) else {
            continue;
        };
        if code.len() > FULL_BYTES || !fits_page(out, index, &code, options) {
            continue;
        }
        let dest = if let Some(i) = index {
            out[i].call_site = d.call_site;
            &mut out[i]
        } else {
            out.push(d);
            out.last_mut().unwrap()
        };
        dest.code = code;
        record_omitted_decision(dest, &full, &intent.terms);
        break;
    }
}

pub(super) fn restore(out: &mut Vec<SearchResult>, options: &SearchOptions, intent: &Intent) {
    let mut attempts = 0;
    for i in 1..out.len().min(16) {
        let hit = &out[i];
        let Some(site) = hit.call_site.as_ref() else {
            continue;
        };
        if hit.context_role != Some(ContextRole::Support)
            || !hit.code.contains(" omitted ...")
            || hit.lines.1.saturating_sub(hit.lines.0) > 1500
        {
            continue;
        }
        let Some(caller) = single(
            out[..i]
                .iter()
                .filter(|h| h.file == site.file && (h.lines.0..=h.lines.1).contains(&site.line)),
        ) else {
            continue;
        };
        attempts += 1;
        if attempts > 4 {
            break;
        }
        let Some((code, full)) = proposal(caller, hit, &intent.terms, false) else {
            continue;
        };
        if code.len() <= FULL_BYTES && fits_page(out, Some(i), &code, options) {
            out[i].code = code;
            record_omitted_decision(&mut out[i], &full, &intent.terms);
        }
    }
    recover(out, options, intent);
}

// A Go var initializer is evidence of an initial value, not a promise that
// it stays constant. Show the exact declaration, including its keyword.
pub(super) fn values(out: &mut Vec<SearchResult>, options: &SearchOptions, intent: &Intent) {
    let Some(first) = out.first() else { return };
    if !first.file.ends_with(".go") || out.len() >= options.max_results.unwrap_or(usize::MAX) {
        return;
    }
    let Some((src, tree)) = related::parse(Path::new(&first.file)) else {
        return;
    };
    let root = tree.root_node();
    let mut values = HashMap::new();
    for decl in named(root).filter(|n| matches!(n.kind(), "const_declaration" | "var_declaration"))
    {
        for spec in named(decl).filter(|n| matches!(n.kind(), "const_spec" | "var_spec")) {
            let (Some(id), Some(expr)) = (
                spec.child_by_field_name("name"),
                spec.child_by_field_name("value"),
            ) else {
                continue;
            };
            let name = text(id, &src);
            if term_mask(name, &intent.terms) == 0 || literal(text(expr, &src)).is_none() {
                continue;
            }
            let node = if range(decl).0 == range(decl).1 {
                decl
            } else if spec.kind() == "const_spec" {
                spec
            } else {
                continue;
            };
            if text(node, &src).len() > 180 {
                continue;
            }
            values
                .entry(name)
                .and_modify(|old| *old = None)
                .or_insert(Some(node));
        }
    }
    if values.is_empty() {
        return;
    }
    let mut wanted = HashSet::new();
    for h in out
        .iter()
        .take(16)
        .filter(|h| h.file == first.file && h.context_role != Some(ContextRole::Alternative))
    {
        if !values.keys().any(|name| h.code.contains(name)) {
            continue;
        }
        let Some(focus) = support::focus_node(root, h.lines) else {
            continue;
        };
        let Some(rows) = visible(h, &src) else {
            continue;
        };
        let mut anchors = HashSet::new();
        let mut stack = vec![focus];
        while let Some(n) = stack.pop() {
            if n != focus && within::nested_function(n) {
                continue;
            }
            if let Some(check) = n.child_by_field_name("condition").or_else(|| {
                (h.lines == first.lines)
                    .then(|| n.child_by_field_name("arguments"))
                    .flatten()
            }) {
                let (lo, hi) = range(check);
                anchors.extend((lo..=hi).filter(|n| rows.contains(n)).map(|n| n - 1));
            }
            stack.extend(named(n));
        }
        if anchors.is_empty() {
            continue;
        }
        for ((name, member), called) in support::references(focus, &src, Some(&anchors)) {
            if member || called {
                continue;
            }
            if let Some(Some(node)) = values.get(name) {
                wanted.insert(*node);
            }
        }
    }
    let mut hits: Vec<_> = wanted
        .into_iter()
        .map(|node| SearchResult {
            file: first.file.clone(),
            lines: range(node),
            node_type: node.kind().to_owned(),
            code: text(node, &src).to_owned(),
            context_role: Some(ContextRole::Related),
            ..Default::default()
        })
        .collect();
    hits.sort_by_key(|h| h.lines);
    for h in hits.into_iter().take(2) {
        if !out
            .iter()
            .any(|r| r.file == h.file && r.lines.0 <= h.lines.0 && r.lines.1 >= h.lines.1)
            && out.len() < options.max_results.unwrap_or(usize::MAX)
            && fits_page(out, None, &h.code, options)
        {
            out.push(h);
        }
    }
}

pub(in crate::search) struct Signature<'a> {
    pub(in crate::search) name: &'a str,
    args: Vec<&'a str>,
}

impl<'a> Signature<'a> {
    pub(in crate::search) fn parse(options: &'a SearchOptions<'_>) -> Option<Self> {
        let [query] = options.queries else {
            return None;
        };
        if options.exact
            || options.files_only
            || options.dry_run
            || options.no_merge
            || options.reranker != "bm25"
            || query.len() > 2048
        {
            return None;
        }
        let (name, params) = query.trim().strip_suffix(')')?.split_once('(')?;
        let identifier = |s: &str| {
            s.starts_with(|c: char| c.is_alphabetic() || c == '_')
                && s.chars().all(|c| c.is_alphanumeric() || c == '_')
                && !matches!(s.to_ascii_lowercase().as_str(), "and" | "or" | "not")
        };
        if !identifier(name) || !compound(name) {
            return None;
        }
        let args: Vec<_> = params.split(',').map(str::trim).collect();
        args.iter()
            .all(|s| identifier(s))
            .then_some(Self { name, args })
    }

    // The name narrows the scan. Use the argument list as a ranking hint,
    // never proof of dispatch. Preserve all caller and declaration blocks.
    pub(in crate::search) fn order(
        &self,
        hits: &mut [SearchResult],
        files: &[EarlyRankResult],
        options: &SearchOptions<'_>,
    ) {
        let Some(intent) = Intent::detect(&SearchOptions {
            queries: &[self.name.to_string()],
            ..*options
        }) else {
            return;
        };
        let pool: Vec<_> = files.iter().collect();
        let mut matches = HashMap::new();
        for doc in retrieve(
            None,
            None,
            &pool,
            &intent,
            options,
            None,
            Default::default(),
        )
        .0
        {
            if doc.eligible
                && doc.exact_name
                && doc.name == self.name
                && doc.lines.1 - doc.lines.0 < FULL_LINES
                && doc.code.len() <= FULL_BYTES
                && fits(&doc.code, options)
                && doc.with_body(|body, src| Some(formals(body.parent()?, src, true)? == self.args))
                    == Some(true)
            {
                matches
                    .entry(doc.path.as_ref().clone())
                    .or_insert_with(Vec::new)
                    .push(doc);
            }
        }
        for hit in hits.iter_mut() {
            let Some(docs) = matches.get(Path::new(&hit.file)) else {
                continue;
            };
            let Some(doc) = docs
                .iter()
                .find(|d| (hit.lines.0..=hit.lines.1).contains(&(d.name_row + 1)))
            else {
                continue;
            };
            // Lexical context can begin before the declaration and
            // terminate halfway through it. Replace that window only if
            // every name hit falls in the declaration. Otherwise preserve
            // the other binding or caller alongside it.
            let mut occurrences = hit
                .code
                .lines()
                .enumerate()
                .filter(|(_, line)| line.contains(self.name))
                .map(|(offset, _)| hit.lines.0 + offset)
                .peekable();
            if occurrences.peek().is_some()
                && occurrences.all(|line| (doc.lines.0..=doc.lines.1).contains(&line))
            {
                *hit = result(doc, ContextRole::Candidate, &intent);
            } else if hit.lines.0 <= doc.lines.0
                && doc.lines.1 <= hit.lines.1
                && hit.lines.1 - hit.lines.0 < FULL_LINES
                && hit.code.len() <= FULL_BYTES
                && fits(&hit.code, options)
            {
                hit.context_role = Some(ContextRole::Candidate);
            }
        }
        hits.sort_by_key(|hit| hit.context_role.is_none());
        // Preserve the order through partial sorting in the page limiter.
        for (i, hit) in hits.iter_mut().enumerate() {
            hit.rank = Some(i + 1);
        }
    }
}
