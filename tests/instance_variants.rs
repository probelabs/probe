//! CLI coverage for different ways to read an instance member.
use std::{fs, path::Path, process::Command};
use tempfile::TempDir;

fn project(files: &[(&str, &str)]) -> TempDir {
    let root = tempfile::tempdir().unwrap();
    for (name, code) in files {
        fs::write(root.path().join(name), code).unwrap();
    }
    root
}

fn search(root: &TempDir, query: &str, flags: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root.path())
        .env("HOME", root.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", query, "."])
        .args(flags)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn assert_files(page: &str, expected: &[&str]) {
    let mut files: Vec<_> = page
        .lines()
        .filter_map(|line| line.strip_prefix("File: "))
        .map(|path| Path::new(path).file_name().unwrap().to_str().unwrap())
        .collect();
    files.sort_unstable();
    assert_eq!(files, expected, "{page}");
}

#[test]
fn only_bare_queries_require_case_and_identifier_boundaries() {
    let root = project(&[
        ("read.js", "function read() { return meter.level; }"),
        ("case.js", "function read() { return Meter.Level; }"),
        ("long.js", "function read() { return meter.levels; }"),
        ("prefix.js", "function read() { return submeter.level; }"),
        ("text.js", "function read() { return 'meter.level'; }"),
    ]);
    assert_files(&search(&root, "meter.level", &[]), &["read.js"]);
    let all = ["case.js", "long.js", "prefix.js", "read.js", "text.js"];
    assert_files(&search(&root, r#""meter.level""#, &[]), &all);
    assert_files(&search(&root, "meter.level", &["--exact"]), &all);
}

#[test]
fn executable_access_survives_a_string_on_the_same_line() {
    let root = project(&[
        (
            "mixed.js",
            "function log() { print('meter.level', meter.level); }",
        ),
        ("label.js", "function label() { return 'meter.level'; }"),
        ("note.js", "function note() { /* meter.level */ return 0; }"),
    ]);
    assert_files(&search(&root, "meter.level", &[]), &["mixed.js"]);
}

#[test]
fn nested_optional_interpolated_and_wrapped_reads_are_code() {
    let root = project(&[
        ("read.js", "function read() { return meter.level; }"),
        (
            "view.js",
            "function view() { return `now ${panel.meter?.level}`; }",
        ),
        (
            "wrap.js",
            "function wrap() { return panel.meter\n    .level; }",
        ),
        ("label.js", "function label() { return `now meter.level`; }"),
    ]);
    assert_files(
        &search(&root, "meter.level", &[]),
        &["read.js", "view.js", "wrap.js"],
    );
}

#[test]
fn a_text_only_property_path_is_still_searchable() {
    let root = project(&[
        (
            "path.js",
            "function read() { return store.get('meter.level'); }",
        ),
        ("other.js", "function level(meter) { return meter.raw; }"),
    ]);
    assert_files(&search(&root, "meter.level", &[]), &["path.js"]);
}

#[test]
fn destructuring_matches_the_property_and_its_source() {
    let root = project(&[
        ("read.js", "function read() { return meter.level; }"),
        (
            "alias.js",
            "function read() { const { level: n } = meter; return n; }",
        ),
        (
            "other.js",
            "function read(meter) { const { level } = sensor; return level; }",
        ),
        (
            "local.js",
            "function read() { const { raw: level } = meter; return level; }",
        ),
    ]);
    assert_files(&search(&root, "meter.level", &[]), &["alias.js", "read.js"]);
}

#[test]
fn exhausting_code_matches_does_not_promote_comments() {
    let root = project(&[
        ("read.js", "function read() { return meter.level; }"),
        ("note.js", "function note() { /* meter.level */ return 0; }"),
    ]);
    let page = || {
        search(
            &root,
            "meter.level",
            &["--session", "read", "--max-results", "1"],
        )
    };
    assert_files(&page(), &["read.js"]);
    assert_files(&page(), &[]);
}

#[test]
fn a_long_body_can_fit_as_an_outline() {
    let mut code = String::from("function read(meter) {\n");
    for n in 0..220 {
        code.push_str(&format!("    let sample{n} = clock.tick();\n"));
    }
    code.push_str("    return meter.level;\n}\n");
    let root = project(&[("read.js", &code)]);
    let page = search(&root, "meter.level", &["--max-tokens", "500"]);
    assert!(page.contains("return meter.level"), "{page}");
    assert!(!page.contains("sample100"), "{page}");
}

#[test]
fn a_const_alias_explains_a_check_without_crossing_a_shadowing_callback() {
    let code = "function run(options) {\n    const { retry: again }: Options = options;\n    if (again) {\n        enqueue();\n    }\n    onReset((again) => {\n        if (again) {\n            revert();\n        }\n    });\n    return 0;\n}\n";
    let root = project(&[("run.ts", code), ("manual.ts", "// options.retry")]);
    let page = search(&root, "options.retry", &[]);
    assert_files(&page, &["run.ts"]);
    assert!(
        page.contains("enqueue()") && !page.contains("revert()"),
        "{page}"
    );
}

#[test]
fn a_verified_package_function_beats_its_doc_example_but_not_an_actual_use() {
    let root = project(&[
        (
            "a.go",
            "package tasks\nfunc Join(x string) string { return x }\n",
        ),
        (
            "b.go",
            "package helpers\n// Use tasks.Join for text\nfunc Join() {}\n",
        ),
    ]);
    assert_files(&search(&root, "tasks.Join", &[]), &["a.go"]);
    fs::write(
        root.path().join("c.go"),
        "package app\nfunc log() { tasks.Join(input) }\n",
    )
    .unwrap();
    assert_files(&search(&root, "tasks.Join", &[]), &["c.go"]);
}

#[test]
fn direct_use_in_source_precedes_benchmarks_without_removing_them() {
    let root = project(&[("worker.py", "def read(q):\n    return q.pop()\n")]);
    let dir = root.path().join("bench");
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("perf.py"),
        "def exercise(q):\n    return q.pop()\n",
    )
    .unwrap();
    let page = || search(&root, "q.pop", &["--session", "pop", "--max-results", "1"]);
    assert_files(&page(), &["worker.py"]);
    assert_files(&page(), &["perf.py"]);
    assert_files(&page(), &[]);
}

#[test]
fn long_functions_remain_pageable_after_a_compacted_first_result() {
    let mut code = String::from("function read(meter) {\n");
    for n in 0..220 {
        code.push_str(&format!("    let sample{n} = clock.tick();\n"));
    }
    code.push_str("    return meter.level;\n}\n");
    let root = project(&[("a.js", &code), ("b.js", &code)]);
    let page = || {
        search(
            &root,
            "meter.level",
            &[
                "--session",
                "long",
                "--max-results",
                "1",
                "--max-tokens",
                "500",
            ],
        )
    };
    assert_files(&page(), &["a.js"]);
    assert_files(&page(), &["b.js"]);
    assert_files(&page(), &[]);
}

#[test]
fn unshown_matches_are_signaled_even_when_only_one_fits() {
    let root = project(&[("a.js", "function read(meter) { return meter.level; }")]);
    let mut large = String::from("function lookup(meter) {\n");
    for n in 0..220 {
        large.push_str(&format!("    record({n});\n"));
    }
    large.push_str("    return meter.level;\n}\n");
    for i in 0..10 {
        fs::write(root.path().join(format!("b{i}.js")), &large).unwrap();
    }
    let page = search(&root, "meter.level", &["--max-tokens", "500"]);
    assert!(
        page.contains("a.js") && !page.contains("File: b9.js"),
        "{page}"
    );
    assert!(
        page.contains("Results limited") || page.contains("--session <ID>"),
        "{page}"
    );
}

#[test]
fn markup_does_not_outweigh_a_declaration() {
    let root = project(&[
        (
            "a.go",
            "package tasks\nfunc Join(x string) string { return x }\n",
        ),
        ("README.adoc", "See tasks.Join for details.\n"),
        ("manual.tsx", "const help = <p>tasks.Join</p>;\n"),
    ]);
    assert_files(&search(&root, "tasks.Join", &[]), &["a.go"]);
}

#[test]
fn a_single_example_does_not_beat_two_implementations() {
    let root = project(&[
        ("worker.py", "def a(q):\n    return q.pop()\n"),
        ("worker2.py", "def b(q):\n    return q.pop()\n"),
    ]);
    let dir = root.path().join("bench");
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("perf.py"),
        "def exercise(q):\n    return q.pop()\n",
    )
    .unwrap();
    let page = || search(&root, "q.pop", &["--session", "two", "--max-results", "1"]);
    assert_files(&page(), &["worker.py"]);
    assert_files(&page(), &["worker2.py"]);
    assert_files(&page(), &["perf.py"]);
}
