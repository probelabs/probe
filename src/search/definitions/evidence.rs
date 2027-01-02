//! Query-local evidence from named definitions in the filtered shortlist.
//! No persistent vocabulary, call-frequency bonus, or speculative global links.
use super::{related, support, term, words, Candidate, Intent};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use tree_sitter::Node;

pub(super) fn owner(mut node: Node<'_>, src: &str) -> (String, (usize, usize), bool) {
    let definition = node.kind() == "function_definition";
    if let Some(receiver) = node
        .child_by_field_name("receiver")
        .and_then(|r| r.named_child(0))
        .and_then(|r| r.child_by_field_name("type"))
    {
        return (
            support::text(receiver, src)
                .trim_start_matches('*')
                .to_owned(),
            support::range(receiver),
            false,
        );
    }
    while let Some(parent) = node.parent() {
        // A C++ member cannot be defined directly inside another method.
        // Macros and inactive preprocessor branches can cause the parser
        // to nest complete methods inside a damaged one.
        if definition
            && parent.kind() == "function_definition"
            && parent.has_error()
            && std::iter::successors(parent.parent(), |p| p.parent())
                .any(|p| p.kind() == "class_specifier")
        {
            node = parent;
            continue;
        }
        if let Some(enclosing) = super::function_name(parent) {
            return (
                support::text(enclosing, src).to_owned(),
                support::range(parent),
                true,
            );
        }
        let key = match parent.kind() {
            "impl_item" => "type",
            "class_definition"
            | "class_declaration"
            | "class"
            | "interface_declaration"
            | "struct_declaration"
            | "class_specifier"
            | "struct_specifier"
            | "trait_item"
            | "mod_item"
            | "module"
            | "namespace_definition" => "name",
            _ => {
                node = parent;
                continue;
            }
        };
        if let Some(name) = parent.child_by_field_name(key) {
            return (
                support::text(name, src).to_owned(),
                support::range(parent),
                matches!(parent.kind(), "mod_item" | "namespace_definition"),
            );
        }
        node = parent;
    }
    Default::default()
}

fn tokens(s: &str) -> Vec<String> {
    let mut out = vec![];
    words(s, |w| {
        if w.len() > 1 {
            out.push(term(w))
        }
    });
    out
}

#[path = "vocabulary.rs"]
mod vocabulary;

pub(super) fn enrich(docs: &mut [Candidate], intent: &Intent, roots: &[PathBuf], filenames: bool) {
    if intent.identifier.is_some() {
        return;
    }
    let vocab = vocabulary::learn(docs, intent);
    let mut names = HashMap::new();
    for d in docs.iter().filter(|d| d.eligible) {
        *names.entry(d.name.clone()).or_insert(0) += 1;
    }
    for doc in docs.iter_mut().filter(|d| d.eligible) {
        let mut name = tokens(&doc.name);
        // Conventional compact string and memory operations in C-family
        // APIs often have no word boundaries (e.g. memcpy, strncmp).
        if intent.question {
            for idx in 0..name.len() {
                let part = &name[idx];
                let Some((prefix, op)) = ["str", "wcs", "mem"]
                    .iter()
                    .find_map(|p| part.strip_prefix(p).map(|op| (*p, op)))
                else {
                    continue;
                };
                let operation = match op.trim_start_matches('n') {
                    "cat" => "append",
                    "cpy" => "copy",
                    "cmp" => "compare",
                    "len" => "length",
                    "chr" => "character",
                    "dup" => "duplicate",
                    "set" => "set",
                    "move" => "move",
                    _ => continue,
                };
                for concept in [if prefix == "mem" { "memory" } else { "string" }, operation] {
                    let key = term(concept);
                    if let Some(i) = intent
                        .terms
                        .iter()
                        .position(|q| *q == key)
                        .or_else(|| intent.related.get(&key).copied())
                    {
                        if !name.contains(&key) {
                            doc.name_hits += 0.85;
                            doc.frequency[i] += 4.;
                            name.push(key);
                        }
                    }
                }
            }
        }
        if intent.question {
            vocabulary::compact_name(doc, intent);
            // A version suffix often shares a token with the API name.
            // Require a second match before accepting a shortened name.
            if doc.frequency.iter().any(|&tf| tf > 0.) {
                for part in &name {
                    let prefix = part.trim_end_matches(|ch: char| ch.is_ascii_digit());
                    if part == prefix || prefix.len() < 3 {
                        continue;
                    }
                    if let Some(i) = intent.terms.iter().position(|t| {
                        t.len() >= 3
                            && (prefix == t || prefix.strip_suffix('v') == Some(t.as_str()))
                    }) {
                        if !name.contains(&intent.terms[i])
                            && doc
                                .frequency
                                .iter()
                                .enumerate()
                                .any(|(j, tf)| i != j && *tf > 0.)
                        {
                            doc.name_hits += 1.;
                            doc.frequency[i] += 4.;
                        }
                    }
                }
            }
            // Some languages and projects join words without a case change.
            // Only split when BOTH components independently occur in the query.
            words(&doc.name, |raw| {
                let raw = raw.to_lowercase();
                if !(6..=64).contains(&raw.len()) || !raw.is_ascii() {
                    return;
                }
                for split in 3..=raw.len() - 3 {
                    let (left, right) = raw.split_at(split);
                    let Some(i) = intent.terms.iter().position(|t| t == left) else {
                        continue;
                    };
                    let Some(j) = intent.terms.iter().position(|t| t == right) else {
                        continue;
                    };
                    if i == j {
                        continue;
                    }
                    for k in [i, j] {
                        if !name.contains(&intent.terms[k]) {
                            doc.name_hits += 0.75;
                            doc.frequency[k] += 3.;
                        }
                    }
                    break;
                }
                // Compact APIs sometimes reverse a compound, such as
                // mapbit vs bitmap. Require the exact compound in the doc
                // and independent support for one component in the query.
                if raw.len() <= 24 && doc.doc_hits >= 2 {
                    for (i, t) in intent.terms.iter().enumerate() {
                        if t.len() != raw.len() || doc.doc_mask & (1 << i) == 0 || *t == raw {
                            continue;
                        }
                        if (3..=raw.len() - 3).any(|p| {
                            let (a, b) = raw.split_at(p);
                            t.starts_with(b)
                                && t.ends_with(a)
                                && [a, b].iter().any(|v| {
                                    intent.terms.iter().any(|q| q == v)
                                        || intent.related.contains_key(*v)
                                })
                        }) {
                            doc.name_hits += 1.;
                            doc.frequency[i] += 6.;
                            doc.scope_score += 2.;
                        }
                    }
                }
            });
            // A concise statement of purpose is especially valuable when
            // the operation has a short or opaque implementation name.
            if doc.doc_hits >= 2 {
                let summary = doc
                    .doc
                    .lines()
                    .map(|s| s.trim_matches(|c: char| !c.is_alphanumeric()))
                    .find(|s| !s.is_empty())
                    .unwrap_or("");
                let intro = tokens(summary);
                let count = intent.terms.iter().filter(|t| intro.contains(t)).count();
                if count >= 2
                    && intro
                        .iter()
                        .any(|t| intent.terms.contains(t) && !name.contains(t))
                {
                    doc.scope_score += count.min(3) as f64 * 0.8;
                }
            }
        }
        let overloaded = names[&doc.name] > 1;
        let owner = tokens(&doc.owner);
        let mut module = Vec::new();
        if filenames && (overloaded || intent.question) {
            if let Some(stem) = doc.path.file_stem().and_then(|s| s.to_str()) {
                module.extend(tokens(stem));
            }
            if let Some(parent) = roots
                .iter()
                .filter_map(|root| doc.path.strip_prefix(root).ok())
                .max_by_key(|relative| relative.as_os_str().len())
                .and_then(Path::parent)
                .and_then(Path::file_name)
                .and_then(|s| s.to_str())
            {
                module.extend(tokens(parent));
            }
        }
        if intent.question {
            // Give inflected operations the same weight as a leading verb in
            // a short query, even when a subject precedes them in prose.
            let matches_action = name.iter().position(|part| {
                intent.actions.contains(part)
                    || intent
                        .related
                        .get(part)
                        .is_some_and(|&i| intent.actions.contains(&intent.terms[i]))
            });
            if let Some(position) = matches_action {
                doc.scope_score += if position == 0 { 4. } else { 2.5 };
            }
            // An initial noun phrase can distinguish sibling operations.
            if doc.doc_hits < 2
                && name.windows(2).any(|pair| {
                    pair[0] == intent.terms[0]
                        && (intent.terms.get(1) == Some(&pair[1])
                            || intent.related.get(&pair[1]) == Some(&1))
                })
            {
                doc.scope_score += 3.;
            }
            // Compact technical names can invert the prose word order, e.g.
            // "integer parsing" and parseInt. Only count adjacent concepts.
            let positions: Vec<_> = name
                .iter()
                .map(|part| {
                    intent
                        .terms
                        .iter()
                        .position(|q| q == part)
                        .or_else(|| intent.related.get(part).copied())
                })
                .collect();
            if positions
                .windows(2)
                .any(|w| matches!(w, [Some(a), Some(b)] if *a == *b+1))
            {
                doc.scope_score += 1.8;
            }
            if doc.name_hits >= 2.
                && doc.name_len == 2
                && doc.pairs > 0
                && doc.doc_hits == 0
                && doc.lines.1 - doc.lines.0 < super::FULL_LINES
            {
                doc.scope_score += 1.;
            }
            // An extra qualifier in a method name can be decisive when
            // the question mentions a key, mode, or range explicitly.
            if doc.name_hits >= 3. && doc.pairs >= 1 && doc.name_hits >= doc.name_len as f64 - 1. {
                doc.scope_score += 1.;
            }
            // A conventional abbreviation in the name is stronger than a
            // mention of the expanded term in documentation.
            for part in &name {
                if matches!(part.as_str(), "int" | "str" | "len" | "up" | "down")
                    && intent
                        .related
                        .get(part)
                        .is_some_and(|&i| intent.terms[i] != *part)
                {
                    doc.scope_score += 2.;
                }
            }
        }
        for (i, t) in intent.terms.iter().enumerate() {
            let compound = name.windows(2).any(|w| w.concat() == *t);
            // Inference fills gaps only. A term found in the body already
            // contributed lexical evidence and must not earn a second vote.
            let learned = doc.frequency[i] == 0.
                && doc.name_hits >= 1.
                && name.iter().any(|w| vocab.get(w) == Some(&i));
            if !name.contains(t) && (compound || learned) {
                let weight = if compound {
                    0.85
                } else if intent.question {
                    0.35
                } else {
                    0.55
                };
                doc.name_hits += weight;
                doc.frequency[i] += 4. * weight;
            }
            if !name.contains(t) && (overloaded || intent.question) {
                if owner.contains(t) {
                    doc.scope_score += if overloaded { 1.6 } else { 1.25 };
                    doc.scope_hits += usize::from(doc.frequency[i] == 0.);
                } else if module.contains(t) {
                    // Paths can corroborate a question but cannot create a match.
                    doc.scope_score += if intent.question { 1.2 } else { 0.35 };
                    doc.scope_hits += usize::from(doc.frequency[i] == 0.);
                }
            }
        }
    }
}

// A dispatcher can be the only place that explains *both* requested
// cases. Look for independent predicates matched by the question, not
// repeated mentions of an argument in a generic if/else chain.
pub(super) fn distinguishes_cases(body: Node, src: &str, intent: &Intent) -> bool {
    let mut nodes = vec![body];
    let mut masks = Vec::new();
    let mut cursor = body.walk();
    while let Some(node) = nodes.pop() {
        if node != body
            && (super::function_name(node).is_some()
                || matches!(
                    node.kind(),
                    "arrow_function" | "lambda" | "closure_expression"
                ))
        {
            continue;
        }
        if let Some(cond) = node.child_by_field_name("condition").filter(|_| {
            matches!(
                node.kind(),
                "if_statement" | "if_expression" | "elif_clause"
            )
        }) {
            let mut tests = vec![cond];
            let mut mask = 0;
            while let Some(test) = tests.pop() {
                let callable = test.child_by_field_name("function").or_else(|| {
                    matches!(test.kind(), "method_invocation")
                        .then(|| test.child_by_field_name("name"))
                        .flatten()
                });
                if let Some(callable) = callable {
                    let name = callable
                        .child_by_field_name("property")
                        .or_else(|| callable.child_by_field_name("field"))
                        .or_else(|| callable.child_by_field_name("attribute"))
                        .unwrap_or(callable);
                    mask |= super::term_mask(support::text(name, src), &intent.terms);
                } else {
                    tests.extend(test.named_children(&mut cursor));
                }
            }
            if mask != 0 {
                if masks
                    .iter()
                    .any(|&other: &u16| mask & !other != 0 && other & !mask != 0)
                {
                    return true;
                }
                masks.push(mask);
            }
        }
        nodes.extend(node.named_children(&mut cursor));
    }
    false
}

// A nested Rust use can override a local or imported declaration.
// Check parsed declarations, since documentation and string literals
// often contain the word "use" without changing any binding.
pub(super) fn local_import(path: &Path, node: Node, src: &str) -> bool {
    if path.extension().is_none_or(|e| e != "rs") || !support::text(node, src).contains("use") {
        return false;
    }
    let mut cursor = node.walk();
    let mut nodes = vec![node];
    while let Some(item) = nodes.pop() {
        if item.kind() == "use_declaration" {
            return true;
        }
        nodes.extend(item.named_children(&mut cursor));
    }
    false
}

pub(super) fn linkable(caller: &Candidate) -> bool {
    caller.linkable && !caller.ambiguous
}

// A caller can explain a condition missing from a function (e.g. rejection
// when a check fails). Keep the strongest such edge, never the most repeated.
pub(super) fn connect(docs: &mut [Candidate], allowed: &HashSet<PathBuf>, intent: &Intent) {
    if intent.identifier.is_some() || docs.len() < 2 {
        return;
    }
    let mut by_name = HashMap::new();
    for (i, d) in docs.iter().enumerate() {
        let key = (d.path.as_path(), d.owner.as_str(), d.name.as_str());
        by_name
            .entry(key)
            .and_modify(|idx| *idx = None)
            .or_insert((!d.ambiguous).then_some(i));
    }
    let mut imports = HashMap::new();
    let mut edges = vec![None; docs.len()];
    let mut delegates = vec![0f64; docs.len()];
    let top = docs[0].score;
    let mut docs_connected = vec![vec![]; docs.len()];
    // Keep stable coordinates across the subsequent lexical sort. Limit this
    // auxiliary graph independently of the total number of matched declarations.
    let mut links = vec![Vec::new(); docs.len().min(48)];
    for (i, caller) in docs.iter().enumerate().take(48) {
        if caller.test || caller.calls.is_empty() || caller.score <= 0. {
            continue;
        }
        let path = caller.path.as_path();
        let mut steps = Vec::new();
        let collect = !intent.forced && linkable(caller);
        for (site, (name, member, offset)) in caller.calls.iter().enumerate() {
            let owner = if *member || caller.implicit_receiver() {
                caller.owner.as_str()
            } else {
                ""
            };
            let own = (path, owner, name.as_str());
            let mut target = by_name.get(&own).copied().flatten();
            if !member && !by_name.contains_key(&own) {
                let local = (path, "", name.as_str());
                target = by_name.get(&local).copied().flatten();
                if !by_name.contains_key(&local) {
                    let bindings = imports
                        .entry(path)
                        .or_insert_with(|| related::imports(path, allowed));
                    if let Some(binding) = bindings.iter().find(|b| b.local == *name) {
                        target = by_name
                            .get(&(binding.file.as_path(), "", binding.symbol.as_str()))
                            .copied()
                            .flatten();
                    }
                }
            }
            let Some(j) = target else { continue };
            let callee = &docs[j];
            if i == j || callee.test {
                continue;
            }
            // The relevance rules below also consider callback mentions. The
            // collective ranker uses only strict invocations, never callbacks.
            if collect
                && (intent.question || caller.path != callee.path)
                && callee.linkable
                && links[i].len() < 8
                && invocation(caller, callee, site, *member)
            {
                links[i].push((callee.path.clone(), callee.lines.0, *offset));
            }
            // A small orchestrator can be the only place that explains
            // how the two strongest candidate operations work together.
            if intent.question
                && caller.score >= top * 0.5
                && caller.name_hits > 0.
                && caller.lines.1 - caller.lines.0 < 24
                && caller.calls.len() <= 4
                && j < 3
                && callee.score >= top * 0.75
                && caller.path == callee.path
                && callee.lines.1 - callee.lines.0 < 40
                && !steps.contains(&j)
            {
                steps.push(j);
            }
            // Prefer a policy that calls a specialized operation and
            // has an equally strong name match.
            if intent.question
                && caller.path == callee.path
                && caller.owner == callee.owner
                && caller.name_hits >= 2.
                && caller.score >= top * 0.8
                && j < 3
                && callee.name_hits >= 1.
                && caller.lines.1 - caller.lines.0 < 80
                && caller.calls.len() <= 8
                && (caller.calls.len() <= 4
                    || caller.frequency.iter().filter(|v| **v > 0.).count() >= 4)
            {
                delegates[i] = delegates[i].max(callee.score * 0.2);
            }
            if callee.name_hits < 1. {
                continue;
            }
            let extra = caller
                .frequency
                .iter()
                .zip(&callee.frequency)
                .filter(|(a, b)| **a > 0. && **b == 0.)
                .count()
                .min(2);
            // A short, high-scoring caller that also covers the callee's
            // subject can answer both parts of a question in one result.
            let shared = intent.question
                && caller.name_hits >= 1.
                && caller.score >= callee.score * 0.8
                && caller.lines.1 - caller.lines.0 < 24
                && callee.lines.1 - callee.lines.0 < 12
                && caller
                    .frequency
                    .iter()
                    .zip(&callee.frequency)
                    .filter(|(a, b)| **a > 0. && **b > 0.)
                    .count()
                    >= 2;
            if shared {
                // Prefer the enclosing policy to its fallback. Repeated calls do not stack.
                delegates[i] = delegates[i].max(callee.score * if extra > 0 { 0.18 } else { 0.1 });
            }
            // The enclosing policy may add ordering/guards without adding
            // vocabulary (e.g. both functions describe the same fallback).
            if shared
                && i < 3
                && j < 3
                && caller.score >= callee.score * 0.85
                && caller.lines.1 - caller.lines.0 > callee.lines.1 - callee.lines.0
                && caller.code.lines().any(|line| {
                    line.trim_start().starts_with("match ") || line.trim_start().starts_with("if ")
                })
            {
                delegates[i] = delegates[i].max(callee.score * 0.20);
            }
            if extra == 0 && !intent.question {
                continue;
            }
            let lines = match decision_lines(caller, callee, intent, *offset) {
                Some(lines) => lines,
                // Both implementations are strong matches, but one only
                // implements a piece of the overall policy. Show the small
                // caller once instead of an unrelated alternative signature.
                None if shared
                    && caller.code.len() < 1500
                    && caller.score >= callee.score * 0.85
                    && (extra > 0 || caller.path != callee.path) =>
                {
                    vec![]
                }
                None => continue,
            };
            let weight = (if shared { 0 } else { extra }) as f64
                * if caller.lines.1 - caller.lines.0 < 20 {
                    0.95
                } else {
                    0.45
                };
            if edges[j].as_ref().is_none_or(|(old, _, _, _)| weight > *old) {
                edges[j] = Some((weight, caller.path.clone(), caller.lines.0, lines));
            }
        }
        if steps.len() == 2 {
            delegates[i] = delegates[i].max(top * 0.5);
            docs_connected[i] = steps.into_iter().map(|j| docs[j].lines.0).collect();
        }
    }
    for (doc, sites) in docs.iter_mut().zip(links) {
        doc.links = sites;
    }
    for (((doc, edge), steps), bonus) in docs
        .iter_mut()
        .zip(edges)
        .zip(docs_connected)
        .zip(delegates)
    {
        doc.steps = steps;
        doc.score += bonus;
        if let Some((weight, caller, line, lines)) = edge {
            doc.score += weight;
            doc.caller = Some((caller, line, lines));
        }
    }
}

// The target has already been looked up by file, owner and declaration
// name, using the import's original symbol in the cross-file case.
pub(super) fn invocation(
    caller: &Candidate,
    callee: &Candidate,
    site: usize,
    member: bool,
) -> bool {
    if caller.path == callee.path {
        return caller.direct.binary_search(&site).is_ok()
            && (!member || !caller.owner.is_empty())
            && caller.can_call(callee, member);
    }
    // Cross-file candidates here come from explicit free-function imports.
    // Keep that invariant local even if member resolution grows upstream.
    if member || !callee.owner.is_empty() {
        return false;
    }
    match caller.path.extension().and_then(|e| e.to_str()) {
        Some("py") => caller.imported.binary_search(&site).is_ok(),
        Some("js" | "ts" | "jsx" | "tsx") => {
            // Separate exports, re-exports and defaults need the full resolver.
            caller.imported.binary_search(&site).is_ok() && callee.named_export
        }
        Some("rs") => caller.direct.binary_search(&site).is_ok() && !caller.lexical_owner,
        _ => false,
    }
}

// Only a nearby guard or failure path with a missing query term contributes
// caller evidence. Keep the exact line offsets for the outline renderer.
fn decision_lines(
    caller: &Candidate,
    callee: &Candidate,
    intent: &Intent,
    i: usize,
) -> Option<Vec<usize>> {
    let lines: Vec<_> = caller.code.lines().collect();
    let line = lines.get(i)?;
    // Include the upstream arithmetic when a caller transforms a
    // queried parameter and then passes it into the selected operation.
    if intent.question {
        let args = line.split_once('(').map_or(*line, |(_, args)| args);
        let parts = tokens(args);
        for (j, previous) in lines.iter().enumerate().take(i).rev().take(10) {
            if previous.contains('=')
                && previous.contains(['*', '/', '+', '-'])
                && !previous.trim_start().starts_with(['#', '/'])
                && tokens(previous)
                    .iter()
                    .any(|t| parts.contains(t) && intent.terms.contains(t))
            {
                return Some(vec![0, j, i]);
            }
        }
    }
    for (j, near) in lines.iter().enumerate().skip(i).take(3) {
        if near.trim_start().starts_with("//") || near.trim_start().starts_with('#') {
            continue;
        }
        let mut adds = false;
        words(near, |w| {
            let t = term(w);
            adds |= intent
                .terms
                .iter()
                .zip(&callee.frequency)
                .any(|(q, tf)| *q == t && *tf == 0.);
        });
        if adds
            && [
                "if ",
                "if(",
                "unless ",
                "throw ",
                "raise ",
                "reject(",
                "return Err",
                "else ",
            ]
            .iter()
            .any(|s| near.contains(s) || line.contains(s))
        {
            return Some(vec![0, i, j]);
        }
    }
    None
}
