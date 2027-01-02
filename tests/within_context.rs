use std::process::Command;

fn search(implementation: &str, flags: &[&str]) -> String {
    scoped_search(implementation, "fast Buffer rewind", flags)
}

fn scoped_search(implementation: &str, query: &str, flags: &[&str]) -> String {
    let root = tempfile::tempdir().unwrap();
    let driver = r#"pub enum Buffer {
    Fast(fast::Buffer),
    Slow(slow::Buffer),
}

impl Driver {
    /// Rewind the fast buffer and the active cursor.
    pub fn rewind(&mut self) {
        match self.buffer {
            Buffer::Fast(ref mut buffer) => buffer.rewind(),
            Buffer::Slow(ref mut buffer) => buffer.rewind(),
        }
    }
}
"#;
    std::fs::write(root.path().join("a.rs"), driver).unwrap();
    for (file, body) in [
        ("fast.rs", implementation),
        ("slow.rs", "self.cursor = 782;"),
    ] {
        std::fs::write(
            root.path().join(file),
            format!(
                "impl Buffer {{\n    pub fn rewind(&mut self) {{\n        {body}\n    }}\n}}\n"
            ),
        )
        .unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root.path())
        .args(["search", query, ".", "--format", "outline"])
        .args(flags)
        .env("HOME", root.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

const SHORT: &str = "self.cursor = 781;";

#[test]
fn names_recover_the_scoped_alternative_without_claiming_a_call_edge() {
    let out = search(SHORT, &[]);
    let code = out.split("fast.rs\n").nth(1).expect("fast implementation");
    assert!(code.contains("Alternative"), "{out}");
    assert!(
        code.lines()
            .any(|s| s.split_whitespace().next() == Some("3") && s.ends_with(SHORT)),
        "{out}"
    );
    assert!(!out.contains("self.cursor = 782;"), "{out}");
    assert!(!out.contains("called from"), "{out}");
}

#[test]
fn a_small_result_limit_preserves_the_primary_and_never_pulls_in_a_peer() {
    let out = search(SHORT, &["--max-results", "1"]);
    assert!(out.contains("match self.buffer"), "{out}");
    assert!(!out.contains(SHORT), "{out}");
}

#[test]
fn module_and_method_names_alone_do_not_expand_a_large_body() {
    let code = format!("{}{}", "self.update();\n        ".repeat(15), SHORT);
    let out = search(&code, &[]);
    assert!(out.contains("Alternative"), "{out}");
    assert!(!out.contains(SHORT), "{out}");
}

#[test]
fn focused_union_keeps_existing_guards_and_bindings_within_the_page_budget() {
    let root = tempfile::tempdir().unwrap();
    let src = format!(
        r#"def persist_record(output, record):
    if record.ready:
        saved_value = record.data()
        output.replay(saved_value)
{}    flushed = False
    gap_checkpoint = False
    for item in record.entries:
        if item.done:
            output.finish(item)
            flushed = True
        else:
            output.queue(item)
            gap_checkpoint = item.stale
    if not flushed:
        if gap_checkpoint:
            output.restore()
        output.finalize()
    return True
"#,
        "    output.advance()\n".repeat(44)
    );
    std::fs::write(root.path().join("policy.py"), &src).unwrap();
    for (flags, expanded) in [(&[][..], true), (&["--max-bytes", "480"][..], false)] {
        let output = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(root.path())
            .args([
                "search",
                "persist_record replay checkpoint",
                ".",
                "--format",
                "outline",
            ])
            .args(flags)
            .env("HOME", root.path())
            .env("NO_COLOR", "1")
            .env_remove("PROBE_SESSION_ID")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let view = String::from_utf8(output.stdout).unwrap();
        let visible = |n: usize| {
            let line = src.lines().nth(n - 1).unwrap().trim();
            view.lines().any(|s| {
                s.split_whitespace()
                    .next()
                    .and_then(|word| word.parse::<usize>().ok())
                    == Some(n)
                    && s.ends_with(line)
            })
        };
        for n in [2, 3, 4, 51, 52, 57, 62] {
            assert!(visible(n), "Lost source line {n} in {view}");
        }
        for n in 58..=61 {
            assert_eq!(visible(n), expanded, "Partial guard at {n} in {view}");
        }
    }
}

#[test]
fn module_owner_and_named_body_evidence_disambiguate_the_primary() {
    let out = scoped_search(
        "self.saved_cursor = 781;",
        "fast Buffer rewind saved_cursor",
        &["--max-results", "1"],
    );
    assert!(out.contains("self.saved_cursor = 781;"), "{out}");
    assert!(!out.contains("match self.buffer"), "{out}");
}
