//! Small, corroborated cross-file calls from the two displayed operations.
//! A helper's name appearing in two files is insufficient for a link.
use super::{source, tokenizer, Coordinate, File, Names};
use crate::{
    language::{factory::get_language_impl, get_or_parse_tree_pooled},
    search::{definitions, related, support},
};
use anyhow::Result;
use std::{
    collections::{BTreeMap, HashSet},
    fmt::Write,
    path::{Path, PathBuf},
};
use tree_sitter::Tree;

struct Caller {
    path: PathBuf,
    text: String,
    tree: Tree,
    span: (usize, usize),
    calls: Vec<Call>,
}
struct Call {
    name: String,
    row: usize,
    args: Vec<String>,
}

impl Call {
    fn parallel(&self, other: &Self) -> bool {
        self.name == other.name
            && self.row.abs_diff(other.row) == 1
            && self.args.len() > 1
            && self.args.first() != other.args.first()
            && self.args[1..] == other.args[1..]
    }
}

fn caller(root: &Path, files: &[File], selected: &[Coordinate], name: &str) -> Option<Caller> {
    let mut defs = files.iter().enumerate().flat_map(|(i, file)| {
        file.declarations
            .iter()
            .filter(move |d| d.function && d.name == name && selected.contains(&(i, d.start)))
            .map(move |d| (i, d))
    });
    let (i, d) = defs.next()?;
    if defs.next().is_some() {
        return None;
    }
    let file = &files[i];
    let path = root.join(&file.name);
    let txt = source::read(&path)?;
    if !txt.lines().eq(file.lines.iter().map(String::as_str)) {
        return None;
    }
    let tree = get_or_parse_tree_pooled(path.to_str()?, &txt, path.extension()?.to_str()?).ok()?;
    let span = (d.start + 1, d.end);
    let focus = support::focus_node(tree.root_node(), span)?;
    if focus.has_error() || focus.descendant_count() > 4000 {
        return None;
    }
    let rows: HashSet<_> = selected
        .iter()
        .filter(|(fi, _)| *fi == i)
        .map(|(_, n)| *n)
        .collect();
    let mut calls = Vec::new();
    let mut counts = BTreeMap::new();
    let refs =
        support::visit_references(focus, &txt, Some(&rows), |(id, member), node, invoked| {
            *counts.entry(node.start_position().row).or_insert(0usize) += 1;
            if !invoked || member {
                return;
            }
            // A qualified outer call may be absent from the bare-call
            // visitor. Reject nested arguments by syntax, including those.
            if std::iter::successors(node.parent().and_then(|call| call.parent()), |n| n.parent())
                .take_while(|n| *n != focus)
                .any(|n| matches!(n.kind(), "call" | "call_expression" | "method_invocation"))
            {
                return;
            }
            let Some(arg) = node
                .parent()
                .and_then(|c| c.child_by_field_name("arguments"))
            else {
                return;
            };
            let row = node.start_position().row;
            if arg.named_child_count() > 0
                && arg
                    .named_children(&mut arg.walk())
                    .all(|n| n.kind() == "identifier" || n.kind() == "selector_expression")
                && arg.end_position().row == row
                && arg.byte_range().len() <= 256
            {
                calls.push(Call {
                    name: id.to_owned(),
                    row,
                    args: arg
                        .named_children(&mut arg.walk())
                        .map(|n| support::text(n, &txt).to_owned())
                        .collect(),
                });
            }
        });
    // The resolver reports sites by line. Never transfer a verified binding
    // to another call on the same line, including nested invocations.
    calls.retain(|c| counts[&c.row] == 1 && refs.get(&(c.name.as_str(), false)) == Some(&true));
    (calls.len() <= 64).then_some(Caller {
        path,
        text: txt,
        tree,
        span,
        calls,
    })
}

pub(super) fn append(
    root: &Path,
    paths: &[PathBuf],
    files: &[File],
    keys: &Names,
    selected: &[Coordinate],
    text: &mut String,
    cap: usize,
) -> Result<()> {
    let query: Vec<_> = keys.iter().cloned().collect();
    if query.len() != 2 {
        return Ok(());
    }
    let Some(callers) = query
        .iter()
        .map(|q| caller(root, files, selected, q))
        .collect::<Option<Vec<_>>>()
    else {
        return Ok(());
    };
    let mut hits = Vec::new();
    let mut allowed = None;
    for (index, c) in callers.iter().enumerate() {
        let other = &callers[1 - index];
        let sites: HashSet<_> = c
            .calls
            .iter()
            .filter(|a| {
                other.calls.iter().any(|b| a.name == b.name)
                    || c.calls.iter().any(|b| {
                        a.row != b.row && ((a.name != b.name && a.args == b.args) || a.parallel(b))
                    })
            })
            .map(|a| a.row)
            .collect();
        if sites.is_empty() {
            continue;
        }
        // Bare Go functions can only resolve inside the caller's package.
        // Keep all siblings for ambiguity checks, even those without hits.
        let allowed = allowed.get_or_insert_with(|| {
            let go_only = callers
                .iter()
                .all(|c| c.path.extension().is_some_and(|ext| ext == "go"));
            paths
                .iter()
                .filter(|p| {
                    !go_only
                        || (p.extension().is_some_and(|ext| ext == "go")
                            && callers.iter().any(|c| p.parent() == c.path.parent()))
                })
                .cloned()
                .collect::<HashSet<_>>()
        });
        let Some(focus) = support::focus_node(c.tree.root_node(), c.span) else {
            continue;
        };
        for hit in related::flow_delegates(&c.path, &c.text, focus, sites.clone(), allowed, &query)
        {
            let Some(site) = hit
                .call_site
                .as_ref()
                .filter(|s| Path::new(&s.file) == c.path)
            else {
                continue;
            };
            let Some(call) = c
                .calls
                .iter()
                .find(|a| a.row + 1 == site.line && sites.contains(&a.row))
            else {
                continue;
            };
            let path = Path::new(&hit.file);
            if !allowed.contains(path)
                || !definitions::safe_target(path)
                || !matches!(
                    hit.node_type.as_str(),
                    "function_declaration"
                        | "function_definition"
                        | "function_item"
                        | "generator_function_declaration"
                        | "variable_declarator"
                )
                || hit.lines.0 == 0
                || hit.lines.1 < hit.lines.0
                || hit.lines.1 - hit.lines.0 >= 36
            {
                continue;
            }
            let Some(rel) = path.strip_prefix(root).ok().and_then(Path::to_str) else {
                continue;
            };
            if files.iter().any(|f| f.name == rel)
                || rel.trim() != rel
                || rel.chars().any(char::is_control)
            {
                continue;
            }
            hits.push((index, call, rel.to_owned(), hit));
        }
    }
    // Confirm both ends. Require the same helper from both operations,
    // two operations on the same arguments from a single module, or a
    // transformation applied to adjacent inputs with shared parameters.
    let mut targets = BTreeMap::new();
    for (index, call, file, hit) in &hits {
        let same = &callers[*index].calls;
        let linked = hits.iter().any(|(other, b, path, target)| {
            if path != file {
                return false;
            }
            if other != index {
                return target.lines == hit.lines;
            }
            target.lines != hit.lines
                && same.iter().any(|a| {
                    a.name == call.name
                        && same
                            .iter()
                            .any(|alt| alt.name == b.name && a.args == alt.args && a.row != alt.row)
                })
        });
        let parallel = same
            .iter()
            .any(|a| a.name == call.name && same.iter().any(|b| a.parallel(b)));
        if linked || parallel {
            targets.insert((file, hit.lines), hit);
        }
    }
    if targets.len() > 2 {
        return Ok(());
    }
    let mut extra = String::new();
    for ((name, (lo, hi)), hit) in targets {
        let path = root.join(name);
        let Some(src) = source::read(&path) else {
            return Ok(());
        };
        let Some(file) = source::analyze(&path, name.to_string(), &src, &Names::new(), None) else {
            return Ok(());
        };
        let Some(lines) = file.lines.get(lo - 1..hi) else {
            return Ok(());
        };
        // Only immutable, top-level arrow/function bindings qualify.
        if hit.node_type == "variable_declarator"
            && !file
                .declarations
                .iter()
                .any(|d| d.function && d.top_level && d.start + 1 == lo && d.end == hi)
        {
            return Ok(());
        }
        if !file.visible[lo - 1]
            || lines.join("\n").trim() != hit.code.trim()
            || lines.iter().any(|s| s.len() > 512)
        {
            return Ok(());
        }
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let Some(lang) = get_language_impl(ext) else {
            return Ok(());
        };
        let Some(full_name) = path.to_str() else {
            return Ok(());
        };
        let Ok(tree) = get_or_parse_tree_pooled(full_name, &src, ext) else {
            return Ok(());
        };
        if tree.root_node().has_error()
            || !definitions::test_free(&tree, &src, lang.as_ref(), (lo, hi))
        {
            return Ok(());
        }
        writeln!(extra, "File: {name}")?;
        let mut next = 0;
        for (offset, line) in lines
            .iter()
            .enumerate()
            .filter(|(i, _)| file.visible[lo - 1 + i])
        {
            if lines[next..offset].iter().any(|s| !s.trim().is_empty()) {
                extra.push_str("...\n");
            }
            writeln!(extra, "{} {line}", lo + offset)?;
            next = offset + 1;
        }
    }
    if !extra.is_empty() && extra.len() <= 8192 && extra.lines().count() <= 48 {
        let n = text.len();
        text.push_str(&extra);
        if text.len() > cap && tokenizer()?.count(text) > cap {
            text.truncate(n);
        }
    }
    Ok(())
}
