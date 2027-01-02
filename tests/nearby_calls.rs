//! Optional context for sparse calls must remain inside the searched source.
use std::{fs, path::Path, process::Command};

fn search(root: &Path, args: &[&str]) -> String {
    let result = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root)
        .env("HOME", root)
        .env("XDG_CACHE_HOME", root)
        .env("NO_COLOR", "1")
        .env("PROBE_SEARCH_NO_FOLD", "1")
        .env_remove("PROBE_SESSION_ID")
        .args(["search", "source.lookup(", ".", "--exact"])
        .args(args)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn sparse_calls_keep_the_decision_after_a_reassignment_with_and_without_a_limit() {
    let dir = tempfile::tempdir().unwrap();
    for index in 0..2 {
        fs::write(dir.path().join(format!("worker_{index}.py")), format!(
            "def render_{index}(source, key):\n    item = source.lookup(key)\n    item = normalize(item)\n    if item is None:\n        return fallback_{index}()\n    return item\n\ndef unrelated_{index}():\n    return somewhere_else()\n"
        )).unwrap();
    }
    for args in [
        &[][..],
        &["--max-tokens", "5000"],
        &["--max-tokens", "10000"],
    ] {
        let reply = search(dir.path(), args);
        for index in 0..2 {
            assert_eq!(
                reply.matches(&format!("return fallback_{index}()")).count(),
                1,
                "{reply}"
            );
        }
        assert_eq!(
            reply.matches("item = source.lookup(key)").count(),
            2,
            "{reply}"
        );
        assert!(!reply.contains("somewhere_else"), "{reply}");
    }
}

#[test]
fn nearby_calls_do_not_expand_every_site_in_an_inventory() {
    let dir = tempfile::tempdir().unwrap();
    let text = (0..32)
        .map(|i| {
            format!("def step_{i}(source):\n    source.lookup({i})\n    unrelated_step({i})\n")
        })
        .collect::<String>();
    fs::write(dir.path().join("sites.py"), text).unwrap();
    for args in [&[][..], &["--max-tokens", "10000"]] {
        let reply = search(dir.path(), args);
        assert!(!reply.contains("unrelated_step("), "{reply}");
        for i in 0..32 {
            assert_eq!(
                reply.matches(&format!("source.lookup({i})")).count(),
                1,
                "{reply}"
            );
        }
    }
}

#[test]
fn an_explicit_session_only_returns_the_call_and_its_context_once() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("worker.py"),
        "def render(source, key):\n    item = source.lookup(key)\n    item = normalize(item)\n    if item is None:\n        return fallback()\n    return item\n",
    ).unwrap();
    let args = &["--max-tokens", "5000", "--session", "fresh123"];
    let first = search(dir.path(), args);
    let next = search(dir.path(), args);
    for row in ["item = source.lookup(key)", "return fallback()"] {
        assert_eq!(first.matches(row).count(), 1, "{first}");
        assert!(!next.contains(row), "{next}");
    }
}
