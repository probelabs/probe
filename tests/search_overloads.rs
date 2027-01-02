//! A typing stub describes an interface. Opening the implementation should
//! reach the executable body without losing direct access to signatures.
use std::process::Command;
use tempfile::TempDir;

const SOURCE: &str = r#"from typing import overload

@overload
def normalize_key(value: str) -> str: ...

@overload
def normalize_key(value: bytes) -> str: ...

def normalize_key(value):
    if isinstance(value, bytes):
        return value.decode()
    return value.strip().lower()
"#;

fn query(source: &str, question: &str) -> String {
    let project = TempDir::new().unwrap();
    std::fs::write(project.path().join("convert.py"), source).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(project.path())
        .env("HOME", project.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args([
            "search",
            question,
            ".",
            "--session",
            "overloads",
            "--format",
            "outline",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn a_direct_lookup_shows_the_body_before_the_type_signatures() {
    for (import, decorator) in [
        ("from typing import overload", "@overload"),
        ("import typing", "@typing.overload"),
        ("from typing_extensions import overload", "@overload"),
    ] {
        let src = SOURCE
            .replace("from typing import overload", import)
            .replace("@overload", decorator);
        let answer = query(&src, "normalize_key");
        let primary = answer.split("Alternative").next().unwrap();
        assert!(primary.contains("return value.decode()"), "{answer}");
        assert!(
            answer.contains("value: str") && answer.contains("value: bytes"),
            "{answer}"
        );
        assert!(!answer.contains("Inspect the other definition"), "{answer}");
    }
}

#[test]
fn a_request_for_signatures_keeps_the_overloads() {
    let answer = query(SOURCE, "Which overloads does normalize_key expose?");
    assert!(
        answer.contains("value: str") && answer.contains("value: bytes"),
        "{answer}"
    );
}

#[test]
fn an_unrelated_decorator_does_not_trigger_typing_ranking() {
    let src = SOURCE.replace("from typing import overload", "from local import overload");
    let answer = query(&src, "normalize_key");
    assert!(
        answer
            .split("Alternative")
            .next()
            .unwrap()
            .contains("value: str"),
        "{answer}"
    );
}

#[test]
fn behavior_question_with_an_identifier_ending_in_type_shows_executable_code() {
    let src = SOURCE.replace(": ...", ":\n    ...");
    let answer = query(
        &src,
        "How does normalize_key handle value bytes and content_type?",
    );
    assert!(answer.contains("return value.decode()"), "{answer}");
    assert!(!answer.contains("@overload"), "{answer}");
}

#[test]
fn optional_read_points_to_the_concrete_operation_in_the_same_suite() {
    let mut src = SOURCE.replace(": ...", ":\n    ...");
    src.push_str(
        r#"
def cache_lookup(value):
    """How does a cache lookup miss handle empty bytes and defaults?"""
    result = lookup(value)
    return result or b""

def cache_store(value):
    return value
"#,
    );
    let answer = query(
        &src,
        "How does cache_lookup handle defaults when value is empty bytes?",
    );
    let reads: Vec<_> = answer
        .lines()
        .filter(|s| s.starts_with("- convert.py:") && s.contains("normalize_key"))
        .collect();
    assert_eq!(reads.len(), 1, "{answer}");
    assert!(reads[0].contains("convert.py:11-14"), "{answer}");
}
