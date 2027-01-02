//! Independent filters should never consume one another's pages.
use std::{fs, path::Path, process::Command};

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for name in ["c", "b", "a"] {
        fs::write(
            dir.path().join(format!("{name}.py")),
            format!("def choose_task(value):\n    return value + \"{name}\"\n"),
        )
        .unwrap();
    }
    dir
}

fn page(root: &Path, session: &str, format: &str, flags: &[&str]) -> String {
    limited_page(root, session, format, flags, "1")
}

fn limited_page(root: &Path, session: &str, format: &str, flags: &[&str], count: &str) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root)
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("NO_COLOR", "1")
        .env_remove("DEBUG")
        .env_remove("PROBE_DEBUG")
        .env_remove("PROBE_SESSION_ID")
        .args([
            "search",
            "choose_task",
            ".",
            "--max-results",
            count,
            "--session",
            session,
            "--format",
            format,
        ])
        .args(flags)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn changing_filters_does_not_consume_the_original_cursor() {
    let dir = fixture();
    let root = dir.path();
    for (i, flags) in [
        &["--no-gitignore"][..],
        &["--ignore", "c.py"],
        &["--exclude-filenames"],
        &["--exact"],
        &["--language", "python"],
        &["--allow-tests"],
    ]
    .iter()
    .enumerate()
    {
        let session = format!("interleaved{i}");
        let mut seen = Vec::new();
        for _ in 0..2 {
            for scope in [&[][..], *flags] {
                let text = page(root, &session, "outline", scope);
                assert!(text.contains("return value"), "{text}");
                seen.push(
                    text.lines()
                        .find(|l| l.starts_with("File: "))
                        .unwrap()
                        .to_owned(),
                );
            }
        }
        assert_eq!(seen[0], seen[1], "{flags:?}");
        assert_eq!(seen[2], seen[3], "{flags:?}");
        assert_ne!(seen[0], seen[2], "{flags:?}");
    }
}

#[test]
fn limited_file_lists_are_stable_and_never_expand_source() {
    let dir = fixture();
    let root = dir.path();
    for format in ["outline", "outline-xml", "plain", "xml", "json"] {
        for _ in 0..2 {
            let text = page(root, "listing", format, &["--files-only"]);
            assert!(text.contains("a.py"), "{format}: {text}");
            assert!(
                !text.contains("def choose_task") && !text.contains("return value"),
                "{format}: {text}"
            );
        }
    }
    let source = page(root, "listing", "outline", &[]);
    assert!(source.contains("return value"), "{source}");
}

#[test]
fn outline_preview_shows_locations_without_consuming_source() {
    let dir = fixture();
    let root = dir.path();
    let preview = page(root, "preview", "outline", &["--dry-run"]);
    assert!(preview.contains(".py, Lines: 1-2"), "{preview}");
    assert!(
        !preview.contains("return value") && !preview.contains("def choose_task"),
        "{preview}"
    );
    let source = page(root, "preview", "outline", &[]);
    let original = page(root, "original", "outline", &[]);
    assert!(source.contains("return value"), "{source}");
    assert_eq!(
        source.replace("Session ID: preview", "Session ID: original"),
        original
    );
}

#[test]
fn previews_never_emit_source_or_owners_and_page_across_formats() {
    let dir = fixture();
    for name in ["a", "b", "c"] {
        fs::write(dir.path().join(format!("{name}.py")), "class SecretOwner:\n    def choose_task(self, private_argument):\n        return 'hidden_value'\n").unwrap();
    }
    for format in ["json", "xml", "outline-xml", "outline", "plain", "color"] {
        let session = format!("preview-{format}");
        let view = page(dir.path(), &session, format, &["--dry-run"]);
        if matches!(format, "plain" | "color" | "outline") {
            assert!(view.contains("Total bytes returned: 0"), "{view}");
            assert!(view.contains("Total tokens returned: 0"), "{view}");
        }
        for marker in ["SecretOwner", "private_argument", "hidden_value"] {
            assert!(!view.contains(marker), "{format}: {view}");
        }
        assert!(view.contains(&session), "{format}: {view}");
        let first = ["a.py", "b.py", "c.py"]
            .into_iter()
            .min_by_key(|path| view.find(path).unwrap_or(usize::MAX))
            .unwrap();
        assert!(view.contains(first), "{view}");
        let second = page(dir.path(), &session, "outline", &["--dry-run"]);
        assert!(
            second.contains(".py, Lines: ") && !second.contains(first),
            "{view}\n{second}"
        );
        let source = page(dir.path(), &session, "outline", &[]);
        assert!(
            source.contains(first) && source.contains("hidden_value"),
            "{source}"
        );
    }
}

#[test]
fn preview_debug_does_not_echo_uncovered_source() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("note.txt"), "choose_task secret_marker\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("USERPROFILE", dir.path())
        .env("PROBE_DEBUG", "1")
        .env_remove("PROBE_SESSION_ID")
        .args([
            "search",
            "choose_task",
            "note.txt",
            "--dry-run",
            "--exact",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("note.txt"));
    for bytes in [out.stdout, out.stderr] {
        assert!(!String::from_utf8_lossy(&bytes).contains("secret_marker"));
    }
}

#[test]
fn a_larger_file_limit_extends_the_same_prefix() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..40 {
        fs::write(
            dir.path().join(format!("f{i:02}.py")),
            "def choose_task(value):\n    return value + 1\n",
        )
        .unwrap();
    }
    for count in [1, 2, 9, 30] {
        let page = limited_page(
            dir.path(),
            "prefix",
            "json",
            &["--files-only"],
            &count.to_string(),
        );
        let mut rest = page.as_str();
        for i in 0..count {
            let (_, next) = rest
                .split_once(&format!("f{i:02}.py"))
                .unwrap_or_else(|| panic!("{page}"));
            rest = next;
        }
        assert!(!page.contains(&format!("f{count:02}.py")), "{page}");
    }
}

#[cfg(unix)]
#[test]
fn a_colon_in_the_path_preserves_paging_and_edit_invalidation() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a:file.py");
    for path in [&a, &dir.path().join("b:file.py")] {
        fs::write(path, "def choose_task(value):\n    return value + 1\n").unwrap();
    }
    let run = || page(dir.path(), "colon", "outline", &["--dry-run", "--exact"]);
    let first = run();
    let second = run();
    for name in ["a:file.py", "b:file.py"] {
        assert_ne!(
            first.contains(&format!("{name}, Lines: ")),
            second.contains(&format!("{name}, Lines: ")),
            "{first}\n{second}"
        );
    }
    fs::write(a, "def choose_task(value):\n    return value + 2\n").unwrap();
    let after = run();
    assert!(
        after.contains("a:file.py") && !after.contains("b:file.py"),
        "{after}"
    );
}

#[test]
fn empty_inventory_explains_why_rewording_cannot_help() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let ignored = root.join("dist");
    fs::create_dir(&ignored).unwrap();
    fs::write(
        ignored.join("index.js"),
        "function choose_task() { return 42; }",
    )
    .unwrap();
    let result = page(root, "empty-inventory", "outline", &[]);
    assert!(
        result.contains("No results found.\nNo searchable files in this scope."),
        "{result}"
    );
    assert!(!result.contains("index.js"));
    assert!(!result.contains("42"));
    let direct = page(&ignored, "selected-dir", "outline", &[]);
    assert!(direct.contains("choose_task()"), "{direct}");
    assert!(!direct.contains("No searchable files"));
}

#[test]
fn empty_inventory_does_not_change_structured_preview_or_ordinary_misses() {
    let dir = tempfile::tempdir().unwrap();
    for (id, format, flags) in [
        ("json", "json", &[][..]),
        ("xml", "xml", &[][..]),
        ("outline-xml", "outline-xml", &[][..]),
        ("dry", "outline", &["--dry-run"][..]),
    ] {
        let result = page(dir.path(), id, format, flags);
        assert!(!result.contains("No searchable files"), "{result}");
    }
    fs::write(dir.path().join("worker.py"), "def process(x): return x").unwrap();
    let miss = page(dir.path(), "miss", "outline", &[]);
    assert!(miss.contains("No results found."), "{miss}");
    assert!(!miss.contains("No searchable files"));
    let excluded = page(dir.path(), "ignore", "outline", &["--ignore", "worker.py"]);
    assert!(
        excluded.contains("No searchable files in this scope."),
        "{excluded}"
    );
}

#[test]
fn inventory_hint_observes_git_and_test_filters_without_disclosing_names() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("private.py"), "def unrelated(): pass").unwrap();
    fs::write(root.join(".gitignore"), "private.py\n").unwrap();
    fs::write(root.join("worker_test.go"), "package worker\n").unwrap();

    let empty = page(root, "filtered-root", "outline", &[]);
    assert_eq!(empty.matches("No searchable files").count(), 1, "{empty}");
    assert!(!empty.contains("private.py") && !empty.contains("worker_test.go"));
    for (id, flag) in [("git", "--no-gitignore"), ("tests", "--allow-tests")] {
        let miss = page(root, id, "outline", &[flag]);
        assert!(miss.contains("No results found."), "{miss}");
        assert!(!miss.contains("No searchable files"), "{miss}");
    }
}

#[test]
fn scope_hint_uses_the_selected_files_even_for_exact_queries() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("index.js"), "function other() {}").unwrap();
    for (id, flags) in [
        ("language", &["--language", "rust"][..]),
        ("both", &["--language", "rust", "--exact"][..]),
        ("ignored", &["--ignore", "*.js", "--exact"][..]),
    ] {
        let text = page(root, id, "outline", flags);
        assert!(
            text.contains("No searchable files in this scope."),
            "{text}"
        );
        assert!(!text.contains("exact=false"), "{text}");
    }
    let miss = page(root, "visible", "outline", &["--exact"]);
    assert!(miss.contains("exact=false"), "{miss}");
    assert!(!miss.contains("No searchable files"), "{miss}");
}
