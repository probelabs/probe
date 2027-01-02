use probe_code::search::search_tokens::count_tokens;
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};
use tempfile::tempdir;

fn run(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root)
        .env("HOME", root)
        .env("NO_COLOR", "1")
        .env_remove("PROBE_NO_GITIGNORE")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .arg("search")
        .args(args)
        .output()
        .unwrap()
}

fn reply(root: &Path, args: &[&str]) -> String {
    let out = run(root, args);
    assert!(out.status.success(), "{args:?} {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn reports_independent_line_search_errors_in_one_response() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("index.js"), "call()\n").unwrap();
    let out = run(root, &["--regex", r"call\\(", "index.js", "index.d.cts"]);
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    let error = String::from_utf8(out.stderr).unwrap();
    for detail in [
        "Invalid line regex",
        "unclosed group",
        "index.d.cts",
        "No files searched",
    ] {
        assert_eq!(error.matches(detail).count(), 1, "{error}");
    }
    let out = run(
        root,
        &[
            "--regex",
            "(",
            ".",
            "lib/*.ts",
            "--include",
            "!bad",
            "--ignore",
            "[",
        ],
    );
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    let error = String::from_utf8(out.stderr).unwrap();
    for detail in [
        "Invalid line regex",
        "relative globs",
        "positive file glob",
        "Invalid --ignore pattern",
    ] {
        assert!(error.contains(detail), "{error}");
    }
}

#[test]
fn combines_overlapping_context_and_numbers_the_actual_matches() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::write(
        root.join("file.rs"),
        "before\na()\n\nb()\nend\nunused\nmore\na()\n",
    )
    .unwrap();
    let text = reply(root, &["--regex", r"^(a|b)\(", "-B1", "-A", "1"]);
    assert_eq!(
        text,
        "File: file.rs\n1- before\n2: a()\n3- \n4: b()\n5- end\n...\n7- more\n8: a()\n"
    );
    assert_eq!(
        reply(root, &["A()", "-C0"]),
        "File: file.rs\n2: a()\n...\n8: a()\n"
    );
    assert_eq!(
        reply(root, &["A() OR b()", "--exact", "-C0"]),
        "No matching lines.\n"
    );
}

#[test]
fn respects_scopes_aliases_ignores_and_explicit_test_files() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("in scope")).unwrap();
    for file in [
        "in scope/a.py",
        "in scope/b.rs",
        "outside.rs",
        "in scope/thing_test.go",
        "in scope/skip.py",
    ] {
        fs::write(root.join(file), "needle\n").unwrap();
    }
    fs::write(root.join("in scope/.gitignore"), "skip.py\n").unwrap();
    let text = reply(root, &["needle", "in scope", "-C0", "-l", "py"]);
    assert_eq!(text.replace('\\', "/"), "File: in scope/a.py\n1: needle\n");
    let text = reply(
        root,
        &["--regex", "needle", "in scope/b.rs", "in scope", "-l", "rs"],
    );
    assert_eq!(text.replace('\\', "/"), "File: in scope/b.rs\n1: needle\n");
    let text = reply(root, &["needle", "in scope", "--ignore", "b.rs", "-C", "0"]);
    assert!(
        !text.contains("b.rs") && !text.contains("outside") && !text.contains("thing_test"),
        "{text}"
    );
    assert!(reply(root, &["needle", "in scope/thing_test.go", "-C0"]).contains("thing_test.go"));
    let out = run(root, &["needle", "in scope/a.py", "-C0", "-l", "rs"]);
    assert!(!out.status.success() && out.stdout.is_empty(), "{out:?}");
}

#[test]
fn stable_order_with_per_file_and_global_match_limits() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    for i in (0..40).rev() {
        fs::write(root.join(format!("mod{i:02}.go")), "a\nhit\nb\nhit\n").unwrap();
    }
    let opt = ["hit", "-A1", "--max-results", "2", "--per-file", "1"];
    let text = reply(root, &opt);
    assert!(
        text.starts_with("File: mod00.go\n2: hit\n3- b\nFile: mod01.go\n2: hit\n3- b\n"),
        "{text}"
    );
    assert!(text.contains("omitted") && text.matches(": hit").count() == 2);
    assert_eq!(text, reply(root, &opt));
}

#[test]
fn checks_full_reply_with_short_and_long_unicode_input() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::write(
        root.join("a.py"),
        format!("{}\r\nΣ = 2\r\n", "word ".repeat(4000)),
    )
    .unwrap();
    for cap in ["32", "44", "120", "5000", "10000"] {
        let text = reply(root, &["σ", "-B1", "--max-tokens", cap]);
        assert!(
            count_tokens(&text) <= cap.parse::<usize>().unwrap(),
            "{text}"
        );
        if cap == "44" || cap == "120" {
            assert!(
                text.contains("2: Σ = 2") && text.contains("omitted"),
                "{text}"
            );
        }
        if cap == "10000" {
            assert!(text.ends_with("2: Σ = 2\n"), "{text}");
        }
    }
    assert_eq!(
        reply(root, &["σ", "-C0", "--max-bytes", "64"]),
        "File: a.py\n2: Σ = 2\n"
    );
}

#[test]
fn invalid_arguments_do_not_fall_through_to_wider_search() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("other.go"), "needle\n").unwrap();
    for args in [
        &["needle", "missing", ".", "-C0"][..],
        &["needle", "--graph", "-C0"],
        &["needle", "-C0", "--session", "new"],
        &["needle", "--regex", "--exact"],
        &["needle", "-C0", "--format", "json"],
        &["needle", "-C0", "-A2"],
        &["(", "--regex"],
        &["needle", "--per-file", "0"],
        &["needle", "--regex", "--max-tokens", "0"],
    ] {
        let out = run(root, args);
        assert!(
            !out.status.success() && out.stdout.is_empty(),
            "{args:?} {out:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn directories_do_not_follow_symbolic_links() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("in")).unwrap();
    fs::create_dir(root.join("out")).unwrap();
    fs::write(root.join("in/a.rs"), "needle inside\n").unwrap();
    fs::write(root.join("out/b.rs"), "needle outside\n").unwrap();
    std::os::unix::fs::symlink(root.join("out"), root.join("in/link")).unwrap();
    let text = reply(root, &["needle", "in", "-C0"]);
    assert!(text.contains("inside") && !text.contains("outside"));
    assert!(!run(root, &["needle", "in/link/", "-C0"]).status.success());
}

#[test]
fn reserves_a_visible_hit_when_context_and_notice_do_not_fit_together() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("a.rs"), "hit\nhit\n").unwrap();
    let opts = ["hit", "-C0", "--max-results", "1", "--max-bytes", "64"];
    let text = reply(root, &opts);
    assert!(
        text.starts_with("File: a.rs\n1: hit\n") && text.contains("omitted") && text.len() <= 64,
        "{text}"
    );
    fs::write(
        root.join("a.rs"),
        "left row 1\nleft row 2\nleft row 3\nleft 4\nhit\nhit\n",
    )
    .unwrap();
    let text = reply(
        root,
        &["hit", "-B4", "--max-results", "1", "--max-bytes", "80"],
    );
    assert!(
        text.contains("5: hit") && text.contains("omitted") && text.len() <= 80,
        "{text}"
    );
    fs::write(root.join("a.rs"), "hit".repeat(500)).unwrap();
    let text = reply(root, &opts);
    assert!(
        text.contains("File: a.rs")
            && text.contains("Match at line 1")
            && text.contains("omitted")
            && text.len() <= 64,
        "{text}"
    );
}

#[test]
fn an_exhausted_budget_alone_does_not_prove_more_matches_exist() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("a.rs"), "hit\n").unwrap();
    for i in 0..18 {
        fs::write(root.join(format!("b{i}.rs")), "other\n").unwrap();
    }
    let text = reply(root, &["hit", "-C0", "--max-results", "1"]);
    assert_eq!(text, "File: a.rs\n1: hit\n");
}

#[test]
fn ignore_patterns_apply_to_each_root_and_the_union() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("foo")).unwrap();
    fs::write(root.join("foo/thing.rs"), "hit excluded\n").unwrap();
    fs::write(root.join("foo/other.rs"), "hit visible\n").unwrap();
    for scope in [vec!["foo"], vec!["foo", "foo/thing.rs"], vec![".", "foo"]] {
        let mut args = vec!["hit", "-C0", "--ignore", "foo/thing.rs"];
        args.extend(scope);
        let text = reply(root, &args);
        assert!(
            text.contains("visible") && !text.contains("excluded"),
            "{text}"
        );
    }
    let bad = run(root, &["hit", "-C0", "--ignore", "["]);
    assert!(!bad.status.success() && bad.stdout.is_empty(), "{bad:?}");
}

#[test]
fn a_failed_line_search_does_not_suggest_a_filter_that_would_be_literal() {
    let tmp = tempdir().unwrap();
    for args in [
        &["name", "--regex", "--path", "private-path"][..],
        &["name", "-p", "private-path", "-C0"],
        &["name", "--file", "private-path", "--before-context=2"],
    ] {
        let err = run(tmp.path(), args);
        let msg = String::from_utf8(err.stderr).unwrap();
        assert_eq!(err.status.code(), Some(2));
        assert!(
            msg.contains("Line search takes paths separately")
                && !msg.contains("filename:FILE.ext")
                && !msg.contains("private-path"),
            "{msg}"
        );
    }
}

#[test]
fn a_language_filter_never_silently_widens_the_walk() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("a.RS"), "hit Rust\n").unwrap();
    fs::write(root.join("b.py"), "hit Python\n").unwrap();
    for scope in [".", "b.py"] {
        let bad = run(root, &["hit", "-C0", "-l", "russt", scope]);
        assert!(!bad.status.success() && bad.stdout.is_empty());
        assert!(String::from_utf8(bad.stderr)
            .unwrap()
            .contains("--language"));
    }
    let text = reply(root, &["hit", "-C0", "-l", "rs"]);
    assert!(
        text.contains("hit Rust") && !text.contains("hit Python"),
        "{text}"
    );
}

#[test]
fn overlapping_roots_outside_the_working_directory_share_exclusions() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("src/nested")).unwrap();
    fs::create_dir(root.join("work")).unwrap();
    fs::write(root.join("src/nested/a.rs"), "hit excluded\n").unwrap();
    fs::write(root.join("src/b.rs"), "hit visible\n").unwrap();
    let text = reply(
        &root.join("work"),
        &[
            "hit",
            "-C0",
            "--ignore",
            "nested/a.rs",
            "../src/nested/a.rs",
            "../src/nested",
            "../src",
        ],
    );
    assert!(
        text.contains("visible") && !text.contains("excluded"),
        "{text}"
    );
}

#[test]
fn an_oversized_hit_keeps_its_address_and_counts_towards_limits() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("a.rs"), format!("hit {}\nhit\n", "x".repeat(500))).unwrap();
    let mut args = vec!["hit", "-C0", "--max-bytes", "80"];
    let text = reply(root, &args);
    assert_eq!(text, "File: a.rs\nMatch at line 1\n2: hit\n... omitted\n");
    args.extend(["--max-results", "1"]);
    assert_eq!(
        reply(root, &args),
        "File: a.rs\nMatch at line 1\n... omitted\n"
    );
}

#[test]
fn clipped_trailing_context_stops_at_the_first_missing_line() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::write(
        root.join("a.rs"),
        format!("hit\n{}\nhit\n", "x".repeat(500)),
    )
    .unwrap();
    fs::write(root.join("b.rs"), "hit\n").unwrap();
    let text = reply(root, &["hit", "-A1", "--max-bytes", "80"]);
    assert_eq!(text, "File: a.rs\n1: hit\n... omitted\n");
}

#[test]
fn skipped_files_cannot_turn_a_partial_scan_into_a_definitive_miss() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("a.rs"), "hit\n").unwrap();
    fs::write(root.join("b.rs"), [0xff, 0, 0]).unwrap();

    let tiny = ["-C0", "--max-bytes", "24", "--max-tokens", "32"];
    let miss = run(root, &[&tiny[..], &["absent"]].concat());
    assert!(miss.status.success());
    assert_eq!(miss.stdout, b"No hits. Files skipped.\n");
    assert!(String::from_utf8(miss.stderr)
        .unwrap()
        .contains("Skipped 1"));
    let limited = run(root, &[&tiny[..], &["hit"]].concat());
    assert!(limited.status.success());
    assert_eq!(limited.stdout, b"File: a.rs\n1: hit\n");
    assert!(String::from_utf8(limited.stderr)
        .unwrap()
        .contains("Skipped 1"));

    let full = reply(root, &["hit", "-C0"]);
    assert!(full.starts_with("File: a.rs\n1: hit\nSkipped 1 "), "{full}");
    let bounded = reply(root, &["hit", "-C0", "--max-tokens", "32"]);
    assert!(count_tokens(&bounded) <= 32 && bounded.contains("1: hit"));
    fs::remove_file(root.join("b.rs")).unwrap();
    assert_eq!(reply(root, &["absent", "-C0"]), "No matching lines.\n");
}

#[test]
fn invalid_paths_name_only_unresolved_inputs_before_scanning() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("ok.rs"), "needle\n").unwrap();
    let absolute = root.canonicalize().unwrap().join("moved here.rs");
    let result = run(
        root,
        &[
            "needle",
            "-C0",
            "ok.rs",
            absolute.to_str().unwrap(),
            "ok.rs/child",
            "gone.rs",
        ],
    );
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    let message = String::from_utf8(result.stderr).unwrap();
    assert!(
        message.contains(r##"#2 "moved here.rs", #3 "ok.rs/child", #4 "gone.rs""##),
        "{message}"
    );
    assert!(message.contains("No files searched."), "{message}");
    assert!(!message.contains("#1 "));
    assert!(!message.contains(root.to_str().unwrap()));
    assert!(!message.contains("needle"));
}

#[test]
fn invalid_path_diagnostic_bounds_lists_and_escapes_input() {
    let tmp = tempdir().unwrap();
    let result = run(
        tmp.path(),
        &[
            "needle",
            "-C0",
            "a\nexample.rs",
            "b",
            "c",
            "d",
            "e",
            "f",
            "seven",
            "eight",
        ],
    );
    let message = String::from_utf8(result.stderr).unwrap();
    assert!(!result.status.success());
    assert!(message.contains("a\\nexample.rs"), "{message}");
    assert!(message.contains("2 more"), "{message}");
    assert!(!message.contains("seven"));
    assert_eq!(message.lines().count(), 1);
}

#[test]
fn large_utf8_matches_keep_path_order_across_batches_and_overlapping_roots() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("a")).unwrap();
    fs::create_dir(root.join("b")).unwrap();
    for i in 0..142 {
        fs::write(root.join(format!("a/{i:03}.rs")), "other\n").unwrap();
    }
    // A UTF-8 character straddles 1 MiB. The first large file closes a
    // wide batch and the same input appears again in the short tail.
    let large = format!("x{}\r\nhit λ\r\n", "λ".repeat(512 * 1024));
    fs::write(root.join("a/142.rs"), "hit before\n").unwrap();
    fs::write(root.join("a/143.rs"), &large).unwrap();
    fs::write(root.join("b/144.rs"), "hit after\n").unwrap();
    fs::write(root.join("b/145.rs"), &large).unwrap();

    let first = "File: a/142.rs\n1: hit before\nFile: a/143.rs\n2: hit λ\n";
    let last = "File: b/144.rs\n1: hit after\nFile: b/145.rs\n2: hit λ\n";
    for (left, right) in [("b", "a"), ("a", "b")] {
        let args = ["hit", "-C0", left, "a/143.rs", right, "--max-results", "2"];
        assert_eq!(
            reply(root, &args).replace('\\', "/"),
            format!("{first}... omitted\n")
        );
    }
    let all = reply(root, &["hit", "-C0", "b", "a", "--max-results", "4"]);
    assert_eq!(all.replace('\\', "/"), format!("{first}{last}"));
}

#[test]
fn late_utf8_errors_count_once_each_and_an_explicit_failure_returns_no_partial_page() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    for i in 0..162 {
        let body: &[u8] = match i {
            143 | 161 => b"hit invalid\n\xff",
            144 => b"hit valid\n",
            _ => b"other\n",
        };
        fs::write(root.join(format!("mod{i:03}.rs")), body).unwrap();
    }
    assert_eq!(
        reply(root, &["hit", "-C0", "."]),
        "File: mod144.rs\n1: hit valid\nSkipped 2 unreadable, non-text or oversized files (8 MiB limit).\n"
    );
    let out = run(root, &["hit", "-C0", ".", "mod161.rs"]);
    assert!(!out.status.success() && out.stdout.is_empty(), "{out:?}");
    assert!(String::from_utf8(out.stderr)
        .unwrap()
        .contains("Cannot read the requested source file."));
}

#[test]
fn misses_in_an_explicit_directory_explain_only_effective_test_exclusions() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("suite")).unwrap();
    fs::write(root.join("suite/example_test.go"), "needle\n").unwrap();
    let args = ["needle", "suite", "-C0"];
    let empty = run(root, &args);
    assert!(!empty.status.success() && empty.stdout.is_empty());
    assert!(String::from_utf8(empty.stderr)
        .unwrap()
        .contains("--allow-tests"));
    fs::write(root.join("suite/example.rs"), "ordinary\n").unwrap();
    let miss = "No matching lines.\n";
    let retry = "No matching lines.\nTest files excluded. Retry with --allow-tests.\n";
    assert_eq!(reply(root, &args), retry);
    assert_eq!(
        reply(root, &["--regex", "needle", "suite", "--max-tokens", "32"]),
        retry
    );
    assert_eq!(
        reply(root, &["needle", "suite", "-C0", "--max-bytes", "24"]),
        miss
    );
    assert_eq!(reply(root, &["needle", ".", "-C0"]), miss);
    assert_eq!(
        reply(root, &["needle", "suite", "-C0", "--language", "rust"]),
        miss
    );
    assert_eq!(
        reply(root, &["needle", "suite", "-C0", "--ignore", "suite/*.go"]),
        miss
    );
    assert!(reply(root, &["needle", "suite", "-C0", "--allow-tests"]).ends_with("1: needle\n"));
    assert_eq!(
        reply(root, &["absent", "suite", "-C0", "--allow-tests"]),
        miss
    );
    assert!(reply(root, &["ordinary", "suite", "-C0"]).ends_with("1: ordinary\n"));
    fs::write(root.join("suite/.gitignore"), "*.go\n").unwrap();
    assert_eq!(reply(root, &args), miss);
    fs::remove_file(root.join("suite/.gitignore")).unwrap();
    fs::write(root.join("suite/binary.rs"), [0xff, 0x00]).unwrap();
    assert_eq!(
        reply(root, &args),
        "No hits. Files skipped.\nTest files excluded. Retry with --allow-tests.\n"
    );
    assert_eq!(
        reply(root, &["needle", "suite", "-C0", "--max-bytes", "24"]),
        "No hits. Files skipped.\n"
    );
}

#[test]
fn retry_scope_checks_actual_files_in_the_single_requested_directory() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("suite/tests")).unwrap();
    fs::create_dir(root.join("other")).unwrap();
    fs::write(root.join("suite/tests/file.go"), "needle\n").unwrap();
    fs::write(root.join("suite/ordinary.go"), "ordinary\n").unwrap();
    let miss = "No matching lines.\n";
    // Pruned subtrees are never inspected for the sake of the notice.
    assert_eq!(reply(root, &["needle", "suite", "-C0"]), miss);
    fs::write(root.join("suite/ServiceTests.cs"), "needle\n").unwrap();
    assert!(reply(root, &["needle", "suite", "-C0"]).contains("--allow-tests"));
    assert_eq!(reply(root, &["needle", "suite", "other", "-C0"]), miss);
    assert_eq!(
        reply(root, &["absent", "suite/ServiceTests.cs", "-C0"]),
        miss
    );
    assert_eq!(
        reply(root, &["absent", "suite", "-C0", "--ignore", "*.cs"]),
        miss
    );
    #[cfg(unix)]
    {
        fs::remove_file(root.join("suite/ServiceTests.cs")).unwrap();
        std::os::unix::fs::symlink("ordinary.go", root.join("suite/link_test.go")).unwrap();
        assert_eq!(reply(root, &["needle", "suite", "-C0"]), miss);
    }
}

#[test]
fn include_globs_select_numbered_lines_under_each_requested_directory() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    for folder in ["api", "pkg"] {
        let base = root.join(folder);
        fs::create_dir_all(base.join("a/sub")).unwrap();
        fs::write(base.join("a/sub/item.js"), "hit selected\nextra\n").unwrap();
        fs::write(base.join("a/sub/item.mjs"), "hit duplicate\n").unwrap();
        fs::write(base.join("a/other.js"), "hit unrelated\n").unwrap();
    }
    for args in [
        &[
            "hit",
            "api",
            "pkg",
            "--regex",
            "-A1",
            "--glob",
            "*/sub/item.js",
        ][..],
        &["hit", "api", "pkg", "--include=item.js", "-A1"],
        &["hit", "-g", "**/sub/*.{js,ts}", "-A1"],
    ] {
        assert_eq!(
            reply(root, args),
            "File: api/a/sub/item.js\n1: hit selected\n2- extra\nFile: pkg/a/sub/item.js\n1: hit selected\n2- extra\n"
        );
    }
}

#[test]
fn includes_are_additive_but_never_override_scope_or_change_literal_matching() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join("src")).unwrap();
    // Probe starts ignore discovery at the requested search directory.
    fs::write(root.join("src/.gitignore"), "ignored.py\n").unwrap();
    for file in [
        "one.py",
        "two.go",
        "three.rs",
        "ignored.py",
        "blocked.go",
        "test_one.py",
    ] {
        fs::write(root.join("src").join(file), "a.b\naxb\n").unwrap();
    }
    let args = [
        "A.B",
        "-C0",
        "src",
        "-g",
        "*.py",
        "--include",
        "*.go",
        "--ignore",
        "blocked.go",
    ];
    assert!(!reply(root, &["A.B", "src", "-C0"]).contains("ignored.py"));
    let output = reply(root, &args);
    assert_eq!(
        output,
        "File: src/one.py\n1: a.b\nFile: src/two.go\n1: a.b\n"
    );
    let restricted = reply(root, &[&args[..], &["-l", "go"]].concat());
    assert_eq!(restricted, "File: src/two.go\n1: a.b\n");
    let explicit = reply(
        root,
        &[
            "A.B",
            "-C0",
            "src/one.py",
            "src/two.go",
            "--include",
            "./*.go",
        ],
    );
    assert_eq!(explicit, restricted);
}

#[test]
fn invalid_include_patterns_fail_before_output_and_scope_hints_match_the_filter() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/test_widget.py"), "needle\n").unwrap();
    fs::write(root.join("src/main.py"), "other\n").unwrap();
    for bad in [
        "",
        "[",
        "!*.py",
        "#comment",
        "src/",
        "src/ ",
        "../*.py",
        "src//*.go",
    ] {
        let out = run(root, &["other", "src", "-C0", "--include", bad]);
        assert!(
            !out.status.success() && out.stdout.is_empty(),
            "{bad:?}: {out:?}"
        );
        assert!(String::from_utf8_lossy(&out.stderr).contains("--include"));
    }
    assert_eq!(
        reply(root, &["needle", "src", "-C0", "-g", "main.py"]),
        "No matching lines.\n"
    );
    let excluded = run(root, &["needle", "src", "-C0", "-g", "test*.py"]);
    assert!(String::from_utf8_lossy(&excluded.stderr).contains("--allow-tests"));
    let ok = reply(
        root,
        &["needle", "src", "-C0", "-g", "test*.py", "--allow-tests"],
    );
    assert!(ok.contains("1: needle"));
    for args in [
        &["other", "src", "-C0", "-g", "*.py", "--session", "new"][..],
        &["other thing", "src", "--graph", "--include", "*.py"],
        &["other", "src", "-C0", "-g", "absent.py"],
    ] {
        let out = run(root, args);
        assert!(!out.status.success() && out.stdout.is_empty(), "{out:?}");
    }
}

#[test]
fn missing_wildcard_paths_explain_how_to_retry_without_expanding_them() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join("lib")).unwrap();
    fs::write(root.join("lib/item.ts"), "present\n").unwrap();
    for path in ["lib/*.ts", "lib/ite?.ts", "lib/[i]tem.ts", "lib/{a,b}.ts"] {
        let bad = run(root, &["present", "--regex", path]);
        assert!(!bad.status.success() && bad.stdout.is_empty());
        assert!(String::from_utf8_lossy(&bad.stderr).contains(". --include 'src/*.rs'"));
    }
    assert!(reply(root, &["present", "lib", "-C0", "--include", "*.ts"]).contains("1: present"));
    let miss = run(root, &["present", "--regex", "missing.ts"]);
    assert!(!String::from_utf8_lossy(&miss.stderr).contains("--include"));
}

#[test]
fn a_filename_filter_cannot_silently_change_the_query_language() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    fs::write(root.join("one.rs"), "left and right\n").unwrap();
    for flag in ["-g", "--glob", "--include"] {
        let bad = run(root, &["left AND right", flag, "*.rs"]);
        assert!(!bad.status.success() && bad.stdout.is_empty());
        let error = String::from_utf8_lossy(&bad.stderr);
        assert!(error.contains("-C 0") && error.contains("file:"), "{error}");
        assert!(reply(root, &["left AND right", flag, "*.rs", "-C0"]).contains("1: left and right"));
    }
}

#[test]
fn anchored_file_filters_use_canonical_paths_and_can_explain_excluded_tests() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join("src")).unwrap();
    for name in ["one.rs", "src/two.rs", "src/test_one.py"] {
        fs::write(root.join(name), "needle\n").unwrap();
    }
    for glob in ["./*.rs", "././*.rs", "/*.rs", ".//*.rs"] {
        assert_eq!(
            reply(root, &["needle", "-C0", "-g", glob]),
            "File: one.rs\n1: needle\n"
        );
    }
    let nested = "File: src/two.rs\n1: needle\n";
    assert_eq!(
        reply(root, &["needle", "-C0", "src", "-g", "./*.rs"]),
        nested
    );
    assert_eq!(
        reply(
            root,
            &["needle", "-C0", "src/../src/two.rs", "-g", "./*.rs"]
        ),
        nested
    );
    for paths in [&[][..], &[".", "src"]] {
        let miss = run(
            root,
            &[&["needle", "-C0", "-g", "test*.py"][..], paths].concat(),
        );
        assert!(
            String::from_utf8_lossy(&miss.stderr).contains("--allow-tests"),
            "{miss:?}"
        );
    }
    let dir = run(root, &["needle", "-C0", "-g", "src/"]);
    assert!(String::from_utf8_lossy(&dir.stderr).contains("src/**"));
}

#[test]
fn mixed_roots_never_filter_explicit_files_against_a_different_working_directory() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    fs::create_dir_all(root.join("src/src")).unwrap();
    for name in ["src/a.rs", "src/b.rs", "src/src/c.rs"] {
        fs::write(root.join(name), "needle\n").unwrap();
    }
    let search = |pattern| reply(root, &["needle", "src/a.rs", "src", "-C0", "-g", pattern]);
    assert_eq!(
        search("./*.rs"),
        "File: src/a.rs\n1: needle\nFile: src/b.rs\n1: needle\n"
    );
    assert_eq!(search("src/*.rs"), "File: src/src/c.rs\n1: needle\n");
    let outside = root.join("src/a.rs");
    let separate = tempdir().unwrap();
    assert!(reply(
        separate.path(),
        &["needle", outside.to_str().unwrap(), "-C0", "-g", "./*.rs"]
    )
    .contains("1: needle"));
}

#[test]
fn glob_retry_preserves_the_common_root_and_each_directory_constraint() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    for dir in ["src", "lib", "tests"] {
        fs::create_dir(root.join(dir)).unwrap();
    }
    fs::write(root.join(".gitignore"), "src/ignored.rs\n").unwrap();
    for path in [
        "src/a.rs",
        "src/wrong.go",
        "src/ignored.rs",
        "lib/b.go",
        "lib/wrong.rs",
        "tests/example.rs",
    ] {
        fs::write(root.join(path), "needle\n").unwrap();
    }
    let fail = run(root, &["needle", "-C0", "src/*.rs", "lib/*.go"]);
    assert!(!fail.status.success() && fail.stdout.is_empty());
    assert!(String::from_utf8_lossy(&fail.stderr)
        .contains(". --include 'src/*.rs' --include 'lib/*.go'"));
    let result = reply(
        root,
        &[
            "needle",
            "-C0",
            ".",
            "--include",
            "src/*.rs",
            "--include",
            "lib/*.go",
        ],
    );
    assert_eq!(
        result,
        "File: lib/b.go\n1: needle\nFile: src/a.rs\n1: needle\n"
    );
    let miss = run(root, &["needle", "-C0", "-g", "tests/*.rs"]);
    assert!(String::from_utf8_lossy(&miss.stderr).contains("--allow-tests"));
    assert!(reply(
        root,
        &["needle", "-C0", "-g", "tests/*.rs", "--allow-tests"]
    )
    .contains("tests/example.rs"));
}

#[test]
fn line_language_filter_recognizes_a_shell_shebang() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("entry"),
        "#!/usr/bin/env bash\nwrapSignal() { echo ok; }\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("plain"),
        "wrapSignal() { echo unrelated; }\n",
    )
    .unwrap();
    let out = run(dir.path(), &["wrapSignal", ".", "--regex", "-l", "sh"]);
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains("echo ok") && !text.contains("unrelated"),
        "{text}"
    );
}
