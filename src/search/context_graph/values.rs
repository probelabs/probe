//! Small local definitions for operands visible in an outline. Never resolve a
//! name across a file boundary or infer a binding from its spelling alone.
use super::source::{words, File};
use crate::search::{search_output::completion::isolated, support::text};
use std::collections::{BTreeMap, HashSet};
use tree_sitter::Node;

fn definition<'t>(n: Node<'t>, src: &str) -> Option<(Node<'t>, Node<'t>, Node<'t>, bool)> {
    let (stmt, name, value) = match n.kind() {
        "variable_declarator" => {
            let decl = n.parent()?;
            if !matches!(decl.kind(), "lexical_declaration" | "variable_declaration")
                || decl.named_child_count() != 1
            {
                return None;
            }
            (
                decl,
                n.child_by_field_name("name")?,
                n.child_by_field_name("value")?,
            )
        }
        "const_item" => (
            n,
            n.child_by_field_name("name")?,
            n.child_by_field_name("value")?,
        ),
        "assignment" if n.parent()?.kind() == "expression_statement" => (
            n.parent()?,
            n.child_by_field_name("left")?,
            n.child_by_field_name("right")?,
        ),
        "var_spec" | "const_spec" => {
            let values = n.child_by_field_name("value")?;
            if values.named_child_count() != 1
                || n.children_by_field_name("name", &mut n.walk()).count() != 1
            {
                return None;
            }
            let decl = n.parent()?;
            let group =
                decl.kind() == "var_spec_list" || decl.child(1).is_some_and(|t| t.kind() == "(");
            let val = values.named_child(0)?;
            if text(val, src).contains("iota") {
                return None;
            }
            (
                if group { n } else { decl },
                n.child_by_field_name("name")?,
                val,
            )
        }
        _ => return None,
    };
    if name.kind() != "identifier"
        || text(name, src) == "_"
        || name.byte_range().len() > 128
        || stmt.byte_range().len() > 600
        || stmt.end_position().row - stmt.start_position().row >= 12
    {
        return None;
    }
    let mut scope = stmt.parent()?;
    while matches!(
        scope.kind(),
        "var_spec_list" | "var_declaration" | "const_declaration" | "export_statement"
    ) {
        scope = scope.parent()?;
    }
    if !matches!(
        scope.kind(),
        "program" | "module" | "source_file" | "statement_block"
    ) {
        return None;
    }
    if matches!(
        value.kind(),
        "arrow_function" | "function_expression" | "lambda" | "func_literal" | "closure_expression"
    ) {
        if n.kind() == "variable_declarator" && !stmt.child(0).is_some_and(|t| t.kind() == "const")
        {
            return None;
        }
        return Some((stmt, name, scope, true));
    }
    // Expanding a string whose only content is its own name adds no information.
    if matches!(
        value.kind(),
        "string" | "string_literal" | "interpreted_string_literal"
    ) && text(value, src).trim_matches(['\'', '"']) == text(name, src)
    {
        return None;
    }
    if !matches!(
        value.kind(),
        "array"
            | "object"
            | "dictionary"
            | "tuple"
            | "list"
            | "set"
            | "number"
            | "integer"
            | "integer_literal"
            | "int_literal"
            | "float_literal"
            | "string"
            | "string_literal"
            | "interpreted_string_literal"
            | "rune_literal"
            | "raw_string_literal"
            | "char_literal"
            | "regex"
            | "composite_literal"
            | "binary_expression"
            | "unary_expression"
            | "array_expression"
            | "true"
            | "false"
    ) {
        return None;
    }
    let mut pending = vec![value];
    while let Some(item) = pending.pop() {
        if matches!(
            item.kind(),
            "function_expression"
                | "function"
                | "arrow_function"
                | "method_definition"
                | "call"
                | "call_expression"
                | "func_literal"
                | "lambda"
                | "interpolation"
                | "assignment_expression"
                | "new_expression"
        ) {
            return None;
        }
        pending.extend(item.named_children(&mut item.walk()));
    }
    Some((stmt, name, scope, false))
}

fn read(n: Node, src: &str) -> bool {
    let Some(p) = n.parent() else {
        return false;
    };
    match p.kind() {
        "subscript" | "attribute" => super::bindings::read(n, true, src),
        // Only inspect a JS member as a regex test. A general member access
        // can be a store or a method that mutates the original value.
        "member_expression" => {
            p.child_by_field_name("object") == Some(n)
                && p.child_by_field_name("property")
                    .is_some_and(|key| text(key, src) == "test")
                && p.parent().is_some_and(|q| {
                    q.kind() == "call_expression" && q.child_by_field_name("function") == Some(p)
                })
        }
        "binary_expression"
        | "binary_operator"
        | "comparison_operator"
        | "unary_expression"
        | "unary_operator"
        | "argument_list"
        | "arguments"
        | "return_statement"
        | "parenthesized_expression" => true,
        "for_statement" | "for_in_clause" => p.child_by_field_name("right") == Some(n),
        "expression_list" => p.parent().is_some_and(|g| {
            g.kind() == "return_statement"
                || g.child_by_field_name("right") == Some(p)
                || g.child_by_field_name("value") == Some(p)
        }),
        _ => false,
    }
}

// Move the existing analysis through ranking and evaluate only if output
// space remains. No file reads or second parse are needed.
impl File {
    pub(in crate::search) fn operands(
        &self,
        src: &str,
        visible: &HashSet<usize>,
        printed: &HashSet<usize>,
        selected: &[usize],
        short: bool,
    ) -> Vec<Vec<usize>> {
        let f = self;
        let Some(tree) = &f.opening_tree else {
            return vec![];
        };
        // This is only a prefilter. Validate actual reads and all uses below.
        let words: HashSet<&str> = visible
            .iter()
            .chain(selected)
            .filter_map(|n| f.lines.get(n.checked_sub(1)?))
            .flat_map(|s| words(s))
            .filter(|w| w.len() <= 128)
            .collect();
        if words.is_empty() || words.len() > 1024 {
            return vec![];
        }
        let root = tree.root_node();
        let mut defs = BTreeMap::new();
        let mut refs = BTreeMap::<_, Vec<_>>::new();
        let mut stack = vec![root];
        while let Some(n) = stack.pop() {
            match n.kind() {
                "wildcard_import" | "with_statement" => return vec![],
                "identifier"
                | "shorthand_property_identifier_pattern"
                | "package_identifier"
                | "type_identifier" => {
                    let word = text(n, src);
                    if words.contains(word) {
                        refs.entry(word).or_default().push(n);
                    }
                }
                "variable_declarator" | "const_item" | "assignment" | "var_spec" | "const_spec" => {
                    if let Some((stmt, name, scope, callable)) = definition(n, src) {
                        let word = text(name, src);
                        if words.contains(word)
                            && isolated(stmt, src)
                            && crate::search::related::unconditional(
                                std::path::Path::new(&f.name),
                                stmt,
                                src,
                            )
                        {
                            defs.insert(word, (stmt, name, scope, callable));
                        }
                    }
                }
                _ => {}
            }
            stack.extend(n.named_children(&mut n.walk()));
        }
        let mut literals = vec![];
        let mut functions = vec![];
        for (word, (stmt, name, scope, callable)) in defs {
            let mut active = false;
            let Some(ids) = refs.get(word) else {
                continue;
            };
            if ids.len() > 64
                || !ids.iter().all(|&id| {
                    if id == name {
                        return true;
                    }
                    if id.kind() != "identifier" || !scope.byte_range().contains(&id.start_byte()) {
                        return false;
                    }
                    let Some(p) = id.parent() else {
                        return false;
                    };
                    let invoke = matches!(p.kind(), "call" | "call_expression")
                        && p.child_by_field_name("function") == Some(id);
                    if !(read(id, src) || callable && invoke) {
                        return false;
                    }
                    let row = id.start_position().row + 1;
                    active |= if callable {
                        (invoke || matches!(p.kind(), "argument_list" | "arguments"))
                            && (visible.contains(&row) || short && selected.contains(&row))
                    } else {
                        visible.contains(&row)
                    };
                    true
                })
                || !active
            {
                continue;
            }
            let span = stmt.start_position().row..=stmt.end_position().row;
            if span.clone().any(|n| {
                (!f.visible[n]
                    && !f.lines[n].trim().is_empty()
                    && !f.lines[n].trim_start().starts_with("//"))
                    || printed.contains(&(n + 1))
                    || visible.contains(&(n + 1))
                    || selected.contains(&(n + 1))
            }) {
                continue;
            }
            let rows = span
                .filter(|&n| f.visible[n])
                .map(|n| n + 1)
                .collect::<Vec<_>>();
            if callable {
                functions.push(rows);
            } else {
                literals.push(rows);
            }
        }
        // Keep small groups together and avoid picking an arbitrary sibling
        // when many callbacks or a family of constants compete.
        if functions.len() > 2 {
            functions.clear();
        }
        if literals.len() <= 4 {
            functions.extend(literals);
        }
        functions
    }
}

#[cfg(test)]
mod tests {
    use crate::search::context_graph::source::{analyze, Names};
    use std::path::Path;

    fn expand(name: &str, src: &str, seen: &[usize], planned: &[usize]) -> Vec<usize> {
        let file = analyze(
            Path::new(name),
            name.into(),
            src,
            &Names::from(["compute".into(), "accept".into()]),
            None,
        )
        .unwrap();
        let visible = seen.iter().copied().collect();
        file.operands(src, &visible, &visible, planned, true)
            .into_iter()
            .flatten()
            .collect()
    }

    #[test]
    fn compact_operands_are_supported_across_grammars() {
        for (name,src,site,expected) in [
            ("metric.go","package p\nconst (\n  step = 2\n  other = 99\n)\nfunc compute(n int) int { return n*step }",6,3),
            ("metric.rs","const STEP: u8 = 2;\nfn compute(n:u8)->u8 { n * STEP }",2,1),
            ("metric.py","unit = {'a': 2}\ndef compute(n):\n    return unit[n]",3,1),
            ("metric.ts","const round = (n:number) => n + 2;\nfunction compute(n:number){return accept(round,n);}",2,1),
            ("metric.js","const re = /item/i;\nfunction compute(n){return re.test(n);}",2,1),
        ] {
            assert_eq!(expand(name,src,&[site],&[]),[expected],"{name}");
            assert!(expand(name,src,&[expected],&[]).is_empty(),"{name}");
            assert!(expand(name,src,&[site,expected],&[]).is_empty(),"{name}");
        }
    }

    #[test]
    fn callback_resolution_needs_a_real_visible_call_or_direct_argument() {
        let src="const scale = n => n*3;\nfunction compute(n){return Promise.resolve().then(()=>scale(n));}";
        assert_eq!(expand("metric.js", src, &[2], &[]), [1]);
        assert_eq!(expand("metric.js", src, &[], &[2]), [1]);
        for change in [
            src.replace("compute(n)", "compute(n, scale)"),
            src.replace("compute(n)", "compute({scale})"),
            src.replace("scale(n)", "obj.scale(n)"),
            src.replace("scale(n)", "'scale(n)'"),
            src.replace("scale(n)", "apply(scale.value)"),
            src.replace("const scale", "let scale"),
            format!("{src}\nscale = other;"),
            format!("{src}\nfunction other(scale) {{ return scale; }}"),
        ] {
            assert!(
                expand("metric.js", &change, &[2], &[]).is_empty(),
                "{change}"
            );
        }
    }

    #[test]
    fn reject_ambiguous_or_mutable_initializers() {
        for (file, src, line) in [
            (
                "metric.py",
                "unit = {'a':2}\nunit['a']=3\ndef compute(n):\n    return unit[n]",
                4,
            ),
            (
                "metric.py",
                "unit = {'a':2}\nunit.update(other)\ndef compute(n):\n    return unit[n]",
                4,
            ),
            (
                "metric.py",
                "unit = {'a':2}\nfrom other import *\ndef compute(n):\n    return unit[n]",
                4,
            ),
            (
                "metric.py",
                "unit = {'a':2}\ndef compute(n):\n    return unit[n]\n    unit = other",
                3,
            ),
            (
                "metric.rs",
                "#[cfg(feature=\"a\")]\nconst STEP:u8=2;\nfn compute(n:u8)->u8 { n*STEP }",
                3,
            ),
            (
                "metric.go",
                "package p\nconst step=iota\nfunc compute(n int) int {return n*step}",
                3,
            ),
            (
                "metric.go",
                "package p\nconst step=2; var unrelated=3\nfunc compute(n int) int {return n*step}",
                3,
            ),
            (
                "metric.js",
                "const unit = {x:2};\nunit.x = 4;\nfunction compute(n){return use(unit,n);}",
                3,
            ),
        ] {
            assert!(expand(file, src, &[line], &[]).is_empty(), "{src}");
        }
    }

    #[test]
    fn reject_callback_fanout_and_do_not_follow_a_chain_of_literals() {
        let many="const f = n=>n;\nconst g = n=>n;\nconst h = n=>n;\nfunction compute(){return all(f,g,h);}";
        assert!(expand("metric.js", many, &[4], &[]).is_empty());
        let indirect =
            "const BASE = 10;\nconst STEP = BASE + 2;\nfunction compute(n){return n*STEP;}";
        assert_eq!(expand("metric.js", indirect, &[3], &[]), [2]);
        assert!(expand("metric.js", indirect, &[], &[3]).is_empty());
    }
}
