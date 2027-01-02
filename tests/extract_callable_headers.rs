//! A callable header shown by search is an AST location an agent can read.
use serde_json::Value;
use std::{fs, process::Command};

fn read(file: &str, source: &str, location: &str, flags: &[&str]) -> Value {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join(file), source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root.path())
        .env("HOME", root.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["extract", "--format", "json"])
        .args(flags)
        .arg(format!("{file}:{location}"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["results"].as_array().unwrap().len(), 1, "{result}");
    result["results"][0].clone()
}

#[test]
fn header_and_body_refer_to_the_same_callable() {
    for file in [
        "read.js", "read.jsx", "read.cjs", "read.mjs", "read.ts", "read.tsx",
    ] {
        for header in [
            "function select(x) {",
            "function* select(x) {",
            "const select = (x) => {",
        ] {
            let source = format!(
                "let first = 0;\n{header}\n  if (!x) return 0;\n  return x;\n}}\nlet last = 1;"
            );
            let hit = read(file, &source, "2", &[]);
            assert_eq!(hit["lines"], serde_json::json!([2, 5]), "{file}: {hit}");
            assert_eq!(hit["lines"], read(file, &source, "3", &[])["lines"]);
            assert_eq!(
                hit["lines"],
                read(file, &source, "2", &["--dry-run"])["lines"]
            );
        }
    }
}

#[test]
fn trailing_header_comment_belongs_to_the_method() {
    let source="class View {\n  open() { // begin\n    state.page = load();\n    return state.page;\n  }\n  close() {}\n}";
    for file in ["view.js", "view.ts"] {
        let hit = read(file, source, "2", &[]);
        assert_eq!(hit["lines"], serde_json::json!([2, 5]), "{hit}");
        assert!(!hit["code"].as_str().unwrap().contains("close"));
        for head in ["const open = () => {", "const open =\n  () => {"] {
            let js = format!("{head} // begin\n  state.page = load();\n  return state.page;\n}};");
            let line = head.lines().count();
            let hit = read(file, &js, &line.to_string(), &[]);
            assert_eq!(hit["lines"], serde_json::json!([1, line + 3]), "{hit}");
        }
    }
}

#[test]
fn a_local_binding_does_not_pull_in_the_outer_handler() {
    for file in ["render.js", "render.ts"] {
        let source="function outer() {\n  const prepare = () => {\n    return load();\n  };\n  schedule(prepare);\n}";
        let hit = read(file, source, "2", &[]);
        assert_eq!(hit["lines"], serde_json::json!([2, 4]), "{hit}");
        for prefix in [
            "const map = {\n  read: (x) => {",
            "class View {\n  read = (x) => {",
        ] {
            let source = format!("{prefix}\n    return x + 1;\n  }}\n}}");
            assert_eq!(
                read(file, &source, "2", &[])["lines"],
                serde_json::json!([2, 4]),
                "{file}: {source}"
            );
        }
    }
}

#[test]
fn function_template_parameters_keep_their_body_and_exclude_neighbors() {
    let source = "namespace tools {\n  int value;\n  template <typename T>\n  T limit(T left, T right) {\n    return left < right ? left : right;\n  }\n  int next();\n}";
    for file in ["read.h", "read.hpp", "read.cpp"] {
        let hit = read(file, source, "3", &[]);
        assert_eq!(hit["lines"], serde_json::json!([3, 6]), "{file}: {hit}");
        let filtered = source.replace("limit", "testLimit");
        let hit = read(file, &filtered, "3", &[]);
        assert!(
            !hit["code"].as_str().unwrap().contains("return"),
            "{file}: {hit}"
        );
        let allowed = read(file, &filtered, "3", &["--allow-tests"]);
        assert_eq!(
            allowed["lines"],
            serde_json::json!([3, 6]),
            "{file}: {allowed}"
        );
    }
}

#[test]
fn stacked_template_heads_are_one_definition_and_respect_test_filtering() {
    for signature in [
        "T Queue<T>::pop(U arg)",
        "T *Queue<T>::pop(U arg)",
        "T &Queue<T>::pop(U arg)",
    ] {
        let source = format!("template<class T>\ntemplate<class U>\n{signature} {{\n  consume(arg);\n  return item;\n}}");
        let filtered = source.replace("pop", "test_pop");
        for row in ["1", "2", "3", "4"] {
            let hit = read("queue.hpp", &source, row, &[]);
            assert_eq!(hit["lines"], serde_json::json!([1, 6]), "{hit}");
            let default = read("queue.hpp", &filtered, row, &[]);
            assert!(
                !default["code"].as_str().unwrap().contains("return"),
                "{default}"
            );
            let allowed = read("queue.hpp", &filtered, row, &["--allow-tests"]);
            assert_eq!(allowed["lines"], serde_json::json!([1, 6]), "{allowed}");
        }
    }
}

#[test]
fn template_recovery_uses_the_intact_method_even_when_the_namespace_is_damaged() {
    let source = "namespace API queue {\n  template <typename T>\n  API void Queue<T>::pop() {\n    consume();\n  }\n  int next();\n}";
    let hit = read("queue.h", source, "2", &[]);
    assert_eq!(hit["lines"], serde_json::json!([2, 5]), "{hit}");
    let other = "namespace API tools {\nnamespace detail {\n  template <class T>\n  API unsigned int size(T n) {\n    return n + 1;\n  }\n  int neighbor();\n}\n}";
    for row in ["3", "4", "5"] {
        let hit = read("size.h", other, row, &[]);
        assert_eq!(hit["lines"], serde_json::json!([3, 6]), "{row}: {hit}");
    }
}

#[test]
fn literal_line_ranges_remain_literal() {
    let js = "class Buffer {\n  clear() {\n    reset();\n  }\n}";
    for flag in ["--exact-lines", "--bounded-lines"] {
        let hit = read("buffer.js", js, "2-2", &[flag]);
        assert_eq!(hit["lines"], serde_json::json!([2, 2]));
        assert_eq!(hit["code"], "  clear() {");
    }
}

#[test]
fn ordinary_properties_and_indirect_callbacks_do_not_become_callable_declarations() {
    let source = "const options = {\n  retries: 3,\n  interval: 500\n};";
    assert_eq!(
        read("plain.js", source, "2", &[])["lines"],
        serde_json::json!([1, 4])
    );
    for source in [
        "const registered = register(() => {\n  notify();\n});",
        "let first = () => {\n  notify();\n}, unrelated = 9;",
    ] {
        assert_eq!(
            read("plain.js", source, "1", &[])["lines"],
            serde_json::json!([1, 1])
        );
    }
}

#[test]
fn split_bindings_keep_the_name_from_the_body() {
    for file in ["read.js", "read.ts", "read.tsx"] {
        for prefix in [
            "const read =",
            "class Box {\n  read =",
            "const api = {\n  read:",
        ] {
            let start = prefix.lines().count();
            let tail = if start == 1 { ";" } else { "\n}" };
            let source = format!("{prefix}\n  (x) => {{\n    return x;\n  }}{tail}");
            for row in start..start + 3 {
                let hit = read(file, &source, &row.to_string(), &[]);
                assert_eq!(
                    hit["lines"],
                    serde_json::json!([start, start + 3]),
                    "{file}: {hit}"
                );
            }
        }
    }
}

#[test]
fn a_test_callback_or_comment_does_not_expose_the_test_body() {
    for file in ["read.js", "read.ts"] {
        for (head, tail) in [
            ("function testLoad() { // note", "}"),
            ("const testLoad = () => {", "};"),
            ("test('loads', () => {", "});"),
        ] {
            let source = format!("{head}\n  run();\n  verify();\n{tail}");
            for line in ["1", "2"] {
                let hit = read(file, &source, line, &[]);
                assert!(
                    !hit["code"].as_str().unwrap().contains("verify"),
                    "{file}: {hit}"
                );
            }
            let hit = read(file, &source, "2", &["--allow-tests"]);
            assert!(
                hit["code"].as_str().unwrap().contains("verify"),
                "{file}: {hit}"
            );
        }
    }
}
