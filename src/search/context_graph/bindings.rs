//! Same-file dependencies for explicit related reads. A candidate survives only
//! if every other occurrence of its name is an unambiguous read.
use std::{collections::BTreeMap, path::Path};
use tree_sitter::Node;

fn declaration<'t>(stmt: Node<'t>, item: Node<'t>, src: &str) -> Option<Node<'t>> {
    if item.byte_range().len() > 1024 || item.end_position().row - item.start_position().row >= 12 {
        return None;
    }
    let (span, name) = match (stmt.kind(), item.kind()) {
        ("const_declaration", "const_spec") => {
            let value = item.child_by_field_name("value")?;
            let names = item
                .children_by_field_name("name", &mut item.walk())
                .count();
            if names != 1
                || value.named_child_count() != 1
                || super::source::words(&src[value.byte_range()]).any(|s| s == "iota")
            {
                return None;
            }
            // Take just the explicit spec in a grouped declaration.
            let grouped = stmt.child(1).is_some_and(|n| n.kind() == "(");
            (
                if grouped { item } else { stmt },
                item.child_by_field_name("name")?,
            )
        }
        ("expression_statement", "assignment") => {
            let table = item.child_by_field_name("right")?;
            if !matches!(table.kind(), "dictionary" | "list" | "tuple" | "set") {
                return None;
            }
            // Keep small literal containers and dispatch tables whose
            // values are names. Do not expand computed entries or calls.
            let mut pending: Vec<_> = table.named_children(&mut table.walk()).collect();
            while let Some(n) = pending.pop() {
                match n.kind() {
                    "identifier" if table.kind() == "dictionary" => {}
                    "attribute" if table.kind() == "dictionary" => {
                        pending.extend(n.named_children(&mut n.walk()))
                    }
                    "comment" | "integer" | "float" | "true" | "false" | "none"
                    | "string_start" | "string_content" | "string_end" => {}
                    "pair" | "tuple" | "string" | "unary_operator" => {
                        pending.extend(n.named_children(&mut n.walk()))
                    }
                    _ => return None,
                }
            }
            (item, item.child_by_field_name("left")?)
        }
        _ => return None,
    };
    let start = span.start_position();
    if name.kind() != "identifier"
        || name.byte_range().len() > 128
        || &src[name.byte_range()] == "_"
        || start.row != item.start_position().row
        || start.column > 128
        || !src[span.start_byte() - start.column..span.start_byte()]
            .trim()
            .is_empty()
    {
        return None;
    }
    let tail = src[span.end_byte()..].split('\n').next()?.trim();
    let comment = if item.kind() == "assignment" {
        "#"
    } else {
        "//"
    };
    (tail.is_empty() || tail.starts_with(comment)).then_some(name)
}

pub(super) fn read(id: Node, py: bool, src: &str) -> bool {
    let Some(p) = id.parent() else { return false };
    if !py {
        return match p.kind() {
            "binary_expression"
            | "unary_expression"
            | "argument_list"
            | "index_expression"
            | "slice_expression"
            | "parenthesized_expression" => true,
            "expression_list" => p.parent().is_some_and(|g| {
                g.kind() == "return_statement"
                    || g.child_by_field_name("right") == Some(p)
                    || g.child_by_field_name("value") == Some(p)
            }),
            _ => false,
        };
    }
    match p.kind() {
        "for_statement" | "for_in_clause" => p.child_by_field_name("right") == Some(id),
        "comparison_operator" => id
            .prev_sibling()
            .is_some_and(|n| matches!(n.kind(), "in" | "not in")),
        "attribute" if p.child_by_field_name("object") == Some(id) => {
            p.child_by_field_name("attribute").is_some_and(|a| {
                matches!(&src[a.byte_range()], "get" | "items" | "keys" | "values")
            }) && p.parent().is_some_and(|call| {
                call.kind() == "call" && call.child_by_field_name("function") == Some(p)
            })
        }
        "subscript" if p.child_by_field_name("value") == Some(id) => {
            // Exclude stores, deletes, destructuring and augmented assignments.
            p.parent().is_some_and(|g| {
                matches!(
                    g.kind(),
                    "return_statement"
                        | "argument_list"
                        | "comparison_operator"
                        | "binary_operator"
                        | "boolean_operator"
                        | "unary_operator"
                ) || g.kind() == "attribute"
                    && g.child_by_field_name("object") == Some(p)
                    && g.parent().is_some_and(|c| {
                        c.kind() == "call" && c.child_by_field_name("function") == Some(g)
                    })
                    || g.kind() == "assignment" && g.child_by_field_name("right") == Some(p)
            })
        }
        _ => false,
    }
}

/// Zero-based (read row, declaration row). Filter by exact shown rows in rank.
pub(super) fn collect(path: &Path, root: Node, src: &str) -> Vec<(usize, usize)> {
    let py = root.kind() == "module";
    if !matches!(
        (path.extension().and_then(|e| e.to_str()), root.kind()),
        (Some("py"), "module") | (Some("go"), "source_file")
    ) || root.has_error()
        || root.descendant_count() > 40_000
        || crate::language::is_test_file(path)
    {
        return vec![];
    }
    let mut names = BTreeMap::new();
    for stmt in root.named_children(&mut root.walk()) {
        if !matches!(stmt.kind(), "expression_statement" | "const_declaration") {
            continue;
        }
        for item in stmt.named_children(&mut stmt.walk()) {
            if let Some(name) = declaration(stmt, item, src) {
                names.insert(&src[name.byte_range()], (name, item.start_position().row));
            }
        }
    }
    if names.is_empty() || names.len() > 64 {
        return vec![];
    }
    let mut sites = vec![];
    let mut pending = vec![root];
    while let Some(n) = pending.pop() {
        if n.kind() == "wildcard_import" {
            return vec![];
        }
        pending.extend(n.named_children(&mut n.walk()));
        if !matches!(
            n.kind(),
            "identifier" | "package_identifier" | "type_identifier"
        ) {
            continue;
        }
        let word = &src[n.byte_range()];
        let Some(&(name, target)) = names.get(word) else {
            continue;
        };
        if n == name {
            continue;
        }
        if n.kind() == "identifier" && read(n, py, src) {
            sites.push((word, n.start_position().row, target));
            if sites.len() > 256 {
                return vec![];
            }
        } else {
            // Even a later local assignment can shadow an earlier Python read.
            names.remove(word);
        }
    }
    sites
        .into_iter()
        .rev()
        .filter_map(|(word, row, target)| names.contains_key(word).then_some((row, target)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edges(file: &str, src: &str) -> Vec<(usize, usize)> {
        let path = Path::new(file);
        let ext = path.extension().unwrap().to_str().unwrap();
        let tree = crate::language::get_or_parse_tree_pooled(file, src, ext).unwrap();
        assert!(!tree.root_node().has_error(), "{src}");
        collect(path, tree.root_node(), src)
    }

    #[test]
    fn go_reads_only_explicit_constants() {
        let src = "package p\nconst (\n width = 2\n other = 99\n)\nconst padding int = 3\nfunc size(n int) int { return width*n + padding }\n";
        assert_eq!(edges("size.go", src), [(6, 2), (6, 5)]);
        assert!(edges("size_test.go", src).is_empty());
        for decl in [
            "var step = 1",
            "const step, extra = 2, 3",
            "const step = iota",
            "const step = 1; var extra = 2",
            "const step = 2\nfunc other(step int) {}",
        ] {
            let src = format!("package p\n{decl}\nfunc size() int {{ return step }}\n");
            assert!(edges("size.go", &src).is_empty(), "{src}");
        }
    }

    #[test]
    fn python_table_reads_require_a_stable_name() {
        let src = "rates = {\n 'x': 3,\n 'y': 7,\n}\ndef lookup(k):\n    if k in rates:\n        return rates[k]\n    return rates.get('x')\n";
        assert_eq!(edges("rates.py", src), [(5, 0), (6, 0), (7, 0)]);
        assert!(edges("test_rates.py", src).is_empty());
        for stmt in [
            "rates = {}",
            "del rates['x']",
            "rates['x'] += 1",
            "rates.update({})",
            "alias = rates",
            "def f(rates): pass",
            "from m import x as rates",
            "from m import *",
            "def f():\n    rates = {}",
        ] {
            assert!(
                edges("rates.py", &format!("{src}{stmt}\n")).is_empty(),
                "{stmt}"
            );
        }
    }

    #[test]
    fn indexed_dispatch_tables_keep_named_values() {
        let src="registry = {Mode.JSON: json_codec, Mode.XML: xml_codec}\ndef convert(mode, value):\n    return registry[mode].encode(value)\n";
        assert_eq!(edges("registry.py", src), [(2, 0)]);
        assert!(edges("registry.py", &src.replace("xml_codec", "get_codec()")).is_empty());
    }

    #[test]
    fn no_edges_for_adjacent_statements_or_nonliteral_tables() {
        for stmt in [
            "steps = (1, 2); detail = 1",
            "detail = 1; steps = (1, 2)",
            "steps = [compute()]",
            "steps = [[1]]",
        ] {
            let src = format!("{stmt}\ndef run():\n    for step in steps:\n        yield step\n");
            assert!(edges("steps.py", &src).is_empty(), "{stmt}");
        }
        let src = "steps = (2, 3)\ndef run():\n    for step in steps:\n        yield step\n";
        assert_eq!(edges("steps.py", src), [(2, 0)]);
    }
}
