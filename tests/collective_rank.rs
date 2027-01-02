//! Two policies have similar independent evidence. With just one related
//! slot, prefer the one backed by another matching implementation.
use std::{fs, process::Command};

const QUERY: &str = "How does dispatch queue decide whether to send urgent jobs when paused?";
const UPDATE: &str = r#"from policy import over_limit as blocked

def update_state(queue):
    if queue.empty:
        return
    if queue.urgent:
        queue.paused = False
    elif blocked(queue):
        queue.paused = True
    queue.notify()
"#;
const POLICY: &str = "def over_limit(queue):\n    return queue.size > 5 and not queue.urgent\n";

fn outline(update: &str, policy: &str, flags: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (path, source) in [
        ("dispatch.py", "def dispatch_queue(queue, job):\n    if queue.paused and not job.urgent:\n        return 'waiting'\n    return queue.send(job)\n"),
        ("archive.py", "def archive_state(queue):\n    if queue.empty:\n        return\n    if queue.urgent:\n        queue.paused = False\n    elif queue.blocked:\n        queue.paused = True\n    queue.notify()\n"),
        ("release.py", update),
        ("policy.py", policy),
    ] {
        fs::write(dir.path().join(path), source).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .args([
            "search",
            QUERY,
            ".",
            "--format",
            "outline",
            "--max-results",
            "2",
        ])
        .args(flags)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn secondary_policy_can_win_through_an_unshown_imported_decision() {
    let out = outline(UPDATE, POLICY, &[]);
    let (primary, related) = out.split_once("Related definition").expect(&out);
    assert!(primary.contains("def dispatch_queue("), "{out}");
    assert!(related.contains("elif blocked(queue):"), "{out}");
    assert!(!out.contains("def archive_state("), "{out}");
    assert!(!out.contains("called from"), "{out}");
}

#[test]
fn ignored_ambiguous_shadowed_and_unresolved_targets_cannot_break_the_tie() {
    for out in [
        outline(UPDATE, POLICY, &["--ignore", "policy.py"]),
        outline(UPDATE, &POLICY.repeat(2), &[]),
        outline(
            &UPDATE.replace("state(queue)", "state(queue, blocked)"),
            POLICY,
            &[],
        ),
        outline(
            &UPDATE.replace("def update", "blocked = other\ndef update"),
            POLICY,
            &[],
        ),
        outline(&UPDATE.replace("from policy", "from another"), POLICY, &[]),
    ] {
        assert!(out.contains("def dispatch_queue("), "{out}");
        assert!(out.contains("def archive_state("), "{out}");
        assert!(!out.contains("def update_state("), "{out}");
    }
}
