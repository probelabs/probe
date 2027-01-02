//! A short query may describe the decision without naming its helper.
//! Changing one visible constructor must change the extra context.
use std::{fs, process::Command};

fn outline(factory: &str, args: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("service.py"),
        r#"from nodes import parse_report
def emit_report(values, priority, missing):
    parts = []
    for record in parse_report(values):
        if priority:
            parts.append(record.render(missing))
    return parts
"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("nodes.py"),
        format!(
            r#"class Record:
    def __init__(self, value):
        self.value = value
    def render(self, missing):
        if self.value is None:
            return missing
        return self.value

def parse_report(values):
    for item in values:
        yield {factory}(item)
"#
        ),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", "emit_report priority missing", "."])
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

#[test]
fn visible_construction_and_invocation_support_a_short_read() {
    let out = outline("Record", &[]);
    assert!(
        out.contains("record.render(missing)") && out.contains("yield Record(item)"),
        "{out}"
    );
    assert!(
        out.contains("return missing") && out.contains("return self.value"),
        "{out}"
    );
}

#[test]
fn a_method_name_alone_cannot_justify_a_read() {
    let out = outline("Other", &[]);
    assert!(
        out.contains("record.render(missing)") && out.contains("yield Other(item)"),
        "{out}"
    );
    assert!(!out.contains("return missing"), "{out}");
}

#[test]
fn a_one_result_limit_preserves_the_entry_point() {
    let out = outline("Record", &["--max-results", "1"]);
    assert!(
        out.contains("def emit_report(") && !out.contains("return missing"),
        "{out}"
    );
}
