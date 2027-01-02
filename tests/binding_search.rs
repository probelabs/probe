//! Public invocation, limit and session contracts for the local binding path.
use std::{fs, process::Command};
use tempfile::TempDir;

fn search(dir: &TempDir, query: &str, args: &[&str]) -> (String, bool) {
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("PROBE_TRACE_RETRIEVAL", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .args(["search", query, "."])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    (
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("[\"macro_links\","),
    )
}

const SOURCE: &str = r#"macro_rules! make_source {
  ($id:ident) => {
    fn $id() -> bool {false}
  };
  ($id:ident $arg:tt) => {
    fn $id() -> bool { $arg }
  };
}
make_source!(fetch_ok true);
make_source!(fetch_err);
"#;
const QUERY: &str = "fetch_ok make_source";

#[test]
fn shows_selected_arm_preserves_other_reads_and_obeys_limits() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("rules.rs"), SOURCE).unwrap();
    let (first, linked) = search(&dir, QUERY, &["--session", "arms"]);
    assert!(
        linked
            && first.contains("fn $id() -> bool { $arg }")
            && first.contains("make_source!(fetch_ok true)"),
        "{first}"
    );
    assert!(
        !first.contains("false")
            && !first.contains("fetch_err")
            && !first.contains("matching identifiers"),
        "{first}"
    );
    let (next, linked) = search(&dir, QUERY, &["--session", "arms"]);
    assert!(
        !linked && !next.contains("fn $id() -> bool { $arg }"),
        "{next}"
    );
    for args in [
        ["--max-results", "2"],
        ["--max-tokens", "12"],
        ["--max-bytes", "22"],
    ] {
        let (result, linked) = search(&dir, QUERY, &args);
        assert!(!linked, "{args:?} {result}");
    }
    for flag in ["--exact", "--no-merge"] {
        let (result, linked) = search(&dir, QUERY, &[flag]);
        assert!(!linked, "{flag} {result}");
    }
}

#[test]
fn avoids_false_resolution_when_evidence_is_ambiguous() {
    let dir = tempfile::tempdir().unwrap();
    for source in [
        SOURCE.replace("fetch_err", "fetch_ok"),
        SOURCE.replace("fetch_ok true", "fetch_ok nested!(arg)"),
        SOURCE.replace("($id:ident)", "($id:expr)"),
        SOURCE.replace(
            "fn $id() -> bool { $arg }",
            "fn unrelated() -> bool { $arg }",
        ),
        SOURCE.replace(
            "make_source!(fetch_ok",
            "# [ cfg(test) ]\nmake_source!(fetch_ok",
        ),
        SOURCE.replace(
            "make_source!(fetch_ok true);",
            "make_source!(fetch_ok true); const OTHER: u8 = 1;",
        ),
        SOURCE.replace(
            "fn $id() -> bool { $arg }",
            "#[cfg(test)]\n    fn $id() -> bool { $arg }",
        ),
        format!("#![cfg(test)]\n{SOURCE}"),
        format!("{SOURCE}pub fn make_source() -> bool {{ fetch_ok() }}\n"),
    ] {
        fs::write(dir.path().join("rules.rs"), &source).unwrap();
        let (result, linked) = search(&dir, QUERY, &["--allow-tests"]);
        assert!(!linked, "{source}\n{result}");
    }
}

#[test]
fn keeps_other_candidate_visible_on_tied_files() {
    let dir = tempfile::tempdir().unwrap();
    for f in ["left.rs", "right.rs"] {
        fs::write(dir.path().join(f), SOURCE).unwrap();
    }
    let (result, linked) = search(&dir, QUERY, &[]);
    assert!(
        !linked && result.contains("left.rs") && result.contains("right.rs"),
        "{result}"
    );
}

#[test]
fn template_using_a_callback_keeps_its_definition_or_abstains() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("route.rs"),
        r#"
macro_rules! adapter {
    ($ty:ident, $run:ident) => {
        impl $ty { fn execute_task() { crate::workers::$run(); } }
    };
}
adapter!(Converter, convert_bytes);
"#,
    )
    .unwrap();
    let query = "Converter convert_bytes execute_task";
    let callback = "pub fn convert_bytes() { process_buffer(); }";
    fs::write(dir.path().join("workers.rs"), callback).unwrap();
    let (result, linked) = search(&dir, query, &[]);
    assert!(
        linked && result.contains(callback) && result.contains("$run()"),
        "{result}"
    );
    fs::write(dir.path().join("spare.rs"), callback).unwrap();
    assert!(!search(&dir, query, &[]).1);
    fs::write(dir.path().join("spare.rs"), "").unwrap();
    fs::write(
        dir.path().join("workers.rs"),
        format!("#[cfg(test)]\n{callback}"),
    )
    .unwrap();
    assert!(!search(&dir, query, &[]).1);
}
