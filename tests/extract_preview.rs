//! A symbol preview should tell the caller how to select exactly one match.
use serde_json::{json, Value};
use std::{fs, process::Command};
use tempfile::TempDir;

fn extract(dir: &TempDir, format: &str, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["extract", "--format", format])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn page(dir: &TempDir, args: &[&str]) -> Value {
    serde_json::from_str(&extract(dir, "json", args)).unwrap()
}

const PYTHON: &str = "class Local:
    def visit(self):
        return 901

class Remote:
    def visit(self):
        return 902

def extra():
    return 903
";

#[test]
fn preview_qualified_names_replay_with_the_same_coordinates() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("tasks.py"), PYTHON).unwrap();
    let preview = page(&dir, &["--dry-run", "tasks.py#visit"]);
    assert_eq!(preview["summary"]["count"], 2);
    assert!(preview["disambiguation"]
        .as_str()
        .unwrap()
        .contains("file#Owner.name"));
    for (name, lines) in [("Local.visit", [2, 3]), ("Remote.visit", [6, 7])] {
        let hit = preview["results"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["symbol_signature"] == name)
            .unwrap();
        assert_eq!(hit["lines"], json!(lines));
        assert!(hit.get("code").is_none());
        let found = page(&dir, &[&format!("tasks.py#{name}")]);
        assert_eq!(found["summary"]["count"], 1);
        assert_eq!(found["results"][0]["lines"], hit["lines"]);
    }
    let single = page(&dir, &["--dry-run", "tasks.py#Local.visit"]);
    assert_eq!(single["results"][0]["symbol_signature"], "Local.visit");
    assert!(single.get("disambiguation").is_none());
    for format in ["plain", "markdown", "color", "outline-diff"] {
        let out = extract(&dir, format, &["--dry-run", "tasks.py#Local.visit"]);
        assert!(out.contains("Local.visit") && out.contains("2-3"), "{out}");
        assert!(!out.contains("return 901"), "{out}");
    }
}

#[test]
fn identical_qualified_names_offer_literal_lines_instead_of_an_ambiguous_selector() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("Visits.java"),
        "class Visits {
    int visit(int count) { return 901; }
    int visit(String s) { return 902; }
}
",
    )
    .unwrap();
    let args = ["--dry-run", "Visits.java#Visits.visit"];
    let preview = page(&dir, &args);
    assert_eq!(preview["summary"]["count"], 2);
    assert!(preview["disambiguation"]
        .as_str()
        .unwrap()
        .contains("--exact-lines"));
    for hit in preview["results"].as_array().unwrap() {
        assert_eq!(hit["symbol_signature"], "Visits.visit");
        let lo = &hit["lines"][0];
        let hi = &hit["lines"][1];
        let found = page(&dir, &["--exact-lines", &format!("Visits.java:{lo}-{hi}")]);
        assert_eq!(found["results"][0]["lines"], hit["lines"]);
        let code = found["results"][0]["code"].as_str().unwrap();
        assert_ne!(code.contains("return 901"), code.contains("return 902"));
    }
    for format in ["xml", "outline-xml"] {
        let out = extract(&dir, format, &args);
        assert!(out.starts_with("<?xml"), "{out}");
        assert_eq!(
            out.matches("<symbol_signature>Visits.visit</symbol_signature>")
                .count(),
            2
        );
        assert!(
            out.contains("<start>2</start>") && out.contains("<end>3</end>"),
            "{out}"
        );
        assert!(
            out.contains("--exact-lines") && !out.contains("<code>"),
            "{out}"
        );
    }
    for targets in [&args[..], &args[1..]] {
        let out = extract(&dir, "plain", targets);
        assert!(
            out.contains("--exact-lines") && !out.contains("qualified name"),
            "{out}"
        );
    }
}

#[test]
fn unrelated_targets_do_not_trigger_advice_and_mixed_previews_are_stable() {
    let dir = tempfile::tempdir().unwrap();
    for file in ["a.py", "b.py"] {
        fs::write(dir.path().join(file), PYTHON).unwrap();
    }
    let args = [
        "--dry-run",
        "a.py#Local.visit",
        "a.py#extra",
        "b.py#Local.visit",
    ];
    let preview = page(&dir, &args);
    assert_eq!(preview["summary"]["count"], 3);
    assert!(preview.get("disambiguation").is_none());
    let out = extract(&dir, "plain", &args);
    assert!(
        !out.contains("qualified name") && !out.contains("--exact-lines"),
        "{out}"
    );
    let both = ["--dry-run", "b.py#visit", "a.py#visit"];
    let first = extract(&dir, "plain", &both);
    assert_eq!(first.matches("file#Owner.name").count(), 1);
    assert_eq!(first, extract(&dir, "plain", &both));
}

#[test]
fn same_line_overloads_do_not_promise_an_impossible_selector() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("Visits.java"),
        "class Visits { int visit(int n) { return 1; } int visit(String s) { return 2; } }\n",
    )
    .unwrap();
    let preview = page(&dir, &["--dry-run", "Visits.java#Visits.visit"]);
    assert_eq!(preview["summary"]["count"], 2);
    let advice = preview["disambiguation"].as_str().unwrap();
    assert!(advice.contains("share"));
    assert!(!advice.contains("--exact-lines"));
    let xml = extract(&dir, "outline-xml", &["Visits.java#Visits.visit"]);
    assert!(
        xml.starts_with("<?xml") && xml.contains("return 1") && xml.contains("return 2"),
        "{xml}"
    );
}

#[test]
fn a_qualified_preview_replays_without_local_bindings_in_other_methods() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("queue.py"), "class Queue:\n    def clear(self):\n        status = 2\n        return status\n    @property\n    def status(self):\n        return 7\n").unwrap();
    let hit = page(&dir, &["queue.py#Queue.status"]);
    assert_eq!(hit["summary"]["count"], 1, "{hit}");
    assert_eq!(hit["results"][0]["lines"], json!([5, 7]));
    fs::write(dir.path().join("queue.go"), "package example\ntype A struct{}\ntype B struct{}\nfunc (a *A) Reset() {}\nfunc (b B) Reset() {}\n").unwrap();
    let methods = page(&dir, &["--dry-run", "queue.go#Reset"]);
    for (index, name) in ["A.Reset", "B.Reset"].iter().enumerate() {
        let hit = &methods["results"][index];
        assert_eq!(hit["symbol_signature"], *name);
        let found = page(&dir, &[&format!("queue.go#{name}")]);
        assert_eq!(found["summary"]["count"], 1);
        assert_eq!(found["results"][0]["lines"], hit["lines"]);
    }
}
