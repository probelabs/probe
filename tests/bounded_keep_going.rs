//! Partial bounded reads preserve literal coordinates and explicit omissions.
use serde_json::{json, Value};
use std::fs;
use std::process::{Command, Output};
use tempfile::TempDir;

fn fixture() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("read.py"), "first\nsecond\n").unwrap();
    dir
}

fn run(dir: &TempDir, format: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env_remove("PROBE_NO_GITIGNORE")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["extract", "--format", format, "--keep-going"])
        .args(args)
        .output()
        .unwrap()
}

fn read(dir: &TempDir, format: &str, args: &[&str]) -> String {
    let out = run(dir, format, args);
    assert!(out.status.success(), "{args:?} {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn reject(dir: &TempDir, args: &[&str], status: i32) {
    let out = run(dir, "json", args);
    assert_eq!(out.status.code(), Some(status), "{args:?} {out:?}");
    assert!(out.stdout.is_empty(), "{args:?} returned partial output");
    assert!(!out.stderr.is_empty(), "{args:?} lacked a diagnostic");
}

#[test]
fn omitted_targets_preserve_result_order_duplicates_and_eof_alignment() {
    let dir = fixture();
    let args = [
        "--bounded-lines",
        "read.py:2-401",
        "read.py:3-4",
        "gone & lost.py:3-5",
        "read.py:1-1",
        "read.py:2-402",
        "read.py:2-401",
    ];
    let page: Value = serde_json::from_str(&read(&dir, "json", &args)).unwrap();
    let rows = page["results"].as_array().unwrap();
    assert_eq!(page["summary"]["count"], 3);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0], rows[2]);
    assert_eq!(rows[0]["lines"], json!([2, 2]));
    assert_eq!(rows[0]["code"], "second");
    assert_eq!(rows[0]["eof"], true);
    assert_eq!(rows[1]["lines"], json!([1, 1]));
    assert_eq!(rows[1]["eof"], false);
    let issues = page["target_issues"].as_array().unwrap();
    assert_eq!(issues.len(), 3);
    for (issue, (number, file, start, end, kind)) in issues.iter().zip([
        (2, "read.py", 3, 4, "outside_file"),
        (3, "gone & lost.py", 3, 5, "missing_file"),
        (5, "read.py", 2, 402, "range_too_long"),
    ]) {
        assert_eq!(issue["target_number"], number);
        assert_eq!(issue["file"], file);
        assert_eq!(issue["start"], start);
        assert_eq!(issue["end"], end);
        assert_eq!(issue["kind"], kind);
    }
    assert!(issues[0]["message"]
        .as_str()
        .unwrap()
        .contains("last line 2"));
    assert!(issues[2]["message"].as_str().unwrap().contains("400"));
}

#[test]
fn report_each_omission_before_source_and_in_structured_previews() {
    let dir = fixture();
    let text = read(
        &dir,
        "plain",
        &[
            "--bounded-lines",
            "read.py:1-1",
            "read.py:2-2",
            "read.py:1-1",
            "read.py:3-4",
            "gone.py:1-1",
            "read.py:1-2",
        ],
    );
    assert_eq!(
        text.lines().next(),
        Some("Partial extract. Skipped targets (1-based): 4,5"),
        "{text}",
    );
    let args = [
        "--bounded-lines",
        "read.py:1-1",
        "gone & lost.py:1-4",
        "read.py:3-4",
        "read.py:2-402",
        "--dry-run",
    ];
    for format in ["plain", "markdown"] {
        let text = read(&dir, format, &args[..args.len() - 1]);
        let (header, source) = text.split_once("File: read.py").expect(&text);
        for hint in ["gone & lost.py", "3-4", "last line 2", "2-402", "400"] {
            assert!(header.contains(hint), "{hint} missing from {header}");
        }
        assert!(source.contains("first") && !source.contains("second"));
    }
    let xml = read(&dir, "xml", &args);
    let doc = roxmltree::Document::parse(&xml).unwrap();
    let kinds: Vec<_> = doc
        .descendants()
        .filter(|n| n.has_tag_name("kind"))
        .filter_map(|n| n.text())
        .collect();
    assert_eq!(kinds, ["missing_file", "outside_file", "range_too_long"]);
    let numbers: Vec<_> = doc
        .descendants()
        .filter(|n| n.has_tag_name("target_number"))
        .filter_map(|n| n.text())
        .collect();
    assert_eq!(numbers, ["2", "3", "4"]);
    assert!(xml.contains("gone &amp; lost.py") && !xml.contains("<code>"));
    assert!(xml.rfind("<target_issue>").unwrap() < xml.find("<result>").unwrap());
}

#[test]
fn require_explicit_bounded_mode_and_at_least_one_success() {
    let dir = fixture();
    for args in [
        &["read.py:1-1"][..],
        &["--exact-lines", "read.py:1-1"],
        &["--bounded-lines", "--skip-missing", "read.py:1-1"],
    ] {
        reject(&dir, args, 2);
    }
    reject(
        &dir,
        &[
            "--bounded-lines",
            "gone.py:1-1",
            "read.py:3-4",
            "read.py:1-401",
        ],
        1,
    );
}

#[test]
fn hard_errors_still_discard_prior_results_and_recoverable_issues() {
    let dir = fixture();
    let root = dir.path();
    fs::create_dir(root.join(".git")).unwrap();
    fs::write(root.join(".gitignore"), "/ignored.go\n").unwrap();
    for path in ["ignored.go", "excluded.go", "read_test.go"] {
        fs::write(root.join(path), "package keep\n").unwrap();
    }
    fs::write(root.join("invalid.txt"), [0xff]).unwrap();
    fs::write(root.join("large.txt"), vec![b'x'; 256 * 1024 + 1]).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("missing", root.join("dangling")).unwrap();
    for target in [
        "read.py",
        "read.py:bad",
        "read.py:0-1",
        "read.py:2-1",
        ".:1-1",
        "ignored.go:1-1",
        "ignored.go:1-401",
        "excluded.go:1-1",
        "excluded.go:1-401",
        "read_test.go:1-1",
        "invalid.txt:1-1",
        "large.txt:1-1",
        #[cfg(unix)]
        "dangling:1-1",
    ] {
        reject(
            &dir,
            &[
                "--bounded-lines",
                "--ignore",
                "excluded.go",
                "read.py:1-1",
                "read.py:3-4",
                target,
            ],
            1,
        );
    }
}

#[cfg(unix)]
#[test]
fn overlong_range_does_not_mask_a_permission_error() {
    use std::os::unix::fs::PermissionsExt;
    let dir = fixture();
    let path = dir.path().join("denied.py");
    fs::write(&path, "private\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    // Some CI environments run as root and can read mode 000.
    if fs::File::open(&path).is_err() {
        reject(
            &dir,
            &["--bounded-lines", "read.py:1-1", "denied.py:1-401"],
            1,
        );
    }
}
