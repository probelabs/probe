//! Show the spelling of a requested binding alongside its use. No target
//! lookup is needed, even when a namespace differs from the module name.
use super::{Coordinate, File, Names};
use crate::search::{
    related::commonjs::named,
    search_output::is_function,
    support::{self, text, Binding},
};
use std::collections::{BTreeMap, BTreeSet};
use tree_sitter::Node;

#[derive(Default)]
pub(super) struct Imports {
    rows: Option<BTreeMap<String, usize>>,
    checks: usize,
    uses: Vec<(usize, usize, Option<String>)>,
}

fn bindings(root: Node, src: &str, keys: &Names) -> BTreeMap<String, usize> {
    let mut rows = BTreeMap::new();
    for stmt in named(root) {
        let row = stmt.start_position().row;
        if row != stmt.end_position().row {
            continue;
        }
        let mut bind = |id: Node| {
            let name = text(id, src);
            if keys.contains(name) {
                rows.insert(name.to_owned(), row);
            }
        };
        if stmt.kind() == "import_from_statement"
            && stmt
                .child_by_field_name("module_name")
                .is_some_and(|m| m.kind() == "relative_import")
        {
            for item in stmt.children_by_field_name("name", &mut stmt.walk()) {
                bind(item.child_by_field_name("alias").unwrap_or(item));
            }
        } else if stmt.kind() == "import_statement"
            && !stmt.child(1).is_some_and(|n| n.kind() == "type")
            && stmt.child_by_field_name("source").is_some_and(|s| {
                let path = text(s, src).trim_matches(['\'', '"']);
                path.starts_with("./") || path.starts_with("../")
            })
        {
            let mut parts: Vec<_> = named(stmt).collect();
            while let Some(n) = parts.pop() {
                match n.kind() {
                    "import_clause" | "named_imports" | "namespace_import" => {
                        parts.extend(named(n))
                    }
                    "import_specifier" if !n.child(0).is_some_and(|t| t.kind() == "type") => {
                        parts.extend(
                            n.child_by_field_name("alias")
                                .or_else(|| n.child_by_field_name("name")),
                        );
                    }
                    "identifier" => bind(n),
                    _ => {}
                }
            }
        }
    }
    if !rows.is_empty() {
        let bindings = support::module_bindings(root, src);
        rows.retain(|name, _| {
            bindings.get(name.as_str()) == Some(&Binding::Import)
                && !support::uncertain_callable(root, src, name)
                && !named(root)
                    .any(|n| support::declaration(n, src).is_some_and(|(id, _)| id == name))
        });
    }
    rows
}

impl Imports {
    pub(super) fn record(&mut self, callee: Node, root: Node, src: &str, keys: &Names) {
        if self.checks >= 16 || callee.start_position().row != callee.end_position().row {
            return;
        }
        let id = match callee.kind() {
            "identifier" => callee,
            "attribute" | "member_expression" => {
                callee.child_by_field_name("object").unwrap_or(callee)
            }
            _ => return,
        };
        let name = text(id, src);
        if id.kind() != "identifier" || !keys.contains(name) {
            return;
        }
        let rows = self.rows.get_or_insert_with(|| bindings(root, src, keys));
        let Some(&row) = rows.get(name) else { return };
        let site = id.start_position().row;
        if row >= site {
            return;
        }
        self.checks += 1;
        // A parameter or a local write can hide the import, including
        // outside the excerpt or in an enclosing callback.
        for scope in std::iter::successors(id.parent(), |n| n.parent()) {
            if is_function(scope.kind())
                && (scope.descendant_count() > 4000
                    || !support::references(scope, src, None).contains_key(&(name, false)))
            {
                return;
            }
        }
        self.uses
            .push((site, row, (id == callee).then(|| name.to_owned())));
    }

    pub(super) fn direct(&self, name: &str, row: usize) -> Vec<usize> {
        self.uses
            .iter()
            .filter_map(|(site, import, bare)| {
                (*import == row && bare.as_deref() == Some(name)).then_some(*site)
            })
            .collect()
    }
}

pub(super) fn missing(files: &[File], selected: &[Coordinate]) -> Vec<Coordinate> {
    let mut extra = BTreeSet::new();
    for (i, f) in files.iter().enumerate() {
        for &(site, row, _) in &f.imports.uses {
            if f.visible[site]
                && f.visible[row]
                && selected.contains(&(i, site))
                && !selected.contains(&(i, row))
            {
                extra.insert((i, row));
            }
        }
    }
    extra.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::super::{source, visible::Shown};
    use super::*;
    use std::path::Path;

    fn file(name: &str, src: &str, query: &str) -> File {
        let keys = query.split_whitespace().map(String::from).collect();
        let prior = Shown::parse(Path::new("."), &[]).unwrap();
        source::analyze(Path::new(name), name.into(), src, &keys, Some(&prior)).unwrap()
    }

    #[test]
    fn only_missing_imports_of_selected_visible_calls() {
        let src = "from . import unused
from .markup import render as render_markup
from . import pretty
def draw():
    render_markup(pretty.traverse())
    render_markup(0)";
        let mut files = [file("entry.py", src, "draw render_markup pretty")];
        assert_eq!(missing(&files, &[(0, 4), (0, 5)]), vec![(0, 1), (0, 2)]);
        assert_eq!(missing(&files, &[(0, 1), (0, 4)]), vec![(0, 2)]);
        assert_eq!(missing(&files, &[(0, 5)]), vec![(0, 1)]);
        assert!(missing(&files, &[(0, 3)]).is_empty());
        files[0].visible[1] = false;
        assert_eq!(missing(&files, &[(0, 4)]), vec![(0, 2)]);
        files[0].visible[4] = false;
        assert!(missing(&files, &[(0, 4)]).is_empty());
    }

    #[test]
    fn only_a_requested_runtime_namespace_can_add_its_import() {
        let src = "import * as p2c from './protocolConverter';\nfunction draw() { p2c.convert(); }";
        for name in ["view.ts", "view.js"] {
            let files = [file(name, src, "draw p2c")];
            assert_eq!(missing(&files, &[(0, 1)]), vec![(0, 0)]);
            assert!(missing(&[file(name, src, "draw convert")], &[(0, 1)]).is_empty());
        }
        for invalid in [
            src.replace("draw()", "draw(p2c)"),
            src.replace("import *", "import type *"),
        ] {
            assert!(missing(&[file("view.ts", &invalid, "draw p2c")], &[(0, 1)]).is_empty());
        }
    }

    #[test]
    fn omit_shadowed_external_multiline_and_uncalled_bindings() {
        for src in [
            "from . import pretty\ndef draw(pretty):\n    pretty.traverse()",
            "from . import pretty\ndef draw():\n    pretty = other\n    pretty.traverse()",
            "from . import pretty\nfrom .other import pretty\ndef draw():\n    pretty.traverse()",
            "from . import pretty\nif )\ndef draw():\n    pretty.traverse()",
            "from third_party import pretty\ndef draw():\n    pretty.traverse()",
            "from . import (\n    pretty,\n)\ndef draw():\n    pretty.traverse()",
            "from . import pretty\ndef draw():\n    emit(pretty)",
        ] {
            let files = [file("entry.py", src, "draw pretty")];
            assert!(
                missing(&files, &[(0, src.lines().count() - 1)]).is_empty(),
                "{src}"
            );
        }
    }
}
