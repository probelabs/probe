//! Follow a value-producing call in a visible excerpt, including a secondary
//! helper and a function inside a merged lexical block.
use super::super::search_output::{focused_rows, is_function, prepared_lines};
use super::*;
use related::commonjs::named;
use support::{range, text};

#[derive(Clone, Copy)]
struct Use {
    consumed: bool,
    arity: usize,
    nested: bool,
    returned: bool,
    unpacked: bool,
    mask: u16,
}

fn use_of(
    call: Node,
    body: Node,
    src: &str,
    terms: &[String],
    visible: &HashSet<usize>,
    rows: &HashSet<usize>,
) -> Option<Use> {
    let mut nested = false;
    let mut child = call;
    let mut mask = term_mask(text(call.child_by_field_name("function")?, src), terms);
    while let Some(p) = child.parent() {
        if matches!(p.kind(), "call" | "call_expression") {
            nested = true;
        }
        if matches!(p.kind(), "expression_list" | "tuple") && p.named_child_count() > 1 {
            return None;
        }
        let returned = matches!(
            p.kind(),
            "return_statement" | "return_expression" | "yield" | "yield_expression"
        ) || p == body
            && body.parent()?.kind() == "function_item"
            && child.next_named_sibling().is_none()
            && child.kind() != "expression_statement";
        let checked = p.child_by_field_name("condition") == Some(child);
        let key = match p.kind() {
            "assignment" | "short_var_declaration" | "assignment_statement"
                if p.child_by_field_name("right") == Some(child) =>
            {
                p.child_by_field_name("left")
            }
            "let_declaration" if p.child_by_field_name("value") == Some(child) => {
                p.child_by_field_name("pattern")
            }
            "variable_declarator" if p.child_by_field_name("value") == Some(child) => {
                p.child_by_field_name("name")
            }
            _ => None,
        };
        if returned || checked || key.is_some() {
            let context = if returned && p == body || checked {
                child
            } else {
                p
            };
            let (lo, hi) = range(context);
            if !visible.contains(&lo) || key.is_some_and(|k| !visible.contains(&range(k).0)) {
                return None;
            }
            if hi - lo < 8 && (lo..=hi).all(|n| visible.contains(&n)) {
                mask |= term_mask(text(context, src), terms);
            }
            let unpacked = key.is_some_and(|k| {
                matches!(
                    k.kind(),
                    "expression_list"
                        | "pattern_list"
                        | "tuple_pattern"
                        | "array_pattern"
                        | "object_pattern"
                        | "tuple"
                ) && k.named_child_count() > 1
            });
            return Some(Use {
                consumed: unpacked && related::consumed(call, src, Some(rows)),
                arity: call.child_by_field_name("arguments")?.named_child_count(),
                nested,
                returned,
                unpacked,
                mask,
            });
        }
        if p == body
            || is_function(p.kind())
            || matches!(
                p.kind(),
                "block"
                    | "statement_block"
                    | "statement_list"
                    | "expression_statement"
                    | "if_statement"
                    | "else_clause"
            )
        {
            break;
        }
        child = p;
    }
    None
}

fn sites<'a>(
    node: Node,
    src: &'a str,
    terms: &[String],
    visible: &HashSet<usize>,
) -> HashMap<(usize, &'a str), Use> {
    let mut uses = HashMap::new();
    let mut seen = HashSet::new();
    let Some(body) = node.child_by_field_name("body") else {
        return uses;
    };
    let rows = visible.iter().filter_map(|n| n.checked_sub(1)).collect();
    let mut stack = vec![body];
    while let Some(n) = stack.pop() {
        if n != body && is_function(n.kind()) {
            continue;
        }
        if matches!(n.kind(), "call" | "call_expression") {
            if let Some(f) = n.child_by_field_name("function") {
                let id = f
                    .child_by_field_name("field")
                    .or_else(|| f.child_by_field_name("attribute"))
                    .or_else(|| f.child_by_field_name("property"))
                    .or_else(|| f.child_by_field_name("name"))
                    .unwrap_or(f);
                let line = range(id).0;
                if visible.contains(&line) {
                    let key = (line, text(id, src));
                    if !seen.insert(key) {
                        uses.remove(&key);
                    } else if let Some(usage) = use_of(n, body, src, terms, visible, &rows) {
                        uses.insert(key, usage);
                    }
                }
            }
        }
        stack.extend(named(n));
    }
    uses
}

pub(in crate::search) fn append(
    out: &mut Vec<SearchResult>,
    options: &SearchOptions,
    allowed: &HashSet<PathBuf>,
) {
    // Never disable the file boundary pager or turn a clipped lexical
    // result into an unbounded page by attaching a supplemental block.
    let [q] = options.queries else { return };
    if out.iter().all(|h| h.context_role.is_none())
        && out.iter().map(|h| &h.file).collect::<HashSet<_>>().len() > 6
    {
        return;
    }
    if out.len() >= options.max_results.unwrap_or(usize::MAX) {
        return;
    }
    let mut clean = String::new();
    words(q, |word| {
        clean.push_str(word);
        clean.push(' ')
    });
    clean.push('?');
    let Some(intent) = Intent::detect(&SearchOptions {
        queries: std::slice::from_ref(&clean),
        ..*options
    }) else {
        return;
    };
    let terms: Vec<_> = intent.terms.into_iter().filter(|w| w.len() >= 3).collect();
    if terms.is_empty() {
        return;
    }
    let mut frequency = [0u32; 16];
    for h in out.iter().take(16) {
        let mask = term_mask(&h.code, &terms);
        for (i, count) in frequency.iter_mut().enumerate() {
            *count += u32::from(mask & (1 << i) != 0);
        }
    }
    let rarity = |mask: u16| {
        frequency
            .iter()
            .enumerate()
            .filter(|(i, _)| mask & (1 << i) != 0)
            .map(|(_, n)| 16 / (n + 1))
            .sum::<u32>()
    };
    let mut proposals = Vec::new();
    let mut visited = HashSet::new();
    let mut attempts = 0;
    let named_member = qualified::member(q).is_some();
    let primary = &out[0];
    for h in out.iter().take(16) {
        // For a qualified request, follow the selected method or a
        // verified call from it. A different helper on the page may be
        // about the same type without lying on the requested path.
        let incoming = h.call_site.as_ref().filter(|site| {
            site.file == primary.file && (primary.lines.0..=primary.lines.1).contains(&site.line)
        });
        if named_member && !std::ptr::eq(h, primary) && incoming.is_none() {
            continue;
        }
        let parent_line = incoming.and_then(|site| {
            prepared_lines(primary).find_map(|(line, s)| (line == Some(site.line)).then_some(s))
        });
        let path = Path::new(&h.file);
        if !allowed.contains(path)
            || h.lines.0 == 0
            || h.context_role == Some(ContextRole::Alternative)
            || !options.allow_tests && is_test_file(path)
        {
            continue;
        }
        let Some((src, tree)) = related::parse(path) else {
            continue;
        };
        let root = tree.root_node();
        let visible: HashSet<_> = if super::super::search_output::prepared(h) {
            prepared_lines(h).filter_map(|(line, _)| line).collect()
        } else {
            focused_rows(h, &src)
        };
        let mut stack = vec![root];
        while let Some(n) = stack.pop() {
            let (lo, hi) = range(n);
            if lo > h.lines.1 || hi < h.lines.0 {
                continue;
            }
            if !is_function(n.kind()) {
                let mut children: Vec<_> = named(n).collect();
                children.reverse();
                stack.extend(children);
                continue;
            }
            if n.has_error() || hi - lo > 500 || !visited.insert((path, n.start_byte())) {
                continue;
            }
            let uses = sites(n, &src, &terms, &visible);
            let anchors: HashSet<_> = uses.keys().map(|(line, _)| line - 1).collect();
            if anchors.is_empty() {
                continue;
            }
            attempts += 1;
            if attempts > 12 {
                break;
            }
            let mut relative: Vec<_> = anchors.iter().map(|i| i + 1 - lo).collect();
            relative.sort_unstable();
            let mut batch =
                related::delegates(path, &src, n, anchors, allowed, options.allow_tests, &terms);
            batch.extend(support::supporting_context_with_ranking(
                path,
                (lo, hi),
                options.allow_tests,
                Some(&relative),
                true,
                true,
            ));
            for d in batch {
                let Some(site) = &d.call_site else { continue };
                if out
                    .iter()
                    .any(|r| r.file == d.file && r.lines.0 <= d.lines.1 && r.lines.1 >= d.lines.0)
                {
                    continue;
                }
                let who = function_name(n).map(|id| text(id, &src)).unwrap_or("");
                let target = Path::new(&d.file);
                if !allowed.contains(target) || Path::new(&site.file) != path {
                    continue;
                }
                let Some((code, ast)) = related::parse(target) else {
                    continue;
                };
                let Some(node) = support::focus_node(ast.root_node(), d.lines) else {
                    continue;
                };
                let Some(name) = function_name(node) else {
                    continue;
                };
                let Some(usage) = uses.get(&(site.line, text(name, &code))) else {
                    continue;
                };
                if target.extension().is_some_and(|e| e == "py") {
                    let Some(params) = node.child_by_field_name("parameters") else {
                        continue;
                    };
                    let receiver = usize::from(
                        params
                            .named_child(0)
                            .is_some_and(|x| matches!(text(x, &code), "self" | "cls")),
                    );
                    let mut required = 0;
                    let mut max = 0;
                    for p in named(params).skip(receiver) {
                        max += 1;
                        if !matches!(p.kind(), "default_parameter" | "typed_default_parameter") {
                            required += 1;
                        }
                    }
                    if usage.arity < required
                        || usage.arity > max
                        || usage.unpacked && !usage.consumed
                    {
                        continue;
                    }
                }
                let at = usage.mask;
                let owner = term_mask(who, &terms);
                if d.code.len() > 16384
                    || d.lines.0 == 0
                    || d.lines.1 < d.lines.0
                    || d.code.lines().count() != d.lines.1 - d.lines.0 + 1
                {
                    continue;
                }
                let helper = term_mask(&d.code, &terms);
                let header = term_mask(d.code.lines().next().unwrap_or_default(), &terms);
                let tuple = usage.unpacked;
                let tail = usage.returned;
                let explicit = (helper != 0 || usage.consumed)
                    && !who.is_empty()
                    && q.split(|c: char| !c.is_alphanumeric() && c != '_')
                        .any(|w| w == who);
                let bridge = helper & !(header | at);
                let direct = !usage.nested && (tail || tuple) || tail && owner & at & header != 0;
                let eligible = explicit && direct
                    || bridge.count_ones() >= 2 && at != 0 && (owner != 0 || at.count_ones() >= 2)
                    || tail && owner.count_ones() >= 2 && (owner & at & header).count_ones() >= 2;
                let score = rarity(bridge) * 2 + rarity(owner | at) + rarity(helper & at);
                if eligible {
                    proposals.push((
                        (explicit, score, at.count_ones(), owner != 0),
                        d,
                        parent_line.map(str::to_owned),
                    ));
                }
            }
        }
        if attempts > 12 {
            break;
        }
    }
    proposals.sort_by(|(a, x, _), (b, y, _)| {
        b.cmp(a)
            .then_with(|| x.file.cmp(&y.file))
            .then(x.lines.cmp(&y.lines))
    });
    let mut seen = HashSet::new();
    for (_, mut d, parent_line) in proposals {
        if !seen.insert((d.file.clone(), d.lines)) {
            continue;
        }
        if let Some(code) = excerpt(&mut d, &terms, parent_line.as_deref()) {
            if !fits_page(out, None, &code, options) {
                continue;
            }
            d.context_role = Some(ContextRole::Related);
            d.code = code;
            d.matched_lines = None;
            d.rank = Some(out.len() + 1);
            out.push(d);
            break;
        }
    }
}

fn excerpt(d: &mut SearchResult, terms: &[String], parent_line: Option<&str>) -> Option<String> {
    let mut omit = None;
    if d.file.ends_with(".py") {
        let (src, tree) = related::parse(Path::new(&d.file))?;
        let decl = support::focus_node(tree.root_node(), d.lines)?;
        let first = decl.child_by_field_name("body")?.named_child(0)?;
        if first.kind() == "expression_statement"
            && first.named_child(0).is_some_and(|n| n.kind() == "string")
        {
            omit = Some(range(first));
        }
        if text(decl, &src).len() > d.code.len() {
            return None;
        }
    }
    let first_line = d.lines.0;
    let keep = |i: usize| omit.is_none_or(|(a, b)| !(a..=b).contains(&(first_line + i)));
    let plain = d.code.lines().enumerate().filter(|(i, _)| keep(*i));
    if plain.clone().count() <= 32 && d.code.len() <= FULL_BYTES {
        return Some(super::super::search_output::compact_rows(
            d.lines,
            plain.map(|(i, line)| (i + d.lines.0, line)),
        ));
    }
    d.context_role = Some(ContextRole::Focused);
    if let Some(lines) = decision(d, terms, parent_line) {
        d.matched_lines = Some(lines);
        if let Some(code) = super::super::search_output::compact_caller(d, 24, 2200) {
            return Some(code);
        }
    }
    let mut anchors: Vec<_> = plain
        .filter_map(|(i, s)| {
            let trimmed = s.trim_start();
            if ["//", "#", "*"].iter().any(|c| trimmed.starts_with(c)) {
                return None;
            }
            let weight = term_mask(s, terms).count_ones() * 2
                + u32::from(trimmed.starts_with("return ") || trimmed.starts_with("yield "));
            (weight > 0 && i > 0).then_some((std::cmp::Reverse(weight), i))
        })
        .collect();
    anchors.sort_unstable();
    if anchors.is_empty() {
        return None;
    }
    d.matched_lines = Some(anchors.iter().take(4).map(|a| a.1).collect());
    super::super::search_output::compact_caller(d, 28, 2400)
}

// If a short branch transforms an input or controls a relevant return,
// budget its two outcomes together before spending space on distant hits.
fn decision(d: &SearchResult, terms: &[String], parent_line: Option<&str>) -> Option<Vec<usize>> {
    let (src, tree) = related::parse(Path::new(&d.file))?;
    let decl = support::focus_node(tree.root_node(), d.lines)?;
    let body = decl.child_by_field_name("body")?;
    let params = decl.child_by_field_name("parameters")?;
    let mut inputs = HashSet::new();
    let mut stack = vec![params];
    while let Some(n) = stack.pop() {
        if n.kind() == "identifier" {
            inputs.insert(text(n, &src));
        }
        stack.extend(named(n));
    }
    let mut best = None;
    let mut stack = vec![body];
    while let Some(n) = stack.pop() {
        if n != body && is_function(n.kind()) {
            continue;
        }
        stack.extend(named(n));
        if !matches!(n.kind(), "if_statement" | "if_expression") {
            continue;
        }
        let (a, b) = range(n);
        if b - a > 7 || a < d.lines.0 || b > d.lines.1 || n.has_error() {
            continue;
        }
        let Some(cond) = n.child_by_field_name("condition") else {
            continue;
        };
        let mut scan = vec![cond];
        let mut checked = HashSet::new();
        let mut repeated_operand = false;
        while let Some(x) = scan.pop() {
            if x.kind() == "identifier" && inputs.contains(text(x, &src)) {
                checked.insert(text(x, &src));
            } else if x.kind() == "identifier" {
                // An option seen at the incoming call and compared with an
                // input is useful evidence even when the branch only mutates
                // state. Show the comparison without predicting its result.
                let id = text(x, &src);
                repeated_operand |= term_mask(id, terms) != 0
                    && parent_line.is_some_and(|line| {
                        line.split(|c: char| !c.is_alphanumeric() && c != '_')
                            .any(|w| w == id)
                    });
            }
            scan.extend(named(x));
        }
        if checked.is_empty() {
            continue;
        }
        let mut scan = vec![n];
        let mut returned = 0;
        let mut updated = false;
        while let Some(x) = scan.pop() {
            if is_function(x.kind()) {
                continue;
            }
            if matches!(
                x.kind(),
                "return_statement" | "return_expression" | "yield" | "yield_expression"
            ) {
                returned |= term_mask(text(x, &src), terms);
            }
            if matches!(
                x.kind(),
                "assignment" | "assignment_statement" | "assignment_expression"
            ) {
                if let Some(lhs) = x.child_by_field_name("left") {
                    updated |= named(lhs)
                        .chain(std::iter::once(lhs))
                        .any(|id| id.kind() == "identifier" && checked.contains(text(id, &src)));
                }
            }
            scan.extend(named(x));
        }
        if returned == 0 && !updated && !repeated_operand {
            continue;
        }
        let rank = (
            repeated_operand,
            returned.count_ones(),
            updated,
            std::cmp::Reverse(a),
        );
        if best.is_none_or(|(old, _)| rank > old) {
            best = Some((rank, (a, b)));
        }
    }
    let (_, (a, b)) = best?;
    Some((a..=b).map(|n| n - d.lines.0).collect())
}
