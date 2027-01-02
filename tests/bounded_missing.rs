//! Only opted-in bounded reads may skip genuinely missing files.
use serde_json::{json, Value};
use std::fs;
use std::process::{Command, Output};
use tempfile::TempDir;

fn run(dir: &TempDir, format: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("RAYON_NUM_THREADS", "2")
        .env_remove("PROBE_NO_GITIGNORE")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["extract", "--format", format])
        .args(args)
        .output()
        .unwrap()
}

fn read(dir: &TempDir, format: &str, args: &[&str]) -> String {
    let out = run(dir, format, args);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn rejected(dir: &TempDir, args: &[&str]) {
    let out = run(dir, "json", args);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "unexpected success for {args:?}");
    assert!(
        !stderr.is_empty() && !stderr.contains("panicked"),
        "{args:?}: {stderr}"
    );
    assert!(out.stdout.is_empty(), "partial output for {args:?}");
}

#[test]
fn one_missing_path_in_sixteen_preserves_order_duplicates_and_eof() {
    let dir = tempfile::tempdir().unwrap();
    let source = (1..=14).map(|n| format!("row {n}\n")).collect::<String>();
    fs::write(dir.path().join("keep.txt"), source).unwrap();
    let mut targets = (1..=14)
        .rev()
        .map(|n| format!("keep.txt:{n}-{n}"))
        .collect::<Vec<_>>();
    targets.insert(6, "lost #1.txt:7-907".into());
    targets.push("keep.txt:14-14".into());
    let mut args = vec!["--bounded-lines"];
    args.extend(targets.iter().map(String::as_str));
    rejected(&dir, &args);
    args.insert(1, "--skip-missing");
    let page: Value = serde_json::from_str(&read(&dir, "json", &args)).unwrap();
    let rows = page["results"].as_array().unwrap();
    assert_eq!(page["summary"]["count"], 15);
    assert_eq!(rows.len(), 15);
    for (row, n) in rows.iter().zip((1..=14).rev().chain([14])) {
        assert_eq!(row["file"], "keep.txt");
        assert_eq!(row["lines"], json!([n, n]));
        assert_eq!(row["code"], format!("row {n}"));
        assert_eq!(row["eof"], n == 14);
    }
    let issues = page["target_issues"].as_array().unwrap();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0]["kind"], "missing_file");
    assert_eq!(issues[0]["file"], "lost #1.txt");
    assert_eq!(issues[0]["start"], 7);
    assert_eq!(issues[0]["end"], 907);
}

#[test]
fn skipped_targets_are_visible_before_source_and_in_dry_runs() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("keep.py"), "before = 0\nvisible = 1\n").unwrap();
    let args = [
        "--bounded-lines",
        "--skip-missing",
        "absent & gone.py:1-3",
        "keep.py:2-900",
        "missing/other.py:4-7",
        "--dry-run",
    ];
    let text = read(&dir, "plain", &args[..args.len() - 1]);
    let (notice, source) = text.split_once("File: keep.py").expect(&text);
    assert!(notice.contains("Skipped missing"), "{text}");
    assert!(notice.contains(r#""absent & gone.py":1-3"#), "{text}");
    assert!(notice.contains(r#""missing/other.py":4-7"#), "{text}");
    assert!(
        source.contains("visible = 1") && !source.contains("before ="),
        "{text}"
    );

    let page: Value = serde_json::from_str(&read(&dir, "json", &args)).unwrap();
    assert_eq!(page["target_issues"][0]["file"], "absent & gone.py");
    assert_eq!(page["target_issues"][1]["file"], "missing/other.py");
    assert_eq!(page["results"][0]["lines"], json!([2, 2]));
    assert_eq!(page["results"][0]["eof"], true);
    assert!(page["results"][0].get("code").is_none());

    let xml = read(&dir, "xml", &args);
    assert_eq!(xml.matches("<target_issue>").count(), 2);
    assert!(xml.contains("<file>absent &amp; gone.py</file>"), "{xml}");
    assert!(xml.contains("<start>1</start><end>3</end>"), "{xml}");
    assert!(xml.contains("<kind>missing_file</kind>"), "{xml}");
    assert!(
        xml.contains("<eof>true</eof>") && !xml.contains("visible ="),
        "{xml}"
    );
}

#[test]
fn skip_missing_requires_bounded_lines_and_at_least_one_success() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("keep.py"), "ok = True\n").unwrap();
    rejected(&dir, &["--skip-missing", "keep.py:1-1"]);
    for conflict in [
        "--exact-lines",
        "--from-clipboard",
        "--diff",
        "--input-file=keep.py",
    ] {
        for bounded in [false, true] {
            let mut args = vec![conflict, "--skip-missing", "keep.py:1-1"];
            if bounded {
                args.push("--bounded-lines");
            }
            let out = run(&dir, "json", &args);
            assert_eq!(out.status.code(), Some(2), "{args:?}");
            assert!(out.stdout.is_empty());
        }
    }
    rejected(
        &dir,
        &[
            "--bounded-lines",
            "--skip-missing",
            "gone.py:1-2",
            "other.py:2-3",
        ],
    );
    let targets = ["--bounded-lines", "--skip-missing", "keep.py:1-9"];
    assert_eq!(
        read(&dir, "json", &targets),
        read(&dir, "json", &["--bounded-lines", "keep.py:1-9"])
    );
}

#[test]
fn other_errors_still_reject_the_entire_batch() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join(".git")).unwrap();
    fs::write(dir.path().join(".gitignore"), "/ignored.go\n").unwrap();
    for name in ["keep.go", "ignored.go", "keep_test.go", "excluded.go"] {
        fs::write(dir.path().join(name), "package keep\n").unwrap();
    }
    fs::write(dir.path().join("invalid.txt"), [0xff]).unwrap();
    fs::write(dir.path().join("wide.txt"), vec![b'x'; 256 * 1024 + 1]).unwrap();
    for target in [
        "ignored.go:1-1",
        "keep_test.go:1-1",
        "excluded.go:1-1",
        "invalid.txt:1-1",
        "wide.txt:1-1",
        "keep.go:2-3",
        "keep.go:1-1:bad",
        "absent.go:0-1",
        "absent.go:2-1",
        "absent.go:1-401x",
        "keep.go:2-902",
        "absent.go",
    ] {
        rejected(
            &dir,
            &[
                "--bounded-lines",
                "--skip-missing",
                "--ignore",
                "excluded.go",
                "gone.go:1-2",
                "keep.go:1-1",
                target,
            ],
        );
    }
}

#[cfg(unix)]
#[test]
fn a_dangling_link_is_not_a_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("keep.txt"), "present\n").unwrap();
    std::os::unix::fs::symlink("absent", dir.path().join("link")).unwrap();
    for target in ["link:1-1", "link/:1-1", "link/child.txt:1-1"] {
        rejected(
            &dir,
            &["--bounded-lines", "--skip-missing", "keep.txt:1-1", target],
        );
    }
    std::os::unix::fs::symlink(".", dir.path().join("alias")).unwrap();
    let text = read(
        &dir,
        "plain",
        &[
            "--bounded-lines",
            "--skip-missing",
            "keep.txt:1-1",
            "alias/absent:1-2",
        ],
    );
    assert!(text.contains("Skipped missing") && text.contains("present"));
}

#[cfg(unix)] // '>' is not a valid Windows filename character.
#[test]
fn xml_keeps_terminators_in_paths_and_code_inside_cdata() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("keep.txt"), "a]]>b\n").unwrap();
    let xml = read(
        &dir,
        "xml",
        &[
            "--bounded-lines",
            "--skip-missing",
            "--keep-input",
            "keep.txt:1-1",
            "absent]]>.txt:1-3",
        ],
    );
    assert!(xml.contains("a]]]]><![CDATA[>b"), "{xml}");
    assert!(xml.contains("absent]]]]><![CDATA[>.txt:1-3"), "{xml}");
}
