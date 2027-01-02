//! A debug environment must not change what a client receives on stdout.
use std::fs;
use std::process::{Command, Output};
use tempfile::TempDir;

fn extract(dir: &TempDir, format: &str, targets: &[&str], flags: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_probe"));
    command
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("PROBE_ENABLE_LSP", "0")
        .env("NO_COLOR", "1")
        .env_remove("DEBUG")
        .env_remove("PROBE_DEBUG")
        .env_remove("PROBE_EXTRACT_REQUIRE_START")
        .args(["extract", "--format", format])
        .args(targets);
    for name in flags {
        command.env(name, "1");
    }
    let out = command.output().unwrap();
    assert!(
        out.status.success(),
        "{targets:?} {flags:?} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn check_stdout(dir: &TempDir, format: &str, targets: &[&str]) {
    let ordinary = extract(dir, format, targets, &[]);
    let expected = std::str::from_utf8(&ordinary.stdout).unwrap();
    assert!(!expected.is_empty());
    if format == "json" {
        let page: serde_json::Value = serde_json::from_str(expected).unwrap();
        assert!(page["results"].as_array().is_some_and(|r| !r.is_empty()));
    }
    for flags in [&["DEBUG"][..], &["PROBE_DEBUG"], &["DEBUG", "PROBE_DEBUG"]] {
        let out = extract(dir, format, targets, flags);
        assert_eq!(
            std::str::from_utf8(&out.stdout).unwrap(),
            expected,
            "{format} {targets:?} {flags:?}"
        );
        let trace = String::from_utf8_lossy(&out.stderr);
        assert!(
            trace.contains("DEBUG"),
            "missing diagnostics for {targets:?} {flags:?}"
        );
    }
}

#[test]
fn debug_symbol_walk_and_fallback_preserve_formatted_results() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("jobs.py"),
        "class Local:\n    def run(self):\n        return 1\n",
    )
    .unwrap();
    for format in ["json", "xml", "plain"] {
        check_stdout(&dir, format, &["jobs.py#Local.run", "jobs.py#absent"]);
    }
}

#[test]
fn debug_input_paths_and_parser_traces_preserve_json() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("jobs.rs"),
        "fn run() {\n    let value = 1;\n}\n",
    )
    .unwrap();
    fs::write(dir.path().join("request.txt"), "jobs.rs:2\n").unwrap();
    check_stdout(&dir, "json", &["-F", "request.txt"]);
    check_stdout(&dir, "json", &["jobs.rs:2"]);
    check_stdout(&dir, "json", &["jobs.rs#run"]);
}

#[test]
fn debug_tokenization_preserves_json_when_source_mentions_special_terms() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("jobs.js"),
        "export function run() {\n    // eslint uses this rule\n    return 'eslint';\n}\n",
    )
    .unwrap();
    check_stdout(&dir, "json", &["jobs.js:2-3"]);
}
