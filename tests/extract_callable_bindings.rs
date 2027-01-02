//! A callable binding is named by its declaration, not its parameters or uses.
use probe_code::extract::symbol_finder::find_all_symbols_in_file;
use probe_code::models::SearchResult;
use serde_json::{json, Value};
use std::{fs, path::Path, process::Command};

const PATHS: [&str; 4] = ["view.js", "view.ts", "view.jsx", "view.tsx"];

fn find(path: &str, source: &str, selector: &str) -> Vec<SearchResult> {
    find_all_symbols_in_file(Path::new(path), selector, source, false, 0).unwrap()
}

fn one(path: &str, source: &str, selector: &str) -> SearchResult {
    let mut hits = find(path, source, selector);
    assert_eq!(hits.len(), 1, "{path}#{selector} in {source}");
    let hit = hits.pop().unwrap();
    assert_ne!(hit.node_type, "text_search", "{path}#{selector}");
    assert_eq!(hit.symbol_signature.as_deref(), Some(selector), "{path}");
    hit
}

#[test]
fn exported_declarations_preserve_source_and_inner_node_type() {
    for path in PATHS {
        for (declaration, kind) in [
            (
                "export function render (value) {\n  return value\n}",
                "function_declaration",
            ),
            (
                "export\n/* public */ default\nasync function render(value) { return value; }",
                "function_declaration",
            ),
            ("export\nfunction render() {}", "function_declaration"),
            (
                "export default\nfunction render() {}",
                "function_declaration",
            ),
            (
                "export default function* render() { yield 1; }",
                "generator_function_declaration",
            ),
            (
                "export class render { run() { return 1; } }",
                "class_declaration",
            ),
        ] {
            let source = format!(
                "export function previous() {{}}\n{declaration} export function next() {{}}\n"
            );
            let hit = one(path, &source, "render");
            assert_eq!(hit.node_type, kind, "{path}");
            assert_eq!(hit.lines, (2, 1 + declaration.lines().count()), "{path}");
            assert_eq!(hit.code, declaration, "{path}");
        }
    }
    for (path, declaration) in [
        (
            "view.ts",
            "export async function render(v: string): Promise<string> { return v; }",
        ),
        (
            "view.jsx",
            "export default function render() { return <span/>; }",
        ),
        (
            "view.tsx",
            "export default function render(v: string) { return <span>{v}</span>; }",
        ),
    ] {
        assert_eq!(one(path, declaration, "render").code, declaration, "{path}");
    }
}

#[test]
fn export_context_does_not_expand_nested_definitions_or_references() {
    for path in PATHS {
        for (source, selector, expected) in [
            (
                "export class List { render() { return 2; } }",
                "List.render",
                "render() { return 2; }",
            ),
            (
                "export default (function render() { return 3; });",
                "render",
                "function render() { return 3; }",
            ),
            (
                "export; function render() {}",
                "render",
                "function render() {}",
            ),
            (
                "function render() {}\nexport { render };",
                "render",
                "function render() {}",
            ),
        ] {
            assert_eq!(one(path, source, selector).code, expected, "{path}");
        }
    }
}

#[test]
fn standalone_bindings_keep_the_keyword_export_and_complete_initializer() {
    for path in PATHS {
        for declaration in [
            "export const render = value => {\n  return value.trim();\n};",
            "let render = function (input) {\n  return input.label;\n};",
            "export let render = function format(input) {\n  return format(input.next);\n};",
        ] {
            let source =
                format!("const preview = () => render;\n{declaration}\nexport default render;\n");
            let hit = one(path, &source, "render");
            assert_eq!(hit.lines, (2, 4));
            assert_eq!(hit.code, declaration);
        }
    }
}

#[test]
fn typed_and_jsx_initializers_are_extracted_as_source() {
    for (path, source) in [
        ("view.js", "const render = (/* keep */ x => x.label);"),
        (
            "view.ts",
            "const render: (n: number) => string = n => String(n);",
        ),
        (
            "view.ts",
            "const render = ((x: string) => x) satisfies Formatter;",
        ),
        ("view.jsx", "export const render = x => <span>{x}</span>;"),
        (
            "view.tsx",
            "export const render = (x: string) => <span>{x}</span>;",
        ),
    ] {
        assert_eq!(one(path, source, "render").code, source);
    }
}

#[test]
fn grouped_declarations_exclude_neighbors_even_on_shared_lines() {
    let target = "render = value => {\n  return value.label;\n}";
    let source = format!("export const start = () => 1, {target}, end = () => 2;");
    for path in PATHS {
        let hit = one(path, &source, "render");
        assert_eq!(hit.lines, (1, 3));
        assert_eq!(hit.code, target);
        assert_eq!(one(path, &source, "start").code, "start = () => 1");
        assert_eq!(one(path, &source, "end").code, "end = () => 2");
    }
}

#[test]
fn duplicate_field_names_keep_their_owners_and_replay_independently() {
    let source = "class Left {\n  read = () => this.left;\n}\nclass Right {\n  read = function () { return this.right; };\n}\n";
    for path in PATHS {
        let hits = find(path, source, "read");
        assert_eq!(hits.len(), 2, "{path}");
        for (hit, (name, line, code)) in hits.iter().zip([
            ("Left.read", 2, "read = () => this.left"),
            ("Right.read", 5, "read = function () { return this.right; }"),
        ]) {
            assert_eq!(hit.symbol_signature.as_deref(), Some(name));
            assert_eq!(hit.lines, (line, line));
            assert_eq!(hit.code.trim_end_matches(';'), code);
            assert_eq!(one(path, source, name).code, hit.code);
        }
    }
}

#[test]
fn nested_bindings_are_scoped_to_the_selected_callable() {
    let source = "const first = arg => {\n  const read = () => arg.left;\n  return read();\n};\nconst second = arg => {\n  const read = () => arg.right;\n  return read();\n};";
    for path in PATHS {
        let hit = one(path, source, "second.read");
        assert_eq!(hit.lines, (6, 6));
        assert_eq!(hit.code, "const read = () => arg.right;");
    }
}

#[test]
fn nested_selector_uses_the_public_binding_of_a_named_function_expression() {
    for expression in ["function local() {", "((function local() {"] {
        let close = if expression.starts_with('(') {
            "))"
        } else {
            ""
        };
        let source = format!(
            "const outer = {expression}\n  const inner = () => 1;\n  return inner();\n}}{close};"
        );
        for path in PATHS {
            let hit = one(path, &source, "outer.inner");
            assert_eq!(hit.lines, (2, 2));
            assert_eq!(hit.code, "const inner = () => 1;");
        }
    }
}

#[test]
fn arrow_parameters_and_expression_identifiers_are_not_declarations() {
    let source = "const transform = input => output;\nitems.map(entry => fallback);";
    for path in PATHS {
        for name in ["input", "output", "entry", "fallback"] {
            for hit in find(path, source, name) {
                assert_eq!(hit.node_type, "text_search", "{path}#{name}");
            }
        }
    }
}

#[test]
fn cli_symbol_lookup_prefers_the_binding_over_earlier_mentions() {
    let dir = tempfile::tempdir().unwrap();
    let declaration = "export const decode = (s: string) => {\n  return s.trim();\n};";
    fs::write(
        dir.path().join("codec.ts"),
        format!("// decode this section\nconst use = () => decode('');\n{declaration}\n"),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env_remove("DEBUG")
        .env_remove("PROBE_DEBUG")
        .args(["extract", "--format", "json", "codec.ts#decode"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let page: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(page["results"].as_array().unwrap().len(), 1);
    let hit = &page["results"][0];
    assert_eq!(hit["symbol_signature"], "decode");
    assert_eq!(hit["lines"], json!([3, 5]));
    assert_eq!(hit["code"], declaration);
}

#[test]
fn nested_field_helpers_keep_all_owners_when_replayed() {
    let source = "class A { run = () => { const helper = () => 1; }; }\nclass B { run = () => { const helper = () => 2; }; }";
    for path in PATHS {
        let hits = find(path, source, "helper");
        assert_eq!(hits.len(), 2);
        for (hit, name) in hits.iter().zip(["A.run.helper", "B.run.helper"]) {
            assert_eq!(hit.symbol_signature.as_deref(), Some(name));
            assert_eq!(one(path, source, name).code, hit.code);
        }
    }
}

#[test]
fn recursion_names_and_wrappers_do_not_duplicate_declarations() {
    for path in PATHS {
        let source = "export const render = function render(x) { return render(x.next); };";
        assert_eq!(one(path, source, "render").code, source);
    }
    for source in [
        "const render = <Renderer>(() => 1);",
        "const render = (() => 1)!;",
    ] {
        assert_eq!(one("view.ts", source, "render").code, source);
    }
}

#[test]
fn nested_declarations_print_selectors_that_can_be_replayed() {
    for (path, source, selector) in [
        (
            "view.ts",
            "namespace Store { export class Impl { read = () => 33; } }",
            "Store.Impl.read",
        ),
        (
            "view.ts",
            "abstract class Service { read = () => 1; }",
            "Service.read",
        ),
        (
            "view.js",
            "const C = class Local { read = () => 1; };",
            "Local.read",
        ),
        (
            "view.js",
            "class Store { #get() { const read = () => 1; } }",
            "Store.#get.read",
        ),
        (
            "view.js",
            "const outer = x => { function read() {} };",
            "outer.read",
        ),
    ] {
        let hits = find(path, source, "read");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].symbol_signature.as_deref(), Some(selector));
        assert_eq!(one(path, source, selector).code, hits[0].code);
    }
}

#[test]
fn declarations_outrank_jsx_and_array_references_but_keep_export_fallback() {
    for path in ["view.tsx", "view.jsx"] {
        let source =
            "const preview = () => <Run />;\nconst uses = [Run];\nconst Run = () => <em/>;";
        assert_eq!(one(path, source, "Run").lines, (3, 3));
    }
    for (path, source) in [
        (
            "view.ts",
            "// WidgetKit supports UMD\nexport as namespace WidgetKit;",
        ),
        (
            "view.js",
            "// WidgetKit\nconst WidgetKit = {};\nexport default WidgetKit;",
        ),
    ] {
        let hits = find(path, source, "WidgetKit");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].node_type, "export_statement");
    }
}

#[test]
fn a_reference_inside_another_scope_is_not_a_member_declaration() {
    let source = "const use = () => { function work() { return [run]; } };\nconst run = () => 1;";
    for path in PATHS {
        // The text fallback may find both words on a single line. It
        // must not present that line as a resolved AST declaration.
        let hits = find(path, source, "use.run");
        assert!(hits.iter().all(|hit| hit.node_type == "text_search"));
        let multiline = source.replace("function work", "\n  function work");
        assert!(find(path, &multiline, "use.run").is_empty());
        assert_eq!(one(path, source, "run").lines, (2, 2));
    }
}
