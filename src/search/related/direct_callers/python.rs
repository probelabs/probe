//! Resolve an absolute import between Python distributions only when the
//! caller declares a dependency and the requested module has one provider.
use super::*;

pub(super) struct Distribution {
    module: String,
    consumers: HashSet<PathBuf>,
}

fn owner<'a>(file: &Path, files: &'a HashSet<PathBuf>) -> Option<&'a PathBuf> {
    file.parent()?
        .ancestors()
        .find_map(|p| files.get(&p.join("pyproject.toml")))
}

// Python import namespaces and package distribution names are independent.
fn normalized(name: &str) -> Option<String> {
    let valid = |b: &u8| b.is_ascii_alphanumeric();
    if !name.as_bytes().first().is_some_and(valid)
        || !name.as_bytes().last().is_some_and(valid)
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return None;
    }
    Some(
        name.split(['-', '_', '.'])
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join("-")
            .to_ascii_lowercase(),
    )
}

fn depends(project: &toml::Value, wanted: &str) -> bool {
    project
        .get("dependencies")
        .and_then(toml::Value::as_array)
        .is_some_and(|deps| {
            deps.iter().filter_map(toml::Value::as_str).any(|dep| {
                let dep = dep.trim_start();
                let len = dep
                    .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
                    .unwrap_or(dep.len());
                let (name, rest) = dep.split_at(len);
                let rest = rest.trim_start();
                normalized(name).as_deref() == Some(wanted)
                    && !rest.contains('@')
                    && (rest.is_empty()
                        || rest.starts_with(['[', '(', ';', '=', '<', '>', '~', '!']))
            })
        })
}

fn project(path: &Path) -> Option<toml::Value> {
    read_bounded(path)?
        .parse::<toml::Table>()
        .ok()?
        .remove("project")
}

fn conflicts(prefix: &Path, relative: &Path, files: &HashSet<PathBuf>) -> bool {
    // Shared namespace directories have no initializer. A module or package
    // in the consumer can instead shadow any component of the import path.
    relative
        .ancestors()
        .take_while(|p| !p.as_os_str().is_empty())
        .any(|part| {
            let path = prefix.join(part);
            files.contains(&path.with_extension("py")) || files.contains(&path.join("__init__.py"))
        })
}

impl Distribution {
    pub(super) fn new(
        root: &Path,
        target: &Path,
        files: &HashSet<PathBuf>,
        hits: &FileMatches,
    ) -> Option<Self> {
        let manifest = owner(target, files)?;
        if !direct_path(root, manifest) {
            return None;
        }
        let base = manifest.parent()?.join("src");
        let mut relative = target.strip_prefix(&base).ok()?.with_extension("");
        if relative.ends_with("__init__") {
            relative.pop();
        }
        if relative.as_os_str().is_empty()
            || relative
                .iter()
                .any(|c| c.to_str().is_none_or(|s| s.contains('.')))
        {
            return None;
        }
        let module = relative
            .iter()
            .map(|c| c.to_str())
            .collect::<Option<Vec<_>>>()?
            .join(".");
        let candidates = hits
            .keys()
            .filter(|p| p.extension().is_some_and(|e| e == "py"))
            .filter_map(|p| owner(p, files))
            .filter(|p| *p != manifest)
            .collect::<HashSet<_>>();
        if candidates.is_empty() {
            return None;
        }
        let wanted = normalized(project(manifest)?.get("name")?.as_str()?)?;
        let mut consumers = HashSet::new();
        for file in files.iter().filter(|p| p.ends_with("pyproject.toml")) {
            let dir = file.parent()?;
            for prefix in [dir.to_path_buf(), dir.join("src")] {
                let path = prefix.join(&relative);
                for other in [path.with_extension("py"), path.join("__init__.py")] {
                    if other != target && files.contains(&other) {
                        return None;
                    }
                }
            }
            if file == manifest || !direct_path(root, file) {
                continue;
            }
            let Some(meta) = project(file) else {
                continue;
            };
            let Some(name) = meta
                .get("name")
                .and_then(toml::Value::as_str)
                .and_then(normalized)
            else {
                continue;
            };
            if name == wanted {
                return None;
            }
            if candidates.contains(file)
                && depends(&meta, &wanted)
                && !conflicts(dir, &relative, files)
                && !conflicts(&dir.join("src"), &relative, files)
            {
                consumers.insert(file.clone());
            }
        }
        (!consumers.is_empty()).then_some(Self { module, consumers })
    }

    pub(super) fn visible(&self, path: &Path, files: &HashSet<PathBuf>) -> bool {
        owner(path, files).is_some_and(|p| self.consumers.contains(p))
    }

    pub(super) fn matches(&self, spec: &str) -> bool {
        spec == self.module
    }
}

// A named function declaration is not sufficient if the provider rebinds
// that name before another distribution can import it.
pub(super) fn replaced(root: Node<'_>, src: &str, name: &str) -> bool {
    if support::module_bindings(root, src).contains_key(name)
        || support::uncertain_callable(root, src, name)
    {
        return true;
    }
    let mut cursor = root.walk();
    let mut pending = root
        .named_children(&mut cursor)
        .filter(|stmt| stmt.kind() == "delete_statement")
        .collect::<Vec<_>>();
    while let Some(target) = pending.pop() {
        match target.kind() {
            "identifier" if text(target, src) == name => return true,
            "delete_statement"
            | "expression_list"
            | "tuple"
            | "list"
            | "parenthesized_expression" => pending.extend(target.named_children(&mut cursor)),
            _ => {}
        }
    }
    false
}
