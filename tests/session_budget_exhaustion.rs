//! A cached hit does not imply that every remaining match was displayed.
use std::process::Command;

#[test]
fn an_empty_budget_limited_page_can_be_retried_in_the_same_session() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("a.py"),
        "def store_item(package):\n    return package + 8\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("b.py"),
        format!(
            "def handle(value):\n{}    return store_item(value)\n",
            "    record(value)\n".repeat(35)
        ),
    )
    .unwrap();
    let page = |format, tokens| {
        let output = Command::new(env!("CARGO_BIN_EXE_probe"))
            .env("HOME", dir.path())
            .current_dir(dir.path())
            .args([
                "search",
                "store_item package",
                ".",
                "--session",
                "retry",
                "--max-results",
                "1",
                "--max-tokens",
                tokens,
                "-o",
                format,
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let first = page("outline", "1000");
    assert!(first.contains("def store_item("), "{first}");
    let small = page("outline", "20");
    assert!(
        small.contains("No results found.\nNo source fit the token budget.")
            && !small.contains("All results retrieved"),
        "{small}"
    );
    let xml = page("outline-xml", "20");
    assert!(xml.contains("<skipped_files count=\"1\">"), "{xml}");
    for format in ["plain", "color", "markdown"] {
        let skipped = page(format, "1");
        assert!(
            skipped.contains("none fit the search limits")
                && skipped.contains("retry with the same session")
                && !skipped.contains("All results retrieved"),
            "{skipped}"
        );
    }
    let retry = page("outline", "1000");
    assert!(retry.contains("return store_item(value)"), "{retry}");
    let done = page("outline", "1000");
    assert!(done.contains("All results retrieved"), "{done}");
}

#[test]
fn exact_and_quoted_sessions_can_retry_a_page_that_did_not_fit() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["a.py", "b.py"] {
        std::fs::write(
            dir.path().join(name),
            "def choose_task(value):\n    return value + 1\n",
        )
        .unwrap();
    }
    for exact in [false, true] {
        for preview in [false, true] {
            let page = |limit| {
                let mut cmd = Command::new(env!("CARGO_BIN_EXE_probe"));
                cmd.current_dir(dir.path())
                    .env("HOME", dir.path())
                    .env("USERPROFILE", dir.path())
                    .args([
                        "search",
                        if exact {
                            "choose_task"
                        } else {
                            "\"choose_task\""
                        },
                        ".",
                        "--max-results",
                        "1",
                        "--max-tokens",
                        limit,
                        "--format",
                        "outline",
                        "--session",
                        &format!("retry-{exact}-{preview}"),
                    ]);
                if exact {
                    cmd.arg("--exact");
                }
                if preview {
                    cmd.arg("--dry-run");
                }
                let out = cmd.output().unwrap();
                assert!(out.status.success(), "{out:?}");
                String::from_utf8(out.stdout).unwrap()
            };
            let first = page("1000");
            assert!(first.contains("a.py"), "{first}");
            let small = page("1");
            assert!(
                small.contains("No source fit the token budget.")
                    && !small.contains("All results retrieved"),
                "{small}"
            );
            let next = page("1000");
            assert!(next.contains("b.py"), "{next}");
            let done = page("1000");
            assert!(done.contains("All results retrieved"), "{done}");
        }
    }
}
