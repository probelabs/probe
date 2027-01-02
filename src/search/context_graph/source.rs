//! Candidate discovery and syntax scopes. All coordinates here are zero-based.
use crate::language::is_test_file;
use crate::language::{factory::get_language_impl, get_or_parse_tree_pooled};
use anyhow::Result;
use rayon::prelude::*;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub type Names = BTreeSet<String>;
pub type Scores = BTreeMap<String, f64>;

pub fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
}

// Lexical calls can reach free functions. A call on the current
// receiver requires a matching owner even if the name is unique.
#[derive(Clone, Copy)]
pub enum Dispatch {
    Lexical,
    Current,
    Implicit,
}

impl Dispatch {
    pub fn permits(self, caller: &str, target: &str) -> bool {
        match self {
            Self::Lexical => target.is_empty(),
            Self::Current => !caller.is_empty() && caller == target,
            Self::Implicit => target.is_empty() || caller == target,
        }
    }
}

pub struct File {
    pub(super) imports: super::imports::Imports,
    pub(super) helpers: super::expansion::Helpers,
    pub(super) guards: super::guards::Guards,
    // Preserve the parsed snapshot just for local opening repairs. Graph
    // exploration across a workspace never retains all of its syntax trees.
    pub(super) opening_tree: Option<tree_sitter::Tree>,
    pub(super) paths: super::chains::Paths,
    pub(super) binding_reads: Vec<(usize, usize)>,
    pub(super) properties: BTreeMap<usize, Names>,
    pub(super) constants: Vec<super::constants::Read>,
    pub(super) operators: super::operators::Facts,
    pub(super) rust: super::rust::Facts,
    pub name: String,
    pub lines: Vec<String>,
    pub hits: BTreeMap<usize, Names>,
    pub weight: f64,
    pub(super) module: Option<String>,
    pub verified_calls: BTreeMap<(usize, bool), Names>,
    pub(super) links: Vec<super::links::Link>,
    pub(super) factories: Vec<(usize, std::ops::Range<usize>)>,
    pub(super) receivers: Vec<super::receivers::Edge>,
    pub(super) bare: BTreeMap<String, BTreeSet<usize>>,
    pub calls: BTreeMap<usize, BTreeMap<String, Dispatch>>,
    pub fields: BTreeMap<usize, Vec<(String, bool)>>,
    pub(super) plain_fields: BTreeSet<usize>,
    pub self_index: Vec<(usize, &'static str)>,
    pub constructors: BTreeMap<usize, Names>,
    pub declarations: Vec<Declaration>,
    pub visible: Vec<bool>,
}

pub struct Declaration {
    pub start: usize,
    pub end: usize,
    pub name: String,
    pub owner: bool,
    pub function: bool,
    pub(super) has_declarator: bool,
    pub scope_start: usize,
    pub implementation: bool,
    pub(super) owner_header: Option<usize>,
    pub(super) module_export: bool,
    pub receiver: String,
    pub top_level: bool,
    pub property_alias: bool,
    pub alias: bool,
    pub(super) mapping: bool,
}

struct Candidate {
    path: std::path::PathBuf,
    names: Names,
    bytes: usize,
    invocations: bool,
    declarations: Names,
    fingerprint: blake3::Hash,
    score: f64,
}

// Never treat an earlier result path as permission to read a file.
// Check the same limits at discovery and at parsing time.
pub(super) fn read(path: &Path) -> Option<String> {
    read_bounded(path, 512_000)
}

fn read_bounded(path: &Path, limit: u64) -> Option<String> {
    use std::io::Read;
    if path.canonicalize().ok()? != path || !crate::path_safety::is_file_no_follow(path) {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > limit {
        return None;
    }
    let mut source = String::new();
    file.take(limit + 1).read_to_string(&mut source).ok()?;
    (source.len() as u64 <= limit && !source.contains('\0')).then_some(source)
}

// An anonymous export need not mention its filename. Only the sorted,
// filtered graph inventory can authorize a second, small source snapshot.
pub(super) fn short_module(
    root: &Path,
    paths: &[std::path::PathBuf],
    index: usize,
    keys: &Names,
) -> Option<File> {
    let path = paths.get(index)?;
    let name = path.strip_prefix(root).ok()?.to_str()?;
    if name.trim() != name
        || name.chars().any(char::is_control)
        || is_test_file(path)
        || !crate::search::definitions::safe_target(path)
        || !matches!(
            crate::language::extensions::grammar(path.extension()?.to_str()?),
            "js" | "ts" | "jsx" | "tsx" | "mjs"
        )
    {
        return None;
    }
    let src = read_bounded(path, 16 * 1024)?;
    analyze(path, name.into(), &src, keys, Some(&Default::default()))
}

// A literal input is already selected. Parse its single snapshot with the
// same syntax and visibility checks, without discovering neighboring files.
pub(super) fn single(path: &Path, keys: &Names) -> Result<(Vec<File>, Scores)> {
    use anyhow::{ensure, Context};
    ensure!(
        !is_test_file(path) && crate::search::definitions::safe_target(path),
        "Graph mode requires a non-test source file with a printable path."
    );
    let cwd = std::env::current_dir()?.canonicalize()?;
    // An external basename may resolve to a different file on extract.
    let name = path
        .strip_prefix(&cwd)
        .unwrap_or(path)
        .to_str()
        .filter(|s| !s.is_empty() && s.trim() == *s)
        .context("Invalid graph file name")?;
    let text = read_bounded(path, 1024 * 1024).context(
        "Graph mode expects UTF-8 source up to 1 MiB. Try ordinary search on this file.",
    )?;
    let shown = super::visible::Shown::default();
    let mut file = analyze_with_fields(path, name.to_owned(), &text, keys, Some(&shown), true)
        .context("No graph parser for this file or more than 25000 lines. Try ordinary search.")?;
    let names = file.visible_names();
    let scores: Scores = keys.iter().cloned().map(|k| (k, 1.0)).collect();
    file.weight = names.len() as f64;
    Ok((vec![file], scores))
}

// Break discovery ties before the fixed parse cutoff. This lexical cue
// never creates an edge or admits a row to the final result.
fn member_calls(source: &str, names: &Names) -> bool {
    let mut first = None;
    let mut prev = 0;
    for (i, _) in source.match_indices('(') {
        let part = &source[prev..i];
        prev = i + 1;
        let Some((_, name)) = part.trim_end().rsplit_once('.') else {
            continue;
        };
        let name = name.trim_start();
        if names.contains(name) && *first.get_or_insert(name) != name {
            return true;
        }
    }
    false
}

// Lexical hints allocate parsing slots. Parsed declarations govern the final cutoff.
// Unverified guesses must not create source evidence or graph edges.
fn declaration_hints(source: &str, names: &Names) -> Names {
    static DECL: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(concat!(
            r"(?m)^[ \t]*(?:(?:async|public|private|protected|export|abstract|static|final|",
            r"sealed|pub(?:\([^)\n]*\))?|internal|default|open|unsafe|override|partial)[ \t]+)*",
            r"(?:func(?:[ \t]+\([^\n)]*\))?|fn|def|function|fun|class|type|struct|interface|",
            r"enum|trait|record|const|let|var|object)[ \t]+(\w+)\b",
        ))
        .expect("graph declaration pattern")
    });
    DECL.captures_iter(source)
        .filter_map(|m| names.get(&m[1]).cloned())
        .collect()
}

// When all leading callers mention the same name, they can
// occupy the entire window. Keep at most two alternatives (for example
// a wrapper and a method) without increasing the parse or output limits.
fn reserve_definitions<T>(
    items: &mut [T],
    limit: usize,
    keys: &Names,
    terms: impl Fn(&T) -> Names,
) {
    if items.len() <= limit || keys.is_empty() {
        return;
    }
    let mut counts = BTreeMap::<String, usize>::new();
    for item in &items[..limit] {
        for name in terms(item) {
            *counts.entry(name).or_default() += 1;
        }
    }
    let mut slot = limit;
    let protected = limit.saturating_sub(4);
    for i in limit..items.len() {
        if slot <= protected
            || keys
                .iter()
                .all(|n| counts.get(n).copied().unwrap_or(0) >= 2)
        {
            break;
        }
        let names = terms(&items[i]);
        if !names
            .intersection(keys)
            .any(|n| counts.get(n).copied().unwrap_or(0) < 2)
        {
            continue;
        }
        while slot > protected && !terms(&items[slot - 1]).is_empty() {
            slot -= 1;
        }
        if slot <= protected {
            break;
        }
        slot -= 1;
        for n in names {
            *counts.entry(n).or_default() += 1;
        }
        items.swap(slot, i);
    }
}

fn discover(path: &Path, keys: &Names, standalone: bool) -> Option<Candidate> {
    get_language_impl(path.extension()?.to_str()?)?;
    if is_test_file(path) {
        return None;
    }
    let source = read(path)?;
    // Most files in a large tree contain none of these literal names.
    if !keys.iter().any(|key| source.contains(key)) {
        return None;
    }
    let names: Names = words(&source)
        .filter(|w| keys.contains(*w))
        .map(str::to_owned)
        .collect();
    (!names.is_empty()).then(|| Candidate {
        path: path.to_owned(),
        bytes: source.len(),
        invocations: standalone
            && keys.len() >= 3
            && names.len() >= 2
            && member_calls(&source, &names),
        declarations: if standalone {
            declaration_hints(&source, &names)
        } else {
            Names::new()
        },
        names,
        fingerprint: blake3::hash(source.as_bytes()),
        score: 0.0,
    })
}

fn parse(
    root: &Path,
    c: &Candidate,
    keys: &Names,
    idf: &Scores,
    prior: &super::visible::Shown,
) -> Option<File> {
    let name = c.path.strip_prefix(root).ok()?.to_str()?.to_owned();
    if name.chars().any(char::is_control)
        || name.trim() != name
        || !crate::search::definitions::safe_target(&c.path)
    {
        return None;
    }
    let source = read(&c.path)?;
    if blake3::hash(source.as_bytes()) != c.fingerprint {
        return None;
    }
    let mut file = analyze(&c.path, name, &source, keys, Some(prior))?;
    let declared: BTreeSet<&str> = file.declarations.iter().map(|d| d.name.as_str()).collect();
    file.weight = c.score
        + c.names
            .iter()
            .filter(|k| declared.contains(k.as_str()))
            .map(|k| idf[k])
            .sum::<f64>();
    if prior.is_empty() && keys.len() >= 3 {
        let terms = file.visible_names();
        file.module =
            qualifier(Path::new(&file.name), keys, |k| terms.contains(k)).map(str::to_owned);
        if file.module.is_some() {
            // One explicit path component counts as one rare term.
            file.weight += 1.;
        }
    }
    Some(file)
}

// C and C++ function names sit inside the declarator, alongside parameter
// lists and sometimes a trailing return type. Follow only the binding path.
// A qualified definition at the root does not introduce a bare function.
fn function_binding(mut node: tree_sitter::Node<'_>) -> Option<(tree_sitter::Node<'_>, bool)> {
    let mut qualified = false;
    loop {
        node = match node.kind() {
            "identifier" | "field_identifier" if !node.is_missing() => {
                return Some((node, qualified));
            }
            "qualified_identifier" => {
                qualified = true;
                node.child_by_field_name("name")?
            }
            "template_function" => node.child_by_field_name("name")?,
            "parenthesized_declarator" | "reference_declarator" | "attributed_declarator" => {
                let mut cursor = node.walk();
                let inner = node
                    .named_children(&mut cursor)
                    .find(|child| !child.is_extra() && child.kind() != "ms_call_modifier");
                inner?
            }
            // Operators and destructors do not bind a bare identifier.
            _ => node.child_by_field_name("declarator")?,
        };
    }
}

// Build scopes from an existing immutable snapshot. This path has no
// authority to discover or open additional files.
pub(super) fn analyze(
    path: &Path,
    name: String,
    source: &str,
    keys: &Names,
    prior: Option<&super::visible::Shown>,
) -> Option<File> {
    analyze_with_fields(path, name, source, keys, prior, keys.len() >= 3)
}

fn analyze_with_fields(
    path: &Path,
    name: String,
    source: &str,
    keys: &Names,
    prior: Option<&super::visible::Shown>,
    trim_fields: bool,
) -> Option<File> {
    let opening = prior.is_none();
    let standalone = prior.is_some_and(super::visible::Shown::is_empty);
    let lines: Vec<_> = source.lines().map(str::to_owned).collect();
    // Skip generated or minified inputs that would consume the entire
    // parse budget of this small, query-local graph.
    if lines.len() > 25_000 {
        return None;
    }
    let mut visible: Vec<_> = lines
        .iter()
        .map(|s| {
            s.len() <= 8192
                && !s.trim().is_empty()
                && !s.chars().any(|ch| ch.is_control() && ch != '\t')
        })
        .collect();
    let mut hits = BTreeMap::new();
    let mut guards = super::guards::Guards::default();
    for (n, line) in lines.iter().enumerate() {
        let names: Names = words(line)
            .filter(|w| keys.contains(*w))
            .map(str::to_owned)
            .collect();
        if !names.is_empty() {
            hits.insert(n, names);
        }
    }
    let ext = crate::language::extensions::grammar(path.extension()?.to_str()?);
    let lang = get_language_impl(ext)?;
    let tree = get_or_parse_tree_pooled(path.to_str()?, source, ext).ok()?;
    let mut fields = BTreeMap::<usize, Vec<(String, bool)>>::new();
    let mut constructors = BTreeMap::<usize, Names>::new();
    let mut self_index = Vec::new();
    let mut plain_fields = BTreeSet::new();
    let mut stable_receivers = BTreeMap::new();
    let mut bare = BTreeMap::<String, BTreeSet<usize>>::new();
    let mut calls = BTreeMap::<usize, BTreeMap<String, Dispatch>>::new();
    let mut factories = vec![];
    let mut links = Vec::new();
    let root = tree.root_node();
    let explore = standalone
        && matches!(ext, "py" | "js" | "ts" | "mjs" | "jsx" | "tsx")
        && !root.has_error()
        && root.descendant_count() <= 40_000;
    let mut imports = super::imports::Imports::default();
    let mut link_checks = 0;
    let mut receivers = vec![];
    let mut attempts = 0;
    let mut declarations = vec![];
    let mut methods = vec![];
    let mut properties = BTreeMap::<usize, Names>::new();
    let mut property_end = 0;
    let mut requested = vec![];
    let mut operators = super::operators::Facts::default();
    let ruby = ext == "rb" && !tree.root_node().has_error();
    let mut rust = super::rust::Facts::default();
    let mut stack = vec![tree.root_node()];
    while let Some(n) = stack.pop() {
        let kind = n.kind();
        let start = n.start_position().row;
        let end = n.end_position();
        let stop = (end.row + usize::from(end.column > 0)).min(lines.len());
        if start >= stop {
            continue;
        }
        if lang.is_test_node(&n, source.as_bytes()) {
            let mut lo = start;
            let mut previous = n.prev_named_sibling();
            while let Some(attr) = previous.filter(|a| a.kind() == "attribute_item") {
                lo = attr.start_position().row;
                previous = attr.prev_named_sibling();
            }
            visible[lo..stop].fill(false);
            continue;
        }
        // The opening outline can infer a helper from a different impl
        // without printing the impl's build condition. Keep gated methods
        // in the index to block ambiguous bindings, but never add their
        // rows as unconditional support. Explicit graph output handles
        // build conditions separately.
        if opening
            && ext == "rs"
            && matches!(kind, "impl_item" | "function_item")
            // An attribute such as cfg_attr(debug_assertions, inline)
            // leaves the binding intact. Check nested cfg_attr gates too.
            && super::guards::rust_conditions(n, source)
                .into_iter()
                .any(|attr| {
                    words(&source[attr.byte_range()])
                        .any(|word| matches!(word, "cfg" | "test" | "path"))
                })
        {
            visible[start..stop].fill(false);
        }
        // Exclude only Python docstrings. A string in an
        // assignment or return expression is part of the implementation.
        if kind == "expression_statement"
            && ext == "py"
            && n.named_child_count() == 1
            && n.start_position().column == lines[start].len() - lines[start].trim_start().len()
            && end.column == lines[stop - 1].trim_end().len()
            && n.named_child(0).is_some_and(|s| s.kind() == "string")
            && n.prev_named_sibling().is_none()
            && n.parent().is_some_and(|body| {
                body.kind() == "module" && !opening
                    || body.kind() == "block"
                        && body.parent().is_some_and(|p| {
                            matches!(p.kind(), "class_definition" | "function_definition")
                        })
            })
        {
            visible[start..stop].fill(false);
            continue;
        }
        // Drop only complete comment rows. Preserve attributes, multiline
        // strings and code with inline comments.
        if kind.ends_with("comment") {
            for i in start..stop {
                if i == start
                    && n.start_position().column > lines[i].len() - lines[i].trim_start().len()
                {
                    continue;
                }
                if i == end.row && end.column < lines[i].trim_end().len() {
                    continue;
                }
                visible[i] = false;
            }
            continue;
        }
        if matches!(
            kind,
            "string" | "string_literal" | "raw_string_literal" | "interpreted_string_literal"
        ) {
            continue;
        }
        // The walk visits each declaration before its body. Store property
        // names only within named operations, ignoring comments and strings.
        if start < property_end
            && (4..=128).contains(&n.byte_range().len())
            && (matches!(kind, "property_identifier" | "field_identifier")
                || kind == "identifier"
                    && n.parent()
                        .is_some_and(|p| p.child_by_field_name("attribute") == Some(n)))
        {
            if let Ok(name) = n.utf8_text(source.as_bytes()) {
                properties.entry(start).or_default().insert(name.into());
            }
        }
        if ext == "rs" {
            rust.visit(n, source, start..stop);
        } else if ruby {
            operators.visit(n, source, opening);
        }
        if opening
            && ext == "py"
            && kind == "subscript"
            && n.child_by_field_name("value")
                .is_some_and(|v| v.utf8_text(source.as_bytes()) == Ok("self"))
        {
            if self_index.len() < 32 && !tree.root_node().has_error() {
                self_index.extend(
                    super::subscript::methods(n, source, &mut stable_receivers)
                        .iter()
                        .map(|&method| (start, method)),
                );
            }
        }
        // A type scope can also hold executable statements. Only an isolated
        // field declaration may be shortened as data. Leave attributes and
        // their fields together, including when a comment separates them.
        if standalone
            && trim_fields
            && kind == "field_declaration"
            && !root.has_error()
            && start == end.row
            && n.parent()
                .is_some_and(|p| p.kind() == "field_declaration_list")
            && n.prev_named_sibling()
                .is_none_or(|p| p.kind() == "field_declaration")
            && n.child_by_field_name("name").is_some()
            && !lines[start].contains(['=', '(', '{', '#'])
            && n.utf8_text(source.as_bytes()).is_ok_and(|text| {
                lines[start].trim().trim_end_matches([',', ';']).trim_end()
                    == text.trim_end_matches([',', ';']).trim_end()
            })
        {
            plain_fields.insert(start);
        }
        // Only direct fields on the current instance. Destructuring and
        // indirect writes need resolution that a query-local graph lacks.
        let field = match kind {
            "instance_variable" => Some(n),
            "attribute"
                if n.child_by_field_name("object")
                    .is_some_and(|o| o.utf8_text(source.as_bytes()) == Ok("self")) =>
            {
                n.child_by_field_name("attribute")
            }
            "member_expression"
                if n.child_by_field_name("object")
                    .is_some_and(|o| o.kind() == "this") =>
            {
                n.child_by_field_name("property")
            }
            "field_expression"
                if n.child_by_field_name("value")
                    .is_some_and(|o| o.kind() == "self") =>
            {
                n.child_by_field_name("field")
            }
            _ => None,
        };
        if let Some(name) = field
            .and_then(|v| v.utf8_text(source.as_bytes()).ok())
            .filter(|s| s.len() <= 128)
        {
            let parent = n.parent();
            let call = parent.is_some_and(|p| p.child_by_field_name("function") == Some(n));
            let write = parent.is_some_and(|p| {
                matches!(
                    p.kind(),
                    "assignment"
                        | "assignment_expression"
                        | "augmented_assignment"
                        | "augmented_assignment_expression"
                        | "operator_assignment"
                ) && p.child_by_field_name("left") == Some(n)
            });
            if !call {
                fields
                    .entry(start)
                    .or_default()
                    .push((name.to_owned(), write));
            }
        }
        // A literal type invocation can lead to a constructor with a
        // different name. Retain only simple paths to locally defined types.
        let target = match (ext, kind) {
            ("rb", "call")
                if n.child_by_field_name("method")
                    .is_some_and(|m| m.utf8_text(source.as_bytes()) == Ok("new")) =>
            {
                n.child_by_field_name("receiver")
            }
            ("py", "call") => n.child_by_field_name("function"),
            (_, "new_expression") => n.child_by_field_name("constructor"),
            _ => None,
        };
        if let Some(name) = target
            .filter(|t| matches!(t.kind(), "constant" | "identifier"))
            .and_then(|t| t.utf8_text(source.as_bytes()).ok())
            .filter(|s| s.len() <= 128 && s.starts_with(char::is_uppercase))
        {
            constructors
                .entry(start)
                .or_default()
                .insert(name.to_owned());
        }
        if matches!(
            kind,
            "call" | "call_expression" | "method_invocation" | "invocation_expression"
        ) {
            if let Some(mut node) = n
                .child_by_field_name("function")
                .or_else(|| n.child_by_field_name("name"))
                .or_else(|| n.child_by_field_name("method"))
            {
                // In a call such as value.parse::<Config>(), the final word
                // is a type argument. Follow the syntax field to the callee.
                if node.kind() == "generic_function" {
                    if let Some(function) = node.child_by_field_name("function") {
                        node = function;
                    }
                }
                // A match on the last word of `self.items.len()` cannot
                // establish a call to the containing type's own len method.
                // Use only lexical or current-receiver calls for automatic
                // reads. Explicit graph exploration can consider weaker links.
                if opening
                    && matches!(ext, "js" | "mjs" | "ts" | "jsx" | "tsx")
                    && node.kind() == "member_expression"
                    && node.child_by_field_name("property").is_some_and(|v| {
                        matches!(v.utf8_text(source.as_bytes()), Ok("call" | "apply"))
                    })
                {
                    if let Some(receiver) = node.child_by_field_name("object") {
                        node = receiver;
                    }
                }
                if let Some(word) = node
                    .utf8_text(source.as_bytes())
                    .ok()
                    .filter(|s| s.len() <= 256)
                    .and_then(|s| words(s).last())
                {
                    if explore {
                        imports.record(node, root, source, keys);
                    }
                    if explore
                        && link_checks < 8
                        && keys.contains(word)
                        && matches!(node.kind(), "attribute" | "member_expression")
                        && node
                            .child_by_field_name("object")
                            .is_some_and(|n| keys.contains(&source[n.byte_range()]))
                    {
                        link_checks += 1;
                        if let Some(link) = super::links::qualified(node, root, source, keys) {
                            links.push(link);
                        }
                    }
                    if attempts < 16
                        && keys.contains(word)
                        && !tree.root_node().has_error()
                        && matches!(node.kind(), "member_expression" | "attribute")
                        && prior.is_some_and(|shown| {
                            let row = node.end_position().row;
                            lines
                                .get(row)
                                .is_some_and(|line| shown.matches(&name, row, line))
                        })
                    {
                        attempts += 1;
                        receivers.extend(super::receivers::trace(node, source));
                    }
                    if standalone
                        && keys.contains(word)
                        && node.kind() == "identifier"
                        && n.child_by_field_name("function") == Some(node)
                    {
                        bare.entry(word.to_owned())
                            .or_default()
                            .insert(node.start_position().row);
                    }
                    if let Some(dispatch) = if opening {
                        local_call(n, node, source, ext)
                    } else {
                        Some(Dispatch::Implicit)
                    } {
                        calls
                            .entry(node.end_position().row)
                            .or_default()
                            .insert(word.to_owned(), dispatch);
                    }
                }
            }
        }
        let owner = matches!(
            kind,
            "type_spec"
                | "class_definition"
                | "class_declaration"
                | "impl_item"
                | "struct_item"
                | "enum_item"
                | "struct_specifier"
                | "interface_declaration"
                | "trait_item"
                | "class_specifier"
                | "class"
                | "module"
        );
        let function = matches!(
            kind,
            "function_definition"
                | "method_definition"
                | "function_item"
                | "function_declaration"
                | "method_declaration"
                | "generator_function_declaration"
                | "function"
                | "method"
                | "singleton_method"
                | "constructor_declaration"
                | "local_function_statement"
        );
        // A named expression can implement a requested recursive
        // operation inside a wrapper. Its name is private to that
        // expression, so do not treat it as a new module binding.
        let function = function
            || opening
                && kind == "function_expression"
                && n.parent()
                    .is_some_and(|p| p.kind() == "parenthesized_expression")
                && n.child_by_field_name("name")
                    .is_some_and(|id| keys.contains(&source[id.byte_range()]));
        let binding = matches!(
            kind,
            "alias"
                | "const_spec"
                | "var_spec"
                | "const_item"
                | "static_item"
                | "variable_declarator"
                | "assignment"
                | "enum_variant"
                | "assignment_expression"
                | "pair"
                | "type_item"
                | "type_alias_declaration"
                | "init_declarator"
                | "property_declaration"
        );
        if owner || function || binding {
            let declarator = if kind == "function_definition" {
                n.child_by_field_name("declarator")
            } else {
                None
            };
            let (binding, qualified) = if let Some(decl) = declarator {
                function_binding(decl)
                    .map_or((None, true), |(name, qualified)| (Some(name), qualified))
            } else {
                let name = ["name", "left", "key", "type", "declarator", "alias"]
                    .into_iter()
                    .find_map(|field| n.child_by_field_name(field));
                (name, false)
            };
            let name = binding
                .map(|mut node| {
                    // In impl<T> path::Cache<T>, the owner is Cache.
                    if kind == "impl_item" {
                        while let Some(inner) = match node.kind() {
                            "generic_type" | "reference_type" => node.child_by_field_name("type"),
                            "scoped_type_identifier" => node.child_by_field_name("name"),
                            _ => None,
                        } {
                            node = inner;
                        }
                    }
                    node
                })
                .and_then(|node| node.utf8_text(source.as_bytes()).ok())
                .and_then(|text| words(text).last())
                .unwrap_or("");
            if owner || function || !name.is_empty() {
                // Go methods live outside the type body.
                let receiver = n
                    .child_by_field_name("receiver")
                    .and_then(|r| r.named_child(0))
                    .and_then(|p| p.child_by_field_name("type"))
                    .and_then(|typ| typ.utf8_text(source.as_bytes()).ok())
                    .and_then(|typ| words(typ).next())
                    .unwrap_or_default()
                    .to_owned();
                // A const-bound arrow occupies the declaration's lexical
                // scope, even when the declaration itself is exported.
                let arrow = kind == "variable_declarator"
                    && n.parent()
                        .and_then(|p| p.child(0))
                        .is_some_and(|t| t.kind() == "const")
                    && n.child_by_field_name("value").is_some_and(|v| {
                        matches!(v.kind(), "arrow_function" | "function_expression")
                    });
                let parent = if arrow {
                    n.parent().and_then(|p| p.parent())
                } else {
                    n.parent()
                };
                let top_level = !qualified
                    && parent.is_some_and(|parent| {
                        parent == tree.root_node()
                            || parent.kind() == "export_statement"
                                && parent.parent() == Some(tree.root_node())
                    });
                let function = function || arrow && top_level;
                if explore
                    && link_checks < 8
                    && keys.contains(name)
                    && matches!(kind, "variable_declarator" | "assignment")
                {
                    link_checks += 1;
                    if let Some(link) = super::links::alias(n, root, source, keys) {
                        links.push(link);
                    }
                }
                // Only skip mapping entries that forward a name or import.
                // A function-valued property (including an anonymous arrow)
                // is itself an implementation, as is a literal data table.
                let alias = (opening
                    || standalone
                        && kind == "assignment"
                        && n.child_by_field_name("left")
                            .is_some_and(|v| v.kind() == "identifier"))
                    && (kind == "alias"
                        || matches!(
                            kind,
                            "pair" | "assignment_expression" | "variable_declarator" | "assignment"
                        ) && n
                            .child_by_field_name("value")
                            .or_else(|| n.child_by_field_name("right"))
                            .is_some_and(|v| match v.kind() {
                                "identifier" | "member_expression" | "attribute" => true,
                                "call_expression" => {
                                    v.child_by_field_name("function").is_some_and(|f| {
                                        f.utf8_text(source.as_bytes()) == Ok("require")
                                    })
                                }
                                _ => false,
                            }));
                // A property assignment like api.load = load does not
                // rebind the lexical load. Keep it in the graph so it can
                // still disqualify ambiguous calls through an object.
                let property_alias = opening
                    && kind == "assignment_expression"
                    && n.child_by_field_name("left").is_some_and(|lhs| {
                        lhs.kind() == "member_expression"
                            && lhs
                                .child_by_field_name("property")
                                .is_some_and(|p| p.utf8_text(source.as_bytes()) == Ok(name))
                    })
                    && n.child_by_field_name("right").is_some_and(|rhs| {
                        rhs.kind() == "identifier" && rhs.utf8_text(source.as_bytes()) == Ok(name)
                    });
                if opening
                    && kind == "assignment_expression"
                    && keys.contains(name)
                    && factories.len() < 4
                {
                    if let Some(span) = super::closures::captured(n, source) {
                        factories.push((start, span));
                    }
                }
                if function && !arrow {
                    methods.push(n);
                }
                if opening && function && keys.contains(name) {
                    requested.push(n);
                }
                if standalone
                    && function
                    && keys.contains(name)
                    && !root.has_error()
                    && root.descendant_count() <= 40_000
                {
                    property_end = property_end.max(stop);
                }
                if standalone && ext == "rs" && function && keys.contains(name) {
                    guards.record(n, source);
                }
                declarations.push(Declaration {
                    owner_header: if standalone && function && keys.contains(name) {
                        super::completion::owner_header(n, &lines)
                    } else {
                        None
                    },
                    mapping: standalone
                        && kind == "pair"
                        && n.child_by_field_name("key")
                            .is_some_and(|k| k.kind() == "property_identifier")
                        && n.child_by_field_name("value")
                            .is_some_and(|v| v.kind() == "identifier"),
                    alias,
                    property_alias,
                    top_level,
                    start,
                    end: stop,
                    name: name.to_owned(),
                    owner,
                    function,
                    has_declarator: declarator.is_some(),
                    // A method decorator belongs to that method. Otherwise a
                    // requested class can bring in pages of detached overload
                    // markers. Preserve the actual declaration row for callers.
                    scope_start: if standalone && function && ext == "py" {
                        n.parent()
                            .filter(|p| p.kind() == "decorated_definition")
                            .map_or(start, |p| p.start_position().row)
                    } else {
                        start
                    },
                    module_export: explore
                        && top_level
                        && function
                        && keys.contains(name)
                        && (ext == "py"
                            || parent.is_some_and(|p| {
                                p.kind() == "export_statement"
                                    && !p.child(1).is_some_and(|t| t.kind() == "default")
                            })),
                    implementation: standalone
                        && function
                        && keys.contains(name)
                        && match ext {
                            // The C++ grammar also classifies pure virtual,
                            // defaulted and deleted members as definitions.
                            _ if declarator.is_some() => n.child_by_field_name("body").is_some(),
                            "py" => n.child_by_field_name("body").is_some_and(|body| {
                                crate::search::definitions::concrete(body, source)
                            }),
                            // Abstract methods and external declarations may
                            // have the same node kind as an implementation.
                            "java" | "cs" | "go" => n.child_by_field_name("body").is_some(),
                            _ => true,
                        },
                    receiver,
                });
            }
        }
        let mut cursor = n.walk();
        let before = stack.len();
        stack.extend(n.named_children(&mut cursor));
        stack[before..].reverse();
    }
    let mut verified_calls = BTreeMap::<(usize, bool), Names>::new();
    // Check caller-local bindings independently of module uniqueness.
    // Use the stricter module and site proof to resolve name collisions.
    if opening && !root.has_error() && requested.len() <= 8 && root.descendant_count() <= 40000 {
        let mut seen = BTreeSet::new();
        let collisions: BTreeSet<_> = declarations
            .iter()
            .filter(|d| !seen.insert(&d.name))
            .map(|d| d.name.as_str())
            .collect();
        if !requested.is_empty() {
            let bindings = if !collisions.is_empty() || ext == "py" {
                super::super::support::module_bindings(root, source)
            } else {
                Default::default()
            };
            for caller in requested {
                // A parameter or local can shadow a file's only definition.
                // Do not treat missing module proof (for example a conditional
                // import) as evidence that a local binding exists.
                let mut lexical = Vec::new();
                let mut sites = std::collections::HashMap::new();
                let local_refs = super::super::support::visit_references(
                    caller,
                    source,
                    None,
                    |key, node, invoked| {
                        if invoked && !collisions.is_empty() {
                            sites.insert(key, node.start_position().row + 1);
                        }
                        if !key.1 {
                            lexical.push((key, node.end_position().row));
                        }
                    },
                );
                // A Python default expression is evaluated in the enclosing
                // scope. Even when the body calls a parameter, its displayed
                // default can independently reference a requested function.
                if ext == "py" && caller.parent() == Some(root) {
                    if let Some(params) = caller.child_by_field_name("parameters") {
                        for param in params.named_children(&mut params.walk()) {
                            if !matches!(
                                param.kind(),
                                "default_parameter" | "typed_default_parameter"
                            ) {
                                continue;
                            }
                            let Some(value) = param
                                .child_by_field_name("value")
                                .filter(|v| v.kind() == "identifier")
                            else {
                                continue;
                            };
                            let name = &source[value.byte_range()];
                            if keys.contains(name)
                                && !bindings.contains_key(name)
                                && !collisions.contains(name)
                                && declarations.iter().any(|d| {
                                    d.name == name
                                        && d.top_level
                                        && d.function
                                        && d.end <= caller.start_position().row
                                })
                            {
                                calls
                                    .entry(value.start_position().row)
                                    .or_default()
                                    .insert(name.to_owned(), Dispatch::Lexical);
                            }
                        }
                    }
                }
                for (key, row) in lexical {
                    if local_refs.get(&key) != Some(&true) {
                        if let Some(items) = calls.get_mut(&row) {
                            if matches!(items.get(key.0), Some(Dispatch::Lexical)) {
                                items.remove(key.0);
                            }
                        }
                    }
                }
                if collisions.is_empty() {
                    continue;
                }
                let (_, sites) = super::super::support::filter_enclosing_bindings(
                    caller, source, local_refs, sites,
                );
                if sites.len() > 64 {
                    continue;
                }
                for ((word, member), row) in sites {
                    if collisions.contains(word)
                        && (member
                            || (!bindings.contains_key(word)
                                && !super::super::support::conditional_name(root, source, &[word])))
                    {
                        verified_calls
                            .entry((row - 1, member))
                            .or_default()
                            .insert(word.to_owned());
                    }
                }
            }
        }
    }
    Some(File {
        helpers: if explore && ext != "py" {
            super::expansion::Helpers::collect(root, source, Path::new(&name), keys, &imports)
        } else {
            Default::default()
        },
        imports,
        guards,
        module: None,
        paths: if !root.has_error()
            && root.descendant_count() <= 40000
            && (opening || prior.is_some_and(|p| p.contains(Path::new(&name))))
        {
            super::chains::discover(&methods, source, keys)
        } else {
            Default::default()
        },
        factories,
        links,
        receivers,
        properties,
        constants: if standalone && declarations.iter().any(|d| d.implementation) {
            super::constants::collect(path, root, source)
        } else {
            Vec::new()
        },
        binding_reads: if opening {
            Vec::new()
        } else {
            super::bindings::collect(path, root, source)
        },
        opening_tree: (opening && !root.has_error() && root.descendant_count() <= 40000)
            .then_some(tree),
        operators,
        verified_calls,
        rust,
        name,
        lines,
        hits,
        weight: 1.,
        declarations,
        calls,
        bare,
        self_index,
        constructors,
        fields,
        plain_fields,
        visible,
    })
}

// Only for a walker-approved module identified by syntax in a retained file.
// Keep the same type, size, path, test, row and fingerprint checks.
pub(super) fn module(root: &Path, path: &Path) -> Option<File> {
    let marker = Names::from(["macro_rules".into(), "macro_use".into()]);
    let mut candidate = discover(path, &marker, false)?;
    candidate.names.clear();
    parse(
        root,
        &candidate,
        &Names::new(),
        &Scores::new(),
        &Default::default(),
    )
}

// A literal stem or immediate parent can explain one name only
// when at least two other names occur in the file.
fn qualifier<'a>(path: &'a Path, keys: &Names, has: impl Fn(&str) -> bool) -> Option<&'a str> {
    if keys.len() < 3 {
        return None;
    }
    [path.file_stem(), path.parent().and_then(|p| p.file_name())]
        .into_iter()
        .flatten()
        .filter_map(|s| s.to_str())
        .find(|&k| keys.contains(k) && keys.iter().all(|t| t == k || has(t)))
}

impl File {
    pub(super) fn visible_names(&self) -> BTreeSet<&str> {
        self.hits
            .iter()
            .filter(|(n, _)| self.visible[**n])
            .flat_map(|(_, hits)| hits.iter().map(String::as_str))
            .collect()
    }
}

pub fn shortlist(
    paths: &[std::path::PathBuf],
    root: &Path,
    keys: &Names,
    follow: &Names,
    shown: &super::visible::Shown,
    shared_only: bool,
) -> Result<(Vec<File>, Scores)> {
    // Keep the ordinary walker as the authority for ignores and tests.

    let all: Names = keys.union(follow).cloned().collect();
    let mut found: Vec<_> = paths
        .par_iter()
        .filter_map(|p| {
            let seen = shown.contains(p.strip_prefix(root).ok()?);
            if shared_only && !seen {
                return None;
            }
            discover(p, if seen { &all } else { keys }, shown.is_empty())
        })
        .collect();
    let mut idf = Scores::new();
    for c in &found {
        for k in &c.names {
            *idf.entry(k.clone()).or_default() += 1.0;
        }
    }
    for n in idf.values_mut() {
        *n = 1. / n.sqrt();
    }
    for c in &mut found {
        c.score = c.names.iter().map(|k| idf[k]).sum();
    }
    // Parsing every file that mentions a common name is too expensive.
    found.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.invocations.cmp(&a.invocations))
            .then_with(|| a.bytes.cmp(&b.bytes))
            .then_with(|| a.path.cmp(&b.path))
    });
    // Keep full source matches ahead of hints. A path can help enter
    // the parse window, but a comment does not qualify the parsed file.
    if shown.is_empty() && keys.len() >= 3 {
        found.sort_by_cached_key(|c| {
            if c.names.len() == keys.len() {
                return 0;
            }
            if c.path
                .strip_prefix(root)
                .is_ok_and(|p| qualifier(p, keys, |k| c.names.contains(k)).is_some())
            {
                1
            } else {
                2
            }
        });
    }
    const PARSE_LIMIT: usize = 24;
    let mut crowded = Names::new();
    if shown.is_empty() && found.len() > PARSE_LIMIT {
        let mut common = keys.clone();
        // Only caller slots can be replaced. A provider of another
        // requested symbol may legitimately omit this one.
        for c in &found[..PARSE_LIMIT] {
            if c.declarations.is_empty() {
                common.retain(|key| c.names.contains(key));
            }
        }
        reserve_definitions(&mut found, PARSE_LIMIT, &common, |c| c.declarations.clone());
        crowded = common;
    }
    found.truncate(PARSE_LIMIT);
    let mut files: Vec<_> = found
        .par_iter()
        .filter_map(|c| {
            parse(
                root,
                c,
                if shown.contains(c.path.strip_prefix(root).ok()?) {
                    &all
                } else {
                    keys
                },
                &idf,
                shown,
            )
        })
        .collect();
    files.sort_by(|a, b| {
        b.weight
            .total_cmp(&a.weight)
            .then_with(|| a.lines.len().cmp(&b.lines.len()))
            .then_with(|| a.name.cmp(&b.name))
    });
    // Repeated object keys can otherwise occupy every slot before the
    // file that actually calls those operations. Retire a file only when
    // *all* of its visible hits are forwarding keys already represented
    // alongside a requested implementation and the full query.
    if files.len() > 12 && shown.is_empty() && keys.len() >= 3 {
        let providers: Vec<Names> = files
            .iter()
            .filter(|f| {
                f.declarations
                    .iter()
                    .any(|d| d.implementation && f.visible[d.start])
                    && f.visible_names().len() == keys.len()
            })
            .map(|f| {
                f.declarations
                    .iter()
                    .filter(|d| d.mapping && f.visible[d.start] && keys.contains(&d.name))
                    .map(|d| d.name.clone())
                    .collect()
            })
            .filter(|terms: &Names| terms.len() >= 2)
            .collect();
        if !providers.is_empty() {
            files.retain(|f| {
                let terms = f.visible_names();
                if f.declarations
                    .iter()
                    .any(|d| d.implementation && f.visible[d.start])
                    || terms.len() < 2
                    || terms.len() == keys.len()
                    || !providers
                        .iter()
                        .any(|p| terms.iter().all(|k| p.contains(*k)))
                {
                    return true;
                }
                let aliases: BTreeSet<_> = f
                    .declarations
                    .iter()
                    .filter(|d| d.mapping)
                    .map(|d| (d.start, &d.name))
                    .collect();
                f.hits.iter().any(|(r, hits)| {
                    f.visible[*r]
                        && (f.calls.contains_key(r)
                            || hits.iter().any(|k| !aliases.contains(&(*r, k))))
                })
            });
        }
    }
    // A smaller project may reach only this second cutoff. Use actual
    // visible hits to test saturation after parsing.
    const FILE_LIMIT: usize = 12;
    if shown.is_empty() && files.len() > FILE_LIMIT {
        let mut common = keys.clone();
        let provider = |d: &Declaration, f: &File| {
            (d.owner || d.implementation) && f.visible[d.start] && keys.contains(&d.name)
        };
        for file in &files[..FILE_LIMIT] {
            if file.declarations.iter().any(|d| provider(d, file)) {
                continue;
            }
            let visible = file.visible_names();
            common.retain(|k| visible.contains(k.as_str()));
            if common.is_empty() {
                break;
            }
        }
        // A rescued definition can itself break a tie among callers for
        // another name. Preserve eligibility from both cutoffs.
        crowded.extend(common);
        reserve_definitions(&mut files, FILE_LIMIT, &crowded, |f| {
            f.declarations
                .iter()
                .filter(|d| provider(d, f))
                .map(|d| d.name.clone())
                .collect()
        });
    }
    files.truncate(FILE_LIMIT);
    Ok((files, idf))
}

fn local_call(
    call: tree_sitter::Node,
    callee: tree_sitter::Node,
    src: &str,
    ext: &str,
) -> Option<Dispatch> {
    let receiver = match callee.kind() {
        "identifier" | "field_identifier" | "constant" => call
            .child_by_field_name("receiver")
            .or_else(|| call.child_by_field_name("object")),
        "field_expression" => callee.child_by_field_name("value"),
        "member_expression" | "attribute" => callee.child_by_field_name("object"),
        "selector_expression" => callee.child_by_field_name("operand"),
        _ => return None,
    };
    let Some(receiver) = receiver else {
        return Some(
            if matches!(
                ext,
                "py" | "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" | "rs" | "go"
            ) {
                Dispatch::Lexical
            } else {
                Dispatch::Implicit
            },
        );
    };
    let Ok(name) = receiver.utf8_text(src.as_bytes()) else {
        return None;
    };
    if ext != "go" && matches!(name, "self" | "this") {
        return Some(Dispatch::Current);
    }
    if ext != "go" || receiver.kind() != "identifier" {
        return None;
    }
    std::iter::successors(call.parent(), |p| p.parent())
        .take(32)
        .find(|p| p.kind() == "method_declaration")
        .and_then(|p| p.child_by_field_name("receiver"))
        .and_then(|r| r.named_child(0))
        .and_then(|p| p.child_by_field_name("name"))
        .is_some_and(|id| id.utf8_text(src.as_bytes()) == Ok(name))
        .then_some(Dispatch::Current)
}
