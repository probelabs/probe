//! File-only searches spend their limits on paths even though the code blocks are empty.
use std::{fs, path::Path, process::Command};

fn fixture(count: usize) -> (tempfile::TempDir, Vec<String>) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths: Vec<_> = (0..count)
        .map(|i| root.join(format!("part {i:04}.py")).display().to_string())
        .collect();
    for path in paths.iter().rev() {
        fs::write(path, "def inventory_marker():\n    pass\n").unwrap();
    }
    (dir, paths)
}

fn search(root: &Path, flag: &str, limit: usize) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root)
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("NO_COLOR", "1")
        .env_remove("DEBUG")
        .env_remove("PROBE_DEBUG")
        .env_remove("PROBE_SESSION_ID")
        .args(["search", "inventory_marker", ".", "--files-only", flag])
        .arg(limit.to_string())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn paths(output: &str) -> Vec<&str> {
    output
        .lines()
        .filter_map(|line| line.strip_prefix("File: "))
        .collect()
}

fn assert_omission(output: &str, omitted: usize, flag: &str) {
    let text = output.to_ascii_lowercase();
    assert!(
        text.lines().any(|line| {
            line.contains("file")
                && (line.contains("omit") || line.contains("more"))
                && line
                    .split(|c: char| !c.is_ascii_digit())
                    .any(|n| n.parse::<usize>() == Ok(omitted))
        }),
        "{output}"
    );
    assert!(text.contains(flag), "{output}");
    for misleading in ["next page", "no results", "total tokens returned: 0"] {
        assert!(!text.contains(misleading), "{output}");
    }
}

#[test]
fn generous_budgets_return_every_path_past_one_thousand() {
    let (dir, expected) = fixture(1001);
    for flag in ["--max-tokens", "--max-bytes"] {
        let output = search(dir.path(), flag, 1_000_000);
        let actual = paths(&output);
        assert_eq!(actual.len(), expected.len(), "{flag}");
        for (path, wanted) in actual.iter().zip(&expected) {
            assert_eq!(*path, wanted, "{flag}");
        }
    }
}

#[test]
fn result_limits_distinguish_omitted_paths_from_no_matches() {
    let (dir, expected) = fixture(5);
    for limit in [2, 0] {
        let output = search(dir.path(), "--max-results", limit);
        assert_eq!(paths(&output), expected[..limit], "{output}");
        assert_omission(&output, expected.len() - limit, "--max-results");
    }
}

#[test]
fn token_budget_includes_headers_and_omission_guidance() {
    let (dir, expected) = fixture(128);
    let output = search(dir.path(), "--max-tokens", 1024);
    let actual = paths(&output);
    assert!(
        !actual.is_empty() && actual.len() < expected.len(),
        "{output}"
    );
    assert_eq!(actual, expected[..actual.len()]);
    assert_omission(&output, expected.len() - actual.len(), "--max-tokens");
    let tokens = tiktoken_rs::cl100k_base().unwrap().encode_ordinary(&output);
    assert!(tokens.len() <= 1024, "{} tokens\n{output}", tokens.len());
}

#[test]
fn byte_budget_returns_only_whole_paths_even_when_none_fit() {
    let (dir, expected) = fixture(5);
    let path_bytes = expected[0].len();
    for (limit, shown) in [(2 * path_bytes + path_bytes / 2, 2), (1, 0)] {
        let output = search(dir.path(), "--max-bytes", limit);
        assert_eq!(paths(&output), expected[..shown], "{output}");
        assert_omission(&output, expected.len() - shown, "--max-bytes");
    }
}

#[test]
fn structured_omissions_report_counts_without_exposing_skipped_paths() {
    let (dir, expected) = fixture(5);
    for format in ["json", "xml", "outline-xml"] {
        for limit in [0, 2, 5] {
            let out = Command::new(env!("CARGO_BIN_EXE_probe"))
                .current_dir(dir.path())
                .env("HOME", dir.path())
                .env("USERPROFILE", dir.path())
                .env("NO_COLOR", "1")
                .env_remove("PROBE_SESSION_ID")
                .args([
                    "search",
                    "inventory_marker",
                    ".",
                    "--exact",
                    "--files-only",
                    "--format",
                    format,
                    "--max-results",
                ])
                .arg(limit.to_string())
                .output()
                .unwrap();
            let body = String::from_utf8(out.stdout).unwrap();
            assert!(out.status.success(), "{body}");
            if format == "json" {
                let value: serde_json::Value = serde_json::from_str(&body).unwrap();
                assert_eq!(value["summary"]["omitted_paths"], 5 - limit);
                assert_eq!(value["results"].as_array().unwrap().len(), limit);
            } else {
                assert!(
                    body.contains(&format!("<omitted_paths>{}</omitted_paths>", 5 - limit)),
                    "{body}"
                );
            }
            for (i, file) in expected.iter().enumerate() {
                let name = Path::new(file).file_name().unwrap().to_str().unwrap();
                assert_eq!(body.contains(name), i < limit, "{body}");
            }
        }
    }
}

#[test]
fn syntax_checks_distinguish_unchecked_files_from_omitted_matches() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..100 {
        fs::write(
            dir.path().join(format!("unit{i:04}.js")),
            format!("function run{i}(x) {{ console.log(x); }}\n"),
        )
        .unwrap();
    }
    // A syntax scan may leave candidates unchecked. Each serialization
    // can then omit a different number of the verified matches.
    let mut scan_count = None;
    for limit in ["100", "0"] {
        for format in ["json", "xml", "outline-xml", "outline"] {
            let out = Command::new(env!("CARGO_BIN_EXE_probe"))
                .current_dir(dir.path())
                .env("HOME", dir.path())
                .env("USERPROFILE", dir.path())
                .env("NO_COLOR", "1")
                .env_remove("PROBE_SESSION_ID")
                .args([
                    "search",
                    "caller:console.log",
                    ".",
                    "--files-only",
                    "--max-tokens",
                    "1024",
                    "--max-results",
                    limit,
                    "--format",
                    format,
                ])
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let body = String::from_utf8(out.stdout).unwrap();
            let shown = body.matches(".js").count();
            assert_eq!(shown == 0, limit == "0", "{body}");
            let (omitted, unchecked) = if format == "json" {
                let val: serde_json::Value = serde_json::from_str(&body).unwrap();
                let summary = &val["summary"];
                (
                    summary["omitted_paths"].as_u64().unwrap() as usize,
                    summary["unchecked_files"].as_u64().unwrap() as usize,
                )
            } else if format == "outline" {
                let count = |label: &str| {
                    body.lines()
                        .find(|line| line.contains(label))
                        .map_or(0, |line| {
                            line.split_whitespace()
                                .next()
                                .unwrap()
                                .parse::<usize>()
                                .unwrap()
                        })
                };
                (count(" omitted."), count(" unchecked."))
            } else {
                let doc = roxmltree::Document::parse(&body).unwrap();
                let count = |name: &str| {
                    doc.descendants()
                        .find(|e| e.has_tag_name(name))
                        .unwrap()
                        .text()
                        .unwrap()
                        .parse::<usize>()
                        .unwrap()
                };
                (count("omitted_paths"), count("unchecked_files"))
            };
            assert!(unchecked > 0 && unchecked < 100, "{body}");
            assert_eq!(shown + omitted + unchecked, 100, "{body}");
            assert_eq!(unchecked, *scan_count.get_or_insert(unchecked));
        }
    }
}

#[test]
fn long_query_echo_yields_to_the_session_and_visible_paths() {
    let (dir, expected) = fixture(1);
    let query = "iv9".repeat(600);
    fs::write(&expected[0], format!("# {query}\n")).unwrap();
    let run = |limit: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .env("USERPROFILE", dir.path())
            .env("NO_COLOR", "1")
            .args([
                "search",
                query.trim(),
                ".",
                "--exact",
                "--files-only",
                "--max-tokens",
                limit,
                "--max-bytes",
                "65536",
                "--session",
                "inventory",
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let body = run("1024");
    assert!(body.contains("Session ID: inventory"), "{body}");
    assert_eq!(paths(&body), expected);
    assert!(
        tiktoken_rs::cl100k_base()
            .unwrap()
            .encode_ordinary(&body)
            .len()
            <= 1024
    );
    let small = run("1");
    assert_omission(&small, 1, "--max-tokens");
    assert!(!small.contains("--max-bytes"));
}

#[test]
fn serialized_inventories_fit_after_escaping_and_keep_omission_counts() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..90 {
        fs::write(
            dir.path().join(format!("part & {i:03} 測試.py")),
            "inventory_marker = 1\n",
        )
        .unwrap();
    }
    let bpe = tiktoken_rs::cl100k_base().unwrap();
    for format in ["json", "xml", "outline-xml"] {
        let out = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .env("USERPROFILE", dir.path())
            .env("NO_COLOR", "1")
            .args([
                "search",
                "inventory_marker",
                ".",
                "--files-only",
                "--exact",
                "--max-tokens",
                "1024",
                "--session",
                "listing",
                "--format",
                format,
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let body = String::from_utf8(out.stdout).unwrap();
        assert!(bpe.encode_ordinary(&body).len() <= 1024, "{body}");
        let n = body.matches(".py").count();
        assert!(n > 0 && n < 90, "{body}");
        if format == "json" {
            let val: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(val["summary"]["omitted_paths"], 90 - n);
            assert_eq!(val["summary"]["count"], n);
            assert_eq!(val["session"], "listing");
        } else {
            let doc = roxmltree::Document::parse(&body).unwrap();
            let omitted = doc
                .descendants()
                .find(|e| e.has_tag_name("omitted_paths"))
                .unwrap();
            assert_eq!(omitted.text().unwrap().parse::<usize>().unwrap(), 90 - n);
            assert!(body.contains("part &amp; 000"));
            assert!(body.contains("<session>listing</session>"));
            if format == "outline-xml" {
                assert_eq!(
                    body.lines()
                        .filter(|l| l.starts_with("<file path=") && l.ends_with("\">"))
                        .count(),
                    n
                );
            }
        }
    }
}
