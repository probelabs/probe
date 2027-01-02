//! Keep actual calls ahead of other lexical mentions for named caller questions.
use super::super::definitions::{local_ops, term, term_mask};
use super::super::tokenization::tokenize;
use super::*;

mod flow;
mod frames;
mod links;
pub(in crate::search) mod owners;
pub(in crate::search) mod receivers;

pub(super) fn additional_call(source: &OutlineSource, line: usize, name: &str) -> bool {
    source.lines.get(line - 1).is_some_and(|s| s.contains(name))
        && call_at(source, line, name).is_some()
}

// When an explicit count splits calls in one body, omit only whole,
// independent expression statements. A call in a condition, assignment
// or return can be necessary to interpret the rest of the window.
pub(super) fn limit_window(source: &OutlineSource, name: &str, lines: &mut Lines) {
    let mut omitted = HashSet::new();
    for &(line, kind) in lines.iter() {
        if kind != OutlineLineType::NestedContext
            || omitted.contains(&line)
            || !source.lines.get(line - 1).is_some_and(|s| s.contains(name))
        {
            continue;
        }
        let Some(stmt) = call_at(source, line, name)
            .and_then(|n| n.parent())
            .filter(|stmt| {
                stmt.kind() == "expression_statement"
                    && stmt.start_position().row + 1 == line
                    && stmt.parent().is_some_and(|n| {
                        matches!(
                            n.kind(),
                            "statement_block"
                                | "statement_list"
                                | "block"
                                | "compound_statement"
                                | "body_statement"
                        )
                    })
            })
        else {
            continue;
        };
        let end = end_line(stmt);
        if end < line || end - line > 32 {
            continue;
        }
        // Keep statements sharing a line with other code, or containing
        // another selected match, signature or structural boundary.
        let Some(text) = source.lines.get(line - 1..end) else {
            continue;
        };
        if !text[0]
            .get(..stmt.start_position().column)
            .is_some_and(|s| s.trim().is_empty())
            || !text[end - line]
                .get(stmt.end_position().column..)
                .is_some_and(|s| s.trim().is_empty())
        {
            continue;
        }
        let i = lines.partition_point(|r| r.0 < line);
        if lines[i..]
            .iter()
            .take_while(|r| r.0 <= end)
            .all(|r| r.1 == OutlineLineType::NestedContext)
        {
            omitted.extend(line..=end);
        }
    }
    lines.retain(|(n, _)| !omitted.contains(n));
}

// Keep ordinary ranking unchanged. A compact named caller can also use
// direct invocation forms whose targets have no standard function field.
pub(super) fn caller_owner<'a>(
    source: &'a OutlineSource,
    line: usize,
    callee: &str,
) -> Option<&'a str> {
    caller_scope(source, line, callee).and_then(|n| owner_label(n, source.text.as_bytes()))
}

fn caller_scope<'a>(source: &'a OutlineSource, line: usize, callee: &str) -> Option<Node<'a>> {
    call_at(source, line, callee).and_then(frames::enclosing_owner)
}

fn call_target(n: Node) -> Option<Node> {
    local_ops::invoked_name(n).or_else(|| match n.kind() {
        "member_call_expression" | "nullsafe_member_call_expression" | "scoped_call_expression" => {
            n.child_by_field_name("name").filter(|n| n.kind() == "name")
        }
        // Conditional access binds the name after the receiver. The
        // function must end in a member, not an index or an argument.
        "invocation_expression" => {
            let target = n.child_by_field_name("function")?;
            if target.kind() != "conditional_access_expression" {
                return None;
            }
            let mut cursor = target.walk();
            let member = target
                .named_children(&mut cursor)
                .find(|n| n.kind() == "member_binding_expression")?;
            let id = member.child_by_field_name("name")?;
            let id = if id.kind() == "generic_name" {
                id.named_child(0)?
            } else {
                id
            };
            (id.kind() == "identifier").then_some(id)
        }
        "function_call_expression" => n.child_by_field_name("function"),
        _ => local_ops::swift_target(n),
    })
}

fn owner_label<'a>(node: Node, bytes: &'a [u8]) -> Option<&'a str> {
    let mut id = function_name(node)?;
    while id.kind() == "qualified_identifier" {
        id = id.child_by_field_name("name")?;
    }
    id.utf8_text(bytes).ok()
}

// Only a verified call in the explicitly named owner can narrow a page.
// A qualifier may also describe a later action. Keep those blocks even
// when their caller name differs, and leave the rest for continuation.
pub(in crate::search) fn named_page(
    results: &mut Vec<SearchResult>,
    callee: &str,
    hint: &str,
    candidates: &std::collections::HashMap<std::path::PathBuf, usize>,
) -> Vec<SearchResult> {
    use super::super::definitions::lexical::mentions;
    use std::io::Read;
    if results.len() <= 1 || results.len() > 512 {
        return vec![];
    }
    let words = qualifiers(&format!("caller:{callee} {hint}"), callee);
    let mut contains = HashSet::new();
    let mut text = String::new();
    let mut checked = HashSet::new();
    let mut budget = 4 * 1024 * 1024;
    let mut verified = HashSet::new();
    let mut parsed = 0;
    // Spend the bounded syntax checks on the most likely owners first.
    // Keep the original order for ties and for any unverified fallback.
    let mut order: Vec<_> = results.iter().collect();
    order.sort_by_cached_key(|r| {
        candidates
            .get(std::path::Path::new(&r.file))
            .copied()
            .unwrap_or(usize::MAX)
    });
    for hit in order {
        if !checked.insert(&hit.file) {
            continue;
        }
        if checked.len() > 128 {
            return vec![];
        }
        let Ok(meta) = std::fs::symlink_metadata(&hit.file) else {
            return vec![];
        };
        if !meta.is_file() || meta.len() > budget {
            return vec![];
        }
        budget -= meta.len();
        let Ok(input) = std::fs::File::open(&hit.file) else {
            return vec![];
        };
        text.clear();
        if input.take(meta.len() + 1).read_to_string(&mut text).ok() != Some(meta.len() as usize) {
            return vec![];
        }
        if !mentions(&text, hint)
            && (words.is_empty() || nearby_score(&text, callee, &words, 0) as usize != words.len())
        {
            continue;
        }
        let hits = results
            .iter()
            .enumerate()
            .filter(|(_, r)| r.file == hit.file);
        // Keep a few extra checks for small files. Beyond this budget
        // preserve file-level evidence: the block may be just a single
        // matched line, without its declaration or subsequent action.
        if parsed >= 32 || (parsed >= 8 && text.len() > 8192) || text.len() > 512 * 1024 {
            contains.extend(hits.map(|(i, _)| i));
            continue;
        }
        parsed += 1;
        let source = OutlineSource::new(&hit.file, &text);
        let mut actions = std::collections::HashMap::new();
        // Spread the previous 16 x 16 checks across the file. Even
        // the last block gets a chance to verify its caller. The outer
        // result cap also bounds the one-check minimum for very large files.
        let per_block = (256 / hits.clone().count().max(1)).clamp(1, 16);
        for (i, r) in hits {
            let matched = matched_lines(r);
            let mut keep = matched.is_empty() || matched.len() > per_block;
            let mut uncertain = source.tree.is_none();
            let selected = matched.into_iter().take(per_block).any(|line| {
                let Some(call) = call_at(&source, line, callee) else {
                    // A short parsed line may just be a definition, a string
                    // or a variable with the same spelling. Never infer that
                    // for a line the call resolver didn't even inspect.
                    uncertain |= source
                        .tree
                        .as_ref()
                        .is_some_and(|t| t.root_node().has_error());
                    keep |= source
                        .lines
                        .get(line.saturating_sub(1))
                        .is_none_or(|s| s.len() > 512);
                    return false;
                };
                let Some(scope) = frames::enclosing_owner(call) else {
                    // Module-level calls and static initializers have no named owner.
                    uncertain = true;
                    return false;
                };
                if owner_label(scope, text.as_bytes()) == Some(hint) {
                    return true;
                }
                if !keep {
                    match actions.entry(scope.id()).or_insert_with(|| {
                        indicates_action(scope, text.as_bytes(), callee, hint, &words)
                    }) {
                        Some(value) => keep = *value,
                        None => {
                            uncertain = true;
                            keep = !words.is_empty()
                                && scope.byte_range().len() <= 24576
                                && scope.utf8_text(text.as_bytes()).is_ok_and(|body| {
                                    nearby_score(body, callee, &words, 0) as usize == words.len()
                                });
                        }
                    }
                }
                false
            });
            if selected {
                verified.insert(i);
            }
            // Fall back to lexical evidence when syntax is unavailable
            // or the action check exceeds its budget.
            if selected
                || keep
                || (uncertain
                    && (r.code.is_empty()
                        || mentions(&r.code, hint)
                        || (!words.is_empty()
                            && nearby_score(&r.code, callee, &words, 0) as usize == words.len())))
            {
                contains.insert(i);
            }
        }
    }
    if verified.is_empty() {
        return vec![];
    }
    let mut keep = Vec::with_capacity(contains.len());
    let mut others = Vec::new();
    let mut later = Vec::with_capacity(results.len() - contains.len());
    for (i, r) in std::mem::take(results).into_iter().enumerate() {
        if verified.contains(&i) {
            keep.push(r)
        } else if contains.contains(&i) {
            others.push(r)
        } else {
            later.push(r)
        }
    }
    keep.extend(others);
    for (i, hit) in keep.iter_mut().enumerate() {
        hit.rank = Some(i + 1);
    }
    *results = keep;
    later
}

// One concrete action can be an alternative interpretation of the
// caller hint. Its words must belong to a single operation in this scope.
fn indicates_action(
    scope: Node,
    bytes: &[u8],
    callee: &str,
    hint: &str,
    words: &[String],
) -> Option<bool> {
    // An enclosing type can disambiguate a method. Stop at a
    // separate callable: storing a closure does not invoke its body.
    if std::iter::successors(scope.parent(), |n| n.parent())
        .take(12)
        .take_while(|n| !frames::callable(*n))
        .filter_map(|n| match n.kind() {
            "class_declaration" | "class_definition" => n.child_by_field_name("name"),
            "impl_item" => n.child_by_field_name("type"),
            _ => None,
        })
        .any(|id| {
            id.utf8_text(bytes)
                .is_ok_and(|s| s.eq_ignore_ascii_case(hint))
        })
    {
        return Some(true);
    }
    if scope.byte_range().len() > 24576 || scope.has_error() {
        return None;
    }
    let mut todo = vec![scope.child_by_field_name("body").unwrap_or(scope)];
    for _ in 0..1024 {
        let Some(n) = todo.pop() else {
            return Some(false);
        };
        if n != scope && frames::boundary(n) {
            continue;
        }
        // A guard, returned enum or assigned state can name an outcome
        // without calling anything. Ignore mere substrings in field names.
        if (n.kind().ends_with("identifier") || matches!(n.kind(), "name" | "constant"))
            && n.utf8_text(bytes)
                .is_ok_and(|s| s != callee && s.eq_ignore_ascii_case(hint))
        {
            return Some(true);
        }
        if !words.is_empty() && action_matches(n, bytes, callee, words) {
            return Some(true);
        }
        if n.named_child_count() > 128 {
            return None;
        }
        let mut cursor = n.walk();
        let start = todo.len();
        todo.extend(n.named_children(&mut cursor));
        todo[start..].reverse();
    }
    None
}

// The receiver can be a separate sibling of the method name. Slice
// only to the end of the verified target, never into arguments. For
// computed receivers, comments and nested calls use the leaf alone.
fn action_matches(node: Node, bytes: &[u8], callee: &str, words: &[String]) -> bool {
    let Some(id) = call_target(node) else {
        return false;
    };
    let Ok(leaf) = id.utf8_text(bytes) else {
        return false;
    };
    if leaf == callee {
        return false;
    }
    let name = bytes
        .get(node.start_byte()..id.end_byte())
        .filter(|s| s.len() <= 128)
        .and_then(|s| std::str::from_utf8(s).ok())
        .filter(|s| {
            s.chars().all(|ch| {
                ch.is_alphanumeric()
                    || matches!(ch, '_' | '.' | '$' | ':' | '-' | '>' | '?' | ' ' | '\t')
            })
        })
        .unwrap_or(leaf);
    term_mask(name, words).count_ones() as usize == words.len()
}

fn call_at<'a>(source: &'a OutlineSource, line: usize, name: &str) -> Option<Node<'a>> {
    let root = source.tree.as_ref()?.root_node();
    let index = line.checked_sub(1)?;
    let text = source.lines.get(index)?;
    find_call(root, text, index, name)
}

// Macro bodies can preserve a member invocation as a sequence of tokens
// without a call node. Admit that source location for an unqualified caller
// search only. It cannot establish a resolved edge or an enclosing call.
fn member_tokens(node: Node) -> bool {
    macro_member(node) && in_expansion(node)
}

fn macro_member(node: Node) -> bool {
    if node.kind() != "identifier"
        || std::iter::successors(node.prev_sibling(), |n| n.prev_sibling())
            .find(|n| !n.is_extra())
            .is_none_or(|n| n.kind() != ".")
    {
        return false;
    }
    let Some(args) =
        std::iter::successors(node.next_sibling(), |n| n.next_sibling()).find(|n| !n.is_extra())
    else {
        return false;
    };
    if args.kind() != "token_tree"
        || args.has_error()
        || args.child(0).is_none_or(|n| n.kind() != "(")
        || args
            .child(args.child_count().saturating_sub(1))
            .is_none_or(|n| n.kind() != ")")
    {
        return false;
    }
    true
}

fn in_expansion(node: Node) -> bool {
    // Only the expansion of a rule contains generated code. A matcher or
    // another macro's input can be arbitrary data, including quoted code.
    let mut child = node;
    while let Some(parent) = child.parent() {
        match parent.kind() {
            "macro_rule" => return parent.child_by_field_name("right") == Some(child),
            "token_tree" => {
                let mut before = std::iter::successors(parent.prev_sibling(), |n| n.prev_sibling())
                    .filter(|n| !n.is_extra())
                    .map(|n| n.kind());
                match before.next() {
                    Some("!" | "#") => return false,
                    // In a nested macro_rules! definition the bang has a
                    // name on both sides. A unary !predicate(...) does not.
                    Some("identifier" | "metavariable")
                        if before.next() == Some("!") && before.next() == Some("identifier") =>
                    {
                        return false;
                    }
                    _ => {}
                }
            }
            "token_repetition" => {}
            _ => return false,
        }
        child = parent;
    }
    false
}

/// Match conditions within the same lexical owner as the call. Avoid copying
/// the source in the common case with no stored closures or local functions.
pub(in crate::search) fn caller_text<'s>(
    scope: Node<'_>,
    source: &'s [u8],
) -> Option<std::borrow::Cow<'s, str>> {
    let body = scope.utf8_text(source).ok()?;
    let mut cursor = scope.walk();
    let mut start = 0;
    let mut filtered = String::new();
    loop {
        let n = cursor.node();
        if n != scope && frames::boundary(n) {
            filtered.push_str(body.get(start..n.start_byte() - scope.start_byte())?);
            filtered.push(' ');
            // Keep physical coordinates for the condition witnesses.
            filtered.extend(std::iter::repeat_n(
                '\n',
                n.end_position().row - n.start_position().row,
            ));
            start = n.end_byte() - scope.start_byte();
        } else if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                if start == 0 {
                    return Some(std::borrow::Cow::Borrowed(body));
                }
                filtered.push_str(body.get(start..)?);
                return Some(std::borrow::Cow::Owned(filtered));
            }
        }
    }
}

/// Inline callbacks share their enclosing caller. At module scope only
/// the invocation itself can supply evidence for a required word.
pub(in crate::search) fn caller_blocks<'tree: 's, 's>(
    root: Node<'tree>,
    text: &'s str,
    index: usize,
    name: &'s str,
) -> impl Iterator<Item = Node<'tree>> + 's {
    identifier_nodes(root, text, index, name, true)
        .filter_map(call_of)
        .map(|call| frames::enclosing_owner(call).unwrap_or(call))
}

fn find_call<'a>(root: Node<'a>, text: &str, index: usize, name: &str) -> Option<Node<'a>> {
    identifiers(root, text, index, name).find_map(call_of)
}

pub(in crate::search) fn call_of(node: Node) -> Option<Node> {
    std::iter::successors(node.parent(), |n| n.parent())
        .take(5)
        .find(|n| call_target(*n) == Some(node))
}

fn identifiers<'tree: 's, 's>(
    root: Node<'tree>,
    text: &'s str,
    index: usize,
    name: &'s str,
) -> impl Iterator<Item = Node<'tree>> + 's {
    identifier_nodes(
        root,
        if text.len() > 512 { "" } else { text },
        index,
        name,
        false,
    )
}

fn identifier_nodes<'tree: 's, 's>(
    root: Node<'tree>,
    text: &'s str,
    index: usize,
    name: &'s str,
    allow_raw: bool,
) -> impl Iterator<Item = Node<'tree>> + 's {
    text.match_indices(name).filter_map(move |(col, _)| {
        let start = Point::new(index, col);
        let end = Point::new(index, col + name.len());
        let node = root.named_descendant_for_point_range(start, end)?;
        // Rust includes the raw identifier sigil in the field node.
        // Accept exactly that prefix, never a suffix of another field.
        let raw = allow_raw
            && col >= 2
            && text[..col].ends_with("r#")
            && node.start_position() == Point::new(index, col - 2)
            && *node.language() == tree_sitter_rust::LANGUAGE.into();
        ((node.start_position() == start || raw) && node.end_position() == end).then_some(node)
    })
}

fn qualifiers(question: &str, name: &str) -> Vec<String> {
    let mut terms = Vec::new();
    if let Some(target) = question.trim().strip_prefix("caller:") {
        for qualifier in target.split_whitespace().skip(1) {
            super::super::definitions::words(qualifier, |word| {
                if terms.len() < 16 && !tokenize(word).is_empty() {
                    let stem = term(word);
                    if !terms.contains(&stem) {
                        terms.push(stem);
                    }
                }
            });
        }
    } else {
        for token in question.split_whitespace() {
            let word = token.trim_end_matches([',', '?', '(', ')']);
            if word.len() >= 3 && word != name && terms.len() < 16 && !tokenize(word).is_empty() {
                terms.push(term(word));
            }
        }
    }
    terms
}

// This is a scheduling hint. The normal matcher, AST and BM25 still
// decide which source rows can be returned. A stem in a comment or a
// similar identifier may nominate a file but cannot create a result.
fn nearby_score(source: &str, name: &str, terms: &[String], module: u16) -> u32 {
    let mut best = 0;
    let calls = source.match_indices(name).filter(|&(start, _)| {
        // A cheap hint for ordinary and generic calls, never a syntax filter.
        let rest = source[start + name.len()..].trim_start();
        !source[..start].ends_with(|c: char| c == '_' || c.is_alphanumeric())
            && (rest.starts_with(['(', '<', '[', '!']) || rest.starts_with("::"))
    });
    for (start, _) in calls.take(8) {
        let mut left = start.saturating_sub(384);
        while !source.is_char_boundary(left) {
            left += 1;
        }
        let mut right = (start + 192).min(source.len());
        while !source.is_char_boundary(right) {
            right -= 1;
        }
        let mask = module | term_mask(&source[left..right], terms);
        best = best.max(mask.count_ones());
        if best as usize == terms.len() {
            break;
        }
    }
    best
}

// The early ranker only sees the callee. Preserve its entire first
// batch and fill a few additional slots from files the scan already
// matched, using the agent's soft qualifiers. Bound reads and parsing.
pub(in crate::search) fn supplement(
    tail: &mut [crate::search::early_ranker::EarlyRankResult],
    name: &str,
    question: &str,
    room: usize,
) -> usize {
    use std::io::Read;
    const EXTRA: usize = 4;
    let slots = room.min(EXTRA);
    if slots == 0 || tail.is_empty() || !question.trim().starts_with("caller:") {
        return 0;
    }
    let terms = qualifiers(question, name);
    if terms.is_empty() {
        return 0;
    }
    let mut remaining = 4 * 1024 * 1024;
    let mut source = String::new();
    let mut hints = Vec::with_capacity(slots + 1);
    for (i, file) in tail.iter().take(128).enumerate() {
        let Ok(meta) = std::fs::symlink_metadata(&file.path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > remaining.min(256 * 1024) {
            continue;
        }
        let Ok(input) = std::fs::File::open(&file.path) else {
            continue;
        };
        source.clear();
        remaining -= meta.len();
        if input.take(meta.len()).read_to_string(&mut source).is_err() {
            continue;
        }
        let module = file
            .path
            .file_stem()
            .and_then(|s| s.to_str())
            .map_or(0, |s| term_mask(s, &terms));
        let score = nearby_score(&source, name, &terms, module);
        if score == 0 {
            continue;
        }
        let key = (std::cmp::Reverse(score), i);
        let pos = hints.partition_point(|k| *k < key);
        if pos < slots {
            hints.insert(pos, key);
            hints.truncate(slots);
        }
    }
    // Restore original order after selecting the strongest hints.
    hints.sort_unstable_by_key(|&(_, i)| i);
    for (next, &(_, i)) in hints.iter().enumerate() {
        tail[next..=i].rotate_right(1);
    }
    hints.len()
}

// Preserve the normal batch and proximity choices. A file may be
// beyond the bounded proximity reads when a common callee ties on IDF.
pub(in crate::search) fn owner_candidates(
    tail: &mut [crate::search::early_ranker::EarlyRankResult],
    candidates: &std::collections::HashMap<std::path::PathBuf, usize>,
    name: &str,
    hint: &str,
    room: usize,
) -> usize {
    let slots = room.min(3);
    if slots == 0 || tail.is_empty() || candidates.is_empty() {
        return 0;
    }
    let words = qualifiers(&format!("caller:{name} {hint}"), name);
    let common = term_mask(name, &words);
    let mut best = Vec::with_capacity(slots + 1);
    for (i, hit) in tail.iter().enumerate() {
        let Some(&distance) = candidates.get(&hit.path) else {
            continue;
        };
        let stem = hit
            .path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let overlap = (term_mask(stem, &words) & !common).count_ones();
        let key = (
            std::cmp::Reverse(overlap),
            if overlap > 0 { stem.len() } else { 0 },
            distance,
            i,
        );
        let pos = best.partition_point(|k| *k < key);
        if pos < slots {
            best.insert(pos, key);
            best.truncate(slots);
        }
    }
    best.sort_unstable_by_key(|k| k.3);
    for (at, &(_, _, _, i)) in best.iter().enumerate() {
        tail[at..=i].rotate_right(1);
    }
    best.len()
}

#[cfg(test)]
#[test]
fn caller_hint_matches_identifier_words_not_substrings() {
    let terms = qualifiers("caller:send retryDelivery", "send");
    let score = |s: &str| nearby_score(s, "send", &terms, 0);
    assert_eq!(score("retry_delivery(); resend(x);"), 0);
    assert_eq!(score("retry_delivery(); send::<T>(x);"), 2);
    assert_eq!(
        score(&format!(
            "{}{} retryDelivery(); send<T>(x)",
            "send note ".repeat(45),
            "雪".repeat(150)
        )),
        2
    );
}

#[cfg(test)]
#[test]
fn caller_hint_respects_last_slot() {
    use crate::search::early_ranker::{EarlyRankResult, FileMatchInfo};
    let dir = tempfile::tempdir().unwrap();
    let mut files = Vec::new();
    for stem in ["retry", "retry_delivery"] {
        let path = dir.path().join(format!("{stem}.py"));
        std::fs::write(&path, "send(data)").unwrap();
        files.push(EarlyRankResult {
            path: path.clone(),
            score: 0.0,
            match_info: FileMatchInfo {
                path,
                content_matches: Default::default(),
                filename_matched_terms: Default::default(),
                estimated_lines: 1,
            },
        });
    }
    assert_eq!(
        supplement(&mut files, "send", "caller:send retryDelivery", 1),
        1
    );
    assert!(files[0].path.ends_with("retry_delivery.py"));
}
// A matching block can be just the call statement. Recover the owner
// from the syntax tree so a qualifier in the question (e.g. "in a
// reader") can distinguish otherwise identical calls. Bound both I/O and
// parsing, use each file once and keep BM25 order on ties and misses.
pub(in crate::search) fn prefer_calls<const LIMIT: usize>(
    results: &mut [SearchResult],
    name: &str,
    question: &str,
) {
    if results.len() < 2 {
        return;
    }
    let terms = qualifiers(question, name);
    let front = &results[..results.len().min(LIMIT)];
    let mut scored = [0u32; LIMIT];
    for (i, r) in front.iter().take(8).enumerate() {
        if front[..i].iter().any(|prev| prev.file == r.file) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&r.file) else {
            continue;
        };
        if !meta.is_file() || meta.len() > 256 * 1024 {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&r.file) else {
            continue;
        };
        let source = OutlineSource::new(&r.file, &text);
        for (j, hit) in front
            .iter()
            .enumerate()
            .skip(i)
            .filter(|(_, h)| h.file == r.file)
        {
            for n in matched_lines(hit).into_iter().take(16) {
                let Some(call) = call_at(&source, n, name) else {
                    continue;
                };
                let owner = std::iter::successors(call.parent(), |n| n.parent())
                    .find(|n| is_function(n.kind()))
                    .and_then(function_name)
                    .and_then(|node| node.utf8_text(text.as_bytes()).ok());
                let score = 1 + owner.map_or(0, |s| term_mask(s, &terms).count_ones());
                scored[j] = scored[j].max(score);
            }
        }
    }
    // Stable insertion on the bounded prefix. Move every verified
    // caller ahead of other mentions before applying a result limit.
    let end = front.len();
    for j in 1..end {
        let i = scored[..j].partition_point(|&s| s >= scored[j]);
        if i < j {
            scored[i..=j].rotate_right(1);
            results[i..=j].rotate_right(1);
        }
    }
    for (i, hit) in results[..end].iter_mut().enumerate() {
        hit.rank = Some(i + 1);
    }
}

// The normal lexical outline traces straight-line inputs. Also show
// the nearest branch that may have changed a direct call argument.
fn argument_change(item: Node, call: Node, bytes: &[u8], selected: &mut HashSet<usize>) {
    let mut arguments = HashSet::new();
    let Some(args) = call
        .child_by_field_name("arguments")
        .filter(|a| a.named_child_count() <= 64)
    else {
        return;
    };
    argument_names(args, bytes, &mut arguments);
    let mut needed = arguments.clone();
    for prev in
        std::iter::successors(item.prev_named_sibling(), |n| n.prev_named_sibling()).take(24)
    {
        if needed.is_empty() || prev.has_error() || prev.byte_range().len() > 4096 {
            break;
        }
        if is_guard(statement(prev).kind()) {
            let mut group = HashSet::new();
            if branch_writes(
                prev,
                bytes,
                &mut needed,
                &arguments,
                &mut group,
                BRANCH_DEPTH,
            ) {
                if group.len() <= 8 {
                    selected.extend(group);
                }
                break;
            }
        } else {
            consumes_binding(prev, bytes, &mut needed);
        }
    }
}

fn call_binding<'a>(item: Node<'a>, call: Node<'a>) -> Option<Node<'a>> {
    // Select the initializer containing this call, even if another
    // variable is declared first. A parallel RHS is ambiguous.
    std::iter::successors(call.parent(), |n| n.parent())
        .take_while(|n| !frames::callable(*n))
        .take_while(|n| n.start_byte() >= item.start_byte() && n.end_byte() <= item.end_byte())
        .take(12)
        .find_map(|n| {
            let rhs = n
                .child_by_field_name("right")
                .or_else(|| n.child_by_field_name("value"))?;
            if !rhs.byte_range().contains(&call.start_byte())
                || (matches!(rhs.kind(), "expression_list" | "tuple")
                    && rhs.named_child_count() != 1)
            {
                return None;
            }
            if n.kind() == "property_declaration" {
                let mut value = rhs;
                for _ in 0..2 {
                    if matches!(value.kind(), "await_expression" | "try_expression") {
                        value = value.child_by_field_name("expr")?;
                    }
                }
                if value != call {
                    return None;
                }
                // Swift permits several initializers in one declaration.
                let mut cursor = n.walk();
                let mut names = n.children_by_field_name("name", &mut cursor);
                let id = names.next()?.child_by_field_name("bound_identifier")?;
                return names.next().is_none().then_some(id);
            }
            binding(n)
        })
}

// Follow a local result into short uses in the same block. A plain
// assignment inside an if may also feed a use just after that if.
// Declarations cannot escape the branch. Do not follow aliases.
fn consumers(item: Node, call: Node, bytes: &[u8], groups: &mut Vec<HashSet<usize>>) {
    let Some(lhs) = call_binding(item, call) else {
        return;
    };
    let mut names = HashSet::new();
    let mut add = |id: Node| {
        if id.kind() == "identifier" {
            if let Ok(name) = id.utf8_text(bytes) {
                if name != "_" {
                    names.insert(name);
                }
            }
        }
    };
    if matches!(
        lhs.kind(),
        "expression_list" | "pattern_list" | "tuple_pattern"
    ) && lhs.named_child_count() <= 4
    {
        let mut cursor = lhs.walk();
        for id in lhs.named_children(&mut cursor) {
            add(id);
        }
    } else {
        add(lhs);
    }
    // Only join from a plain assignment at the start of a branch.
    // A prior declaration in that block could shadow the outer name.
    let join = item.parent().and_then(|block| block.parent()).filter(|n| {
        matches!(n.kind(), "if_statement" | "if_expression")
            && matches!(
                statement(item).kind(),
                "assignment" | "assignment_expression" | "assignment_statement"
            )
            && std::iter::successors(item.prev_named_sibling(), |n| n.prev_named_sibling())
                .take(5)
                .enumerate()
                .all(|(i, n)| i < 4 && is_comment_node(&n))
    });
    fn following(n: Node<'_>) -> impl Iterator<Item = Node<'_>> {
        std::iter::successors(n.next_named_sibling(), |node| node.next_named_sibling())
    }

    for n in following(item)
        .chain(join.into_iter().flat_map(following))
        .take(24)
    {
        if names.is_empty() || n.has_error() || n.byte_range().len() > 4096 || is_function(n.kind())
        {
            break;
        }
        if is_comment_node(&n) {
            continue;
        }
        let mut reads = HashSet::new();
        let test = guard_input(statement(n))
            .filter(|_| is_guard(statement(n).kind()))
            .unwrap_or(n);
        local_reads(test, bytes, &mut reads);
        let used = !names.is_disjoint(&reads);
        if used {
            let first = n.start_position().row + 1;
            let last = end_line(n);
            if last >= first && last - first < LIMIT {
                groups.push((first..=last).collect());
            } else if test != n {
                let start = test.start_position().row + 1;
                let end = end_line(test);
                if end >= start && end - start < 4 {
                    groups.push((start..=end).collect());
                }
            }
        }
        if is_exit(statement(n)) {
            break;
        }
        invalidate(n, bytes, &mut names);
    }
}

// Recognize additional binding targets. Destructuring can
// rebind a local, but mutating or deleting an element of it cannot.
// A Rust for-pattern introduces a different, block-local binding.
fn replaces_local(mut node: Node) -> bool {
    for _ in 0..16 {
        let Some(parent) = node.parent() else {
            return false;
        };
        match parent.kind() {
            "pattern_list" | "tuple_pattern" | "list_pattern" | "list_splat_pattern" | "tuple"
            | "list" | "expression_list" | "as_pattern_target" => node = parent,
            "delete_statement" | "splat_pattern" => return true,
            // Swift wraps assignments and declaration names separately.
            "pattern" if node.kind() == "simple_identifier" => {
                return parent
                    .parent()
                    .is_some_and(|p| p.kind() == "property_declaration")
            }
            "directly_assignable_expression" if node.kind() == "simple_identifier" => {
                return true;
            }
            "unset_statement" if node.kind() == "variable_name" => return true,
            // PHP foreach binds its key and value after the iterable.
            "foreach_statement" if node.kind() == "variable_name" => {
                return node.prev_named_sibling().is_some()
            }
            "pair" | "by_ref"
                if node.kind() == "variable_name"
                    && parent
                        .parent()
                        .is_some_and(|n| n.kind() == "foreach_statement") =>
            {
                return true
            }
            "list_literal" if node.kind() == "variable_name" => node = parent,
            "assignment" | "assignment_expression" | "reference_assignment_expression" => {
                return parent.child_by_field_name("left") == Some(node)
            }
            "class_definition" => return parent.child_by_field_name("name") == Some(node),
            "dotted_name" => {
                return parent.named_child_count() == 1
                    && parent
                        .parent()
                        .is_some_and(|p| matches!(p.kind(), "case_pattern" | "keyword_pattern"))
            }
            "for_statement" | "for_in_statement" | "range_clause" => {
                return parent.child_by_field_name("left") == Some(node);
            }
            "as_pattern" => return parent.child_by_field_name("alias") == Some(node),
            "named_expression" => return parent.child_by_field_name("name") == Some(node),
            _ => return false,
        }
    }
    // An uninspectable pattern is not safe to follow.
    true
}

// A conditional overwrite makes later uses ambiguous. Stop on a
// nested write or if the bounded traversal cannot check the statement.
fn invalidate(n: Node, bytes: &[u8], names: &mut HashSet<&str>) {
    invalidate_with_limit(n, bytes, names, 128)
}

fn invalidate_with_limit(n: Node, bytes: &[u8], names: &mut HashSet<&str>, limit: usize) {
    let mut pending = vec![n];
    for _ in 0..limit {
        let Some(child) = pending.pop() else { return };
        if is_function(child.kind()) {
            continue;
        }
        consumes_binding(child, bytes, names);
        if matches!(
            child.kind(),
            "identifier" | "simple_identifier" | "variable_name"
        ) {
            if let Ok(name) = child.utf8_text(bytes) {
                if names.contains(name) && replaces_local(child) {
                    names.remove(name);
                }
            }
        }
        if names.is_empty() {
            return;
        }
        if child.named_child_count() > 64 {
            break;
        }
        let mut cursor = child.walk();
        pending.extend(child.named_children(&mut cursor));
    }
    names.clear();
}

fn enclosing_statement(call: Node) -> Option<Node> {
    std::iter::successors(Some(call), |n| n.parent())
        .take_while(|n| !is_function(n.kind()))
        .find(|n| {
            n.parent().is_some_and(|p| {
                matches!(
                    p.kind(),
                    "block"
                        | "compound_statement"
                        | "statement_block"
                        | "statement_list"
                        | "body_statement"
                        | "statements"
                )
            })
        })
}

fn evidence(call: Node, bytes: &[u8]) -> Vec<HashSet<usize>> {
    let mut groups = Vec::new();
    let mut selected = HashSet::new();
    let Some(item) = enclosing_statement(call) else {
        return groups;
    };
    if item.has_error() || item.byte_range().len() > 4096 {
        return groups;
    }
    argument_change(item, call, bytes, &mut selected);
    if !selected.is_empty() {
        groups.push(selected);
    }
    if is_guard(statement(item).kind()) {
        let first = item.start_position().row + 1;
        let last = end_line(item);
        if last >= first
            && last - first < 8
            && guard_input(statement(item))
                .is_some_and(|n| n.byte_range().contains(&call.start_byte()))
        {
            groups.push((first..=last).collect());
        }
    } else {
        consumers(item, call, bytes, &mut groups);
    }
    groups
}

fn short_decision(call: Node) -> Option<Node> {
    std::iter::successors(call.parent(), |n| n.parent())
        .take(32)
        .take_while(|n| !is_function(n.kind()) && !n.kind().contains("lambda"))
        .filter(|n| {
            matches!(
                n.kind(),
                "if_statement" | "guard_statement" | "switch_statement"
            )
        })
        .take_while(|n| end_line(*n) <= n.start_position().row + 10 && !n.has_error())
        .last()
        // A short else-if cannot explain a chain that did not fit.
        .filter(|n| !n.parent().is_some_and(|p| p.kind() == "if_statement"))
}

// A named call can feed a later branch, a returned value or a write in
// another part of its owner. Follow the syntax to the end of a bounded
// function instead of truncating in the middle of a decision.
fn decision_path(owner: Node, call: Node, source: &OutlineSource) -> Option<HashSet<usize>> {
    let first = owner.start_position().row + 1;
    let last = end_line(owner);
    if last < first || last - first >= 256 || owner.byte_range().len() > 24576 || owner.has_error()
    {
        return None;
    }
    let line = call.start_position().row + 1;
    let bytes = source.text.as_bytes();
    let mut selected: HashSet<_> = evidence(call, bytes).into_iter().flatten().collect();
    selected.insert(end_line(call));
    if end_line(call) <= line + 12 {
        selected.extend(line..=end_line(call));
    } else {
        selected.insert(line);
    }
    // Neighbouring calls outside the containing branch may run on a
    // different path. Keep the branch, without padding past its end.
    let decision = std::iter::successors(call.parent(), |n| n.parent())
        .take_while(|n| *n != owner)
        .find(|n| is_guard(n.kind()) || n.kind() == "if_expression");
    let until = decision.map_or(last, end_line);
    // Only prune a sibling of an actual arm. A call in a switch
    // initializer or scrutinee can affect every branch.
    let arm_parent = std::iter::successors(call.parent(), |n| n.parent())
        .take_while(|n| *n != owner)
        .find(|n| matches!(n.kind(), "match_arm" | "expression_case" | "default_case"))
        .and_then(|arm| arm.parent())
        .filter(|p| p.utf8_text(bytes).is_ok_and(|s| !s.contains("fallthrough")));
    let registration = decision.and_then(|n| flow::registration(n, bytes));
    let mut inputs = HashSet::new();
    let callback = frames::capture_inputs(owner, call, bytes, &mut inputs);
    if callback {
        selected.extend(inputs.drain());
    }
    if !callback
        && last - first < 32
        && source
            .lines
            .get(first - 1..last)?
            .iter()
            .all(|s| s.len() <= 240)
    {
        return Some((first..=last).collect());
    }
    let mut core = selected.clone();
    let mut effects = Vec::new();
    let mut deferred = false;
    let mut complete = Vec::new();
    let mut todo = vec![owner.child_by_field_name("body")?];
    let mut visited = 0;
    while let Some(n) = todo.pop() {
        visited += 1;
        if visited > 4096 || n.named_child_count() > 512 {
            return None;
        }
        let contains = n.byte_range().contains(&call.start_byte());
        let lo = n.start_position().row + 1;
        let hi = end_line(n);
        // A short default may be the fallback for the entire expression.
        // Avoid expanding longer sibling arms unless they may fall through.
        if !contains
            && hi >= lo + 3
            && matches!(n.kind(), "match_arm" | "expression_case")
            && arm_parent.is_some()
            && n.parent() == arm_parent
        {
            deferred = true;
            continue;
        }
        if !contains && registration.as_ref().is_some_and(|r| r.sibling(n, bytes)) {
            deferred = true;
            continue;
        }
        if !contains && frames::callable(n) {
            deferred = true;
            continue;
        }
        // For inline callbacks, earlier inputs are selected along the
        // lexical path. Do not reintroduce unrelated siblings here.
        if hi < line && (callback || hi + 16 < line) {
            continue;
        }
        if callback && n.kind() == "block" && n.named_child_count() > 0 && contains {
            if let Some(tail) = n.named_child(n.named_child_count() - 1) {
                if matches!(
                    tail.kind(),
                    "identifier"
                        | "try_expression"
                        | "call_expression"
                        | "await_expression"
                        | "reference_expression"
                        | "field_expression"
                        | "scoped_identifier"
                ) && end_line(tail) <= tail.start_position().row + 8
                {
                    let rows = tail.start_position().row + 1..=end_line(tail);
                    core.extend(rows.clone());
                    selected.extend(rows);
                }
            }
        }
        let exit = is_exit(n)
            || matches!(
                n.kind(),
                "co_return_statement" | "yield_statement" | "yield" | "return" | "throw"
            );
        if is_guard(n.kind())
            || matches!(
                n.kind(),
                "for_range_loop"
                    | "for_each_statement"
                    | "if_modifier"
                    | "unless_modifier"
                    | "unless"
            )
        {
            core.insert(lo);
            if hi <= lo + 2 {
                core.extend(lo..=hi);
            }
            if hi <= lo + 9
                || (hi < line && hi < lo + 20 && frames::feeds_call(n, call, bytes))
                || (hi < lo + 24
                    && matches!(
                        n.kind(),
                        "match_expression"
                            | "match_statement"
                            | "switch_expression"
                            | "switch_statement"
                    )
                    && guard_input(n).is_some_and(|t| t.byte_range().contains(&call.start_byte())))
            {
                // Still visit children of short branches so that a sparse
                // preview retains return and yield statements.
                selected.extend(lo..=hi);
            }
            let head = guard_input(n).map_or(lo, end_line);
            selected.extend(lo..=head.min(lo + 4));
            if head < lo + 16 && head > lo + 4 {
                complete.push(lo..=head);
            }
            if source
                .lines
                .get(hi - 1)
                .is_some_and(|s| s.trim().starts_with('}'))
            {
                selected.insert(hi);
                core.insert(hi);
            }
        } else if exit
            || binding(n).is_some()
            || mutation_target(n, bytes).is_some()
            || matches!(n.kind(), "declaration" | "local_declaration_statement")
        {
            if exit {
                core.extend(lo..=hi.min(lo + 2));
            }
            if hi <= lo + 7 {
                selected.extend(lo..=hi);
                continue;
            }
            selected.insert(lo);
            if hi < lo + 16 {
                complete.push(lo..=hi);
            }
        } else if lo >= line && n.kind() == "expression_statement" && hi > lo + 8 && hi < lo + 16 {
            complete.push(lo..=hi);
        } else if is_comment_node(&n) && hi + 3 >= line && lo <= line + 6 && hi <= lo + 3 {
            selected.extend(lo..=hi);
        } else if (lo >= line || contains)
            && hi <= lo + 8
            && matches!(n.kind(), "expression_statement" | "statement")
        {
            if contains || lo <= until.min(end_line(call) + 5) {
                selected.extend(lo..=hi);
            } else if effects.len() <= 8 {
                effects.push(lo..=hi);
            }
            continue;
        }
        let mut cursor = n.walk();
        todo.extend(n.named_children(&mut cursor));
    }
    // Include a sparse tail of potentially effectful statements, even
    // when separated from the call by a long run of declarations.
    if effects.len() <= 8 {
        selected.extend(effects.into_iter().flatten());
    }
    // Preserve a short side effect or comment between selected statements.
    let mut left = first;
    for right in first..=last {
        if selected.contains(&right) {
            if !callback && right - left <= 4 {
                selected.extend(left + 1..right);
            }
            left = right;
        }
    }
    // In a dense body prefer the branch skeleton to a cut-off window.
    if selected.len() > 96 {
        core.extend(selected.iter().copied().filter(|&r| r.abs_diff(line) <= 8));
        selected = core;
    }
    // Optional input chains must not force a dense body to fall back to its
    // skeleton, displacing the branch or immediate consumer of the call.
    inputs.retain(|n| !selected.contains(n));
    if inputs.len() <= 24 && inputs.len() + selected.len() <= 96 {
        selected.extend(inputs);
    }
    // Complete truncated statement headers and short multiline calls
    // before spending any space on gaps. This cannot trigger the dense
    // fallback or replace an already selected row.
    if !callback {
        // Finish partial statements first. Spend at most a quarter of
        // the preview on these additions, even with many short gaps.
        let limit = (selected.len() + 24).min(96);
        complete.sort_by_key(|range| {
            (
                !selected.contains(range.start()),
                // Prefer the call site and its terminal outcome.
                range
                    .start()
                    .abs_diff(line)
                    .min(last.saturating_sub(*range.end())),
            )
        });
        for range in complete {
            // Keep a very short return or yield with its final binding.
            let end = *range.end();
            let range = if last.saturating_sub(end) <= 3 && !deferred {
                *range.start()..=last
            } else {
                range
            };
            let extra = range.clone().filter(|n| !selected.contains(n)).count();
            if selected.len() + extra <= limit {
                selected.extend(range);
            }
        }
        if !deferred && selected.len() * 2 > last - first {
            let mut left = first;
            for right in first..=last {
                if selected.contains(&right) || right == last {
                    if right - left <= 12
                        && selected.len() + (right - left).saturating_sub(1) <= limit
                    {
                        selected.extend(left + 1..right);
                    }
                    left = right;
                }
            }
        }
    }
    selected.retain(|&n| source.lines.get(n - 1).is_some_and(|s| s.len() <= 512));
    (selected.len() <= 96 && selected.contains(&line)).then_some(selected)
}

// Prefer an enriched window. Preserve the usual local window under
// budget pressure and try just the evidence if neither fits.
const LIMIT: usize = 16;
type Lines = Vec<(usize, OutlineLineType)>;
pub(super) fn rows(
    source: &OutlineSource,
    rows: &[(usize, OutlineLineType)],
    request: &super::super::definitions::CallerRequest,
    file: &Path,
) -> [Option<Lines>; 5] {
    let conditions = request
        .conditions
        .as_ref()
        .and_then(|files| files.get(file));
    let name = &request.name;
    let detail = request.followup;
    let mut direct: Option<BTreeMap<usize, OutlineLineType>> = None;
    let mut framed = 0;
    let mut inline_callback = false;
    let mut supplemental = HashSet::new();
    let mut later = Vec::new();
    let mut nearby = BTreeMap::new();
    let mut semantic = BTreeMap::new();
    let mut inspected = 0;
    let mut windows = Vec::new();
    let visible = |n: usize| rows.binary_search_by_key(&n, |r| r.0).is_ok();
    let short = |n: usize| source.lines.get(n - 1).is_some_and(|s| s.len() <= 240);
    for &(line, kind) in rows {
        if nearby.len() >= LIMIT && (inspected == LIMIT || semantic.len() == LIMIT) {
            break;
        }
        if kind != OutlineLineType::MatchedLine {
            continue;
        }
        if let Some(witnesses) = conditions.and_then(|by_line| by_line.get(&line)) {
            supplemental.extend(witnesses.iter().copied().filter(|&n| !visible(n)));
        }
        let Some(call) = call_at(source, line, name) else {
            continue;
        };
        let swift =
            call.kind() == "call_expression" && call.child_by_field_name("function").is_none();
        if swift {
            // Complete a short Swift decision as a unit. Do not open an
            // extra window around unrelated uses of the same method.
            if let Some(branch) = short_decision(call) {
                let span = (branch.start_position().row + 1)..=end_line(branch);
                let missing = span
                    .filter(|&n| !visible(n) && !nearby.contains_key(&n))
                    .collect::<Vec<_>>();
                if missing.len() + nearby.len() <= LIMIT && missing.iter().copied().all(short) {
                    nearby.extend(
                        missing
                            .into_iter()
                            .map(|n| (n, OutlineLineType::NestedContext)),
                    );
                }
                continue;
            }
        }
        let Some(owner) =
            std::iter::successors(call.parent(), |n| n.parent()).find(|n| is_function(n.kind()))
        else {
            continue;
        };
        let first = owner.start_position().row + 1;
        let last = end_line(owner);
        // A condition may have matched outside an inline callback. Offer
        // that small enclosing caller as one unit, subject to the existing
        // page and continuity checks. Long owners retain their witnesses.
        if conditions.is_some() && supplemental.len() < LIMIT {
            if let Some(outer) =
                frames::enclosing_owner(call).filter(|&n| n != owner && !n.has_error())
            {
                let span = outer.start_position().row + 1..=end_line(outer);
                if end_line(outer).saturating_sub(outer.start_position().row) <= 2 * LIMIT
                    && span.clone().all(short)
                {
                    supplemental.extend(span.filter(|&n| !visible(n)));
                }
            }
        }
        let scope = request
            .owner
            .as_deref()
            .filter(|_| framed < 8)
            .and_then(|hint| {
                frames::enclosing_owner(call)
                    .filter(|n| owner_label(*n, source.text.as_bytes()) == Some(hint))
            });
        if later.is_empty()
            && scope.is_some_and(|n| end_line(n) > n.start_position().row + 32 && !n.has_error())
        {
            later = flow::later(call, source.text.as_bytes());
            later.retain(|group| group.clone().all(|n| visible(n) || short(n)));
        }
        // Only add verified result uses for these call forms. A general
        // decision preview would also include unrelated sibling branches.
        if swift || call.kind() == "function_call_expression" {
            framed += usize::from(scope.is_some());
            continue;
        }
        if let Some(scope) = scope {
            framed += 1;
            // Some grammars use a lambda node outside is_function().
            inline_callback |= std::iter::successors(call.parent(), |n| n.parent())
                .take_while(|n| *n != scope)
                .any(frames::callable);
            let insert = |n| (n, OutlineLineType::NestedContext);
            if direct.is_none() {
                direct = decision_path(scope, call, source).map(|set| {
                    set.into_iter()
                        .filter(|&n| !visible(n))
                        .map(insert)
                        .collect()
                });
            }
            let mut extra = frames::supplemental(scope, call, source);
            // Very large bodies skip the decision preview. Still check
            // the bounded lexical chain of the first call for its inputs.
            if framed == 1
                && end_line(scope) > scope.start_position().row + 256
                && scope.byte_range().len() <= 65536
                && !scope.has_error()
            {
                let mut inputs = HashSet::new();
                frames::capture_inputs(scope, call, source.text.as_bytes(), &mut inputs);
                if inputs.len() <= 24 {
                    extra.extend(inputs);
                }
            }
            // One oversized line must not displace a separate consumer.
            extra.retain(|&n| short(n) && !visible(n) && !supplemental.contains(&n));
            if extra.len() <= 64 && supplemental.len() + extra.len() <= 96 {
                supplemental.extend(extra);
            }
        }
        for n in line.saturating_sub(4).max(first)..=(line + 4).min(last) {
            if nearby.len() >= LIMIT {
                break;
            }
            if !visible(n) && short(n) {
                nearby.insert(n, OutlineLineType::NestedContext);
            }
        }
        if detail && windows.len() < LIMIT {
            windows.push((line, first, last));
        }
        if inspected == LIMIT || semantic.len() == LIMIT {
            continue;
        }
        inspected += 1;
        let start = semantic.len();
        for group in evidence(call, source.text.as_bytes()) {
            if group
                .iter()
                .any(|&n| n < first || n > last || !visible(n) && !short(n))
            {
                continue;
            }
            let unseen = group
                .into_iter()
                .filter(|n| !visible(*n) && !semantic.contains_key(n))
                .collect::<Vec<_>>();
            if semantic.len() + unseen.len() <= LIMIT
                && semantic.len() - start + unseen.len() <= LIMIT / 2
            {
                semantic.extend(
                    unseen
                        .into_iter()
                        .map(|n| (n, OutlineLineType::NestedContext)),
                );
            }
        }
    }
    let merge = |mut extra: BTreeMap<usize, OutlineLineType>| {
        extra.extend(rows.iter().copied());
        extra.into_iter().collect()
    };
    let mut expanded = semantic.clone();
    for (&line, &kind) in &nearby {
        if expanded.len() == LIMIT {
            break;
        }
        expanded.insert(line, kind);
    }
    // For a second question, share the extra space among call sites.
    // Favor later decisions while keeping some room for setup.
    let richer = if windows.is_empty() {
        None
    } else {
        let mut rich = expanded.clone();
        'fill: for distance in 1..=24 {
            for &(line, first, last) in &windows {
                for n in [line + distance, line.saturating_sub(distance)] {
                    if rich.len() >= 2 * LIMIT {
                        break 'fill;
                    }
                    if n >= first && n <= last && n + 8 >= line && !visible(n) && short(n) {
                        rich.insert(n, OutlineLineType::NestedContext);
                    }
                }
            }
        }
        (rich.len() > expanded.len()).then_some(rich)
    };
    let different = !expanded.keys().eq(nearby.keys());
    let compact = different && !semantic.is_empty() && semantic.len() < expanded.len();
    // Keep the ordinary call-site window inside a callback. Enclosing
    // context alone can omit validation next to the call in a long body.
    let enriched = !supplemental.is_empty() || direct.is_some();
    let framed = if !enriched && later.is_empty() {
        None
    } else {
        // Later reads alone must not demote the normal detailed window.
        let mut path = if enriched {
            direct.unwrap_or_else(|| expanded.clone())
        } else {
            richer.clone().unwrap_or_else(|| expanded.clone())
        };
        if inline_callback || windows.len() > 1 {
            path.extend(expanded.iter().map(|(&k, &v)| (k, v)));
        }
        supplemental.retain(|line| !path.contains_key(line));
        if path.len() + supplemental.len() <= 128 {
            path.extend(
                supplemental
                    .into_iter()
                    .map(|n| (n, OutlineLineType::NestedContext)),
            );
        }
        // Budget whole statements independently. Already visible lines
        // cost no additional space and a large group cannot erase a short use.
        for group in later {
            let extra: Vec<_> = group
                .filter(|n| !visible(*n) && !path.contains_key(n))
                .collect();
            if path.len() + extra.len() <= 128 {
                path.extend(
                    extra
                        .into_iter()
                        .map(|n| (n, OutlineLineType::NestedContext)),
                );
            }
        }
        Some(merge(path))
    };
    [
        framed,
        richer.map(merge),
        different.then(|| merge(expanded)),
        (!nearby.is_empty()).then(|| merge(nearby)),
        compact.then(|| merge(semantic)),
    ]
}

pub(in crate::search) type Conditions =
    std::collections::HashMap<std::path::PathBuf, std::collections::HashMap<usize, Vec<usize>>>;

// A parser can return a single statement even when the next line explains it.
// Keep adjacent test-filtered rows from the original parse for that case.
#[derive(Default)]
pub(in crate::search) struct CallSites {
    pub(in crate::search) calls: HashSet<usize>,
    pub(in crate::search) source_bytes: usize,
    pub(in crate::search) macro_rows: usize,
    pub(in crate::search) owners: owners::Rows,
    // Preserve one source line per constraint even in a compact call window.
    pub(in crate::search) conditions: std::collections::HashMap<usize, Vec<usize>>,
    // First context row for a method name that starts below its receiver.
    starts: std::collections::HashMap<usize, usize>,
    neighbors: std::collections::HashMap<usize, String>,
}

/// Explicit receiver spelling, optionally made up of several dotted components.
/// Resolve the method with the same syntax check used by ordinary caller search.
pub(in crate::search) fn dotted_caller(query: &str) -> Option<(&str, &str)> {
    let subject = query.trim().strip_prefix("caller:")?;
    let (_, name) = subject.rsplit_once('.')?;
    if query.len() > 512
        || !subject.split('.').all(|part| {
            part.starts_with(|c: char| c == '_' || c.is_alphabetic())
                && part.chars().all(|c| c == '_' || c.is_alphanumeric())
        })
        || super::super::definitions::usage_subject(&format!("caller:{name}")).is_none()
    {
        return None;
    }
    Some((subject, name))
}

/// Walk the actual syntax tokens backwards, skipping comments. A chain
/// can span several nested member nodes. Stay within the candidate window.
fn previous_token(mut node: Node, floor: usize) -> Option<Node> {
    loop {
        while node.prev_sibling().is_none() {
            node = node.parent()?;
            if node.start_position().row < floor {
                return None;
            }
        }
        node = node.prev_sibling()?;
        while !node.is_extra() && node.child_count() > 0 {
            node = node.child(node.child_count() - 1)?;
        }
        if node.start_position().row < floor || node.is_error() || node.is_missing() {
            return None;
        }
        if !node.is_extra() {
            return Some(node);
        }
    }
}

fn receiver_start(mut node: Node, lines: &[&str], receiver: &str) -> Option<(usize, usize)> {
    let spelling = |n: Node| {
        let from = n.start_position();
        let to = n.end_position();
        if from.row != to.row {
            return None;
        }
        lines.get(from.row)?.get(from.column..to.column)
    };
    // An unterminated string can leave an apparent call immediately after
    // an error node. Discard that recovery without rejecting the whole file.
    let row = node.start_position().row;
    for ancestor in std::iter::successors(Some(node), |n| n.parent()) {
        if ancestor.start_position().row != row {
            break;
        }
        if ancestor.is_error()
            || ancestor
                .prev_sibling()
                .is_some_and(|n| n.is_error() && n.end_position().row == row)
        {
            return None;
        }
    }
    let floor = row.saturating_sub(receivers::BREAKS);
    let mut parts = receiver.rsplit('.');
    while let Some(part) = parts.next() {
        let mut separator = previous_token(node, floor)?;
        if separator.kind() == "template"
            && separator
                .parent()
                .is_some_and(|p| p.kind() == "dependent_name")
        {
            separator = previous_token(separator, floor)?;
        }
        if !receivers::separator(separator, spelling(separator)) {
            return None;
        }
        let mut owner = previous_token(separator, floor)?;
        if spelling(owner) == Some("?")
            || (matches!(spelling(owner), Some("!" | "!!"))
                && owner.parent().is_some_and(|n| {
                    matches!(
                        n.kind(),
                        "non_null_expression" | "postfix_unary_expression" | "postfix_expression"
                    )
                }))
        {
            owner = previous_token(owner, floor)?;
        }
        if !receivers::literal_receiver(owner) {
            return None;
        }
        let word = spelling(owner)?;
        let word = if *owner.language() == tree_sitter_rust::LANGUAGE.into() {
            word.strip_prefix("r#").unwrap_or(word)
        } else {
            word
        };
        if owner.kind() == "alias" {
            // Elixir represents an entire module path as one alias token.
            let mut names = word.rsplit('.');
            if names.next()? != part {
                return None;
            }
            for name in names {
                let Some(expected) = parts.next() else {
                    break;
                };
                if name != expected {
                    return None;
                }
            }
        } else if word != part {
            return None;
        }
        // Skip the PHP sigil only after validating the literal variable
        // name, so that Config::$log retains its scope qualifier.
        node = owner
            .parent()
            .filter(|p| p.kind() == "variable_name")
            .unwrap_or(owner);
    }
    let start = node.start_position().row;
    // Decline distant or enormous continuations rather than suggesting an
    // exact receiver when the source needed to inspect it would not fit.
    lines
        .get(start..row)?
        .iter()
        .all(|s| s.len() <= 512)
        .then_some((start + 1, node.start_byte()))
}

impl CallSites {
    pub(in crate::search) fn witnesses(&mut self, call: usize, rows: &[usize], lines: &[&str]) {
        for &row in rows {
            if let Some(line) = lines.get(row - 1) {
                self.neighbors
                    .entry(row)
                    .or_insert_with(|| line.to_string());
            }
        }
        self.conditions.insert(call, rows.to_vec());
    }

    pub(in crate::search) fn restrict(&self, hits: &mut Vec<SearchResult>) {
        hits.retain_mut(|hit| {
            let rows: Vec<_> = matched_lines(hit)
                .into_iter()
                .filter(|n| self.calls.contains(n))
                .map(|n| n - hit.lines.0)
                .collect();
            if rows.is_empty() {
                return false;
            }
            hit.matched_lines = Some(rows);
            true
        });
    }

    pub(in crate::search) fn collect(
        &mut self,
        root: Node,
        lines: &[&str],
        matches: &HashSet<usize>,
        name: &str,
    ) {
        let (receiver, name) = name
            .rsplit_once('.')
            .map_or((None, name), |(receiver, method)| (Some(receiver), method));
        for &n in matches {
            let Some(i) = n.checked_sub(1) else { continue };
            if lines.get(i).is_some_and(|s| {
                let is_call = |id| call_of(id).is_some() || member_tokens(id);
                let Some(receiver) = receiver else {
                    return identifiers(root, s, i, name).any(is_call);
                };
                let mut ambiguous = false;
                let mut calls = identifier_nodes(root, s, i, name, true).filter_map(|id| {
                    let (start, byte) = receiver_start(id, lines, receiver)?;
                    if let Some(call) = call_of(id).or_else(|| receivers::invocation(id)) {
                        // A separator before the callee can belong to an
                        // unrelated expression (PHP concatenation, a Swift
                        // conditional, or a global scope operator).
                        return (call.start_byte() <= byte
                            && receivers::executed_form(call, lines))
                        .then(|| (start, owners::identify(call, lines)));
                    }
                    if macro_member(id) {
                        ambiguous = true;
                        if in_expansion(id) && start == n {
                            return Some((start, None));
                        }
                    }
                    None
                });
                if let Some((mut start, mut owner)) = calls.next() {
                    // Preserve the earliest required receiver even on rows
                    // that combine several calls or conflicting scopes.
                    for (lo, other) in calls {
                        start = start.min(lo);
                        if owner != other {
                            owner = None;
                        }
                    }
                    if start < n {
                        // Context belongs outside the full receiver span.
                        // A receiver on the previous line is itself evidence.
                        let lo = (start.saturating_sub(3).max(1)..start)
                            .rev()
                            .find(|&r| !lines[r - 1].trim().is_empty())
                            .filter(|&r| lines[r - 1..start - 1].iter().all(|s| s.len() <= 256))
                            .unwrap_or(start);
                        self.starts.insert(n, lo);
                        for row in lo..n {
                            self.neighbors
                                .entry(row)
                                .or_insert_with(|| lines[row - 1].to_string());
                        }
                    }
                    self.owners.insert(n, owner);
                    true
                } else {
                    self.macro_rows += usize::from(ambiguous);
                    false
                }
            }) {
                self.calls.insert(n);
            }
        }
        // Above this limit use context within the original block only.
        // The choice must be independent of hash iteration order.
        if self.calls.len() <= 256 {
            for &n in &self.calls {
                for row in [n - 1, n + 1] {
                    if let Some(text) = row.checked_sub(1).and_then(|i| lines.get(i)) {
                        if !text.trim().is_empty() && text.len() <= 256 {
                            self.neighbors
                                .entry(row)
                                .or_insert_with(|| text.to_string());
                        }
                    }
                }
            }
        }
    }
}

// Outlines can expand a one-line hit to its surrounding function. Reserve
// space per result unless even the original source fits on this page.
pub(in crate::search) fn crowded(
    hits: &[SearchResult],
    cap: usize,
    source_bytes: Option<usize>,
) -> bool {
    let bytes = cap.saturating_mul(2);
    source_bytes.is_none_or(|size| size > bytes)
        && (hits.len() > cap / 250 || hits.iter().map(|h| h.code.len()).sum::<usize>() > bytes)
}

pub(in crate::search) const CALL_WINDOW: &str = "call_window";

pub(in crate::search) fn windows(
    hits: &mut Vec<SearchResult>,
    active: &std::collections::HashMap<std::path::PathBuf, CallSites>,
    name: &str,
) -> bool {
    // Nested AST hits can overlap or refer to exactly the same call.
    // Select rows by coordinate, then put excerpts back in relevance order.
    let mut rows = std::collections::BTreeMap::new();
    for (rank, hit) in hits.iter().enumerate() {
        let Some(sites) = active.get(Path::new(&hit.file)) else {
            return false;
        };
        let start = hit.lines.0;
        let source = hit.code.lines().collect::<Vec<_>>();
        // A syntax node can end at column zero on the next line. Its
        // inclusive range then spans one more row than str::lines emits.
        // Leave that row out of the block: only the verified file snapshot
        // can supply its text. Every call below still has to resolve.
        let after = start + source.len();
        if after != hit.lines.1 + 1 && !(after == hit.lines.1 && hit.code.ends_with('\n')) {
            return false;
        }
        let mut found = false;
        for n in matched_lines(hit) {
            if !sites.calls.contains(&n) {
                continue;
            }
            let Some(i) = n.checked_sub(start) else {
                return false;
            };
            if !source.get(i).is_some_and(|s| s.contains(name)) {
                return false;
            }
            found = true;
            for &row in sites.conditions.get(&n).into_iter().flatten() {
                if let Some(text) = sites.neighbors.get(&row) {
                    rows.entry((hit.file.as_str(), row)).or_insert((
                        rank,
                        text.as_str(),
                        sites.calls.contains(&row),
                    ));
                }
            }
            let lo = (i.saturating_sub(3)..i)
                .rev()
                .find(|&k| !source[k].trim().is_empty())
                .map_or(n - 1, |k| start + k);
            let lo = lo.min(sites.starts.get(&n).copied().unwrap_or(n));
            let hi = (i + 1..source.len().min(i + 4))
                .find(|&k| !source[k].trim().is_empty())
                .map_or(n + 1, |k| start + k);
            for row in lo..=hi {
                let text = row
                    .checked_sub(start)
                    .and_then(|j| source.get(j).copied())
                    .or_else(|| sites.neighbors.get(&row).map(String::as_str));
                if let Some(text) = text {
                    if (row == lo || row == hi) && text.trim().is_empty() {
                        continue;
                    }
                    rows.entry((hit.file.as_str(), row)).or_insert((
                        rank,
                        text,
                        sites.calls.contains(&row),
                    ));
                }
            }
        }
        if !found {
            return false;
        }
    }
    let mut out: Vec<SearchResult> = Vec::new();
    for ((file, row), (rank, text, matched)) in rows {
        if let Some(last) = out
            .last_mut()
            .filter(|h| h.file == file && h.lines.1 + 1 == row)
        {
            last.code.push('\n');
            last.code.push_str(text);
            last.lines.1 = row;
            last.rank = last.rank.min(Some(rank));
            if matched {
                last.matched_lines
                    .get_or_insert_with(Default::default)
                    .extend([row - last.lines.0]);
            }
        } else {
            out.push(SearchResult {
                file: file.to_string(),
                lines: (row, row),
                code: text.to_string(),
                node_type: CALL_WINDOW.to_owned(),
                matched_lines: Some(matched.then_some(0).into_iter().collect()),
                rank: Some(rank),
                ..Default::default()
            });
        }
    }
    out.sort_by_key(|h| h.rank);
    for (i, hit) in out.iter_mut().enumerate() {
        hit.rank = Some(i + 1);
    }
    *hits = out;
    true
}

#[cfg(test)]
mod caller_rows {
    use super::*;
    use std::{collections::HashMap, path::PathBuf};

    fn window(source: &str, last: usize, n: usize) -> Option<Vec<SearchResult>> {
        let file = PathBuf::from("queue.js");
        let mut hits = vec![SearchResult {
            file: file.to_str().unwrap().to_owned(),
            lines: (7, last),
            matched_lines: Some(vec![n - 7]),
            code: source.to_owned(),
            ..Default::default()
        }];
        let sites = CallSites {
            calls: HashSet::from([n]),
            neighbors: HashMap::from([(8, "finish();".to_owned())]),
            ..Default::default()
        };
        windows(&mut hits, &HashMap::from([(file, sites)]), "relay").then_some(hits)
    }

    #[test]
    fn terminal_newline_does_not_disable_other_caller_windows() {
        for eol in ["\n", "\r\n"] {
            let source = format!("socket.relay();{eol}");
            let out = window(&source, 8, 7).unwrap();
            assert_eq!(out.len(), 1);
            assert_eq!(out[0].lines, (7, 8));
            assert_eq!(out[0].code, "socket.relay();\nfinish();");
            assert_eq!(out[0].matched_lines, Some(vec![0]));
            assert!(window(&source, 8, 8).is_none());
            assert!(window(&source, 9, 7).is_none());
        }
        assert!(window("socket.relay();", 8, 7).is_none());
        assert!(window("socket.relay();", 7, 7).is_some());
    }

    #[test]
    fn member_tokens_are_evidence_only_in_direct_macro_expansions() {
        let text = r#"macro_rules! generate {
    (obj.relay(0)) => {{
        obj.relay(1);
        $( $obj.relay(2); )*
        stringify!(obj.relay(3));
        #[doc = obj.relay(4)]
        macro_rules! inner { (obj.relay(5)) => {true}; }
        // obj.relay(6)
        let sample = "obj.relay(7)";
        obj.relay /* note */ (8);
    }}
}
fn run() { sink!(obj.relay(9)); }
"#;
        let src = OutlineSource::new("example.rs", text);
        let root = src.tree.as_ref().unwrap().root_node();
        let mut sites = CallSites::default();
        sites.collect(root, &src.lines, &(1..=src.lines.len()).collect(), "relay");
        assert_eq!(sites.calls, HashSet::from([3, 4, 10]));
        // A macro spelling cannot supply a resolved call expression.
        assert!(find_call(root, src.lines[2], 2, "relay").is_none());
    }
}
