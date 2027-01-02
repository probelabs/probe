//! Choose starting rows for the outline's existing bounded dependency walk.
//! This pass selects source rows. It never synthesizes source or remaps
//! line numbers. Enclosing guards and reaching definitions are recovered by
//! search_output::collect_outline_lines, including writes through branches.
use super::{get_or_parse_tree_pooled, support, term_mask, Intent};
use crate::search::search_output::{binding, identifiers, is_function, mutation_target, statement};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use tree_sitter::Node;

#[derive(Default, Clone)]
struct Signal {
    terms: u16,
    common: u16,
    contrast: usize,
    output: bool,
    exit: bool,
    throws: bool,
    incidental: bool,
    effect: u16,
    nested: bool,
    weak_arm: bool,
    guarded_write: bool,
    assigned: u16,
    fallback: bool,
}

pub(super) struct Slice {
    rows: Vec<Signal>,
    cases: Vec<Case>,
    decisions: Vec<(usize, usize)>,
    loops: Vec<LoopControl>,
}

struct LoopControl {
    first: usize,
    last: usize,
    extra: Vec<usize>,
}

// When the outline enters a loop, a jump can bypass a visible return.
// Keep jumps in their own loop, along with a short conditional adjustment
// of the loop bound immediately before it. Do not descend into callbacks.
fn loop_control(node: Node, src: &str, offset: usize) -> Option<LoopControl> {
    let body = node.child_by_field_name("body")?;
    let first = node.start_position().row.checked_sub(offset)?;
    let last = support::range(node).1.checked_sub(offset + 1)?;
    if last.checked_sub(first)? > 64 || node.descendant_count() > 768 || node.has_error() {
        return None;
    }
    let mut extra = Vec::new();
    let mut stack = vec![body];
    let mut cursor = body.walk();
    while let Some(n) = stack.pop() {
        if matches!(
            n.kind(),
            "break_statement" | "continue_statement" | "break_expression" | "continue_expression"
        ) {
            if n.start_position().row == n.end_position().row && n.byte_range().len() <= 100 {
                extra.push(n.start_position().row.checked_sub(offset)?);
            }
        } else if !is_function(n.kind()) && !is_loop(n) && !n.kind().contains("switch") {
            stack.extend(n.named_children(&mut cursor));
        }
    }
    if extra.is_empty() || extra.len() > 6 {
        return None;
    }
    let mut inputs = HashSet::new();
    for child in node.named_children(&mut cursor).filter(|c| *c != body) {
        identifiers(child, src.as_bytes(), &mut inputs);
    }
    if let Some(branch) =
        std::iter::successors(node.prev_named_sibling(), |s| s.prev_named_sibling())
            .take(6)
            .find(|s| !s.kind().contains("comment"))
            .filter(|n| {
                matches!(n.kind(), "if_statement" | "if_expression")
                    && n.end_position().row - n.start_position().row <= 4
                    && n.byte_range().len() <= 240
                    && !n.has_error()
            })
    {
        let mut todo = vec![branch];
        while let Some(n) = todo.pop() {
            if binding(n).is_some_and(|lhs| inputs.contains(support::text(lhs, src))) {
                let (lo, hi) = support::range(branch);
                extra.extend(lo.checked_sub(offset + 1)?..=hi.checked_sub(offset + 1)?);
                break;
            }
            if !is_function(n.kind()) {
                todo.extend(n.named_children(&mut cursor));
            }
        }
    }
    Some(LoopControl { first, last, extra })
}

fn is_loop(n: Node) -> bool {
    matches!(
        n.kind(),
        "for_statement"
            | "for_expression"
            | "for_in_statement"
            | "foreach_statement"
            | "while_statement"
            | "while_expression"
            | "loop_expression"
            | "do_statement"
    )
}

struct Case {
    first: usize,
    last: usize,
    switch: usize,
    end: usize,
}

fn is_default(node: Node, src: &str) -> bool {
    match node.kind() {
        "switch_default" | "default_case" => true,
        "match_arm" => node
            .child_by_field_name("pattern")
            .is_some_and(|n| support::text(n, src) == "_"),
        "case_clause" => {
            node.child_by_field_name("guard").is_none()
                && node
                    .named_child(0)
                    .is_some_and(|n| support::text(n, src) == "_")
        }
        _ => support::text(node, src).starts_with("default"),
    }
}

// Python attaches elif clauses to one if. Other grammars put the next if
// directly in the alternative field or wrap it in an else_clause. Follow
// only that edge, never a new conditional inside a branch's block.
fn conditional_arms(root: Node, offset: usize, first: usize, last: usize) -> Vec<(usize, usize)> {
    let mut starts = vec![first];
    let mut current = Some(root);
    while let Some(node) = current.take() {
        let mut cursor = node.walk();
        for alternative in node.children_by_field_name("alternative", &mut cursor) {
            if starts.len() >= 256 {
                return vec![];
            }
            let start = alternative.start_position().row.saturating_sub(offset);
            if start <= *starts.last().unwrap() || start > last {
                // Multiple outcomes on one line cannot be sliced independently.
                return vec![];
            }
            starts.push(start);
            let child = if alternative.kind() == "else_clause" {
                alternative.named_child(0)
            } else {
                Some(alternative)
            };
            current = child.filter(|n| matches!(n.kind(), "if_statement" | "if_expression"));
        }
    }
    starts.push(last + 1);
    starts.windows(2).map(|w| (w[0], w[1] - 1)).collect()
}

// The binding can start above the literal. Validate its coordinates and
// original text before using the body for an outline or a related result.
// Do not treat this as a lexical binding for call resolution.
pub(super) fn bound_literal<'a>(
    root: Node<'a>,
    source: &str,
    lines: (usize, usize),
    code: &str,
) -> Option<Node<'a>> {
    let row = lines.1.checked_sub(1)?;
    let last = source.lines().nth(row)?;
    let col = last.len() - last.trim_start().len();
    let at = tree_sitter::Point::new(row, col);
    let leaf = root.named_descendant_for_point_range(at, at)?;
    for node in std::iter::successors(Some(leaf), |n| n.parent()) {
        if support::range(node) != lines {
            continue;
        }
        if super::property_initializer(node)
            .is_some_and(|(_, outer)| support::text(outer, source) == code)
        {
            return Some(node);
        }
        // A one-line binding starts on the key, outside the literal.
        if support::text(node, source) == code {
            let mut cursor = node.walk();
            let mut stack = vec![node];
            while let Some(n) = stack.pop() {
                if super::property_initializer(n).is_some_and(|(_, outer)| outer == node) {
                    return Some(n);
                }
                stack.extend(n.named_children(&mut cursor));
            }
        }
    }
    None
}

// In a factory the name returned on the last line can identify the
// implementation the caller receives. Restrict this to the immediately
// preceding declaration. An intervening statement can change the binding.
fn returned_function<'a>(body: Node<'a>, src: &str) -> Option<Node<'a>> {
    let exit = body.named_child(body.named_child_count().checked_sub(1)?)?;
    if exit.kind() != "return_statement" || exit.named_child_count() != 1 {
        return None;
    }
    let value = exit.named_child(0)?;
    if value.kind() != "identifier" {
        return None;
    }
    let decl = exit.prev_named_sibling()?;
    let (name, function) = if decl.kind() == "lexical_declaration"
        && decl.named_child_count() == 1
        && decl.child(0)?.kind() == "const"
    {
        let binding = decl.named_child(0)?;
        (
            binding.child_by_field_name("name")?,
            binding.child_by_field_name("value")?,
        )
    } else {
        (super::function_name(decl)?, decl)
    };
    (is_function(function.kind())
        && name.kind() == "identifier"
        && support::text(name, src) == support::text(value, src)
        && !decl.has_error())
    .then_some(function)
}

// A terminal write to a returned object's field can finish computing
// the result. Installing a new method only defines a separate operation.
fn returned_store<'a>(node: Node<'a>, target: Node, src: &str) -> Option<Node<'a>> {
    if !matches!(
        target.kind(),
        "attribute"
            | "field_expression"
            | "member_expression"
            | "field_access"
            | "selector_expression"
    ) || statement(node)
        .child_by_field_name("right")
        .is_some_and(|rhs| is_function(rhs.kind()))
    {
        return None;
    }
    binding(node)?;
    let obj = target.named_child(0)?;
    let exit = node.next_named_sibling()?;
    let value = exit.named_child(0)?;
    (obj.kind() == "identifier"
        && exit.kind() == "return_statement"
        && exit.named_child_count() == 1
        && value.kind() == "identifier"
        && support::text(value, src) == support::text(obj, src))
    .then_some(exit)
}

impl Slice {
    // A stale span or unsupported grammar must not change lexical behavior.
    // Use the pooled file tree, since a bare method snippet often has a
    // different parse outside its class or enclosing function.
    pub(super) fn for_body(
        path: &Path,
        lines: (usize, usize),
        code: &str,
        intent: &Intent,
    ) -> Option<Self> {
        if !intent.question
            || code.len() > 128 * 1024
            || lines.0 == 0
            || lines.1.checked_sub(lines.0)? + 1 != code.lines().count()
            || std::fs::metadata(path).ok()?.len() > 2 * 1024 * 1024
        {
            return None;
        }
        let source = std::fs::read_to_string(path).ok()?;
        let tree = get_or_parse_tree_pooled(
            &path.to_string_lossy(),
            &source,
            path.extension()?.to_str()?,
        )
        .ok()?;
        let root = tree.root_node();
        let function = support::focus_node(root, lines)
            .filter(|f| support::text(super::wrapper(*f), &source).trim() == code.trim())
            .or_else(|| bound_literal(root, &source, lines, code))?;
        let body = function.child_by_field_name("body")?;
        Self::analyze(body, &source, lines.0 - 1, code, &intent.terms)
    }

    fn analyze(body: Node, src: &str, offset: usize, code: &str, terms: &[String]) -> Option<Self> {
        let mut outer = Self::scope(body, src, offset, code, terms)?;
        if let Some(function) = returned_function(body, src) {
            let (start, end) = support::range(function);
            let range = start.checked_sub(offset + 1)?..end.checked_sub(offset)?;
            // Score the two scopes independently. Never merge reaching
            // definitions or use a nested return to seed outer assignments.
            if let Some(inner) = function
                .child_by_field_name("body")
                .and_then(|b| Self::scope(b, src, offset, code, terms))
            {
                outer
                    .rows
                    .get_mut(range.clone())?
                    .clone_from_slice(inner.rows.get(range)?);
                outer.cases.extend(inner.cases);
                outer.decisions.extend(inner.decisions);
                outer.loops.extend(inner.loops);
            }
        }
        Some(outer)
    }

    fn scope(body: Node, src: &str, offset: usize, code: &str, terms: &[String]) -> Option<Self> {
        let mut rows: Vec<_> = code
            .lines()
            .map(|line| Signal {
                terms: term_mask(line, terms),
                ..Signal::default()
            })
            .collect();
        let mut cases = vec![];
        let mut decisions = vec![];
        let mut loops = vec![];
        let default_terms = term_mask(
            "fallback default unknown unsupported unrecognized unhandled",
            terms,
        );
        let mut groups: HashMap<_, Vec<_>> = HashMap::new();
        let mut writes = Vec::new();
        let mut returned = HashSet::new();
        let mut pending = vec![body];
        let mut helpers = Vec::new();
        let mut invoked = HashSet::new();
        let mut remaining = 8192_usize;
        let bytes = src.as_bytes();
        while let Some(node) = pending.pop() {
            remaining = remaining.checked_sub(1)?;
            let (start, end) = support::range(node);
            let first = start.checked_sub(offset + 1)?;
            let last = end.checked_sub(offset + 1)?;
            if last < first || last >= rows.len() {
                return None;
            }
            // A docstring or multi-line comment can dominate the term
            // count but has no control-flow effect.
            if last > first
                && (node.kind().contains("comment")
                    || node.kind() == "string"
                        && node
                            .parent()
                            .is_some_and(|p| p.kind() == "expression_statement"))
                && src[node.start_byte() - node.start_position().column..node.start_byte()]
                    .trim()
                    .is_empty()
                && src[node.end_byte()..]
                    .split('\n')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .is_empty()
            {
                for row in &mut rows[first..=last] {
                    row.nested = true;
                }
                continue;
            }
            if is_function(node.kind()) {
                // A named local function can contain the decision the user
                // asked about. Fall back to lexical anchors across both scopes
                // instead of merging its returns into the enclosing slice.
                if rows[first..=last]
                    .iter()
                    .fold(0u16, |m, row| m | row.terms)
                    .count_ones()
                    >= 2
                {
                    // In a factory the returned function is itself the result.
                    if node
                        .parent()
                        .is_some_and(|p| p.kind() == "return_statement")
                    {
                        return None;
                    }
                    if super::wrapper(node).parent() == Some(body) {
                        if let Some(name) = super::function_name(node) {
                            helpers.push(support::text(name, src));
                        }
                    }
                }
                // A callback can return an entirely different value. Its
                // enclosing call may still be useful to the outer function.
                let start = node.start_byte();
                let prefix = &src[start - node.start_position().column..start];
                let inner = first + usize::from(!prefix.trim().is_empty());
                for row in &mut rows[inner..last + 1] {
                    row.nested = true;
                }
                continue;
            }
            if let Some(f) = node
                .child_by_field_name("function")
                .filter(|f| f.kind() == "identifier")
            {
                invoked.insert(support::text(f, src));
            }
            if is_loop(node) {
                if let Some(control) = loop_control(node, src, offset) {
                    loops.push(control);
                }
            }
            let arm = matches!(
                node.kind(),
                "case_statement"
                    | "switch_case"
                    | "switch_default"
                    | "expression_case"
                    | "default_case"
                    | "type_case"
                    | "case_clause"
                    | "match_arm"
                    | "switch_rule"
                    | "switch_block_statement_group"
            );
            // Keep short, self-contained choices together. Do not treat
            // the last few tests in a long else-if chain as a new choice.
            let conditional = matches!(node.kind(), "if_statement" | "if_expression")
                && node.parent().is_some_and(|p| {
                    p.kind() != "else_clause" && p.child_by_field_name("alternative") != Some(node)
                });
            if (conditional || matches!(node.kind(), "try_statement" | "try_expression"))
                && first < last
                && last - first < 20
                && node.byte_range().len() <= 1400
                && !node.has_error()
            {
                decisions.push((first, last));
            }
            if arm
                || matches!(
                    node.kind(),
                    "if_statement" | "if_expression" | "elif_clause"
                )
            {
                // Parentheses alone do not make an if-header a call.
                // The dependency walk restores guards of selected writes
                // and short early exits without seeding unrelated blocks.
                if !arm && first != last && rows[first].terms == 0 {
                    rows[first].incidental = true;
                }
                let parent = node.parent()?;
                // A preprocessor directive can end a C case node before
                // the statements it guards. Its arm still extends to the
                // next label within the very same compound statement.
                let mut last = last;
                if node.kind() == "case_statement" && parent.kind() == "compound_statement" {
                    let mut next = node.next_named_sibling();
                    while let Some(sibling) = next.filter(|n| n.kind() != "case_statement") {
                        last = support::range(sibling).1.checked_sub(offset + 1)?;
                        if last >= rows.len() {
                            return None;
                        }
                        next = sibling.next_named_sibling();
                    }
                }
                if arm {
                    rows[first].fallback |= default_terms != 0 && is_default(node, src);
                    groups
                        .entry((parent.id(), true))
                        .or_default()
                        .push((first, last));
                    let switch = parent
                        .parent()
                        .filter(|n| {
                            matches!(
                                n.kind(),
                                "switch_statement"
                                    | "switch_expression"
                                    | "match_expression"
                                    | "match_statement"
                            )
                        })
                        .unwrap_or(parent);
                    cases.push(Case {
                        first,
                        last,
                        switch: switch.start_position().row.checked_sub(offset)?,
                        end: support::range(switch).1.checked_sub(offset + 1)?,
                    });
                } else if conditional {
                    let chain = conditional_arms(node, offset, first, last);
                    if chain.len() >= 3 {
                        groups.insert((node.id(), true), chain);
                    } else {
                        groups
                            .entry((parent.id(), false))
                            .or_default()
                            .push((first, last));
                    }
                }
            }
            if matches!(
                node.kind(),
                "return_statement" | "return_expression" | "return"
            ) {
                rows[first].exit = true;
                identifiers(node, bytes, &mut returned);
            } else if matches!(
                node.kind(),
                "throw_statement" | "throw_expression" | "raise_statement"
            ) {
                rows[first].throws = true;
            }
            if matches!(
                node.kind(),
                "expression_statement"
                    | "assignment_statement"
                    | "short_var_declaration"
                    | "inc_statement"
                    | "dec_statement"
                    | "let_declaration"
                    | "lexical_declaration"
                    | "local_variable_declaration"
                    | "declaration"
            ) {
                let mutation = mutation_target(node, bytes);
                if let Some(target) = mutation.or_else(|| binding(node)) {
                    writes.push((node, target, first, mutation.is_some()));
                } else if matches!(
                    statement(node).kind(),
                    "call" | "call_expression" | "method_invocation" | "function_call_expression"
                ) {
                    rows[first].incidental = true;
                    // An unassigned call can be the only operation answering
                    // a second part of the question. Match the callee itself,
                    // not an argument or a string in a diagnostic.
                    let call = statement(node);
                    if let Some(callee) = call
                        .child_by_field_name("name")
                        .or_else(|| call.child_by_field_name("function"))
                    {
                        // A direct base constructor call initializes the receiver,
                        // even when its result is never assigned to a variable.
                        if callee.kind() == "super"
                            && node.parent() == Some(body)
                            && body.parent().is_some_and(|method| {
                                method.kind() == "method_definition"
                                    && method
                                        .child_by_field_name("name")
                                        .is_some_and(|n| support::text(n, src) == "constructor")
                            })
                            && terms.iter().any(|t| t == "constructor" || t == "super")
                            && !call.has_error()
                            && last - first < 6
                            && node.byte_range().len() <= 320
                        {
                            rows[first].output = true;
                            decisions.push((first, last));
                        }
                        let name = callee
                            .child_by_field_name("property")
                            .or_else(|| callee.child_by_field_name("attribute"))
                            .or_else(|| callee.child_by_field_name("field"))
                            .or_else(|| callee.child_by_field_name("name"))
                            .unwrap_or(callee);
                        if name.named_child_count() == 0 {
                            rows[first].effect |= term_mask(support::text(name, src), terms);
                        }
                    }
                }
            }
            let mut cursor = node.walk();
            pending.extend(node.named_children(&mut cursor));
        }
        let output_terms = returned
            .iter()
            .fold(0, |mask, name| mask | term_mask(name, terms));
        for (node, target, first, mutation) in writes {
            let name = support::text(target, src);
            if rows[first].terms != 0 && !cases.is_empty() {
                rows[first].assigned |= term_mask(name, terms);
            }
            // An indexed or field assignment under a queried guard can be
            // the outcome even when the function returns a different value.
            if mutation && binding(node).is_some() && rows[first].terms != 0 {
                let guard = node.parent().and_then(|p| p.parent()).filter(|p| {
                    matches!(p.kind(), "if_statement" | "if_expression" | "elif_clause")
                });
                if let Some(test) = guard.and_then(|g| g.child_by_field_name("condition")) {
                    let mask = term_mask(support::text(test, src), terms);
                    rows[first].guarded_write = mask & !rows[first].terms != 0;
                }
            }
            if mutation {
                if let Some(exit) = returned_store(node, target, src) {
                    let last = exit.end_position().row.checked_sub(offset)?;
                    if last < rows.len() && (first..first + 6).contains(&last) {
                        rows[first].output = true;
                        decisions.push((first, last));
                    }
                }
            }
            if !returned.contains(name) {
                continue;
            }
            // Plain bindings are resolved by the renderer from the use
            // site. Seeding every definition here would revive overwritten
            // values and declarations shadowing the result in other scopes.
            let mut reads = HashSet::new();
            if !mutation {
                identifiers(node, bytes, &mut reads);
            }
            if mutation || reads.contains(name) {
                rows[first].output = true;
            } else {
                rows[first].incidental = true;
            }
            // Preserve an immediately preceding operation on the value
            // about to be replaced, e.g. release(*out); *out = replacement.
            let Some(prev) = node.prev_named_sibling() else {
                continue;
            };
            let Some(lhs) = binding(node) else { continue };
            let Some(arg) = statement(prev)
                .child_by_field_name("arguments")
                .and_then(|args| args.named_child(0))
            else {
                continue;
            };
            if support::text(arg, src) == support::text(lhs, src) {
                rows[prev.start_position().row.checked_sub(offset)?].output = true;
            }
        }
        for ((_, exclusive), arms) in groups {
            if arms.len() < 3 {
                continue;
            }
            let masks: Vec<_> = arms
                .iter()
                .map(|&(first, last)| {
                    // A wildcard answers "unknown" even when the source
                    // spells it "_". Use this only to compare alternatives,
                    // never as lexical coverage of the user's terms.
                    let fallback = if rows[first].fallback {
                        default_terms
                    } else {
                        0
                    };
                    rows[first..=last]
                        .iter()
                        .filter(|row| !row.nested)
                        .fold(fallback, |bits, row| bits | row.terms)
                })
                .collect();
            let mut common = 0u16;
            let mut weights = [0usize; 16];
            for (i, weight) in weights.iter_mut().enumerate().take(terms.len()) {
                let count = masks.iter().filter(|m| **m & (1 << i) != 0).count();
                if count * 2 > masks.len() {
                    common |= 1 << i;
                } else if count > 0 {
                    let inverse_frequency = (masks.len() + 1) as f64 / (count + 1) as f64;
                    *weight = (4. * inverse_frequency.ln()).round() as usize;
                }
            }
            if common == 0 && weights.iter().all(|n| *n == 0) {
                continue;
            }
            let distinctive = weights.iter().any(|w| *w > 0);
            for ((first, last), mask) in arms.into_iter().zip(masks) {
                let strength: usize = weights
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| mask & (1 << i) != 0)
                    .map(|(_, w)| w)
                    .sum();
                for row in &mut rows[first..=last] {
                    row.common |= common;
                    row.contrast = row.contrast.max(strength.min(8));
                    // Independent ifs can all affect the output. Suppress a
                    // weak sibling only in a mutually exclusive dispatch.
                    row.weak_arm |= exclusive && distinctive && strength == 0;
                }
            }
        }
        if helpers.iter().any(|name| invoked.contains(name)) {
            return None;
        }
        // Resolve incidental matches in the scope that produced them.
        // The returned function has different outputs from its factory.
        for row in &mut rows {
            row.incidental &= row.terms & !output_terms == 0;
        }
        Some(Self {
            rows,
            cases,
            decisions,
            loops,
        })
    }

    pub(super) fn hits(&self, line: usize) -> u16 {
        self.rows[line].terms
    }

    pub(super) fn include_tail(&self, line: usize) -> bool {
        let row = &self.rows[line];
        !row.nested && (!row.weak_arm || row.contrast > 0)
    }

    pub(super) fn score(&self, line: usize, lexical: usize) -> usize {
        let row = &self.rows[line];
        if !self.include_tail(line) || lexical == 0 && !row.output && !row.exit && !row.fallback {
            return 0;
        }
        if row.incidental
            && !row.output
            && !row.exit
            // A standalone operation can share its name with the return
            // variable. Matching only the argument is still incidental.
            && row.effect == 0
            && row.contrast == 0
        {
            return 0;
        }
        let common = (row.common & row.terms).count_ones() as usize;
        lexical.saturating_sub(3 * common)
            + 8 * usize::from(row.guarded_write)
            + row.contrast
            + 4 * usize::from(row.fallback)
            + 10 * usize::from(row.output)
            + 2 * usize::from(row.exit)
    }

    // Allow at most one complementary effect. Only consider scored
    // statements, so dispatch, nesting and logging exclusions still apply.
    pub(super) fn complementary_call(
        &self,
        anchors: &[usize],
        ranked: &[(std::cmp::Reverse<usize>, usize)],
    ) -> Option<usize> {
        let covered = anchors.iter().fold(0, |mask, &i| mask | self.rows[i].terms);
        ranked
            .iter()
            .map(|&(_, i)| i)
            .find(|&i| self.rows[i].effect & !covered != 0)
    }

    pub(super) fn controls(&self, anchors: &mut Vec<usize>, limit: usize) {
        let n = anchors.len();
        // Only original anchors can open a decision. Keeping a switch or
        // else label must not recursively open its other arms. Charge only
        // additional rows and allow the tightest retry to drop completions.
        let mut room = (limit.saturating_sub(1) * 4).min(24);
        let mut spans = Vec::new();
        for case in &self.cases {
            let selected = anchors[..n]
                .iter()
                .any(|&i| (case.first..=case.last).contains(&i));
            // When a short arm names the queried option both in its
            // label and assignment, keep the two together.
            let option = limit >= 4
                && case.first < case.last
                && case.last - case.first <= 4
                && self.rows[case.first].terms != 0
                && self.rows[case.first + 1..=case.last]
                    .iter()
                    .any(|r| r.assigned & self.rows[case.first].terms != 0);
            let fallback = self.rows[case.first].fallback
                && anchors[..n]
                    .iter()
                    .any(|&i| (case.switch..=case.end).contains(&i));
            if selected {
                anchors.extend([case.switch, case.first]);
            }
            if room > 0 && (selected || fallback || option) && case.last - case.first < 12 {
                spans.push((case.first, case.last));
            }
        }
        for &(first, last) in &self.decisions {
            // Longer blocks often contain unrelated setup or diagnostics.
            // Spend the extra rows only to contrast explicit outcomes.
            if last - first >= 12
                && self.rows[first..=last]
                    .iter()
                    .filter(|r| r.exit || r.throws)
                    .count()
                    < 2
            {
                continue;
            }
            if anchors[..n].iter().any(|&i| {
                (first..=last).contains(&i) && (self.rows[i].terms != 0 || self.rows[i].output)
                    // A hit inside a nested condition explains that choice.
                    // Its parent guard survives the dependency walk without
                    // spending rows on the parent's unrelated alternative.
                    && (i == first || self.rows[first].terms != 0 ||
                        !self.decisions.iter().any(|&(inner, end)| first < inner && end <= last && (inner..=end).contains(&i)))
            }) {
                spans.push((first, last));
            }
        }
        // Prefer the smallest enclosing choice before an outer decision.
        spans.sort_unstable_by_key(|&(first, last)| (last - first, first));
        for (first, last) in spans {
            if self.rows[first..=last].iter().any(|row| row.nested) {
                continue;
            }
            let extra = (first..=last).filter(|i| !anchors.contains(i)).count();
            if extra > 0 && extra <= room {
                room -= extra;
                anchors.extend(first..=last);
            }
        }
        for control in &self.loops {
            if control.extra.len() <= room
                && anchors[..n]
                    .iter()
                    .any(|i| (control.first..=control.last).contains(i))
                && !control.extra.iter().any(|&i| self.rows[i].nested)
            {
                anchors.extend_from_slice(&control.extra);
                room -= control.extra.len();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{ContextRole, SearchResult};

    fn inspect(extension: &str, code: &str, terms: &[&str]) -> Slice {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("example.{extension}"));
        let tree = get_or_parse_tree_pooled(&path.to_string_lossy(), code, extension).unwrap();
        let function = support::focus_node(tree.root_node(), (1, code.lines().count())).unwrap();
        let body = function.child_by_field_name("body").unwrap();
        let terms = terms
            .iter()
            .map(|w| super::super::term(w))
            .collect::<Vec<_>>();
        Slice::analyze(body, code, 0, code, &terms).unwrap()
    }

    #[test]
    fn loop_jumps_follow_selected_iterations_and_respect_retry_budget() {
        for (language, code) in [
            (
                "js",
                "function gather(count, more) {
    if (more) {
        count = more;
    }
    for (let i = 0; i < count; i++) {
        if (skip(i)) {
            continue;
        }
        if (accept(i)) return i;
        if (stop(i)) {
            break;
        }
    }
    return -1;
}",
            ),
            (
                "go",
                "func gather(count int, more int) int {
    if more > 0 {
        count = more
    }
    for i := 0; i < count; i++ {
        if skip(i) {
            continue
        }
        if accept(i) { return i }
        if stop(i) {
            break
        }
    }
    return -1
}",
            ),
        ] {
            let slice = inspect(language, code, &["accept"]);
            let mut anchors = vec![8];
            slice.controls(&mut anchors, 8);
            for row in [2, 6, 10] {
                assert!(anchors.contains(&row), "{language} {anchors:?}");
            }
            for (seed, limit) in [(8, 1), (13, 8)] {
                let mut anchors = vec![seed];
                slice.controls(&mut anchors, limit);
                assert_eq!(anchors, [seed], "{language}");
            }
        }
    }

    #[test]
    fn outer_loop_does_not_collect_jumps_from_callbacks_switches_or_nested_loops() {
        let code = "function gather(rows) {
    for (const row of rows) {
        if (accept(row)) return row;
        switch (row.id) {
            case 0: break;
        }
        for (const part of row) {
            if (part) continue;
        }
        row.map(x => { while (true) { break; } });
        if (row.end) break;
    }
    return null;
}";
        let slice = inspect("js", code, &["accept"]);
        let mut anchors = vec![2];
        slice.controls(&mut anchors, 8);
        assert!(anchors.contains(&10), "{anchors:?}");
        assert!(
            [4, 7, 9].iter().all(|i| !anchors.contains(i)),
            "{anchors:?}"
        );
    }

    #[test]
    fn guarded_write_requires_separate_evidence_in_the_condition_and_the_write() {
        let code = "function update(enabled, store, key, value) {
    if (enabled) {
        store[key] = value;
    }
    return key;
}";
        let both = inspect("js", code, &["enabled", "value"]);
        assert!(both.rows[2].guarded_write);
        for term in ["enabled", "value"] {
            assert!(!inspect("js", code, &[term]).rows[2].guarded_write);
        }
        let local = code.replace("store[key]", "let copy");
        assert!(!inspect("js", &local, &["enabled", "value"]).rows[2].guarded_write);
    }

    #[test]
    fn nested_choice_does_not_open_an_unmatched_outer_alternative() {
        let code = "function handle(event) {
    if (ready) {
        if (validate(event)) {
            accept(event);
        }
    } else {
        unrelated();
    }
}";
        let slice = inspect("js", code, &["validate"]);
        let mut anchors = vec![2];
        slice.controls(&mut anchors, 6);
        assert!(anchors.contains(&3));
        assert!(!anchors.contains(&6));
    }

    #[test]
    fn longer_choices_need_distinct_exit_sites_to_expand() {
        for (action, expand) in [("record", false), ("raise ValueError", true)] {
            let code = format!(
                r#"def validate(value, bounds):
    if bounds:
        low, high = bounds
        if value < low:
            {action}(
                "below",
                low,
                value,
            )
        if value > high:
            {action}(
                "above",
                high,
                value,
            )
    return value"#
            );
            let slice = inspect("py", &code, &["bounds"]);
            let mut anchors = vec![1];
            slice.controls(&mut anchors, 8);
            assert_eq!(anchors.contains(&11), expand, "{action}");
        }
    }

    #[test]
    fn only_standalone_documentation_is_excluded_from_decision_scores() {
        let slice = inspect("py", "def active(items):\n    \"\"\"budget\n    budget\n    \"\"\"\n    return items.budget  # keep this", &["budget"]);
        assert_eq!(slice.score(2, 1), 0);
        assert!(slice.score(4, 1) > 0);
        let slice = inspect(
            "js",
            "function active(items) {\n  return items.budget; /* budget\n  */\n}",
            &["budget"],
        );
        assert!(slice.score(1, 1) > 0);
    }

    #[test]
    fn inline_closures_keep_the_outer_statement_but_not_inner_returns() {
        for (extension, code) in [
            ("js", "function active(items) {\n  return items.filter(x => x.budget > 0);\n}"),
            ("rs", "fn active(items: Vec<i32>) -> Vec<i32> {\n  return items.into_iter().filter(|x| *x > budget()).collect();\n}"),
        ] {
            let slice = inspect(extension, code, &["budget"]);
            assert!(slice.score(1, 1) > 0, "{extension}");
        }
        let slice = inspect("js", "function active(items) {\n  return items.filter(x => {\n    return x.budget > 0;\n  });\n}", &["budget"]);
        assert!(slice.score(1, 1) > 0);
        assert_eq!(slice.score(2, 20), 0);
    }

    #[test]
    fn else_if_dispatch_compares_each_condition_and_keeps_the_distinct_branch() {
        for (extension, header) in [
            ("c", "int run(int state) {"),
            ("go", "func run(state int) int {"),
            ("py", "def run(state):"),
        ] {
            let mut code = format!("{header}\n");
            for state in 0..40 {
                let label = if state == 30 {
                    "EOF".to_string()
                } else {
                    state.to_string()
                };
                if extension == "py" {
                    let keyword = if state == 0 { "if" } else { "elif" };
                    code.push_str(&format!(
                        "    {keyword} state == {label}:\n        return step(state)\n"
                    ));
                } else {
                    let keyword = if state == 0 { "if" } else { "} else if" };
                    code.push_str(&format!(
                        "    {keyword} (state == {label}) {{\n        return step(state);\n"
                    ));
                }
            }
            code.push_str(if extension == "py" {
                "    else:\n        return other(state)"
            } else {
                "    } else {\n        return other(state);\n    }\n}"
            });
            let slice = inspect(extension, &code, &["state", "eof"]);
            assert!(
                slice.rows[61].contrast > 0 && slice.rows[62].contrast > 0,
                "{extension}"
            );
            for i in [1, 2, 59, 63, 82] {
                assert!(
                    slice.rows[i].weak_arm && slice.score(i, 10) == 0,
                    "{extension} row {i}"
                );
            }
        }
    }

    fn outline(extension: &str, code: &str, query: &str, limit: usize) -> String {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("example.{extension}"));
        std::fs::write(&path, format!("\n\n{code}\n")).unwrap();
        let intent = Intent {
            terms: query.split_whitespace().map(super::super::term).collect(),
            related: HashMap::new(),
            identifier: None,
            forced: false,
            question: true,
            plain_name: false,
            actions: HashSet::new(),
        };
        let lines = (3, code.lines().count() + 2);
        let slice = Slice::for_body(&path, lines, code, &intent).unwrap();
        let selected = super::super::code_anchors(code, 1, &intent, limit, Some(&slice));
        let hit = SearchResult {
            file: path.to_string_lossy().into_owned(),
            lines,
            code: code.into(),
            context_role: Some(ContextRole::Focused),
            matched_lines: Some(selected),
            ..Default::default()
        };
        crate::search::search_output::compact_outline(&hit, true)
    }

    #[test]
    fn literal_slices_validate_the_original_binding() {
        let dir = tempfile::tempdir().unwrap();
        let intent = Intent {
            terms: vec!["quota".into()],
            related: HashMap::new(),
            identifier: None,
            forced: false,
            question: true,
            plain_name: false,
            actions: HashSet::new(),
        };
        for (file, before, binding, after) in [
            (
                "key.js",
                "const api = {",
                "check: value => {\n  return value.quota;\n}",
                "};",
            ),
            (
                "export.js",
                "",
                "exports.check = function(value) {\n  return value.quota;\n};",
                "",
            ),
            (
                "class.ts",
                "class Limits {",
                "check = (value: Limit) => {\n  return value.quota;\n}",
                "}",
            ),
            (
                "decl.go",
                "package limits",
                "var check = func(value Limit) int {\n  return value.quota\n}",
                "",
            ),
            (
                "local.go",
                "package limits\nfunc run() {",
                "check := func(value Limit) int {\n  return value.quota\n}",
                "}",
            ),
        ] {
            let path = dir.path().join(file);
            std::fs::write(&path, format!("{before}\n{binding}\n{after}")).unwrap();
            let first = before.matches('\n').count() + 2;
            let lines = (first, first + binding.lines().count() - 1);
            let slice =
                Slice::for_body(&path, lines, binding, &intent).unwrap_or_else(|| panic!("{file}"));
            assert_eq!(slice.hits(1), 1, "{file}");
            assert!(
                Slice::for_body(&path, lines, &binding.replace("check", "other"), &intent)
                    .is_none()
            );
        }
    }

    #[test]
    fn scoped_calls_match_the_operation_even_if_the_return_value_shares_its_name() {
        for (extension, code) in [
            ("rs", "fn run(archive: i32) -> i32 {\n  storage::archive(archive);\n  archive::log(archive);\n  return archive;\n}"),
            ("cpp", "int run(int archive) {\n  storage::archive(archive);\n  archive::log(archive);\n  return archive;\n}"),
        ] {
            let slice = inspect(extension, code, &["archive"]);
            assert_ne!(slice.rows[1].effect, 0, "{extension}");
            assert!(slice.score(1, 8) > 1, "{extension}");
            assert_eq!(slice.rows[2].effect, 0, "{extension}");
            assert_eq!(slice.score(2, 8), 0, "{extension}");
        }
    }

    #[test]
    fn an_effect_named_only_once_survives_repeated_assignments() {
        let mut body = String::from("function adjust(balance) {\n");
        for i in 0..24 {
            body.push_str(&format!("    balance = computeBalance(balance, {i});\n"));
        }
        body.push_str("    const batch = loadBatch();\n    archiveBatch(batch);\n    record('archive');\n    return balance;\n}");
        let shown = outline("js", &body, "balance compute archive", 8);
        assert!(
            shown.contains("archiveBatch(batch)") && shown.contains("loadBatch()"),
            "{shown}"
        );
    }

    #[test]
    fn exclusive_dispatch_keeps_the_distinguishing_case_and_its_controlling_switch() {
        let mut code = String::from("int consume(int state, int token) {\n    switch (token) {\n");
        for n in 0..20 {
            code.push_str(&format!(
                "    case {n}:\n        return handle_{n}(state);\n"
            ));
        }
        code.push_str("    case EOF:\n        if (state < 0) return -1;\n        return finish(state);\n    default:\n        return other(state);\n    }\n}");
        let result = outline("c", &code, "consume state eof", 6);
        for required in [
            "switch (token)",
            "case EOF:",
            "if (state < 0)",
            "return finish(state)",
        ] {
            assert!(result.contains(required), "{result}");
        }
        assert!(
            !result.contains("return handle_") && !result.contains("other(state)"),
            "{result}"
        );
        assert!(result.contains("... 40 lines omitted ..."), "{result}");
    }

    #[test]
    fn local_import_alternatives_are_dependencies_of_the_visible_alias() {
        for fallback in ["from compat import format as render", "render = portable"] {
            let code = format!(
                "def address_label(address):\n    try:\n        from native import format as render\n    except ImportError:\n        {fallback}\n{}    return render(address)",
                "    record()\n".repeat(60)
            );
            let result = outline("py", &code, "address label", 4);
            for required in [
                "try:",
                "from native import format as render",
                "except ImportError:",
                fallback,
                "return render(address)",
            ] {
                assert!(result.contains(required), "{result}");
            }
            assert!(!result.contains("record()"), "{result}");

            let shadow = code.replace("return render", "render = replacement\n    return render");
            let result = outline("py", &shadow, "address label", 4);
            assert!(
                result.contains("render = replacement") && !result.contains("ImportError"),
                "{result}"
            );
        }
    }

    #[test]
    fn a_requested_default_outweighs_repeated_returns_in_a_large_dispatch() {
        let mut code = String::from("function decodeUserMode(mode) {\n    switch (mode) {\n");
        for i in 0..48 {
            code.push_str(&format!("    case {i}:\n        return known{i}();\n"));
        }
        code.push_str("    default:\n        return reject(\n            reason,\n            902\n        );\n    }\n}");
        let result = outline("js", &code, "decode user mode unknown", 8);
        for required in ["switch (mode)", "default:", "return reject(", "902"] {
            assert!(result.contains(required), "{result}");
        }
        assert!(!result.contains("return known"), "{result}");
    }

    #[test]
    fn selected_cases_keep_assignments_and_a_requested_wildcard_only() {
        for (ext, code) in [
            (
                "js",
                "function pick(key) {
    switch (key) {
        case HOT:
            value = 22;
            break;
        case COLD:
            value = 11;
            break;
        default:
            value = 33;
    }
    return value;
}",
            ),
            (
                "go",
                "func pick(key int) int {
    var value int
    switch key {
    case HOT:
        value = 22
    case COLD:
        value = 11
    default:
        value = 33
    }
    return value
}",
            ),
            (
                "py",
                "def pick(key):
    match key:
        case Key.HOT:
            value = 22
        case Key.COLD:
            value = 11
        case _:
            value = 33
    return value",
            ),
            (
                "rs",
                "fn pick(key: Mode) -> i32 {
    let value;
    match key {
        Mode::HOT => {
            value = 22;
        }
        Mode::COLD => {
            value = 11;
        }
        _ => {
            value = 33;
        }
    }
    value
}",
            ),
        ] {
            let hot = code.lines().position(|s| s.contains("HOT")).unwrap();
            for (query, fallback) in [("hot", false), ("hot unknown", true)] {
                let slice = inspect(ext, code, &query.split_whitespace().collect::<Vec<_>>());
                let mut anchors = vec![hot];
                slice.controls(&mut anchors, 6);
                let selected = |text: &str| {
                    code.lines()
                        .enumerate()
                        .any(|(i, s)| anchors.contains(&i) && s.contains(text))
                };
                assert!(selected("value = 22"), "{ext} {anchors:?}");
                assert!(!selected("value = 11"), "{ext} {anchors:?}");
                assert_eq!(selected("value = 33"), fallback, "{ext} {anchors:?}");
            }
        }
    }

    #[test]
    fn compact_choices_keep_alternative_inputs_without_opening_nested_callbacks() {
        let code = "function route(order) {
    if (order.special) {
        const price = getRate();
        emit(price);
    } else if (order.pending) {
        hold(order);
    } else {
        const charge = total(order);
        emit(charge);
    }
}";
        let slice = inspect("js", code, &["special"]);
        let mut anchors = vec![1];
        slice.controls(&mut anchors, 1);
        assert_eq!(anchors, [1]);
        slice.controls(&mut anchors, 6);
        assert!((1..=9).all(|i| anchors.contains(&i)), "{anchors:?}");

        let nested = code.replace(
            "hold(order);",
            "hold(() => {\n            unrelated();\n        });",
        );
        let slice = inspect("js", &nested, &["special"]);
        let mut anchors = vec![1];
        slice.controls(&mut anchors, 6);
        assert_eq!(anchors, [1]);
    }

    #[test]
    fn reaching_writes_are_local_to_the_selected_case() {
        let code = "int color(int channel, int bright) {
    int shade;
    switch (channel) {
    case RED:
        shade = other();
        return shade;
    case BLUE:
        if (bright)
            shade = 90;
        else
            shade = 30;
        return mix(shade);
    default:
        return 0;
    }
}";
        let result = outline("c", code, "color blue mix", 2);
        for required in [
            "case BLUE:",
            "if (bright)",
            "shade = 90",
            "shade = 30",
            "mix(shade)",
        ] {
            assert!(result.contains(required), "{result}");
        }
        assert!(!result.contains("other()"), "{result}");
    }

    #[test]
    fn output_replacement_keeps_prior_effects_on_the_same_target() {
        let code = format!("int *rotate(int **slot, int *next) {{\n{}    dispose(*slot);\n    *slot = next;\n    return *slot;\n}}", "    audit();\n".repeat(55));
        let result = outline("c", &code, "rotate slot", 4);
        assert!(
            result.contains("dispose(*slot)") && result.contains("*slot = next"),
            "{result}"
        );
        assert!(!result.contains("audit()"), "{result}");
    }

    #[test]
    fn tuple_consumer_keeps_call_error_guard_and_returned_collection() {
        let code = format!("func collect(raw []byte) ([]int, error) {{\n    items := []int{{}}\n{}    for len(raw) > 0 {{\n        next, size, err := decode(raw)\n        if err != nil {{ return nil, err }}\n        items = append(items, next)\n        raw = raw[size:]\n    }}\n    return items, nil\n}}", "    inspect()\n".repeat(55));
        let result = outline("go", &code, "collect raw", 5);
        for required in [
            "decode(raw)",
            "if err != nil",
            "items = append(items, next)",
            "return items, nil",
        ] {
            assert!(result.contains(required), "{result}");
        }
        assert!(!result.contains("inspect()"), "{result}");
    }

    #[test]
    fn reinstating_assignments_respects_shadowed_and_overwritten_values() {
        let code = format!(
            "function processValue(raw, limit) {{
    let value = 5;
{}    value = parse(raw);
    if (audit) {{
        let value = unrelated();
        log(value);
    }}
    if (value > limit) {{ throw OverflowError(); }}
    return value;
}}",
            "    ping();
"
            .repeat(50)
        );
        let result = outline("js", &code, "raw value limit", 8);
        assert!(
            result.contains("value = parse(raw)")
                && result.contains("value > limit")
                && result.contains("return value"),
            "{result}"
        );
        assert!(
            !result.contains("value = 5")
                && !result.contains("unrelated()")
                && !result.contains("log(value)"),
            "{result}"
        );
    }

    #[test]
    fn keep_the_final_field_update_with_the_returned_object() {
        let code = "def publish(record):\n    record.title = render(\n        data, locale\n    )\n    return record";
        for (source, expected) in [
            (code.to_string(), true),
            (code.replace("return record", "return other"), false),
        ] {
            let slice = inspect("py", &source, &["publish", "record"]);
            let mut selected = vec![4];
            slice.controls(&mut selected, 8);
            assert_eq!(selected.contains(&1), expected);
            let mut tight = vec![4];
            slice.controls(&mut tight, 1);
            assert_eq!(tight, [4]);
        }
    }

    #[test]
    fn installing_a_method_is_not_a_final_value_write() {
        let code = "function build(record) {\n  record.run = function() {\n    return 1;\n  };\n  return record;\n}";
        let slice = inspect("js", code, &["record", "build"]);
        let mut selected = vec![4];
        slice.controls(&mut selected, 8);
        assert_eq!(selected, [4]);
        assert!(!slice.rows[1].output);
    }

    #[test]
    fn returned_function_keeps_its_own_output_mask() {
        let code = "def choose():\n    def select(rate):\n        audit(rate)\n        return rate\n    return select";
        let slice = inspect("py", code, &["rate"]);
        assert_eq!(slice.score(2, 4), 0);
        assert!(slice.score(3, 4) > 0);
    }

    #[test]
    fn a_factory_can_return_the_decision_by_name() {
        for (ext, code) in [
            ("py", "def choose():\n    def select(rate):\n        if rate < floor: return floor\n        return rate\n    return select"),
            ("js", "function choose() {\n  function select(rate) {\n    if (rate < floor) return floor;\n    return rate;\n  }\n  return select;\n}"),
            ("ts", "function choose() {\n  const select = (rate: number) => {\n    if (rate < floor) return floor;\n    return rate;\n  };\n  return select;\n}"),
        ] {
            let slice = inspect(ext, code, &["rate", "floor"]);
            assert!(slice.score(2, 3) > 0, "{ext}");
            let other = code.replace("return select", "return another");
            assert!(!inspect(ext, &other, &["rate","floor"]).include_tail(2), "{ext}");
        }
        let changed = "def choose():\n    def select(rate):\n        return rate + floor\n    select = replacement\n    return select";
        assert!(!inspect("py", changed, &["rate", "floor"]).include_tail(2));
    }

    #[test]
    fn called_local_decision_can_supply_lexical_anchors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.js");
        let code = "function post(order) {
    function charge(item) {
        if (item.fromCredit) return item.credit - item.debit;
        return item.total;
    }
    return charge(order);
}";
        let intent = Intent {
            terms: vec!["credit".into(), "debit".into()],
            related: HashMap::new(),
            identifier: None,
            forced: false,
            question: true,
            plain_name: false,
            actions: HashSet::new(),
        };
        for (src, expected) in [
            (code.to_string(), true),
            (code.replace("return charge(order)", "return order"), false),
        ] {
            std::fs::write(&path, &src).unwrap();
            let slice = Slice::for_body(&path, (1, 7), &src, &intent);
            let anchors = super::super::code_anchors(&src, 1, &intent, 4, slice.as_ref());
            assert_eq!(anchors.contains(&2), expected, "{anchors:?}");
        }
    }

    #[test]
    fn a_nested_return_does_not_seed_the_enclosing_function() {
        let code = format!("def pick(raw, limit):\n    def unrelated():\n        return decode(raw, limit)\n{}    value = parse(raw)\n    if value > limit:\n        raise OverflowError()\n    return value", "    ping()\n".repeat(50));
        let result = outline("py", &code, "raw limit decode", 5);
        assert!(
            result.contains("parse(raw)")
                && result.contains("value > limit")
                && result.contains("return value"),
            "{result}"
        );
        assert!(
            !result.contains("decode(raw") && !result.contains("ping()"),
            "{result}"
        );
    }
}
