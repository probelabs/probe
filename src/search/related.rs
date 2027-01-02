//! Scoped references with a statically identifiable target. Resolve module
//! names against the caller's filtered source set. Never walk directories or
//! load external packages, and decline ambiguous declarations.
pub(super) mod commonjs;
pub(super) mod direct_callers;
pub(super) mod peer;
mod qualified;

pub(super) fn unconditional(path: &Path, node: Node, src: &str) -> bool {
    path.extension().is_none_or(|s| s != "rs") || qualified::rust::unconditional(node, src)
}
use super::{
    definitions::{term, term_mask, words},
    support::{
        self, declaration, focus_node, range, references, references_with_sites, supporting_source,
        text, unwrap_declaration, Kind,
    },
};
use crate::{
    language::{factory::get_language_impl, get_or_parse_tree_pooled, is_test_file},
    models::{CallSite, ContextRole, SearchResult},
};
pub(super) use qualified::flow::consumed;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::File,
    io::Read,
    path::{Component, Path, PathBuf},
};
use tree_sitter::{Node, Tree};

const MAX_BYTES: u64 = 1024 * 1024;
const MAX_IMPORT_FILES: usize = 6;
const MAX_GO_SIBLINGS: usize = 64;
const MAX_GO_BYTES: u64 = 4 * MAX_BYTES;
const MAX_GO_SCAN: u64 = 8 * MAX_BYTES;

// Check for ambiguous names in oversized generated Go files without
// allocating an AST. If the complete check cannot fit, decline the link.
fn scan_large_go(path: &Path, remaining: &mut u64) -> Option<String> {
    let input = File::open(path).ok()?;
    let size = input.metadata().ok()?.len();
    *remaining = remaining.checked_sub(size)?;
    let mut source = String::new();
    input.take(size + 1).read_to_string(&mut source).ok()?;
    (source.len() as u64 == size).then_some(source)
}

fn has_identifier(source: &str, name: &str) -> bool {
    // Most package siblings do not mention the name. Skip Unicode word
    // splitting on a proven byte miss, preserving the exact boundary test
    // for every possible match (including substrings of other identifiers).
    if source.len() >= 4096 && memchr::memmem::find(source.as_bytes(), name.as_bytes()).is_none() {
        return false;
    }
    source
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .any(|word| word == name)
}

// Free functions require a preceding func token. A single-name var
// binding can also supply a function literal, including in a var group.
// Retain comments and line breaks for the AST to resolve. This is a
// negative prefilter only, never evidence that a binding exists.
fn may_define_go_delegate(source: &str, name: &str) -> bool {
    let word = |c: char| c == '_' || c.is_alphanumeric();
    source.match_indices(name).any(|(pos, _)| {
        let left = &source[..pos];
        let right = &source[pos + name.len()..];
        if left.ends_with(word) || right.starts_with(word) {
            return false;
        }
        let prefix = left.trim_end_matches([' ', '\t']);
        prefix.is_empty()
            || prefix.ends_with("func")
            // A parenthesized type can follow a name in a var spec.
            || prefix.ends_with("var")
            || prefix.ends_with("*/")
            || prefix.ends_with(['\n', '\r', '(', ';'])
    })
}

#[derive(Debug)]
pub(super) struct Import {
    pub(super) file: PathBuf,
    pub(super) symbol: String,
    pub(super) local: String,
}

pub(super) fn read_source(path: &Path) -> Option<String> {
    if crate::language::extensions::declaration_stub(path) {
        return None;
    }
    let ext = crate::language::extensions::grammar(path.extension()?.to_str()?);
    if !matches!(
        ext,
        "py" | "js"
            | "mjs"
            | "cjs"
            | "jsx"
            | "ts"
            | "tsx"
            | "rs"
            | "go"
            | "java"
            | "cpp"
            | "cc"
            | "cxx"
            | "h"
            | "hpp"
            | "hxx"
            | "hh"
    ) {
        return None;
    }
    read_bounded(path)
}

pub(super) fn read_bounded(path: &Path) -> Option<String> {
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return None;
    }
    let mut src = String::new();
    file.take(MAX_BYTES + 1).read_to_string(&mut src).ok()?;
    if src.len() as u64 > MAX_BYTES {
        return None;
    }
    Some(src)
}

pub(super) fn parse(path: &Path) -> Option<(String, Tree)> {
    let src = read_source(path)?;
    let ext = path.extension()?.to_str()?;
    let tree = get_or_parse_tree_pooled(&path.to_string_lossy(), &src, ext).ok()?;
    Some((src, tree))
}

// The search walker may follow linked directories. Import expansion must
// not traverse a link out of the caller's source tree. Retain shared prefixes
// verbatim: an explicitly searched checkout can itself be under a symlink.
pub(super) fn direct_path(caller: &Path, target: &Path) -> bool {
    target
        .ancestors()
        .take_while(|p| !caller.starts_with(p))
        .all(|p| p.symlink_metadata().is_ok_and(|m| !m.is_symlink()))
}

fn unique(paths: impl IntoIterator<Item = PathBuf>, allowed: &HashSet<PathBuf>) -> Option<PathBuf> {
    let mut paths = paths.into_iter().filter(|path| allowed.contains(path));
    let first = paths.next()?;
    paths.next().is_none().then_some(first)
}

fn relative_module(caller: &Path, spec: &str) -> Option<PathBuf> {
    if !spec.starts_with("./") && !spec.starts_with("../") {
        return None;
    }
    let mut base = caller.parent()?.to_owned();
    for component in Path::new(spec).components() {
        match component {
            Component::Normal(s) => base.push(s),
            Component::CurDir => {}
            Component::ParentDir if base.pop() => {}
            _ => return None,
        }
    }
    Some(base)
}

pub(super) fn javascript_path(
    caller: &Path,
    spec: &str,
    allowed: &HashSet<PathBuf>,
) -> Option<PathBuf> {
    let base = relative_module(caller, spec)?;
    if let Some(ext) = base.extension().and_then(|e| e.to_str()) {
        if allowed.contains(&base) {
            return Some(base);
        }
        // NodeNext TypeScript sources can use the emitted JS extension.
        if crate::language::extensions::TYPESCRIPT.contains(&caller.extension()?.to_str()?) {
            let sources: &[&str] = match ext {
                "js" => &["ts", "tsx"],
                "mjs" => &["mts"],
                "cjs" => &["cts"],
                _ => return None,
            };
            let candidate = unique(sources.iter().map(|e| base.with_extension(e)), allowed)?;
            // A language or ignore filter may hide the explicitly imported
            // file. Substitution is only evidence when the output is absent.
            if direct_path(caller, &candidate)
                && base
                    .symlink_metadata()
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            {
                return Some(candidate);
            }
        }
        return None;
    }
    unique(
        ["js", "jsx", "ts", "tsx"]
            .into_iter()
            .flat_map(|e| [base.with_extension(e), base.join("index").with_extension(e)]),
        allowed,
    )
}

fn python_path(caller: &Path, spec: &str, allowed: &HashSet<PathBuf>) -> Option<PathBuf> {
    python_path_or(caller, spec, allowed, || None)
}

// An ambiguous local match must never fall through to a workspace package.
fn python_path_or(
    caller: &Path,
    spec: &str,
    allowed: &HashSet<PathBuf>,
    fallback: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    let module = spec.trim_start_matches('.');
    if module.is_empty() {
        return None;
    }
    let path: PathBuf = module.split('.').collect();
    let dots = spec.len() - module.len();
    let dir = caller.parent()?;
    let dirs = dir
        .ancestors()
        .skip(dots.saturating_sub(1))
        .take(if dots == 0 { 12 } else { 1 });
    let mut candidates = dirs
        .flat_map(|d| {
            let base = d.join(&path);
            [base.with_extension("py"), base.join("__init__.py")]
        })
        .filter(|p| allowed.contains(p));
    match candidates.next() {
        Some(first) => candidates.next().is_none().then_some(first),
        None if dots == 0 => fallback(),
        None => None,
    }
}

fn rust_path(caller: &Path, path: &str, allowed: &HashSet<PathBuf>) -> Option<PathBuf> {
    let dir = caller.parent()?;
    let mut parts = path.split("::").peekable();
    let mut base = match parts.next()? {
        "crate" => dir
            .ancestors()
            .find(|p| {
                p.ends_with("src")
                    || allowed.contains(&p.join("lib.rs"))
                    || allowed.contains(&p.join("main.rs"))
            })?
            .to_owned(),
        "self" | "super" => {
            let mut base = dir.to_owned();
            if !matches!(
                caller.file_name()?.to_str()?,
                "mod.rs" | "lib.rs" | "main.rs"
            ) {
                base.push(caller.file_stem()?);
            }
            if path.starts_with("super") && !base.pop() {
                return None;
            }
            base
        }
        _ => return None,
    };
    while parts.peek() == Some(&"super") {
        parts.next();
        if !base.pop() {
            return None;
        }
    }
    if parts.peek().is_none() {
        return unique(
            ["mod.rs", "lib.rs", "main.rs"]
                .map(|f| base.join(f))
                .into_iter()
                .chain([base.with_extension("rs")]),
            allowed,
        );
    }
    base.extend(parts);
    unique([base.with_extension("rs"), base.join("mod.rs")], allowed)
}

// Flatten use trees including nested groups, preserving the local alias.
fn rust_use_paths<'a>(arg: Node, src: &'a str) -> Vec<(Vec<&'a str>, &'a str)> {
    let mut out = Vec::new();
    let mut pending = vec![(arg, Vec::new())];
    while let Some((part, mut path)) = pending.pop() {
        match part.kind() {
            "scoped_use_list" => {
                if let (Some(id), Some(list)) = (
                    part.child_by_field_name("path"),
                    part.child_by_field_name("list"),
                ) {
                    path.extend(text(id, src).split("::"));
                    pending.push((list, path));
                }
            }
            "use_list" => pending.extend(
                part.named_children(&mut part.walk())
                    .map(|item| (item, path.clone())),
            ),
            "use_as_clause" | "scoped_identifier" | "identifier" | "self" => {
                let target = if part.kind() == "use_as_clause" {
                    part.child_by_field_name("path").unwrap_or(part)
                } else {
                    part
                };
                if target.kind() != "self" {
                    path.extend(text(target, src).split("::"));
                }
                let Some(name) = part
                    .child_by_field_name("alias")
                    .map(|n| text(n, src))
                    .or_else(|| path.last().copied())
                else {
                    continue;
                };
                out.push((path, name));
            }
            _ => {}
        }
    }
    out
}

fn rust_bindings<'a>(argument: Node, src: &'a str) -> Vec<(String, &'a str, &'a str)> {
    rust_use_paths(argument, src)
        .into_iter()
        .filter_map(|(mut path, local)| {
            let symbol = path.pop()?;
            (!path.is_empty()).then(|| (path.join("::"), symbol, local))
        })
        .collect()
}

pub(super) fn resolve(
    caller: &Path,
    allowed: &HashSet<PathBuf>,
    root: Node,
    src: &str,
) -> Vec<Import> {
    resolve_imports(caller, allowed, root, src, None)
}

// In a crate root a bare path can name a local module. Use this extra
// binding only for verified calls. Public type re-exports must not compete
// with constructors when ranking the result of a call.
fn resolve_imports(
    caller: &Path,
    allowed: &HashSet<PathBuf>,
    root: Node,
    src: &str,
    calls: Option<&HashMap<(&str, bool), bool>>,
) -> Vec<Import> {
    import_sites(caller, allowed, root, src, calls)
        .into_iter()
        .map(|(import, _)| import)
        .collect()
}

pub(super) fn import_sites<'t>(
    caller: &Path,
    allowed: &HashSet<PathBuf>,
    root: Node<'t>,
    src: &str,
    calls: Option<&HashMap<(&str, bool), bool>>,
) -> Vec<(Import, Node<'t>)> {
    import_sites_with(caller, allowed, root, src, calls, |spec| {
        python_path(caller, spec, allowed)
    })
}

fn import_sites_with<'t>(
    caller: &Path,
    allowed: &HashSet<PathBuf>,
    root: Node<'t>,
    src: &str,
    calls: Option<&HashMap<(&str, bool), bool>>,
    python: impl Fn(&str) -> Option<PathBuf>,
) -> Vec<(Import, Node<'t>)> {
    let root_modules = (calls.is_some()
        && matches!(
            caller.file_name().and_then(|f| f.to_str()),
            Some("lib.rs" | "main.rs")
        ))
    .then(|| qualified::rust::root_modules(root, src));
    let mut imports = Vec::new();
    let mut seen = HashSet::new();
    let mut ambiguous = HashSet::new();
    let mut cursor = root.walk();
    for node in root.named_children(&mut cursor).filter(|n| !n.has_error()) {
        let mut bind = |file: Option<&PathBuf>, symbol: &str, local: &str| {
            if !seen.insert(local.to_owned()) {
                ambiguous.insert(local.to_owned());
            }
            if let Some(file) = file.filter(|p| *p != caller) {
                imports.push((
                    Import {
                        file: file.clone(),
                        symbol: symbol.to_owned(),
                        local: local.to_owned(),
                    },
                    node,
                ));
            }
        };

        match node.kind() {
            "import_from_statement" => {
                let Some(module) = node.child_by_field_name("module_name") else {
                    continue;
                };
                let target = python(text(module, src));
                let mut c = node.walk();
                for item in node.children_by_field_name("name", &mut c) {
                    let name = text(item.child_by_field_name("name").unwrap_or(item), src);
                    let alias = item
                        .child_by_field_name("alias")
                        .map_or(name, |n| text(n, src));
                    bind(target.as_ref(), name, alias);
                }
            }
            "import_statement" => {
                let Some(source) = node.child_by_field_name("source") else {
                    continue;
                };
                if node.child(1).is_some_and(|n| n.kind() == "type") {
                    continue;
                }
                let spec = text(source, src).trim_matches(['\'', '"']);
                let target = javascript_path(caller, spec, allowed);
                let Some(clause) = node.named_child(0).filter(|n| n.kind() == "import_clause")
                else {
                    continue;
                };
                let mut c = clause.walk();
                for item in clause.named_children(&mut c) {
                    if item.kind() == "identifier" {
                        bind(target.as_ref(), "default", text(item, src));
                    } else if item.kind() == "namespace_import" {
                        if let Some(alias) = item.named_child(0) {
                            bind(target.as_ref(), "*", text(alias, src));
                        }
                    } else if item.kind() == "named_imports" {
                        let mut list = item.walk();
                        for spec in item.named_children(&mut list) {
                            if spec.child(0).is_some_and(|n| n.kind() == "type") {
                                continue;
                            }
                            let Some(name) = spec.child_by_field_name("name") else {
                                continue;
                            };
                            let local = spec.child_by_field_name("alias").unwrap_or(name);
                            bind(target.as_ref(), text(name, src), text(local, src));
                        }
                    }
                }
            }
            "use_declaration" => {
                let Some(arg) = node.child_by_field_name("argument") else {
                    continue;
                };
                for (module, symbol, local) in rust_bindings(arg, src) {
                    let scoped;
                    let name = if root_modules
                        .as_ref()
                        .is_some_and(|set| set.contains(module.as_str()))
                        && calls.is_some_and(|refs| refs.get(&(local, false)) == Some(&true))
                        && qualified::rust::unconditional(node, src)
                    {
                        scoped = format!("self::{module}");
                        &scoped
                    } else {
                        &module
                    };
                    bind(rust_path(caller, name, allowed).as_ref(), symbol, local);
                }
            }
            _ => {
                if let Some((name, _)) = declaration(node, src) {
                    bind(None, name, name);
                }
            }
        }
    }
    let mut checked = HashMap::new();
    imports.retain(|(i, _)| {
        !ambiguous.contains(&i.local)
            && *checked
                .entry(i.file.clone())
                .or_insert_with(|| direct_path(caller, &i.file))
    });
    imports
}

// Resolve the type prefix of an associated call using the same module
// and alias checks as direct calls. Never strip an external crate prefix
// and then guess the target by its final component.
pub(super) fn rust_owner_path(
    caller: &Path,
    allowed: &HashSet<PathBuf>,
    root: Node,
    src: &str,
    path: &str,
) -> Option<PathBuf> {
    let crate_root = matches!(
        caller.file_name().and_then(|f| f.to_str()),
        Some("lib.rs" | "main.rs")
    );
    let declared = qualified::rust::root_modules(root, src);
    let Some((module, _)) = path.rsplit_once("::") else {
        let calls = HashMap::from([((path, false), true)]);
        let file = resolve_imports(caller, allowed, root, src, Some(&calls))
            .into_iter()
            .find(|i| i.local == path && i.symbol == path)?
            .file;
        if crate_root
            && !declared.iter().any(|name| {
                rust_path(caller, &format!("self::{name}"), allowed).as_ref() == Some(&file)
            })
        {
            return None;
        }
        return Some(file);
    };
    // A qualified path can still start with a re-export or alias. Only
    // follow explicit prefixes whose module table we actually have.
    let module = if let Some((prefix, local)) = module.split_once("::") {
        if !(prefix == "self" || (prefix == "crate" && crate_root)) || !declared.contains(local) {
            return None;
        }
        format!("self::{local}")
    } else if declared.contains(module) {
        format!("self::{module}")
    } else {
        qualified::rust::imported_modules(root, src).remove(module)??
    };
    rust_path(caller, &module, allowed).filter(|file| direct_path(caller, file))
}

// A type-only import can corroborate an independently requested caller.
// It must never authorize a runtime call edge.
pub(super) fn mentions_import(
    path: &Path,
    target: &Path,
    name: &str,
    allowed: &HashSet<PathBuf>,
) -> bool {
    if !allowed.contains(path) || !allowed.contains(target) {
        return false;
    }
    let Some((src, tree)) = parse(path) else {
        return false;
    };
    let root = tree.root_node();
    let mut scopes = vec![root];
    if path.extension().is_some_and(|e| e == "py") {
        scopes.extend(
            commonjs::named(root)
                .filter(|n| {
                    n.kind() == "if_statement"
                        && n.child_by_field_name("condition").is_some_and(|c| {
                            matches!(
                                text(c, &src),
                                "TYPE_CHECKING" | "typing.TYPE_CHECKING" | "t.TYPE_CHECKING"
                            )
                        })
                })
                .filter_map(|n| n.child_by_field_name("consequence")),
        );
    }
    scopes.into_iter().any(|scope| {
        resolve(path, allowed, scope, &src)
            .iter()
            .any(|i| i.file == target && i.symbol == name)
    })
}

// A local use is not necessarily exported. Check both scope uniqueness
// and the visibility of the specific use tree before following a facade.
pub(super) fn rust_reexport(
    path: &Path,
    target: &Path,
    symbol: &str,
    allowed: &HashSet<PathBuf>,
) -> bool {
    if !allowed.contains(path) || !allowed.contains(target) {
        return false;
    }
    let Some((src, tree)) = parse(path) else {
        return false;
    };
    let root = tree.root_node();
    if !resolve(path, allowed, root, &src)
        .iter()
        .any(|i| i.local == symbol && i.symbol == symbol && i.file == target)
    {
        return false;
    }
    let mut cursor = root.walk();
    let exported = root.named_children(&mut cursor).any(|n| {
        n.kind() == "use_declaration"
            && n.named_child(0).is_some_and(|v| {
                v.kind() == "visibility_modifier" && matches!(text(v, &src), "pub" | "pub(crate)")
            })
            && n.child_by_field_name("argument").is_some_and(|arg| {
                rust_bindings(arg, &src)
                    .iter()
                    .any(|(_, name, local)| *name == symbol && *local == symbol)
            })
    });
    exported
}

pub(super) fn rust_type_import(root: Node, src: &str, symbol: &str) -> Option<()> {
    let binding = commonjs::single(commonjs::named(root).filter(|node| {
        node.kind() == "use_declaration"
            && node.child_by_field_name("argument").is_some_and(|arg| {
                rust_use_paths(arg, src)
                    .iter()
                    .any(|(_, local)| *local == symbol)
            })
    }))?;
    qualified::rust::unconditional(binding, src).then_some(())
}

// A child may use a private binding in its parent. For a related
// method require both sibling modules and the type import to agree.
// Do not make the parent binding a public re-export.
pub(super) fn rust_parent_type(
    caller: &Path,
    parent: &Path,
    target: &Path,
    symbol: &str,
    allowed: &HashSet<PathBuf>,
) -> Option<()> {
    if rust_path(caller, "super", allowed)?.as_path() != parent
        || !direct_path(caller, parent)
        || !allowed.contains(target)
    {
        return None;
    }
    let (src, tree) = parse(parent)?;
    let root = tree.root_node();
    let modules = qualified::rust::root_modules(root, &src);
    for file in [caller, target] {
        let name = if file.file_name()? == "mod.rs" {
            file.parent()?.file_name()?
        } else {
            file.file_stem()?
        }
        .to_str()?;
        if !modules.contains(name)
            || rust_path(parent, &format!("self::{name}"), allowed)?.as_path() != file
        {
            return None;
        }
    }
    rust_type_import(root, &src, symbol)?;
    (rust_owner_path(parent, allowed, root, &src, symbol)?.as_path() == target).then_some(())
}

pub(super) fn imports(caller: &Path, allowed: &HashSet<PathBuf>) -> Vec<Import> {
    if !allowed.contains(caller) {
        return Vec::new();
    }
    parse(caller).map_or_else(Vec::new, |(src, tree)| {
        resolve(caller, allowed, tree.root_node(), &src)
    })
}

type PythonModules<'a> = HashMap<&'a str, Option<(&'a str, String)>>;

// Both forward and reverse navigation must exclude overwritten module attributes.
fn python_modules<'a>(
    root: Node<'_>,
    src: &'a str,
    wanted: impl Fn(&'a str) -> bool,
) -> (PythonModules<'a>, HashSet<String>) {
    let mut modules = HashMap::new();
    let mut c = root.walk();
    for node in root.named_children(&mut c) {
        if !matches!(node.kind(), "import_from_statement" | "import_statement") || node.has_error()
        {
            continue;
        }
        let prefix = node
            .child_by_field_name("module_name")
            .map(|n| text(n, src));
        let mut names = node.walk();
        for item in node.children_by_field_name("name", &mut names) {
            let name = text(item.child_by_field_name("name").unwrap_or(item), src);
            let alias = item
                .child_by_field_name("alias")
                .map_or(name, |n| text(n, src));
            let binding = alias.split('.').next().unwrap_or(alias);
            if !wanted(binding) {
                continue;
            }
            let module = match prefix {
                None => name.to_owned(),
                Some(p) if p.ends_with('.') => format!("{p}{name}"),
                Some(p) => format!("{p}.{name}"),
            };
            modules
                .entry(binding)
                .and_modify(|e| *e = None)
                .or_insert(Some((alias, module)));
        }
    }
    if modules.is_empty() {
        return (modules, HashSet::new());
    }
    // A module attribute can be replaced even when its import is still
    // bound. Inspect hidden statements too, before recording call sites.
    // Keep unrelated members of the same module eligible.
    let bindings = support::module_bindings(root, src);
    modules.retain(|name, binding| {
        binding.is_some() && bindings.get(name) == Some(&support::Binding::Import)
    });
    // Follow simple dotted paths even through parentheses. A call or
    // subscript produces another object, not an import binding.
    fn dotted_path(mut node: Node, src: &str) -> Option<String> {
        let mut parts = Vec::new();
        loop {
            match node.kind() {
                "attribute" => {
                    parts.push(text(node.child_by_field_name("attribute")?, src));
                    node = node.child_by_field_name("object")?;
                }
                "parenthesized_expression" => {
                    node = node
                        .named_children(&mut node.walk())
                        .find(|n| !n.is_extra())?;
                }
                "identifier" => {
                    parts.push(text(node, src));
                    parts.reverse();
                    return Some(parts.join("."));
                }
                _ => return None,
            }
        }
    }
    let mut writes = HashSet::new();
    let mut pending = vec![(root, true)];
    while let Some((node, module_scope)) = pending.pop() {
        // Conditional suites share module scope. A separate function's
        // local alias does not change the caller's imported object.
        let nested = matches!(
            node.kind(),
            "function_definition" | "class_definition" | "lambda"
        );
        if module_scope {
            if nested || node.kind() == "named_expression" {
                if let Some(name) = node.child_by_field_name("name") {
                    modules.remove(text(name, src));
                }
            } else if node.parent() != Some(root)
                && matches!(node.kind(), "import_statement" | "import_from_statement")
            {
                for item in node.children_by_field_name("name", &mut c) {
                    let alias = item.child_by_field_name("alias").unwrap_or(item);
                    modules.remove(text(alias, src).split('.').next().unwrap_or(""));
                }
            }
        }
        if node.kind() == "call"
            && node.child_by_field_name("function").is_some_and(|f| {
                matches!(
                    text(f, src),
                    "setattr" | "delattr" | "builtins.setattr" | "builtins.delattr"
                )
            })
        {
            if let Some(args) = node.child_by_field_name("arguments") {
                let mut cursor = args.walk();
                let mut values = args.named_children(&mut cursor).filter(|a| !a.is_extra());
                if let Some(receiver) = values.next().and_then(|n| dotted_path(n, src)) {
                    // Dynamic keys can replace any member. A plain quoted
                    // name invalidates just that member.
                    let key = values.next().and_then(|n| {
                        let s = text(n, src);
                        let quote = s.chars().next().filter(|&c| matches!(c, '\'' | '"'))?;
                        s.strip_prefix(quote)?
                            .strip_suffix(quote)
                            .filter(|k| k.chars().all(|c| c.is_alphanumeric() || c == '_'))
                    });
                    writes.insert(match key {
                        Some(key) => format!("{receiver}.{key}"),
                        None => receiver,
                    });
                }
            }
        }
        let target = match node.kind() {
            "assignment" | "augmented_assignment" | "for_statement" => {
                node.child_by_field_name("left")
            }
            "delete_statement" => node.named_child(0),
            _ => None,
        };
        if let Some(lhs) = target {
            let mut targets = vec![lhs];
            while let Some(target) = targets.pop() {
                for leaf in support::assignment_targets(target) {
                    match leaf.kind() {
                        "identifier" if module_scope => {
                            modules.remove(text(leaf, src));
                        }
                        "attribute" => {
                            if let Some(path) = dotted_path(leaf, src) {
                                writes.insert(path);
                            }
                        }
                        // del accepts ordinary expressions, including tuples.
                        "expression_list" | "tuple" | "list" | "parenthesized_expression" => {
                            targets.extend(leaf.named_children(&mut c));
                        }
                        _ => {}
                    }
                }
            }
        }
        if modules.is_empty() {
            return (modules, HashSet::new());
        }
        pending.extend(
            node.named_children(&mut c)
                .map(|n| (n, module_scope && !nested)),
        );
    }
    (modules, writes)
}

// Resolve direct calls and named constants on explicitly imported Python modules. The
// ordinary reference pass already excludes local bindings and hidden rows.
fn python_calls<'a>(
    scope: &Scope<'a>,
    refs: &mut HashMap<(&'a str, bool), bool>,
    sites: &mut HashMap<(&'a str, bool), usize>,
) -> Vec<Import> {
    let Scope {
        path: caller,
        allowed,
        root,
        focus,
        src,
        ..
    } = *scope;
    let rows = scope.rows.as_ref();
    let (modules, writes) =
        python_modules(root, src, |binding| refs.contains_key(&(binding, false)));
    if modules.is_empty() {
        return Vec::new();
    }
    let mut c = root.walk();
    let mut stack = vec![focus];
    let mut calls = HashMap::new();
    let mut constants = Vec::new();
    while let Some(node) = stack.pop() {
        if matches!(node.kind(), "import_statement" | "import_from_statement") {
            // A function-local import changes name resolution.
            return Vec::new();
        }
        if node != focus
            && matches!(
                node.kind(),
                "function_definition" | "lambda" | "class_definition"
            )
        {
            continue;
        }
        stack.extend(node.named_children(&mut c));
        let (func, invoked) = match node.kind() {
            "call" => {
                let Some(f) = node
                    .child_by_field_name("function")
                    .filter(|f| f.kind() == "attribute")
                else {
                    continue;
                };
                (f, true)
            }
            // A module constant passed to a call or tested in a condition
            // can explain the operation without being an invocation itself.
            "attribute"
                if !node
                    .parent()
                    .is_some_and(|p| p.child_by_field_name("function") == Some(node)) =>
            {
                let Some(id) = node.child_by_field_name("attribute") else {
                    continue;
                };
                let key = text(id, src);
                if !key.chars().any(char::is_uppercase) || key.chars().any(char::is_lowercase) {
                    continue;
                }
                (node, false)
            }
            _ => continue,
        };
        let (Some(obj), Some(attr)) = (
            func.child_by_field_name("object"),
            func.child_by_field_name("attribute"),
        ) else {
            continue;
        };
        if rows.is_some_and(|r| !r.contains(&attr.start_position().row)) {
            continue;
        }
        let receiver = text(obj, src);
        let Some(Some((alias, module))) =
            modules.get(receiver.split('.').next().unwrap_or(receiver))
        else {
            continue;
        };
        if *alias != receiver
            || writes.contains(receiver)
            || writes.contains(&format!("{receiver}.{}", text(attr, src)))
        {
            continue;
        }
        let local = text(func, src);
        if !invoked {
            if constants.len() < 64 {
                constants.push((local, module, text(attr, src)));
            }
            continue;
        }
        if calls.contains_key(local) {
            continue;
        }
        let Some(file) = python_path(caller, module, allowed) else {
            continue;
        };
        if file == caller || !direct_path(caller, &file) {
            continue;
        }
        refs.insert((local, false), true);
        sites.insert((local, false), attr.start_position().row + 1);
        calls.insert(
            local,
            Import {
                file,
                symbol: text(attr, src).to_owned(),
                local: local.to_owned(),
            },
        );
        if calls.len() >= 64 {
            break;
        }
    }
    // Calls have priority. Only spend remaining slots on values from a
    // single module binding, with no visible overwrite of the attribute.
    if !constants.is_empty() && calls.len() < 64 {
        for (local, module, symbol) in constants {
            if calls.len() >= 64 {
                break;
            }
            if calls.contains_key(local) {
                continue;
            }
            let Some(file) = python_path(caller, module, allowed) else {
                continue;
            };
            if file == caller || !direct_path(caller, &file) {
                continue;
            }
            refs.insert((local, false), false);
            calls.insert(
                local,
                Import {
                    file,
                    symbol: symbol.to_owned(),
                    local: local.to_owned(),
                },
            );
        }
    }
    calls.into_values().collect()
}

pub(in crate::search) fn go_package<'a>(root: Node, src: &'a str) -> Option<&'a str> {
    let mut c = root.walk();
    let clause = root
        .named_children(&mut c)
        .find(|n| n.kind() == "package_clause")?;
    Some(text(clause.named_child(0)?, src))
}

// A returned call or a guard explains the result. Incidental calls elsewhere
// in the body (e.g. logging) require separate evidence from the query.
fn decision_names<'a>(
    focus: Node<'a>,
    src: &'a str,
    rows: Option<&HashSet<usize>>,
    query: &[String],
) -> HashSet<&'a str> {
    let mut names = HashSet::new();
    let mut assignments = Vec::new();
    let mut returned_values = HashSet::new();
    let mut transforms = HashMap::<(&str, &str), Vec<&str>>::new();
    let visible = |node: Node| rows.is_none_or(|r| r.contains(&node.start_position().row));
    // A sequence of apply(destination, transform(...)) calls can construct
    // the return value without ever rebinding it. Restrict this inference
    // to direct calls and one nested argument, never arbitrary log arguments.
    let transform = |call: Node| {
        let function = call.child_by_field_name("function")?;
        let args = call.child_by_field_name("arguments")?;
        let dest = args.named_child(0)?;
        let operation = args.named_child(1)?.child_by_field_name("function")?;
        if args.named_child_count() != 2
            || ![function, dest, operation]
                .iter()
                .all(|&n| n.kind() == "identifier" && visible(n))
        {
            return None;
        }
        let name = text(function, src);
        if matches!(
            name,
            "log" | "print" | "debug" | "warn" | "trace" | "info" | "error" | "printf"
        ) {
            return None;
        }
        Some(((text(dest, src), name), text(operation, src)))
    };
    let Some(body) = focus.child_by_field_name("body") else {
        return names;
    };
    let mut stack = vec![(
        body,
        focus.kind() == "arrow_function" && body.kind() != "statement_block",
    )];
    while let Some((n, active)) = stack.pop() {
        let fields = match n.kind() {
            "assignment" | "short_var_declaration" => Some(("left", "right")),
            "variable_declarator" => Some(("name", "value")),
            "let_declaration" => Some(("pattern", "value")),
            _ => None,
        };
        if let Some((key, val)) = fields {
            if let (Some(key), Some(val)) = (n.child_by_field_name(key), n.child_by_field_name(val))
            {
                assignments.push((key, val));
            }
        }
        if active
            && matches!(n.kind(), "identifier" | "attribute")
            && rows.is_none_or(|r| r.contains(&n.start_position().row))
        {
            names.insert(text(n, src));
        }
        let returned = matches!(n.kind(), "return_statement" | "return_expression");
        if n.kind() == "expression_statement" {
            if let Some((target, helper)) = n.named_child(0).and_then(transform) {
                transforms.entry(target).or_default().push(helper);
            }
        }
        let condition = n.child_by_field_name("condition");
        let mut c = n.walk();
        for child in n.named_children(&mut c) {
            let tail = n == body
                && focus.kind() == "function_item"
                && child.next_named_sibling().is_none()
                && child.kind() != "expression_statement";
            if (returned || tail) && child.kind() == "identifier" && visible(child) {
                returned_values.insert(text(child, src));
            }
            stack.push((
                child,
                active || returned || tail || condition == Some(child),
            ));
        }
    }
    // Follow one local assignment feeding a visible branch or result, e.g.
    // `answer = ask(...); if answer is None: ...`. This does not follow calls
    // recursively or infer what arbitrary receiver methods mean.
    let mut used = HashSet::new();
    let mut transformed = HashSet::new();
    for ((dest, _), helpers) in transforms {
        if returned_values.contains(dest) && helpers.len() >= 2 {
            used.extend(helpers);
            transformed.insert(dest);
        }
    }
    // A Go initializer often constructs the returned value from a local
    // defaults object. Follow that one additional data edge, never arbitrary
    // calls elsewhere in the function.
    let mut constructor_inputs = HashSet::new();
    for (key, value) in assignments {
        let mut c = key.walk();
        // A zero-argument initializer is less informative than the
        // transformations. A direct query can still select it by name.
        if transformed.contains(text(key, src))
            && value
                .child_by_field_name("arguments")
                .is_some_and(|a| a.named_child_count() == 0)
        {
            continue;
        }
        // A local module may transform a queried input before several
        // later steps. Limit this to direct parameters of assigned calls,
        // excluding free-standing logging and unrelated member accesses.
        let mut rhs = value;
        while rhs.kind() == "call" {
            let Some(function) = rhs.child_by_field_name("function") else {
                break;
            };
            if function.kind() != "attribute" {
                break;
            }
            if rows.is_none_or(|r| r.contains(&function.start_position().row))
                && rhs.child_by_field_name("arguments").is_some_and(|args| {
                    args.named_children(&mut c).any(|arg| {
                        arg.kind() == "identifier" && mentioned(text(arg, src), query, true)
                    })
                })
            {
                used.insert(text(function, src));
            }
            let Some(obj) = function.child_by_field_name("object") else {
                break;
            };
            rhs = obj;
        }
        let direct = names.contains(text(key, src))
            || key
                .named_children(&mut c)
                .any(|n| names.contains(text(n, src)));
        if direct || constructor_inputs.contains(text(key, src)) {
            let constructor = direct
                && value.kind() == "expression_list"
                && value
                    .named_child(0)
                    .is_some_and(|v| v.kind() == "composite_literal");
            let mut stack = vec![value];
            while let Some(n) = stack.pop() {
                if matches!(n.kind(), "identifier" | "attribute")
                    && rows.is_none_or(|r| r.contains(&n.start_position().row))
                {
                    if constructor
                        && n.kind() == "identifier"
                        && n.parent()
                            .is_some_and(|p| p.kind() == "selector_expression")
                    {
                        constructor_inputs.insert(text(n, src));
                    }
                    used.insert(text(n, src));
                }
                stack.extend(n.named_children(&mut c));
            }
        }
    }
    names.extend(used);
    names
}

fn mentioned(identifier: &str, query: &[String], whole: bool) -> bool {
    let mut matched = false;
    let mut missed = false;
    words(identifier, |w| {
        if query.contains(&term(w)) {
            matched = true;
        } else {
            missed = true;
        }
    });
    matched && (!whole || !missed)
}

// Return top-level declarations only. An ESM default export may be bound to
// a different local name, so keep both its export and implementation names.
pub(super) fn declarations<'a>(
    root: Node<'a>,
    code: &'a str,
    ext: &str,
) -> Vec<(Node<'a>, &'a str, &'a str, Kind)> {
    let mut result = Vec::new();
    let mut c = root.walk();
    let mut nodes: Vec<_> = root.named_children(&mut c).collect();
    // Resolve separate ES exports back to the actual local declaration.
    // A re-export from another module must never bind a same-named local.
    let esm = matches!(ext, "js" | "mjs" | "ts" | "tsx" | "jsx" | "mts" | "cts");
    let mut exports = HashMap::<&str, Vec<&str>>::new();
    if esm {
        for &export in &nodes {
            if export.kind() != "export_statement"
                || export.has_error()
                || export.child_by_field_name("source").is_some()
                || export.children(&mut c).any(|n| n.kind() == "type")
            {
                continue;
            }
            if let Some(value) = export.child_by_field_name("value") {
                if value.kind() == "identifier"
                    && export.children(&mut c).any(|n| n.kind() == "default")
                {
                    exports
                        .entry(text(value, code))
                        .or_default()
                        .push("default");
                }
            } else if let Some(clause) = export
                .named_child(0)
                .filter(|n| n.kind() == "export_clause")
            {
                for item in clause.named_children(&mut c) {
                    let Some(name) = item.child_by_field_name("name") else {
                        continue;
                    };
                    if item.child(0).is_some_and(|n| n.kind() == "type") {
                        continue;
                    }
                    let alias = item.child_by_field_name("alias").unwrap_or(name);
                    exports
                        .entry(text(name, code))
                        .or_default()
                        .push(text(alias, code));
                }
            }
        }
    }
    while let Some(node) = nodes.pop() {
        if node.has_error() {
            continue;
        }
        if ext == "go"
            && matches!(node.kind(), "type_declaration" | "const_declaration")
            && node.named_child_count() > 1
        {
            nodes.extend(node.named_children(&mut c));
            continue;
        }
        let inner = unwrap_declaration(node);
        if inner.kind() == "method_declaration"
            || (inner.kind() == "const_spec"
                && (inner.child_by_field_name("value").is_none()
                    || text(inner, code).contains("iota")))
        {
            continue;
        }
        let Some((name, kind)) = declaration(node, code) else {
            continue;
        };
        if esm {
            if let Some(symbols) = exports.get(name) {
                result.extend(symbols.iter().map(|&symbol| (node, symbol, name, kind)));
            }
            if node.kind() != "export_statement" {
                continue;
            }
        }
        let symbol = if node.kind() == "export_statement"
            && node.children(&mut c).any(|n| n.kind() == "default")
        {
            "default"
        } else {
            name
        };
        result.push((node, symbol, name, kind));
    }
    result
}

#[cfg(test)]
fn dependencies(
    primary: &SearchResult,
    anchors: Option<&[usize]>,
    allowed: &HashSet<PathBuf>,
    allow_tests: bool,
    query: &[String],
) -> Vec<SearchResult> {
    dependencies_with_local(primary, anchors, allowed, allow_tests, query, &[])
}

struct Scope<'a> {
    path: &'a Path,
    allowed: &'a HashSet<PathBuf>,
    allow_tests: bool,
    src: &'a str,
    root: Node<'a>,
    focus: Node<'a>,
    rows: Option<HashSet<usize>>,
    query: &'a [String],
    missing: u16,
}

pub(super) fn dependencies_with_local(
    primary: &SearchResult,
    anchors: Option<&[usize]>,
    allowed: &HashSet<PathBuf>,
    allow_tests: bool,
    query: &[String],
    local: &[SearchResult],
) -> Vec<SearchResult> {
    let path = Path::new(&primary.file);
    if primary.lines.0 == 0 || !allowed.contains(path) || (!allow_tests && is_test_file(path)) {
        return Vec::new();
    }
    let Some((src, tree)) = parse(path) else {
        return Vec::new();
    };
    let root = tree.root_node();
    let Some(focus) = focus_node(root, primary.lines) else {
        return Vec::new();
    };
    let rows = anchors.map(|a| {
        a.iter()
            .filter_map(|&i| (primary.lines.0 - 1).checked_add(i))
            .collect()
    });
    let shown = src
        .lines()
        .enumerate()
        .skip(primary.lines.0 - 1)
        .take(primary.lines.1 - primary.lines.0 + 1)
        .filter(|(row, _)| {
            rows.as_ref()
                .is_none_or(|r: &HashSet<usize>| r.contains(row))
        })
        .fold(0, |bits, (_, line)| bits | term_mask(line, query));
    let scope = Scope {
        path,
        allowed,
        allow_tests,
        src: &src,
        root,
        focus,
        rows,
        query,
        missing: !shown,
    };
    let mut results = qualified::dependencies(&scope, local);
    if !path.extension().is_some_and(|e| e == "java") {
        results.extend(direct(&scope, false));
    }
    let mut seen = HashSet::new();
    results.retain(|r| seen.insert((r.file.clone(), r.lines)));
    results.sort_by_cached_key(|r| {
        std::cmp::Reverse((term_mask(&r.code, query) & scope.missing).count_ones())
    });
    results.truncate(2);
    results
}

pub(super) fn delegates(
    path: &Path,
    src: &str,
    focus: Node,
    rows: HashSet<usize>,
    allowed: &HashSet<PathBuf>,
    allow_tests: bool,
    query: &[String],
) -> Vec<SearchResult> {
    delegate_scope(path, src, focus, rows, allowed, allow_tests, query, false)
}

// One connected expression can consume several inputs plus a guard. Resolve
// them together in the same bounded import scan before deduplicating sites.
pub(super) fn flow_delegates(
    path: &Path,
    src: &str,
    focus: Node,
    rows: HashSet<usize>,
    allowed: &HashSet<PathBuf>,
    query: &[String],
) -> Vec<SearchResult> {
    delegate_scope(path, src, focus, rows, allowed, false, query, true)
}

#[allow(clippy::too_many_arguments)]
fn delegate_scope(
    path: &Path,
    src: &str,
    focus: Node,
    rows: HashSet<usize>,
    allowed: &HashSet<PathBuf>,
    allow_tests: bool,
    query: &[String],
    flow: bool,
) -> Vec<SearchResult> {
    let root = std::iter::successors(Some(focus), |n| n.parent())
        .last()
        .unwrap();
    let scope = Scope {
        path,
        allowed,
        src,
        root,
        focus,
        rows: Some(rows),
        allow_tests,
        query,
        missing: 0,
    };
    let mut hits = direct_for(&scope, true, flow);
    if path.extension().is_some_and(|ext| ext == "rs") {
        hits.extend(qualified::dependencies(&scope, &[]));
    }
    hits
}

// A lexical match can be the actual operation yet have no terms in
// common with the imported implementation. Resolve from displayed code.
pub(super) fn operation(
    path: &Path,
    src: &str,
    focus: Node,
    rows: HashSet<usize>,
    allowed: &HashSet<PathBuf>,
    allow_tests: bool,
    query: &[String],
) -> Vec<SearchResult> {
    let root = std::iter::successors(Some(focus), |n| n.parent())
        .last()
        .unwrap();
    let scope = Scope {
        path,
        allowed,
        src,
        root,
        focus,
        rows: Some(rows),
        allow_tests,
        query,
        missing: 0,
    };
    let mut hits = qualified::dependencies(&scope, &[]);
    if let Some(hit) = peer::field::resolve(
        path,
        src,
        focus,
        scope.rows.as_ref().unwrap(),
        allowed,
        allow_tests,
    ) {
        hits.insert(0, hit);
    }
    if !path.extension().is_some_and(|e| e == "java") {
        hits.extend(direct_for(&scope, false, true));
    }
    hits
}

fn direct(scope: &Scope<'_>, values: bool) -> Vec<SearchResult> {
    direct_for(scope, values, false)
}

fn direct_for(scope: &Scope<'_>, values: bool, operation: bool) -> Vec<SearchResult> {
    let Scope {
        path,
        allowed,
        src,
        root,
        focus,
        ref rows,
        allow_tests,
        query,
        missing,
    } = *scope;
    // A wildcard can replace a Python import. Rust block-scoped imports
    // shadow the whole block, even if written below the call.
    match path.extension().and_then(|e| e.to_str()) {
        Some("py")
            if root.named_children(&mut root.walk()).any(|n| {
                n.kind() == "import_from_statement"
                    && n.named_children(&mut n.walk())
                        .any(|x| x.kind() == "wildcard_import")
            }) =>
        {
            return Vec::new()
        }
        Some("rs") => {
            if std::iter::successors(focus.parent(), |n| n.parent())
                .any(|n| matches!(n.kind(), "mod_item" | "block"))
            {
                return Vec::new();
            }
            let mut stack = vec![focus];
            while let Some(n) = stack.pop() {
                if n.kind() == "use_declaration" {
                    return Vec::new();
                }
                stack.extend(n.named_children(&mut n.walk()));
            }
        }
        _ => {}
    }
    let (mut refs, mut sites) = references_with_sites(focus, src, rows.as_ref(), |_, _| {});
    refs.retain(|(_, member), _| !*member);
    if refs.is_empty() {
        return Vec::new();
    }
    let package = go_package(root, src);
    let mut files = BTreeMap::<PathBuf, Vec<Import>>::new();
    if package.is_some() {
        // Go package declarations share a scope across files. If we cannot
        // check the whole (in-scope) package, uniqueness is unknown.
        let mut c = root.walk();
        for node in root.named_children(&mut c) {
            if let Some((name, _)) = declaration(node, src) {
                refs.remove(&(name, false));
            }
        }
        if refs.is_empty() {
            return Vec::new();
        }
        let mut remaining = MAX_GO_BYTES + MAX_GO_SCAN;
        let mut count = 0;
        for sibling in allowed.iter().filter(|p| {
            p.parent() == path.parent()
                && p.as_path() != path
                && p.extension() == path.extension()
                && (allow_tests || !is_test_file(p))
        }) {
            let Ok(meta) = sibling.symlink_metadata() else {
                return Vec::new();
            };
            count += 1;
            if !meta.is_file() || count > MAX_GO_SIBLINGS {
                return Vec::new();
            }
            if meta.len() > MAX_BYTES {
                let Some(tokens) = scan_large_go(sibling, &mut remaining) else {
                    return Vec::new();
                };
                refs.retain(|(name, _), _| !has_identifier(&tokens, name));
                continue;
            }
            if meta.len() > remaining {
                return Vec::new();
            }
            remaining -= meta.len();
            files.insert(sibling.clone(), Vec::new());
        }
    } else {
        let mut imports = resolve_imports(path, allowed, root, src, Some(&refs));
        if path.extension().is_some_and(|e| e == "py") {
            imports.extend(python_calls(scope, &mut refs, &mut sites));
        }
        for import in imports {
            if refs.contains_key(&(import.local.as_str(), false))
                && (allow_tests || !is_test_file(&import.file))
            {
                files.entry(import.file.clone()).or_default().push(import);
            }
        }
    }
    if files.is_empty() {
        return Vec::new();
    }
    let decisions = decision_names(focus, src, rows.as_ref(), query);
    let statements = focus
        .child_by_field_name("body")
        .map_or(0, |b| b.named_child_count());
    let mut targets: Vec<_> = files.into_iter().collect();
    if package.is_none() {
        // Prioritize files explaining the visible result before applying the
        // read cap, so alphabetical order cannot hide a return delegate.
        targets.sort_by_cached_key(|(_, imports)| {
            std::cmp::Reverse(
                imports
                    .iter()
                    .map(|i| {
                        (
                            decisions.contains(i.local.as_str()),
                            (term_mask(&i.symbol, query) & missing).count_ones(),
                            mentioned(&i.local, query, false) || mentioned(&i.symbol, query, false),
                            refs.get(&(i.local.as_str(), false)) == Some(&true),
                        )
                    })
                    .max(),
            )
        });
        targets.truncate(MAX_IMPORT_FILES);
    }
    let mut matches = HashMap::new();
    let mut parse_budget = MAX_GO_BYTES;
    for (target, imports) in targets {
        let Some(code) = read_source(&target) else {
            if package.is_some() {
                return Vec::new();
            }
            continue;
        };
        // Irrelevant generated files consume scan bytes but no parse budget.
        if package.is_some() {
            // Bound repeated scans. For large sets use one pass over words.
            let candidate = if values && sites.len() <= 8 {
                sites
                    .keys()
                    .any(|key| refs.contains_key(key) && may_define_go_delegate(&code, key.0))
            } else {
                code.split(|ch: char| !ch.is_alphanumeric() && ch != '_')
                    .any(|word| refs.contains_key(&(word, false)))
            };
            if !candidate {
                continue;
            }
            let Some(rest) = parse_budget.checked_sub(code.len() as u64) else {
                return Vec::new();
            };
            parse_budget = rest;
        }
        let ext = target
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default();
        let Ok(target_tree) = get_or_parse_tree_pooled(&target.to_string_lossy(), &code, ext)
        else {
            if package.is_some() {
                return Vec::new();
            }
            continue;
        };
        let root = target_tree.root_node();
        if go_package(root, &code) != package {
            continue;
        }
        let Some(lang) = get_language_impl(ext) else {
            continue;
        };
        let mut bindings = None;
        let mut defs = declarations(root, &code, ext);
        if operation && package.is_some() {
            // A Go package can bind functions in a var block. Show the
            // initializer, never claim dispatch through a mutable variable.
            let mut cursor = root.walk();
            let mut stack: Vec<_> = root.named_children(&mut cursor).collect();
            while let Some(n) = stack.pop() {
                if matches!(n.kind(), "var_declaration" | "var_spec_list") {
                    stack.extend(n.named_children(&mut cursor));
                } else if n.kind() == "var_spec" && !n.has_error() {
                    let Some(id) = n.child_by_field_name("name") else {
                        continue;
                    };
                    let name = text(id, &code);
                    let Some(val) = n.child_by_field_name("value") else {
                        continue;
                    };
                    if val.named_child_count() == 1
                        && val
                            .named_child(0)
                            .is_some_and(|f| f.kind() == "func_literal")
                        && sites.contains_key(&(name, false))
                        && decisions.contains(name)
                        && n.children_by_field_name("name", &mut cursor).count() == 1
                    {
                        defs.push((n, name, name, Kind::Delegate));
                    }
                }
            }
        }
        for (node, symbol, name, kind) in defs {
            let inner = unwrap_declaration(node);
            // Imported method containers must resolve through the selector,
            // never via a second copy of the entire object literal.
            if kind == Kind::Constant
                && inner.kind() == "variable_declarator"
                && inner.child_by_field_name("value").is_some_and(|val| {
                    val.kind() == "object"
                        && val
                            .named_children(&mut val.walk())
                            .any(|child| child.kind() == "method_definition")
                })
            {
                continue;
            }
            let local = if package.is_some() {
                name
            } else {
                let Some(import) = imports.iter().find(|i| i.symbol == symbol) else {
                    continue;
                };
                import.local.as_str()
            };
            let Some(&called) = refs.get(&(local, false)) else {
                continue;
            };
            if kind == Kind::Delegate {
                if !called {
                    continue;
                }
                // A named export can be rebound while its original function
                // remains in the tree. Do not advertise that as a direct call.
                if matches!(root.kind(), "module" | "program")
                    && (bindings
                        .get_or_insert_with(|| support::module_bindings(root, &code))
                        .contains_key(name)
                        || support::uncertain_callable(root, &code, name)
                        || support::uncertain_callable(scope.root, src, local))
                {
                    continue;
                }
            }
            if ext == "rs"
                && kind == Kind::Delegate
                && !qualified::rust::unconditional(inner, &code)
            {
                continue;
            }
            if !allow_tests
                && (lang.is_test_node(&inner, code.as_bytes())
                    || inner.prev_named_sibling().is_some_and(|s| {
                        s.kind() == "attribute_item"
                            && matches!(text(s, &code), "#[test]" | "#[cfg(test)]")
                    }))
            {
                continue;
            }
            let relevant = [local, name]
                .iter()
                .any(|id| mentioned(id, query, kind == Kind::Type));
            // A TypeScript namespace and an interface may share a name. A
            // runtime use alone does not justify including a type declaration.
            let decision = kind != Kind::Type && decisions.contains(local);
            if values {
                if kind != Kind::Delegate || !called || !sites.contains_key(&(local, false)) {
                    continue;
                }
            } else if !(relevant || decision || statements == 1 && called && kind == Kind::Delegate)
            {
                continue;
            }
            let (lines, body) = if kind == Kind::Delegate {
                (range(node), text(node, &code).to_owned())
            } else if let Some(pair) = supporting_source(kind, node, &code) {
                pair
            } else {
                continue;
            };
            let result = SearchResult {
                call_site: sites
                    .get(&(local, false))
                    .filter(|_| kind == Kind::Delegate && !node.has_error())
                    .map(|&line| CallSite::at(path, line)),
                file: target.to_string_lossy().into_owned(),
                lines,
                code: body,
                node_type: inner.kind().to_owned(),
                context_role: Some(ContextRole::Support),
                ..Default::default()
            };
            let rank = (decision, relevant, called);
            matches
                .entry(local.to_owned())
                .and_modify(|r| *r = None)
                .or_insert(Some((rank, result)));
        }
    }
    let mut results: Vec<_> = matches.into_values().flatten().collect();
    results.sort_by(|(a, x), (b, y)| {
        b.cmp(a)
            .then_with(|| x.file.cmp(&y.file))
            .then(x.lines.cmp(&y.lines))
    });
    let mut large = false;
    results
        .into_iter()
        .map(|(_, r)| r)
        .filter(|r| {
            statements <= 3 || r.lines.1 - r.lines.0 < 20 || !std::mem::replace(&mut large, true)
        })
        .take(if operation { 4 } else { 2 })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn go_delegate_prefilter_keeps_possible_bindings() {
        for src in [
            "func run() {}",
            "func\nrun() {}",
            "func /* doc */ run() {}",
            "func run[T any]() {}",
            "var run = func() {}",
            "var run(func()) = func() {}",
            "var (run(func()) = func() {})",
            "var (other int; run(func()) = func() {})",
            "var (run = func() {})",
            "func use() { run() }\nfunc run() {}",
        ] {
            assert!(super::may_define_go_delegate(src, "run"), "{src}");
        }
        for src in [
            "func runner() {}",
            "func prerun() {}",
            "return run(x)",
            "// use run to do the work",
            r#"const flag = "run""#,
            "return run[T](x)",
            "x := run(y)",
        ] {
            assert!(!super::may_define_go_delegate(src, "run"), "{src}");
        }
    }

    #[test]
    fn go_parenthesized_var_is_a_possible_delegate_and_competes_with_a_function() {
        let src = "package demo\nfunc entry() int { return run() }";
        let var = "package demo\nvar run(func() int) = func() int { return 1 }";
        for duplicate in [false, true] {
            let mut inputs = vec![("main.go", src), ("value.go", var)];
            if duplicate {
                inputs.push(("other.go", "package demo\nfunc run() int { return 2 }"));
            }
            let (_dir, p, allowed) = setup(&inputs, (2, 2));
            let tree = get_or_parse_tree_pooled(&p.file, src, "go").unwrap();
            let focus = focus_node(tree.root_node(), p.lines).unwrap();
            let hits = flow_delegates(
                Path::new(&p.file),
                src,
                focus,
                HashSet::from([1]),
                &allowed,
                &["entry".into()],
            );
            assert_eq!(hits.len(), usize::from(!duplicate));
        }
    }

    fn setup(
        files: &[(&str, &str)],
        lines: (usize, usize),
    ) -> (tempfile::TempDir, SearchResult, HashSet<PathBuf>) {
        let temp = tempfile::tempdir().unwrap();
        let mut allowed = HashSet::new();
        for (path, src) in files {
            let path = temp.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, src).unwrap();
            allowed.insert(path);
        }
        let primary = SearchResult {
            file: temp.path().join(files[0].0).to_string_lossy().into_owned(),
            lines,
            ..Default::default()
        };
        (temp, primary, allowed)
    }

    #[test]
    fn rust_imports_do_not_override_patterns_or_inactive_definitions() {
        let plain = "pub fn resolve(x:i32)->i32 {x+1}";
        for (body,target) in [
            ("fn run((resolve,x): (fn(i32)->i32,i32))->i32 { resolve(x) }",plain),
            ("fn run(x:i32)->i32 { match Some(old::resolve) { Some(resolve) => resolve(x), None => 0 } }",plain),
            ("fn run(x:i32)->i32 { if let Some(resolve) = Some(old::resolve) {return resolve(x);} 0 }",plain),
            ("fn run(x:i32)->i32 { const resolve:fn(i32)->i32=old::resolve;resolve(x) }",plain),
            ("fn run(x:i32)->i32 { resolve(x) }","#[cfg(any())]\npub fn resolve(x:i32)->i32{x+1}\npub use crate::old::resolve;"),
        ] {
            let (_tmp,p,allowed)=setup(&[("lib.rs",&format!("mod codec; use codec::resolve;\n{body}")),("codec.rs",target)],(2,2));
            assert!(dependencies(&p,None,&allowed,false,&["resolv".into()]).is_empty(),"{body}");
        }
    }

    #[test]
    fn crate_root_call_expansion_does_not_select_types_or_shadowed_imports() {
        for code in [
            "fn run(x:i32) -> Data { Data { x } }",
            "fn run(x:i32) -> i32 { use crate::other::split; split(x) }",
            "fn run(x:i32) -> i32 { let n = split(x); use crate::other::split; n }",
        ] {
            let caller = format!("mod codec; pub use codec::{{Data,split}};\n{code}");
            let (_dir, p, allowed) = setup(
                &[
                    ("lib.rs", &caller),
                    (
                        "codec.rs",
                        "pub fn split(x:i32)->i32 { x+42 }\npub struct Data { pub x:i32 }",
                    ),
                ],
                (2, 2),
            );
            let hits = dependencies(&p, None, &allowed, false, &["data".into()]);
            assert!(hits.is_empty(), "{caller}");
        }
    }

    #[test]
    fn rooted_local_rust_import_requires_a_declared_module() {
        let import = "use codec::split as read;";
        for (file, decl, linked) in [
            ("lib.rs", "mod codec;", true),
            ("main.rs", "mod codec;", true),
            ("extra.rs", "mod codec;", false),
            ("lib.rs", "", false),
            ("lib.rs", "mod codec {}", false),
            ("lib.rs", "mod codec; mod codec;", false),
            ("lib.rs", "#[cfg(test)] mod codec;", false),
            ("lib.rs", "#[path=\"different.rs\"] mod codec;", false),
            ("lib.rs", "mod codec; use other::codec;", false),
            ("lib.rs", "mod codec; #[cfg(test)]", false),
        ] {
            let caller = format!("{decl} {import}\nfn run(x:i32)->i32 {{ read(x) }}");
            let (_temp, p, allowed) = setup(
                &[
                    (file, &caller),
                    ("codec.rs", "pub fn split(x:i32)->i32 { x+42 }"),
                ],
                (2, 2),
            );
            let hits = dependencies(&p, None, &allowed, false, &[]);
            assert_eq!(
                hits.iter()
                    .any(|h| h.call_site.is_some() && h.code.contains("x+42")),
                linked,
                "{caller}"
            );
        }
    }

    #[test]
    fn python_import_bound_to_alias_and_visible_guard_only() {
        let (temp,p,mut allowed)=setup(&[
            ("pkg/api.py","from .limits import MAX, normalize as norm, unused\ndef run(x):\n    if x > MAX:\n        return None\n    return norm(x)\n"),
            ("pkg/limits.py","from .util import remap\nMAX = 8\ndef normalize(n): return remap(n)\ndef unused(n): return 9\n"),
            ("pkg/util.py","def remap(n): return n\n")
        ],(2,5));
        let r = dependencies(&p, None, &allowed, false, &[]);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].code, "def normalize(n): return remap(n)");
        assert_eq!(r[0].lines, (3, 3));
        assert_eq!(r[0].context_role, Some(ContextRole::Support));
        let r = dependencies(&p, Some(&[1]), &allowed, false, &[]);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].code, "MAX = 8");
        allowed.remove(&temp.path().join("pkg/limits.py"));
        assert!(dependencies(&p, None, &allowed, false, &[]).is_empty());
    }

    #[test]
    fn no_guesses_for_shadowed_or_ambiguous_python_bindings() {
        for src in [
            "from .a import normalize\ndef run(normalize): return normalize()",
            "from .a import normalize\nfrom .b import normalize\ndef run(): return normalize()",
            "from .a import normalize\ndef run(): return obj.normalize()",
            "from .a import normalize\ndef run(): return 'normalize()'",
            "from .a import normalize\ndef normalize(): return 8\ndef run(): return normalize()",
        ] {
            let n = src.lines().count();
            let (_temp, p, allowed) = setup(
                &[
                    ("api.py", src),
                    ("a.py", "def normalize(): return 1"),
                    ("b.py", "def normalize(): return 2"),
                ],
                (n, n),
            );
            assert!(
                dependencies(&p, None, &allowed, false, &[]).is_empty(),
                "{src}"
            );
        }
    }

    #[test]
    fn guard_tracks_local_assignment_excluding_background_calls() {
        let (_temp, p, allowed) = setup(&[
            ("client.py", "from .work import get_reply, audit\ndef request(x):\n    audit(x)\n    result = get_reply(x)\n    if result is None:\n        raise ValueError()\n    return True"),
            ("work.py", "def get_reply(x): return x or None\ndef audit(x): print(x)")
        ], (2,7));
        let r = dependencies(&p, None, &allowed, false, &[]);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].code, "def get_reply(x): return x or None");
        assert!(dependencies(&p, Some(&[1, 2, 5]), &allowed, false, &[]).is_empty());
        let r = dependencies(&p, Some(&[1, 2, 5]), &allowed, false, &[term("audit")]);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].code, "def audit(x): print(x)");
    }

    #[cfg(unix)]
    #[test]
    fn reject_links_even_when_walker_lists_them() {
        use std::os::unix::fs::symlink;
        let (temp, p, mut allowed) = setup(&[
            ("client.py","from .other.api import build\nfrom .link import load\ndef run(): return load(build())")
        ], (3,3));
        let elsewhere = tempfile::tempdir().unwrap();
        fs::write(
            elsewhere.path().join("api.py"),
            "def build(): return 7\ndef load(x): return x",
        )
        .unwrap();
        symlink(elsewhere.path(), temp.path().join("other")).unwrap();
        symlink(elsewhere.path().join("api.py"), temp.path().join("link.py")).unwrap();
        allowed.insert(temp.path().join("other/api.py"));
        allowed.insert(temp.path().join("link.py"));
        assert!(imports(Path::new(&p.file), &allowed).is_empty());
        assert!(dependencies(&p, None, &allowed, false, &[]).is_empty());
    }

    #[test]
    fn return_delegate_precedes_file_read_limit() {
        let (temp, p, mut allowed) = setup(&[
            ("client.py", "from .a import a\nfrom .b import b\nfrom .c import c\nfrom .d import d\nfrom .e import e\nfrom .f import f\nfrom .z import build\ndef request():\n    a(b(), c(), d(), e(), f())\n    return build()"),
            ("z.py", "def build(): return 42")
        ], (8,10));
        for name in ['a', 'b', 'c', 'd', 'e', 'f'] {
            let file = temp.path().join(format!("{name}.py"));
            fs::write(&file, format!("def {name}(): pass")).unwrap();
            allowed.insert(file);
        }
        let r = dependencies(&p, None, &allowed, false, &[]);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].code, "def build(): return 42");
    }

    #[test]
    fn separate_es_exports_resolve_local_implementations_only() {
        let (_temp,p,allowed) = setup(&[
            ("client.js", "import encode, { format, ignored } from './wire.js';\nexport function send(x) { return encode(format(ignored(x))); }"),
            ("wire.js", "function serialize(x) { return x.toString(); }\nconst pretty = x => x.trim();\nfunction ignored(x) { return 404; }\nexport default serialize;\nexport { pretty as format };\nexport { ignored } from './other.js';")
        ], (2,2));
        let results = dependencies(&p, None, &allowed, false, &[]);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].lines, (1, 1));
        assert_eq!(
            results[0].code,
            "function serialize(x) { return x.toString(); }"
        );
        assert_eq!(results[1].code, "const pretty = x => x.trim();");
        let (_temp,p,allowed) = setup(&[
            ("client.ts", "import { ignored } from './wire';\nexport function send(x: string) { return ignored(x); }"),
            ("wire.ts", "function ignored(x: string) { return x; }\nexport { ignored } from './other';"),
        ], (2,2));
        assert!(dependencies(&p, None, &allowed, false, &[]).is_empty());
    }

    #[test]
    fn repeated_transforms_of_returned_values_only() {
        let (_dir, p, allowed) = setup(&[
            ("client.ts", "import { init, move, stretch, noise } from './helpers';\nexport function draw(x: number) {\n const out = init();\n apply(out, move(x));\n apply(out, stretch(x));\n debug(out, noise(x));\n debug(out, noise(x));\n apply(tmp, noise(x));\n apply(tmp, noise(x));\n return out;\n}"),
            ("helpers.ts", "export function init() { return {}; }\nexport function noise(x: number) { return x; }\nexport function move(x: number) { return x+1; }\nexport function stretch(x: number) { return 2*x; }"),
        ], (2,11));
        let results = dependencies(&p, None, &allowed, false, &[]);
        assert_eq!(
            results.iter().map(|r| r.lines.0).collect::<Vec<_>>(),
            [3, 4]
        );
        let partial = dependencies(&p, Some(&[0, 1, 2, 8]), &allowed, false, &[]);
        assert_eq!(partial.len(), 1);
        assert_eq!(partial[0].lines, (1, 1));
    }

    #[test]
    fn runtime_namespace_does_not_pull_in_typescript_interface() {
        let (_temp,p,allowed) = setup(&[
            ("api.ts", "import { Packet } from './wire';\nexport function validate(x: Packet) { return Packet.isValid(x); }"),
            ("wire.ts", "export interface Packet { size: number }\nexport namespace Packet { export function isValid(p: Packet) { return p.size > 0; } }")
        ], (2,2));
        let results = dependencies(&p, None, &allowed, false, &[]);
        assert_eq!(results.len(), 1);
        assert!(results[0].code.contains("return p.size > 0"));
        assert!(!results[0].code.contains("interface Packet"));
    }

    #[test]
    fn python_module_calls_and_aliases() {
        for (binding, receiver) in [
            ("from pkg import tools", "tools"),
            ("from . import tools as t", "t"),
            ("import pkg.tools as t", "t"),
            ("import pkg.tools", "pkg.tools"),
        ] {
            let src=format!("{binding}\ndef run(x):\n    bits = {receiver}.encode(x).reshape(2)\n    return bits");
            let (temp, p, mut allowed) = setup(
                &[
                    ("pkg/api.py", &src),
                    ("pkg/tools.py", "def encode(x): return x"),
                ],
                (2, 4),
            );
            let r = dependencies(&p, None, &allowed, false, &[]);
            assert_eq!(r.len(), 1, "{binding}");
            assert_eq!(r[0].code, "def encode(x): return x");
            assert!(dependencies(&p, Some(&[0, 2]), &allowed, false, &[]).is_empty());
            allowed.remove(&temp.path().join("pkg/tools.py"));
            assert!(dependencies(&p, None, &allowed, false, &[]).is_empty());
        }
    }

    #[test]
    fn python_module_calls_skip_shadowing_and_unrelated_receivers() {
        for function in [
            "def run(t): return t.encode(1)",
            "def run():\n    t = make_obj()\n    return t.encode(1)",
            "def run(): return obj.t.encode(1)",
            "def run(): return 't.encode(1)'",
            "def run():\n    import other as t\n    return t.encode(1)",
        ] {
            let src = format!("import pkg.tools as t\n{function}");
            let (_temp, p, allowed) = setup(
                &[
                    ("pkg/api.py", &src),
                    ("pkg/tools.py", "def encode(x): return x"),
                ],
                (2, src.lines().count()),
            );
            assert!(
                dependencies(&p, None, &allowed, false, &[]).is_empty(),
                "{src}"
            );
        }
    }

    #[test]
    fn python_module_links_check_writes_outside_the_visible_call() {
        for (before, body, linked) in [
            ("", "t.encode = lambda v: 0", false),
            ("", "t . encode, other = pair", false),
            ("", "(t).encode = alternative", false),
            ("", "setattr((t), 'encode', other)", false),
            ("", "delattr(t, \"encode\")", false),
            ("", "setattr(t, key, other)", false),
            ("", "del t.encode", false),
            ("", "class t: encode = other", false),
            ("t.encode = alternative\n", "pass", false),
            ("if debug:\n    t.encode = alternative\n", "pass", false),
            ("if debug:\n    t = alternative\n", "pass", false),
            ("if debug:\n    import alternate as t\n", "pass", false),
            (
                "if debug:\n    from pkg import alternate as t\n",
                "pass",
                false,
            ),
            (
                "if debug:\n    setattr(t, 'encode', other)\n",
                "pass",
                false,
            ),
            ("class t: encode = other\n", "pass", false),
            ("def setup():\n    t = alternative\n", "pass", true),
            ("if debug:\n    t.backend = alternative\n", "pass", true),
            ("", "setattr(t, 'other', alternative)", true),
            ("", "t.backend = alternative", true),
            ("", "other.encode = t.encode", true),
            ("", "memo = 't.encode = alternative'", true),
        ] {
            let src = format!(
                "import pkg.tools as t\n{before}def run(x):\n    {body}\n    return t.encode(x)"
            );
            let end = src.lines().count();
            let (_temp, p, allowed) = setup(
                &[
                    ("pkg/api.py", &src),
                    ("pkg/tools.py", "def encode(x): return x"),
                ],
                (end - 2, end),
            );
            let hits = dependencies(&p, Some(&[2]), &allowed, false, &[]);
            assert_eq!(hits.len(), usize::from(linked), "{src}");
            if linked {
                assert_eq!(hits[0].call_site.as_ref().unwrap().line, end);
            }
        }
    }

    #[test]
    fn python_local_classes_and_match_captures_shadow_imports() {
        for body in [
            "class encode: pass\n    return encode(x)",
            "match x:\n        case {'fn': encode}: return encode(x)",
            "match x:\n        case Handler(fn=encode): return encode(x)",
            "match x:\n        case _ as encode: return encode(x)",
        ] {
            let src = format!("from .tools import encode\ndef run(x):\n    {body}");
            let (_temp, p, allowed) = setup(
                &[
                    ("pkg/api.py", &src),
                    ("pkg/tools.py", "def encode(x): return x"),
                ],
                (2, src.lines().count()),
            );
            assert!(
                dependencies(&p, None, &allowed, false, &[]).is_empty(),
                "{src}"
            );
        }
    }

    #[test]
    fn typescript_alias_and_emitted_extension() {
        let (_temp,p,allowed)=setup(&[
            ("src/api.ts", "import { normalize as clean } from '../helpers.js';\nexport function run(x: number) { return clean(x); }"),
            ("helpers.ts","export const normalize = (x: number) => x + 1;")
        ],(2,2));
        let names = imports(Path::new(&p.file), &allowed);
        assert_eq!(names.len(), 1);
        assert_eq!(names[0].local, "clean");
        assert_eq!(names[0].symbol, "normalize");
        let r = dependencies(&p, None, &allowed, false, &[]);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].code, "export const normalize = (x: number) => x + 1;");
    }

    #[test]
    fn javascript_default_and_named_exports_require_an_unambiguous_source() {
        let (temp,p,mut allowed)=setup(&[
            ("api.js","import trim, {max, hide} from './utils';\nexport function run(x){ return trim(x, max, hide); }"),
            ("utils/index.js","export default function normalize(x){ return x; }\nexport const max = 2;\nconst hide = 6;")
        ],(2,2));
        let r = dependencies(&p, None, &allowed, false, &[]);
        assert_eq!(r.len(), 2);
        assert_eq!(
            r[0].code,
            "export default function normalize(x){ return x; }"
        );
        assert_eq!(r[1].code, "export const max = 2;");
        allowed.insert(temp.path().join("utils.ts"));
        assert!(dependencies(&p, None, &allowed, false, &[]).is_empty());
    }

    #[test]
    fn rust_grouped_use_and_nested_super() {
        let (_temp,p,allowed)=setup(&[
            ("src/api.rs","use crate::math::{fee as rate, MAX};\nuse super::support::debug;\npub fn run(x: u8) -> u8 { rate(x).min(MAX) }"),
            ("src/math.rs","pub const MAX: u8 = 5;\npub fn fee(x: u8) -> u8 { x + 1 }"),
            ("src/support.rs","pub fn debug() {}")
        ],(3,3));
        let names = imports(Path::new(&p.file), &allowed);
        assert_eq!(names.len(), 3);
        let r = dependencies(&p, None, &allowed, false, &[]);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].code, "pub fn fee(x: u8) -> u8 { x + 1 }");
        assert_eq!(r[1].code, "pub const MAX: u8 = 5;");
    }

    #[test]
    fn large_source_precheck_preserves_identifier_boundaries() {
        for count in [1, 4095, 4096, 65536] {
            let src = format!(
                "{} λread readβ _read read0 read_more αλφα",
                "x".repeat(count)
            );
            assert!(!has_identifier(&src, "read"));
            assert!(!has_identifier(&src, "missing"));
            assert!(has_identifier(&src, "αλφα"));
            assert!(has_identifier(&format!("{src} (read)"), "read"));
        }
    }

    #[test]
    fn go_large_packages_require_complete_bounded_scan() {
        let (temp, p, mut allowed) = setup(
            &[
                ("api.go", "package math\nfunc result() int { return fee() }"),
                ("math.go", "package math\nfunc fee() int { return 7 }"),
            ],
            (2, 2),
        );
        for i in 0..63 {
            let sibling = temp.path().join(format!("peer{i}.go"));
            fs::write(&sibling, "package math\n").unwrap();
            allowed.insert(sibling);
        }
        assert_eq!(dependencies(&p, None, &allowed, false, &[]).len(), 1);
        let extra = temp.path().join("another.go");
        fs::write(&extra, "package math\n").unwrap();
        allowed.insert(extra.clone());
        assert!(dependencies(&p, None, &allowed, false, &[]).is_empty());
        allowed.remove(&extra);
        for i in 0..4 {
            let sibling = temp.path().join(format!("peer{i}.go"));
            File::create(sibling).unwrap().set_len(MAX_BYTES).unwrap();
        }
        assert_eq!(dependencies(&p, None, &allowed, false, &[]).len(), 1);
        for i in 4..12 {
            let sibling = temp.path().join(format!("peer{i}.go"));
            File::create(sibling).unwrap().set_len(MAX_BYTES).unwrap();
        }
        assert!(dependencies(&p, None, &allowed, false, &[]).is_empty());
    }

    #[test]
    fn go_only_unambiguous_package_peers() {
        let (temp,p,mut allowed)=setup(&[
            ("api.go","package tools\nfunc run(x int) int { return fee(x) + extra }\n"),
            ("fee.go","package tools\nfunc fee(n int) int { return n * 2 }\nconst (\nextra = 7\nother = 5\n)\n"),
            ("fee_test.go","package tools\nfunc fee(n int) int { return 1 }\n"),
            ("misc.go","package misc\nfunc fee(n int) int { return 2 }\n")
        ],(2,2));
        let r = dependencies(&p, None, &allowed, false, &[]);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].code, "func fee(n int) int { return n * 2 }");
        assert_eq!(r[1].code, "extra = 7");
        let duplicate = temp.path().join("fee_darwin.go");
        fs::write(
            &duplicate,
            "package tools\nfunc fee(n int) int { return 4 }\n",
        )
        .unwrap();
        allowed.insert(duplicate);
        let r = dependencies(&p, None, &allowed, false, &[]);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].code, "extra = 7");
    }
    #[test]
    fn namespaced_calls_require_runtime_exports_and_unshadowed_visible_receivers() {
        let (temp,p,mut allowed) = setup(&[
            ("src/api.ts","import { Helpers as H } from './helpers';\nexport function run(n: number) {\n if (H.valid(n)) return H.convert(n);\n return H.privateFn(n);\n}"),
            ("src/helpers.ts","export namespace Helpers {\n export function valid(n: number) { return n > 0; }\n export function convert(n: number) { return n + 7; }\n function privateFn(n: number) { return 0; }\n}"),
        ],(2,5));
        let results = dependencies(&p, None, &allowed, false, &[]);
        assert_eq!(
            results.iter().map(|hit| hit.lines.0).collect::<Vec<_>>(),
            [2, 3]
        );
        assert!(dependencies(&p, Some(&[2]), &allowed, false, &[]).is_empty());
        allowed.remove(&temp.path().join("src/helpers.ts"));
        assert!(dependencies(&p, None, &allowed, false, &[]).is_empty());
        for src in [
            "import type { Helpers as H } from './helpers';\nfunction run() { return H.valid(); }",
            "import { type Helpers as H } from './helpers';\nfunction run() { return H.valid(); }",
            "import { Helpers as H } from './helpers';\nfunction run(H: any) { return H.valid(); }",
            "import { Helpers as H } from './helpers';\nfunction run() { const H = other; return H.valid(); }",
            "import { Helpers as H } from './helpers';\nfunction run() { return other.H.valid(); }",
            "import { Helpers as H } from './helpers';\nfunction run() { return () => H.valid(); }",
        ] {
            let (_tmp,p,allowed)=setup(&[("api.ts",src),("helpers.ts","export namespace Helpers { export function valid() { return true; } }")],(2,2));
            assert!(dependencies(&p,None,&allowed,false,&[]).is_empty(),"{src}");
        }
    }

    #[test]
    fn javascript_star_import_requires_a_unique_export_and_ignores_logging() {
        let (_temp,p,allowed)=setup(&[
            ("api.js","import * as lib from './wire';\nexport function send(x) { log(lib.debug(x)); return lib.encode(x); }"),
            ("wire.js","export function encode(x) {return x * 2;}\nexport function debug(x) {return 7;}")
        ],(2,2));
        let results = dependencies(&p, None, &allowed, false, &[]);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].lines, (1, 1));
    }

    #[test]
    fn java_static_guard_through_one_local_wrapper_only() {
        let (temp,p,allowed)=setup(&[
            ("util/Api.java","package util;\nclass Api {\n static int read(String s) { return wrap(s); }\n static int wrap(String s) { if (Text.blank(s)) return 0; return 1; }\n}"),
            ("util/Text.java","package util;\nclass Text {\n static boolean blank(String s) {return s.trim().length()==0;}\n}"),
        ],(3,3));
        let local = super::super::support::supporting_context(
            Path::new(&p.file),
            p.lines,
            false,
            None,
            true,
        );
        let res = dependencies_with_local(&p, None, &allowed, false, &[], &local);
        assert_eq!(res.len(), 1);
        assert!(res[0].code.contains("s.trim()"));
        for target in [
            "package other; class Text { static boolean blank(String s) {return true;} }",
            "package util; class Text { boolean blank(String s) {return true;} }",
            "package util; class Text { private static boolean blank(String s) {return true;} }",
            "package util; class Text { static boolean blank(int i) {return true;} static boolean blank(String s) {return false;} }",
        ] {
            fs::write(temp.path().join("util/Text.java"),target).unwrap();
            assert!(dependencies_with_local(&p,None,&allowed,false,&[],&local).is_empty(),"{target}");
        }
    }

    #[test]
    fn go_module_checks_scope_alias_and_typed_owner() {
        let (temp,p,mut allowed)=setup(&[
            ("api/api.go","package api\nimport rule \"demo.local/module/checks\"\nfunc run(v *rule.Validator) bool { return v.OK() && rule.Enabled() }"),
            ("go.mod","module demo.local/module\n"),
            ("checks/checks.go","package checks\ntype Validator struct {}\nfunc (v *Validator) OK() bool { return true }\nfunc (x *Other) OK() bool { return false }\nfunc Enabled() bool {return true}"),
        ],(3,3));
        let hits = dependencies(&p, None, &allowed, false, &[]);
        assert_eq!(
            hits.iter().map(|hit| hit.lines.0).collect::<Vec<_>>(),
            [3, 5]
        );
        let manifest = temp.path().join("go.mod");
        allowed.remove(&manifest);
        assert!(dependencies(&p, None, &allowed, false, &[]).is_empty());
        allowed.insert(manifest);
        let nested = temp.path().join("checks/go.mod");
        fs::write(&nested, "module another\n").unwrap();
        allowed.insert(nested);
        assert!(dependencies(&p, None, &allowed, false, &[]).is_empty());
    }

    #[test]
    fn go_module_excludes_ambiguous_and_shadowed_calls() {
        let (temp,p,mut allowed)=setup(&[
            ("api/api.go","package api\nimport \"demo.local/module/checks\"\nfunc run() bool { return checks.Enabled() }"),
            ("go.mod","module demo.local/module\n"),
            ("checks/checks.go","package checks\nfunc Enabled() bool {return true}"),
            ("checks/different.go","package checks\nfunc Enabled() bool {return false}"),
        ],(3,3));
        assert!(dependencies(&p, None, &allowed, false, &[]).is_empty());
        allowed.remove(&temp.path().join("checks/different.go"));
        assert_eq!(dependencies(&p, None, &allowed, false, &[]).len(), 1);
        for function in [
            "func run(checks Other) bool { return checks.Enabled() }",
            "func run() bool { var checks Other; return checks.Enabled() }",
            "func run() bool { checks := other(); return checks.Enabled() }",
            "func run(other Other) bool { return other.Enabled() }",
        ] {
            fs::write(
                &p.file,
                format!("package api\nimport \"demo.local/module/checks\"\n{function}"),
            )
            .unwrap();
            assert!(
                dependencies(&p, None, &allowed, false, &[]).is_empty(),
                "{function}"
            );
        }
    }

    #[test]
    fn go_large_unrelated_sibling_keeps_verified_peer_and_omits_disputed_name() {
        let (temp, p, allowed) = setup(
            &[
                (
                    "api.go",
                    "package api\nfunc run() int { return fee() + tax() }",
                ),
                (
                    "helpers.go",
                    "package api\nfunc fee() int {return 10}\nfunc tax() int {return 3}",
                ),
                ("generated.go", "package api\nfunc fee() int {return 20}\n"),
            ],
            (2, 2),
        );
        fs::OpenOptions::new()
            .write(true)
            .open(temp.path().join("generated.go"))
            .unwrap()
            .set_len(MAX_BYTES + 50)
            .unwrap();
        let results = dependencies(&p, None, &allowed, false, &[]);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].code, "func tax() int {return 3}");
    }

    #[test]
    fn go_options_flow_from_defaults_through_returned_composite() {
        let (_temp,p,allowed)=setup(&[
            ("api.go","package api\nfunc build() Config {\n o := Defaults()\n cfg := Config{Port:o.Port}\n return cfg\n}"),
            ("helpers.go","package api\nfunc Defaults() Options {return Options{Port:42}}"),
        ],(2,6));
        let results = dependencies(&p, None, &allowed, false, &[]);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].lines, (2, 2));
        assert!(dependencies(&p, Some(&[0, 2, 3]), &allowed, false, &[]).is_empty());
    }

    #[test]
    fn qualified_js_exported_methods_require_unique_unshadowed_receivers() {
        for (import, export) in [
            ("{Api}", "export class Api { static read(){return 1} }"),
            ("Api", "export default class C { static read(){return 1} }"),
            ("Api", "export default { read(){return 1} }"),
            (
                "{Api}",
                "export const Api = { read(){return 1}, unrelated(){} };",
            ),
        ] {
            let caller =
                format!("import {import} from './lib';\nfunction run() {{ return Api.read() }}");
            let (_temp, p, allowed) = setup(&[("api.js", &caller), ("lib.js", export)], (2, 2));
            let hits = dependencies(&p, None, &allowed, false, &[]);
            assert_eq!(hits.len(), 1, "{export}");
            assert!(hits[0].code.ends_with("read(){return 1}"), "{export}");
            for args in ["Api", "{Api}", "{x: Api}"] {
                fs::write(&p.file, caller.replace("run()", &format!("run({args})"))).unwrap();
                assert!(
                    dependencies(&p, None, &allowed, false, &[]).is_empty(),
                    "{export} {args}"
                );
            }
        }
        for export in [
            "export class Api { read(){return 1} }",
            "export const Api = { read(){return 1}, read(){return 2} };",
            "export const Api = { read(){return 1}, ...more };",
            "export class Api { private static read(){return 1} }",
        ] {
            let (_temp, p, allowed) = setup(
                &[
                    (
                        "api.ts",
                        "import {Api} from './lib';\nfunction run(){return Api.read()}",
                    ),
                    ("lib.ts", export),
                ],
                (2, 2),
            );
            assert!(
                dependencies(&p, None, &allowed, false, &[]).is_empty(),
                "{export}"
            );
        }
    }

    #[test]
    fn qualified_go_typed_assignment_survives_irrelevant_generated_siblings() {
        let (temp,p,allowed)=setup(&[
            ("api/api.go","package api\nimport \"demo.local/module/checks\"\nfunc run(v *checks.Validator) bool { v = fallback; return v.Check() }"),
            ("go.mod","module demo.local/module\n"),
            ("checks/checks.go","package checks\ntype Validator struct{}\nfunc (v *Validator) Check() bool {return true}"),
            ("checks/gen.go","//go:build ignore\n\npackage main\nfunc Check() bool{return false}"),
            ("checks/generated.go","package checks\n"),
        ],(3,3));
        fs::OpenOptions::new()
            .write(true)
            .open(temp.path().join("checks/generated.go"))
            .unwrap()
            .set_len(5 * MAX_BYTES)
            .unwrap();
        let hits = dependencies(&p, None, &allowed, false, &[]);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].code.contains("return true"));
        fs::write(&p.file, "package api\nimport \"demo.local/module/checks\"\nfunc run(v *checks.Validator) bool { if v := other(); v != nil {return v.Check()}; return false }").unwrap();
        assert!(dependencies(&p, None, &allowed, false, &[]).is_empty());
    }
    #[test]
    fn rust_module_paths_require_a_single_visible_declaration() {
        for (call, declaration, ok) in [
            ("crate::limits::parse(n)", "mod limits;", true),
            ("limits::parse(n)", "mod limits;", true),
            ("limits::parse(n)", "#[allow(dead_code)] mod limits;", true),
            ("limits::parse(n)", "#[doc=\"limit\"] mod limits;", true),
            (
                "limits::parse(n)",
                "#[path=\"other.rs\"] #[allow(dead_code)] mod limits;",
                false,
            ),
            ("limits::parse(n)", "use external::limits;", false),
            (
                "limits::parse(n)",
                "#[path=\"other.rs\"] mod limits;",
                false,
            ),
        ] {
            let caller = format!("{declaration}\npub fn run(n:i32)->bool {{\n    {call}\n}}");
            let (_dir, p, mut allowed) = setup(
                &[
                    ("src/lib.rs", &caller),
                    ("src/limits.rs", "pub fn parse(n:i32)->bool {n>5}"),
                ],
                (2, 4),
            );
            let hits = dependencies(&p, None, &allowed, false, &[]);
            assert_eq!(hits.len(), usize::from(ok), "{caller}");
            assert!(dependencies(&p, Some(&[0]), &allowed, false, &[]).is_empty());
            allowed.remove(&Path::new(&p.file).parent().unwrap().join("limits.rs"));
            assert!(dependencies(&p, None, &allowed, false, &[]).is_empty());
        }
    }

    #[test]
    fn rust_inline_modules_do_not_inherit_file_level_bindings() {
        for (call, expected) in [
            ("self::limits::parse(n)", 0),
            ("limits::parse(n)", 0),
            ("crate::limits::parse(n)", 1),
        ] {
            let caller = format!(
                "mod limits;\nmod nested {{\npub fn run(n:i32)->bool {{\n    {call}\n}}\n}}"
            );
            let (_dir, p, allowed) = setup(
                &[
                    ("src/lib.rs", &caller),
                    ("src/limits.rs", "pub fn parse(n:i32)->bool {n>5}"),
                ],
                (3, 5),
            );
            assert_eq!(
                dependencies(&p, None, &allowed, false, &[]).len(),
                expected,
                "{call}"
            );
        }
    }

    #[test]
    fn dispatch_checks_the_terminal_call_and_its_import() {
        let (_dir, p, allowed) = setup(&[
            ("api.ts", "import * as tasks from './tasks';\nexport function run() { tasks.trace(); tasks.flush(); }"),
            ("tasks.ts", "export function trace() { return pending; }\nexport function flush() { return pending; }")
        ],(2,2));
        let hits = dependencies(&p, None, &allowed, false, &["pend".into()]);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].code.contains("flush()"));
    }
}
