//! Source spans ending at the beginning of another line are half-open in
//! Tree-sitter. Both CLI commands must return inclusive source coordinates.
use serde_json::{json, Value};
use std::{fs, process::Command};

fn check(extension: &str, source: &str, start: usize, end: usize) {
    let root = tempfile::tempdir().unwrap();
    let path = format!("example.{extension}");
    fs::write(root.path().join(&path), source).unwrap();
    let line = source
        .lines()
        .position(|s| s.contains("DraftExceedsLimit"))
        .unwrap()
        + 1;
    let target = format!("{path}:{line}");
    let expected = source
        .lines()
        .skip(start - 1)
        .take(end - start + 1)
        .collect::<Vec<_>>()
        .join("\n");
    for args in [
        vec!["search", "DraftExceedsLimit", &path],
        vec!["extract", &target],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(root.path())
            .env("HOME", root.path())
            .env("PROBE_ENABLE_LSP", "0")
            .env_remove("PROBE_SESSION_ID")
            .env_remove("PROBE_DEBUG")
            .env_remove("DEBUG")
            .args(&args)
            .args(["--format", "json"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?} {output:?}");
        let data: Value = serde_json::from_slice(&output.stdout).unwrap();
        let results = data["results"].as_array().unwrap();
        assert_eq!(results.len(), 1, "{args:?} {data}");
        assert_eq!(results[0]["lines"], json!([start, end]), "{args:?} {data}");
        assert_eq!(results[0]["code"], expected, "{args:?} {data}");
    }
}

#[test]
fn eof_keeps_the_actual_source_with_and_without_a_final_newline() {
    for ending in ["\n", "\r\n", ""] {
        check("md", &format!("# DraftExceedsLimit{ending}"), 1, 1);
    }
    check("markdown", "- DraftExceedsLimit\r\n", 1, 1);
    check("md", "```text\nDraftExceedsLimit\n```\n", 1, 3);
    check("html", "<!-- DraftExceedsLimit -->\n", 1, 1);
    check("yml", "field: |\n  DraftExceedsLimit\n", 1, 2);
    check("yaml", "# DraftExceedsLimit\n", 1, 1);
}

#[test]
fn a_heading_does_not_include_the_following_heading() {
    check("md", "## Before\n## DraftExceedsLimit\n## After\n", 2, 2);
}

#[test]
fn first_line_after_a_heading_selects_the_paragraph_it_belongs_to() {
    check(
        "md",
        "# Before\nDraftExceedsLimit\nsecond row\nthird row\n",
        2,
        4,
    );
}

#[test]
fn standalone_comment_wins_over_the_file_ending_in_a_newline() {
    check("ts", "/** DraftExceedsLimit\n * second\n */\n", 1, 3);
    check("rb", "=begin\nDraftExceedsLimit\n=end\n", 1, 3);
}
