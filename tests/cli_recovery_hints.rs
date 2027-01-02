use std::{
    fs,
    path::Path,
    process::{Command, Output},
};
use tempfile::tempdir;

fn run(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root)
        .env("HOME", root)
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(args)
        .output()
        .unwrap()
}

fn parse_error(args: &[&str]) -> String {
    let dir = tempdir().unwrap();
    let output = run(dir.path(), args);
    assert_eq!(output.status.code(), Some(2), "{args:?} {output:?}");
    assert!(output.stdout.is_empty(), "{args:?} {output:?}");
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn nested_filename_example_selects_the_intended_file() {
    let file = parse_error(&["search", "load", ".", "--file", "Store.go"]);
    assert!(
        file.contains("probe search NAME FILE")
            && file.contains("probe search 'NAME file:**/FILE.ext'")
            && !file.contains("--files-only")
            && !file.contains("Store.go"),
        "{file}"
    );
    let err = parse_error(&["search", "load", ".", "--filter", "Store.go"]);
    assert!(
        err.contains("probe search 'NAME file:**/FILE.ext'"),
        "{err}"
    );
    let root = tempdir().unwrap();
    let folder = root.path().join("a/b");
    fs::create_dir_all(&folder).unwrap();
    for (file, value) in [("Store.go", "wanted"), ("Other.go", "unrelated")] {
        fs::write(
            folder.join(file),
            format!("package sample\nfunc load() string {{ return \"{value}\" }}\n"),
        )
        .unwrap();
    }
    let result = run(root.path(), &["search", "load file:**/Store.go", "."]);
    assert!(result.status.success());
    let text = String::from_utf8(result.stdout).unwrap();
    assert!(
        text.contains("wanted") && !text.contains("unrelated"),
        "{text}"
    );
}

#[test]
fn errors_suggest_supported_syntax_without_repeating_user_input() {
    for (args, error, tip) in [
        (
            &["search", "private-name", "--path", "private-file"][..],
            "unexpected argument '--path'",
            "probe search NAME FILE",
        ),
        (
            &["search", "private-name", "--filter", "private-dir/*"],
            "unexpected argument '--filter'",
            "probe search 'NAME file:tests/*' --allow-tests",
        ),
        (
            &["extract", "private-file:1", "--format", "outline"],
            "invalid value 'outline'",
            "probe extract FILE:LINE --format plain",
        ),
        (
            &["extract", "private-file:1", "--line-numbers"],
            "unexpected argument '--line-numbers'",
            "probe extract FILE:LINE --format json",
        ),
    ] {
        let stderr = parse_error(args);
        assert!(stderr.contains(error) && stderr.contains(tip), "{stderr}");
        assert!(!stderr.contains("private-"), "{stderr}");
    }
    let stderr = parse_error(&[
        "--question",
        "extract",
        "search",
        "NAME",
        "--path=private-file",
    ]);
    assert!(
        stderr.contains("probe search NAME FILE") && !stderr.contains("private-file"),
        "{stderr}"
    );
    let stderr = parse_error(&["extract", "FILE:1", "-ooutline"]);
    assert!(stderr.contains("--format outline-xml"), "{stderr}");
    let stderr = parse_error(&["search", "-e", "NAME", "--filter", "tests/*"]);
    assert!(stderr.contains("without --exact"), "{stderr}");
    for literal in ["--filter", "--file", "--path"] {
        let stderr = parse_error(&["search", "--exact", literal]);
        assert!(
            stderr.contains(&format!("--exact -- {literal}")),
            "{stderr}"
        );
    }
}

#[test]
fn missing_paths_offer_a_basename_retry_without_searching_other_roots() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("lib")).unwrap();
    fs::create_dir(root.join("empty")).unwrap();
    fs::write(
        root.join("lib/widget.py"),
        "def render(): return 'wanted'\n",
    )
    .unwrap();
    fs::write(root.join("other.py"), "def render(): return 'unrelated'\n").unwrap();
    let has_recipes = |s: &str| {
        s.contains("'NAME filename:FILE.ext' for the implementation")
            && s.contains("'+\"NAME\" filename:FILE.ext' for literal uses")
            && s.contains("without --exact")
    };
    for flag in ["-p", "--path"] {
        let err = parse_error(&["search", "render", flag, "widget.py"]);
        assert!(
            err.contains("probe search NAME FILE") && has_recipes(&err),
            "{err}"
        );
    }
    for args in [
        &["search", "render", "wrong/widget.py"][..],
        &["search", "render", "wrong/widget.py", "--exact"],
    ] {
        let reply = run(root, args);
        assert!(reply.status.success(), "{reply:?}");
        let text = String::from_utf8(reply.stdout).unwrap();
        assert!(
            text.contains("path does not exist") && has_recipes(&text),
            "{text}"
        );
        assert!(!text.contains("wanted") && !text.contains("unrelated"));
    }
    for literal in ["-p", "-prefix"] {
        let prefix = parse_error(&["search", "--exact", literal]);
        assert!(
            prefix.contains("full pattern") && !prefix.contains("--exact -- -p"),
            "{prefix}"
        );
    }
    let invalid = run(
        root,
        &["search", "render type:unknownfilekind", "wrong/widget.py"],
    );
    let message = String::from_utf8(invalid.stdout).unwrap();
    assert!(
        message.contains("recognized none") && !message.contains("filename:FILE.ext"),
        "{message}"
    );
    for args in [
        &["search", "render", "empty"][..],
        &["search", "render", "empty", "wrong/widget.py"],
    ] {
        let reply = run(root, args);
        assert!(reply.status.success(), "{reply:?}");
        let text = String::from_utf8(reply.stdout).unwrap();
        assert!(
            !text.contains("path does not exist") && !has_recipes(&text),
            "{text}"
        );
    }
    for query in [
        "render filename:widget.py",
        "+\"render\" filename:widget.py",
    ] {
        let result = run(root, &["search", query]);
        let text = String::from_utf8(result.stdout).unwrap();
        assert!(
            result.status.success() && text.contains("wanted") && !text.contains("unrelated"),
            "{text}"
        );
    }
}

#[test]
fn extract_accepts_search_token_limits_and_suggests_smaller_reads() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("task.rs"), "fn skip() {}\nfn wanted() {}\n").unwrap();
    for args in [
        &["extract", "task.rs:1-2", "--max-tokens", "10000"][..],
        &["extract", "--max-tokens=10000", "task.rs:1-2"],
    ] {
        let out = run(root, args);
        assert!(out.status.success(), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stdout).contains("wanted"));
    }
    let out = run(root, &["extract", "task.rs", "--max-tokens", "1"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && out.stdout.is_empty(), "{out:?}");
    assert!(
        err.contains("probe extract --bounded-lines FILE:START-END")
            && !err.contains("task.rs")
            && !err.contains("wanted"),
        "{err}"
    );
    let retry = run(root, &["extract", "--bounded-lines", "task.rs:2-20"]);
    assert!(retry.status.success(), "{retry:?}");
    let text = String::from_utf8(retry.stdout).unwrap();
    assert!(text.contains("wanted") && !text.contains("skip"), "{text}");
    let search = run(root, &["search", "wanted", ".", "--max-tokens", "10000"]);
    assert!(search.status.success(), "{search:?}");
    assert!(String::from_utf8_lossy(&search.stdout).contains("wanted"));
}

#[test]
fn unrelated_errors_do_not_get_recovery_hints() {
    for args in [
        &["extract", "search", "--path", "FILE"][..],
        &["extract", "search", "--file", "FILE"],
        &["search", "NAME", "--graph", "--file", "FILE"],
        &["search", "NAME", "-p", "FILE", "--graph"],
        &["search", "NAME", "--graph", "--path", "FILE"],
        &["--question", "search", "--filter", "tests/*"],
        &["config", "show", "--format", "outline"],
        &["extract", "--context", "outline", "--format", "outline"],
        &["extract", "--format", "outlines"],
        &["search", "NAME", "--paths", "FILE"],
        &["search", "NAME", "--line-numbers"],
        &["search", "extract", "--max-tokens", "invalid"],
        &[
            "--question",
            "extract",
            "config",
            "show",
            "--max-tokens",
            "10",
        ],
        &[
            "search",
            "NAME",
            "--question=--path",
            "--bad",
            "--",
            "--filter",
        ],
        &["search", "--graph", "foo bar", "--filter", "tests/*"],
        &["search", "foo bar", "--filter", "tests/*", "--graph"],
    ] {
        let stderr = parse_error(args);
        assert!(
            !stderr.contains("probe search NAME")
                && !stderr.contains("probe search 'NAME")
                && !stderr.contains("probe extract FILE:LINE")
                && !stderr.contains("probe extract --bounded-lines"),
            "{args:?} {stderr}"
        );
    }
}

#[test]
fn examples_work_and_literal_paths_and_help_stay_valid() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    for folder in ["tests", "--path"] {
        fs::create_dir(root.join(folder)).unwrap();
        fs::write(
            root.join(folder).join("example.rs"),
            "fn unique_marker() {}\n",
        )
        .unwrap();
    }
    for (args, expected) in [
        (
            &["search", "unique_marker", "--", "--path"][..],
            "fn unique_marker",
        ),
        (
            &["search", "unique_marker file:tests/*", "--allow-tests"],
            "fn unique_marker",
        ),
        (
            &[
                "extract",
                "tests/example.rs:1",
                "--allow-tests",
                "--format",
                "plain",
            ],
            "fn unique_marker",
        ),
        (&["search", "--help", "--filter"], "Usage:"),
        (&["extract", "--help", "--format", "outline"], "Usage:"),
    ] {
        let output = run(root, args);
        assert!(output.status.success(), "{args:?} {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains(expected),
            "{args:?} {output:?}"
        );
        assert!(
            !String::from_utf8_lossy(&output.stderr).contains("tip:"),
            "{args:?} {output:?}"
        );
    }
    let output = run(
        root,
        &[
            "search",
            "unique_marker",
            "./--path/example.rs",
            "--format",
            "json",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let page: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(page["results"].as_array().unwrap().len(), 1);
}

#[test]
fn help_distinguishes_literal_uses_and_independent_range_reads() {
    let dir = tempdir().unwrap();
    let help = |args: &[&str]| {
        let output = run(dir.path(), args);
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let menu = help(&["--help"]);
    let search = help(&["search", "--help"]);
    let extract = help(&["extract", "--help"]);
    for page in [&menu, &search] {
        assert!(
            page.contains("--exact") && page.contains("--graph"),
            "{page}"
        );
    }
    for page in [&menu, &search, &extract] {
        assert!(page.contains("--bounded-lines --keep-going"));
        assert!(page.contains("256 KiB") && page.contains("Omit --keep-going"));
        assert!(!page.contains("400 lines"), "{page}");
    }

    let root = dir.path();
    fs::write(root.join("a.rs"), "fn first() {}\nfn second() {}\n").unwrap();
    assert!(search.contains("stopping at EOF") && search.contains("--exact-lines alone"));
    let estimated = run(root, &["extract", "--bounded-lines", "a.rs:2-900"]);
    assert!(estimated.status.success(), "{estimated:?}");
    assert!(String::from_utf8(estimated.stdout)
        .unwrap()
        .contains("fn second()"));
    let exact = run(root, &["extract", "--exact-lines", "a.rs:2-900"]);
    assert!(!exact.status.success() && exact.stdout.is_empty());
    let mut args = vec!["extract", "--bounded-lines", "a.rs:1-2", "missing.rs:1-2"];
    let strict = run(root, &args);
    assert!(!strict.status.success());
    assert!(strict.stdout.is_empty());
    args.push("--keep-going");
    let partial = run(root, &args);
    assert!(partial.status.success(), "{partial:?}");
    let text = String::from_utf8(partial.stdout).unwrap();
    assert!(text.contains("Skipped targets (1-based): 2") && text.contains("fn second()"));
}

#[test]
fn graph_names_with_dollar_signs_keep_their_spelling_on_retry() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("cart.js"),
        "export function load($item) { return $item.value; }\n",
    )
    .unwrap();
    for query in ["$item load", "cart.$item load", "load value$"] {
        let rejected = run(root, &["search", query, ".", "--graph"]);
        assert!(!rejected.status.success() && rejected.stdout.is_empty());
        let err = String::from_utf8(rejected.stderr).unwrap();
        assert!(err.contains("names containing $"), "{err}");
        assert!(err.contains("probe search '$item load' ."), "{err}");
        assert!(err.contains("Omit --graph"), "{err}");
        assert!(!err.contains("cart.$item") && !err.contains("value$"));
    }
    let scoped = run(
        root,
        &[
            "search",
            "$item load",
            ".",
            "--graph",
            "--graph-file",
            "cart.js",
        ],
    );
    assert!(!scoped.status.success() && scoped.stdout.is_empty());
    assert!(String::from_utf8_lossy(&scoped.stderr).contains("original scope"));
    let retry = run(root, &["search", "$item load", "."]);
    assert!(retry.status.success(), "{retry:?}");
    let text = String::from_utf8(retry.stdout).unwrap();
    assert!(text.contains("Pattern: $item load"), "{text}");
    assert!(text.contains("return $item.value"), "{text}");
}
