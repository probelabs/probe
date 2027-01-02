//! Exercise the text a client receives, including the instructions for paging.
use std::{collections::HashSet, fs, path::Path, process::Command};

fn check_pages(files: usize, per_file: usize, cap: usize, exact: bool) {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    for file in 0..files {
        let package = dir.join(format!(
            "regions/warehouse_inventory/europe_customs/region_{file:03}"
        ));
        fs::create_dir_all(&package).unwrap();
        let source: String = (file * per_file..(file + 1) * per_file)
            .map(|n| format!("def forward_{n}(payload):\n    return relayQueue({n})\n\n"))
            .collect();
        fs::write(package.join("delivery_queue.py"), source).unwrap();
    }

    check_delivery(dir, files, per_file, cap, exact, &[]);
}

fn check_delivery(
    dir: &Path,
    files: usize,
    per_file: usize,
    cap: usize,
    exact: bool,
    flags: &[&str],
) {
    let encoder = tiktoken_rs::cl100k_base().unwrap();
    let mut session: Option<String> = None;
    let mut seen = HashSet::new();
    for page in 1..=12 {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_probe"));
        cmd.current_dir(dir)
            .env("HOME", dir)
            .env("USERPROFILE", dir)
            .env("NO_COLOR", "1")
            .env_remove("PROBE_SESSION_ID")
            .env_remove("PROBE_DEBUG")
            .env_remove("DEBUG")
            .arg("search")
            .arg(if exact {
                "relayQueue"
            } else {
                "caller:relayQueue"
            })
            .args([".", "--format", "outline", "--max-tokens"])
            .arg(cap.to_string())
            .args(flags);
        if exact {
            cmd.arg("--exact");
        }
        if let Some(id) = &session {
            cmd.args(["--session", id]);
        }
        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        // Include all file paths, row numbers, separators, notices and the cursor.
        let cost = encoder.encode_ordinary(&text).len();
        assert!(cost <= cap, "page {page} costs {cost} tokens, limit {cap}");

        let before = seen.len();
        for line in text.lines() {
            let Some((prefix, call)) = line.split_once("return relayQueue(") else {
                continue;
            };
            let n = call.strip_suffix(')').unwrap().parse::<usize>().unwrap();
            assert!(n < files * per_file);
            assert_eq!(
                prefix.trim().parse::<usize>().unwrap(),
                3 * (n % per_file) + 2
            );
            assert!(seen.insert(n), "call {n} repeated on page {page}");
        }
        assert!(
            seen.len() > before,
            "page {page} made no progress after {before} calls"
        );

        let returned = text
            .lines()
            .find_map(|line| line.strip_prefix("Session ID: "));
        if page == 1 {
            assert!(returned.is_none(), "stateless search started a session");
            let token = text
                .split_once("--session new:")
                .expect("missing continuation")
                .1
                .split_whitespace()
                .next()
                .unwrap();
            assert!(!token.is_empty());
            session = Some(format!("new:{token}"));
        } else {
            let id = returned.expect("resumed page needs a reusable session ID");
            assert!(!id.is_empty() && !id.starts_with("new:"));
            if page > 2 {
                assert_eq!(session.as_deref(), Some(id));
            }
            if seen.len() == files * per_file {
                return;
            }
            assert!(
                text.contains("--session"),
                "lost continuation on page {page} after {} calls",
                seen.len()
            );
            session = Some(id.to_owned());
        }
    }
    panic!(
        "only {} of {} calls reached the reader",
        seen.len(),
        files * per_file
    );
}

#[test]
fn caller_file_headers_and_continuations_fit_the_delivered_page() {
    check_pages(190, 3, 5_000, false);
}

#[test]
fn exact_row_numbers_and_gaps_fit_the_delivered_page() {
    check_pages(1, 1_200, 10_000, true);
}

#[test]
fn display_overflow_alone_can_require_a_continuation() {
    // The source budget can fit every invocation, but the numbered output cannot.
    check_pages(1, 650, 5_000, true);
}

#[test]
fn optional_local_uses_yield_to_later_matches_when_headers_fill_the_page() {
    let root = tempfile::tempdir().unwrap();
    // Even the relative headers are long. Keep all the calls.
    check_local_uses(root.path(), ".", &root.path().join("a1b2".repeat(11)));
}

#[test]
fn shorten_the_working_directory_before_sacrificing_useful_context() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("a1b2".repeat(11));
    let page = check_local_uses(&cwd, "package", &cwd.join("package"));
    assert!(page.contains("check(item.policy.region"), "{page}");
    assert!(
        page.contains(&format!(
            "File: package{}module_",
            std::path::MAIN_SEPARATOR
        )),
        "{page}"
    );
}

fn check_local_uses(root: &Path, scope: &str, package: &Path) -> String {
    fs::create_dir_all(package).unwrap();
    for n in 0..24 {
        let code = format!(
            "def read_record():
    item = loadRecord({n})
    check(item.policy.region, item.options.timeout, item.options.retry, item.name)
    report(item.id, item.metadata.revision, item.metadata.timestamp, item.name)
    return item.key
"
        );
        fs::write(package.join(format!("module_{n}.py")), code).unwrap();
    }

    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root)
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_SEARCH_NO_FOLD")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args([
            "search",
            "loadRecord(",
            scope,
            "--max-tokens",
            "2000",
            "--exact",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let page = String::from_utf8(output.stdout).unwrap();
    let encoder = tiktoken_rs::cl100k_base().unwrap();
    assert!(encoder.encode_ordinary(&page).len() <= 2000, "{page}");
    for n in 0..24 {
        let call = format!("item = loadRecord({n})");
        assert_eq!(page.matches(&call).count(), 1, "{call} in {page}");
    }
    assert!(!page.contains("--session new:"), "{page}");
    page
}

#[test]
fn retry_cannot_backfill_a_long_signature_at_the_expense_of_matches() {
    let root = tempfile::tempdir().unwrap();
    let mut source = String::from("def forward(\n");
    for n in 0..100 {
        source.push_str(&format!("    parameter_{n}: str,\n"));
    }
    source.push_str("    payload,\n):\n");
    for n in 0..128 {
        source.push_str(&format!("    payload = relayQueue({n})\n"));
    }
    source.push_str("    return payload\n");
    fs::write(root.path().join("queue.py"), source).unwrap();

    let encoder = tiktoken_rs::cl100k_base().unwrap();
    let mut seen = HashSet::new();
    let mut cursor = None;
    // Leave ample room for framing and context. Only require progress on page two.
    for minimum in [32, 1] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_probe"));
        cmd.current_dir(root.path())
            .env("HOME", root.path())
            .env("USERPROFILE", root.path())
            .env("NO_COLOR", "1")
            .env_remove("PROBE_SESSION_ID")
            .env_remove("PROBE_DEBUG")
            .env_remove("DEBUG")
            .args([
                "search",
                "relayQueue",
                ".",
                "--max-tokens",
                "1024",
                "--exact",
            ]);
        if let Some(id) = &cursor {
            cmd.arg("--session").arg(id);
        }
        let output = cmd.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let page = String::from_utf8(output.stdout).unwrap();
        assert!(encoder.encode_ordinary(&page).len() <= 1024, "{page}");
        let before = seen.len();
        for line in page.lines() {
            if let Some((_, call)) = line.split_once("payload = relayQueue(") {
                let n = call.strip_suffix(')').unwrap().parse::<usize>().unwrap();
                assert!(n < 128 && seen.insert(n), "unexpected or repeated call {n}");
            }
        }
        assert!(seen.len() >= before + minimum, "{page}");
        if cursor.is_none() {
            let (_, rest) = page
                .split_once("--session new:")
                .expect("missing continuation");
            cursor = Some(format!("new:{}", rest.split_whitespace().next().unwrap()));
        } else {
            assert!(page.contains("Session ID: "), "{page}");
        }
    }
}

fn check_deep_paths(flags: &[&str]) {
    let root = tempfile::tempdir().unwrap();
    // Each relative filename costs about 610 cl100k tokens. One complete
    // file, the summary and a cursor fit at 1024, but two headers cannot.
    let mut package = root.path().to_owned();
    for _ in 0..5 {
        package.push("a1b2".repeat(30));
    }
    fs::create_dir_all(&package).unwrap();
    for n in 0..4 {
        fs::write(
            package.join(format!("module_{n}.py")),
            format!("def call_service():\n    return relayQueue({n})\n"),
        )
        .unwrap();
    }
    check_delivery(root.path(), 4, 1, 1024, false, flags);
}

#[test]
fn cutoff_in_next_file_header_keeps_the_last_complete_call() {
    check_deep_paths(&[]);
}

#[test]
fn deep_deferred_paths_leave_room_for_calls_on_resumed_pages() {
    check_deep_paths(&["--max-results", "1"]);
}

#[test]
fn long_deferred_paths_do_not_push_out_the_only_match() {
    let root = tempfile::tempdir().unwrap();
    for i in 0..4 {
        let dir = root
            .path()
            .join(format!("{i}{}", "zQ6".repeat(39)))
            .join("zQ6".repeat(40));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("app.py"),
            format!("def call_service():\n    return relayQueue({i})\n"),
        )
        .unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root.path())
        .env("HOME", root.path())
        .env_remove("PROBE_SESSION_ID")
        .env("NO_COLOR", "1")
        .args([
            "search",
            "caller:relayQueue",
            ".",
            "--max-tokens",
            "1024",
            "--max-results",
            "1",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let reply = String::from_utf8(output.stdout).unwrap();
    assert!(
        reply.contains("return relayQueue(") && reply.contains("--session new:"),
        "{reply}"
    );
    assert!(
        tiktoken_rs::cl100k_base()
            .unwrap()
            .encode_ordinary(&reply)
            .len()
            <= 1024
    );
}

#[test]
fn generated_session_token_cost_does_not_change_the_source_boundary() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let code: String = (0..230)
        .map(|n| format!("def submit_{n}():\n    return relayQueue({n})\n\n"))
        .collect();
    fs::write(dir.join("submit.py"), code).unwrap();
    let encoder = tiktoken_rs::cl100k_base().unwrap();
    let run = |id: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(dir)
            .env("HOME", dir)
            .env("USERPROFILE", dir)
            .env("NO_COLOR", "1")
            .env_remove("PROBE_SESSION_ID")
            .env_remove("PROBE_DEBUG")
            .env_remove("DEBUG")
            .args([
                "search",
                "caller:relayQueue",
                ".",
                "--session",
                id,
                "--max-tokens",
                "2048",
            ])
            .output()
            .unwrap();
        assert!(out.status.success());
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains(&format!("Session ID: {id}")));
        assert!(encoder.encode_ordinary(&text).len() <= 2048);
        assert!(text.contains("return relayQueue(") && text.contains("--session <ID>"));
        text.lines()
            .filter(|l| !l.starts_with("Session ID: "))
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert_eq!(run("aaaaaaaaaaaa"), run("1a2b3c4d5e6f"));
}
