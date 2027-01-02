use std::process::Command;

#[test]
fn test_outline_format_preserves_keywords_in_truncated_arrays() {
    // Run probe search with outline format on a file known to have large arrays with keywords
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .args([
            "search",
            "stemming",
            "./src/search/tokenization.rs",
            "--format",
            "outline",
        ])
        .output()
        .expect("Failed to execute probe command");
    assert!(
        output.status.success(),
        "probe command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).expect("Invalid UTF-8 in output");

    // The output should contain the keyword "stemming" even in truncated arrays
    assert!(
        stdout.contains("stemming"),
        "Output should contain 'stemming' keyword even in truncated arrays"
    );

    // The output should show truncation with "..."
    assert!(
        stdout.contains("..."),
        "Output should show truncation with ellipsis"
    );

    // The output should have reasonable length (not thousands of lines like before)
    let line_count = stdout.lines().count();
    assert!(
        line_count < 200,
        "Output should be truncated to reasonable size, got {} lines",
        line_count
    );
}

#[test]
fn test_outline_format_highlights_keywords_in_comments() {
    // Test that keywords are highlighted in function signatures and comments
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .args([
            "search",
            "stem",
            "./src/search/tokenization.rs",
            "--format",
            "outline",
        ])
        .output()
        .expect("Failed to execute probe command");
    assert!(
        output.status.success(),
        "probe command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).expect("Invalid UTF-8 in output");

    // Should contain the function name with highlighting (though we can't test ANSI codes easily)
    assert!(
        stdout.contains("tokenize_and_stem"),
        "Should contain function name with stem keyword"
    );

    // Should contain comment lines with the keyword
    assert!(
        stdout.contains("apply stemming"),
        "Should contain comment with stemming keyword"
    );
}

#[test]
fn outline_budget_limits_rendered_parents_even_without_skipped_files() {
    // The selected JS statement block starts partway through the first line.
    // Its code fits, but restoring the full parent line would exceed the cap.
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("fixture.js");
    let payload = "AaBbCcdd0".repeat(200);
    std::fs::write(
        &script,
        format!("function outer() {{ const payload = \"{payload}\";\n  /**\n  * marigold\n  */\n  return 3;\n}}\n"),
    )
    .unwrap();
    for format in ["outline", "outline-xml"] {
        let output = Command::new(env!("CARGO_BIN_EXE_probe"))
            .env_remove("PROBE_SESSION_ID")
            .env("HOME", dir.path())
            .args(["search", "marigold"])
            .arg(&script)
            .args([
                "--reranker",
                "lexical",
                "--max-tokens",
                "30",
                "--allow-tests",
                "--format",
                format,
            ])
            .output()
            .unwrap();
        assert!(output.status.success());
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(stdout.contains("* marigold"), "{stdout}");
        assert!(!stdout.contains("payload"));
        let stderr = String::from_utf8(output.stderr).unwrap();
        let tokens = stdout
            .lines()
            .chain(stderr.lines())
            .find_map(|line| line.strip_prefix("Total tokens returned: "))
            .unwrap()
            .parse::<usize>()
            .unwrap();
        assert!((1..=30).contains(&tokens));
        if format == "outline-xml" {
            assert!(stdout.contains(&format!("<total_tokens>{tokens}</total_tokens>")));
        }
    }
}

#[test]
fn outline_session_defers_hidden_matches_until_the_next_page() {
    use probe_code::search::search_tokens::count_tokens;
    let dir = tempfile::tempdir().unwrap();
    let header = format!(
        "function outer() {{ const payload = \"{}\";",
        "ABC".repeat(600)
    );
    for (file, name) in [("a.js", "foo"), ("b.js", "bar")] {
        std::fs::write(
            dir.path().join(file),
            format!("{header}\n  /**\n  * marigold {name}\n  */\n  return 3;\n}}\n"),
        )
        .unwrap();
    }
    // Both statement blocks fit before rendering. Including the parent
    // header leaves room for the first block's match alone.
    let cap =
        (count_tokens(&header) + count_tokens("  * marigold foo") + count_tokens("}")).to_string();
    for format in ["outline", "outline-xml"] {
        let page = || {
            let output = Command::new(env!("CARGO_BIN_EXE_probe"))
                .env_remove("PROBE_SESSION_ID")
                .env("HOME", dir.path())
                .current_dir(dir.path())
                .args([
                    "search",
                    "marigold",
                    ".",
                    "--reranker",
                    "lexical",
                    "--max-tokens",
                    &cap,
                    "--session",
                    format,
                    "--allow-tests",
                    "--format",
                    format,
                ])
                .output()
                .unwrap();
            assert!(output.status.success());
            String::from_utf8(output.stdout).unwrap()
        };
        let first = page();
        let second = page();
        assert!(first.contains("(outline budget)"), "{first}");
        assert_eq!(first.matches("* marigold ").count(), 1);
        assert_eq!(second.matches("* marigold ").count(), 1);
        assert_ne!(
            first.contains("* marigold foo"),
            second.contains("* marigold foo")
        );
        assert_ne!(
            first.contains("* marigold bar"),
            second.contains("* marigold bar")
        );
        assert!(!page().contains("* marigold "));
    }
}

#[test]
fn focused_outline_budgets_the_visible_primary_and_only_its_visible_calls() {
    let dir = tempfile::tempdir().unwrap();
    let filler = "    debug(\"packet size\")\n";
    let primary = format!(
        "def decode_envelope(data):\n{}    hidden_side_effect(data)\n{}    return decode_payload(data)\n",
        filler.repeat(12), filler.repeat(68),
    );
    std::fs::write(dir.path().join("wire.py"), format!(
        "{primary}\ndef decode_payload(data):\n    if len(data) < 4:\n        raise ValueError(\"short\")\n    return data[4:]\n\ndef hidden_side_effect(data):\n    return data.hex()\n"
    )).unwrap();
    // One cap forces compaction up front. The other accepts the full
    // primary alone, but its rendered outline also leaves room for the helper.
    for limit in [900, primary.len() + 10] {
        let output = Command::new(env!("CARGO_BIN_EXE_probe"))
            .env_remove("PROBE_SESSION_ID")
            .env("HOME", dir.path())
            .current_dir(dir.path())
            .args([
                "search",
                "decode_envelope",
                ".",
                "--max-bytes",
                &limit.to_string(),
                "--allow-tests",
                "--format",
                "outline",
            ])
            .output()
            .unwrap();
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(
            text.contains("Supporting context")
                && text.contains("raise ValueError")
                && text.contains("return data[4:]"),
            "{text}"
        );
        assert!(
            !text.contains("hidden_side_effect") && !text.contains("data.hex()"),
            "{text}"
        );
    }
}
