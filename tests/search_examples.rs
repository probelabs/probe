//! Session outlines for questions with literal calls and Boolean syntax.
use std::{fs, process::Command};
use tempfile::TempDir;

const PROSE: &str = "How does scale_rate(value, divisor) work and what fallback does it return when the denominator is zero?";
const CALL: &str = "What happens to scale_rate(5, 0) when the divisor is zero?";

fn project() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("example");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("scale.py"), "def scale_rate(value, divisor):\n    if divisor == 0:\n        return 0\n    return value / divisor\n").unwrap();
    fs::write(
        root.join("test_scale.py"),
        "def test_scale_rate():\n    assert scale_rate(5, 0) == 0\n",
    )
    .unwrap();
    fs::write(root.join("README.md"), format!("{PROSE}\n")).unwrap();
    dir
}

fn search(dir: &TempDir, query: &str, format: &str) -> (String, String) {
    run(
        dir,
        query,
        format,
        &[
            "--allow-tests",
            "--max-results",
            "20",
            "--max-tokens",
            "20000",
        ],
    )
}

fn run(dir: &TempDir, query: &str, format: &str, args: &[&str]) -> (String, String) {
    let result = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path().join("example"))
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env("PROBE_TRACE_RETRIEVAL", "1")
        .args([
            "search",
            query,
            ".",
            "--session",
            "trial",
            "--format",
            format,
        ])
        .args(args)
        .output()
        .unwrap();
    let trace = String::from_utf8(result.stderr).unwrap();
    assert!(result.status.success(), "{trace}");
    (String::from_utf8(result.stdout).unwrap(), trace)
}

#[test]
fn prose_with_signature_recovers_implementation_from_a_manual_match() {
    let dir = project();
    let (page, trace) = search(&dir, PROSE, "outline");
    assert!(page.contains("return 0"), "{page}");
    assert_eq!(trace.matches("[\"begin\"").count(), 2);
}

#[test]
fn deferred_tests_remain_reachable_and_keep_the_callers_cap() {
    let dir = project();
    let (first, _) = search(&dir, CALL, "outline");
    assert!(
        first.contains("return 0") && !first.contains("assert scale_rate"),
        "{first}"
    );
    assert!(
        first.contains("Max results: 20\n") && first.contains("--session <ID>"),
        "{first}"
    );
    assert!(
        first.contains("Skipped files due to limits: 1\n"),
        "{first}"
    );
    let (next, _) = search(&dir, CALL, "outline");
    assert!(
        next.contains("assert scale_rate") && !next.contains("return 0"),
        "{next}"
    );
    let (xml, _) = search(&project(), CALL, "outline-xml");
    assert!(xml.contains("<max_results>20</max_results>"), "{xml}");
}

#[test]
fn explicit_queries_do_not_receive_extra_implementation_matches() {
    for q in [
        "Which test checks scale_rate(5, 0) with a zero denominator?",
        "What does the manual say about scale_rate(value) and divisor?",
        "What does scale_rate(value) and divisor mean in the guide?",
        "What happens to scale_rate(value) and divisor in README.md?",
        "What happens to scale_rate(value) and (divisor or denominator) here?",
        "What happens to scale_rate(value) and (5 or divisor) here?",
        "What happens to scale_rate(value) OR divisor in this case?",
    ] {
        let (_, trace) = search(&project(), q, "outline");
        assert!(!trace.contains("\"supplement\""), "{q}: {trace}");
        assert_eq!(trace.matches("[\"begin\"").count(), 1, "{q}: {trace}");
    }
}

#[test]
fn on_a_real_miss_treat_balanced_inline_examples_as_prose() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("example");
    fs::create_dir(&root).unwrap();
    fs::write(
        root.join("find.py"),
        "def collect_files(folders):\n    return sorted(files)\n",
    )
    .unwrap();
    let q = "I expected `src/*/temp` to find all nested files in the target folders, but got duplicates. Why does that happen, and would `other/**/temp` behave differently?";
    for example in ["src/*/temp", "width / height", "a * b"] {
        let query = q.replace("src/*/temp", example);
        let (page, trace) = search(&dir, &query, "outline");
        assert!(page.contains("return sorted(files)"), "{page}");
        assert_eq!(trace.matches("[\"begin\"").count(), 2);
        let (next, _) = search(&dir, &query, "outline");
        assert!(!next.contains("return sorted(files)"), "{next}");
    }
    // A second wildcard would mask a retry through the ordinary parser.
    let single = q.replace("`other/**/temp`", "recursion");
    for query in [
        single.replace("src/*/temp", "-temp"),
        single.replace("src/*/temp", "+missingZZ"),
        single.replace("src/*/temp`", "temp"),
        single.replace("src/*/temp", "lang:go"),
        q.replace("src/*/temp", "lang:go"),
        q.replace("src/*/temp", "-temp"),
        q.replace("and would", "AND would"),
        q.replace("src/*/temp`", "src/*/temp"),
    ] {
        let (_, trace) = search(&dir, &query, "outline");
        assert_eq!(trace.matches("[\"begin\"").count(), 1, "{query}: {trace}");
    }
}

#[test]
fn deferred_example_needs_a_call_and_an_enabled_test() {
    let dir = project();
    let root = dir.path().join("example");
    fs::write(root.join("test_scale.py"),
        "def test_scale_rate():\n    # scale_rate(5, 0)\n    msg = 'scale_rate(5, 0)'\n    assert scale_rate(5, 1) == 5\n").unwrap();
    let (page, _) = search(&dir, CALL, "outline");
    assert!(
        page.contains("return 0") && !page.contains("--session <ID>"),
        "{page}"
    );

    let (page, _) = run(
        &project(),
        CALL,
        "outline",
        &["--max-results", "20", "--max-tokens", "20000"],
    );
    assert!(
        page.contains("return 0") && !page.contains("--session <ID>"),
        "{page}"
    );
}

#[test]
fn deferred_example_works_for_go_test_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("example");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("scale.go"),"package scale\nfunc ScaleRate(value, divisor int) int {\n    if divisor == 0 { return 0 }\n    return value / divisor\n}\n").unwrap();
    fs::write(root.join("scale_test.go"),"package scale_test\nimport \"testing\"\nimport \"scale\"\nfunc TestScaleRate(t *testing.T) {\n    if scale.ScaleRate(5, 0) != 0 { t.Fail() }\n}\n").unwrap();
    let query = "What happens to ScaleRate(5, 0) when the divisor is zero?";
    let (first, _) = search(&dir, query, "outline");
    assert!(
        first.contains("return 0")
            && first.contains("--session <ID>")
            && !first.contains("t.Fail()"),
        "{first}"
    );
    let (next, _) = search(&dir, query, "outline");
    assert!(
        next.contains("t.Fail()") && !next.contains("return 0"),
        "{next}"
    );
}

#[test]
fn example_pages_without_limits_and_with_different_argument_spacing() {
    for q in [CALL.to_owned(), CALL.replace("5, 0", "5,0")] {
        let dir = project();
        let run = || run(&dir, &q, "outline", &["--allow-tests"]).0;
        let page = run();
        assert!(
            page.contains("return 0")
                && page.contains("--session <ID>")
                && page.contains("Skipped files due to limits: 1"),
            "{page}"
        );
        let next = run();
        assert!(
            next.contains("assert scale_rate") && !next.contains("return 0"),
            "{next}"
        );
    }
}

#[test]
fn remaining_test_is_advertised_after_each_implementation() {
    let dir = project();
    fs::write(dir.path().join("example/other.py"),
        "def scale_rate(value, divisor):\n    if divisor == 0:\n        return 999\n    return value / divisor\n").unwrap();
    let next = || {
        run(
            &dir,
            CALL,
            "outline",
            &["--allow-tests", "--max-results", "1"],
        )
        .0
    };
    let first = next();
    let second = next();
    for page in [&first, &second] {
        assert!(
            page.contains("return value / divisor") && page.contains("--session <ID>"),
            "{page}"
        );
    }
    assert_ne!(first.contains("return 999"), second.contains("return 999"));
    let third = next();
    assert!(
        third.contains("assert scale_rate") && !third.contains("--session <ID>"),
        "{third}"
    );
}
