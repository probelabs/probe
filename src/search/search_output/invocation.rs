//! A lexical hit can show a method signature and a direct call, but hide
//! every decision in between. Complete one small such body *inside* a hit.
//! This never adds a result, follows an import, or changes the selected page.
use super::super::{definitions, support};
use super::*;
use support::{range, text};

pub(super) fn enclosing<'a>(source: &'a OutlineSource, row: usize) -> Option<Node<'a>> {
    std::iter::successors(Some(source.node_at(row)?), |n| n.parent())
        .find(|n| is_function(n.kind()))
        .filter(|n| !n.has_error())
}

// A merged result may span multiple declarations. Never cross its boundary
// or use a newer version of the source than the one the user searched.
pub(super) fn covered(node: Node, results: &[&SearchResult], source: &OutlineSource) -> bool {
    let (first, last) = range(node);
    results.iter().any(|r| {
        let (start, end) = r.lines;
        start > 0
            && start <= first
            && last <= end
            && (source
                .lines
                .get(start - 1..end)
                .is_some_and(|lines| r.code.lines().eq(lines.iter().copied()))
                // An AST span starts at the first token, after indentation.
                // Still require the same complete node and no sibling text.
                || r.context_role == Some(ContextRole::Focused)
                    && (start,end) == (first,last)
                    && completion::isolated(node,source.text)
                    && r.code == support::text(node,source.text))
    }) && source.language.as_ref().is_some_and(|lang| {
        !std::iter::successors(Some(node), |n| n.parent())
            .any(|n| lang.is_test_node(&n, source.text.as_bytes()))
    })
}

// Separate inherent and trait impls can have different lifetime spellings.
// Type parameters, qualified paths and unrelated module scopes are ambiguous.
fn rust_owner(imp: Node) -> Option<Node> {
    let ty = imp.child_by_field_name("type")?;
    if ty.kind() == "type_identifier" {
        return Some(ty);
    }
    let args = ty.child_by_field_name("type_arguments")?;
    let mut cursor = args.walk();
    if args
        .named_children(&mut cursor)
        .any(|n| n.kind() != "lifetime")
    {
        return None;
    }
    ty.child_by_field_name("type")
        .filter(|n| n.kind() == "type_identifier")
}

// A named JS/TS function remains in module scope when exported. Leave
// expressions and variable declarators in their original binding scope.
pub(super) fn declaration_scope(node: Node) -> Option<Node> {
    let parent = node.parent()?;
    if node.kind() == "function_declaration"
        && parent.kind() == "export_statement"
        && parent.child_by_field_name("declaration") == Some(node)
    {
        parent.parent()
    } else {
        Some(parent)
    }
}

pub(super) fn same_owner(
    target: Node,
    caller: Node,
    member: bool,
    source: &OutlineSource,
) -> Option<bool> {
    let scope = declaration_scope(target)?;
    let other = declaration_scope(caller)?;
    if scope.parent().is_some_and(|p| p.kind() == "impl_item") {
        let imp = scope.parent()?;
        let from = other.parent()?;
        return Some(
            member
                && imp.child_by_field_name("trait").is_none()
                && from.kind() == "impl_item"
                && imp.parent() == from.parent()
                && (imp == from
                    || text(rust_owner(imp)?, source.text) == text(rust_owner(from)?, source.text)),
        );
    }
    if scope != other {
        return None;
    }
    if target.child_by_field_name("receiver").is_some() {
        let lang = source.language.as_ref()?;
        let receiver = |node| lang.get_receiver_type(&node, source.text.as_bytes());
        return Some(member && receiver(target)? == receiver(caller)?);
    }
    let class = scope.kind() == "class_body"
        || scope
            .parent()
            .is_some_and(|p| p.kind() == "class_definition");
    Some(if class {
        // In JS the receiver of a static method is the class itself.
        member && support::static_method(target) == support::static_method(caller)
    } else {
        !member
            && scope.parent().is_none()
            && !support::module_bindings(scope, source.text)
                .contains_key(text(function_name(target)?, source.text))
    })
}

// Check *all* siblings, including declarations that did not make this page.
// For Rust, two separate impls can declare methods on the same type.
pub(super) fn unique(target: Node, name: &str, src: &str) -> bool {
    let Some(scope) = declaration_scope(target) else {
        return false;
    };
    let mut scopes = vec![scope];
    if let Some(imp) = scope.parent().filter(|p| p.kind() == "impl_item") {
        let Some(module) = imp.parent() else {
            return false;
        };
        let mut cursor = module.walk();
        for sibling in module.named_children(&mut cursor) {
            if sibling != imp && sibling.kind() == "impl_item" {
                // Unknown or generic owners still participate in ambiguity
                // checks. Skip only provably distinct receiver names.
                if rust_owner(imp)
                    .zip(rust_owner(sibling))
                    .is_some_and(|(a, b)| text(a, src) != text(b, src))
                {
                    continue;
                }
                if let Some(body) = sibling.child_by_field_name("body") {
                    scopes.push(body);
                }
            }
        }
    }
    for scope in scopes {
        if support::member_writes(scope, src).contains(name) {
            return false;
        }
        let mut cursor = scope.walk();
        for child in scope.named_children(&mut cursor) {
            if support::unwrap_declaration(child) != target
                && support::declaration(child, src).is_some_and(|(other, _)| other == name)
            {
                return false;
            }
        }
    }
    true
}

fn hidden_decision(target: Node, shown: &HashSet<usize>) -> bool {
    let mut pending = vec![target];
    let mut hidden = false;
    while let Some(node) = pending.pop() {
        if node != target && is_function(node.kind()) {
            return false;
        }
        hidden |= is_guard(node.kind()) && !shown.contains(&node.start_position().row);
        let mut cursor = node.walk();
        pending.extend(node.named_children(&mut cursor));
    }
    hidden
}

// Use the same shadowing, callback and receiver checks as the definition
// linker. Anchors are zero-based and returned sites are one-based. Require
// the complete invocation on one matched line, including the receiver.
fn invoked(
    target: Node,
    name: &str,
    caller: Node,
    source: &OutlineSource,
    matches: &HashSet<usize>,
) -> bool {
    let mut whole = HashSet::new();
    let (_, sites) =
        support::references_with_sites(caller, source.text, Some(matches), |key, node| {
            if key.0 != name {
                return;
            }
            let call = std::iter::successors(node.parent(), |n| n.parent()).find(|n| {
                matches!(
                    n.kind(),
                    "call" | "call_expression" | "method_invocation" | "function_call_expression"
                )
            });
            if let Some((lo, hi)) = call.map(range) {
                if lo == hi {
                    whole.insert((key, lo));
                }
            }
        });
    sites.into_iter().any(|(key, line)| {
        whole.contains(&(key, line)) && same_owner(target, caller, key.1, source) == Some(true)
    })
}

type Lines = Vec<(usize, OutlineLineType)>;

// Quoted names take the lexical route. Keep the selected hits and
// restore only an explicitly requested, short declaration inside one.
pub(super) fn pair_names(plan: &QueryPlan) -> Option<Vec<String>> {
    use probe_code::search::elastic_query::Expr;
    if plan.exact || !plan.excluded_terms.is_empty() {
        return None;
    }
    let (Expr::And(a, b) | Expr::Or(a, b)) = &plan.ast else {
        return None;
    };
    let mut pair = Vec::new();
    for term in [a, b] {
        let Expr::Term {
            keywords,
            field: None,
            excluded: false,
            exact: true,
            ..
        } = term.as_ref()
        else {
            return None;
        };
        let [key] = keywords.as_slice() else {
            return None;
        };
        if !definitions::compound(key)
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || pair.contains(key)
        {
            return None;
        }
        pair.push(key.clone());
    }
    Some(pair)
}

pub(super) fn possible_assignment(hit: &SearchResult) -> bool {
    hit.rank.is_some_and(|r| r <= SHORT_BODY_RANK)
        && hit.context_role.is_none()
        && matches!(
            file_extension(Path::new(&hit.file)),
            "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts"
        )
}

// Walking up from the first token in `obj.key = function name() { ... }`
// misses the function to the right. A merged lexical hit can also start
// before this statement. Inspect visible matches, preserving all callers.
pub(super) fn assigned_body(
    query: &str,
    section: &[&SearchResult],
    src: &OutlineSource,
    base: &[OutlineRow],
) -> Option<Lines> {
    if base.len() > 1024
        || src.text.len() > 512 * 1024
        || !section.iter().copied().any(possible_assignment)
        || crate::language::is_test_file(Path::new(&section.first()?.file))
    {
        return None;
    }
    let tree = src.tree.as_ref()?;
    let candidate = |line| {
        let assignment = std::iter::successors(Some(src.node_at(line)?), |n| n.parent())
            .find(|n| n.kind() == "assignment_expression")?;
        let f = assignment.child_by_field_name("right")?;
        let (key, statement) = definitions::property_initializer(f)?;
        // A property can label an anonymous function without implying a receiver.
        let label = f.child_by_field_name("name").unwrap_or(key);
        (statement.start_position().row + 1 == line
            && statement.parent()? == tree.root_node()
            && text(label, src.text) == query)
            .then_some(statement)
    };
    // Two visible properties with the same label can describe different
    // operations. Leave both compact instead of choosing one by file order.
    let mut selected = None;
    for (index, line) in base
        .iter()
        .filter(|r| r.kind == OutlineLineType::MatchedLine)
        .filter_map(|r| r.number)
        .filter(|&n| src.lines[n - 1].contains(query))
        .enumerate()
    {
        if index >= 32 {
            return None;
        }
        if let Some(statement) = candidate(line) {
            if selected.replace(statement).is_some() {
                return None;
            }
        }
    }
    let statement = selected?;
    let (lo, hi) = range(statement);
    if hi - lo >= SHORT_BODY_LINES
        || statement.byte_range().len() > 2048
        || !completion::isolated(statement, src.text)
    {
        return None;
    }
    let mut shown: BTreeMap<_, _> = base
        .iter()
        .filter_map(|r| Some((r.number?, r.kind)))
        .collect();
    let span = lo..=hi;
    let missing = hi - lo + 1 - shown.range(span.clone()).count();
    if !(1..=SHORT_BODY_EXTRA).contains(&missing)
        || !section
            .iter()
            .any(|r| possible_assignment(r) && covered(statement, &[r], src))
        || !definitions::test_free(tree, src.text, src.language.as_deref()?, (lo, hi))
    {
        return None;
    }
    for n in span {
        shown.entry(n).or_insert(OutlineLineType::NestedContext);
    }
    Some(shown.into_iter().collect())
}

pub(super) fn named_body(
    section: &[&SearchResult],
    source: &OutlineSource,
    lines: &[(usize, OutlineLineType)],
    names: &[String],
    allowance: usize,
    limit: usize,
) -> Option<(usize, Lines)> {
    if names.is_empty()
        || crate::language::is_test_file(std::path::Path::new(&section.first()?.file))
    {
        return None;
    }
    for &(row, _) in lines {
        let header = source.lines.get(row.checked_sub(1)?)?;
        if !names.iter().any(|name| header.contains(name)) {
            continue;
        }
        let Some(target) = enclosing(source, row) else {
            continue;
        };
        let (first, last) = range(target);
        if first != row || last.saturating_sub(first) >= limit || target.byte_range().len() > 2400 {
            continue;
        }
        let Some(id) = function_name(target) else {
            continue;
        };
        let Some(index) = names.iter().position(|name| name == text(id, source.text)) else {
            continue;
        };
        let shown: HashSet<_> = lines.iter().map(|(n, _)| *n).collect();
        let missing: Vec<_> = (first..=last).filter(|n| !shown.contains(n)).collect();
        if missing.is_empty()
            || limit > 24
                && (crate::search::search_tokens::count_block_tokens(text(target, source.text))
                    > 640
                    || decision_rows(target, source.text, source.language.as_deref()?, &shown)
                        .is_none_or(|branch| missing.iter().any(|n| !branch.contains(n))))
            || missing.len() > allowance
            || !covered(target, section, source)
            || (!shown.contains(&last)
                && source
                    .lines
                    .get(last - 1)
                    .and_then(|s| s.get(target.end_position().column..))
                    .is_none_or(|s| !matches!(s.trim(), "" | ";")))
        {
            continue;
        }
        let mut expanded = lines.to_vec();
        expanded.extend(
            missing
                .into_iter()
                .map(|n| (n, OutlineLineType::NestedContext)),
        );
        expanded.sort_unstable_by_key(|(n, _)| *n);
        return Some((index, expanded));
    }
    None
}

pub(super) fn expand(
    section: &[&SearchResult],
    source: &OutlineSource,
    lines: &[(usize, OutlineLineType)],
) -> Option<Lines> {
    let matches: Vec<_> = lines
        .iter()
        .filter_map(|&(n, kind)| {
            (kind == OutlineLineType::MatchedLine
                && source.lines.get(n.checked_sub(1)?)?.contains('('))
            .then_some(n)
        })
        .take(129)
        .collect();
    if !(2..=128).contains(&matches.len()) {
        return None;
    }
    let shown: HashSet<_> = lines.iter().filter_map(|(n, _)| n.checked_sub(1)).collect();
    let anchors = matches.iter().map(|row| row - 1).collect();
    // Bound binding walks across all candidate pairs in this file, even
    // when one large caller mentions many names from the same query.
    let mut caller_scans = 8usize;
    for &row in &matches {
        let Some(target) = enclosing(source, row) else {
            continue;
        };
        let (first, last) = range(target);
        if row != first || last.saturating_sub(first) >= 32 || target.byte_range().len() > 2400 {
            continue;
        }
        let Some(id) = function_name(target) else {
            continue;
        };
        let name = text(id, source.text);
        // Avoid traversing bindings and other declarations at all unless
        // another match could be a caller outside this definition.
        let mut sites = matches
            .iter()
            .copied()
            .filter(|&site| {
                !(first..=last).contains(&site) && source.lines[site - 1].contains(name)
            })
            .peekable();
        if sites.peek().is_none() {
            continue;
        }
        let missing: Vec<_> = (first..=last)
            .filter(|n| !shown.contains(&(n - 1)))
            .collect();
        // A direct match inside the body already gives the user a focused
        // excerpt. Expanding around a secondary call can drown it out.
        if lines
            .iter()
            .any(|&(n, kind)| first < n && n <= last && kind == OutlineLineType::MatchedLine)
            || missing.is_empty()
            || missing.len() > 24
            || (!shown.contains(&(last - 1))
                && source
                    .lines
                    .get(last - 1)
                    .and_then(|s| s.get(target.end_position().column..))
                    .is_none_or(|s| !s.trim().is_empty()))
            || !section.iter().any(|r| {
                r.lines.0 <= first
                    && last <= r.lines.1
                    && r.matched_keywords.as_ref().is_some_and(|terms| {
                        if terms.len() > 16 {
                            return false;
                        }
                        // A short stem like "set" in a long identifier can
                        // coincide with many unrelated query terms.
                        let mask = definitions::term_mask(name, terms);
                        terms
                            .iter()
                            .enumerate()
                            .any(|(i, term)| mask & (1 << i) != 0 && term.chars().count() >= 4)
                    })
            })
            || !covered(target, section, source)
            || !hidden_decision(target, &shown)
            || !unique(target, name, source.text)
        {
            continue;
        }
        let mut checked = HashSet::new();
        for site in sites {
            let Some(caller) = enclosing(source, site) else {
                continue;
            };
            if !checked.insert(caller.id())
                || caller.byte_range().len() > 128 * 1024
                || !covered(caller, section, source)
            {
                continue;
            }
            caller_scans = caller_scans.checked_sub(1)?;
            if invoked(target, name, caller, source, &anchors) {
                let mut expanded = lines.to_vec();
                expanded.extend(
                    missing
                        .into_iter()
                        .map(|n| (n, OutlineLineType::NestedContext)),
                );
                expanded.sort_unstable_by_key(|(n, _)| *n);
                return Some(expanded);
            }
        }
    }
    None
}

// Optional expansions must leave room for the unexpanded outlines after
// them. All calls in a page visit suffixes of the same ordered file groups.
// Compute their costs backwards once so N expansions don't render O(N²) files.
pub(super) fn fits(
    rows: &[OutlineRow],
    budget: &mut OutlineBudget,
    later: &[(&str, Vec<&SearchResult>)],
    cache: &HashMap<PathBuf, Arc<String>>,
    xml: bool,
) -> bool {
    if !budget.reserve_tail() {
        return true;
    }
    page_tokens(rows, budget, later, cache, xml).is_some()
}

pub(super) fn page_tokens(
    rows: &[OutlineRow],
    budget: &mut OutlineBudget,
    later: &[(&str, Vec<&SearchResult>)],
    cache: &HashMap<PathBuf, Arc<String>>,
    xml: bool,
) -> Option<usize> {
    // Text mode charges closing labels after reserving each file's source.
    // Include those labels before allowing optional code to consume room
    // needed by a later match. Ellipses remain free.
    let charged =
        |row: &OutlineRow| row.number.is_some() || row.kind == OutlineLineType::ClosingBrace;
    let mut trial = OutlineBudget {
        implicit_limit: budget.implicit_limit,
        max_bytes: budget.max_bytes,
        max_tokens: budget.max_tokens,
        ..Default::default()
    };
    if budget.suffix_costs.is_empty() {
        budget.suffix_costs.push((0, 0));
        for (path, hits) in later.iter().rev() {
            // A prepared related definition has an exact numbered cost.
            // Reserve it without requiring a disk-backed lexical outline.
            // Otherwise its presence alone suppresses earlier expansions.
            if hits.iter().any(|r| r.call_site.is_some())
                && hits
                    .iter()
                    .all(|r| r.context_role == Some(ContextRole::Related) && prepared(r))
            {
                if !hits.iter().all(|r| {
                    selected_rows(r)
                        .iter()
                        .all(|row| row.number.is_none() || trial.reserve(row))
                }) {
                    break;
                }
                budget.suffix_costs.push((trial.bytes, trial.tokens));
                continue;
            }
            let Some(text) = cache.get(Path::new(path)) else {
                break;
            };
            // Reserve any prepared owner signatures ahead of the
            // ordinary lexical hits from this file.
            let count = hits
                .iter()
                .take_while(|r| r.context_role == Some(ContextRole::Alternative) && prepared(r))
                .count();
            let (signatures, hits) = hits.split_at(count);
            if hits.iter().any(|r| r.context_role.is_some())
                || hits.is_empty()
                || !signatures.iter().all(|r| {
                    selected_rows(r)
                        .iter()
                        .all(|row| !charged(row) || trial.reserve(row))
                })
            {
                break;
            }
            let source = budget.source(path, text);
            // Reserve the later page once, using the same representation
            // and exact query as the visible file. Compact sites omit gaps.
            let q = budget.initializer_query.as_deref();
            let compact = budget.compact_sites && q.is_some();
            let (lines, closings) = if compact {
                literal::sites(hits, &source, q)
            } else {
                file_outline(hits, &source, q)
            };
            let outline = render_outline(
                lines.into_iter(),
                &source.lines,
                path,
                &closings,
                0,
                xml,
                |_| !compact,
            );
            if outline
                .iter()
                .any(|row| charged(row) && !trial.reserve(row))
            {
                break;
            }
            // Only count names on numbered source that was actually reserved.
            // Preserve the shortest suffix when the name occurs in several files.
            for name in &budget.missing {
                if !budget.suffix_names.contains_key(name)
                    && outline.iter().any(|row| {
                        row.number.is_some()
                            && row.kind != OutlineLineType::ClosingBrace
                            && direct::contains(&row.text, name)
                    })
                {
                    budget
                        .suffix_names
                        .insert(name.clone(), budget.suffix_costs.len());
                }
            }
            budget.suffix_costs.push((trial.bytes, trial.tokens));
        }
    }
    let &(bytes, tokens) = budget.suffix_costs.get(later.len())?;
    trial.bytes = budget.bytes.saturating_add(bytes);
    trial.tokens = budget.tokens.saturating_add(tokens);
    rows.iter()
        .all(|row| !charged(row) || trial.reserve(row))
        .then_some(trial.tokens)
}

// A binding to a function expression has its public name outside the
// function. Only use a single simple binding, never its siblings.
pub(super) fn requested_declaration(target: Node) -> Option<(Node, Node)> {
    let mut outer = target;
    let id = function_name(target)?;
    if let Some(binding) = target
        .parent()
        .filter(|p| p.kind() == "variable_declarator")
    {
        outer = binding.parent()?;
        if !matches!(outer.kind(), "lexical_declaration" | "variable_declaration")
            || outer.named_child_count() != 1
            || binding.child_by_field_name("value") != Some(target)
            || id.kind() != "identifier"
        {
            return None;
        }
    }
    if let Some(wrapper) = outer.parent().filter(|p| {
        p.child_by_field_name("declaration") == Some(outer) && range(*p) == range(outer)
    }) {
        outer = wrapper;
    }
    (!outer.has_error()).then_some((id, outer))
}

// Complete only the explicitly named, already selected declaration.
pub(super) fn requested_bodies(
    section: &[&SearchResult],
    src: &OutlineSource,
    base: &mut Vec<OutlineRow>,
    names: &[String],
    allowance: usize,
    render: impl Fn(Lines) -> Vec<OutlineRow>,
    mut fits: impl FnMut(&[OutlineRow]) -> bool,
) -> Option<usize> {
    let tree = src.tree.as_ref()?;
    let lang = src.language.as_deref()?;
    let mut restored = 0;
    let mut attempts = 0;
    let mut rows: BTreeMap<usize, OutlineLineType> = base
        .iter()
        .filter_map(|r| Some((r.number?, r.kind)))
        .collect();
    // Visit the original headers once. An expensive candidate that misses
    // the page budget must not prevent a smaller, later body from fitting.
    for row in rows.keys().copied().collect::<Vec<_>>() {
        if restored == allowance || attempts >= 16 {
            break;
        }
        let Some(header) = row.checked_sub(1).and_then(|i| src.lines.get(i)) else {
            continue;
        };
        if !names.iter().any(|name| header.contains(name)) {
            continue;
        }
        let Some(target) = enclosing(src, row) else {
            continue;
        };
        let Some((id, outer)) = requested_declaration(target) else {
            continue;
        };
        let (first, last) = range(outer);
        if range(id).0 != row || last - first >= 48 || outer.byte_range().len() > 2400 {
            continue;
        }
        let name = text(id, src.text);
        if !names.iter().any(|n| n == name) {
            continue;
        }
        let Some(body) = target.child_by_field_name("body") else {
            continue;
        };
        let (start, end) = range(body);
        // Keep large functions compact. Omit additions that only restore
        // punctuation or blank lines. Each row must come from a current hit.
        let missing: Vec<_> = (first..=last).filter(|n| !rows.contains_key(n)).collect();

        let count = missing.len();
        if count > (allowance - restored).min(32)
            || !missing.iter().any(|&n| {
                n >= start
                    && n <= end
                    && src
                        .lines
                        .get(n - 1)
                        .is_some_and(|line| line.chars().any(char::is_alphanumeric))
            })
            || !completion::isolated(outer, src.text)
            || crate::search::search_tokens::count_block_tokens(text(outer, src.text)) > 640
            || !covered(outer, section, src)
            || !definitions::test_free(tree, src.text, lang, (first, last))
        {
            continue;
        }
        attempts += 1;
        let mut lines: Lines = rows.iter().map(|(&i, &k)| (i, k)).collect();
        lines.extend(
            missing
                .into_iter()
                .map(|n| (n, OutlineLineType::NestedContext)),
        );
        lines.sort_unstable_by_key(|&(i, _)| i);
        let next = render(lines);
        let updated: BTreeMap<_, _> = next
            .iter()
            .filter_map(|r| Some((r.number?, r.kind)))
            .collect();
        let added = updated.len().saturating_sub(rows.len());
        if added > 0
            && added <= count
            && updated
                .keys()
                .all(|n| rows.contains_key(n) || (first..=last).contains(n))
            && continuity::preserves(base, &next, src)
            && fits(&next)
        {
            rows = updated;
            *base = next;
            restored += added;
        }
    }
    Some(restored)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_property_on_two_visible_objects_does_not_choose_a_receiver() {
        let code="left.step = function(n) {\n let m = n;\n if (m) {\n   m += 3;\n }\n return m;\n};\nright.step = n => 2*n;";
        let src = OutlineSource::new("lib.js", code);
        let hit = SearchResult {
            file: "lib.js".into(),
            code: code.into(),
            lines: (1, 8),
            rank: Some(1),
            ..Default::default()
        };
        let rows = [1, 8].map(|n| OutlineRow {
            number: Some(n),
            kind: OutlineLineType::MatchedLine,
            text: src.lines[n - 1].into(),
        });
        assert!(assigned_body("step", &[&hit], &src, &rows[..1]).is_some());
        assert!(assigned_body("step", &[&hit], &src, &rows).is_none());
    }

    #[test]
    fn only_an_identical_ranked_assignment_can_restore_a_body() {
        let src = "module.exports = function total(n) {\n  let a = 0;\n  if (n) {\n    a += n;\n  }\n  return a;\n};";
        let check = |source: &str, query: &str, rank, path: &str, code: &str| {
            let parsed = OutlineSource::new(path, source);
            let hit = SearchResult {
                file: path.into(),
                code: code.into(),
                lines: (1, source.lines().count()),
                node_type: "expression_statement".into(),
                rank: Some(rank),
                ..Default::default()
            };
            let (start, header) = source
                .lines()
                .enumerate()
                .find(|(_, s)| s.contains(" = "))
                .unwrap();
            let rows = [OutlineRow {
                number: Some(start + 1),
                kind: OutlineLineType::MatchedLine,
                text: header.to_owned(),
            }];
            assigned_body(query, &[&hit], &parsed, &rows)
        };
        assert_eq!(check(src, "total", 1, "src/lib.js", src).unwrap().len(), 7);
        let merged = format!("// total\n\n{src}\nlet unrelated = 1;");
        let rows = check(&merged, "total", 1, "src/lib.js", &merged).unwrap();
        assert_eq!(
            rows.iter().map(|r| r.0).collect::<Vec<_>>(),
            (3..=9).collect::<Vec<_>>()
        );
        assert!(check(src, "exports", 1, "src/lib.js", src).is_none());
        assert!(check(src, "Total", 1, "src/lib.ts", src).is_none());
        assert!(check(src, "total", 7, "src/lib.js", src).is_none());
        for rhs in ["function(n)", "(n) =>"] {
            let anon = src.replace(
                "module.exports = function total(n)",
                &format!("obj.total = {rhs}"),
            );
            assert_eq!(
                check(&anon, "total", 2, "src/lib.ts", &anon).unwrap().len(),
                7
            );
            assert!(check(&anon, "obj", 1, "src/lib.js", &anon).is_none());
        }
        assert!(check(src, "total", 1, "src/lib.test.js", src).is_none());
        assert!(check(src, "total", 1, "src/lib.js", &src.replace("+= n", "-= n")).is_none());
        for s in [
            src.replace("= function", "= register(function")
                .replace("};", "});"),
            src.replace("total(n)", "other(total)"),
            format!("if (ready) {{ {src} }}"),
            format!("{src} console.log('unrelated');"),
            src.replace("+= n", "+= "),
            src.replace("let a = 0;", &"a += 1;\n".repeat(24)),
        ] {
            assert!(check(&s, "total", 1, "src/lib.js", &s).is_none(), "{s}");
        }
    }
}

#[cfg(test)]
mod suffix_tests {
    use super::*;

    fn hit(file: &str, code: &str) -> SearchResult {
        SearchResult {
            file: file.into(),
            code: code.into(),
            lines: (1, code.lines().count()),
            matched_lines: Some((0..code.lines().count()).collect()),
            ..Default::default()
        }
    }

    fn files(hits: [&SearchResult; 2]) -> HashMap<PathBuf, Arc<String>> {
        hits.map(|h| (PathBuf::from(&h.file), Arc::new(h.code.clone())))
            .into()
    }

    #[test]
    fn names_belong_to_the_shortest_reserved_suffix() {
        let near = hit("near.rs", "fn load_item() { save_item(); }");
        let far = hit("far.rs", "fn save_item() {}");
        let later = [("near.rs", vec![&near]), ("far.rs", vec![&far])];
        let cache = files([&near, &far]);
        let mut budget = OutlineBudget {
            missing: vec!["load_item".into(), "save_item".into(), "item".into()],
            max_bytes: Some(near.code.len() + far.code.len()),
            ..Default::default()
        };
        let both = page_tokens(&[], &mut budget, &later, &cache, false).unwrap();
        assert_eq!(budget.suffix_names["load_item"], 2);
        assert_eq!(budget.suffix_names["save_item"], 1);
        assert!(!budget.suffix_names.contains_key("item"));

        let tail = &later[1..];
        let one = page_tokens(&[], &mut budget, tail, &cache, false).unwrap();
        assert!(one < both);
        assert!(budget.suffix_names["load_item"] > tail.len());
        assert!(budget.suffix_names["save_item"] <= tail.len());
    }

    #[test]
    fn a_partially_affordable_file_does_not_reserve_its_first_row_name() {
        let near = hit("near.rs", "fn load_item() {\n    audit();\n}");
        let far = hit("far.rs", "fn save_item() {}");
        let later = [("near.rs", vec![&near]), ("far.rs", vec![&far])];
        let cache = files([&near, &far]);
        let mut budget = OutlineBudget {
            missing: vec!["load_item".into(), "save_item".into()],
            max_bytes: Some(far.code.len() + near.code.lines().next().unwrap().len()),
            ..Default::default()
        };
        assert_eq!(page_tokens(&[], &mut budget, &later, &cache, false), None);
        assert!(!budget.suffix_names.contains_key("load_item"));
        assert_eq!(budget.suffix_names["save_item"], 1);
        assert!(page_tokens(&[], &mut budget, &later[1..], &cache, false).is_some());
    }
}
