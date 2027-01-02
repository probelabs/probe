//! Two visible assignments can explain how a value is decoded before
//! rejection. Use the call sites, not a name search for their helpers.
use super::*;
use crate::search::search_output::{binding, early_exit_guard, local_reads, statement};
use related::commonjs::{named, single};

fn assigned<'t, 'a>(call: Node<'t>, src: &'a str) -> Option<(Node<'t>, &'a str)> {
    if !bare(call) {
        return None;
    }
    let (mut stmt, name) = paths::assigned(call, src)?;
    while let Some(p) = stmt.parent().filter(|p| binding(*p).is_some()) {
        if p.named_child_count() != 1 {
            return None;
        }
        stmt = p;
    }
    (range(stmt).0 == range(stmt).1
        && crate::search::search_output::completion::isolated(stmt, src))
    .then_some((stmt, name))
}

fn steps<'t, 's>(
    body: Node<'t>,
    src: &'s str,
    rows: &HashSet<usize>,
) -> Option<[(usize, &'s str); 2]> {
    let (calls, _) = collect(body, src, false);
    if calls.len() > 64 {
        return None;
    }
    single(calls.iter().filter_map(|&(consumer, name)| {
        let (line, output) = assigned(consumer, src)?;
        let check = line.next_named_sibling()?;
        if !early_exit_guard(check) || !rows.contains(&range(check).0) {
            return None;
        }
        let mut reads = HashSet::new();
        local_reads(guard_input(statement(check))?, src.as_bytes(), &mut reads);
        if !reads.contains(output) {
            return None;
        }
        let arg = single(named(consumer.child_by_field_name("arguments")?))?;
        if arg.kind() != "identifier" {
            return None;
        }
        let input = text(arg, src);
        let prev = line.prev_named_sibling()?;
        let (a, b) = (range(prev).0, range(line).0);
        if b <= a || b - a > 3 || !rows.contains(&a) || !rows.contains(&b) {
            return None;
        }
        let &(_, first) = single(calls.iter().filter(|(n, id)| {
            *id != name && range(*n).0 == a && assigned(*n, src) == Some((prev, input))
        }))?;
        Some([(a, first), (b, name)])
    }))
}

fn resolve(
    d: &Candidate,
    rows: &HashSet<usize>,
    allowed: &HashSet<PathBuf>,
    intent: &Intent,
) -> Option<Vec<SearchResult>> {
    let (src, tree) = d.snapshot()?;
    let root = tree.root_node();
    let focus = support::focus_node(root, d.lines).or_else(|| {
        let stmt = single(
            named(root).filter(|n| range(*n) == d.lines && n.kind() == "expression_statement"),
        )?;
        let function = stmt.named_child(0)?.child_by_field_name("right")?;
        (property_initializer(function)?.1 == stmt && text(stmt, src) == d.code).then_some(function)
    })?;
    let body = focus.child_by_field_name("body")?;
    if focus.has_error() || body.descendant_count() > 4000 {
        return None;
    }
    let pair = steps(body, src, rows)?;
    let sites = pair.map(|(line, _)| line);
    let mut hits = related::flow_delegates(
        &d.path,
        src,
        focus,
        sites.iter().map(|i| i - 1).collect(),
        allowed,
        &intent.terms,
    );
    hits.extend(support::supporting_context_with_ranking(
        &d.path,
        d.lines,
        false,
        Some(&sites.map(|i| i - d.lines.0)),
        true,
        true,
    ));
    let mut seen = HashSet::new();
    hits.retain(|h| {
        graph::callable(h)
            && allowed.contains(Path::new(&h.file))
            && h.call_site
                .as_ref()
                .is_some_and(|s| Path::new(&s.file) == d.path.as_path() && sites.contains(&s.line))
            && (Path::new(&h.file) != d.path.as_path()
                || support::focus_node(root, h.lines)
                    .is_some_and(|n| related::unconditional(&d.path, n, src)))
            && seen.insert((h.file.clone(), h.lines))
    });
    if hits.is_empty() && d.path.extension().is_some_and(|s| s == "js" || s == "cjs") {
        return exported_pair(d, root, src, pair, allowed);
    }
    Some(hits)
}

fn exported_pair(
    d: &Candidate,
    root: Node,
    src: &str,
    pair: [(usize, &str); 2],
    allowed: &HashSet<PathBuf>,
) -> Option<Vec<SearchResult>> {
    let [a, b] =
        pair.map(|(_, id)| related::commonjs::binding(root, src, id, &d.path, allowed, false));
    let (file, false) = a? else { return None };
    if b? != (file.clone(), false) {
        return None;
    }
    let (src, tree) = related::parse(&file)?;
    let lang = get_language_impl("js")?;
    let mut out = Vec::new();
    for (_, id) in pair {
        let value = related::commonjs::exported_member(tree.root_node(), &src, id)?;
        if !matches!(value.kind(), "arrow_function" | "function_expression") {
            return None;
        }
        let (_, outer) = property_initializer(value)?;
        let lines = range(outer);
        if !test_free(&tree, &src, lang.as_ref(), lines)
            || !crate::search::search_output::completion::isolated(outer, &src)
        {
            return None;
        }
        out.push(SearchResult {
            file: file.to_string_lossy().into_owned(),
            lines,
            code: text(outer, &src).to_owned(),
            node_type: value.kind().into(),
            ..Default::default()
        });
    }
    Some(out)
}

pub(in crate::search::definitions) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions,
    allowed: &HashSet<PathBuf>,
) {
    if options.lsp || out.len() >= options.max_results.unwrap_or(usize::MAX) {
        return;
    }
    let Some(h) = out.first() else { return };
    let Some(d) = docs.iter().take(12).find(|d| {
        d.lines == h.lines
            && d.path.as_path() == Path::new(&h.file)
            && !d.test
            && !d.ambiguous
            && d.eligible
            && d.code.len() <= 32768
            && allowed.contains(d.path.as_ref())
    }) else {
        return;
    };
    let Some(rows) = within::visible(h, d) else {
        return;
    };
    let Some(mut hits) = resolve(d, &rows, allowed, intent) else {
        return;
    };
    hits.retain(|h| {
        !out.iter()
            .any(|r| roots::overlaps(r, Path::new(&h.file), h.lines))
    });
    if hits.is_empty()
        || hits.len() > 2
        || out.len() + hits.len() > options.max_results.unwrap_or(usize::MAX)
        || hits
            .iter()
            .any(|h| h.lines.1 - h.lines.0 >= FULL_LINES || h.code.len() > FULL_BYTES)
    {
        return;
    }
    let code = hits
        .iter()
        .map(|h| h.code.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if count_block_tokens(&code) > 450 || !fits_page(out, None, &code, options) {
        return;
    }
    for hit in &mut hits {
        hit.context_role = Some(ContextRole::Related);
    }
    roots::refresh_reads(out, &hits);
    out.extend(hits);
}
