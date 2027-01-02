//! Only hint a bounded read when sibling branches hide the same state.
use serde_json::Value;
use std::{fs, process::Command};

fn project(same_field: bool) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let mut body = r#"pub struct PacketCache {
    fast_path: bool,
    position: usize,
}

impl PacketCache {
    pub fn new() -> Self {
        Self { fast_path: true, position: 0 }
    }
    pub fn clear(&mut self) {
        self.fast_path = false;
        self.position = 0;
    }
    pub fn drain(&mut self, size: usize) -> usize {
        match (self.fast_path, size) {
            (true, 0) => {
                self.fast_path = false;
                self.accept();
                self.update();
                self.position = 71;
                self.parse();
                self.notify();
                self.commit();
                self.flush();
                self.mark_finished();
            }
            (true, _) => {
                self.invalidate();
                self.notify();
                self.position = 92;
                self.fast_path = false;
                self.flush();
                self.mark_finished();
            }
            (false, _) => {
                self.fast_path = true;
                self.position = 24;
__FILLER__            }
        }
        size
    }
}
"#
    .replace(
        "__FILLER__",
        &"                self.replenish();\n".repeat(32),
    );
    if !same_field {
        body = body.replace("self.position = 24;", "self.counter = 24;");
    }
    fs::write(dir.path().join("buffer.rs"), body).unwrap();
    fs::write(dir.path().join("old.rs"),"impl OldCache {\n    pub fn drain(&mut self, size: usize) -> usize {\n        size\n    }\n}\n").unwrap();
    dir
}

fn cli(dir: &tempfile::TempDir, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .args(args)
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn hint(dir: &tempfile::TempDir) -> Value {
    let search = cli(dir, &["search", "PacketCache drain fast_path", "."]);
    assert!(search.contains("Implementation (outline)"), "{search}");
    assert!(!search.contains("self.position = 92;"), "{search}");
    let line = search
        .lines()
        .find_map(|l| l.strip_prefix("Follow-up: "))
        .unwrap_or_else(|| panic!("{search}"));
    serde_json::from_str(line).unwrap()
}

#[test]
fn hidden_state_across_sibling_arms_is_one_bounded_extract() {
    let dir = project(true);
    let hint = hint(&dir);
    let args = &hint["arguments"];
    assert_eq!(args["exact_lines"], true, "{hint}");
    let target = args["targets"].as_str().unwrap();
    assert!(target.ends_with("buffer.rs:30-37"), "{hint}");
    let out = cli(&dir, &["extract", target, "--exact-lines", "-o", "json"]);
    let extracted: Value = serde_json::from_str(&out).unwrap();
    let code = extracted["results"][0]["code"].as_str().unwrap();
    assert!(
        code.contains("self.position = 92;") && code.contains("self.position = 24;"),
        "{code}"
    );
    assert!(!code.contains("self.replenish();"), "{code}");
}

#[test]
fn independent_writes_keep_the_ambiguous_symbol_hint() {
    let dir = project(false);
    let hint = hint(&dir);
    assert!(
        hint["arguments"]["targets"]
            .as_str()
            .unwrap()
            .ends_with("old.rs:2"),
        "{hint}"
    );
}
