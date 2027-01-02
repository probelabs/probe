//! CLI ordering must not depend on Rayon scheduling, path names or block sizes.
use serde_json::Value;
use std::fs;
use std::process::Command;
use tempfile::TempDir;

fn run(dir: &TempDir, format: &str, args: &[&str], threads: &str) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("RAYON_NUM_THREADS", threads)
        .env("NO_COLOR", "1")
        .env_remove("DEBUG")
        .env_remove("PROBE_DEBUG")
        .args(["extract", "--format", format])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn assert_order(dir: &TempDir, args: &[&str], expected: &[&str]) {
    for format in ["json", "plain"] {
        let out = run(dir, format, args, "1");
        assert_eq!(out, run(dir, format, args, "4"), "{args:?}");
        let spans: Vec<String> = if format == "json" {
            let page: Value = serde_json::from_str(&out).unwrap();
            page["results"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| {
                    format!(
                        "{}:{}-{}",
                        r["file"].as_str().unwrap(),
                        r["lines"][0],
                        r["lines"][1]
                    )
                })
                .collect()
        } else {
            let mut file = "";
            let mut spans = Vec::new();
            for line in out.lines() {
                if let Some(path) = line.strip_prefix("File: ") {
                    file = path;
                }
                if let Some(range) = line.strip_prefix("Lines: ") {
                    spans.push(format!("{file}:{range}"));
                }
            }
            spans
        };
        assert_eq!(spans, expected, "{format} {args:?}");
    }
}

#[test]
fn mixed_targets_keep_argument_order_and_each_family_keeps_source_order() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("z.py"),
        "class Early:\n    def read(self):\n        return 1\n\nclass Late:\n    def read(self):\n        value = 2\n        return value\n\ndef start():\n    return 3\n",
    )
    .unwrap();
    fs::write(dir.path().join("a.rs"), "fn emit() {\n    work();\n}\n").unwrap();
    // A later line in z.py comes first, then a different file, then two
    // methods of unequal sizes. The repeated target should disappear.
    let args = ["z.py:10", "a.rs#emit", "z.py#read", "z.py:10"];
    let expected = ["z.py:10-11", "a.rs:1-3", "z.py:2-3", "z.py:6-8"];
    assert_order(&dir, &args, &expected);
    let mut dry_run = vec!["--dry-run"];
    dry_run.extend(args);
    assert_order(&dir, &dry_run, &expected);
}

#[test]
fn equal_sized_siblings_are_not_sorted_by_line_or_completion_time() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("items.py"),
        "class Item:\n    def left(self):\n        pass\n\n    def right(self):\n        pass\n",
    )
    .unwrap();
    assert_order(
        &dir,
        &["items.py#Item.right", "items.py#Item.left"],
        &["items.py:5-6", "items.py:2-3"],
    );
}

#[test]
fn enclosing_block_wins_even_when_requested_after_its_child() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("items.py"),
        "class Item:\n    def size(self):\n        return 0\n\ndef unrelated():\n    return 1\n",
    )
    .unwrap();
    assert_order(
        &dir,
        &["items.py#Item.size", "items.py#Item", "items.py#unrelated"],
        &["items.py:1-3", "items.py:5-6"],
    );
}

#[test]
fn literal_ranges_keep_nested_and_repeated_requests() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("src.py"), "one\ntwo\nthree\n").unwrap();
    for mode in ["--exact-lines", "--bounded-lines"] {
        assert_order(
            &dir,
            &[mode, "src.py:2-2", "src.py:1-3", "src.py:2-2"],
            &["src.py:2-2", "src.py:1-3", "src.py:2-2"],
        );
    }
}

fn json_rows(dir: &TempDir, args: &[&str]) -> Vec<Value> {
    let page: Value = serde_json::from_str(&run(dir, "json", args, "4")).unwrap();
    page["results"].as_array().unwrap().clone()
}

#[test]
fn distinct_symbols_on_one_line_survive_in_request_order() {
    let dir = tempfile::tempdir().unwrap();
    let source = "function one() { return 1; } function two() { return 2; }";
    fs::write(dir.path().join("x.js"), source).unwrap();
    let args = ["x.js#two", "x.js#one", "x.js#two"];
    assert_order(&dir, &args, &["x.js:1-1", "x.js:1-1"]);
    let rows = json_rows(&dir, &args);
    assert_eq!(rows[0]["code"], "function two() { return 2; }");
    assert_eq!(rows[1]["code"], "function one() { return 1; }");
    for args in [["x.js#two", "x.js:1"], ["x.js:1", "x.js#two"]] {
        let rows = json_rows(&dir, &args);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["code"], source);
        assert!(rows[0].get("symbol_signature").is_none());
    }
}

#[test]
fn boundary_rows_are_not_wholly_covered_by_a_multiline_symbol() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("x.js"),
        "function before() {} function middle() {\n    return 2;\n} function after() {}\n",
    )
    .unwrap();
    assert_order(
        &dir,
        &["x.js#middle", "x.js#before", "x.js#after"],
        &["x.js:1-3", "x.js:1-1", "x.js:3-3"],
    );
}

#[test]
fn same_line_overloads_preserve_source_order_with_one_selector() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("Visitor.java"),
        "class Visitor { void visit(int n) {} void visit(String s) {} }\n",
    )
    .unwrap();
    let args = ["Visitor.java#visit", "Visitor.java#visit"];
    assert_order(&dir, &args, &["Visitor.java:1-1", "Visitor.java:1-1"]);
    let rows = json_rows(&dir, &args);
    assert_eq!(rows[0]["code"], "void visit(int n) {}");
    assert_eq!(rows[1]["code"], "void visit(String s) {}");
}

#[test]
fn equivalent_line_and_symbol_keep_indentation_and_owner_in_either_order() {
    let dir = tempfile::tempdir().unwrap();
    let method = "    def foo(self):\n        pass";
    fs::write(dir.path().join("a.py"), format!("class A:\n{method}\n")).unwrap();
    for [a, b] in [["a.py:2", "a.py#A.foo"], ["a.py#A.foo", "a.py:2"]] {
        let rows = json_rows(&dir, &[a, b]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["code"], method);
        assert_eq!(rows[0]["symbol_signature"], "A.foo");
        let dry = json_rows(&dir, &["--dry-run", a, b]);
        assert_eq!(dry.len(), 1);
        assert_eq!(dry[0]["symbol_signature"], "A.foo");
        assert!(dry[0].get("code").is_none());
    }
}
