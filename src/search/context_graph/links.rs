//! Recover small implementations behind visible indirection. These are
//! candidate sources for explicit exploration, never proof of dispatch.
use super::{tokenizer, Coordinate, File, Names};
use crate::search::{
    related::commonjs::single,
    support::{self, text, unwrap_declaration},
};
use anyhow::Result;
use std::path::Path;
use tree_sitter::Node;

pub(super) struct Link {
    row: usize,
    target: String,
    // A direct relative import and a call through its local namespace.
    // Otherwise the visible row binds a local alias.
    module: Option<(String, usize)>,
}

// Avoid looking up files named by arbitrary expressions. Only a top-level
// relative import of a simple sibling module can name another file.
fn import(root: Node, src: &str, name: &str) -> Option<usize> {
    let stmt = single(root.named_children(&mut root.walk()).filter(|&s| {
        if s.start_position().row != s.end_position().row {
            return false;
        }
        match s.kind() {
            "import_from_statement" => {
                s.child_by_field_name("module_name")
                    .is_some_and(|m| text(m, src) == ".")
                    && s.children_by_field_name("name", &mut s.walk())
                        .any(|id| text(id, src) == name)
            }
            "import_statement" => {
                let Some(path) = s.child_by_field_name("source") else {
                    return false;
                };
                let Some(ns) = s.named_child(0).and_then(|c| c.named_child(0)) else {
                    return false;
                };
                !s.child(1).is_some_and(|n| n.kind() == "type")
                    && ns.kind() == "namespace_import"
                    && ns.named_child(0).is_some_and(|id| text(id, src) == name)
                    && text(path, src).trim_matches(['"', '\'']).strip_prefix("./") == Some(name)
            }
            _ => false,
        }
    }))?;
    (support::module_bindings(root, src).get(name) == Some(&support::Binding::Import))
        .then(|| stmt.start_position().row)
}

pub(super) fn qualified(node: Node, root: Node, src: &str, keys: &Names) -> Option<Link> {
    let obj = node.child_by_field_name("object")?;
    let prop = node
        .child_by_field_name("attribute")
        .or_else(|| node.child_by_field_name("property"))?;
    let row = obj.start_position().row;
    let name = text(obj, src);
    let target = text(prop, src);
    if obj.kind() != "identifier"
        || row != prop.end_position().row
        || !keys.contains(name)
        || name == target
        || !keys.contains(target)
    {
        return None;
    }
    let line = import(root, src, name)?;
    if line >= row {
        return None;
    }
    // A local parameter or assignment can hide the module name.
    for parent in std::iter::successors(node.parent(), |n| n.parent()) {
        if crate::search::search_output::is_function(parent.kind())
            && (parent.descendant_count() > 4000
                || !support::references(parent, src, None).contains_key(&(name, false)))
        {
            return None;
        }
        if parent
            .child_by_field_name("parameters")
            .or_else(|| parent.child_by_field_name("parameter"))
            .is_some_and(|params| super::source::words(text(params, src)).any(|s| s == name))
        {
            return None;
        }
    }
    Some(Link {
        row,
        target: target.to_owned(),
        module: Some((name.to_owned(), line)),
    })
}

pub(super) fn alias(node: Node, root: Node, src: &str, keys: &Names) -> Option<Link> {
    let row = node.start_position().row;
    let (id, value) = match node.kind() {
        "variable_declarator" if node.parent()?.child(0)?.kind() == "const" => (
            node.child_by_field_name("name")?,
            node.child_by_field_name("value")?,
        ),
        "assignment" if root.kind() == "module" => (
            node.child_by_field_name("left")?,
            node.child_by_field_name("right")?,
        ),
        _ => return None,
    };
    let name = text(id, src);
    let target = text(value, src);
    if !keys.contains(name)
        || keys.contains(target)
        || id.kind() != "identifier"
        || value.kind() != "identifier"
        || row != node.end_position().row
        || target.len() > 128
    {
        return None;
    }
    let stmt = std::iter::successors(Some(node), |n| n.parent())
        .take(4)
        .find(|n| n.parent() == Some(root))?;
    if unwrap_declaration(stmt) != node || support::conditional_name(root, src, &[name, target]) {
        return None;
    }
    let mut writes = 0;
    support::visit_module_bindings(root, src, |id, _| {
        writes += usize::from(id == name || id == target)
    });
    if writes != 1 {
        return None;
    }
    let decl = single(
        root.named_children(&mut root.walk())
            .map(unwrap_declaration)
            .filter(|n| {
                n.child_by_field_name("name")
                    .is_some_and(|id| text(id, src) == target)
            }),
    )?;
    if !matches!(decl.kind(), "function_definition" | "function_declaration")
        || decl.descendant_count() > 1500
        || root.kind() == "module" && decl.end_byte() > node.start_byte()
    {
        return None;
    }
    // Do not follow a mere spelling match, member call or local parameter.
    let refs = support::references(decl, src, None);
    keys.iter()
        .any(|k| k != name && refs.get(&(k.as_str(), false)) == Some(&true))
        .then(|| Link {
            row,
            target: target.to_owned(),
            module: None,
        })
}

fn extra(
    files: &[File],
    i: usize,
    link: &Link,
    selected: &[Coordinate],
) -> Option<Vec<Coordinate>> {
    let f = &files[i];
    let mut rows = Vec::new();
    let dest = if let Some((module, line)) = &link.module {
        if !f.visible[*line] || f.declarations.iter().any(|d| d.name == *module) {
            return None;
        }
        if !selected.contains(&(i, *line)) {
            rows.push((i, *line));
        }
        let path = Path::new(&f.name);
        let sibling = path
            .with_file_name(module)
            .with_extension(path.extension()?);
        files
            .iter()
            .position(|f| Path::new(&f.name) == sibling)
            .filter(|&dest| dest != i)?
    } else {
        i
    };
    let other = &files[dest];
    // A class method in the sibling module does not compete with a
    // module-level function. Retain competing assignments and aliases.
    let d = single(
        other
            .declarations
            .iter()
            .filter(|d| d.name == link.target && (!d.function || d.top_level)),
    )?;
    if !d.function
        || !d.top_level
        || !other.visible[d.start]
        || link.module.is_some() && !(d.implementation && d.module_export)
    {
        return None;
    }
    // If both endpoints are already on screen the relative import is
    // the entire missing link. Never reprint a compacted function.
    if selected.contains(&(dest, d.start)) {
        return (!rows.is_empty()).then_some(rows);
    }
    if d.end - d.scope_start > 64 {
        return None;
    }
    rows.extend(
        (d.scope_start..d.end)
            .filter(|&r| other.visible[r])
            .map(|r| (dest, r)),
    );
    (rows.len() <= 32 && !rows.iter().any(|c| selected.contains(c))).then_some(rows)
}

// Add at most one section. Roll it back as a unit, including all headings
// and gap markers, if it would displace any part of the ranked reply.
pub(super) fn append(
    files: &[File],
    selected: &[Coordinate],
    text: &mut String,
    cap: usize,
) -> Result<()> {
    let rows = files.iter().enumerate().find_map(|(i, f)| {
        f.links
            .iter()
            .filter(|l| selected.contains(&(i, l.row)))
            .find_map(|l| extra(files, i, l, selected))
    });
    let Some(rows) = rows else {
        return Ok(());
    };
    let old = text.len();
    let mut prev = None;
    for row in rows {
        super::write_row(text, files, row, &mut prev);
    }
    if text.len() - old > 4096 || text.len() > cap && tokenizer()?.count(text) > cap {
        text.truncate(old);
    }
    Ok(())
}
