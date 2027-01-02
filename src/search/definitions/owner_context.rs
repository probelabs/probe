//! A named type may have no lexical hits in the members implementing
//! the requested operation. Recover them only from the same syntax tree.
use super::*;
use qualified::owner;

fn shown(out: &[SearchResult], d: &Candidate) -> bool {
    out.iter().any(|h| {
        h.lines == d.lines
            && Path::new(&h.file) == d.path.as_path()
            && h.context_role != Some(ContextRole::Alternative)
    })
}

// A lexical match need not occur in every sibling. The enclosing syntax
// range identifies a class even if its methods have no stored snippet.
// Go receivers have separate ranges, so retain the scope check for them.
fn same_owner(a: &Candidate, b: &Candidate) -> bool {
    a.path == b.path
        && a.owner == b.owner
        && !a.lexical_owner
        && (a.owner_range == b.owner_range || a.same_type(b))
}

fn covered(out: &[SearchResult], d: &Candidate) -> bool {
    out.iter().any(|h| {
        h.lines.0 <= d.lines.0
            && h.lines.1 >= d.lines.1
            && Path::new(&h.file) == d.path.as_path()
            && h.context_role != Some(ContextRole::Alternative)
    })
}

// Require a simple local binding. In a with-statement or a named
// conditional the instance belongs to the body following the binding.
fn instance_binding(call: Node) -> Option<(Node, Node)> {
    let binding = call.parent()?;
    let (target, block) = match binding.kind() {
        "assignment" | "assignment_expression"
            if binding.child_by_field_name("right") == Some(call) =>
        {
            let stmt = binding.parent()?;
            if stmt.kind() != "expression_statement" {
                return None;
            }
            (binding.child_by_field_name("left")?, stmt.parent()?)
        }
        "variable_declarator" if binding.child_by_field_name("value") == Some(call) => (
            binding.child_by_field_name("name")?,
            binding.parent()?.parent()?,
        ),
        "named_expression" if binding.child_by_field_name("value") == Some(call) => {
            let mut condition = binding;
            while condition.parent()?.kind() == "parenthesized_expression" {
                condition = condition.parent()?;
            }
            let stmt = condition.parent()?;
            if stmt.kind() != "if_statement"
                || stmt.child_by_field_name("condition") != Some(condition)
            {
                return None;
            }
            (
                binding.child_by_field_name("name")?,
                stmt.child_by_field_name("consequence")?,
            )
        }
        "as_pattern" if binding.named_child(0) == Some(call) => {
            let stmt = binding.parent()?.parent()?.parent()?;
            if stmt.kind() != "with_statement" {
                return None;
            }
            (
                binding.child_by_field_name("alias")?.named_child(0)?,
                stmt.child_by_field_name("body")?,
            )
        }
        _ => return None,
    };
    (target.kind() == "identifier" && matches!(block.kind(), "block" | "statement_block"))
        .then_some((target, block))
}

// Only waive the whole-class size cap if the first subsequent use of
// the visible instance is a member read in the corresponding block.
fn receiver_read(call: Node, ids: &[Node], src: &str, rows: &HashSet<usize>) -> Option<()> {
    let (target, block) = instance_binding(call)?;
    let name = support::text(target, src);
    let end = call.parent()?.end_byte();
    let id = ids
        .iter()
        .copied()
        .filter(|n| n.start_byte() >= end && support::text(*n, src) == name)
        .min_by_key(|n| n.start_byte())?;
    let access = id.parent()?;
    if !matches!(access.kind(), "attribute" | "member_expression")
        || access.child_by_field_name("object") != Some(id)
    {
        return None;
    }
    let mut expression = access;
    while expression.parent()? != block {
        let parent = expression.parent()?;
        if matches!(
            parent.kind(),
            "block"
                | "statement_block"
                | "lambda"
                | "arrow_function"
                | "update_expression"
                | "delete_statement"
                | "function_definition"
                | "function_declaration"
                | "function_expression"
        ) || parent.child_by_field_name("left") == Some(expression)
            && parent.kind().contains("assignment")
        {
            return None;
        }
        expression = parent;
    }
    [
        support::range(target).0,
        support::range(call).0,
        support::range(id).0,
        support::range(access).1,
    ]
    .iter()
    .all(|line| rows.contains(line))
    .then_some(())
}

fn anchored(
    d: &Candidate,
    ty: &Candidate,
    allowed: &HashSet<PathBuf>,
    out: &[SearchResult],
    qualified: &mut HashSet<String>,
) -> bool {
    let mut reads = Vec::new();
    if same_owner(d, ty) {
        return true;
    }
    let name = owner(ty);
    let Some((node, src)) = method(d) else {
        return false;
    };
    if competition::parameter(d, name) {
        return false;
    }
    // A property name, import shadow, local assignment or nested parameter
    // does not resolve to the class merely because the text is identical.
    let mut todo = vec![node];
    let mut constructors = Vec::new();
    let mut identifiers = Vec::new();
    let mut cursor = node.walk();
    while let Some(n) = todo.pop() {
        if n.kind().contains("comment") {
            continue;
        }
        if matches!(
            n.kind(),
            "identifier"
                | "shorthand_property_identifier_pattern"
                | "shorthand_property_identifier"
        ) {
            identifiers.push(n);
        }
        if matches!(
            n.kind(),
            "identifier" | "shorthand_property_identifier_pattern"
        ) && support::text(n, src) == name
        {
            let Some(p) = n.parent() else {
                return false;
            };
            if (p.kind() == "new_expression" && p.child_by_field_name("constructor") == Some(n))
                || (p.kind() == "call" && p.child_by_field_name("function") == Some(n))
            {
                constructors.push(p);
            } else if d.path == ty.path
                && p.kind() == "attribute"
                && p.child_by_field_name("object") == Some(n)
                && p.parent().is_some_and(|up| {
                    (up.kind() == "call" && up.child_by_field_name("function") == Some(p))
                        || (up.kind() == "assignment"
                            && up.child_by_field_name("right") == Some(p)
                            && up
                                .child_by_field_name("left")
                                .is_some_and(|lhs| lhs.kind() == "identifier"))
                })
            {
                // Calling or binding a method alongside construction is a read.
                if let Some(member) = p.child_by_field_name("attribute") {
                    reads.push((support::text(member, src), member.start_position().row + 1));
                }
            } else if !matches!(
                p.kind(),
                "type" | "generic_type" | "type_annotation" | "subscript"
            ) {
                return false;
            }
        }
        todo.extend(n.named_children(&mut cursor));
    }
    if constructors.is_empty() || !module_class(ty, d.path != ty.path) {
        return false;
    }
    if d.path == ty.path {
        if !reads.is_empty() {
            if let Some(rows) = out
                .iter()
                .find(|h| Path::new(&h.file) == d.path.as_path() && h.lines == d.lines)
                .and_then(|h| within::visible(h, d))
            {
                qualified.extend(
                    reads
                        .into_iter()
                        .filter(|(_, row)| rows.contains(row))
                        .map(|(k, _)| k.to_owned()),
                );
            }
            return !qualified.is_empty();
        }
        return true;
    }
    let Some((src, tree)) = d.snapshot() else {
        return false;
    };
    if related::commonjs::binding(tree.root_node(), src, name, &d.path, allowed, true)
        .is_some_and(|(target, direct)| direct && target == *ty.path)
    {
        return true;
    }
    if !related::resolve(&d.path, allowed, tree.root_node(), src)
        .iter()
        .any(|b| b.local == name && b.symbol == name && b.file == *ty.path)
    {
        return false;
    }
    let rows: HashSet<_> = out
        .iter()
        .filter(|h| {
            Path::new(&h.file) == d.path.as_path()
                && h.lines == d.lines
                && h.context_role != Some(ContextRole::Alternative)
        })
        .filter_map(|h| within::visible(h, d))
        .flatten()
        .collect();
    if !exports::visible_constructor(tree.root_node(), src, name, &rows) {
        return false;
    }
    let Some((target, tree)) = ty.snapshot() else {
        return false;
    };
    let Some(class) = exports::verified_class(tree.root_node(), target, name) else {
        return false;
    };
    exports::snippet(&ty.path, target, class, class).is_some()
        || (constructors.len() <= 16
            && constructors
                .into_iter()
                .any(|call| receiver_read(call, &identifiers, src, &rows).is_some()))
}

// A nested class, a second field-only declaration, or a module rebinding
// can shadow the only type that contributed method candidates.
fn module_class(d: &Candidate, imported: bool) -> bool {
    let Some((src, tree)) = d.snapshot() else {
        return false;
    };
    let root = tree.root_node();
    let name = owner(d);
    let mut cursor = root.walk();
    let mut decls = root
        .named_children(&mut cursor)
        .map(support::unwrap_declaration)
        .filter(|n| {
            n.child_by_field_name("name")
                .is_some_and(|id| support::text(id, src) == name)
        });
    let Some(class) = decls.next() else {
        return false;
    };
    if support::range(class) != d.owner_range
        || decls.next().is_some()
        || support::conditional_name(root, src, &[name])
    {
        return false;
    }
    if root.kind() == "module"
        && src.contains('*')
        && src.match_indices('*').any(|(i, _)| {
            root.named_descendant_for_byte_range(i, i + 1)
                .is_some_and(|n| n.kind() == "wildcard_import")
        })
    {
        return false;
    }
    if imported && root.kind() == "program" {
        // Named ESM imports must point to the exported declaration. A
        // private class can share its name with a public re-export.
        let named = class.parent().is_some_and(|stmt| {
            stmt.kind() == "export_statement"
                && !stmt
                    .children(&mut stmt.walk())
                    .any(|n| n.kind() == "default")
        });
        let common = related::commonjs::export_value(root, src)
            .is_some_and(|id| id.kind() == "identifier" && support::text(id, src) == name);
        if !named && !common {
            return false;
        }
    }
    let mut shadowed = false;
    support::visit_module_bindings(root, src, |word, _| shadowed |= word == name);
    !shadowed
}

pub(super) fn method(d: &Candidate) -> Option<(Node<'_>, &str)> {
    declaration_node(d).filter(|(node, _)| !node.has_error())
}

/// A display-only preview may verify a declaration and body separately.
/// All owner and call resolution must still go through `method`.
pub(super) fn declaration_node(d: &Candidate) -> Option<(Node<'_>, &str)> {
    let (src, tree) = d.snapshot()?;
    // Use the stored identifier position. Scanning the whole root once
    // per method is quadratic for a class near the end of a large file.
    let pos = tree_sitter::Point::new(d.name_row, d.name_column);
    let id = tree
        .root_node()
        .named_descendant_for_point_range(pos, pos)?;
    let n = std::iter::successors(id.parent(), |n| n.parent())
        .find(|n| function_name(*n).is_some_and(|name| name.start_position() == pos))?;
    if support::range(wrapper(n)) != d.lines
        || support::text(function_name(n)?, src) != d.name
        || evidence::owner(n, src).1 != d.owner_range
    {
        return None;
    }
    Some((n, src))
}

pub(super) fn member_hit(d: &Candidate, intent: &Intent) -> Option<SearchResult> {
    member_preserving(d, intent, &[])
}

pub(super) fn member_preserving(
    d: &Candidate,
    intent: &Intent,
    required: &[usize],
) -> Option<SearchResult> {
    if !navigation::readable(d, d.lines, false) {
        return None;
    }
    let (node, src) = method(d)?;
    let code = support::text(wrapper(node), src);
    // Only a complete declaration on its own lines can replace lexical
    // hits. Re-check the original bytes before using saved match rows.
    if !required.is_empty()
        && (code != d.code
            || !super::super::search_output::completion::isolated(wrapper(node), src))
    {
        return None;
    }
    if code.lines().count() != d.lines.1 - d.lines.0 + 1 {
        return None;
    }
    let mut h = result(d, ContextRole::Support, intent);
    h.code = code.to_owned();
    super::super::search_output::prepared_lines(&h)
        .all(|(n, _)| n.is_some())
        .then_some(())?;
    if d.lines.1 - d.lines.0 >= FULL_LINES || code.len() > FULL_BYTES {
        return selector::slice_preserving(&h, intent, false, required)
            .filter(|s| s.code.len() <= FULL_BYTES);
    }
    Some(h)
}

fn operands<'a>(options: &'a SearchOptions<'_>) -> Option<Vec<&'a str>> {
    let [query] = options.queries else {
        return None;
    };
    if options.session.is_none()
        || options.lsp
        || options.reranker != "bm25"
        || options.exact
        || options.dry_run
        || options.no_merge
        || query.len() > 2048
    {
        return None;
    }
    let names: Vec<_> = query.split_whitespace().collect();
    if !(2..=5).contains(&names.len()) || !names.iter().all(|n| pair::operand(n)) {
        return None;
    }
    Some(names)
}

pub(super) fn reserve(docs: &mut Vec<Candidate>, options: &SearchOptions<'_>) -> Vec<Candidate> {
    let Some(names) = operands(options) else {
        docs.retain(|d| d.eligible);
        return Vec::new();
    };
    docs.extract_if(.., |d| !d.eligible)
        .filter(|d| !d.test && !d.lexical_owner && names.contains(&owner(d)))
        .collect()
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    unranked: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) {
    let Some(names) = operands(options) else {
        return;
    };
    if out.is_empty() || out.len() >= options.max_results.unwrap_or(usize::MAX) {
        return;
    }
    complete_reads(out, docs, unranked, &names, intent, options, allowed);
    let all = || docs.iter().chain(unranked);
    let mut pool = all().filter(|d| {
        !d.test && !d.lexical_owner && !d.owner.is_empty() && names.contains(&owner(d))
    });
    let Some(ty) = pool.next() else {
        return;
    };
    if !allowed.contains(ty.path.as_ref()) || pool.any(|m| !same_owner(m, ty)) {
        return;
    }
    let anchors: Vec<_> = docs
        .iter()
        .filter(|d| {
            d.eligible
                && !d.test
                && !d.lexical_owner
                && !d.ambiguous
                && names.contains(&d.name.as_str())
                && shown(out, d)
        })
        .filter_map(|d| {
            let mut qualified = HashSet::new();
            anchored(d, ty, allowed, out, &mut qualified).then_some((d, qualified))
        })
        .collect();
    if anchors.is_empty()
        && (!matches!(ty.kind.as_str(), "method" | "method_definition")
            || !out.iter().any(|h| h.code.contains("new")))
    {
        return;
    }
    let members: Vec<_> = all()
        .filter(|d| !d.test && !d.ambiguous && same_owner(d, ty))
        .take(97)
        .collect();
    if members.len() > 96 {
        return;
    }
    let mut constructors = members
        .iter()
        .copied()
        .filter(|d| initialize::initializer(d) || d.kind == "method" && d.name == "initialize");
    let init = constructors.next();
    if constructors.next().is_some() {
        return;
    }
    if anchors.is_empty() {
        if let Some(pair) =
            init.and_then(|i| state_pair(out, docs, &members, i, intent, options, allowed))
        {
            roots::refresh_reads(out, &pair);
            out.extend(pair);
        }
        return;
    }
    if let Some(h) = init.and_then(|d| member_hit(d, intent)) {
        insert(out, h, options, &names, docs, ty);
    }
    // If the question specifies operations on this owner, avoid filling
    // the result with other users of the same fields.
    if anchors.iter().any(|(d, _)| same_owner(d, ty)) {
        return;
    }
    let mut fields = HashSet::new();
    let mut visible_methods = HashSet::new();
    for d in members.iter().copied().filter(|d| covered(out, d)) {
        visible_methods.insert(d.name.as_str());
        if let Some(info) = behavior(d) {
            fields.extend(info.fields);
        }
    }
    let member_names: Vec<_> = members.iter().map(|m| m.name.as_str()).collect();
    let mut calls = HashSet::new();
    let mut qualified = HashSet::new();
    for (d, reads) in &anchors {
        // A qualified access establishes exactly this method. Other names
        // may be local variables or methods of unrelated receivers.
        if !reads.is_empty() {
            qualified.extend(reads.iter().map(String::as_str));
            continue;
        }
        for (_, i) in navigation::occurrences(d, &member_names, true) {
            calls.insert(member_names[i]);
        }
    }
    let mut choices = Vec::new();
    for &d in &members {
        if covered(out, d) || d.static_method || d.lines.1 - d.lines.0 >= FULL_LINES {
            continue;
        }
        let Some(info) = behavior(d) else {
            continue;
        };
        let shared = info.fields.intersection(&fields).count();
        let explicit = names.contains(&d.name.as_str())
            || calls.contains(d.name.as_str())
            || qualified.contains(d.name.as_str());
        let forwarding = d.lines.1 - d.lines.0 < 6
            && info
                .fields
                .iter()
                .any(|k| visible_methods.contains(k.as_str()));
        let writes = info.writes.intersection(&fields).count();
        if !explicit
            && !forwarding
            && (shared == 0 || !info.guarded && writes == 0 && d.lines.1 - d.lines.0 > 3)
        {
            continue;
        }
        let priority = (
            explicit,
            forwarding,
            info.guarded && writes > 0,
            writes > 0,
            shared,
            info.guarded,
            std::cmp::Reverse(d.lines.1 - d.lines.0),
            std::cmp::Reverse(d.lines.0),
        );
        choices.push((priority, d));
    }
    choices.sort_by_key(|(priority, _)| std::cmp::Reverse(*priority));
    let mut room = 700;
    let mut added = 0;
    for (_, d) in choices {
        let Some(hit) = member_hit(d, intent) else {
            continue;
        };
        let cost = count_block_tokens(&hit.code);
        if cost > room {
            continue;
        }
        if insert(out, hit, options, &names, docs, ty) {
            room -= cost;
            added += 1;
            if added >= 3 {
                return;
            }
        }
    }
    // Only expand a visible, qualified reference to a method on this class.
    // The optional sibling must fit without displacing existing evidence.
    for &d in &members {
        if !qualified.contains(d.name.as_str())
            || !returns_owner(d)
            || !out.iter().any(|h| {
                Path::new(&h.file) == d.path.as_path()
                    && h.lines == d.lines
                    && h.context_role != Some(ContextRole::Focused)
                    && !h.code.contains(" omitted ...")
                    && h.code.lines().count() == d.lines.1 - d.lines.0 + 1
            })
        {
            continue;
        }
        for target in returning_calls(d, &members) {
            if added >= 3 || out.len() >= options.max_results.unwrap_or(usize::MAX) {
                return;
            }
            if out
                .iter()
                .any(|h| roots::overlaps(h, &target.path, target.lines))
            {
                continue;
            }
            let Some(mut hit) = member_hit(target, intent) else {
                continue;
            };
            let cost = count_block_tokens(&hit.code);
            if cost > room || !fits_page(out, None, &hit.code, options) {
                continue;
            }
            hit.context_role = Some(ContextRole::Related);
            roots::refresh_reads(out, std::slice::from_ref(&hit));
            out.push(hit);
            room -= cost;
            added += 1;
        }
    }
}

// A named type can be visible only at construction. A small initializer
// and a single operation reading its fields are useful together. This is
// related source, never evidence that this instance executes that method.
fn state_pair(
    out: &[SearchResult],
    docs: &[Candidate],
    members: &[&Candidate],
    init: &Candidate,
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) -> Option<[SearchResult; 2]> {
    let [query] = options.queries else {
        return None;
    };
    if !matches!(init.kind.as_str(), "method" | "method_definition")
        || init.owner_range.1 - init.owner_range.0 >= FULL_LINES
        || out.len() + 2 > options.max_results.unwrap_or(usize::MAX)
        || out
            .iter()
            .any(|h| roots::overlaps(h, &init.path, init.owner_range))
    {
        return None;
    }
    let written = behavior(init)?.writes;
    if written.len() < 2 {
        return None;
    }
    let mut reader = None;
    for d in members.iter().copied() {
        if d.static_method || d.lines == init.lines {
            continue;
        }
        let info = behavior(d)?;
        let mut shared = info
            .fields
            .intersection(&written)
            .filter(|k| !info.writes.contains(*k));
        if shared.clone().take(2).count() < 2 {
            continue;
        }
        let requested = shared.any(|k| {
            query
                .split_whitespace()
                .any(|w| w == k.trim_start_matches('_'))
        }) || term_mask(&d.name, &intent.terms) != 0;
        if requested && reader.replace(d).is_some() {
            return None;
        }
    }
    let reader = reader?;
    let (src, tree) = init.snapshot()?;
    let class = method(init)?.0.parent()?.parent()?;
    if support::range(class) != init.owner_range
        || class.has_error()
        || tree.root_node().has_error()
        || class.child_by_field_name("superclass").is_some()
        || related::commonjs::named(class).any(|n| n.kind() == "class_heritage")
        || !docs.iter().filter(|d| shown(out, d)).take(8).any(|d| {
            !d.test && !d.ambiguous && constructed(out, d, init, class, src, allowed) == Some(true)
        })
    {
        return None;
    }
    let mut first = member_hit(init, intent)?;
    let mut next = member_hit(reader, intent)?;
    // Include the class declaration when only trivia intervenes.
    let constructor = method(init)?.0;
    if related::commonjs::named(constructor.parent()?).find(|n| !n.is_extra()) == Some(constructor)
        && init.lines.0 > init.owner_range.0
    {
        first.lines.0 = init.owner_range.0;
        first.code = src
            .lines()
            .skip(first.lines.0 - 1)
            .take(first.lines.1 - first.lines.0 + 1)
            .collect::<Vec<_>>()
            .join("\n");
    }
    first.context_role = Some(ContextRole::Related);
    next.context_role = Some(ContextRole::Related);
    let code = format!("{}\n{}", first.code, next.code);
    (count_block_tokens(&code) <= 600 && fits_page(out, None, &code, options))
        .then_some([first, next])
}

fn constructed(
    out: &[SearchResult],
    d: &Candidate,
    init: &Candidate,
    class: Node<'_>,
    target: &str,
    allowed: &HashSet<PathBuf>,
) -> Option<bool> {
    use related::commonjs::named;
    let (n, src) = method(d)?;
    let rows = within::visible(
        out.iter()
            .find(|h| Path::new(&h.file) == d.path.as_path() && h.lines == d.lines)?,
        d,
    )?;
    let mut todo = vec![n.child_by_field_name("body")?];
    while let Some(node) = todo.pop() {
        if within::nested_function(node) || node.kind().contains("class") {
            continue;
        }
        todo.extend(named(node));
        if !rows.contains(&support::range(node).0) {
            continue;
        }
        let resolved = match (init.kind.as_str(), node.kind()) {
            ("method", "call") => ruby_creation(d, init, node, class, src, target, allowed),
            ("method_definition", "new_expression") => {
                js_creation(d, init, node, class, src, target, allowed)
            }
            _ => None,
        };
        if resolved == Some(true) {
            return Some(true);
        }
    }
    None
}

fn ruby_scope<'a>(mut node: Node<'_>, src: &'a str) -> Option<Vec<(&'static str, &'a str)>> {
    let mut scope = Vec::new();
    while let Some(p) = node.parent() {
        match p.kind() {
            "class" | "module" => {
                scope.push((p.kind(), support::text(p.child_by_field_name("name")?, src)))
            }
            "program" => return Some(scope),
            "body_statement" => (),
            _ => return None,
        }
        node = p;
    }
    None
}

// Ruby constants are lexical. For a reopened namespace in a second file,
// require an explicit literal load from the caller's directory.
fn ruby_creation(
    d: &Candidate,
    init: &Candidate,
    node: Node<'_>,
    class: Node<'_>,
    src: &str,
    target: &str,
    allowed: &HashSet<PathBuf>,
) -> Option<bool> {
    use related::commonjs::{named, single};
    use support::text;
    let receiver = node.child_by_field_name("receiver")?;
    if receiver.kind() != "constant"
        || text(receiver, src) != owner(init)
        || text(node.child_by_field_name("method")?, src) != "new"
        || ruby_scope(class, target)? != ruby_scope(method(d)?.0, src)?
    {
        return None;
    }
    let root = d.snapshot()?.1.root_node();
    if root.has_error() {
        return None;
    }
    for (tree, code) in [(root, src), (init.snapshot()?.1.root_node(), target)] {
        let mut todo = vec![tree];
        while let Some(n) = todo.pop() {
            if matches!(n.kind(), "assignment" | "operator_assignment")
                && n.child_by_field_name("left")
                    .is_some_and(|k| text(k, code).rsplit("::").next() == Some(owner(init)))
            {
                return None;
            }
            todo.extend(named(n));
        }
    }
    if d.path == init.path {
        return Some(true);
    }
    let path = d.path.parent()?;
    let loaded = single(named(root).filter_map(|stmt| {
        if stmt.kind() != "call"
            || stmt.child_by_field_name("receiver").is_some()
            || !matches!(
                text(stmt.child_by_field_name("method")?, src),
                "require" | "require_relative"
            )
        {
            return None;
        }
        let arg = single(named(stmt.child_by_field_name("arguments")?))?;
        if arg.kind() != "string" || named(arg).any(|n| n.kind() != "string_content") {
            return None;
        }
        let spec = text(arg, src).trim_matches(['\'', '"']);
        if Path::new(spec).is_absolute()
            || Path::new(spec).extension().is_some_and(|ext| ext != "rb")
        {
            return None;
        }
        let file = path.join(spec).with_extension("rb");
        (file == *init.path && allowed.contains(&file) && related::direct_path(&d.path, &file))
            .then_some(file)
    }))?;
    Some(loaded == *init.path)
}

fn js_creation(
    d: &Candidate,
    init: &Candidate,
    node: Node<'_>,
    class: Node<'_>,
    src: &str,
    target: &str,
    allowed: &HashSet<PathBuf>,
) -> Option<bool> {
    use related::commonjs::{base_import, binding, exported_member, named};
    use support::text;
    let ctor = node.child_by_field_name("constructor")?;
    let root = d.snapshot()?.1.root_node();
    let name = owner(init);
    if root.has_error() || !module_class(init, false) || !related::direct_path(&d.path, &init.path)
    {
        return None;
    }
    if ctor.kind() == "member_expression" {
        let import = base_import(&d.path, allowed, root, src, ctor)?;
        let export = exported_member(class.parent()?, target, &import.symbol)?;
        return Some(
            import.file == *init.path
                && export.kind() == "identifier"
                && text(export, target) == name,
        );
    }
    if ctor.kind() != "identifier" {
        return None;
    }
    let id = text(ctor, src);
    if let Some((path, direct)) = binding(root, src, id, &d.path, allowed, true) {
        let value = related::commonjs::export_value(class.parent()?, target)?;
        return Some(
            direct
                && path == *init.path
                && value.kind() == "identifier"
                && text(value, target) == name,
        );
    }
    let import = related::resolve(&d.path, allowed, root, src)
        .into_iter()
        .find(|b| b.local == id && b.file == *init.path)?;
    let export = class.parent()?;
    if export.kind() != "export_statement"
        || (import.symbol != name && import.symbol != "default")
        || export
            .children(&mut export.walk())
            .any(|n| n.kind() == "default")
            != (import.symbol == "default")
    {
        return None;
    }
    let mut todo = vec![root];
    while let Some(n) = todo.pop() {
        if matches!(
            n.kind(),
            "identifier"
                | "shorthand_property_identifier_pattern"
                | "shorthand_property_identifier"
        ) && text(n, src) == id
        {
            let up = n.parent()?;
            if !(matches!(up.kind(), "import_clause" | "import_specifier")
                || up.kind() == "new_expression"
                    && up.child_by_field_name("constructor") == Some(n))
            {
                return None;
            }
        }
        todo.extend(named(n));
    }
    Some(true)
}

// Follow receiver state only within a verified declaration. An indexed write
// (e.g. self.items[k] = v) participates through its receiver field.
#[derive(Default)]
struct Behavior {
    fields: HashSet<String>,
    guarded: bool,
    writes: HashSet<String>,
}
fn behavior(d: &Candidate) -> Option<Behavior> {
    use support::text;
    let (node, src) = method(d)?;
    let body = node.child_by_field_name("body")?;
    let receiver = node
        .child_by_field_name("receiver")
        .and_then(|r| r.named_child(0))
        .and_then(|r| r.child_by_field_name("name"))
        .map(|r| text(r, src));
    let mut info = Behavior::default();
    let mut todo = vec![body];
    let mut cursor = body.walk();
    while let Some(n) = todo.pop() {
        let kind = n.kind();
        if n != body
            && (within::nested_function(n)
                || kind.contains("class")
                || kind.contains("comment")
                || kind.contains("string"))
        {
            continue;
        }
        info.guarded |= super::super::search_output::is_guard(kind);
        let key = match kind {
            "selector_expression"
                if Some(text(n.child_by_field_name("operand")?, src)) == receiver =>
            {
                Some(text(n.child_by_field_name("field")?, src))
            }
            "field_expression" if text(n.child_by_field_name("value")?, src) == "self" => {
                Some(text(n.child_by_field_name("field")?, src))
            }
            _ => paired_state::field(n, src, node.kind() == "function_definition"),
        };
        if let Some(k) = key {
            info.fields.insert(k.to_owned());
            let mut target = n;
            while let Some(up) = target.parent() {
                if matches!(
                    up.kind(),
                    "subscript" | "subscript_expression" | "element_reference" | "expression_list"
                ) && up.named_child(0) == Some(target)
                {
                    target = up;
                } else {
                    if up.kind().contains("assignment")
                        && up.child_by_field_name("left") == Some(target)
                    {
                        info.writes.insert(k.to_owned());
                    }
                    break;
                }
            }
        }
        todo.extend(n.named_children(&mut cursor));
    }
    Some(info)
}

// Replace only contained previews. When the page is full, preserve the
// entire requested owner and named operations ahead of unrelated support.
fn insert(
    out: &mut Vec<SearchResult>,
    h: SearchResult,
    options: &SearchOptions<'_>,
    names: &[&str],
    docs: &[Candidate],
    ty: &Candidate,
) -> bool {
    if out.len() >= options.max_results.unwrap_or(usize::MAX) {
        return false;
    }
    let mut remove = vec![false; out.len()];
    let mut spare = Vec::new();
    for (i, r) in out.iter().enumerate() {
        let disposable =
            i > 0 && r.context_role == Some(ContextRole::Support) && r.call_site.is_none();
        if r.file == h.file && r.lines.0 <= h.lines.1 && r.lines.1 >= h.lines.0 {
            if !disposable
                || r.lines.0 < h.lines.0
                || r.lines.1 > h.lines.1
                || r.lines == h.lines
                || h.code.contains(" omitted ...")
            {
                return false;
            }
            remove[i] = true;
        } else if disposable
            && !(r.file == h.file && r.lines.0 >= ty.owner_range.0 && r.lines.1 <= ty.owner_range.1)
            && !docs.iter().any(|d| {
                d.lines.0 == r.lines.0
                    && names.contains(&d.name.as_str())
                    && d.path.as_path() == Path::new(&r.file)
            })
        {
            spare.push(i);
        }
    }
    let size = |s: &str| (s.len(), count_block_tokens(s));
    let mut total = size(&h.code);
    for (r, skip) in out.iter().zip(&remove) {
        if !skip {
            let cost = size(&r.code);
            total.0 += cost.0;
            total.1 += cost.1;
        }
    }
    while options.max_bytes.is_some_and(|n| n < total.0)
        || options.max_tokens.is_some_and(|n| n < total.1)
    {
        let Some(i) = spare.pop() else {
            return false;
        };
        remove[i] = true;
        let cost = size(&out[i].code);
        total.0 -= cost.0;
        total.1 -= cost.1;
    }
    let mut drop = remove.into_iter();
    out.retain(|_| drop.next() == Some(false));
    roots::refresh_reads(out, std::slice::from_ref(&h));
    out.insert(1, h);
    true
}

// Collect only syntax that explicitly binds the two identifiers. Neither
// two words on one line nor a field with the type's name proves a link.
fn links<'a>(d: &'a Candidate, mut visit: impl FnMut(&'a str, Option<&'a str>)) {
    let Some((node, src)) = method(d) else { return };
    let Some(body) = node.child_by_field_name("body") else {
        return;
    };
    if node.child_by_field_name("type_parameters").is_some()
        || std::iter::successors(node.parent(), |p| p.parent()).any(|p| p.kind() == "mod_item")
    {
        return;
    }
    let mut found = Vec::new();
    let mut todo = vec![body];
    let mut cursor = body.walk();
    while let Some(n) = todo.pop() {
        if n != body && within::nested_function(n) {
            continue;
        }
        match n.kind() {
            "type_declaration" | "type_item" | "struct_item" | "enum_item" | "mod_item"
            | "use_declaration" => return,
            "composite_literal" | "struct_expression" => {
                if let Some(ty) = n
                    .child_by_field_name("type")
                    .or_else(|| n.child_by_field_name("name"))
                {
                    if ty.kind() == "type_identifier" {
                        found.push((support::text(ty, src), None));
                    }
                }
            }
            "call_expression" => {
                if let Some(call) = n
                    .child_by_field_name("function")
                    .filter(|f| f.kind() == "scoped_identifier")
                {
                    if let (Some(path), Some(name)) = (
                        call.child_by_field_name("path"),
                        call.child_by_field_name("name"),
                    ) {
                        found.push((support::text(path, src), Some(support::text(name, src))));
                    }
                }
            }
            _ => {}
        }
        todo.extend(n.named_children(&mut cursor));
    }
    for (ty, call) in found {
        visit(ty, call);
    }
}

// A pair of identifiers can already have an exact read or alternative
// attached. Show the source when a second identifier resolves the choice.
// This reveals a candidate and makes no assertion about dispatch.
fn complete_reads(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    unranked: &[Candidate],
    names: &[&str],
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) {
    use crate::models::DeferredRead;
    let Some(primary) = out.first() else {
        return;
    };
    if names.len() < 3 {
        return;
    }
    // Restrict this expansion to a type explicitly requested alongside
    // another operation. Plain operation lists have their own policy.
    let owners: Vec<_> = names
        .iter()
        .copied()
        .filter(|n| {
            docs.iter()
                .any(|d| !d.test && !d.lexical_owner && owner(d) == *n)
        })
        .collect();
    if owners.is_empty() {
        return;
    }
    let mut calls = HashSet::new();
    for root in docs
        .iter()
        .filter(|d| !d.test && !d.ambiguous && covered(out, d))
    {
        let Some((src, tree)) = root.snapshot() else {
            continue;
        };
        let mut bindings = HashMap::new();
        links(root, |path, name| {
            let ty = path.rsplit("::").next().unwrap_or(path);
            if let Some(name) = name.filter(|_| owners.contains(&ty)) {
                let file = bindings.entry(path).or_insert_with(|| {
                    related::rust_owner_path(&root.path, allowed, tree.root_node(), src, path)
                });
                if let Some(file) = file {
                    calls.insert((ty, name, file.clone()));
                }
            }
        });
    }
    let mut choices = Vec::new();
    for d in docs.iter().filter(|d| {
        !d.ambiguous
            && !d.test
            && d.eligible
            && !d.lexical_owner
            && d.lines.1 - d.lines.0 < FULL_LINES
            && (names.contains(&d.name.as_str()) || owners.contains(&owner(d)))
            && allowed.contains(d.path.as_ref())
    }) {
        let alt = out.iter().position(|r| {
            r.context_role == Some(ContextRole::Alternative)
                && r.lines.0 == d.lines.0
                && Path::new(&r.file) == d.path.as_path()
                && r.code.strip_suffix(" …") == Some(d.signature.as_str())
        });
        let requested = primary.deferred_reads.iter().any(|read| {
            let DeferredRead::Candidate {
                target,
                range,
                reason: "requested type" | "requested",
                paired: false,
                ..
            } = read
            else {
                return false;
            };
            *range == d.lines && Path::new(target) == d.path.as_path()
        });
        if alt.is_none() && !requested {
            continue;
        }
        let linked = if owners.contains(&owner(d)) {
            // A qualified call still cannot choose between two implementations.
            calls.contains(&(owner(d), d.name.as_str(), (*d.path).clone()))
                && !docs.iter().chain(unranked).any(|other| {
                    !other.test
                        && owner(other) == owner(d)
                        && other.name == d.name
                        && (other.path != d.path || other.lines != d.lines)
                })
        } else {
            // A literal in a requested factory may construct the same
            // type as a visible method even if the factory has another owner.
            let mut found = false;
            links(d, |ty, name| {
                if name.is_none() && owners.contains(&ty) {
                    found |= docs.iter().any(|m| {
                        !m.test
                            && !m.ambiguous
                            && !m.lexical_owner
                            && m.path == d.path
                            && owner(m) == ty
                            && names.contains(&m.name.as_str())
                            && shown(out, m)
                    });
                }
            });
            found
        };
        if linked {
            choices.push((d, alt));
        }
    }
    let mut room = 500;
    for (d, alt) in choices {
        let Some(mut hit) = member_hit(d, intent) else {
            continue;
        };
        let cost = count_block_tokens(&hit.code);
        if cost > room
            || alt.is_none() && out.len() >= options.max_results.unwrap_or(usize::MAX)
            || !fits_page(out, alt, &hit.code, options)
            || out.iter().enumerate().any(|(i, r)| {
                Some(i) != alt
                    && r.file == hit.file
                    && r.lines.0 <= hit.lines.1
                    && r.lines.1 >= hit.lines.0
            })
        {
            continue;
        }
        hit.context_role = Some(ContextRole::Related);
        roots::refresh_reads(out, std::slice::from_ref(&hit));
        if let Some(i) = alt {
            out[i] = hit;
        } else {
            out.push(hit);
        }
        room -= cost;
    }
}

fn returns_owner(d: &Candidate) -> bool {
    method(d).is_some_and(|(node, src)| {
        node.kind() == "function_definition"
            && node
                .child_by_field_name("return_type")
                .is_some_and(|ty| support::text(ty, src).trim_matches(['"', '\'']) == owner(d))
    })
}

// Follow an annotated fluent chain from self or a local callback whose
// declared result is this class. A matching method name alone is ambiguous.
fn returning_calls<'a>(d: &Candidate, members: &[&'a Candidate]) -> Vec<&'a Candidate> {
    use support::text;
    let Some((node, src)) = method(d) else {
        return Vec::new();
    };
    let Some(body) = node.child_by_field_name("body") else {
        return Vec::new();
    };
    let refs = support::references(node, src, None);
    let mut results = Vec::new();
    let mut callbacks = HashMap::new();
    let mut invalid = HashSet::new();
    let mut receivers = Vec::new();
    let mut todo = vec![body];
    let mut cursor = body.walk();
    while let Some(n) = todo.pop() {
        if within::nested_function(n) || n.kind().contains("class") || n.kind().contains("string") {
            continue;
        }
        todo.extend(n.named_children(&mut cursor));
        if n.kind() != "identifier" {
            continue;
        }
        let Some(p) = n.parent() else { continue };
        let id = text(n, src);
        if id == "self" && p.kind() == "attribute" && p.child_by_field_name("object") == Some(n) {
            if p.child_by_field_name("attribute")
                .is_some_and(|a| refs.get(&(text(a, src), true)) == Some(&true))
            {
                receivers.push((n, None));
            }
        } else if p.kind() == "assignment"
            && p.child_by_field_name("left") == Some(n)
            && callback_result(p, src) == Some(owner(d))
        {
            if callbacks.insert(id, p.end_byte()).is_some() {
                invalid.insert(id);
            }
        } else if p.kind() == "call" && p.child_by_field_name("function") == Some(n) {
            receivers.push((p, Some(id)));
        } else if p.kind() != "comparison_operator" {
            // Unknown uses include loop targets, destructuring, writes
            // and captures. A later binding also invalidates the chain.
            invalid.insert(id);
        }
    }
    for (n, callback) in receivers.into_iter().rev() {
        if callback.is_some_and(|id| {
            invalid.contains(id) || callbacks.get(id).is_none_or(|end| *end >= n.start_byte())
        }) {
            continue;
        }
        let mut object = n;
        while let Some(attr) = object
            .parent()
            .filter(|a| a.kind() == "attribute" && a.child_by_field_name("object") == Some(object))
        {
            let Some(call) = attr
                .parent()
                .filter(|c| c.kind() == "call" && c.child_by_field_name("function") == Some(attr))
            else {
                break;
            };
            let Some(name) = attr.child_by_field_name("attribute") else {
                break;
            };
            let mut found = members
                .iter()
                .copied()
                .filter(|m| m.name == text(name, src));
            let Some(next) = found.next() else { break };
            if found.next().is_some()
                || next.static_method
                || next.lines.1 - next.lines.0 >= FULL_LINES
                || !returns_owner(next)
            {
                break;
            }
            results.push(next);
            object = call;
        }
    }
    results
}

fn callback_result<'a>(assignment: Node<'_>, src: &'a str) -> Option<&'a str> {
    use support::text;
    let mut ty = assignment.child_by_field_name("type")?.named_child(0)?;
    if text(ty.named_child(0)?, src) == "Optional" {
        ty = ty.named_child(1)?.named_child(0)?.named_child(0)?;
    }
    if ty.kind() != "generic_type" || text(ty.named_child(0)?, src) != "Callable" {
        return None;
    }
    let args = ty.named_child(1)?;
    (args.named_child_count() == 2)
        .then_some(text(args.named_child(1)?, src).trim_matches(['"', '\'']))
}

// A Python callable presents two operations under a single public name.
// Only use methods already ranked in the same unambiguous module class.
// Never infer through a base class or expand a call site into a new file.
pub(super) fn callable_example(
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) -> Option<Vec<SearchResult>> {
    let [query] = options.queries else {
        return None;
    };
    if !intent.question
        || intent.forced
        || intent.identifier.is_some()
        || options.lsp
        || options.dry_run
        || options.no_merge
        || options.max_results.is_some_and(|limit| limit < 3)
        || query.len() > 2048
    {
        return None;
    }
    let (name, clean) = examples::call_question(query)?;
    let terms = roots::words_of(&clean);
    if terms.iter().any(|&w| w != name && pair::distinctive(w))
        || clean
            .split_whitespace()
            .any(|s| s.trim_end_matches(['.', ',', '?', ';']).contains('.'))
    {
        return None;
    }
    let mut init = None;
    let mut apply = None;
    for d in docs {
        if d.name == name {
            return None;
        }
        if owner(d) != name {
            continue;
        }
        let slot = match d.name.as_str() {
            "__init__" => &mut init,
            "__call__" => &mut apply,
            _ => continue,
        };
        if d.ambiguous || d.test || slot.replace(d).is_some() {
            return None;
        }
    }
    let (init, apply) = (init?, apply?);
    if !allowed.contains(init.path.as_path())
        || docs
            .iter()
            .any(|d| owner(d) == name && (d.path != init.path || d.owner_range != init.owner_range))
        || !same_owner(init, apply)
        || !module_class(init, false)
    {
        return None;
    }
    let (ctor, src) = method(init)?;
    let body = wrapper(ctor).parent()?;
    let class = body.parent()?;
    if class.kind() != "class_definition"
        || class.has_error()
        || class.parent()?.kind() != "module"
        || support::range(class) != init.owner_range
        || class.start_position().row + 1 != body.start_position().row
    {
        return None;
    }
    let mut writes = HashSet::new();
    local_ops::python_writes(class.parent()?, src, &mut writes)?;
    local_ops::python_writes(body, src, &mut writes)?;
    if [name, "__call__", "__init__"]
        .iter()
        .any(|s| writes.contains(s))
    {
        return None;
    }
    // Avoid treating an unrelated member question as a request for
    // invocation. Require direct and unique methods in this class.
    let mut seen = HashSet::new();
    for child in body.named_children(&mut body.walk()) {
        let function = if child.kind() == "decorated_definition" {
            child.child_by_field_name("definition")?
        } else {
            child
        };
        let Some(id) = function.child_by_field_name("name") else {
            continue;
        };
        let key = support::text(id, src);
        if matches!(key, "__call__" | "__init__") {
            if function.kind() != "function_definition"
                || !seen.insert(key)
                || (function != child
                    && (child.named_child_count() != 2
                        || support::text(child.named_child(0)?, src) != "@override"))
            {
                return None;
            }
        } else if terms.contains(&key) || matches!(key, "__new__" | "__getattribute__") {
            return None;
        }
    }
    if seen.len() != 2 {
        return None;
    }
    let start = init.owner_range.0;
    let header = src.lines().nth(start.checked_sub(1)?)?;
    let mut out = vec![SearchResult {
        file: init.path.to_string_lossy().into_owned(),
        lines: (start, start),
        code: header.to_owned(),
        node_type: class.kind().into(),
        context_role: Some(ContextRole::Focused),
        ..Default::default()
    }];
    // Constructing a callable does not itself invoke the object. Keep a
    // construction question on the constructor unless it also asks about
    // applying the instance.
    let contains = |words: &[&str]| {
        terms
            .iter()
            .any(|term| words.iter().any(|w| term.eq_ignore_ascii_case(w)))
    };
    let init_only = contains(&["constructor", "construction", "initialization", "__init__"])
        && !contains(&[
            "call", "calls", "called", "callable", "invoke", "invoked", "__call__",
        ]);
    for d in std::iter::once(init).chain((!init_only).then_some(apply)) {
        let (mut hit, node) = (member_hit(d, intent)?, method(d)?.0);
        if wrapper(node).parent()? != body || !fits_page(&out, None, &hit.code, options) {
            return None;
        }
        hit.context_role = Some(ContextRole::Focused);
        out.push(hit);
    }
    roots::callable_support(&mut out, intent, options, allowed);
    Some(out)
}
