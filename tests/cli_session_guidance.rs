use std::{fs, process::Command};

fn continuation(page: &str) -> &str {
    let token = page
        .split_once("--session ")
        .expect(page)
        .1
        .split_whitespace()
        .next()
        .unwrap();
    assert!(token.starts_with("new:"), "{page}");
    token
}

#[test]
fn cli_can_resume_with_the_returned_id_and_no_sdk_option() {
    let dir = tempfile::tempdir().unwrap();
    for (name, code) in [
        ("definition.py", "class ArchiveReader:\n    pass\n"),
        (
            "factory.py",
            "from definition import ArchiveReader\ndef build():\n    return ArchiveReader()\n",
        ),
        (
            "other.py",
            "def archive(reader):\n    return reader.save()\n",
        ),
    ] {
        fs::write(dir.path().join(name), code).unwrap();
    }
    let page = |id: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .env("USERPROFILE", dir.path())
            .env_remove("PROBE_SESSION_ID")
            .args(["search", "ArchiveReader", ".", "--max-tokens", "5000"])
            .args(["--session", id])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };

    let first = page("new");
    let id = first
        .lines()
        .find_map(|line| line.strip_prefix("Session ID: "))
        .expect(&first);
    let hint = first
        .lines()
        .find(|line| line.contains("--session <ID>"))
        .expect(&first);
    assert!(
        hint.contains("--session <ID>") && !first.contains("nextPage"),
        "{first}"
    );
    assert!(!hint.contains("session="), "{first}");
    assert!(!first.contains("return reader.save()"), "{first}");
    let second = page(id);
    assert!(second.contains("return reader.save()"), "{second}");
}

#[test]
fn partially_shown_file_offers_a_working_continuation() {
    let separate: String = (10..145)
        .map(|i| format!("def process_{i}():\n    return ledger({i})\n\n"))
        .collect();
    let single = format!(
        "def process():\n{}",
        (10..44)
            .map(|i| format!("    total += ledger({i})\n"))
            .collect::<String>()
    );
    for (source, limit, end) in [
        (separate, ["--max-tokens", "450"], 145),
        (single, ["--max-results", "18"], 44),
    ] {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("queue.py"), source).unwrap();
        let search = |session: Option<&str>| {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_probe"));
            cmd.current_dir(root.path())
                .env("HOME", root.path())
                .env("USERPROFILE", root.path())
                .env_remove("PROBE_SESSION_ID")
                .args(["search", "ledger", "."])
                .args(limit);
            if let Some(id) = session {
                cmd.args(["--session", id]);
            }
            let out = cmd.output().unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap()
        };
        let limited = search(None);
        assert!(
            limited.contains("Files with omitted matches: 1"),
            "{limited}"
        );
        assert!(!limited.contains("Remaining files not shown"));
        assert!(limited.contains("probe extract --bounded-lines"));
        assert!(!limited.contains("nextPage") && !limited.contains("Session ID: "));
        assert!(!root.path().join(".cache/probe/sessions").exists());
        let resumed = search(Some(continuation(&limited)));
        assert!(resumed.contains("Session ID: "), "{resumed}");
        let first = search(Some("new"));
        let id = first
            .lines()
            .find_map(|s| s.strip_prefix("Session ID: "))
            .unwrap();
        assert!(
            first.contains("--session <ID>") && !first.contains("nextPage"),
            "{first}"
        );
        let second = search(Some(id));
        assert!(!second.contains("--session <ID>"));
        for (page_one, page_two) in [(&first, &second), (&limited, &resumed)] {
            let mut hits: Vec<u32> = page_one
                .lines()
                .chain(page_two.lines())
                .filter_map(|s| s.split_once("ledger(")?.1.split_once(')')?.0.parse().ok())
                .collect();
            hits.sort_unstable();
            assert_eq!(hits, (10..end).collect::<Vec<_>>());
        }
    }
}

#[test]
fn invalid_continuations_neither_print_source_nor_start_a_session() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let file = root.join("queue.py");
    let source = format!("def process():\n{}", "    total += ledger(10)\n".repeat(34));
    fs::write(&file, &source).unwrap();
    let search = |scope: &str, budget: &str| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_probe"));
        cmd.current_dir(root)
            .env("HOME", root)
            .env("USERPROFILE", root)
            .env_remove("PROBE_SESSION_ID")
            .args(["search", "ledger", scope, "--max-results", budget]);
        cmd
    };
    let first = search(".", "18").output().unwrap();
    assert!(first.status.success(), "{first:?}");
    let page = String::from_utf8(first.stdout).unwrap();
    let token = continuation(&page);
    let reject = |cmd: &mut Command, id: &str, reason: &str| {
        let out = cmd.args(["--session", id]).output().unwrap();
        assert!(!out.status.success(), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(reason),
            "{out:?}"
        );
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(
            !text.contains("ledger(") && !text.contains("Session ID: "),
            "{text}"
        );
        assert!(!root.join(".cache/probe/sessions").exists());
    };
    reject(&mut search(".", "18"), "new:bad", "Invalid continuation");
    reject(
        search(".", "18").env("PROBE_SESSION_ID", "existing"),
        token,
        "PROBE_SESSION_ID",
    );
    reject(&mut search("queue.py", "18"), token, "first page changed");
    reject(&mut search(".", "19"), token, "first page changed");
    // Keep the lines and positions unchanged so a ranges-only check would pass.
    fs::write(file, source.replacen("ledger(10)", "ledger(11)", 1)).unwrap();
    reject(&mut search(".", "18"), token, "first page changed");
}

#[test]
fn exact_outline_can_continue_beyond_the_compact_fit_inventory() {
    let root = tempfile::tempdir().unwrap();
    for n in 0..18 {
        fs::write(
            root.path().join(format!("rule_{n:02}.py")),
            format!(
                "def process_{n:02}():\n    return record_transaction({})\n",
                n + 10
            ),
        )
        .unwrap();
    }
    let search = |limit: &[&str], id: Option<&str>| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_probe"));
        command
            .current_dir(root.path())
            .env("HOME", root.path())
            .env("USERPROFILE", root.path())
            .env_remove("PROBE_SESSION_ID")
            .args(["search", "record_transaction", ".", "--exact"])
            .args(limit);
        if let Some(value) = id {
            command.args(["--session", value]);
        }
        let out = command.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let limit = ["--max-tokens", "5000", "--max-results", "10"];
    let first = search(&limit, None);
    assert!(first.contains("More exact matches omitted"), "{first}");
    let second = search(&limit, Some(continuation(&first)));
    assert_eq!(first.matches("return record_transaction(").count(), 10);
    assert_eq!(second.matches("return record_transaction(").count(), 8);
    for n in 10..28 {
        let code = format!("return record_transaction({n})");
        assert_ne!(
            first.contains(&code),
            second.contains(&code),
            "{first}\n{second}"
        );
    }
    assert!(!second.contains("More exact matches omitted"), "{second}");
    let complete = search(&["--max-tokens", "5000"], None);
    assert!(!complete.contains("--session"), "{complete}");
}

#[test]
fn exact_search_can_continue_past_a_batch_of_files() {
    let root = tempfile::tempdir().unwrap();
    for file in 0..126 {
        let code = (0..6)
            .map(|n| {
                format!(
                    "fn thing_{file:03}_{n:02}() {{ queue::schedule_retry({}, {}) }}\n",
                    file + 100,
                    n + 10
                )
            })
            .collect::<String>();
        fs::write(root.path().join(format!("module{file:03}.rs")), code).unwrap();
    }
    let page = |token: Option<&str>| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_probe"));
        cmd.current_dir(root.path())
            .env("HOME", root.path())
            .env("USERPROFILE", root.path())
            .env_remove("PROBE_SESSION_ID")
            .args([
                "search",
                "schedule_retry",
                ".",
                "--exact",
                "--max-tokens",
                "5000",
            ]);
        if let Some(token) = token {
            cmd.args(["--session", token]);
        }
        let output = cmd.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let first = page(None);
    let second = page(Some(continuation(&first)));
    let calls = |s: &str| {
        s.lines()
            .filter_map(|line| {
                line.split_once("queue::schedule_retry(")
                    .map(|(_, call)| call.to_owned())
            })
            .collect::<std::collections::HashSet<_>>()
    };
    let seen = calls(&first);
    assert!(!seen.is_empty());
    assert!(
        calls(&second).difference(&seen).next().is_some(),
        "{second}"
    );
}
