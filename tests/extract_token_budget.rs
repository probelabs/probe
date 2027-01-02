//! Extract limits protect entire batches. A successful read keeps its usual wire format.
use serde_json::Value;
use std::fs;
use std::process::{Command, Output};
use tempfile::TempDir;

fn run(dir: &TempDir, args: &[&str]) -> Output {
    invoke(dir, &["extract"], args, "0")
}

fn invoke(dir: &TempDir, prefix: &[&str], args: &[&str], lsp: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("DEBUG")
        .env_remove("PROBE_DEBUG")
        .env("PROBE_MAX_TOKENS", "1")
        .env("PROBE_ENABLE_LSP", lsp)
        .args(prefix)
        .args(args)
        .output()
        .unwrap()
}

fn success(dir: &TempDir, args: &[&str]) -> Vec<u8> {
    let out = run(dir, args);
    assert!(out.status.success(), "{args:?} {out:?}");
    out.stdout
}

fn failure(dir: &TempDir, args: &[&str]) -> String {
    let out = run(dir, args);
    assert!(
        !out.status.success() && out.stdout.is_empty(),
        "{args:?} {out:?}"
    );
    String::from_utf8(out.stderr).unwrap()
}

fn check_boundary(dir: &TempDir, args: &[&str]) -> Value {
    let plain = success(dir, args);
    let page: Value = serde_json::from_slice(&plain).unwrap();
    let tokens = page["summary"]["total_tokens"].as_u64().unwrap();
    assert!(tokens > 1);
    let mut capped = args.to_owned();
    let enough = tokens.to_string();
    let short = (tokens - 1).to_string();
    capped.extend(["--max-tokens", &enough]);
    assert_eq!(success(dir, &capped), plain);
    *capped.last_mut().unwrap() = &short;
    let err = failure(dir, &capped);
    assert!(
        err.contains(&format!("--max-tokens {enough}")) && err.contains("No source returned"),
        "{err}"
    );
    page
}

#[test]
fn count_after_syntax_dedup_but_charge_each_literal_copy() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("task.rs"),
        "fn read() { println!(\"🚀\"); }\n",
    )
    .unwrap();
    fs::write(dir.path().join("more.rs"), "fn next() {}\n").unwrap();
    let page = check_boundary(&dir, &["-o", "json", "task.rs#read", "task.rs#read"]);
    assert_eq!(page["summary"]["count"], 1);
    let page = check_boundary(
        &dir,
        &["-o", "json", "--exact-lines", "task.rs:1-1", "task.rs:1-1"],
    );
    assert_eq!(page["summary"]["count"], 2);
    for policy in ["--keep-going", "--skip-missing"] {
        let page = check_boundary(
            &dir,
            &[
                "-o",
                "json",
                "--bounded-lines",
                policy,
                "task.rs:1-20",
                "absent.rs:1-20",
                "more.rs:1-20",
            ],
        );
        assert_eq!(page["summary"]["count"], 2);
        assert_eq!(page["results"][1]["eof"], true);
        assert_eq!(page["target_issues"].as_array().unwrap().len(), 1);
    }
}

#[test]
fn long_literal_ranges_share_one_source_token_budget() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("rows.txt"),
        "alpha\n".repeat(401) + &"beta\n".repeat(401),
    )
    .unwrap();
    for mode in ["--exact-lines", "--bounded-lines"] {
        let page = check_boundary(
            &dir,
            &["-o", "json", mode, "rows.txt:1-401", "rows.txt:402-802"],
        );
        assert_eq!(page["summary"]["count"], 2);
        assert_eq!(page["results"][0]["code"], "alpha\n".repeat(401).trim_end());
        assert_eq!(page["results"][1]["code"], "beta\n".repeat(401).trim_end());
    }
}

#[test]
fn source_guard_precedes_headers_clipboard_and_formatting() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("task.rs"), "fn some_private_source() {}\n").unwrap();
    for format in ["plain", "color", "markdown", "json", "xml", "outline-xml"] {
        for target in [&["task.rs"][..], &["--bounded-lines", "task.rs:1-5"]] {
            let mut args = vec!["-o", format, "--max-tokens=1"];
            args.extend_from_slice(target);
            let err = failure(&dir, &args);
            assert!(
                err.contains("--max-tokens 1") && !err.contains("private_source"),
                "{err}"
            );
        }
    }
    let err = failure(&dir, &["--to-clipboard", "--max-tokens=1", "task.rs"]);
    assert!(err.contains("No source returned"), "{err}");
    let args = ["--max-tokens=1", "--dry-run", "task.rs", "-o", "json"];
    let page: Value = serde_json::from_slice(&success(&dir, &args)).unwrap();
    assert_eq!(page["summary"]["count"], 1);
    assert!(page["results"][0].get("code").is_none());
}

#[test]
fn reject_unaccounted_source_and_invalid_values_before_reading() {
    let dir = tempfile::tempdir().unwrap();
    for opt in ["--format=outline-diff", "--lsp", "--keep-input"] {
        assert!(failure(&dir, &["--max-tokens=50", opt, "absent.rs"]).contains("--max-tokens"));
    }
    for value in ["0", "-1", "1.5", "18446744073709551616"] {
        let out = run(&dir, &["--max-tokens", value, "absent.rs"]);
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty());
    }
    let err = failure(&dir, &["--max-tokens=1", "--exact-lines", "absent.rs:1-2"]);
    assert!(err.contains("File not found"), "{err}");
}

#[test]
fn estimated_totals_never_authorize_potential_overruns() {
    let dir = tempfile::tempdir().unwrap();
    let text = "€".repeat(3000);
    fs::write(dir.path().join("task.txt"), &text).unwrap();
    let base = ["-o", "json", "--bounded-lines", "task.txt:1-1"];
    let mut capped = base.to_vec();
    capped.push("--max-tokens=8999");
    let err = failure(&dir, &capped);
    assert!(
        err.contains("Conservative upper bound") && err.contains("--max-tokens 9000"),
        "{err}"
    );
    *capped.last_mut().unwrap() = "--max-tokens=9000";
    let page: Value = serde_json::from_slice(&success(&dir, &capped)).unwrap();
    assert_eq!(page["results"][0]["code"], text);
    assert_eq!(page["summary"]["tokens_estimated"], true);
}

#[test]
fn explicit_root_limit_and_configuration_are_unambiguous() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("task.rs"), "fn answer() -> i32 { 42 }\n").unwrap();
    let args = ["task.rs", "--format", "json"];
    // A search-specific environment limit should not affect extract.
    let ordinary = success(&dir, &args);
    let root = ["--max-tokens=50", "extract"];
    let ok = invoke(&dir, &root, &args, "0");
    assert!(ok.status.success());
    assert_eq!(ok.stdout, ordinary);
    let wrong = invoke(&dir, &["--max-tokens=1", "extract"], &args, "0");
    assert!(!wrong.status.success() && wrong.stdout.is_empty());
    for err in [
        invoke(&dir, &["--max-tokens=0", "extract"], &args, "0"),
        invoke(&dir, &root, &["task.rs", "--max-tokens", "50"], "0"),
        invoke(&dir, &root, &["task.rs", "--keep-input"], "0"),
        invoke(&dir, &root, &["task.rs", "--lsp"], "0"),
    ] {
        assert_eq!(err.status.code(), Some(2));
        assert!(
            err.stdout.is_empty() && String::from_utf8_lossy(&err.stderr).contains("--max-tokens")
        );
    }
    let err = invoke(&dir, &root, &args, "1");
    assert!(!err.status.success() && err.stdout.is_empty());
    assert!(String::from_utf8_lossy(&err.stderr).contains("PROBE_ENABLE_LSP=0"));
}

#[test]
fn ordinary_long_source_accepts_its_reported_token_count() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("record.txt"),
        format!("{}x", "abc ".repeat(2048)),
    )
    .unwrap();
    let page = check_boundary(&dir, &["-o", "json", "record.txt"]);
    assert_ne!(page["summary"]["tokens_estimated"], true);
}

#[test]
fn overlong_single_identifiers_in_ordinary_files_use_the_estimate_guard() {
    let dir = tempfile::tempdir().unwrap();
    let source = "x".repeat(65536);
    fs::write(dir.path().join("record.txt"), &source).unwrap();
    assert!(failure(&dir, &["--max-tokens=1", "record.txt"]).contains("Conservative upper bound"));
    let json = success(&dir, &["--max-tokens=65536", "record.txt", "-o", "json"]);
    let page: Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(page["results"][0]["code"], source);
    assert_eq!(page["summary"]["tokens_estimated"], true);
}

#[test]
fn long_whitespace_is_guarded_across_lines_and_in_debug_previews() {
    let dir = tempfile::tempdir().unwrap();
    for spaces in [" ".repeat(9000), "\t\n".repeat(4500)] {
        let source = format!("{spaces}x");
        fs::write(dir.path().join("record.txt"), &source).unwrap();
        let err = failure(&dir, &["--max-tokens=1", "record.txt"]);
        assert!(err.contains("Conservative upper bound"), "{err}");
        let json = success(&dir, &["-o", "json", "record.txt"]);
        let page: Value = serde_json::from_slice(&json).unwrap();
        assert_eq!(page["results"][0]["code"], source);
        assert_eq!(page["summary"]["tokens_estimated"], true);
    }
    let preview = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("DEBUG", "1")
        .env("PROBE_ENABLE_LSP", "0")
        .args(["extract", "--dry-run", "--max-tokens=1", "record.txt"])
        .output()
        .unwrap();
    assert!(preview.status.success(), "{preview:?}");
    assert!(!String::from_utf8_lossy(&preview.stderr).contains("Estimated tokens:"));
}

#[test]
fn conservative_byte_bound_is_local_to_the_oversized_run() {
    use probe_code::search::search_tokens::count_block_tokens;
    let dir = tempfile::tempdir().unwrap();
    let prefix = "ordinary source".repeat(500);
    let run = format!("\n{}", "x".repeat(9000));
    let suffix = "\nmore ordinary source".repeat(100);
    let source = format!("{prefix}{run}{suffix}");
    fs::write(dir.path().join("mixed.txt"), &source).unwrap();
    let bound = count_block_tokens(&prefix) + run.len() + count_block_tokens(&suffix);
    let enough = bound.to_string();
    let short = (bound - 1).to_string();
    for mut args in [
        vec!["-o", "json", "mixed.txt"],
        vec!["-o", "json", "--bounded-lines", "mixed.txt:1-102"],
    ] {
        args.extend(["--max-tokens", &short]);
        let err = failure(&dir, &args);
        assert!(err.contains(&format!("--max-tokens {enough}")), "{err}");
        *args.last_mut().unwrap() = &enough;
        let page: Value = serde_json::from_slice(&success(&dir, &args)).unwrap();
        assert_eq!(page["results"][0]["code"], source);
        assert_eq!(page["summary"]["tokens_estimated"], true);
    }
}

#[test]
fn mixed_token_estimate_stays_within_the_admitted_bound() {
    let dir = tempfile::tempdir().unwrap();
    let source = " hello".repeat(4000) + &"\t".repeat(9000);
    fs::write(dir.path().join("mixed.txt"), &source).unwrap();
    let page: Value = serde_json::from_slice(&success(
        &dir,
        &["-o", "json", "mixed.txt", "--max-tokens", "13000"],
    ))
    .unwrap();
    assert_eq!(page["summary"]["tokens_estimated"], true);
    assert_eq!(page["summary"]["total_tokens"], 13000);
}

#[test]
fn over_budget_still_counts_later_copies_and_checks_other_errors() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("chunk.txt"), "x".repeat(256 * 1024)).unwrap();
    for mode in ["--exact-lines", "--bounded-lines"] {
        let mut args = vec![mode, "--max-tokens", "1"];
        args.extend(["chunk.txt:1-1"; 65]);
        let message = failure(&dir, &args);
        let required = 65 * 256 * 1024;
        assert!(
            message.contains(&format!("--max-tokens {required}")),
            "{message}"
        );
        args.push("chunk.txt:3-4");
        let message = failure(&dir, &args);
        assert!(message.contains("last line 1"), "{message}");
    }
}
