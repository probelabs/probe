//! Search suggestions are based on visible invocation sites, not just method names.
use std::{fs, process::Command};

fn rust_search(body: &str, local: &str, query: &str) -> String {
    search(
        "batch.rs",
        body,
        query,
        format!(
            r#"struct Batch;
struct Other;

impl Batch {{
    pub fn flush_batch(&self, entries: &Other, offset: usize) -> usize {{
        if offset == 0 {{
            return 0;
        }}
        {body}
    }}

    {local}
}}

impl Other {{
    fn write_index(&self, offset: usize) -> usize {{
        offset + 20
    }}
}}
"#
        ),
    )
}

fn search(file: &str, body: &str, query: &str, src: String) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(file), src).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args([
            "search",
            query,
            ".",
            "--session",
            "reads",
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
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains(body), "{text}");
    text
}

const QUERY: &str = "flush_batch entries offset";
const LOCAL: &str = "fn write_index(&self, offset: usize) -> usize {
        offset + 10
    }";

#[test]
fn a_visible_self_call_does_not_request_an_unrelated_method() {
    let text = rust_search("self.write_index(offset)", LOCAL, QUERY);
    assert!(text.contains("offset + 10"), "{text}");
    assert!(!text.contains("Other.write_index"), "{text}");
}

#[test]
fn another_visible_receiver_on_the_same_line_preserves_its_option() {
    for body in [
        "self.write_index(offset) + entries.write_index(offset)",
        "entries.write_index(offset) + self.write_index(offset)",
    ] {
        let text = rust_search(body, LOCAL, QUERY);
        assert!(
            text.contains("Other.write_index · 3 lines · matching call name"),
            "{text}"
        );
    }
}

#[test]
fn a_method_requested_by_owner_is_not_filtered_by_an_incidental_call() {
    let text = rust_search(
        "self.write_index(offset)",
        LOCAL,
        "flush_batch entries Other write_index",
    );
    assert!(
        text.contains("Other.write_index · 3 lines · requested type"),
        "{text}"
    );
}

#[test]
fn separate_impl_blocks_preserve_the_actual_receiver() {
    let local = format!("}}\nimpl Batch {{\n    {LOCAL}");
    let text = rust_search("self.write_index(offset)", &local, QUERY);
    assert!(
        text.contains("Batch.write_index · 3 lines · matching call name"),
        "{text}"
    );
    assert!(!text.contains("Other.write_index"), "{text}");
}

#[test]
fn python_preserves_possible_overrides_and_rebound_receivers() {
    for (body, rebound) in [
        ("return self.write_index(offset)", false),
        (
            "self = entries\n        return self.write_index(offset)",
            true,
        ),
    ] {
        let src = format!(
            r#"class Batch:
    def flush_batch(self, entries, offset):
        if offset == 0:
            return 0
        {body}

    def write_index(self, offset):
        return offset + 10

class Other:
    def write_index(self, offset):
        return offset + 20
"#
        );
        let subclass = src.replace("class Other:", "class Other(Batch):");
        let overridden = search(
            "batch.py",
            "return self.write_index(offset)",
            QUERY,
            subclass,
        );
        assert!(
            overridden.contains("Other.write_index · 2 lines · matching call name"),
            "{overridden}"
        );
        let text = search("batch.py", "return self.write_index(offset)", QUERY, src);
        assert_eq!(
            text.contains("Other.write_index · 2 lines · matching call name"),
            rebound,
            "{text}"
        );
        if rebound {
            assert!(text.contains("self = entries"), "{text}");
        } else {
            assert!(text.contains("return offset + 10"), "{text}");
        }
    }
}
