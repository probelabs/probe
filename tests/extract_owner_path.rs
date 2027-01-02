use probe_code::extract::symbol_finder::find_all_symbols_in_file;
use probe_code::models::SearchResult;
use std::path::Path;

fn find(path: &str, source: &str, selector: &str) -> Vec<SearchResult> {
    find_all_symbols_in_file(Path::new(path), selector, source, false, 0).unwrap()
}

fn check(path: &str, source: &str, selector: &str, expected: &[&str]) {
    let hits = find(path, source, selector);
    let names: Vec<_> = hits
        .iter()
        .map(|hit| hit.symbol_signature.as_deref().unwrap_or(&hit.node_type))
        .collect();
    assert_eq!(names, expected, "{path}#{selector} in {source}");
}

#[test]
fn a_method_local_callable_is_not_a_class_member() {
    let source = "class Box { run(){ const read = () => { return 1; }; } }";
    for path in ["box.js", "box.jsx", "box.ts", "box.tsx"] {
        let fallback = find(path, source, "Box.read");
        assert_eq!(fallback.len(), 1, "{path}");
        assert_eq!(fallback[0].node_type, "text_search");
        assert!(fallback[0].symbol_signature.is_none());

        let multiline = source.replace("const read", "\nconst read");
        check(path, &multiline, "Box.read", &[]);
        for selector in ["Box.run.read", "run.read", "read"] {
            check(path, &multiline, selector, &["Box.run.read"]);
        }
    }
}

#[test]
fn omitted_outer_scopes_keep_only_contiguous_matches_and_preserve_exact_preference() {
    let source = "
namespace One {
    export class Box {
        run() { const read = () => 0; }
        read() { return 1; }
    }
}
namespace Two {
    export class Box { read() { return 2; } }
}";
    check(
        "api.ts",
        source,
        "Box.read",
        &["One.Box.read", "Two.Box.read"],
    );
    check("api.ts", source, "One.Box.read", &["One.Box.read"]);
    check("api.ts", source, "One.read", &[]);
    let direct = format!("{source}\nclass Box {{ read() {{ return 3; }} }}");
    check("api.ts", &direct, "Box.read", &["Box.read"]);
}

#[test]
fn owner_suffixes_start_on_a_component_boundary() {
    let source = "class Box:\n    class MailBox:\n        def read(self): pass\n";
    check("box.py", source, "Box.read", &[]);
    check("box.py", source, "MailBox.read", &["Box.MailBox.read"]);
    check("box.py", source, "Box.MailBox.read", &["Box.MailBox.read"]);
}

#[test]
fn generic_impl_shorthand_preserves_the_module_path() {
    let source = "mod outer {\nmod inner {\nimpl<T> Stack<T> {\nfn read(&self) {}\n}\n}\n}";
    for selector in [
        "Stack.read",
        "inner.Stack.read",
        "outer.inner.Stack<T>.read",
    ] {
        check("lib.rs", source, selector, &["outer.inner.Stack<T>.read"]);
    }
    check("lib.rs", source, "outer.Stack.read", &[]);
    check("lib.rs", source, "outer.Stack<T>.read", &[]);
}

#[test]
fn receivers_and_out_of_line_definitions_keep_their_owners() {
    let cpp = "namespace api {\nstruct Box { int read(); };\nint Box::read() { return 1; }\n}";
    for selector in ["api.Box.read", "Box.read"] {
        check("box.cpp", cpp, selector, &["api.Box.read"]);
    }
    check("box.cpp", cpp, "api.read", &[]);
    let go = "package api\ntype Box struct{}\nfunc (b *Box) Read() int { return 1 }\n";
    check("box.go", go, "Box.Read", &["Box.Read"]);
}
