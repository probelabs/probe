//! Supplement visible methods with short callees. Lexical graph scores
//! can nominate callers, but only the existing scope and import resolvers
//! can nominate a callee. All added rows are optional as a group.
use super::{source, Coordinate, File, Names};
use crate::{
    language::{factory::get_language_impl, get_or_parse_tree_pooled},
    search::{definitions, related, support},
    SearchResult,
};
use std::{
    collections::{BTreeSet, HashSet},
    path::{Path, PathBuf},
};
use tree_sitter::Node;

// Match both identifiers in the same declaration. A qualifier on one
// method must not turn a namesake on another type into a starting point.
fn seeds(files: &[File], keys: &Names, seen: &BTreeSet<Coordinate>) -> Vec<Coordinate> {
    let mut result = Vec::new();
    let mut names = BTreeSet::new();
    for (fi, f) in files.iter().enumerate() {
        let mut parents = vec![];
        for (i, d) in f.declarations.iter().enumerate() {
            while parents
                .last()
                .is_some_and(|p: &&source::Declaration| p.end <= d.start)
            {
                parents.pop();
            }
            let parent = parents.last().copied();
            if d.owner || d.function {
                parents.push(d);
            }
            if parent.is_some_and(|p| p.owner && !p.top_level)
                || !d.implementation
                || !seen.contains(&(fi, d.start))
            {
                continue;
            }
            let owner = parent.filter(|p| p.owner).map_or(&d.receiver, |p| &p.name);
            if owner != &d.name && keys.contains(owner) {
                if !names.insert((owner, &d.name)) || result.len() >= 4 {
                    return Vec::new();
                }
                result.push((fi, i));
            }
        }
    }
    result
}

// A resolved helper can be entirely outside the query shortlist, or
// partially visible already. Use identical path, visibility and source
// checks for both. Never trust the resolver result as permission to read.
fn add_target(
    files: &mut Vec<File>,
    root: &Path,
    allowed: &HashSet<PathBuf>,
    hit: &SearchResult,
    seen: &BTreeSet<Coordinate>,
) -> Option<Vec<Coordinate>> {
    let path = Path::new(&hit.file);
    let (lo, hi) = hit.lines;
    if !allowed.contains(path)
        || !definitions::safe_target(path)
        || lo == 0
        || hi < lo
        || hi - lo >= 40
        || hit.code.len() > 4096
    {
        return None;
    }
    let name = path.strip_prefix(root).ok()?.to_str()?;
    if name.chars().any(char::is_control) || name.trim() != name {
        return None;
    }
    let existing = files.iter().position(|f| f.name == name);
    if existing.is_some_and(|i| {
        (lo - 1..hi).all(|n| !files[i].visible.get(n).is_some_and(|v| *v) || seen.contains(&(i, n)))
    }) {
        return None;
    }
    let src = source::read(path)?;
    let ext = path.extension()?.to_str()?;
    if !matches!(ext, "go" | "py" | "js" | "jsx" | "ts" | "tsx" | "mjs") {
        return None;
    }
    let tree = get_or_parse_tree_pooled(path.to_str()?, &src, ext).ok()?;
    if tree.root_node().has_error()
        || !definitions::test_free(&tree, &src, get_language_impl(ext)?.as_ref(), hit.lines)
    {
        return None;
    }
    // Package variables can be replaced during init or later.
    if ext == "go"
        && !matches!(
            hit.node_type.as_str(),
            "function_declaration" | "method_declaration"
        )
    {
        return None;
    }
    let i = if let Some(i) = existing {
        if !src.lines().eq(files[i].lines.iter().map(String::as_str)) {
            return None;
        }
        i
    } else {
        files.push(source::analyze(
            path,
            name.into(),
            &src,
            &Names::new(),
            Some(&Default::default()),
        )?);
        files.len() - 1
    };
    let file = &files[i];
    // An exported function can be reassigned inside another initializer.
    if matches!(tree.root_node().kind(), "program" | "module") {
        if tree.root_node().descendant_count() > 40_000 {
            return None;
        }

        let declaration = file
            .declarations
            .iter()
            .find(|d| d.function && d.start + 1 == lo && d.end == hi)?;
        let changed = if ext == "py" {
            rebound(tree.root_node(), &src, &[&declaration.name])
        } else {
            // For multiple calls on the same row, membership in the set
            // of imports cannot distinguish swapped export aliases. Verify
            // the symbol attached to this particular declaration.
            let mut direct = false;
            for (node, symbol, local, _) in related::declarations(tree.root_node(), &src, ext) {
                if support::range(node) == hit.lines && local == declaration.name {
                    if symbol != local {
                        return None;
                    }
                    direct = true;
                }
            }
            !direct
                || support::possible_writes(tree.root_node(), &src)
                    .0
                    .contains(declaration.name.as_str())
        };
        if changed {
            return None;
        }
    }
    if hit.node_type == "variable_declarator"
        && !file
            .declarations
            .iter()
            .any(|d| d.function && d.top_level && d.start + 1 == lo && d.end == hi)
    {
        return None;
    }
    let lines = file.lines.get(lo - 1..hi)?;
    if !file.visible[lo - 1]
        || lines.join("\n").trim() != hit.code.trim()
        || lines.iter().any(|s| s.len() > 512)
    {
        return None;
    }
    let extra: Vec<_> = (lo - 1..hi)
        .filter(|&n| file.visible[n] && !seen.contains(&(i, n)))
        .map(|n| (i, n))
        .collect();
    (!extra.is_empty()).then_some(extra)
}

// A Python binding can be replaced by a chained or unpacking assignment,
// including a write via a module alias. Check nested expressions as well as
// top-level statements and conservatively decline possible global writes.
fn rebound(root: Node, src: &str, names: &[&str]) -> bool {
    let mut todo = vec![root];
    let mut cursor = root.walk();
    while let Some(node) = todo.pop() {
        let target = match node.kind() {
            "assignment" | "augmented_assignment" | "for_statement" | "for_in_clause" => {
                node.child_by_field_name("left")
            }
            "named_expression" => node.child_by_field_name("name"),
            "global_statement" | "delete_statement" | "as_pattern_target" | "case_pattern" => {
                Some(node)
            }
            _ => None,
        };
        if target.is_some_and(|n| source::words(support::text(n, src)).any(|w| names.contains(&w)))
        {
            return true;
        }
        todo.extend(node.named_children(&mut cursor));
    }
    false
}

// Include the caller's binding with the target, especially for local aliases.
fn binding(
    caller: &Path,
    src: &str,
    root: Node,
    allowed: &HashSet<PathBuf>,
    file: &File,
    target: &Path,
    row: usize,
) -> Option<Vec<usize>> {
    if caller.extension()?.to_str()? == "go" {
        return Some(vec![]);
    }
    let mut result = vec![];
    let ext = caller.extension()?.to_str()?;
    if matches!(ext, "js" | "jsx" | "ts" | "tsx" | "mjs")
        && !matches!(
            target.extension()?.to_str()?,
            "js" | "jsx" | "ts" | "tsx" | "mjs"
        )
    {
        return None;
    }
    // An emitted JS file beside its TypeScript source can be stale.
    if matches!(ext, "ts" | "tsx")
        && target.extension()?.to_str()? == "js"
        && ["ts", "tsx"]
            .iter()
            .any(|e| allowed.contains(&target.with_extension(e)))
    {
        return None;
    }
    let names = file.calls.get(&row)?;
    let calls = names.keys().map(|n| ((n.as_str(), false), true)).collect();
    for (import, node) in related::import_sites(caller, allowed, root, src, Some(&calls)) {
        if import.file != target || !names.contains_key(&import.local) {
            continue;
        }
        // An absolute Python import can resolve outside this package.
        if (ext == "py"
            && (!support::text(node.child_by_field_name("module_name")?, src).starts_with('.')
                || rebound(root, src, &[&import.local, &import.symbol])))
            || node.end_position().row - node.start_position().row >= 8
        {
            return None;
        }
        result.extend(node.start_position().row..=node.end_position().row);
    }
    if result.is_empty()
        || result
            .iter()
            .any(|&n| !file.visible.get(n).copied().unwrap_or(false))
    {
        return None;
    }
    result.sort_unstable();
    result.dedup();
    Some(result)
}

pub(super) fn missing(
    root: &Path,
    paths: &[PathBuf],
    files: &mut Vec<File>,
    keys: &Names,
    selected: &[Coordinate],
) -> Vec<Coordinate> {
    let mut seen = selected.iter().copied().collect::<BTreeSet<_>>();
    let seeds = seeds(files, keys, &seen);
    if seeds.is_empty() || paths.len() > 65_536 {
        return vec![];
    }
    let query = keys.iter().cloned().collect::<Vec<_>>();
    let mut allowed = None;
    // The Go field resolver checks every in-scope package variant.
    // Bound its use across the entire page, not per displayed method.
    let mut remaining = 8;
    let mut extra = vec![];
    for (i, j) in seeds {
        let f = &files[i];
        let d = &f.declarations[j];
        let rows: HashSet<_> = selected
            .iter()
            .filter(|(fi, n)| *fi == i && (d.start..d.end).contains(n))
            .map(|(_, n)| *n)
            .collect();
        if !f.calls.range(d.start..d.end).any(|(n, _)| rows.contains(n)) {
            continue;
        }
        let path = root.join(&f.name);
        let Some(src) =
            source::read(&path).filter(|s| s.lines().eq(f.lines.iter().map(String::as_str)))
        else {
            continue;
        };
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !matches!(ext, "js" | "jsx" | "ts" | "tsx" | "mjs" | "go" | "py") {
            continue;
        }
        let Some(full_name) = path.to_str() else {
            continue;
        };
        let Ok(tree) = get_or_parse_tree_pooled(full_name, &src, ext) else {
            continue;
        };
        if tree.root_node().has_error() || tree.root_node().descendant_count() > 80_000 {
            continue;
        }
        let span = (d.start + 1, d.end);
        let Some(focus) = support::focus_node(tree.root_node(), span)
            .filter(|n| !n.has_error() && n.descendant_count() <= 4000)
        else {
            continue;
        };
        let allowed = allowed.get_or_insert_with(|| paths.iter().cloned().collect::<HashSet<_>>());
        let mut hits = Vec::new();
        if ext == "go" {
            let names = BTreeSet::from_iter(
                f.calls
                    .range(d.start..d.end)
                    .filter(|(n, _)| rows.contains(n))
                    .flat_map(|(_, w)| w.keys()),
            );
            if names.len() <= remaining {
                remaining -= names.len();
                for name in names {
                    if let Some(hit) = related::peer::field::resolve_named(
                        &path, &src, focus, &rows, allowed, false, name,
                    ) {
                        hits.push(hit);
                    }
                }
            }
        }
        hits.extend(related::flow_delegates(
            &path,
            &src,
            focus,
            rows.clone(),
            allowed,
            &query,
        ));
        for hit in hits {
            if extra.len() == 64 {
                return extra;
            }
            let Some(site) = hit.call_site.as_ref().filter(|site| {
                Path::new(&site.file) == path && site.line > 0 && rows.contains(&(site.line - 1))
            }) else {
                continue;
            };
            let Some(binding) = binding(
                &path,
                &src,
                tree.root_node(),
                allowed,
                &files[i],
                Path::new(&hit.file),
                site.line - 1,
            ) else {
                continue;
            };
            if let Some(mut more) = add_target(files, root, allowed, &hit, &seen) {
                more.extend(
                    binding
                        .into_iter()
                        .map(|n| (i, n))
                        .filter(|c| !seen.contains(c)),
                );
                if extra.len() + more.len() <= 64 {
                    seen.extend(more.iter().copied());
                    extra.extend(more);
                }
            }
        }
    }
    extra
}

#[cfg(test)]
mod tests {
    use super::super::{related_page, tokenizer};
    use std::fs;

    fn page(files: &[(&str, &str)], cap: usize) -> super::super::GraphPage {
        let dir = tempfile::tempdir().unwrap();
        for (path, code) in files {
            fs::write(dir.path().join(path), code).unwrap();
        }
        related_page("Box.read Box.write", dir.path(), cap, &[], false).unwrap()
    }

    #[test]
    fn imported_helper_requires_a_visible_binding_and_an_unshadowed_caller() {
        let caller="from .codec import unpack as restore\nclass Box:\n    def read(self, data):\n        return restore(data)\n    def write(self, data):\n        self.data = data\n";
        let target = ("codec.py", "def unpack(data):\n    return data.strip()\n");
        let reply = page(&[("main.py", caller), target], 2000);
        assert!(!reply.source.contains("data.strip()"));
        let out = reply.with_calls.unwrap();
        assert!(
            out.contains("from .codec import unpack as restore")
                && out.contains("return data.strip()"),
            "{out}"
        );
        for overridden in [
            "runner = unpack = lambda data: data.upper()",
            "(unpack := lambda data: data.upper())",
            "def swap():\n    global unpack\n    unpack = lambda data: data.upper()\nswap()",
            "unpack, _ = (lambda data: data.upper()), 0",
        ] {
            let code = format!("{}{overridden}\n", target.1);
            assert!(
                page(&[("main.py", caller), ("codec.py", &code)], 2000)
                    .with_calls
                    .is_none(),
                "{overridden}"
            );
        }
        for changed in [
            caller.replace(
                "class Box:",
                "restore, other = (lambda data: 0), None\nclass Box:",
            ),
            caller.replace("read(self,", "read(self, restore,"),
            format!("import codec as c\nc.unpack=lambda data: data\n{caller}"),
            caller
                .replace(
                    "class Box:",
                    "def factory():\n    def restore(data): return data\n    class Box:",
                )
                .replace("    def read", "        def read")
                .replace("    def write", "        def write")
                .replace("        return restore", "            return restore")
                .replace("        self.data", "            self.data"),
        ] {
            assert!(
                page(&[("main.py", &changed), target], 2000)
                    .with_calls
                    .is_none(),
                "{changed}"
            );
        }
    }

    #[test]
    fn include_aliases_and_reject_js_overrides_or_incompatible_targets() {
        let caller="import { decode as encode, encode as decode } from './codec.js';\nexport class Box {\n  read(data) { return decode(data); }\n  write(data) { return encode(data); }\n}\n";
        let helper="export function encode(data) { return data + 1; }\nexport function decode(data) { return data - 1; }\n";
        let out = page(&[("main.js", caller), ("codec.js", helper)], 2000).full();
        for term in ["decode as encode, encode as decode", "data + 1", "data - 1"] {
            assert!(out.contains(term), "{out}");
        }
        let both = "import {foo,bar} from './codec.js';\nexport class Box {\n read(n) {return foo(bar(n)); }\n write(n) {return n;}\n}\n";
        let swapped = "function foo(n) {return n+1;}\nfunction bar(n) {return n*2;}\nexport {foo as bar,bar as foo};\n";
        assert!(page(&[("main.js", both), ("codec.js", swapped)], 2000)
            .with_calls
            .is_none());
        let straight = swapped.replace("foo as bar,bar as foo", "foo,bar");
        let observed = page(&[("main.js", both), ("codec.js", &straight)], 2000).full();
        assert!(
            observed.contains("return n+1") && observed.contains("return n*2"),
            "{observed}"
        );
        let wrapped = caller.replace("export class", "{ const decode = () => 9;\nclass") + "}\n";
        let reassigned = format!("{helper}const change = (encode = x => x);\n");
        for (code, name, source) in [
            (wrapped.as_str(), "codec.js", helper),
            (
                caller,
                "codec.js",
                "function foo(data) { return data + 1; }\nexport { foo as decode };\n",
            ),
            (caller, "codec.js", reassigned.as_str()),
            (
                &caller.replace("codec.js", "codec.cjs"),
                "codec.cjs",
                "function encode(data) {return 99;}\nmodule.exports={encode:x=>x};\n",
            ),
        ] {
            let out = page(&[("main.js", code), (name, source)], 2000).full();
            assert!(
                !out.contains("data + 1") && !out.contains("return 99"),
                "{out}"
            );
        }
    }

    #[test]
    fn do_not_guess_absolute_imports_or_emitted_javascript() {
        let python="from math import sqrt\nclass Box:\n    def read(self, data): return sqrt(data)\n    def write(self, data): self.data = data\n";
        let math = "def sqrt(data): return data * 2\n";
        assert!(page(&[("main.py", python), ("math.py", math)], 2000)
            .with_calls
            .is_none());
        let caller="import {decode} from './codec.js';\nclass Box {\n read(n:number) {return decode(n); }\n write(n:number) {return n;}\n}\n";
        let js = "export function decode(n) {return n * 2;}\n";
        let ts = "export function decode(n:number) {return n - 2;}\n";
        assert!(page(&[("main.ts", caller), ("codec.ts", ts)], 2000)
            .full()
            .contains("n - 2"));
        assert!(page(
            &[("main.ts", caller), ("codec.ts", ts), ("codec.js", js)],
            2000
        )
        .with_calls
        .is_none());
    }

    #[test]
    fn concrete_go_field_and_package_helpers_require_an_unambiguous_target() {
        let code="package p\ntype Box struct { field Cell }\nfunc (b Box) read() int { return b.field.fetch() }\nfunc (b Box) write(n int) int { return normalize(n) }\n";
        let cell="package p\ntype Cell struct { value int }\nfunc (c Cell) fetch() int { return c.value * 12 }\nfunc normalize(v int) int { return v - 33 }\n";
        let variable = "package p\nvar (\n normalize = func(v int) int { return v - 33 }\n)\nfunc init() { normalize = func(v int) int { return v + 100 } }\n";
        let result = page(&[("main.go", code), ("cell.go", variable)], 2000).full();
        assert!(!result.contains("v - 33"), "{result}");
        let out = page(&[("main.go", code), ("cell.go", cell)], 2000).full();
        assert!(
            out.contains("value * 12") && out.contains("v - 33"),
            "{out}"
        );
        for block in [
            ("other.go", cell),
            (
                "cell.go",
                "package other\nfunc normalize(v int) int { return v - 33 }\n",
            ),
        ] {
            let out = page(&[("main.go", code), ("cell.go", cell), block], 2000).full();
            assert!(
                !out.contains("value * 12") && !out.contains("v - 33"),
                "{out}"
            );
        }
    }

    #[test]
    fn helper_must_fit_the_complete_reply_and_leave_the_ranked_layout_intact() {
        let code="from .codec import normalize\nclass Box:\n    def read(self, x): return normalize(x)\n    def write(self, v): self.v = v\n";
        let helper = format!(
            "def normalize(value):\n{}    return value\n",
            "    value += 12345678\n".repeat(32)
        );
        let files = [("main.py", code), ("codec.py", helper.as_str())];
        let full = page(&files, 2000);
        let cap = tokenizer()
            .unwrap()
            .encode_ordinary(full.with_calls.as_ref().unwrap())
            .len();
        assert!(cap > 256);
        assert_eq!(
            page(&files, cap - 1).full(),
            page(&files[..1], cap - 1).full()
        );
        assert_eq!(page(&files, cap).full(), full.full());
    }
}
