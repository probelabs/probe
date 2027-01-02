//! The plain footer is advice for agents, never a returned source range.
use probe_code::models::{SearchLimits, SearchResult};
use probe_code::search::search_output::next_page_preview;
use std::{path::Path, process::Command};

fn implementation(name: &str, rank: usize) -> SearchResult {
    SearchResult {
        file: format!("tree/{name}.py"),
        lines: (3, 4),
        node_type: "function_definition".into(),
        code: format!("def convert_{name}(item):\n    return item + 1"),
        matched_keywords: Some(vec!["convert".into()]),
        rank: Some(rank),
        ..Default::default()
    }
}

#[test]
fn only_a_distinct_ranked_retrievable_function_can_trigger_a_preview() {
    let limits = SearchLimits {
        max_results: Some(1),
        max_bytes: Some(256),
        max_tokens: Some(128),
        total_bytes: 80,
        total_tokens: 24,
    };
    let visible = [implementation("date", 1)];
    let preview =
        |skipped: &[SearchResult]| next_page_preview(&visible, skipped, &limits, Path::new("tree"));
    assert!(preview(&[]).is_none());
    assert_eq!(
        preview(&[implementation("currency", 3), implementation("time", 2)]).as_deref(),
        Some("convert_time at time.py:3")
    );
    let mut duplicate = implementation("date", 2);
    duplicate.file = "tree/copy.py".into();
    let mut overlapping = implementation("epoch", 2);
    overlapping.file = "tree/date.py".into();
    overlapping.lines = (4, 6);
    let mut unranked = implementation("currency", 2);
    unranked.rank = None;
    let mut large = implementation("currency", 2);
    large.code.push_str(&"    increment()\n".repeat(30));
    let mut incidental = implementation("currency", 2);
    incidental.code = "def pretty(item):\n    return convert(item)".into();
    for hit in [duplicate, overlapping, unranked, large, incidental] {
        assert!(preview(&[hit]).is_none());
    }
}

#[test]
fn session_preview_is_not_marked_seen_and_stays_out_of_structured_output() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["apple", "kiwi"] {
        std::fs::write(
            dir.path().join(format!("{name}.py")),
            implementation(name, 1).code,
        )
        .unwrap();
    }
    let search = |format, session| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_probe"));
        command
            .current_dir(dir.path())
            .env_remove("PROBE_SESSION_ID")
            .env("HOME", dir.path())
            .args(["search", "convert", ".", "--max-results", "1", "-o", format]);
        if session {
            command.args([
                "--session",
                &format!("preview-{format}-{}", std::process::id()),
            ]);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    for output in [
        search("outline", false),
        search("json", true),
        search("outline-xml", true),
    ] {
        assert!(
            !output.contains("Skipped definition") && !output.contains("--session <ID>"),
            "{output}"
        );
    }
    let first = search("outline", true);
    let next = first
        .lines()
        .find_map(|line| line.strip_prefix("Skipped definition "))
        .unwrap_or_else(|| panic!("missing preview: {first}"));
    let name = next.split_once(" at ").unwrap().0;
    assert!(next.contains("--session <ID>"), "{first}");
    assert_eq!(first.matches(name).count(), 1, "{first}");
    let second = search("outline", true);
    assert!(second.contains(&format!("def {name}(")), "{second}");
    assert!(!second.contains("--session <ID>"), "{second}");
}

#[test]
fn an_empty_outline_distinguishes_a_skipped_match_from_an_absent_match() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("currency.py"),
        implementation("currency", 1).code,
    )
    .unwrap();
    let search = |query, format| {
        let out = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(dir.path())
            .env_remove("PROBE_SESSION_ID")
            .env("HOME", dir.path())
            .args(["search", query, ".", "--max-tokens", "2", "-o", format])
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let marker = "No source fit the token budget.";
    let small = search("convert", "outline");
    assert!(small.contains(marker), "{small}");
    assert!(!small.contains("--session <ID>"));
    assert!(!search("absent", "outline").contains(marker));
    assert!(!search("convert", "outline-xml").contains(marker));
}
