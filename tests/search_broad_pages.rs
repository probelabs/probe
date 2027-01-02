//! Automatic broad outlines pause between files. Unseen files should still
//! be retrievable through the same session, with no duplicate source.
use std::{collections::BTreeSet, fs, path::Path, process::Command};

const QUERY: &str = "classic marker pattern";

fn project(rows: usize) -> tempfile::TempDir {
    project_with_files(12, rows)
}

fn project_with_files(files: usize, rows: usize) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    for file in 0..files {
        let source: String = (0..rows)
            .map(|line| format!("record_{file}_{line} = \"{QUERY} {file} for section {line}\"\n"))
            .collect();
        fs::write(root.path().join(format!("module{file}.py")), source).unwrap();
    }
    root
}

fn search(root: &Path, query: &str, args: &[&str]) -> String {
    let result = Command::new(env!("CARGO_BIN_EXE_probe"))
        .args(["search", query, "."])
        .args(args)
        .current_dir(root)
        .env("HOME", root)
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

fn records(text: &str) -> BTreeSet<&str> {
    text.lines()
        .filter_map(|row| row.split_once("record_")?.1.split_whitespace().next())
        .collect()
}

#[test]
fn broad_pages_keep_whole_files_in_both_formats() {
    let root = project(44);
    let wide = search(root.path(), QUERY, &["--max-tokens", "20000"]);
    let all = records(&wide);
    assert_eq!(all.len(), 528);
    assert!(!wide.contains("Outline paused"));
    let mut expected = None;
    for format in ["outline", "outline-xml"] {
        let args = ["--session", format, "--format", format];
        let page = search(root.path(), QUERY, &args);
        let next = search(root.path(), QUERY, &args);
        let first = records(&page);
        let second = records(&next);
        assert_eq!(first.len(), 6 * 44);
        assert_eq!(second.len(), 6 * 44);
        assert!(first.is_disjoint(&second));
        assert_eq!(&first | &second, all);
        if format == "outline" {
            assert!(page.contains("6 more matching files"));
            assert!(page.contains("--session"));
            assert!(!next.contains("Outline paused"));
            expected = Some(
                first
                    .into_iter()
                    .map(str::to_owned)
                    .collect::<BTreeSet<_>>(),
            );
        } else {
            assert!(page.contains("<remaining_files>6</remaining_files>"));
            assert!(!next.contains("<remaining_files>"));
            assert_eq!(
                expected
                    .as_ref()
                    .unwrap()
                    .iter()
                    .map(String::as_str)
                    .collect::<BTreeSet<_>>(),
                first
            );
        }
    }
}

#[test]
fn explicit_search_modes_and_small_replies_keep_all_files() {
    let small = project(2);
    assert_eq!(records(&search(small.path(), QUERY, &[])).len(), 24);
    let root = project(44);
    for (query, args) in [
        ("classic OR marker OR pattern", vec![]),
        (QUERY, vec!["--exact"]),
        (QUERY, vec!["--reranker", "lexical"]),
        (QUERY, vec!["--max-results", "1000"]),
        (QUERY, vec!["--max-bytes", "100000"]),
    ] {
        let page = search(root.path(), query, &args);
        assert!(!page.contains("Outline paused"));
        assert_eq!(records(&page).len(), 528, "{query} {args:?}");
    }
}

#[test]
fn paused_outline_continues_with_the_printed_token_then_the_returned_id() {
    let root = project_with_files(18, 44);
    let first = search(root.path(), QUERY, &[]);
    assert!(first.contains("Outline paused") && first.contains("--max-tokens"));
    let token = first
        .split_once("--session ")
        .unwrap()
        .1
        .split_whitespace()
        .next()
        .unwrap();
    assert!(token.starts_with("new:"));
    let second = search(root.path(), QUERY, &["--session", token]);
    let id = second
        .lines()
        .find_map(|s| s.strip_prefix("Session ID: "))
        .unwrap();
    assert_ne!(id, token);
    assert!(second.contains("Outline paused"));
    let third = search(root.path(), QUERY, &["--session", id]);
    assert!(!third.contains("Outline paused"));
    let mut seen = BTreeSet::new();
    for page in [&first, &second, &third] {
        let hits = records(page);
        assert_eq!(hits.len(), 6 * 44);
        assert!(seen.is_disjoint(&hits));
        seen.extend(hits);
    }
}

#[test]
fn stateless_search_keeps_short_tails() {
    let root = project_with_files(8, 44);
    let short_tail = search(root.path(), QUERY, &[]);
    assert!(!short_tail.contains("Outline paused"));
    assert!(!short_tail.contains("--session new:"));
    assert_eq!(records(&short_tail).len(), 8 * 44);
}

#[test]
fn usage_queries_are_not_paused() {
    let root = project(44);
    for file in 0..12 {
        let path = root.path().join(format!("module{file}.py"));
        let text = fs::read_to_string(&path).unwrap();
        fs::write(
            path,
            text.replace(QUERY, "classic marker calls usage imports"),
        )
        .unwrap();
    }
    for q in [
        "usage classic marker",
        "calls classic marker",
        "imports classic marker",
    ] {
        assert_eq!(records(&search(root.path(), q, &[])).len(), 528, "{q}");
    }
}

#[test]
fn tied_multi_block_files_page_in_the_same_order_across_worker_counts() {
    let root = tempfile::tempdir().unwrap();
    for file in 0..13 {
        let source: String = (0..18)
            .map(|n| {
                format!(
                    "def section_{file:02}_{n:02}():\n    return \"{QUERY} {file:02} {n:02}\"\n\n"
                )
            })
            .collect();
        fs::write(root.path().join(format!("module{file:02}.py")), source).unwrap();
    }

    let pages = |threads: &str| {
        let home = tempfile::tempdir().unwrap();
        [0, 1].map(|_| {
            let out = Command::new(env!("CARGO_BIN_EXE_probe"))
                .current_dir(root.path())
                .args([
                    "search",
                    QUERY,
                    ".",
                    "--format",
                    "outline",
                    "--session",
                    "pager",
                ])
                .env("HOME", home.path())
                .env("USERPROFILE", home.path())
                .env("TMPDIR", home.path())
                .env("RAYON_NUM_THREADS", threads)
                .env("PROBE_TREE_CACHE_SIZE", "1")
                .env("NO_COLOR", "1")
                .env_remove("DEBUG")
                .env_remove("PROBE_DEBUG")
                .env_remove("PROBE_SESSION_ID")
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap()
        })
    };

    let serial = pages("1");
    assert!(serial[0].contains("Outline paused"));
    assert!(!serial[1].contains("Outline paused"));
    let names = serial
        .iter()
        .flat_map(|s| s.lines())
        .filter(|line| line.contains("def section_"))
        .collect::<BTreeSet<_>>();
    assert_eq!(names.len(), 13 * 18);
    assert_eq!(serial, pages("4"));
}

#[test]
fn continued_alternatives_keep_unseen_blocks_and_make_room_for_new_files() {
    let root = tempfile::tempdir().unwrap();
    for file in 0..40 {
        let source = (0..20)
            .map(|row| {
                let name = ["UpdateInvoice", "SavePurchase"][row % 2];
                format!("def plan_{file}_{row}():\n    return {name}({file},{row})\n\n")
            })
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(root.path().join(format!("mod{file:02}.py")), source).unwrap();
    }
    let page = || {
        let text = search(
            root.path(),
            "UpdateInvoice OR SavePurchase",
            &["--session", "pending", "--max-tokens", "5000"],
        );
        let names = text
            .lines()
            .filter_map(|row| row.split_once("def plan_"))
            .map(|(_, name)| name.to_owned())
            .collect::<BTreeSet<_>>();
        let files = text
            .lines()
            .filter_map(|row| row.strip_prefix("File: "))
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        (names, files)
    };
    let (first, initial) = page();
    let (next, continued) = page();
    assert!(!first.is_empty() && !next.is_empty() && first.is_disjoint(&next));
    // A partial file can still supply new blocks. At this limit the first
    // batch has 20 candidates. Revisiting one need not cost a fresh slot.
    assert!(!initial.is_disjoint(&continued));
    assert!(!continued.is_subset(&initial));
    assert!(
        continued.len() > initial.len(),
        "{initial:?} -> {continued:?}"
    );
}
