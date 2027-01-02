//! Exercise literal range parsing, streaming limits and rendering through the CLI.
use serde_json::{json, Value};
use std::fs;
use std::io::{Seek, SeekFrom, Write};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run(dir: &TempDir, format: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("RAYON_NUM_THREADS", "2")
        .env_remove("PROBE_DEBUG")
        .env_remove("PROBE_NO_GITIGNORE")
        .env_remove("DEBUG")
        .args(["extract", "-o", format])
        .args(args)
        .output()
        .unwrap()
}

fn results(dir: &TempDir, args: &[&str]) -> Vec<Value> {
    let out = run(dir, "json", args);
    assert!(
        out.status.success(),
        "{args:?} {:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let page: Value = serde_json::from_slice(&out.stdout).unwrap();
    page["results"].as_array().unwrap().clone()
}

fn rejected(dir: &TempDir, args: &[&str]) -> String {
    let out = run(dir, "json", args);
    let error = String::from_utf8(out.stderr).unwrap();
    assert!(!out.status.success(), "unexpected success for {args:?}");
    assert!(
        !error.is_empty() && !error.contains("panicked"),
        "{args:?} {error}"
    );
    assert!(out.stdout.is_empty(), "partial JSON response for {args:?}");
    error
}

#[test]
fn bounded_read_preserves_start_and_reports_each_actual_end() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("file name.py"),
        "def f():\r\n    x = 1\r\n    return x\r\n",
    )
    .unwrap();
    fs::write(dir.path().join("other.rs"), "skip\n\nlast").unwrap();
    let rows = results(
        &dir,
        &[
            "--bounded-lines",
            "other.rs:2-20",
            "file name.py:2-2",
            "file name.py:1-3",
        ],
    );
    assert_eq!(rows.len(), 3);
    let middle = &rows[1];
    assert_eq!(middle["lines"], json!([2, 2]));
    assert_eq!(middle["code"], "    x = 1");
    assert_eq!(middle["eof"], false);
    let tail = &rows[0];
    assert_eq!(tail["lines"], json!([2, 3]));
    assert_eq!(tail["code"], "\nlast");
    assert_eq!(tail["eof"], true);

    assert_eq!(rows[2]["lines"], json!([1, 3]));
    assert_eq!(rows[2]["eof"], true);
    assert_eq!(rows[2]["code"], "def f():\n    x = 1\n    return x");
    let out = run(&dir, "plain", &["--bounded-lines", "file name.py:2-80"]);
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("2-3") && text.contains("EOF"), "{text}");
    assert!(!text.contains("def f()"), "{text}");
}

#[test]
fn bounded_dry_run_reports_the_available_interval_without_code() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a.ts"), "first\nsecond\n").unwrap();
    let args = ["--dry-run", "--bounded-lines", "a.ts:2-8"];
    let rows = results(&dir, &args);
    assert_eq!(rows[0]["lines"], json!([2, 2]));
    assert_eq!(rows[0]["eof"], true);
    assert!(rows[0].get("code").is_none());
    let out = run(&dir, "xml", &args);
    assert!(out.status.success());
    let xml = String::from_utf8(out.stdout).unwrap();
    assert!(
        xml.contains("<end>2</end>") && xml.contains("<eof>true</eof>"),
        "{xml}"
    );
    assert!(!xml.contains("second"), "{xml}");
}

#[test]
fn strict_overshoot_gives_a_reusable_target_only_while_start_is_valid() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file name.py");
    fs::write(&path, "one\ntwo\nthree\n").unwrap();
    let target = "file name.py:2-3";
    let msg = rejected(&dir, &["--exact-lines", "file name.py:2-4"]);
    assert!(msg.contains("last line 3") && msg.contains(target), "{msg}");
    let strict = results(&dir, &["--exact-lines", target]);
    assert_eq!(strict[0]["code"], "two\nthree");
    assert!(strict[0].get("eof").is_none());
    let nested = results(&dir, &["--exact-lines", "file name.py:3-3", target]);
    assert_eq!(nested.len(), 2);
    assert_eq!(nested[0]["lines"], json!([3, 3]));
    assert_eq!(nested[1]["lines"], json!([2, 3]));

    // A stale address cannot silently turn into a different source location.
    fs::write(&path, "one\n").unwrap();
    for mode in ["--bounded-lines", "--exact-lines"] {
        let msg = rejected(&dir, &[mode, target]);
        assert!(
            msg.contains("last line 1") && !msg.contains("Retry with"),
            "{msg}"
        );
    }
    fs::write(&path, "").unwrap();
    rejected(&dir, &["--bounded-lines", "file name.py:1-40"]);
}

#[test]
fn absolute_and_relative_literals_share_the_same_gitignore_policy() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join(".git")).unwrap();
    fs::write(dir.path().join(".gitignore"), "/generated.js\n").unwrap();
    let path = dir.path().join("generated.js");
    fs::write(&path, "let x = 3;\n").unwrap();
    let absolute = format!("{}:1-1", path.display());
    for mode in ["--exact-lines", "--bounded-lines"] {
        for target in ["generated.js:1-1", absolute.as_str()] {
            let msg = rejected(&dir, &[mode, target]);
            assert!(msg.contains("File excluded by .gitignore"), "{msg}");
            assert!(!msg.contains("parent directory"), "{msg}");
        }
        let rows = results(&dir, &[mode, "--no-gitignore", &absolute]);
        assert_eq!(rows[0]["code"], "let x = 3;");
        rejected(
            &dir,
            &[
                mode,
                "--no-gitignore",
                "--ignore",
                "generated.js",
                &absolute,
            ],
        );
    }
}

#[test]
fn nested_reads_explain_ignored_parents_without_disclosing_paths_or_rules() {
    let repo = tempfile::tempdir().unwrap();
    fs::create_dir(repo.path().join(".git")).unwrap();
    fs::write(repo.path().join(".gitignore"), "/installed-*/\n").unwrap();
    fs::write(repo.path().join("visible.go"), "package visible\n").unwrap();
    let visible = format!("{}:1-1", repo.path().join("visible.go").display());
    let parent = repo.path().join("installed-fixture");
    fs::create_dir(&parent).unwrap();
    let cwd = tempfile::tempdir_in(parent).unwrap();
    fs::write(cwd.path().join("a.go"), "package sample\n").unwrap();
    fs::write(cwd.path().join("a_test.go"), "package sample\n").unwrap();
    let target = "a.go:1-1";
    for mode in ["--bounded-lines", "--exact-lines"] {
        let msg = rejected(&cwd, &[mode, &visible, target]);
        assert!(msg.contains("File excluded by .gitignore"), "{msg}");
        // Windows canonicalization can add a verbatim path prefix. A
        // different canonical spelling gets the generic alias refusal.
        #[cfg(unix)]
        for expected in ["repository root", "parent directory", "working directory"] {
            assert!(msg.contains(expected), "{msg}");
        }
        assert!(!msg.contains("--no-gitignore"), "{msg}");
        assert!(!msg.contains("installed-"), "{msg}");
        assert!(!msg.contains("package visible"), "{msg}");
        let rows = results(&cwd, &[mode, "--no-gitignore", target]);
        assert_eq!(rows[0]["code"], "package sample");

        let test = rejected(&cwd, &[mode, "a_test.go:1-1"]);
        let custom = rejected(&cwd, &[mode, "--ignore", "a.go", target]);
        assert!(test.contains("--allow-tests"), "{test}");
        assert!(custom.contains("ignore pattern"), "{custom}");
        for other in [test, custom] {
            assert!(!other.contains("--no-gitignore"), "{other}");
        }
    }
}

#[test]
fn token_work_on_long_lines_never_splits_returned_source() {
    let dir = tempfile::tempdir().unwrap();
    let text = format!("x{}end", "€".repeat(5400));
    fs::write(dir.path().join("large.txt"), &text).unwrap();
    for mode in ["--bounded-lines", "--exact-lines"] {
        let args = [mode, "large.txt:1-1"];
        let out = run(&dir, "json", &args);
        assert!(out.status.success());
        let page: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(page["results"][0]["code"], text);
        assert_eq!(page["summary"]["tokens_estimated"], true);
        assert_eq!(page["summary"]["total_bytes"], text.len());
        for (format, marker) in [("plain", "(estimated)"), ("xml", "<tokens_estimated>true")] {
            let out = run(&dir, format, &args);
            assert!(out.status.success());
            let rendered = String::from_utf8(out.stdout).unwrap();
            assert!(rendered.contains(marker));
            assert!(rendered.contains(&text));
        }
    }
}

#[test]
fn a_removed_file_reports_a_stale_target() {
    let dir = tempfile::tempdir().unwrap();
    for mode in ["--exact-lines", "--bounded-lines"] {
        let error = rejected(&dir, &[mode, "missing.rs:429-500"]);
        assert!(error.contains("File not found. Search again"), "{error}");
    }
}

#[cfg(unix)]
#[test]
fn parent_components_cannot_hide_an_excluded_symlink_name() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let file = outside.path().join("source.txt");
    fs::write(&file, "fixture").unwrap();
    for child in [".git", "sub", "ignored"] {
        fs::create_dir(dir.path().join(child)).unwrap();
    }
    fs::write(dir.path().join(".gitignore"), "/ignored/\n").unwrap();
    std::os::unix::fs::symlink(&file, dir.path().join("ignored/link.txt")).unwrap();
    std::os::unix::fs::symlink("ignored", dir.path().join("alias")).unwrap();
    let target = "sub/../ignored/link.txt:1-1";
    for mode in ["--exact-lines", "--bounded-lines"] {
        let alias = "alias/link.txt:1-1";
        assert!(rejected(&dir, &[mode, alias]).contains(".gitignore"));
        assert!(rejected(
            &dir,
            &[mode, "--no-gitignore", "--ignore", "ignored/*.txt", alias]
        )
        .contains("ignore pattern"));
        assert!(rejected(&dir, &[mode, target]).contains(".gitignore"));
        assert!(rejected(
            &dir,
            &[mode, "--no-gitignore", "--ignore", "ignored/*.txt", target]
        )
        .contains("ignore pattern"));
        let rows = results(&dir, &[mode, "--no-gitignore", target]);
        assert_eq!(rows[0]["code"], "fixture");
    }
}

#[test]
fn a_file_exception_cannot_restore_an_excluded_parent_directory() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join(".git")).unwrap();
    let subdir = dir.path().join("ignored");
    fs::create_dir(&subdir).unwrap();
    fs::write(subdir.join("allow.txt"), "allowed\n").unwrap();
    let rules = dir.path().join(".gitignore");
    let target = "ignored/allow.txt:1-1";
    fs::write(&rules, "/ignored/\n!/ignored/allow.txt\n").unwrap();
    rejected(&dir, &["--bounded-lines", target]);
    fs::write(subdir.join(".gitignore"), "!allow.txt\n").unwrap();
    fs::write(&rules, "/ignored/\n").unwrap();
    rejected(&dir, &["--exact-lines", target]);

    // Excluding only directory contents permits the nested exception.
    fs::write(&rules, "/ignored/*\n").unwrap();
    let rows = results(&dir, &["--bounded-lines", target]);
    assert_eq!(rows[0]["code"], "allowed");
    rejected(&dir, &["--bounded-lines", "--ignore", "*.txt", target]);
    let absolute = format!("{}:1-1", subdir.join("allow.txt").display());
    rejected(
        &dir,
        &["--bounded-lines", "--ignore", "ignored/*.txt", &absolute],
    );
}

#[test]
fn invalid_or_filtered_targets_cannot_silently_disappear_from_a_batch() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a.go"), "package a\n").unwrap();
    fs::write(dir.path().join("a_test.go"), "package a_test\n").unwrap();
    for mode in ["--exact-lines", "--bounded-lines"] {
        for target in [
            "missing.go:1-2",
            "a_test.go:1-1",
            "a.go:5-6",
            "a.go:2-x",
            "a.go:1-1:2",
        ] {
            rejected(&dir, &[mode, "a.go:1-1", target]);
        }
    }
    let rows = results(&dir, &["--bounded-lines", "--allow-tests", "a_test.go:1-2"]);
    assert_eq!(rows[0]["code"], "package a_test");

    let absolute = format!("{}:1-1", dir.path().join("a.go").display());
    for target in ["a.go:1-1", absolute.as_str()] {
        rejected(&dir, &["--bounded-lines", "--ignore", "a.go", target]);
    }
}

#[test]
fn bounded_reads_require_unambiguous_ranges_and_a_single_input_mode() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a.rs"), "fn main() {}\n").unwrap();
    rejected(&dir, &["--bounded-lines"]);
    for target in [
        "a.rs",
        "a.rs#main",
        "a.rs:1",
        "a.rs:0-1",
        "a.rs:2-1",
        "*.rs:1-1",
    ] {
        rejected(&dir, &["--bounded-lines", target]);
    }
    for flag in ["--exact-lines", "--diff", "--input-file=a.rs"] {
        rejected(&dir, &["--bounded-lines", flag, "a.rs:1-1"]);
    }
}

#[test]
fn byte_limit_applies_to_each_raw_range_including_crlf() {
    let dir = tempfile::tempdir().unwrap();
    let source = format!("{}\r\n", "x".repeat(254)).repeat(1024);
    assert_eq!(source.len(), 256 * 1024);
    // One more byte exceeds the limit even though normalized output would fit.
    fs::write(dir.path().join("data.txt"), format!("{source}z")).unwrap();
    let normalized = source.lines().collect::<Vec<_>>().join("\n");
    for mode in ["--bounded-lines", "--exact-lines"] {
        let rows = results(&dir, &[mode, "data.txt:1025-1025", "data.txt:1-1024"]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["code"], "z");
        assert_eq!(rows[1]["lines"], json!([1, 1024]));
        assert_eq!(rows[1]["code"], normalized);
        let err = rejected(&dir, &[mode, "data.txt:1025-1025", "data.txt:1-1025"]);
        assert!(
            err.contains("Target 2 (1-1025)") && err.contains("256 KiB"),
            "{err}"
        );
        assert!(
            err.contains("Read 1-1024 first") && err.contains("line 1025"),
            "{err}"
        );
    }
}

#[test]
fn at_the_byte_limit_an_overshoot_is_still_eof() {
    let dir = tempfile::tempdir().unwrap();
    let source = format!("{}\n", "x".repeat(255)).repeat(1024);
    fs::write(dir.path().join("data.txt"), &source).unwrap();
    let target = "data.txt:1-2000";
    let rows = results(&dir, &["--bounded-lines", target]);
    assert_eq!(rows[0]["eof"], true);
    assert_eq!(rows[0]["code"], source.trim_end());
    let err = rejected(&dir, &["--exact-lines", target]);
    assert!(err.contains("last line 1024"), "{err}");
}

#[test]
fn report_a_single_oversized_line_without_a_futile_retry() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("data.txt"),
        format!("first\n{}", "x".repeat(256 * 1024 + 1)),
    )
    .unwrap();
    for mode in ["--bounded-lines", "--exact-lines"] {
        let err = rejected(&dir, &[mode, "data.txt:1-1", "data.txt:2-2"]);
        assert!(
            err.contains("Target 2 (2-2)") && err.contains("line 2 alone exceeds 256 KiB"),
            "{err}"
        );
        assert!(!err.contains("continue"), "{err}");
    }
}

#[test]
fn mixed_line_endings_preserve_blank_rows_and_lone_carriage_returns() {
    let dir = tempfile::tempdir().unwrap();
    let source = "abc\r\r\n\n\r\n".repeat(201) + "last\r";
    fs::write(dir.path().join("data.txt"), &source).unwrap();
    for mode in ["--bounded-lines", "--exact-lines"] {
        let rows = results(&dir, &[mode, "data.txt:1-603", "data.txt:1-604"]);
        let lines = source.lines().collect::<Vec<_>>();
        assert_eq!(rows[0]["code"], lines[..603].join("\n"));
        assert_eq!(rows[1]["code"], lines.join("\n"));
    }
}

#[test]
fn bounded_overshoot_never_relaxes_byte_or_prefix_limits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data.txt");
    fs::write(&path, vec![b'x'; 256 * 1024 + 1]).unwrap();
    let err = rejected(&dir, &["--bounded-lines", "data.txt:1-999"]);
    assert!(err.contains("256 KiB"), "{err}");
    let mut large = fs::File::create(&path).unwrap();
    large.seek(SeekFrom::Start(16 * 1024 * 1024)).unwrap();
    large.write_all(b"\nshort\n").unwrap();
    drop(large);
    for policy in [
        vec!["--bounded-lines"],
        vec!["--bounded-lines", "--keep-going"],
    ] {
        let mut args = policy;
        args.push("data.txt:2-999");
        let err = rejected(&dir, &args);
        assert!(err.contains("Range starts beyond 16 MiB"), "{err}");
    }
}

#[test]
fn byte_limit_only_suggests_a_continuation_within_the_prefix_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data.txt");
    for delta in [0, 1] {
        let mut file = fs::File::create(&path).unwrap();
        file.seek(SeekFrom::Start(16 * 1024 * 1024 - 256 * 1024 - 1 + delta))
            .unwrap();
        file.write_all(b"\n").unwrap();
        file.write_all(&vec![b'x'; 256 * 1024 - 1]).unwrap();
        file.write_all(b"\nz").unwrap();
        drop(file);
        let err = rejected(&dir, &["--bounded-lines", "data.txt:2-3"]);
        let next = ["--bounded-lines", "data.txt:3-3"];
        if delta == 0 {
            assert!(err.contains("continue at line 3"), "{err}");
            assert_eq!(results(&dir, &next)[0]["code"], "z");
        } else {
            assert!(
                err.contains("Line 3 starts beyond") && !err.contains("continue"),
                "{err}"
            );
            assert!(rejected(&dir, &next).contains("Range starts beyond 16 MiB"));
        }
    }
}

#[test]
fn oversized_utf8_is_a_size_error_and_batches_fail_without_output() {
    let dir = tempfile::tempdir().unwrap();
    let mut text = "x".repeat(256 * 1024 - 1);
    text.push('胃');
    fs::write(dir.path().join("unicode.txt"), text).unwrap();
    for flag in ["--bounded-lines", "--exact-lines"] {
        let message = rejected(&dir, &[flag, "unicode.txt:1-1"]);
        assert!(message.contains("256 KiB"), "{message}");
        let out = run(&dir, "plain", &[flag, "unicode.txt:1-1"]);
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
    }
}

#[test]
fn keep_valid_ignore_patterns_and_local_excludes() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join(".git/info")).unwrap();
    fs::write(dir.path().join(".git/info/exclude"), "/local.txt\n").unwrap();
    fs::write(dir.path().join(".gitignore"), "bad{glob\n/hidden.txt\n").unwrap();
    for name in ["local.txt", "visible.txt", "hidden.txt"] {
        fs::write(dir.path().join(name), "sample\n").unwrap();
    }
    rejected(&dir, &["--bounded-lines", "hidden.txt:1-1"]);
    for mode in ["--bounded-lines", "--exact-lines"] {
        let msg = rejected(&dir, &[mode, "local.txt:1-1"]);
        #[cfg(unix)]
        assert!(msg.contains(".git/info/exclude"), "{msg}");
        #[cfg(windows)]
        assert!(
            msg.contains(".git/info/exclude") || msg.contains("File excluded by .gitignore"),
            "{msg}"
        );
        assert!(!msg.contains("parent directory"), "{msg}");
    }
    let visible = results(&dir, &["--bounded-lines", "visible.txt:1-1"]);
    assert_eq!(visible[0]["code"], "sample");
}

#[test]
fn regular_exclusions_do_not_blame_the_working_directory() {
    let repo = tempfile::tempdir().unwrap();
    let child = repo.path().join("sub");
    fs::create_dir(&child).unwrap();
    fs::write(child.join("file.txt"), "sample").unwrap();
    let target = "sub/file.txt:1-1";
    for git in [false, true] {
        if git {
            fs::create_dir(repo.path().join(".git")).unwrap();
        }
        for rule in [repo.path().join(".gitignore"), child.join(".gitignore")] {
            fs::write(
                &rule,
                if rule.starts_with(&child) {
                    "/file.txt\n"
                } else {
                    "/sub/\n"
                },
            )
            .unwrap();
            let msg = rejected(&repo, &["--bounded-lines", target]);
            assert!(msg.ends_with("File excluded by .gitignore\n"), "{msg}");
            fs::remove_file(rule).unwrap();
        }
    }
}

#[cfg(unix)]
#[test]
fn an_ignored_alias_target_does_not_disclose_another_repository() {
    let source = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    fs::create_dir_all(repo.path().join(".git/info")).unwrap();
    fs::write(repo.path().join(".git/info/exclude"), "/excluded.txt\n").unwrap();
    let file = repo.path().join("excluded.txt");
    fs::write(&file, "sample").unwrap();
    std::os::unix::fs::symlink(file, source.path().join("alias.txt")).unwrap();
    for mode in ["--bounded-lines", "--exact-lines"] {
        let msg = rejected(&source, &[mode, "alias.txt:1-1"]);
        assert!(msg.ends_with("File excluded by .gitignore\n"), "{msg}");
        assert!(!msg.contains("excluded.txt"), "{msg}");
    }
}

#[cfg(unix)]
#[test]
fn a_global_rule_is_distinct_from_a_repository_rule() {
    let repo = tempfile::tempdir().unwrap();
    fs::create_dir(repo.path().join(".git")).unwrap();
    fs::write(repo.path().join("sample.txt"), "sample").unwrap();
    let home = tempfile::tempdir().unwrap();
    let excludes = home.path().join("global-ignore");
    fs::write(&excludes, "sample.txt\n").unwrap();
    let config = home.path().join(".gitconfig");
    fs::write(
        &config,
        format!("[core]\nexcludesFile = {}\n", excludes.display()),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(repo.path())
        .env("HOME", home.path())
        .env("GIT_CONFIG_GLOBAL", config)
        .env_remove("PROBE_NO_GITIGNORE")
        .env_remove("PROBE_DEBUG")
        .args(["extract", "--bounded-lines", "sample.txt:1-1"])
        .output()
        .unwrap();
    let message = String::from_utf8(out.stderr).unwrap();
    assert!(!out.status.success() && out.stdout.is_empty());
    assert!(message.contains("global Git excludes"), "{message}");
    assert!(!message.contains("global-ignore"), "{message}");
}
