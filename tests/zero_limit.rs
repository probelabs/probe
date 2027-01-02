use std::process::Command;

#[test]
fn zero_results_does_not_consume_the_first_match() {
    let repo = tempfile::tempdir().unwrap();
    std::fs::write(repo.path().join("sample.rs"), "fn dispatchNotice() {}\n").unwrap();
    let run = |cap: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_probe"))
            .args([
                "search",
                "dispatchNotice",
                ".",
                "--max-results",
                cap,
                "--session",
                "zero",
                "--format",
                "json",
            ])
            .current_dir(repo.path())
            .env("HOME", repo.path())
            .env("XDG_CACHE_HOME", repo.path())
            .env("DO_NOT_TRACK", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        // The CLI writes a session header before the JSON document.
        let text = String::from_utf8(output.stdout).unwrap();
        let json = text.strip_prefix("Session ID: zero\n").unwrap_or(&text);
        serde_json::from_str::<serde_json::Value>(json).unwrap()
    };
    let empty = run("0");
    assert_eq!(empty["results"].as_array().unwrap().len(), 0);
    assert_eq!(run("1")["results"].as_array().unwrap().len(), 1);
}

#[test]
fn zero_result_hint_does_not_claim_exhaustion() {
    let repo = tempfile::tempdir().unwrap();
    std::fs::write(repo.path().join("sample.rs"), "fn dispatchNotice() {}\n").unwrap();
    for format in ["outline", "outline-xml", "plain"] {
        let output = Command::new(env!("CARGO_BIN_EXE_probe"))
            .args([
                "search",
                "dispatchNotice",
                ".",
                "--max-results",
                "0",
                "--format",
                format,
            ])
            .current_dir(repo.path())
            .env("HOME", repo.path())
            .env("XDG_CACHE_HOME", repo.path())
            .env("DO_NOT_TRACK", "1")
            .env_remove("PROBE_SESSION_ID")
            .output()
            .unwrap();
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(
            text.contains("--max-results") && text.contains("limit is zero"),
            "{text}"
        );
        assert!(!text.contains("All results retrieved"));
        assert!(!text.contains("No results found"));
        assert!(!text.contains("fn dispatchNotice"));
        if format == "outline-xml" {
            assert!(text.contains("<matches><hint>"));
        }
    }
}
