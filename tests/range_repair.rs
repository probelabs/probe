use std::process::Command;

fn reject(mode: &str, range: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file with spaces.go"), "package keep\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_DEBUG")
        .args([
            "extract",
            mode,
            "--",
            "file with spaces.go:1-1",
            &format!("do-not-echo:private.go:{range}"),
            "later.go:3-905",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(
        !err.contains("do-not-echo") && !err.contains("package keep"),
        "{err}"
    );
    assert!(
        err.contains("No ranges returned. Target 2 requested"),
        "{err}"
    );
    assert!(err.contains("Check all targets before retrying."));
    assert!(!err.contains("later.go") && !err.contains("3-905"));
    err
}

#[test]
fn bounded_reports_the_exact_position_and_stops_at_eof() {
    let err = reject("--bounded-lines", "00154-638");
    assert!(
        err.contains("154-553 first.") && err.contains("Unless at EOF, continue with 554-638."),
        "{err}"
    );
}

#[test]
fn exact_repair_never_suggests_skipping_required_rows() {
    let err = reject("--exact-lines", "1-401");
    assert!(err.contains("Use 1-400 and 401-401."), "{err}");
    assert!(!err.contains("EOF") && !err.contains("keep-going"));
}

#[test]
fn long_requests_are_bounded_and_do_not_wrap() {
    let end = usize::MAX;
    let near = reject("--bounded-lines", &format!("{}-{end}", end - 400));
    assert!(near.contains(&format!("{end}-{end}.")), "{near}");
    let wide = reject("--exact-lines", &format!("1-{end}"));
    assert!(
        wide.contains("401-800. Repeat in spans of up to 400 lines until") && wide.len() < 350,
        "{wide}"
    );
}

#[test]
fn bounded_long_request_stops_at_eof_even_after_the_second_chunk() {
    let err = reject("--bounded-lines", "1-801");
    assert!(err.contains("Repeat file:start-end per span."), "{err}");
    assert!(
        err.contains("401-800. Repeat one span at a time until EOF or 801."),
        "{err}"
    );
    let exact_two = reject("--bounded-lines", "1-800");
    assert!(!exact_two.contains("Repeat one span"), "{exact_two}");
}

#[test]
fn bounded_first_chunk_reports_eof_on_its_exact_boundary() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("edge.txt"), "x\n".repeat(553)).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("PROBE_DEBUG")
        .args([
            "extract",
            "--bounded-lines",
            "--format",
            "json",
            "--",
            "edge.txt:154-553",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let reply: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let result = &reply["results"][0];
    assert_eq!(result["lines"], serde_json::json!([154, 553]));
    assert_eq!(result["eof"], true);
}
