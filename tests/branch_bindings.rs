//! Question search should return a complete module-level choice without
//! attributing the implementation of either branch to an unqualified call.
use std::{fs, process::Command};

fn search(path: &str, source: &str, query: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(path), source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .args([
            "search",
            query,
            ".",
            "--format",
            "outline",
            "--max-results",
            "1",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn question_preserves_the_guard_and_both_implementations() {
    for (path, parameter) in [("rates.js", "weight"), ("rates.ts", "(weight: number)")] {
        let source = format!(
            "const unrelated = 12;\nexport const deliveryCharge = premiumAccount\n  ? {parameter} => weight * 2\n  : {parameter} => weight * 7;"
        );
        let out = search(
            path,
            &source,
            "How is the delivery charge calculated from weight for a premium account?",
        );
        assert!(
            out.contains("Implementation")
                && out.contains("export const deliveryCharge = premiumAccount")
                && out.contains("weight * 2")
                && out.contains("weight * 7")
                && !out.contains("unrelated")
                && !out.contains("called from"),
            "{out}"
        );
    }
}

#[test]
fn question_can_select_a_computed_predicate() {
    let out = search(
        "locking.ts",
        "export const retryAllowed: boolean = attempts < maxAttempts && !locked;",
        "When is a retry allowed for locked accounts after several attempts?",
    );
    assert!(
        out.contains("Implementation")
            && out.contains("retryAllowed: boolean = attempts < maxAttempts && !locked"),
        "{out}"
    );
}

#[test]
fn bare_identifier_does_not_invent_a_callable() {
    let out = search(
        "rates.js",
        "const deliveryCharge = premiumAccount ? weight => weight * 2 : weight => weight * 7;",
        "deliveryCharge",
    );
    assert!(!out.contains("Implementation"), "{out}");
}
