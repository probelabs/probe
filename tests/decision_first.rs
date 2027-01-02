use std::{fs, process::Command};

fn search(second: &str, args: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("policy.py"),
        r#"def validate_payload(data):
    """Check payload metadata before processing a strict record."""
    if not data.payload:
        raise ValueError("Invalid payload")

def validate_size(data):
    """Check the size of a strict record."""
    if data.size > 12:
        raise ValueError("Oversize record")
"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("work.py"),
        format!(
            r#"def handle_item(data, strict, checks):
    key = data.key
    value = data.value
    header = data.header
    sink = data.sink
    state = data.state
    other = data.other
    if strict:
        checks.validate_size(data)
        {second}
    sink.emit(key, value)
"#
        ),
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env("RAYON_NUM_THREADS", "2")
        .args([
            "search",
            "Why must a strict record validate payload and size before processing?",
            ".",
            "--format",
            "outline",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn guarded_operations_are_independent_source_evidence() {
    let out = search("checks.validate_payload(data)", &[]);
    let (_, related) = out.split_once("Related definition").expect(&out);
    assert!(related.contains("if strict:"), "{out}");
    assert!(related.contains("checks.validate_size(data)"), "{out}");
    assert!(related.contains("checks.validate_payload(data)"), "{out}");
    assert!(!related.contains("called from"), "{out}");
    assert!(!related.contains("state = data.state"), "{out}");
}

#[test]
fn comments_and_tight_limits_do_not_add_a_related_guard() {
    for out in [
        search("# checks.validate_payload(data)", &[]),
        search("checks.validate_payload(data)", &["--max-results", "2"]),
        search("checks.validate_payload(data)", &["--max-tokens", "128"]),
    ] {
        assert!(!out.contains("if strict:"), "{out}");
    }
}
