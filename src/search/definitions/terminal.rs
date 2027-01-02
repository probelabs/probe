//! Follow only a short, unambiguous return path. The last displayed
//! delegate may do little more than forward its result after a guard.
use super::*;
use support::{range, text};

pub(super) fn returned(node: Node) -> Option<Node> {
    let mut n = node.child_by_field_name("body")?;
    for _ in 0..2 {
        if matches!(n.kind(), "statement_block" | "block" | "statement_list") {
            n = (0..n.named_child_count())
                .rev()
                .filter_map(|i| n.named_child(i))
                .find(|child| !child.is_extra())?;
        }
    }
    let stmt = super::super::search_output::statement(n);
    if stmt != n && !matches!(stmt.kind(), "return_statement" | "return_expression") {
        return None;
    }
    n = stmt;
    if matches!(n.kind(), "return_statement" | "return_expression") && n.named_child_count() == 1 {
        n = n.named_child(0)?;
    } else if node.kind() != "function_item" {
        return None;
    }
    while matches!(
        n.kind(),
        "expression_list" | "try_expression" | "await_expression" | "parenthesized_expression"
    ) && n.named_child_count() == 1
    {
        n = n.named_child(0)?;
    }
    matches!(n.kind(), "call" | "call_expression").then_some(n)
}

// An extra definition, import or assignment anywhere in the file can
// shadow the target. For these optional late edges, abstain even on an
// unfamiliar use of its name. Other ordinary calls are harmless.
fn unambiguous(root: Node, src: &str, target: Node, name: &str) -> bool {
    let Some(id) = function_name(target) else {
        return false;
    };
    for (index, (i, _)) in src.match_indices(name).enumerate() {
        if index >= 64 {
            return false;
        }
        let end = i + name.len();
        let Some(node) = root.named_descendant_for_byte_range(i, end) else {
            return false;
        };
        if node == id || node.byte_range() != (i..end) {
            continue;
        }
        let Some(parent) = node.parent() else {
            return false;
        };
        let reference = if matches!(
            parent.kind(),
            "member_expression" | "attribute" | "field_expression" | "selector_expression"
        ) && parent.child_by_field_name("object") != Some(node)
        {
            parent
        } else {
            node
        };
        if !reference
            .parent()
            .is_some_and(|p| p.child_by_field_name("function") == Some(reference))
        {
            return false;
        }
    }
    true
}

fn next(focus: Node, path: &Path, src: &str, root: Node) -> Option<(SearchResult, String)> {
    if focus.has_error() || focus.byte_range().len() > 1800 {
        return None;
    }
    let call = returned(focus)?;
    let function = call.child_by_field_name("function")?;
    let name = text(function, src).rsplit('.').next()?;
    let line = range(call).0;
    if range(call).1 != line
        || name.len() < 2
        || !name.chars().all(|c| c.is_alphanumeric() || c == '_')
    {
        return None;
    }

    if evidence::local_import(path, focus, src) {
        return None;
    }
    let mut targets = support::forwarding_delegates(path, range(focus), false)
        .into_iter()
        .filter(|d| {
            d.call_site.as_ref().is_some_and(|site| site.line == line)
                && support::focus_node(root, d.lines).is_some_and(|target| {
                    !target.has_error()
                        && d.code.contains(text(target, src))
                        && function_name(target).is_some_and(|id| text(id, src) == name)
                        && unambiguous(root, src, target, name)
                })
        });
    let hit = targets.next()?;
    if targets.next().is_some()
        || hit.lines.1 <= hit.lines.0
        || hit.lines.1 - hit.lines.0 >= 80
        || hit.code.len() > 4800
    {
        return None;
    }
    Some((hit, name.to_owned()))
}

pub(in crate::search) fn extend(
    out: &mut Vec<SearchResult>,
    options: &SearchOptions<'_>,
) -> Option<()> {
    let [query] = options.queries else {
        return None;
    };
    if out.len() > 8
        || options.exact
        || options.files_only
        || options.dry_run
        || options.reranker != "bm25"
        || query.len() > 1024
        || query.split_whitespace().count() >= 3 && asks_for_usage(query, query.ends_with('?'))
        || query.contains(['"', '|', '*', '!', '+', '-'])
        || query
            .split_whitespace()
            .any(|w| matches!(w, "OR" | "AND" | "NOT"))
    {
        return None;
    }
    // Give the existing walk its entire budget and let it finish any
    // primary chain before considering a different requested operation.
    if out.iter().all(|r| r.deferred_reads.is_empty()) {
        let initial = out.len();
        primary(out, options, query);
        if out.len() != initial || out.iter().any(|r| !r.deferred_reads.is_empty()) {
            return Some(());
        }
    }
    returned_support(out, options, query)
}

fn primary(out: &mut Vec<SearchResult>, options: &SearchOptions<'_>, query: &str) -> Option<()> {
    let best = out.first()?;
    let lexical = best.context_role.is_none();
    if lexical {
        if out.len() != 1 || query.split_whitespace().count() != 2 {
            return None;
        }
    } else if best.context_role != Some(ContextRole::Primary)
        || !out
            .iter()
            .any(|hit| hit.call_site.is_some() && hit.context_role == Some(ContextRole::Support))
    {
        return None;
    }
    if best.code.len() > 1800 || best.lines.1.saturating_sub(best.lines.0) > 24 {
        return None;
    }
    let file = best.file.clone();
    let path = Path::new(&file);
    if is_test_file(path)
        || path.symlink_metadata().ok()?.len() > 512 * 1024
        || !navigation::safe_target(path)
        || !crate::extract::can_suggest(path)
    {
        return None;
    }
    let src = std::fs::read_to_string(path).ok()?;
    let tree = get_or_parse_tree_pooled(&file, &src, path.extension()?.to_str()?).ok()?;
    let root = tree.root_node();
    let mut focus = support::focus_node(root, best.lines).or_else(|| {
        // JS/TS lexical hits can be just the declaration line. Check
        // that the outline includes the call before following it.
        if !lexical || best.lines.0 != best.lines.1 {
            return None;
        }
        let row = best.lines.0.checked_sub(1)?;
        let first = src.lines().nth(row)?;
        if first.trim() != best.code.trim() {
            return None;
        }
        let point = tree_sitter::Point::new(row, first.len() - first.trim_start().len());
        let node = root.named_descendant_for_point_range(point, point)?;
        std::iter::successors(Some(node), |n| n.parent())
            .find(|n| function_name(*n).is_some() && range(*n).0 == best.lines.0)
    })?;
    if lexical {
        let name = text(function_name(focus)?, &src);
        if downstream::parts(name)
            != query
                .split_whitespace()
                .map(str::to_lowercase)
                .collect::<Vec<_>>()
            || range(focus).1 - range(focus).0 > 6
        {
            return None;
        }
        let row = range(returned(focus)?).0;
        let cache = super::super::search_output::create_file_content_cache(&[best]);
        if !super::super::search_output::collect_outline_lines(best, &file, &cache)
            .0
            .iter()
            .any(|(n, _)| *n == row)
        {
            return None;
        }
    } else if !best.code.contains(text(focus, &src)) {
        return None;
    }
    // Trace from the primary, never from an arbitrary supporting call.
    // Stop if the visible chain already ends in an unverified jump.
    let original = out.len();
    let mut index = 0;
    // Bound extra source independently of the user's page limit. Each
    // step consumes one of the five hops, including existing support.
    let mut remaining = 200usize;
    for _ in 0..5 {
        let (mut extra, symbol) = next(focus, path, &src, root)?;
        let target = support::focus_node(root, extra.lines)?;
        if let Some((i, prior)) = out.iter().enumerate().find(|(_, r)| {
            r.file == file && r.lines.0 <= extra.lines.1 && extra.lines.0 <= r.lines.1
        }) {
            if i <= index
                || i >= original
                || prior.context_role != Some(ContextRole::Support)
                || prior.lines != extra.lines
                || !prior.code.contains(text(target, &src))
            {
                return None;
            }
            index = i;
            focus = target;
            continue;
        }
        if out.len() >= options.max_results.unwrap_or(usize::MAX) {
            break;
        }
        let cost = count_block_tokens(&extra.code);
        if extra.lines.1 - extra.lines.0 >= 14
            || cost > remaining
            || !fits_page(out, None, &extra.code, options)
        {
            if options.session.is_some() && out[index].context_role.is_some() {
                let line = extra.call_site.as_ref()?.line;
                out[index].deferred_reads = vec![crate::models::DeferredRead::Named {
                    line,
                    symbol,
                    range: extra.lines,
                }]
                .into_boxed_slice();
            }
            break;
        }
        remaining -= cost;
        index = out.len();
        focus = target;
        extra.context_role = Some(ContextRole::Related);
        extra.rank = Some(index + 1);
        out.push(extra);
    }
    Some(())
}

// A requested operation may be shown as support for another. Follow
// one small same-file definition whose result it returns directly.
fn returned_support(
    out: &mut Vec<SearchResult>,
    options: &SearchOptions<'_>,
    query: &str,
) -> Option<()> {
    if out.first()?.context_role != Some(ContextRole::Primary)
        || options.session.is_none()
        || options.lsp
        || options.max_bytes.is_some()
        || options.max_tokens.is_some_and(|n| n < 2000)
        || out.len() >= options.max_results.unwrap_or(usize::MAX).saturating_sub(4)
    {
        return None;
    }
    let names = query.split_whitespace().collect::<HashSet<_>>();
    if !(2..=5).contains(&names.len()) || !names.iter().all(|n| pair::operand(n)) {
        return None;
    }
    for hit in out.iter() {
        if !matches!(
            hit.context_role,
            Some(ContextRole::Support | ContextRole::Related)
        ) || hit.lines.1.saturating_sub(hit.lines.0) > 24
            || hit.code.len() > 1800
            || !names
                .iter()
                .any(|name| hit.code.lines().next().is_some_and(|s| s.contains(name)))
        {
            continue;
        }
        let path = Path::new(&hit.file);
        if is_test_file(path)
            || !navigation::safe_target(path)
            || !crate::extract::can_suggest(path)
            || !path
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && m.len() <= 512 * 1024)
        {
            continue;
        }
        let Some((src, tree)) = related::parse(path) else {
            continue;
        };
        let root = tree.root_node();
        let Some(f) = support::focus_node(root, hit.lines) else {
            continue;
        };
        if !function_name(f).is_some_and(|id| names.contains(&text(id, &src)))
            || hit.code.trim() != text(f, &src).trim()
            || !related::unconditional(path, f, &src)
        {
            continue;
        }
        let Some((mut extra, name)) = next(f, path, &src, root) else {
            continue;
        };
        // The resolver records a row. Two uses of the same name on
        // that row may refer to different receivers or nested calls.
        let row = extra.call_site.as_ref()?.line;
        if src.lines().nth(row.checked_sub(1)?)?.matches(&name).count() != 1
            || !support::focus_node(root, extra.lines)
                .is_some_and(|target| related::unconditional(path, target, &src))
            || extra.lines.1 - extra.lines.0 >= 14
            || count_block_tokens(&extra.code) > 200
            || out.iter().any(|r| {
                r.file == hit.file && r.lines.0 <= extra.lines.1 && extra.lines.0 <= r.lines.1
            })
            || explicit::pending_except(out, path, extra.lines, |_| false)
            || !fits_page(out, None, &extra.code, options)
        {
            continue;
        }
        extra.context_role = Some(ContextRole::Related);
        extra.rank = Some(out.len() + 1);
        out.push(extra);
        break;
    }
    Some(())
}
