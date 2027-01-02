//! Narrow an explicit caller query before ranking, using the walker's
//! permitted inventory and the same imports as forward navigation.
mod binding_guard;
mod headers;
pub(in crate::search) mod page;
mod php;
mod python;
mod typescript;
use super::*;
use crate::search::{definitions::local_ops::invoked_name, search_runner::FileMatches};
use anyhow::{bail, Context, Result};

pub(in crate::search) const DIRECT_CALL: &str = "direct_call";

pub(in crate::search) type Spans = HashMap<PathBuf, HashMap<usize, usize>>;

struct Target<'a> {
    path: &'a Path,
    name: &'a str,
    namespace: Option<&'a str>,
    export: &'a str,
    distribution: Option<python::Distribution>,
    package: Option<(&'a str, String)>,
    allow_tests: bool,
    allowed: &'a HashSet<PathBuf>,
}

pub(in crate::search) fn narrow(
    hits: &mut FileMatches,
    files: &[PathBuf],
    root: &Path,
    relative: &str,
    name: &str,
    allow_tests: bool,
) -> Result<Spans> {
    let rel = Path::new(relative);
    if relative.is_empty()
        || rel
            .components()
            .any(|p| !matches!(p, Component::Normal(_) | Component::CurDir))
    {
        bail!("Expected a declaration file relative to the search root. Use caller:NAME to search by spelling.");
    }
    let path = root.join(rel);
    let paths = files.iter().cloned().collect::<HashSet<_>>();
    let allowed = &paths;
    let file = allowed
        .get(&path)
        .filter(|p| direct_path(root, p))
        .context(
            "Declaration file not in the searchable scope. Check the relative path and exclusions.",
        )?;
    let ext = file
        .extension()
        .and_then(|x| x.to_str())
        .unwrap_or_default();
    hits.retain(|caller, _| allowed.contains(caller) && direct_path(root, caller));
    match ext {
        "php" => return php::narrow(hits, file, name, allowed).map(|_| Spans::new()),
        "h" | "hh" | "hpp" | "hxx" => {
            return headers::narrow(hits, file, name, allowed).map(|_| Spans::new())
        }
        _ => {}
    }
    let (src, tree) = parse(file).context(
        "Cannot read a supported declaration here. Use caller:NAME to search by spelling.",
    )?;
    let node = tree.root_node();
    let decls = declarations(node, &src, ext);
    let mut matching = decls
        .iter()
        .filter(|(_, _, local, k)| *local == name && matches!(k, Kind::Delegate));
    let namespaces = typescript::namespaces(node, &src, ext, name);
    let (namespace,export)=match (matching.next(),matching.next(),namespaces.as_slice()){
        (Some((_,export,_,_)),None,[])=>(None,*export),
        (None,None,[namespace])=>(Some(*namespace),name),
        _=>bail!("Expected one top-level function or namespace export in the declaration file. For methods or ambiguous declarations use caller:{name}."),
    };
    if ext == "py" && python::replaced(node, &src, name) {
        bail!("Cannot verify the module binding of {name} after a reassignment or ambiguous import. Try caller:{name}.");
    }
    let package = if ext == "go" {
        let pkg = go_package(node, &src).context("Expected a Go package declaration.")?;
        let (dir,module)=qualified::go::module(file,allowed).context("No visible go.mod for this declaration. Search from the module root or use caller:NAME.")?;
        for candidate in files
            .iter()
            .filter(|p| p.ends_with("go.mod") && p.parent() != Some(&dir) && direct_path(root, p))
        {
            if qualified::go::module(candidate, allowed).is_some_and(|(_, id)| id == module) {
                bail!("More than one visible go.mod declares {module}. Narrow the search root or use caller:{name}.");
            }
        }
        let sub = file.parent().unwrap().strip_prefix(dir)?;
        let mut path = module;
        for part in sub.iter() {
            path.push('/');
            path.push_str(part.to_str().context("Invalid package path")?);
        }
        Some((pkg, path))
    } else {
        None
    };
    // A default or renamed ES export can be called without its local spelling
    // anywhere in the importing file. Broaden candidate discovery only there.
    if export != name {
        for caller in files {
            if !is_esm(caller) || !direct_path(root, caller) || hits.contains_key(caller) {
                continue;
            }
            if read_source(caller).is_some_and(|s| {
                s.contains("import") && (export == "default" || s.contains(export))
            }) {
                hits.entry(caller.clone())
                    .or_default()
                    .entry(0)
                    .or_default();
            }
        }
    }
    let mut spans = Spans::new();
    let target = Target {
        path: file,
        name,
        namespace,
        export,
        package,
        distribution: (ext == "py")
            .then(|| python::Distribution::new(root, file, allowed, hits))
            .flatten(),
        allowed,
        allow_tests,
    };
    hits.retain(|caller, terms| {
        let mut ends = HashMap::new();
        let Some(rows) = target.rows(caller, &mut ends) else {
            return false;
        };
        if rows.is_empty() {
            return false;
        }
        if !ends.is_empty() {
            spans.insert(caller.clone(), ends);
        }
        for matched in terms.values_mut() {
            matched.clone_from(&rows);
        }
        true
    });
    Ok(spans)
}

fn is_esm(p: &Path) -> bool {
    matches!(
        p.extension().and_then(|s| s.to_str()),
        Some("mjs" | "js" | "jsx" | "tsx" | "ts" | "mts" | "cts")
    )
}

fn callee<'a>(call: Node<'a>, ext: &str) -> Option<(Node<'a>, Node<'a>)> {
    // Go's grammar parses F[T](x) as a conversion. The target was
    // independently resolved to a function, so a generic type here is a call.
    if ext == "go" && call.kind() == "type_conversion_expression" {
        let ty = call
            .child_by_field_name("type")
            .filter(|t| t.kind() == "generic_type")?;
        let f = ty.child_by_field_name("type")?;
        return Some((f.child_by_field_name("name").unwrap_or(f), f));
    }
    let id = invoked_name(call)?;
    let f = call.child_by_field_name("function")?;
    Some((
        id,
        if f.kind() == "generic_function" {
            f.child_by_field_name("function")?
        } else {
            f
        },
    ))
}

impl Target<'_> {
    fn rows(&self, caller: &Path, ends: &mut HashMap<usize, usize>) -> Option<HashSet<usize>> {
        let ext = caller.extension()?.to_str()?;
        if self.package.is_some() != (ext == "go") {
            return None;
        }
        if !is_esm(self.path) && caller.extension() != self.path.extension()
            || is_esm(self.path) && !is_esm(caller)
        {
            return None;
        }
        let src = read_source(caller)?;
        let same_dir = caller.parent() == self.path.parent();
        if let Some((_, path)) = &self.package {
            if !same_dir && !src.contains(path) {
                return None;
            }
        }
        let tree = get_or_parse_tree_pooled(caller.to_str()?, &src, ext).ok()?;
        let root = tree.root_node();
        let mut direct = HashSet::new();
        let mut receivers = HashSet::new();
        if caller == self.path {
            if let Some(namespace) = self.namespace {
                receivers.insert(namespace.to_owned());
            } else {
                direct.insert(self.name.to_owned());
            }
        }
        if let Some((pkg, path)) = &self.package {
            if same_dir && go_package(root, &src) == Some(*pkg) {
                direct.insert(self.name.to_owned());
            } else {
                for (import, alias) in qualified::go::specs(root, &src) {
                    if import != path || alias == Some("_") {
                        continue;
                    }
                    if alias == Some(".") {
                        direct.insert(self.name.to_owned());
                    } else {
                        receivers.insert(alias.unwrap_or(pkg).to_owned());
                    }
                }
            }
        } else {
            let package = self
                .distribution
                .as_ref()
                .filter(|d| d.visible(caller, self.allowed));
            let python = |spec: &str| {
                python_path_or(caller, spec, self.allowed, || {
                    package
                        .filter(|d| d.matches(spec))
                        .map(|_| self.path.to_owned())
                })
            };
            for item in import_sites_with(caller, self.allowed, root, &src, None, python)
                .into_iter()
                .map(|(item, _)| item)
                .filter(|i| i.file == self.path)
            {
                if self.namespace == Some(item.symbol.as_str()) {
                    receivers.insert(item.local);
                } else if let Some(ns) = self.namespace {
                    if item.symbol == "*" {
                        receivers.insert(format!("{}.{ns}", item.local));
                    }
                } else if item.symbol == self.export {
                    direct.insert(item.local);
                } else if item.symbol == "*" {
                    receivers.insert(item.local);
                }
            }
            if ext == "rs" {
                for local in qualified::rust::root_modules(root, &src) {
                    if rust_path(caller, &format!("self::{local}"), self.allowed).as_deref()
                        == Some(self.path)
                    {
                        receivers.insert(local.to_owned());
                    }
                }
            }
            if ext == "py" {
                let (modules, writes) = python_modules(root, &src, |_| true);
                if caller != self.path {
                    // The shared module scan excludes deleted or replaced imports.
                    direct.retain(|name| modules.contains_key(name.as_str()));
                }
                for (alias, spec) in modules.into_values().flatten() {
                    if !writes.contains(alias)
                        && !writes.contains(&format!("{alias}.{}", self.export))
                        && python(&spec).as_deref() == Some(self.path)
                    {
                        receivers.insert(alias.to_owned());
                    }
                }
            }
        }
        if direct.is_empty() && receivers.is_empty() && ext != "rs" {
            return None;
        }
        let mut stack = vec![root];
        let mut cursor = root.walk();
        let mut rows = HashSet::new();
        let lang = get_language_impl(ext)?;

        while let Some(call) = stack.pop() {
            if !self.allow_tests && lang.is_test_node(&call, src.as_bytes()) {
                continue;
            }
            stack.extend(call.named_children(&mut cursor));
            let Some((id, f)) = callee(call, ext) else {
                continue;
            };
            let label = text(id, &src);
            let same_namespace = caller == self.path
                && self.namespace.is_some_and(|ns| {
                    std::iter::successors(call.parent(), |n| n.parent())
                        .find(|n| n.kind() == "internal_module")
                        .and_then(|n| n.child_by_field_name("name"))
                        .is_some_and(|n| text(n, &src) == ns)
                });
            let binding = if f == id
                && (direct.contains(label) || same_namespace && label == self.name)
            {
                label
            } else if label == self.export {
                let Some(base) = ["operand", "object", "argument", "path", "package"]
                    .into_iter()
                    .find_map(|key| f.child_by_field_name(key))
                else {
                    continue;
                };
                let receiver = text(base, &src);
                if !receivers.contains(receiver)
                    && !(ext == "rs"
                        && rust_path(caller, receiver, self.allowed).as_deref() == Some(self.path))
                {
                    continue;
                }
                receiver.split('.').next()?
            } else {
                continue;
            };
            if binding_guard::shadowed(call, &src, binding) {
                continue;
            }
            let n = id.start_position().row + 1;
            let end = call.end_position().row + 1;
            if n < end && end - n <= 4 && call.byte_range().len() <= 320 {
                ends.insert(n, end);
            }
            rows.insert(n);
        }
        Some(rows)
    }
}

// Keep the actual invocations (including local aliases) as the matched units.
// Going through the usual lexical block builder here would rematch the original
// spelling, admit unrelated calls and discard aliased ones.
pub(in crate::search) fn excerpts(
    hits: &FileMatches,
    files: &HashSet<PathBuf>,
    spans: &Spans,
) -> Vec<SearchResult> {
    let mut files = files.iter().collect::<Vec<_>>();
    files.sort();
    let mut results = Vec::new();
    for path in files {
        let Some(terms) = hits.get(path) else {
            continue;
        };
        let Some(src) = read_bounded(path) else {
            continue;
        };
        let lines = src.lines().collect::<Vec<_>>();
        for i in 0..lines.len() {
            let n = i + 1;
            if !terms.values().any(|rows| rows.contains(&n)) {
                continue;
            }
            let end = spans
                .get(path)
                .and_then(|ends| ends.get(&n))
                .copied()
                .filter(|&end| {
                    end <= lines.len()
                        && !(n + 1..=end).any(|m| terms.values().any(|rows| rows.contains(&m)))
                })
                .unwrap_or(n);
            results.push(SearchResult {
                file: path.display().to_string(),
                lines: (n, end),
                code: lines[i..end].join("\n"),
                node_type: DIRECT_CALL.into(),
                matched_lines: Some(vec![0]),
                rank: Some(results.len() + 1),
                ..Default::default()
            });
        }
    }
    results
}
