//! A graph file choice can only narrow the current, budgeted graph.
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

const QUERY: &str = "open close";
const FIRST: &str = "--graph-file=first copy/io.py";
const SECOND: &str = "--graph-file=second/io.py";
const HEADER: &str = "Pattern: open close\nGraph files (relative paths and matching names)\n";

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (folder, name) in [("first copy", "open"), ("second", "close")] {
        let path = dir.path().join(folder);
        fs::create_dir(&path).unwrap();
        fs::write(
            path.join("io.py"),
            format!("def {name}():\n    return '{folder}'\n"),
        )
        .unwrap();
    }
    dir
}

fn run(root: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_probe"));
    if args.contains(&"--after-stdin") {
        // Empty stdin would fail even if the flags were compatible.
        let prior = root.join(".prior");
        fs::write(&prior, r#"["File: first copy/io.py\n1 def open():\n"]"#).unwrap();
        cmd.stdin(fs::File::open(prior).unwrap());
    }
    cmd.current_dir(root)
        .env("HOME", root)
        .env_remove("PROBE_DEBUG")
        .env_remove("PROBE_SESSION_ID")
        .args(args)
        .output()
        .unwrap()
}

fn read(root: &Path, args: &[&str]) -> String {
    let out = run(root, args);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn reject(root: &Path, args: &[&str]) {
    let out = run(root, args);
    assert!(
        !out.status.success() && out.stdout.is_empty(),
        "{args:?}: {out:?}"
    );
}

#[test]
fn listed_paths_round_trip_across_commands_even_with_a_shared_basename() {
    let dir = fixture();
    let root = dir.path();
    let menu = read(root, &["search", "--graph", "--graph-files", QUERY, "."]);
    assert_eq!(menu, read(root, &["related", QUERY, ".", "--graph-files"]));
    let entries: Vec<serde_json::Value> = menu
        .strip_prefix(HEADER)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(entries.len(), 2);
    for (path, name) in [("first copy/io.py", "open"), ("second/io.py", "close")] {
        assert!(
            entries.contains(&serde_json::json!({"path": path, "names": [name]})),
            "{menu}"
        );
    }
    let one = read(root, &["related", QUERY, ".", FIRST]);
    assert!(
        one.contains("File: first copy/io.py\n1 def open():\n2     return 'first copy'"),
        "{one}"
    );
    assert!(
        !one.contains("second") && !one.contains("def close"),
        "{one}"
    );
    assert_eq!(one, read(root, &["search", "--graph", QUERY, ".", FIRST]));
    let both = read(root, &["search", "--graph", QUERY, ".", FIRST, SECOND]);
    assert!(
        both.contains("return 'first copy'") && both.contains("return 'second'"),
        "{both}"
    );
}

#[test]
fn selectors_require_a_standalone_graph_and_exact_distinct_paths() {
    let dir = fixture();
    let root = dir.path();
    for flag in ["--graph-files", FIRST] {
        reject(root, &["search", QUERY, ".", flag]);
        reject(root, &["related", QUERY, ".", "--after-stdin", flag]);
    }
    for flag in [
        "--graph-files",
        FIRST,
        "--graph-file=io.py",
        "--graph-file=missing.py",
        "--graph-file=./second/io.py",
        "--graph-file=second/../second/io.py",
        &format!("--graph-file={}", root.join("second/io.py").display()),
    ] {
        reject(root, &["search", "--graph", QUERY, ".", FIRST, flag]);
    }
}

#[test]
fn off_page_choices_report_original_positions_and_no_paths_or_source() {
    let dir = fixture();
    let root = dir.path();
    fs::write(root.join("other.py"), "def different():\n    pass\n").unwrap();
    let expected = "Error: No excerpts on this graph page for --graph-file positions #2, #4 (1-based). Use --graph-files with the same query, root and budget or search those paths directly.\n";
    for mut args in [vec!["related"], vec!["search", "--graph"]] {
        args.extend([
            QUERY,
            ".",
            SECOND,
            "--graph-file=other.py",
            FIRST,
            "--graph-file=absent.py",
        ]);
        let out = run(root, &args);
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        assert_eq!(String::from_utf8(out.stderr).unwrap(), expected);
    }
    let out = run(root, &["related", QUERY, FIRST, FIRST]);
    assert!(out.stdout.is_empty() && !out.status.success());
    assert!(String::from_utf8(out.stderr)
        .unwrap()
        .contains("distinct graph paths"));
}

#[test]
fn previously_listed_files_must_still_match_and_be_in_scope() {
    let dir = fixture();
    let root = dir.path();
    let file = root.join("second/io.py");
    assert!(read(root, &["related", QUERY, "--graph-files"]).contains("second/io.py"));
    let check = || {
        assert!(!read(root, &["related", QUERY, "--graph-files"]).contains("second/io.py"));
        reject(root, &["related", QUERY, FIRST, SECOND]);
    };
    fs::write(&file, "def unrelated():\n    return 0\n").unwrap();
    check();
    fs::write(&file, "def close():\n    return 7\n").unwrap();
    fs::write(root.join(".gitignore"), "second/io.py\n").unwrap();
    check();
    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("io.py");
        fs::remove_file(root.join(".gitignore")).unwrap();
        fs::rename(file, &target).unwrap();
        std::os::unix::fs::symlink(target, root.join("second/io.py")).unwrap();
        check();
    }
}

#[test]
fn selecting_one_file_never_refills_clipped_rows_from_that_file() {
    let dir = fixture();
    let root = dir.path();
    let body: String = (0..50)
        .map(|i| format!("    update_state(item, {i})\n"))
        .collect();
    fs::write(
        root.join("first copy/io.py"),
        format!("def open():\n{body}"),
    )
    .unwrap();
    let graph = read(root, &["related", QUERY, "--max-tokens=256"]);
    let focused = read(root, &["related", QUERY, "--max-tokens=256", FIRST]);
    assert!(
        graph.contains("(token limit)") && graph.contains("def close"),
        "{graph}"
    );
    assert!(
        focused.contains("def open") && !focused.contains("second/io.py"),
        "{focused}"
    );
    for row in focused
        .lines()
        .filter(|line| line.starts_with(|c: char| c.is_ascii_digit()))
    {
        assert!(graph.lines().any(|line| line == row), "{row}\n{graph}");
    }
    let menu = read(
        root,
        &["related", QUERY, "--max-tokens=256", "--graph-files"],
    );
    let bpe = tiktoken_rs::cl100k_base().unwrap();
    for text in [menu, focused] {
        assert!(text.ends_with("... (token limit)\n"), "{text}");
        assert_eq!(text.matches("... (token limit)").count(), 1);
        assert!(bpe.encode_ordinary(&text).len() <= 256, "{text}");
    }
}
