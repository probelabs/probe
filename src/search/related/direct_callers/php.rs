//! PHP resolves functions by namespace, with separate imports for bare
//! functions and the leading component of a qualified name.
use super::*;

#[derive(Default)]
struct Scope<'s> {
    namespace: &'s str,
    functions: HashMap<String, String>,
    prefixes: HashMap<String, String>,
}

impl Scope<'_> {
    // Only namespace_use_declaration nodes reach here. A group may mix
    // imports, e.g. use Lib\{function run as go, Tools}.
    fn import(&mut self, statement: &str) -> Option<()> {
        let body = statement.strip_prefix("use")?.trim_end_matches(';').trim();
        if body.contains(['/', '#']) {
            return None;
        }
        let (kind, body) = import_kind(body);
        let (prefix, items) = match body.split_once('{') {
            Some((prefix, items)) => (prefix.trim(), items.strip_suffix('}')?),
            None => ("", body),
        };
        for item in items.trim_end().trim_end_matches(',').split(',') {
            let (local_kind, item) = import_kind(item.trim());
            let table = match local_kind.or(kind) {
                Some("const") => continue,
                Some("function") => &mut self.functions,
                _ => &mut self.prefixes,
            };
            let mut parts = item.split_whitespace();
            let path = parts.next()?;
            let alias = match parts.next() {
                None => path.rsplit('\\').next()?,
                Some("as") => parts.next()?,
                _ => return None,
            };
            let full = format!("{prefix}{path}");
            if parts.next().is_some()
                || table
                    .insert(alias.to_owned(), full.trim_start_matches('\\').into())
                    .is_some()
            {
                return None;
            }
        }
        Some(())
    }

    fn matches(&self, call: &str, target: &str) -> bool {
        if let Some(full) = call.strip_prefix('\\') {
            return full == target;
        }
        if let Some((prefix, tail)) = call.split_once('\\') {
            if prefix == "namespace" {
                return qualify(self.namespace, tail) == target;
            }
            if let Some(import) = self.prefixes.get(prefix) {
                return qualify(import, tail) == target;
            }
        } else if let Some(import) = self.functions.get(call) {
            return import == target;
        }
        qualify(self.namespace, call) == target
    }
}

fn import_kind(s: &str) -> (Option<&str>, &str) {
    match s.split_once(char::is_whitespace) {
        Some((kind @ ("function" | "const"), rest)) => (Some(kind), rest.trim_start()),
        _ => (None, s),
    }
}

fn qualify(namespace: &str, name: &str) -> String {
    if namespace.is_empty() {
        name.to_owned()
    } else {
        format!("{namespace}\\{name}")
    }
}

#[derive(Default)]
struct Scan {
    declarations: Vec<String>,
    rows: HashSet<usize>,
}

fn scan(path: &Path, name: &str, target: Option<&str>) -> Option<Scan> {
    let mut src = read_bounded(path)?;
    let tree = get_or_parse_tree_pooled(path.to_str()?, &src, "php").ok()?;
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }
    // ASCII case folding leaves the parser's byte ranges intact.
    src.make_ascii_lowercase();
    let mut found = Scan::default();
    let mut scope = Scope::default();
    let mut statement = |scope: &mut Scope<'_>, node: Node| {
        if node.kind() == "namespace_use_declaration" {
            return scope.import(text(node, &src));
        }
        if node.kind() == "function_definition"
            && text(node.child_by_field_name("name")?, &src) == name
        {
            found.declarations.push(qualify(scope.namespace, name));
        }
        if let Some(target) = target {
            let mut cursor = node.walk();
            let mut stack = vec![node];
            while let Some(n) = stack.pop() {
                stack.extend(n.named_children(&mut cursor));
                if n.kind() != "function_call_expression" {
                    continue;
                }
                let callee = n.child_by_field_name("function")?;
                if matches!(callee.kind(), "name" | "qualified_name" | "relative_name")
                    && scope.matches(text(callee, &src), target)
                    && !n
                        .child_by_field_name("arguments")?
                        .named_children(&mut cursor)
                        .any(|arg| arg.kind() == "variadic_placeholder")
                {
                    found.rows.insert(callee.start_position().row + 1);
                }
            }
        }
        Some(())
    };
    for node in root.named_children(&mut root.walk()) {
        if node.kind() != "namespace_definition" {
            statement(&mut scope, node)?;
            continue;
        }
        scope = Scope {
            namespace: node
                .child_by_field_name("name")
                .map_or("", |id| text(id, &src)),
            ..Scope::default()
        };
        if let Some(body) = node.child_by_field_name("body") {
            for child in body.named_children(&mut body.walk()) {
                statement(&mut scope, child)?;
            }
            scope = Scope::default();
        }
    }
    Some(found)
}

pub(super) fn narrow(
    hits: &mut FileMatches,
    file: &Path,
    name: &str,
    allowed: &HashSet<PathBuf>,
) -> Result<()> {
    let name = name.to_ascii_lowercase();
    let decl = scan(file, &name, None).context("Cannot read a PHP namespace declaration here.")?;
    let [target] = decl.declarations.as_slice() else {
        bail!("Expected one top-level PHP function named {name} in the declaration file.");
    };
    if !target.contains('\\') {
        bail!("Expected a namespaced PHP function. Use caller:{name} to search by spelling.");
    }
    let mut duplicate = false;
    hits.retain(|caller, terms| {
        if caller.extension().is_none_or(|e| e != "php")
            || !allowed.contains(caller)
            || !direct_path(file, caller)
        {
            return false;
        }
        let Some(found) = scan(caller, &name, Some(target)) else {
            return false;
        };
        duplicate |= caller != file && found.declarations.contains(target);
        if found.rows.is_empty() {
            return false;
        }
        for rows in terms.values_mut() {
            rows.clone_from(&found.rows);
        }
        true
    });
    if duplicate {
        bail!("Ambiguous PHP function {target} in the searchable scope.");
    }
    Ok(())
}
