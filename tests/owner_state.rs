//! A state transition on a typed field may span multiple short methods.
use std::{fs, process::Command};

const PROGRESS: &str = r#"pub struct Tracker<I> {
    input: I,
    remaining: Vec<usize>,
    pending: Vec<usize>,
}

pub fn initialize<I>(input: I, count: usize) -> Tracker<I> {
    Tracker { input, remaining: (0..count).collect(), pending: Vec::new() }
}

impl<I> Tracker<I> {
    /// Returns current stream position.
    pub fn current(&self) -> usize {
        self.remaining.len()
    }

    /// Returns stream capacity.
    pub fn capacity(&self) -> usize {
        self.pending.len()
    }

    /// Restart the initialized stream and reserve space.
    pub fn restart(&mut self, count: usize) {
        self.remaining.clear();
        self.remaining.extend(0..count);
        self.pending.reserve(count);
    }
}
"#;
const STREAM: &str = r#"use super::progress::{initialize, Tracker};
pub struct Stream<I> {
    state: Tracker<I>,
}

pub fn build<I>(input: I) -> Stream<I> {
    Stream { state: initialize(input, 1) }
}

impl<I> Stream<I> {
    fn advance(&mut self) {
        if self.state.current() < self.state.capacity() {
            self.state.restart(self.state.current() + 1);
        }
    }
}
"#;

fn search(progress: &str, stream: &str, options: &[&str]) -> String {
    query(
        progress,
        stream,
        "Stream initialize restart reserve",
        options,
    )
}

fn query(progress: &str, stream: &str, pattern: &str, options: &[&str]) -> String {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("src");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("lib.rs"), "mod progress;\nmod stream;\n").unwrap();
    fs::write(dir.join("progress.rs"), progress).unwrap();
    fs::write(dir.join("stream.rs"), stream).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root.path())
        .env("HOME", root.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("DEBUG")
        .env_remove("PROBE_DEBUG")
        .args(["search", pattern, ".", "--session", "replay"])
        .args(options)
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
fn follows_the_typed_field_to_its_initializer_and_getters() {
    let out = search(PROGRESS, STREAM, &[]);
    for code in [
        "state: initialize(input, 1)",
        "self.state.restart(",
        "self.pending.len()",
        "self.remaining.len()",
        "self.pending.reserve(count)",
    ] {
        assert!(out.contains(code), "{out}");
    }
}

#[test]
fn specialization_or_result_limit_prevents_the_bundle() {
    for out in [
        search(
            PROGRESS,
            &STREAM.replace("state: Tracker<I>", "state: Tracker<u16>"),
            &[],
        ),
        search(PROGRESS, STREAM, &["--max-results", "3"]),
    ] {
        assert!(out.contains("self.pending.reserve(count)"), "{out}");
        assert!(
            !out.contains("self.state.restart(") && !out.contains("self.remaining.len()"),
            "{out}"
        );
    }
}

#[test]
fn a_type_parameter_on_the_struct_can_shadow_the_import() {
    let progress = PROGRESS
        .replace("<I>", "")
        .replace("input: I", "input: usize");
    let stream = STREAM
        .replace("Tracker<I>,", "Tracker,")
        .replace("struct Stream<I>", "struct Stream<Tracker>")
        .replace("state: initialize(input, 1)", "state: input")
        .replace("impl<I> Stream<I>", "impl<I: Operations> Stream<I>");
    let out = search(&progress, &stream, &[]);
    assert!(out.contains("self.pending.reserve(count)"), "{out}");
    assert!(!out.contains("self.state.restart("), "{out}");
}

#[test]
fn an_explicitly_named_factory_still_appears_when_two_can_initialize_the_field() {
    let stream = format!(
        "{STREAM}pub fn another<I>(input: I) -> Stream<I> {{\n    Stream {{ state: initialize(input, 2) }}\n}}\n"
    );
    for (name, other) in [("build", "another"), ("another", "build")] {
        let pattern = format!("Stream {name} initialize restart reserve");
        let out = query(PROGRESS, &stream, &pattern, &[]);
        assert!(out.contains(&format!("fn {name}")), "{out}");
        assert!(!out.contains(&format!("fn {other}")), "{out}");
    }
}

#[test]
fn unrelated_or_competing_factories_must_not_resolve_an_initializer() {
    for stream in [
        STREAM.replace(
            "Stream { state: initialize(input, 1) }",
            "let _ = initialize(42, 1);\n    Stream { state: default_state(input) }",
        ),
        format!("{STREAM}pub fn another<I>(input: I) -> Stream<I> {{\n    Stream {{ state: initialize(input, 2) }}\n}}\n"),
    ] {
        let out = search(PROGRESS, &stream, &[]);
        assert!(out.contains("self.state.restart("), "{out}");
        assert!(!out.contains("fn build") && !out.contains("fn another"), "{out}");
    }
}
