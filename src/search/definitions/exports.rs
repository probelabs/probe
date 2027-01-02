//! Some operations are defined by an export assignment, outside the function
//! index. Show the binding itself, without claiming runtime dispatch.
pub(super) mod entry;
use super::*;
use related::commonjs::{binding, export_value, named, single, unambiguous};
use support::{range, text};

// Only render complete statements on their own lines. A neighbouring
// declaration on the same row must not be copied or counted as covered.
pub(super) fn snippet(path: &Path, src: &str, first: Node, last: Node) -> Option<SearchResult> {
    let lines = (range(first).0, range(last).1);
    let code = src.get(first.start_byte()..last.end_byte())?;
    if lines.1.saturating_sub(lines.0) >= 32
        || code.len() > 2400
        || count_block_tokens(code) > 400
        || !src[..first.start_byte()]
            .rsplit('\n')
            .next()?
            .trim()
            .is_empty()
        || !src[last.end_byte()..].split('\n').next()?.trim().is_empty()
    {
        return None;
    }
    Some(SearchResult {
        file: path.to_string_lossy().into_owned(),
        lines,
        code: code.to_owned(),
        node_type: last.kind().into(),
        context_role: Some(ContextRole::Related),
        ..Default::default()
    })
}

// Ranking skips large bodies and nested callbacks. For the selected
// JavaScript hits use the same visible-call rule at every body size.
// A callback's import is context, not an edge of the enclosing function.
fn visible_import_calls<'a>(
    d: &'a Candidate,
    visible: &HashSet<usize>,
    names: &[&str],
) -> Vec<&'a str> {
    if d.code.len() > 96 * 1024 || !d.code.contains('(') {
        return Vec::new();
    }
    let Some((src, tree)) = d.snapshot() else {
        return Vec::new();
    };
    let imports: HashSet<_> = named(tree.root_node())
        .filter_map(related::commonjs::constant)
        .filter_map(|decl| {
            let id = decl.child_by_field_name("name")?;
            if id.kind() != "identifier" || !names.contains(&text(id, src)) {
                return None;
            }
            related::commonjs::relative_require(decl.child_by_field_name("value")?, src)?;
            Some(text(id, src))
        })
        .collect();
    if imports.is_empty() {
        return Vec::new();
    }
    d.with_body(|body, source| {
        let mut rows: Vec<_> = visible.iter().copied().collect();
        rows.sort_unstable();
        let mut calls = Vec::new();
        let mut stack = vec![body];
        let mut cursor = body.walk();
        while let Some(n) = stack.pop() {
            let (lo, hi) = range(n);
            if rows
                .get(rows.partition_point(|i| *i < lo))
                .is_none_or(|i| *i > hi)
            {
                continue;
            }
            if n.kind() == "identifier"
                && n.parent().is_some_and(|p| {
                    p.kind() == "call_expression" && p.child_by_field_name("function") == Some(n)
                })
            {
                if let Some(&id) = imports.get(text(n, source)) {
                    calls.push(id);
                }
            }
            stack.extend(n.named_children(&mut cursor));
        }
        calls.reverse();
        Some(calls)
    })
    .unwrap_or_default()
}

fn callable(d: &Candidate, name: &str, allowed: &HashSet<PathBuf>) -> Option<SearchResult> {
    let (src, tree) = d.snapshot()?;
    let (file, true) = binding(tree.root_node(), src, name, &d.path, allowed, false)? else {
        return None;
    };
    let (source, tree) = related::parse(&file)?;
    let export = export_value(tree.root_node(), &source)?;
    if !matches!(export.kind(), "function_expression" | "arrow_function") {
        return None;
    }
    let stmt = export.parent()?.parent()?;
    (stmt.kind() == "expression_statement" && stmt.parent()? == tree.root_node()).then_some(())?;
    snippet(&file, &source, stmt, stmt)
}

// Match unescaped, structured tags independent of quote style. Generic
// one-word values and diagnostic strings make poor registration keys.
fn tag<'a>(n: Node, src: &'a str) -> Option<&'a str> {
    if n.kind() != "string" {
        return None;
    }
    let raw = text(n, src);
    let value = raw.get(1..raw.len().checked_sub(1)?)?;
    ((8..=128).contains(&value.len())
        && !value.contains(['\\', '\'', '"'])
        && !value.contains(char::is_whitespace)
        && value
            .split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty())
            .nth(1)
            .is_some())
    .then_some(value)
}

// A visible case or equality discriminant can identify a factory registration
// even for prose questions which never mention the callback's exact name.
fn discriminants(d: &Candidate, visible: &HashSet<usize>, tags: &mut HashSet<String>) {
    d.with_body(|body, src| {
        let mut pending = vec![body];
        while let Some(n) = pending.pop() {
            if within::nested_function(n) {
                continue;
            }
            if n.kind() == "string" && visible.contains(&range(n).0) {
                let p = n.parent()?;
                let case = p.kind() == "switch_case" && p.child_by_field_name("value") == Some(n);
                let compared = p.kind() == "binary_expression"
                    && p.child_by_field_name("operator")
                        .is_some_and(|op| matches!(op.kind(), "==" | "==="))
                    && named(p)
                        .any(|other| matches!(other.kind(), "identifier" | "member_expression"));
                if case || compared {
                    if let Some(value) = tag(n, src) {
                        tags.insert(value.to_owned());
                        if tags.len() >= 16 {
                            break;
                        }
                    }
                }
            }
            pending.extend(named(n));
        }
        Some(())
    });
}

// Identify a top-level callback passed to an exported configuration. The
// callback must be requested together with another key or corroborated by
// a visible discriminant. No references nested in other functions qualify.
fn registration(
    d: &Candidate,
    names: &[&str],
    tags: &HashSet<String>,
) -> Option<(SearchResult, bool)> {
    let (src, tree) = d.snapshot()?;
    if src.len() > 192 * 1024 {
        return None;
    }
    let root = tree.root_node();
    let decl = support::focus_node(root, d.lines)?;
    if decl.parent()? != root || text(decl, src) != d.code {
        return None;
    }
    let value = export_value(root, src)?;
    let stmt = value.parent()?.parent()?;
    if stmt.kind() != "expression_statement" || stmt.parent()? != root {
        return None;
    }
    let (obj, tagged) = match value.kind() {
        "object" => (value, false),
        "new_expression" | "call_expression" => {
            let args = value.child_by_field_name("arguments")?;
            let obj = single(named(args).filter(|n| n.kind() == "object"))?;
            let tagged = named(args)
                .filter_map(|n| tag(n, src))
                .any(|s| tags.contains(s));
            (obj, tagged)
        }
        _ => return None,
    };
    let mut keys = HashSet::new();
    let mut callback = None;
    let mut requested_key = false;
    for pair in named(obj).filter(|n| n.kind() != "comment") {
        let (key, id) = match pair.kind() {
            "pair" => (
                pair.child_by_field_name("key")?,
                pair.child_by_field_name("value")?,
            ),
            "shorthand_property_identifier" => (pair, pair),
            _ => return None,
        };
        if !matches!(
            key.kind(),
            "property_identifier" | "shorthand_property_identifier"
        ) || !keys.insert(text(key, src))
        {
            return None;
        }
        if matches!(id.kind(), "identifier" | "shorthand_property_identifier")
            && text(id, src) == d.name
        {
            callback = Some(id);
        }
        let key = text(key, src);
        requested_key |= key != d.name && compound(key) && names.contains(&key);
    }
    let callback = callback?;
    if !(tagged || requested_key && names.contains(&d.name.as_str())) {
        return None;
    }
    let name = decl.child_by_field_name("name")?;
    if !unambiguous(root, src, |n, id| {
        id != d.name || n == name || n == callback
    }) {
        return None;
    }
    // A factory call can bind a callback even with shorthand arguments.
    // A plain list of names or aliases adds no configuration to a body
    // that is already visible. Leave the slot for a real registration.
    let configured = value.kind() != "object"
        || named(obj).any(|p| {
            p.kind() == "pair"
                && p.child_by_field_name("value")
                    .is_some_and(|v| v.kind() != "identifier")
        });
    // A function declaration is hoisted. Keep adjacent statements in
    // source order, or show the export alone if other code intervenes.
    let (first, last) = if decl.start_byte() < stmt.start_byte() {
        (decl, stmt)
    } else {
        (stmt, decl)
    };
    if src
        .get(first.end_byte()..last.start_byte())
        .is_some_and(|s| s.trim().is_empty())
    {
        snippet(&d.path, src, first, last)
    } else {
        snippet(&d.path, src, stmt, stmt)
    }
    .map(|hit| (hit, configured))
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
    allowed: &HashSet<PathBuf>,
) {
    let [query] = options.queries else { return };
    let names: Vec<_> = query
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '$')
        .filter(|s| !s.is_empty())
        .collect();
    let limit = options.max_results.unwrap_or(usize::MAX);
    if out.is_empty() || out.len() > limit || options.dry_run || names.len() < 3 {
        return;
    }
    let relevant = |d: &&Candidate| {
        d.eligible
            && !d.test
            && !d.lexical_owner
            && d.path.extension().is_some_and(|ext| ext == "js")
            && allowed.contains(&*d.path)
    };
    let pool = docs.iter().take(32).filter(relevant);
    let mut tags = HashSet::new();
    let mut checked = HashSet::new();
    for d in pool.clone().take(12) {
        let Some(h) = out.iter().find(|h| {
            Path::new(&h.file) == d.path.as_path()
                && h.lines == d.lines
                && h.context_role != Some(ContextRole::Alternative)
        }) else {
            continue;
        };
        let Some(visible) = within::visible(h, d) else {
            continue;
        };
        if out.len() < limit && checked.len() < 4 {
            for id in visible_import_calls(d, &visible, &names) {
                if checked.len() >= 4 {
                    break;
                }
                if !checked.insert((&d.path, id)) {
                    continue;
                }
                if let Some(hit) = callable(d, id, allowed) {
                    if !out.iter().any(|h| {
                        h.file == hit.file && h.lines.0 <= hit.lines.1 && hit.lines.0 <= h.lines.1
                    }) && fits_page(out, None, &hit.code, options)
                    {
                        out.push(hit);
                        return;
                    }
                }
            }
        }
        if tags.len() < 16 && d.code.len() <= 20000 && d.code.contains(['"', '\'']) {
            discriminants(d, &visible, &mut tags);
        }
    }
    // An exact callback must not lose its slot to functions that only
    // share a stem. Check each prospective discriminator file once before
    // spending an AST walk on its registration.
    let mut tagged_files = HashMap::new();
    let callbacks = pool.filter(|d| !d.ambiguous && d.kind == "function_declaration");
    let exact = callbacks
        .clone()
        .filter(|d| names.contains(&d.name.as_str()));
    let tagged = callbacks.filter(|d| {
        !tags.is_empty()
            && !names.contains(&d.name.as_str())
            && term_mask(&d.name, &intent.terms) != 0
            && *tagged_files.entry(d.path.clone()).or_insert_with(|| {
                d.snapshot().is_some_and(|(src, tree)| {
                    src.len() <= 192 * 1024
                        && tags.iter().any(|tag| src.contains(tag.as_str()))
                        && export_value(tree.root_node(), src).is_some_and(|v| {
                            tags.iter().any(|tag| text(v, src).contains(tag.as_str()))
                        })
                })
            })
    });
    for d in exact.chain(tagged).take(6) {
        let Some((hit, configured)) = registration(d, &names, &tags) else {
            continue;
        };
        let replace = out.iter().position(|h| {
            h.file == hit.file
                && h.lines.0 == d.lines.0
                && hit.lines.0 <= d.lines.0
                && d.lines.1 <= hit.lines.1
                // A requested callback can already occupy a full related
                // slot. Enrich it in place only when the registration
                // subsumes the same source without losing a call site.
                && (h.context_role == Some(ContextRole::Alternative)
                    || configured
                        && h.context_role == Some(ContextRole::Related)
                        && h.lines == d.lines
                        && h.matched_lines.is_none()
                        && h.call_site.is_none()
                        && h.deferred_reads.is_empty()
                        && h.owner_resolution.is_none()
                        && h.code == d.code)
                && within::visible(h, d).is_some()
        });
        if replace.is_none() && out.len() >= limit
            || out.iter().enumerate().any(|(i, h)| {
                Some(i) != replace
                    && h.file == hit.file
                    && h.lines.0 <= hit.lines.1
                    && hit.lines.0 <= h.lines.1
            })
            || !fits_page(out, replace, &hit.code, options)
        {
            continue;
        }
        if let Some(i) = replace {
            if out[i].context_role == Some(ContextRole::Related) {
                // Keep the ranking and symbol metadata of the matched callback.
                out[i].lines = hit.lines;
                out[i].code = hit.code;
                out[i].tokenized_content = None;
            } else {
                out[i] = hit;
            }
        } else {
            out.push(hit);
        }
        return;
    }
}

// A visible constructor may delegate a requested behavior to a short
// imported class. This is related source, never a resolved dispatch.
pub(super) fn constructed(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) {
    use super::super::search_output::prepared_lines;
    let [query] = options.queries else {
        return;
    };
    if options.dry_run || query.len() > 2048 || options.max_results.is_some_and(|n| out.len() >= n)
    {
        return;
    }
    let identifiers = |c: char| !c.is_alphanumeric() && c != '_' && c != '$';
    let names: HashSet<_> = query
        .split_whitespace()
        .map(|w| w.trim_matches([',', '.', '?']))
        .filter(|w| !w.contains(identifiers))
        .filter(|w| {
            w.len() >= 4 && w.starts_with(char::is_uppercase) && w.contains(char::is_lowercase)
        })
        .collect();
    if names.is_empty() {
        return;
    }
    let mut files: Vec<(&Path, HashSet<usize>)> = Vec::new();
    for hit in out
        .iter()
        .filter(|h| h.context_role != Some(ContextRole::Alternative))
    {
        let path = Path::new(&hit.file);
        if !allowed.contains(path) || is_test_file(path) {
            continue;
        }
        let visible: HashSet<_> = prepared_lines(hit)
            .filter_map(|(line, s)| {
                line.filter(|_| s.contains('(') && s.split(identifiers).any(|w| names.contains(w)))
            })
            .collect();
        if let Some((_, lines)) = files.iter_mut().find(|(p, _)| *p == path) {
            lines.extend(visible);
        } else if files.len() < 3 && !visible.is_empty() {
            files.push((path, visible));
        }
    }
    for (path, visible) in files {
        let Some((src, tree)) = docs
            .iter()
            .find(|d| d.path.as_path() == path && !d.test && d.eligible && !d.ambiguous)
            .and_then(Candidate::snapshot)
        else {
            continue;
        };
        let root = tree.root_node();
        let Some(import) = single(
            related::resolve(path, allowed, root, src)
                .into_iter()
                .filter(|b| b.local == b.symbol && names.contains(b.local.as_str())),
        ) else {
            continue;
        };
        let name = &import.local;
        let target = &import.file;
        if target == path
            || !allowed.contains(target)
            || is_test_file(target)
            || !visible_constructor(root, src, name, &visible)
        {
            continue;
        }
        let Some(hit) = imported_class(target, name, docs) else {
            continue;
        };
        if !out
            .iter()
            .any(|h| h.file == hit.file && h.lines.0 <= hit.lines.1 && hit.lines.0 <= h.lines.1)
            && fits_page(out, None, &hit.code, options)
        {
            out.push(hit);
            return;
        }
    }
}

// Reject reassignment, alternate imports and local shadowing. Only a
// bare Python call or a JS/TS new expression counts as construction.
pub(super) fn visible_constructor(
    root: Node,
    src: &str,
    name: &str,
    visible: &HashSet<usize>,
) -> bool {
    let mut called = false;
    let mut imports = 0;
    let clean = check_names(root, src, name, None, |n| {
        let Some(parent) = n.parent() else {
            return false;
        };
        match parent.kind() {
            "dotted_name" => {
                let Some(stmt) = parent
                    .parent()
                    .filter(|p| p.kind() == "import_from_statement" && p.parent() == Some(root))
                else {
                    return false;
                };
                if stmt.child_by_field_name("module_name") != Some(parent) {
                    imports += 1;
                }
            }
            "import_specifier" => imports += 1,
            "call" if parent.child_by_field_name("function") == Some(n) => {
                called |= visible.contains(&range(n).0)
            }
            "new_expression" if parent.child_by_field_name("constructor") == Some(n) => {
                called |= visible.contains(&range(n).0)
            }
            _ => return false,
        }
        true
    });
    clean && called && imports == 1
}

fn check_names(
    root: Node,
    src: &str,
    name: &str,
    skip: Option<Node>,
    mut accept: impl FnMut(Node) -> bool,
) -> bool {
    if root.has_error() {
        return false;
    }
    let mut pending = vec![root];
    let mut cursor = root.walk();
    while let Some(n) = pending.pop() {
        if Some(n) == skip {
            continue;
        }
        match n.kind() {
            "wildcard_import" => return false,
            "identifier" | "type_identifier" | "shorthand_property_identifier_pattern" => {
                let word = text(n, src);
                if word.contains('\\') || (word == name && !accept(n)) {
                    return false;
                }
            }
            _ => pending.extend(n.named_children(&mut cursor)),
        }
    }
    true
}

fn imported_class(target: &Path, name: &str, docs: &[Candidate]) -> Option<SearchResult> {
    let parsed;
    let (src, tree) = if let Some(doc) = docs.iter().find(|d| d.path.as_path() == target) {
        doc.snapshot()?
    } else {
        parsed = related::parse(target)?;
        &parsed
    };
    let statement = verified_class(tree.root_node(), src, name)?;
    snippet(target, src, statement, statement)
}

// A bound instance can use selected members of a large class. Keep
// declaration validation separate from the whole-class output limit.
pub(super) fn verified_class<'a>(root: Node<'a>, src: &str, name: &str) -> Option<Node<'a>> {
    let statement = single(named(root).filter(|&n| {
        support::unwrap_declaration(n)
            .child_by_field_name("name")
            .is_some_and(|id| text(id, src) == name)
    }))?;
    let node = support::unwrap_declaration(statement);
    match (statement.kind(), node.kind()) {
        ("class_definition", "class_definition") => {}
        ("export_statement", "class_declaration")
            if !statement
                .children(&mut statement.walk())
                .any(|n| n.kind() == "default") => {}
        _ => return None,
    }
    check_names(root, src, name, Some(statement), |_| false).then_some(statement)
}
