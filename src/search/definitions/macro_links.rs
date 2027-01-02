//! Join a local macro invocation to a template by exact token identity.
//! This is intentionally a small subset of macro_rules, not expansion.
//! Linking a call requires a concrete operand AND the macro or a symbol in
//! its matching arm. A standalone `name!` only ranks definitions.
use super::*;
use crate::search::search_output::prepared_lines;
use related::commonjs::{named, single};
use support::{range, text};

// Lexical matching strips the bang and can split an identifier. Recover
// the explicit spelling on already selected Rust AST blocks only. Keep all
// alternatives because a name alone doesn't establish the caller's scope.
pub(in crate::search) fn promote(hits: &mut [SearchResult], options: &SearchOptions<'_>) {
    let [query] = options.queries else { return };
    let Some(name) = query.trim().strip_suffix('!') else {
        return;
    };
    if options.reranker != "bm25"
        || options.exact
        || options.files_only
        || options.no_merge
        || options.dry_run
        || options.lsp
        || !name.starts_with(|c: char| c.is_alphabetic() || c == '_')
        || !name.chars().all(|c| c.is_alphanumeric() || c == '_')
    {
        return;
    }
    let mut found = false;
    for hit in hits.iter_mut() {
        if hit.node_type == "macro_definition"
            && hit.file.ends_with(".rs")
            && hit
                .code
                .trim_start()
                .strip_prefix("macro_rules")
                .and_then(|s| s.trim_start().strip_prefix('!'))
                .and_then(|s| s.trim_start().strip_prefix(name))
                .is_some_and(|s| s.trim_start().starts_with(['{', '(', '[']))
        {
            let fits_page = fits(&hit.code, options);
            if hit.lines.1.saturating_sub(hit.lines.0) < FULL_LINES
                && hit.code.len() <= FULL_BYTES
                && fits_page
            {
                hit.context_role = Some(ContextRole::Candidate);
            } else {
                let mut outline = hit.clone();
                outline.context_role = Some(ContextRole::CandidateOutline);
                outline.matched_lines.get_or_insert_with(|| vec![0]);
                // A raw string can contain the exact omission marker.
                // Never interpret source rows as generated gap lengths.
                if prepared_lines(&outline).any(|(line, _)| line.is_none()) {
                    continue;
                }
                if !fits_page {
                    let code = crate::search::search_output::compact_outline(&outline, false);
                    if code.is_empty() || !fits(&code, options) {
                        continue;
                    }
                    outline.code = code;
                    outline.matched_lines = None;
                }
                *hit = outline;
            }
            found = true;
        }
    }
    if found {
        hits.sort_by_key(|hit| {
            !(hit.node_type == "macro_definition"
                && matches!(
                    hit.context_role,
                    Some(ContextRole::Candidate | ContextRole::CandidateOutline)
                ))
        });
        for (i, hit) in hits.iter_mut().enumerate() {
            hit.rank = Some(i + 1);
        }
    }
}

pub(super) fn gated_file(root: Node, src: &str) -> bool {
    root.named_children(&mut root.walk()).any(|n| {
        if n.kind() != "inner_attribute_item" {
            return false;
        }
        let Some(attr) = n.named_child(0).and_then(|a| a.named_child(0)) else {
            return true;
        };
        text(attr, src) == "cfg" || text(attr, src) == "cfg_attr" && text(n, src).contains("test")
    })
}

// Rust parses an arm's attributes as bare tokens. In particular
// is_test_node cannot see #[test] or #[cfg(test)] in a token tree.
pub(in crate::search) fn gated_body(node: Node, src: &str) -> bool {
    let mut pending = vec![node];
    while let Some(n) = pending.pop() {
        if n.kind() == "token_tree"
            && text(n, src).starts_with('[')
            && std::iter::successors(n.prev_sibling(), |p| p.prev_sibling())
                .find(|p| !p.is_extra())
                .is_some_and(|p| text(p, src) == "#")
        {
            let path = text(n, src).split('(').next().unwrap_or_default();
            if path.contains("test")
                || path.trim_start_matches('[').trim() == "cfg"
                || path.contains("cfg_attr") && text(n, src).contains("test")
            {
                return true;
            }
        }
        pending.extend(n.named_children(&mut n.walk()));
    }
    false
}

fn tokens(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .skip(1)
        .take(node.child_count().saturating_sub(2))
        .filter(|n| !n.is_extra())
        .collect()
}

fn identifier(node: Node<'_>) -> bool {
    matches!(node.kind(), "identifier" | "primitive_type")
}

// Only flat matchers with single-token arguments. A path, expression
// or type can consume multiple tokens. Do not use arity to disambiguate
// competing arms for such fragments.
fn matching<'a>(def: Node<'a>, args: &[Node], src: &str) -> Option<Node<'a>> {
    let mut cursor = def.walk();
    let rules: Vec<_> = def
        .named_children(&mut cursor)
        .filter(|n| n.kind() == "macro_rule")
        .collect();
    let mut found = None;
    for rule in &rules {
        let pattern = tokens(rule.child_by_field_name("left")?);
        let mut valid = pattern.len() == args.len();
        for (i, p) in pattern.iter().enumerate() {
            if p.kind() == "token_binding_pattern" {
                let fragment = text(p.child_by_field_name("type")?, src);
                let simple = matches!(fragment, "ident" | "tt");
                if !simple && rules.len() > 1 {
                    return None;
                }
                if let Some(&value) = args.get(i) {
                    let literal = value.kind().ends_with("_literal");
                    valid &= match fragment {
                        "ident" | "ty" | "path" => identifier(value),
                        "literal" => literal,
                        "expr" | "expr_2021" | "tt" => identifier(value) || literal,
                        _ => return None,
                    };
                }
            } else if p.child_count() == 0 {
                valid &= args.get(i).is_some_and(|&a| text(a, src) == text(*p, src));
            } else {
                return None;
            }
        }
        if valid && found.replace(*rule).is_some() {
            return None;
        }
    }
    found
}

fn symbols<'a>(body: Node, src: &'a str) -> HashSet<&'a str> {
    let mut names = HashSet::new();
    let mut pending = vec![body];
    while let Some(n) = pending.pop() {
        if identifier(n) || n.kind() == "metavariable" {
            names.insert(text(n, src));
        }
        if n.kind() == "token_tree" {
            pending.extend(n.named_children(&mut n.walk()));
        }
    }
    names
}

struct Link<'a> {
    def: Node<'a>,
    rule: Node<'a>,
    call: Node<'a>,
}

fn local<'a>(root: Node<'a>, src: &str, names: &[&str]) -> Vec<Link<'a>> {
    let mut defs = HashMap::new();
    let mut links = Vec::new();
    if root.has_error() || root.named_child_count() > 2048 || gated_file(root, src) {
        return links;
    }
    for stmt in root.named_children(&mut root.walk()) {
        if stmt.kind() == "macro_definition" {
            if let Some(id) = stmt.child_by_field_name("name") {
                defs.entry(text(id, src))
                    .and_modify(|d| *d = None)
                    .or_insert((!instantiation::conditional(stmt, src)).then_some(stmt));
            }
            continue;
        }
        let call = if stmt.kind() == "expression_statement" {
            stmt.named_child(0).unwrap_or(stmt)
        } else {
            stmt
        };
        if call.kind() != "macro_invocation"
            || stmt.byte_range().len() > 600
            || instantiation::conditional(stmt, src)
        {
            continue;
        }
        let Some(id) = call.child_by_field_name("macro") else {
            continue;
        };
        let name = text(id, src);
        let Some(&Some(def)) = defs.get(name) else {
            continue;
        };
        let Some(tree) = call
            .named_children(&mut call.walk())
            .find(|n| n.kind() == "token_tree")
        else {
            continue;
        };
        let args = tokens(tree);
        let actual: HashSet<_> = args
            .iter()
            .filter(|&&n| identifier(n))
            .map(|&n| text(n, src))
            .collect();
        if !names.iter().any(|s| actual.contains(s) && *s != name) || def.byte_range().len() > 16384
        {
            continue;
        }
        let Some(rule) = matching(def, &args, src) else {
            continue;
        };
        let Some(body) = rule.child_by_field_name("right") else {
            continue;
        };
        if gated_body(body, src) {
            continue;
        }
        let literals = symbols(body, src);
        let Some(left) = rule.child_by_field_name("left") else {
            continue;
        };
        let binds = tokens(left).into_iter().zip(&args).any(|(pattern, &arg)| {
            names.contains(&text(arg, src))
                && pattern
                    .child_by_field_name("name")
                    .is_some_and(|n| literals.contains(text(n, src)))
        });
        if binds
            && names
                .iter()
                .all(|&s| s == name || actual.contains(s) || literals.contains(s))
            && names.iter().any(|&s| {
                s == name || !actual.contains(s) && literals.contains(s) && pair::distinctive(s)
            })
        {
            links.push(Link {
                def,
                rule,
                call: stmt,
            });
            if links.len() > 1 {
                break;
            }
        }
    }
    links
}

// A shared row could falsely attribute the next item to this invocation.
pub(super) fn own_rows(n: Node, src: &str) -> bool {
    let start = src[..n.start_byte()]
        .rsplit('\n')
        .next()
        .unwrap_or_default();
    let end = src[n.end_byte()..]
        .split('\n')
        .next()
        .unwrap_or_default()
        .trim();
    start.trim().is_empty() && matches!(end, "" | ";")
}

struct Source<'a> {
    path: &'a Path,
    src: &'a str,
    tree: &'a tree_sitter::Tree,
}
impl Source<'_> {
    fn snippet(&self, span: (usize, usize), role: ContextRole, kind: &str) -> Option<SearchResult> {
        let (lo, hi) = span;
        let lang = get_language_impl("rs")?;
        if hi - lo >= 80 || !test_free(self.tree, self.src, lang.as_ref(), span) {
            return None;
        }
        let code = self
            .src
            .lines()
            .skip(lo - 1)
            .take(hi - lo + 1)
            .collect::<Vec<_>>()
            .join("\n");
        let hit = SearchResult {
            file: self.path.to_string_lossy().into_owned(),
            lines: span,
            code,
            node_type: kind.into(),
            context_role: Some(role),
            ..Default::default()
        };
        let faithful = prepared_lines(&hit).all(|(n, _)| n.is_some());
        faithful.then_some(hit)
    }
}

fn default_caller<'t>(contract: Node<'t>, src: &str, methods: &HashSet<&str>) -> Option<Node<'t>> {
    single(named(contract).filter(|&m| {
        if m.kind() != "function_item"
            || range(m).1 - range(m).0 > 12
            || instantiation::conditional(m, src)
            || !own_rows(m, src)
        {
            return false;
        }
        let mut pending = vec![m];
        while let Some(node) = pending.pop() {
            if node.kind() == "call_expression"
                && node.child_by_field_name("function").is_some_and(|n| {
                    text(n, src)
                        .strip_prefix("Self::")
                        .is_some_and(|id| methods.contains(id))
                })
            {
                return true;
            }
            if node == m || !matches!(node.kind(), "function_item" | "impl_item" | "mod_item") {
                pending.extend(named(node));
            }
        }
        false
    }))
}

fn render(
    path: &Path,
    src: &str,
    tree: &tree_sitter::Tree,
    link: Link,
    names: &[&str],
) -> Option<Vec<SearchResult>> {
    let source = Source { path, src, tree };
    let snippet = |span, role, kind: &str| source.snippet(span, role, kind);
    if !own_rows(link.call, src) || !own_rows(link.def, src) {
        return None;
    }
    let mut out = vec![snippet(
        range(link.call),
        ContextRole::Primary,
        "macro_invocation",
    )?];
    let (start, end) = range(link.def);
    let (first, last) = range(link.rule);
    if named(link.def).filter(|n| n.kind() == "macro_rule").count() > 1 {
        if !own_rows(link.rule, src) {
            return None;
        }
        if start < first {
            out.push(snippet(
                (start, start),
                ContextRole::Related,
                "macro_definition",
            )?);
        }
        out.push(snippet((first, last), ContextRole::Related, "macro_rule")?);
    } else {
        out.push(snippet(
            (start, end),
            ContextRole::Related,
            "macro_definition",
        )?);
    }
    // Also retain the contract for a named trait implemented by this arm.
    let body = link.rule.child_by_field_name("right")?;
    let parts = tokens(body);
    for stmt in named(tree.root_node()).filter(|n| n.kind() == "trait_item") {
        if instantiation::conditional(stmt, src) || !own_rows(stmt, src) {
            continue;
        }
        let name = text(stmt.child_by_field_name("name")?, src);
        let Some(index) = parts.windows(3).position(|w| {
            text(w[0], src) == "impl"
                && text(w[1], src) == name
                && matches!(text(w[2], src), "for" | "<")
        }) else {
            continue;
        };
        let span = range(stmt);
        if names.contains(&name) && span.1 - span.0 < 32 {
            if let Some(hit) = snippet(span, ContextRole::Related, "trait_item") {
                out.push(hit);
                continue;
            }
        }
        // In a large trait, keep the short default method that dispatches
        // to the requested generated method, if that caller is unique.
        let Some(block) = parts[index + 2..]
            .iter()
            .find(|&&n| n.kind() == "token_tree" && text(n, src).starts_with('{'))
        else {
            continue;
        };
        let methods: HashSet<_> = tokens(*block)
            .windows(2)
            .filter(|w| text(w[0], src) == "fn" && names.contains(&text(w[1], src)))
            .map(|w| text(w[1], src))
            .collect();
        if methods.is_empty() {
            continue;
        }
        if let Some(method) = default_caller(stmt.child_by_field_name("body")?, src, &methods) {
            if span.0 < range(method).0 {
                out.push(snippet(
                    (span.0, span.0),
                    ContextRole::Related,
                    "trait_item",
                )?);
                out.push(snippet(
                    range(method),
                    ContextRole::Related,
                    "function_item",
                )?);
            }
        }
    }
    Some(out)
}

// A named argument can be either defined or called by the template.
// Preserve the distinction, even for calls nested in an impl or a block.
enum Use<'a> {
    Defines(&'a str),
    Calls(&'a str),
}

fn operand<'a>(link: &Link, src: &'a str, names: &[&str]) -> Option<Use<'a>> {
    let call = if link.call.kind() == "expression_statement" {
        link.call.named_child(0)?
    } else {
        link.call
    };
    let args = tokens(
        call.named_children(&mut call.walk())
            .find(|n| n.kind() == "token_tree")?,
    );
    let body = link.rule.child_by_field_name("right")?;
    let mut found = None;
    for (p, a) in tokens(link.rule.child_by_field_name("left")?)
        .into_iter()
        .zip(args)
    {
        if !names.contains(&text(a, src)) {
            continue;
        }
        let Some(id) = p.child_by_field_name("name") else {
            continue;
        };
        let arg = text(a, src);
        let var = text(id, src);
        let mut stack = vec![body];
        while let Some(group) = stack.pop() {
            let parts = tokens(group);
            for (index, w) in parts.windows(2).enumerate() {
                if text(w[0], src) == "fn" && text(w[1], src) == var {
                    if found.replace(Use::Defines(arg)).is_some() {
                        return None;
                    }
                } else if text(w[0], src) == var
                    && (index == 0 || !matches!(text(parts[index - 1], src), "fn" | "."))
                    && w[1].kind() == "token_tree"
                    && text(w[1], src).starts_with('(')
                    && found.replace(Use::Calls(arg)).is_some()
                {
                    return None;
                }
            }
            stack.extend(parts.into_iter().filter(|n| n.kind() == "token_tree"));
        }
    }
    found
}

// Keep the requested top-level definition if a small unique one is in
// scope. This is a related definition, not a compiler-resolved call.
fn callback(files: &[(&Path, String)], name: &str) -> Option<SearchResult> {
    let mut selected = None;
    for (path, src) in files {
        if !src.contains(name) {
            continue;
        }
        let tree = get_or_parse_tree_pooled(&path.to_string_lossy(), src, "rs").ok()?;
        let root = tree.root_node();
        if root.has_error() || gated_file(root, src) {
            return None;
        }
        for item in named(root).filter(|n| {
            n.kind() == "function_item"
                && n.child_by_field_name("name")
                    .is_some_and(|id| text(id, src) == name)
        }) {
            if selected.is_some()
                || instantiation::conditional(item, src)
                || gated_body(item, src)
                || !own_rows(item, src)
                || range(item).1 - range(item).0 >= 24
            {
                return None;
            }
            selected = Some(
                Source {
                    path,
                    src,
                    tree: &tree,
                }
                .snippet(range(item), ContextRole::Related, "function_item")?,
            );
        }
    }
    selected
}

// Another rule can reference the generated function. This is a lexical
// reference, not a resolution through imports or macro hygiene.
fn caller(files: &[(&Path, String)], name: &str) -> Option<SearchResult> {
    let mut selected = None;
    for (path, src) in files {
        if !src.contains(name) {
            continue;
        }
        let tree = get_or_parse_tree_pooled(&path.to_string_lossy(), src, "rs").ok()?;
        let root = tree.root_node();
        if root.has_error() || gated_file(root, src) {
            continue;
        }
        for item in root
            .named_children(&mut root.walk())
            .filter(|n| n.kind() == "macro_definition" && !instantiation::conditional(*n, src))
        {
            for rule in item
                .named_children(&mut item.walk())
                .filter(|n| n.kind() == "macro_rule" && range(*n).1 - range(*n).0 < 12)
            {
                let body = rule.child_by_field_name("right")?;
                if !tokens(body).windows(2).any(|w| {
                    text(w[0], src) == name
                        && w[1].kind() == "token_tree"
                        && text(w[1], src).starts_with('(')
                }) || gated_body(body, src)
                {
                    continue;
                }
                if !own_rows(rule, src) {
                    continue;
                }
                let source = Source {
                    path,
                    src,
                    tree: &tree,
                };
                let hit = source.snippet(range(rule), ContextRole::Support, "macro_rule")?;
                if selected.replace(hit).is_some() {
                    return None;
                }
            }
        }
    }
    selected
}

pub(super) fn resolve(
    pool: &[&EarlyRankResult],
    allowed: &HashSet<PathBuf>,
    options: &SearchOptions<'_>,
) -> Option<Vec<SearchResult>> {
    let names = instantiation::operands(options)?;
    let mut result = None;
    let mut files = Vec::new();
    for file in pool.iter().take(CANDIDATE_FILES) {
        let path = &file.path;
        if path.extension().is_none_or(|x| x != "rs")
            || !allowed.contains(path)
            || is_test_file(path)
        {
            continue;
        }
        let Some(src) = related::read_source(path) else {
            continue;
        };
        if src.contains("macro_rules!") || names.iter().any(|s| src.contains(s)) {
            files.push((path.as_path(), src));
        }
    }
    let mut function = None;
    for (path, src) in &files {
        if !names.iter().all(|s| src.contains(s)) {
            continue;
        }
        let tree = get_or_parse_tree_pooled(&path.to_string_lossy(), src, "rs").ok()?;
        if tree.root_node().named_children(&mut tree.walk()).any(|n| {
            n.kind() == "function_item"
                && n.child_by_field_name("name")
                    .is_some_and(|id| names.contains(&text(id, src)))
                && names.iter().all(|s| text(n, src).contains(s))
        }) {
            return None;
        }
        for link in local(tree.root_node(), src, &names) {
            if result.is_some() {
                return None;
            }
            function = operand(&link, src, &names);
            result = Some(render(path, src, &tree, link, &names)?);
        }
    }
    let mut out = result?;
    let related = match function {
        Some(Use::Defines(name)) => caller(&files, name),
        Some(Use::Calls(name)) => Some(callback(&files, name)?),
        None => None,
    };
    if let Some(hit) = related {
        if !out
            .iter()
            .any(|h| h.file == hit.file && h.lines.0 <= hit.lines.1 && h.lines.1 >= hit.lines.0)
        {
            out.push(hit);
        }
    }
    (instantiation::cost(&[], &out, options)? <= 800).then_some(out)
}

// On a lexical page the renderer may keep a match's signature and drop
// the calculation in its token tree. Close only internal gaps of an
// already visible single arm tied to a concrete, visible invocation.
pub(in crate::search) fn visible_rule(
    tree: &tree_sitter::Tree,
    src: &str,
    shown: &HashSet<usize>,
    names: &[String],
) -> Option<(usize, usize)> {
    let root = tree.root_node();
    if root.has_error() || root.named_child_count() > 2048 || gated_file(root, src) {
        return None;
    }
    let lang = get_language_impl("rs")?;
    let mut defs = HashMap::new();
    let mut choice = None;
    for n in named(root) {
        if n.kind() == "macro_definition" {
            let id = text(n.child_by_field_name("name")?, src);
            defs.entry(id)
                .and_modify(|v| *v = None)
                .or_insert((!instantiation::conditional(n, src)).then_some(n));
            continue;
        }
        let call = if n.kind() == "expression_statement" {
            n.named_child(0)?
        } else {
            n
        };
        if call.kind() != "macro_invocation"
            || !shown.contains(&range(n).0)
            || instantiation::conditional(n, src)
        {
            continue;
        }
        let id = text(call.child_by_field_name("macro")?, src);
        let Some(&Some(def)) = defs.get(id) else {
            continue;
        };
        let Some(rule) = single(named(def).filter(|n| n.kind() == "macro_rule")) else {
            continue;
        };
        let span = range(rule);
        if span.1 - span.0 >= 64 || rule.byte_range().len() > 4096 || !shown.contains(&range(def).0)
        {
            continue;
        }
        let args = symbols(named(call).find(|n| n.kind() == "token_tree")?, src);
        if gated_body(call, src) || !names.iter().any(|s| args.contains(s.as_str())) {
            continue;
        }
        let body = rule.child_by_field_name("right")?;
        let ids = symbols(body, src);
        if !names.iter().any(|s| {
            (s == id || ids.contains(s.as_str()) && pair::distinctive(s))
                && names
                    .iter()
                    .any(|other| other != s && args.contains(other.as_str()))
        }) {
            continue;
        }
        let Some(lo) = (span.0..=span.1).find(|i| shown.contains(i)) else {
            continue;
        };
        let hi = (lo..=span.1).rfind(|i| shown.contains(i))?;
        let gaps = (lo..=hi).filter(|i| !shown.contains(i)).count();
        if gaps == 0
            || gaps > 24
            || hi - lo + 1 - gaps < 4
            || gated_body(body, src)
            || !test_free(tree, src, lang.as_ref(), span)
        {
            continue;
        }
        if choice.replace((lo, hi)).is_some() {
            return None;
        }
    }
    choice
}
