//! Secondary matches are still evidence. Keep a small, actionable preview
//! only when the same search has also found implementation code.
use std::{fs, path::Path, process::Command};

const QUERY: &str = "classic marker pattern";
const SOURCE: &str =
    "def describe_rules():\n    return \"classic marker pattern implementation\"\n";

fn project(path: &str, mixed: bool) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let heading = if path.ends_with(".md") { "## " } else { "" };
    let records: String = (0..30)
        .map(|i| format!("{heading}witness_{i:02} = \"{QUERY} section {i}\"\n"))
        .collect();
    fs::write(file, records).unwrap();
    if mixed {
        fs::write(dir.path().join("core.py"), SOURCE).unwrap();
    }
    dir
}

fn probe(root: &Path, args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root)
        .env("HOME", root)
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn search(root: &Path, query: &str, path: &str, format: &str) -> String {
    probe(
        root,
        &[
            "search",
            query,
            path,
            "--allow-tests",
            "--session",
            "scope",
            "--format",
            format,
        ],
    )
}

fn witnesses(page: &str) -> usize {
    page.lines().filter(|row| row.contains("witness_")).count()
}

#[test]
fn secondary_matches_are_compact_and_hidden_rows_are_extractable() {
    for path in ["test_core.py", "examples/sample.py"] {
        for format in ["outline", "outline-xml"] {
            let dir = project(path, true);
            let page = search(dir.path(), QUERY, ".", format);
            assert!(
                page.contains("classic marker pattern implementation"),
                "{page}"
            );
            assert!((1..=10).contains(&witnesses(&page)), "{page}");
            assert!(page.contains("extract"), "{page}");
            // Choose a row that was actually omitted, independent of tie-breaking.
            let missing = (0..30)
                .find(|i| !page.contains(&format!("witness_{i:02}")))
                .unwrap();
            let n = missing + 1;
            let target = format!("{path}:{n}-{n}");
            let exact = probe(
                dir.path(),
                &["extract", "--allow-tests", "--exact-lines", &target],
            );
            assert!(
                exact.contains(&format!(
                    "witness_{missing:02} = \"{QUERY} section {missing}\""
                )),
                "{exact}"
            );
        }
    }
}

#[test]
fn implicit_contract_search_keeps_documentation() {
    let dir = project("README.md", true);
    let page = search(dir.path(), QUERY, ".", "outline");
    assert_eq!(witnesses(&page), 30, "{page}");
}

#[test]
fn preview_preserves_more_identifiers_than_windows() {
    let dir = project("test_core.py", true);
    let query = format!("{QUERY} witness_06 witness_12 witness_18 witness_24");
    let page = search(dir.path(), &query, ".", "outline");
    for i in [6, 12, 18, 24] {
        assert!(page.contains(&format!("witness_{i:02} =")), "{page}");
    }
    assert!(witnesses(&page) < 30, "{page}");
}

#[test]
fn selected_short_passage_includes_the_assertion() {
    let dir = project("tests/policy.rs", true);
    let body: String = (0..10)
        .map(|i| {
            let marker = if i == 6 { "unusual" } else { "normal" };
            format!(
                "#[test]\nfn trial_{i}() {{\n    let mode = \"{marker} classic marker\";\n    assert_eq!(pattern(mode), {i});\n}}\n\n"
            )
        })
        .collect();
    fs::write(dir.path().join("tests/policy.rs"), body).unwrap();
    let page = search(dir.path(), "classic marker pattern unusual", ".", "outline");
    assert!(page.contains("unusual classic marker"), "{page}");
    assert!(page.contains("assert_eq!(pattern(mode), 6)"), "{page}");
    assert!(page.contains("Preview"), "{page}");
}

#[test]
fn preview_keeps_the_strongest_match_even_when_it_is_last() {
    let dir = project("test_core.py", true);
    let file = dir.path().join("test_core.py");
    let records = fs::read_to_string(&file)
        .unwrap()
        .replacen(QUERY, "classic marker", 29);
    fs::write(file, records).unwrap();
    let page = search(dir.path(), QUERY, ".", "outline");
    assert!(
        page.contains("witness_29 = \"classic marker pattern section 29\""),
        "{page}"
    );
    assert!(!page.contains("witness_15"), "{page}");
}

#[test]
fn preview_preserves_the_only_match_for_a_distinct_query_term() {
    // Both phrases match three terms. The repeated phrase wins on length.
    // "urgent" occurs only once, possibly beyond a single exact extract.
    for (size, rare) in [(30, 23), (450, 413)] {
        let dir = project("tests/policy.py", true);
        let records: String = (1..=size)
            .map(|n| {
                let value = if n == rare {
                    "urgent marker pattern timeout"
                } else {
                    QUERY
                };
                format!("witness_{n} = \"{value}\"\n")
            })
            .collect();
        fs::write(dir.path().join("tests/policy.py"), records).unwrap();
        let page = probe(
            dir.path(),
            &[
                "search",
                "classic marker pattern urgent",
                ".",
                "--allow-tests",
                "--session",
                "distinct",
                "--format",
                "outline",
                "--max-results",
                "1000",
            ],
        );
        assert!(
            page.contains(&format!(
                "witness_{rare} = \"urgent marker pattern timeout\""
            )),
            "{size}\n{page}"
        );
        assert!((2..=10).contains(&witnesses(&page)), "{size}\n{page}");
    }
}

#[test]
fn requests_for_call_sites_and_usage_keep_the_full_set_of_matches() {
    for query in [
        format!("Show me how to use {QUERY}"),
        format!("{QUERY} call sites"),
        format!("{QUERY} used by"),
    ] {
        let dir = project("test_core.py", true);
        let page = search(dir.path(), &query, ".", "outline");
        assert_eq!(witnesses(&page), 30, "{query}\n{page}");
    }
}

#[test]
fn explicit_requests_preserve_documentation_tests_examples_and_usage() {
    for (path, intent) in [
        ("README.md", "documentation"),
        ("test_core.py", "tests"),
        ("examples/sample.py", "examples"),
        ("examples/sample.py", "usage"),
    ] {
        let dir = project(path, true);
        let page = search(dir.path(), &format!("{QUERY} {intent}"), ".", "outline");
        assert_eq!(witnesses(&page), 30, "{intent}\n{page}");
    }
}

#[test]
fn sole_sources_and_explicit_file_targets_keep_all_matches() {
    for path in ["README.md", "test_core.py"] {
        for mixed in [false, true] {
            let dir = project(path, mixed);
            let target = if mixed { path } else { "." };
            let page = search(dir.path(), QUERY, target, "outline");
            assert_eq!(witnesses(&page), 30, "{target}\n{page}");
        }
    }
}

#[test]
fn ranking_does_not_consume_files_deferred_by_the_result_limit() {
    let dir = tempfile::tempdir().unwrap();
    let files = ["worker.py", "test_alpha.py", "z_stage.py"];
    for path in files {
        fs::write(dir.path().join(path), format!("PAYLOAD = \"{QUERY}\"\n")).unwrap();
    }
    let args = [
        "search",
        QUERY,
        ".",
        "--allow-tests",
        "--session",
        "pages",
        "--format",
        "outline",
        "--max-results",
        "1",
    ];
    let pages: Vec<_> = (0..3).map(|_| probe(dir.path(), &args)).collect();
    for path in files {
        let hits = pages
            .iter()
            .filter(|page| {
                page.lines()
                    .any(|row| row.starts_with("File: ") && row.ends_with(path))
            })
            .count();
        assert_eq!(hits, 1, "{path}\n{pages:?}");
    }
}
