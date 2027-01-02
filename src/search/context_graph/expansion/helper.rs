//! Direct anonymous exports behind a selected default import or AMD parameter.
//! Only the filtered graph inventory can supply a target, even for cached files.
use super::super::{imports::Imports, Coordinate, File, Names};
use crate::language::extensions::{JAVASCRIPT, TYPESCRIPT};
use crate::search::{
    related::commonjs::{named, single, unambiguous},
    search_output::completion::isolated,
    support::{range, text},
};
use std::{
    collections::BTreeSet,
    ops::Range,
    path::{Path, PathBuf},
};
use tree_sitter::Node;

#[derive(Default)]
pub(in crate::search::context_graph) struct Helpers {
    amd: bool,
    body: Option<(Range<usize>, Range<usize>)>,
    paths: Vec<Dependency>,
}

struct Dependency {
    path: PathBuf,
    proof: [usize; 2],
    calls: Vec<usize>,
}

impl Dependency {
    fn visible(&self, caller: &File, shown: &BTreeSet<usize>) -> bool {
        self.proof.iter().all(|&n| caller.visible[n])
            && self
                .calls
                .iter()
                .any(|&n| caller.visible[n] && shown.contains(&n))
    }
}

// Only a single top-level loader call can establish the parameter order.
// Reject holes and spreads, and skip syntax extras such as comments.
fn factory<'t>(root: Node<'t>, src: &str) -> Option<(bool, Option<Node<'t>>, Node<'t>)> {
    let stmt = single(named(root).filter(|n| !n.is_extra()))?;
    let call = stmt.named_child(0)?;
    let loader = text(call.child_by_field_name("function")?, src);
    if stmt.kind() != "expression_statement"
        || call.kind() != "call_expression"
        || !matches!(loader, "define" | "require")
    {
        return None;
    }
    let mut args = named(call.child_by_field_name("arguments")?).filter(|n| !n.is_extra());
    let first = args.next()?;
    let (deps, callback) = if first.kind() == "array" {
        if first
            .children(&mut first.walk())
            .filter(|n| !n.is_extra())
            .skip(1)
            .take_while(|n| n.kind() != "]")
            .enumerate()
            .any(|(i, n)| n.kind() != if i % 2 == 0 { "string" } else { "," })
        {
            return None;
        }
        (Some(first), args.next()?)
    } else {
        (None, first)
    };
    (args.next().is_none() && matches!(callback.kind(), "function_expression" | "arrow_function"))
        .then_some((loader == "define", deps, callback))
}

// A direct default export or the final return of the module factory.
// Neither an unrelated nested function nor a named declaration qualifies.
fn returned(stmt: Node, src: &str) -> Option<(Range<usize>, Range<usize>)> {
    let value = stmt.named_child(0)?;
    let (first, end) = range(stmt);
    if !matches!(value.kind(), "function_expression" | "arrow_function")
        || !isolated(stmt, src)
        || value.child_by_field_name("name").is_some()
        || end - first >= 32
        || stmt.byte_range().len() > 4096
    {
        return None;
    }
    let body = value.child_by_field_name("body")?;
    let result = if body.kind() == "statement_block" {
        named(body).filter(|n| !n.is_extra()).last().filter(|n| {
            n.kind() == "return_statement"
                || n.kind() == "expression_statement"
                    && n.named_child(0).is_some_and(|expr| {
                        matches!(
                            expr.kind(),
                            "assignment_expression" | "augmented_assignment_expression"
                        )
                    })
        })?
    } else {
        body
    };
    let (start, stop) = range(result);
    Some((first - 1..end, start - 1..stop))
}

// Construct a lookup key for the graph inventory, never filesystem authority.
fn dependency(
    caller: &Path,
    src: &str,
    literal: Node,
    id: Node,
    keys: &Names,
) -> Option<Dependency> {
    let local = text(id, src);
    if !keys.contains(local) || id.kind() != "identifier" || literal.byte_range().len() > 512 {
        return None;
    }
    let mut spec = text(literal, src).trim_matches(['\'', '"']);
    if !(spec.starts_with("./") || spec.starts_with("../")) || Path::new(spec).file_stem()? != local
    {
        return None;
    }
    let mut dir = caller.parent()?;
    while let Some(tail) = spec.strip_prefix("../") {
        dir = dir.parent()?;
        spec = tail;
    }
    let path = dir.join(spec.strip_prefix("./").unwrap_or(spec));
    Some(Dependency {
        path,
        proof: [literal.start_position().row, id.start_position().row],
        calls: Vec::new(),
    })
}

impl Helpers {
    pub(in crate::search::context_graph) fn collect(
        root: Node,
        src: &str,
        caller: &Path,
        keys: &Names,
        imports: &Imports,
    ) -> Self {
        let mut out = Self::default();
        let requested = caller
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| keys.contains(s));
        if let Some((define, deps, callback)) = factory(root, src) {
            out.amd = true;
            if requested && define {
                out.body = callback
                    .child_by_field_name("body")
                    .filter(|b| b.kind() == "statement_block")
                    .and_then(|b| named(b).filter(|n| !n.is_extra()).last())
                    .filter(|n| n.kind() == "return_statement")
                    .and_then(|stmt| returned(stmt, src));
            }
            let (Some(deps), Some(params)) = (deps, callback.child_by_field_name("parameters"))
            else {
                return out;
            };
            let items = |node| named(node).filter(|n| !n.is_extra());
            for (literal, param) in items(deps).zip(items(params)).take(32) {
                let id = param.child_by_field_name("pattern").unwrap_or(param);
                let Some(mut dep) = dependency(caller, src, literal, id, keys) else {
                    continue;
                };
                let local = text(id, src);
                // A second binding, write or indirect use is ambiguous.
                if unambiguous(root, src, |n, name| {
                    if n == id || name != local {
                        return true;
                    }
                    if !n.parent().is_some_and(|p| {
                        p.kind() == "call_expression"
                            && p.child_by_field_name("function") == Some(n)
                    }) {
                        return false;
                    }
                    dep.calls.push(n.start_position().row);
                    true
                }) && !dep.calls.is_empty()
                {
                    out.paths.push(dep);
                }
            }
        } else {
            for stmt in named(root) {
                if requested
                    && stmt.kind() == "export_statement"
                    && stmt.child(1).is_some_and(|n| n.kind() == "default")
                {
                    out.body = returned(stmt, src);
                }
                if stmt.kind() != "import_statement" {
                    continue;
                }
                let Some(id) = stmt
                    .named_child(0)
                    .filter(|n| n.kind() == "import_clause")
                    .and_then(|n| n.named_child(0))
                else {
                    continue;
                };
                let Some(literal) = stmt.child_by_field_name("source") else {
                    continue;
                };
                let Some(mut dep) = dependency(caller, src, literal, id, keys) else {
                    continue;
                };
                dep.calls = imports.direct(text(id, src), stmt.start_position().row);
                if !dep.calls.is_empty() {
                    out.paths.push(dep);
                }
            }
        }
        out
    }
}

// The graph walker sorts its inventory. Directory entry points and
// extensionless files can compete with a sibling but are not direct targets.
fn resolve(root: &Path, paths: &[PathBuf], spec: &Path) -> Option<usize> {
    let base = root.join(spec);
    let lookup = |p: &PathBuf| paths.binary_search(p).ok();
    if base.extension().is_some() {
        return lookup(&base);
    }
    if lookup(&base).is_some() {
        return None;
    }
    let index = base.join("index");
    let target = single(
        JAVASCRIPT
            .iter()
            .chain(TYPESCRIPT)
            .flat_map(|ext| [base.with_extension(ext), index.with_extension(ext)])
            .filter_map(|path| lookup(&path)),
    )?;
    (paths[target].parent() == base.parent()).then_some(target)
}

pub(super) struct Request {
    pub(super) index: usize,
    pub(super) snapshot: Option<usize>,
    caller: usize,
    proof: [usize; 2],
}

pub(super) fn requests(
    root: &Path,
    paths: &[PathBuf],
    files: &[File],
    shown: &[BTreeSet<usize>],
    order: &[usize],
) -> Vec<Request> {
    let mut targets = Vec::new();
    let mut seen = BTreeSet::new();
    for &j in order {
        let caller = &files[j];
        for d in &caller.helpers.paths {
            if !d.visible(caller, &shown[j]) {
                continue;
            }
            let Some(index) = resolve(root, paths, &d.path) else {
                continue;
            };
            let Ok(path) = paths[index].strip_prefix(root) else {
                continue;
            };
            if Path::new(&caller.name) == path || !seen.insert((index, caller.helpers.amd)) {
                continue;
            }
            let snapshot = files.iter().position(|f| Path::new(&f.name) == path);
            targets.push(Request {
                index,
                snapshot,
                caller: j,
                proof: d.proof,
            });
        }
    }
    targets.sort_by_key(|t| t.snapshot.map_or(2, |i| usize::from(shown[i].is_empty())));
    targets
}

pub(super) fn rows(
    target: &Request,
    files: &[File],
    shown: &[BTreeSet<usize>],
    i: usize,
) -> Option<Vec<Coordinate>> {
    let file = &files[i];
    let (span, result) = file.helpers.body.as_ref()?;
    let path = Path::new(&file.name);
    let stem = path.file_stem()?.to_str()?;
    let seen = &shown[i];
    let singleton = seen.len() == 1 && seen.first().is_some_and(|n| span.contains(n));
    let cut = seen.range(result.clone()).next().is_some()
        && result
            .clone()
            .any(|n| file.visible[n] && !seen.contains(&n));
    if !(seen.is_empty() || singleton || cut)
        || file.declarations.iter().any(|d| d.name == stem)
        || !file.visible[span.start]
        || !file.visible[result.start]
    {
        return None;
    }
    let j = target.caller;
    if files[j].helpers.amd != file.helpers.amd {
        return None;
    }
    let mut rows: Vec<_> = span
        .clone()
        .filter(|&n| file.visible[n] && !seen.contains(&n))
        .map(|n| (i, n))
        .collect();
    if rows.is_empty() {
        return None;
    }
    for row in target.proof {
        if !shown[j].contains(&row) && !rows.contains(&(j, row)) {
            rows.push((j, row));
        }
    }
    Some(rows)
}

#[cfg(test)]
mod tests {
    use super::super::source;
    use super::*;

    const QUERY: &str = "make route";

    #[test]
    fn only_visible_calls_and_dependency_paths_can_complete_an_export() {
        let keys = QUERY.split_whitespace().map(str::to_owned).collect();
        let analyze = |name: &str, text: &str| {
            source::analyze(
                Path::new(name),
                name.into(),
                text,
                &keys,
                Some(&Default::default()),
            )
            .unwrap()
        };
        let mut files = [
            analyze(
                "entry.js",
                "import make from './make';\nfunction route(x) {\n    return make(x);\n}",
            ),
            analyze(
                "make.js",
                "export default x => {\n    return x &&\n        valid(x);\n};",
            ),
        ];
        let mut rows = [BTreeSet::from([2]), BTreeSet::from([1])];
        let helper = |files: &[File], shown: &[BTreeSet<usize>]| {
            let paths = [PathBuf::from("project/make.js")];
            let targets = requests(Path::new("project"), &paths, files, shown, &[0, 1]);
            super::rows(targets.first()?, files, shown, 1)
        };
        assert_eq!(
            helper(&files, &rows),
            Some(vec![(1, 0), (1, 2), (1, 3), (0, 0)])
        );
        for (i, n) in [(0, 2), (0, 0), (1, 1), (1, 0)] {
            files[i].visible[n] = false;
            assert!(helper(&files, &rows).is_none());
            files[i].visible[n] = true;
        }
        rows[0] = BTreeSet::from([0]);
        assert!(helper(&files, &rows).is_none());
    }
}
