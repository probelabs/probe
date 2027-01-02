//! A literal end may be arbitrarily far past EOF. Only an existing start is repairable.
use serde_json::{json, Value};
use std::fs;
use std::process::{Command, Output};
use tempfile::TempDir;

fn run(dir: &TempDir, mode: &str, target: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_DEBUG")
        .args([
            "extract",
            mode,
            "--format",
            "json",
            "--",
            "file with spaces.txt:1-1",
            target,
        ])
        .output()
        .unwrap()
}

fn read(dir: &TempDir, mode: &str, target: &str) -> Value {
    let out = run(dir, mode, target);
    assert!(out.status.success(), "{mode} {target}: {out:?}");
    let page: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(page["results"].as_array().unwrap().len(), 2);
    assert_eq!(page["results"][0]["code"], "private preface");
    assert!(page.get("target_issues").is_none());
    page["results"][1].clone()
}

fn reject(dir: &TempDir, mode: &str, target: &str) -> String {
    let out = run(dir, mode, target);
    assert!(
        !out.status.success() && out.stdout.is_empty(),
        "{mode} {target}"
    );
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(
        !err.contains("private preface") && !err.contains("panicked"),
        "{err}"
    );
    err
}

#[test]
fn both_modes_preserve_a_401_line_interior_range() {
    let dir = tempfile::tempdir().unwrap();
    let body = (2..=402).map(|n| format!("row {n}\n")).collect::<String>();
    fs::write(
        dir.path().join("file with spaces.txt"),
        format!("private preface\n{body}after\n"),
    )
    .unwrap();
    for mode in ["--bounded-lines", "--exact-lines"] {
        let row = read(&dir, mode, "file with spaces.txt:0002-402");
        assert_eq!(row["lines"], json!([2, 402]));
        assert_eq!(row["code"], body.trim_end());
        if mode == "--bounded-lines" {
            assert_eq!(row["eof"], false);
        } else {
            assert!(row.get("eof").is_none());
        }
    }
}

#[test]
fn huge_end_clamps_to_eof_or_gives_a_reusable_exact_target() {
    let dir = tempfile::tempdir().unwrap();
    let body = format!("{}last", "x\n".repeat(800));
    fs::write(
        dir.path().join("file with spaces.txt"),
        format!("private preface\n{body}"),
    )
    .unwrap();
    let target = format!("file with spaces.txt:2-{}", usize::MAX);
    let retry = "file with spaces.txt:2-802";
    let err = reject(&dir, "--exact-lines", &target);
    assert!(
        err.contains("last line 802") && err.contains(retry),
        "{err}"
    );
    let exact = read(&dir, "--exact-lines", retry);
    assert_eq!(exact["lines"], json!([2, 802]));
    assert_eq!(exact["code"], body);
    for end in [retry, &target] {
        let bounded = read(&dir, "--bounded-lines", end);
        assert_eq!(bounded["lines"], exact["lines"]);
        assert_eq!(bounded["code"], exact["code"]);
        assert_eq!(bounded["eof"], true);
    }
}

#[test]
fn absent_start_and_out_of_range_numbers_fail_the_batch_without_a_retry() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("file with spaces.txt"), "private preface\n").unwrap();
    let max = usize::MAX;
    let stale = format!("file with spaces.txt:{}-{max}", max - 1024);
    let overflow = format!("file with spaces.txt:1-{max}0");
    for mode in ["--bounded-lines", "--exact-lines"] {
        let err = reject(&dir, mode, &stale);
        assert!(
            err.contains("last line 1") && !err.contains("Retry with"),
            "{err}"
        );
        let err = reject(&dir, mode, &overflow);
        assert!(
            err.contains("requires file:start-end") && !err.contains("Retry with"),
            "{err}"
        );
    }
}
