//! Positional search paths share one inventory, ranking, budget and session cursor.
use serde_json::Value;
use std::{fs, path::Path, process::Command};

const CALLER: &str = "alpha/caller.py";
const WORKER: &str = "beta side/worker.py";

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for name in ["alpha", "beta side"] {
        fs::create_dir(root.join(name)).unwrap();
    }
    fs::write(
        root.join(CALLER),
        "def run_job(value):\n    return choose_task(value)\n",
    )
    .unwrap();
    fs::write(
        root.join(WORKER),
        "def choose_task(value):\n    return value + 1\n",
    )
    .unwrap();
    dir
}

fn run(root: &Path, args: &[&str], format: &str) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root)
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("NO_COLOR", "1")
        .env_remove("DEBUG")
        .env_remove("PROBE_DEBUG")
        .env_remove("PROBE_SESSION_ID")
        .args(args)
        .args(["--format", format])
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn json(root: &Path, args: &[&str]) -> Value {
    let text = run(root, args, "json");
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}"))
}

fn assert_files(page: &Value, expected: &[&str]) {
    let rows = page["results"].as_array().unwrap();
    assert_eq!(rows.len(), expected.len(), "{page}");
    assert_eq!(page["summary"]["count"], expected.len(), "{page}");
    for (row, path) in rows.iter().zip(expected) {
        assert!(
            Path::new(row["file"].as_str().unwrap()).ends_with(path),
            "{page}"
        );
    }
}

#[test]
fn mixed_roots_rank_and_limit_the_same_corpus_once() {
    let dir = fixture();
    let root = dir.path();
    let reference = json(
        root,
        &["search", "choose_task", ".", "--reranker", "lexical"],
    );
    assert_files(&reference, &[WORKER, CALLER]);

    // Widening the explicit file to its parent would change both the hits and the scores.
    fs::write(
        root.join("beta side/decoy.py"),
        "def choose_task(value): return value\n",
    )
    .unwrap();
    let args = [
        "search",
        "choose_task",
        "alpha",
        WORKER,
        "--reranker",
        "lexical",
    ];
    let union = json(root, &args);
    assert_eq!(union["results"], reference["results"]);
    for (limit, value) in [
        ("--max-results", "1"),
        ("--max-bytes", "55"),
        ("--max-tokens", "16"),
    ] {
        let page = json(root, &[&args[..], &[limit, value]].concat());
        assert_files(&page, &[WORKER]);
    }
}

#[test]
fn reversed_roots_continue_the_session_and_singletons_have_their_own_pages() {
    let dir = fixture();
    let page = |paths: &[&str]| {
        json(
            dir.path(),
            &[
                &["search", "choose_task"][..],
                paths,
                &["--session", "union", "--max-results", "1"],
            ]
            .concat(),
        )
    };
    let first = page(&["alpha", "beta side"]);
    assert_files(&first, &[WORKER]);
    assert!(first["results"][0]["code"]
        .as_str()
        .unwrap()
        .contains("def choose_task"));
    assert_files(&page(&["beta side"]), &[WORKER]);
    assert_files(&page(&["alpha"]), &[CALLER]);
    assert_files(&page(&["beta side", "alpha"]), &[CALLER]);
    assert_files(&page(&["alpha", "beta side"]), &[]);
}

#[test]
fn shorthand_accepts_multiple_files_and_overlapping_roots_do_not_repeat_hits() {
    let dir = fixture();
    let root = dir.path();
    fs::write(root.join("decoy.py"), "def choose_task(): pass\n").unwrap();
    let files = json(root, &["choose_task", WORKER, CALLER, "--exact"]);
    // As on a single root, the definition ranks ahead of its caller.
    assert_files(&files, &[WORKER, CALLER]);
    let overlap = json(
        root,
        &[
            "search",
            "choose_task",
            "alpha",
            CALLER,
            "./alpha",
            WORKER,
            WORKER,
            "--exact",
        ],
    );
    assert_eq!(overlap["results"], files["results"]);
}

#[test]
fn filename_only_matches_respect_filters_in_each_directory() {
    let dir = fixture();
    let root = dir.path();
    for folder in ["alpha", "beta side", "."] {
        for name in ["nightshift.py", "nightshift.js", "nightshift_skip.py"] {
            fs::write(root.join(folder).join(name), "value = 1\n").unwrap();
        }
    }
    let args = [
        "search",
        "nightshift",
        "beta side",
        "alpha",
        "--files-only",
        "--language",
        "python",
        "--ignore",
        "*_skip.py",
    ];
    let page = json(root, &args);
    assert_files(&page, &["alpha/nightshift.py", "beta side/nightshift.py"]);
    assert_files(
        &json(root, &[&args[..], &["--exclude-filenames"]].concat()),
        &[],
    );
}

#[test]
fn an_empty_first_directory_does_not_make_the_entire_scope_empty() {
    let dir = fixture();
    let root = dir.path();
    fs::create_dir(root.join("empty")).unwrap();
    let miss = run(
        root,
        &["search", "absent_marker", "empty", "alpha"],
        "outline",
    );
    assert!(miss.contains("No results found."), "{miss}");
    assert!(!miss.contains("No searchable files"), "{miss}");
    let filtered = run(
        root,
        &[
            "search",
            "absent_marker",
            "empty",
            "alpha",
            "--language",
            "rust",
        ],
        "outline",
    );
    assert!(
        filtered.contains("No searchable files in this scope."),
        "{filtered}"
    );
}

#[test]
fn one_unicode_character_is_a_valid_root() {
    let dir = fixture();
    let root = dir.path();
    fs::create_dir(root.join("猫")).unwrap();
    fs::write(root.join("猫/code.py"), "def nightshift(): pass\n").unwrap();
    for args in [
        vec!["search", "nightshift", "猫"],
        vec!["search", "nightshift", "alpha", "猫"],
    ] {
        assert_files(&json(root, &args), &["猫/code.py"]);
    }
}

#[cfg(unix)]
#[test]
fn linked_directory_and_direct_root_share_a_result() {
    let dir = fixture();
    let root = dir.path();
    std::os::unix::fs::symlink("../beta side", root.join("alpha/link")).unwrap();
    fs::write(
        root.join("beta side/nightshift.py"),
        "def roll_call(): pass\n",
    )
    .unwrap();
    assert_files(
        &json(
            root,
            &["search", "roll_call", "alpha", "beta side", "--exact"],
        ),
        &["beta side/nightshift.py"],
    );
    assert_files(
        &json(
            root,
            &["search", "nightshift", "alpha", "beta side", "--files-only"],
        ),
        &["beta side/nightshift.py"],
    );
}

#[test]
fn nested_scope_preserves_enclosing_directory_relevance() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for folder in ["src/apple", "src/payment"] {
        fs::create_dir_all(root.join(folder)).unwrap();
        fs::write(
            root.join(folder).join("api.py"),
            "def generate_invoice(amount):\n    return amount\n",
        )
        .unwrap();
    }
    for extra in ["src", "src/payment", "src/payment/api.py"] {
        let page = json(
            root,
            &[
                "search",
                "payment generate invoice",
                "src",
                extra,
                "--max-results",
                "1",
            ],
        );
        assert_files(&page, &["src/payment/api.py"]);
    }
}

#[cfg(unix)]
#[test]
fn local_directory_takes_precedence_over_dependency_notation() {
    let dir = fixture();
    let root = dir.path();
    fs::create_dir(root.join("js:widget")).unwrap();
    fs::write(root.join("js:widget/code.py"), "def spotlight(): pass\n").unwrap();
    fs::create_dir(root.join("widget")).unwrap();
    fs::write(root.join("widget/package.json"), r#"{"name":"widget"}"#).unwrap();
    fs::write(root.join("widget/decoy.py"), "def spotlight(): pass\n").unwrap();
    assert_files(
        &json(
            root,
            &["search", "spotlight", "js:widget", "alpha", "--exact"],
        ),
        &["js:widget/code.py"],
    );
}

#[cfg(unix)]
#[test]
fn file_symlinks_do_not_add_filename_duplicates() {
    let dir = fixture();
    let root = dir.path();
    fs::write(root.join("beta side/nightshift.py"), "def hello(): pass\n").unwrap();
    std::os::unix::fs::symlink(
        "../beta side/nightshift.py",
        root.join("alpha/nightshift.py"),
    )
    .unwrap();
    assert_files(
        &json(
            root,
            &["search", "nightshift", "alpha", "beta side", "--files-only"],
        ),
        &["beta side/nightshift.py"],
    );
}

#[test]
fn explicit_exclusions_apply_to_file_arguments_and_filename_hits() {
    let dir = fixture();
    let root = dir.path();
    for pattern in [WORKER, "beta side/", "beta side/*.py"] {
        assert_files(
            &json(
                root,
                &[
                    "search",
                    "choose_task",
                    CALLER,
                    WORKER,
                    "--ignore",
                    pattern,
                    "--exact",
                ],
            ),
            &[CALLER],
        );
    }
    for paths in [
        vec![WORKER],
        vec!["alpha", WORKER],
        vec!["beta side", WORKER],
    ] {
        let args = [
            &["search", "choose_task"][..],
            &paths,
            &["--ignore", "worker.py", "--exact"],
        ]
        .concat();
        let expected = if paths.contains(&"alpha") {
            vec![CALLER]
        } else {
            vec![]
        };
        assert_files(&json(root, &args), &expected);
    }
    assert_files(
        &json(
            root,
            &[
                "search",
                "worker",
                CALLER,
                WORKER,
                "--ignore",
                "worker.py",
                "--files-only",
            ],
        ),
        &[],
    );
}

#[test]
fn library_outlines_defer_session_commit_until_rendered() {
    use probe_code::search::{
        perform_probe, search_runner::perform_probe_for_outline, SearchOptions,
    };
    let dir = fixture();
    let id = dir.path().file_name().unwrap().to_string_lossy();
    let options = SearchOptions {
        path: dir.path(),
        queries: &["choose_task".to_string()],
        files_only: false,
        custom_ignores: &[],
        exclude_filenames: true,
        language: None,
        reranker: "hybrid",
        frequency_search: false,
        max_results: None,
        max_bytes: None,
        max_tokens: None,
        allow_tests: false,
        no_merge: true,
        merge_threshold: None,
        dry_run: false,
        session: Some(&id),
        timeout: 30,
        question: None,
        exact: true,
        no_gitignore: false,
        lsp: false,
    };
    assert_eq!(
        perform_probe_for_outline(&options).unwrap().results.len(),
        2
    );
    assert_eq!(perform_probe(&options).unwrap().results.len(), 2);
    assert!(perform_probe(&options).unwrap().results.is_empty());
}

#[test]
fn missing_scopes_are_reported_once_without_losing_ranked_hits() {
    let dir = fixture();
    for exact in [false, true] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_probe"));
        cmd.current_dir(dir.path())
            .env_remove("PROBE_SESSION_ID")
            .args([
                "search",
                "choose_task",
                "lost.py",
                WORKER,
                "lost.py",
                "--format",
                "plain",
            ]);
        if exact {
            cmd.arg("--exact");
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success());
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(
            stderr.contains("Incomplete search. Missing or invalid search paths:"),
            "{stderr}"
        );
        assert_eq!(stderr.matches("lost.py").count(), 1, "{stderr}");
        assert!(String::from_utf8_lossy(&out.stdout).contains("def choose_task"));
    }
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .args(["search", "choose_task", "missing-a", "missing-b"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(!String::from_utf8_lossy(&out.stdout).contains("def choose_task"));
    assert!(String::from_utf8_lossy(&out.stderr).contains("No files searched"));
}

#[test]
fn structured_search_rejects_partial_unions_before_consuming_hits() {
    for format in ["json", "xml", "outline-xml"] {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let worker = root.join(WORKER);
        let missing = root.join("restored.py");
        let request = |first: &Path| {
            Command::new(env!("CARGO_BIN_EXE_probe"))
                .current_dir(&root)
                .env("HOME", &root)
                .env("USERPROFILE", &root)
                .env_remove("PROBE_SESSION_ID")
                .args([
                    "search",
                    "choose_task",
                    "--session",
                    "retry",
                    "--format",
                    format,
                ])
                .arg(first)
                .arg(&missing)
                .output()
                .unwrap()
        };
        for first in [&missing, &worker] {
            let rejected = request(first);
            assert!(!rejected.status.success(), "{rejected:?}");
            assert!(rejected.stdout.is_empty(), "{rejected:?}");
            let stderr = String::from_utf8(rejected.stderr).unwrap();
            assert!(
                stderr.contains("Missing or invalid search paths"),
                "{stderr}"
            );
            assert_eq!(stderr.matches("restored.py").count(), 1);
        }
        fs::write(&missing, "def choose_task(value):\n    return value + 2\n").unwrap();
        let retry = request(&worker);
        assert!(retry.status.success(), "{retry:?}");
        let page = String::from_utf8(retry.stdout).unwrap();
        assert!(
            page.contains("worker.py") && page.contains("restored.py"),
            "{page}"
        );
    }
}
