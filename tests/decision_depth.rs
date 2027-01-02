//! Independent decisions can explain the same behavior across files.
//! Preserve the primary result, avoid inventing a call edge, and only
//! consume session entries that were actually shown.
use std::{fs, process::Command};
use tempfile::TempDir;

const QUERY: &str = "How does dispatch queue decide whether to send urgent jobs when paused?";

fn outline(dir: &TempDir, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .args(["search", QUERY, ".", "--format", "outline"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn queue_policy() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("dispatch.py"),
        r#"def dispatch_queue(queue, job):
    if queue.paused and not job.urgent:
        return "waiting"
    return queue.send(job)
"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("release.py"),
        r#"def update_state(queue):
    if queue.empty:
        return
    if queue.urgent:
        queue.paused = False
    elif queue.blocked:
        queue.paused = True
    queue.notify()
"#,
    )
    .unwrap();
    dir
}

#[test]
fn includes_a_separate_policy_even_when_the_primary_covers_the_terms() {
    let out = outline(&queue_policy(), &[]);
    let (primary, related) = out.split_once("Related definition").expect(&out);
    assert!(
        primary.contains("if queue.paused and not job.urgent:"),
        "{out}"
    );
    assert!(related.contains("queue.paused = False"), "{out}");
    assert!(related.contains("queue.paused = True"), "{out}");
    assert_eq!(out.matches("def update_state(").count(), 1, "{out}");
    assert!(!out.contains("called from"), "{out}");
}

#[test]
fn one_result_per_page_leaves_the_other_policy_available() {
    let dir = queue_policy();
    let page = || outline(&dir, &["--session", "dispatch", "--max-results", "1"]);
    let first = page();
    assert!(first.contains("def dispatch_queue("), "{first}");
    assert!(!first.contains("def update_state("), "{first}");
    let second = page();
    assert!(second.contains("def update_state("), "{second}");
    assert!(!second.contains("def dispatch_queue("), "{second}");
}

#[test]
fn ambiguous_receiver_does_not_pull_in_unrelated_methods() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("dispatch.ts"),
        r#"export function dispatchQueue(queue: Delivery, job: Job) {
    if (queue.paused && !job.urgent) return "waiting";
    return queue.send(job);
}
"#,
    )
    .unwrap();
    for name in ["Audio", "Video"] {
        let class = r#"class ChannelDelivery {
    send(job: Job) {
        if (job.urgent) {
            return "urgent-Channel";
        }
        if (job.expired) {
            return "expired-Channel";
        }
        return "normal-Channel";
    }
}
"#;
        fs::write(
            dir.path().join(format!("{name}.ts")),
            class.replace("Channel", name),
        )
        .unwrap();
    }
    let out = outline(&dir, &[]);
    assert!(out.contains("return queue.send(job);"), "{out}");
    assert!(!out.contains("send(job: Job)"), "{out}");
    assert!(!out.contains("called from"), "{out}");
}

#[test]
fn lengthy_verified_helpers_leave_the_independent_policy_for_next_page() {
    let dir = queue_policy();
    let mut source = String::from(
        "def dispatch_queue(queue, job):\n    if queue.paused and not job.urgent:\n        return park(queue)\n    prepare(queue)\n    return queue.send(job)\n",
    );
    for helper in ["park", "prepare"] {
        source.push_str(&format!("\ndef {helper}(q):\n"));
        for step in 0..27 {
            source.push_str(&format!("    q.step{step}()\n"));
        }
        source.push_str("    return q\n");
    }
    fs::write(dir.path().join("dispatch.py"), source).unwrap();
    let page = || outline(&dir, &["--session", "helpers"]);
    let first = page();
    assert!(
        first.contains("def park(") && first.contains("def prepare("),
        "{first}"
    );
    assert!(!first.contains("def update_state("), "{first}");
    let second = page();
    assert!(second.contains("queue.paused = False"), "{second}");
    assert!(!second.contains("def dispatch_queue("), "{second}");
}

#[test]
fn a_local_call_chain_stays_together_before_an_independent_policy() {
    let dir = queue_policy();
    fs::write(
        dir.path().join("dispatch.py"),
        r#"def dispatch_queue(queue, job):
    if queue.paused and not job.urgent:
        return park(queue)
    prepare(queue)
    return queue.send(job)

def park(q):
    q.wait()
    return q

def prepare(q):
    q.start()
    return q
"#,
    )
    .unwrap();
    let page = || outline(&dir, &["--session", "local"]);
    let first = page();
    assert!(
        first.contains("def park(") && first.contains("def prepare("),
        "{first}"
    );
    assert!(!first.contains("def update_state("), "{first}");
    let second = page();
    assert!(second.contains("queue.paused = False"), "{second}");
}
