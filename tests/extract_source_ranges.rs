//! A location copied from search is a minimum extent for syntax extraction.
use probe_code::extract::process_file_for_extraction;
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::process::Command;

#[test]
fn syntax_expansion_never_drops_either_edge_of_a_request() {
    let dir = tempfile::tempdir().unwrap();
    for (name, text) in [
        (
            "calc.py",
            "def run(x):\n    \"\"\"Calculate twice.\"\"\"\n    return x * 2\n",
        ),
        (
            "core.js",
            "class Example {\n  evaluate(x) {\n    return x * 2;\n  }\n}\n",
        ),
        (
            "core.ts",
            "class Example {\n  evaluate(x: number) {\n    return x * 2;\n  }\n}\n",
        ),
        (
            "calc.rs",
            "fn run(x: i32) -> i32 {\n    let y = x * 2;\n    y\n}\n",
        ),
        (
            "calc.go",
            "package calc\nfunc Run(x int) int {\n\treturn x * 2\n}\n",
        ),
        ("notes.txt", "α\r\n\r\nline three\r\nend"),
    ] {
        let path = dir.path().join(name);
        fs::write(&path, text).unwrap();
        let lines: Vec<_> = text.lines().collect();
        for first in 1..=lines.len() {
            for last in first..=lines.len() {
                let row = process_file_for_extraction(
                    &path,
                    Some(first),
                    Some(last),
                    None,
                    true,
                    0,
                    None,
                    false,
                    false,
                )
                .unwrap();
                let (lo, hi) = row.lines;
                assert!(
                    lo <= first && hi >= last,
                    "{name}:{first}-{last} returned {lo}-{hi}"
                );
                assert_eq!(row.code, lines[lo - 1..hi].join("\n"));
            }
        }
        let marked = HashSet::from([0, 1, lines.len() + 1]);
        let row = process_file_for_extraction(
            &path,
            None,
            None,
            None,
            true,
            0,
            Some(&marked),
            false,
            false,
        )
        .unwrap();
        assert_eq!(row.lines, (1, lines.len()), "{name}");
        assert_eq!(row.matched_lines.as_deref(), Some(&[1, lines.len()][..]));
    }
}

#[test]
fn empty_files_have_no_line_targets() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("blank.py");
    fs::write(&file, "").unwrap();
    for (start, end, set) in [
        (Some(1), None, None),
        (Some(1), Some(2), None),
        (None, None, Some(HashSet::from([1]))),
    ] {
        let res = process_file_for_extraction(
            &file,
            start,
            end,
            None,
            true,
            0,
            set.as_ref(),
            false,
            false,
        );
        assert!(res.is_err_and(|e| e.to_string().contains("empty file")));
    }
}

#[test]
fn stdin_and_arguments_preserve_disjoint_source_locations() {
    use std::io::Write;
    use std::process::Stdio;
    let dir = tempfile::tempdir().unwrap();
    let text = "one\ntwo\nthree\nfour\nfive\nsix\nseven\n";
    fs::write(dir.path().join("notes.txt"), text).unwrap();
    let extract = |via_stdin: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_probe"));
        cmd.current_dir(dir.path())
            .args(["extract", "--format", "json", "--context", "0"])
            .env_remove("DEBUG")
            .env_remove("PROBE_DEBUG")
            .stdout(Stdio::piped());
        let output = if via_stdin {
            let mut child = cmd.stdin(Stdio::piped()).spawn().unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(b"notes.txt:2-3\nnotes.txt:6:2-7:4\nnotes.txt:2-3\n")
                .unwrap();
            child.wait_with_output().unwrap()
        } else {
            cmd.args(["notes.txt:2-3", "notes.txt:6:2-7:4"])
                .output()
                .unwrap()
        };
        assert!(output.status.success());
        let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
        let mut rows: Vec<_> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["lines"].to_string(),
                    r["code"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        rows.sort();
        rows
    };
    let expected = vec![
        ("[2,3]".into(), "two\nthree".into()),
        ("[6,7]".into(), "six\nseven".into()),
    ];
    assert_eq!(extract(false), expected);
    assert_eq!(extract(true), expected);
}

#[test]
fn syntax_ranges_still_clamp_to_existing_lines() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("code.txt");
    fs::write(&file, "zero\none\ntwo\n").unwrap();
    for (start, end, expected) in [(2, 1, (2, 2)), (0, usize::MAX, (1, 3)), (99, 100, (3, 3))] {
        let row = process_file_for_extraction(
            &file,
            Some(start),
            Some(end),
            None,
            true,
            0,
            None,
            false,
            false,
        )
        .unwrap();
        assert_eq!(row.lines, expected);
    }
}

#[test]
fn default_reads_respect_gitignore_for_locations_and_symbols() {
    use std::io::Write;
    use std::process::Stdio;
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join(".git")).unwrap();
    fs::write(dir.path().join(".gitignore"), "/generated.py\n").unwrap();
    fs::write(
        dir.path().join("generated.py"),
        "def hidden():\n    return 4815\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("source.py"),
        "def visible():\n    return 1623\n",
    )
    .unwrap();
    for target in ["generated.py", "generated.py#hidden", "generated.py:1-2"] {
        for via_stdin in [false, true] {
            for flags in [
                &[][..],
                &["--no-gitignore"],
                &["--no-gitignore", "--ignore", "gen*.py"],
            ] {
                let mut cmd = Command::new(env!("CARGO_BIN_EXE_probe"));
                cmd.current_dir(dir.path())
                    .args(["extract", "--format", "json"])
                    .args(flags)
                    .env_remove("PROBE_NO_GITIGNORE")
                    .env_remove("PROBE_DEBUG")
                    .env_remove("DEBUG")
                    .stdout(Stdio::piped());
                let output = if via_stdin {
                    let mut child = cmd.stdin(Stdio::piped()).spawn().unwrap();
                    writeln!(child.stdin.take().unwrap(), "{target}\nsource.py:1-2").unwrap();
                    child.wait_with_output().unwrap()
                } else {
                    cmd.args([target, "source.py:1-2"]).output().unwrap()
                };
                assert!(output.status.success());
                let body = String::from_utf8(output.stdout).unwrap();
                assert!(body.contains("1623"), "{body}");
                assert_eq!(
                    body.contains("4815"),
                    flags == ["--no-gitignore"],
                    "{via_stdin} {target} {flags:?} {body}"
                );
            }
        }
    }
}
