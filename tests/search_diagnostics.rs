//! Debug output must not consume the agent's result budget or break parsing.
use std::{fs, path::Path, process::Command};

fn search(root: &Path, args: &[&str], flags: &[&str]) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_probe"));
    cmd.current_dir(root)
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("NO_COLOR", "1")
        .env("PROBE_ENABLE_LSP", "0")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("DEBUG")
        .env_remove("PROBE_DEBUG")
        .args(["search", "choose_task load_task", "."])
        .args(args);
    for name in flags {
        cmd.env(name, "1");
    }
    let out = cmd.output().unwrap();
    let log = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?} {flags:?} {log}");
    if flags.contains(&"DEBUG") && !args.contains(&"--graph") {
        assert!(log.contains("SEARCH TIMING INFORMATION"), "{log}");
    }
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn diagnostics_are_separate_from_source_ranking_and_graph_replies() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("jobs.py"),
        "def choose_task(key):\n    return load_task(key)\n\ndef load_task(key):\n    return key + 1\n").unwrap();
    fs::write(
        dir.path().join("other.py"),
        "def choose_task_or_default(key):\n    return key\n",
    )
    .unwrap();
    for args in [
        &["--format", "json", "--max-results", "1"][..],
        &["--format", "xml"],
        &["--format", "outline", "--max-results", "1"],
        &["--format", "plain"],
        &["--format", "color"],
        &["--graph", "--max-tokens", "1000"],
    ] {
        let ordinary = search(dir.path(), args, &[]);
        assert!(ordinary.contains("jobs.py"), "{args:?} {ordinary}");
        if args.contains(&"json") {
            let page: serde_json::Value = serde_json::from_str(&ordinary).unwrap();
            assert_eq!(page["summary"]["count"], 1);
        }
        for flags in [&["DEBUG"][..], &["PROBE_DEBUG"], &["DEBUG", "PROBE_DEBUG"]] {
            assert_eq!(
                search(dir.path(), args, flags),
                ordinary,
                "{args:?} {flags:?}"
            );
        }
    }
}
