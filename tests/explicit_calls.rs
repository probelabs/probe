//! A direct call inside a requested helper can be the missing evidence.
use std::{fs, process::Command};

fn search(files: &[(&str, &str)], query: &str, flags: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (file, body) in files {
        fs::write(dir.path().join(file), body).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .env("HOME", dir.path())
        .args(["search", query, ".", "--format", "outline"])
        .args(flags)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

const CHAIN: &str = r#"def collect_samples(items):
    for item in items:
        yield score_sample(item)

def score_sample(item):
    if not item.valid:
        return 0
    if item.archived:
        return -1
    return assess_reading(item.value)

def assess_reading(value):
    return value * 37
"#;
const QUERY: &str = "collect_samples score_sample Sample";

#[test]
fn invoked_from_named_helper() {
    let files = [("samples.py", CHAIN)];
    let output = search(&files, QUERY, &[]);
    assert_eq!(output.matches("return value * 37").count(), 1, "{output}");
    assert!(output.contains("called from line 10"), "{output}");
}

#[test]
fn respects_result_limit() {
    let files = [("samples.py", CHAIN)];
    let output = search(&files, QUERY, &["--max-results", "2"]);
    assert!(!output.contains("return value * 37"), "{output}");
}

#[test]
fn refuses_shadowed_or_ambiguous_bindings() {
    for body in [
        CHAIN.replace(
            "def score_sample(item)",
            "def score_sample(item, assess_reading)",
        ),
        format!("{CHAIN}\ndef assess_reading(value):\n    return value * 81\n"),
    ] {
        let output = search(&[("samples.py", &body)], QUERY, &[]);
        assert!(
            output.contains("return assess_reading(item.value)"),
            "{output}"
        );
        assert!(!output.contains("return value *"), "{output}");
    }
}

#[test]
fn follows_returned_import_only_inside_search_scope() {
    let (caller, callee) = CHAIN.split_once("def assess_reading").unwrap();
    let samples = format!("from metrics import assess_reading\n{caller}");
    let metrics = format!("def assess_reading{callee}");
    let files = [
        ("samples.py", samples.as_str()),
        ("metrics.py", metrics.as_str()),
    ];
    let output = search(&files, QUERY, &[]);
    assert!(output.contains("called from samples.py:11"), "{output}");
    assert_eq!(output.matches("return value * 37").count(), 1, "{output}");
    let output = search(&files, QUERY, &["--ignore", "metrics.py"]);
    assert!(
        output.contains("return assess_reading(item.value)"),
        "{output}"
    );
    assert!(!output.contains("return value * 37"), "{output}");
}

#[test]
fn keeps_oversized_delegate_compact() {
    let body = CHAIN.replace(
        "    return value * 37",
        &format!("{}    return value * 37", "    value += 1\n".repeat(24)),
    );
    let output = search(&[("samples.py", &body)], QUERY, &[]);
    assert!(
        output.contains("return assess_reading(item.value)"),
        "{output}"
    );
    assert!(!output.contains("return value * 37"), "{output}");
}
