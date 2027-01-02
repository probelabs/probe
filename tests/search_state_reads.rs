//! Keep a partially shown branch and its deciding flag together.
use std::{fs, process::Command};

const QUEUE: &str = r#"package delivery

type Queue struct {
    policy *Policy
    flushOnFailure bool
    flush func()
}

func (q *Queue) Submit(work func() error) {
    q.policy.Submit(func() error {
        if q.flushOnFailure {
            defer q.policy.Wait()
        }
        prepare()
        start()
        check()
        observe()
        err := work()
        if err != nil && q.flushOnFailure {
            // Save results deterministically.
            // Duplicate failures must be filtered.
            // Record this before dropping delayed results.
            // It is essential after a call to WithFirstFailure().
            q.verify()
            q.flush()
            report(err)
            reset()
            release()

            return nil
        }
        return err
    })
}

func (q *Queue) Join() {
    q.policy.Wait()
}

// WithFirstFailure ensures only one error is saved.
func (q *Queue) WithFirstFailure() *Queue {
    q.verify()
    q.policy.WithFirstFailure()
    return q
}

// WithFlushOnFailure automatic mode.
func (q *Queue) WithFlushOnFailure() *Queue {
    q.verify()
    q.flushOnFailure = true
    return q
}

func (q *Queue) verify() {
    q.policy.verify()
}
"#;

fn search(src: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("queue.go"), src).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .args([
            "search",
            "WithFlushOnFailure WithFirstFailure",
            ".",
            "--session",
            "first",
            "--format",
            "outline",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn a_visible_action_recovers_its_guard_once_and_leaves_large_readers_compact() {
    let page = search(QUEUE);
    for source in [
        "q.flushOnFailure = true",
        "if err != nil && q.flushOnFailure",
        "q.flush()",
        "report(err)",
    ] {
        assert_eq!(page.matches(source).count(), 1, "{page}");
    }
    let big = QUEUE.replace("        prepare()", &"        prepare()\n".repeat(80));
    let page = search(&big);
    assert!(page.matches("prepare()").count() < 12, "{page}");
}
