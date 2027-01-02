//! Prose expansion can fill a short omission without undoing the outline.
use std::{fmt::Write, fs, process::Command};

fn search(files: &[(&str, &str)], question: &str) -> String {
    let root = tempfile::tempdir().unwrap();
    for (file, source) in files {
        fs::write(root.path().join(file), source).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root.path())
        .env("HOME", root.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", question, "."])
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
fn a_visible_method_name_cannot_expand_an_unrelated_function() {
    let job = r#"function processJob(job, queue) {
    if (!job) return null;
    return queue.finalize(job)
}
"#;
    let other = r#"function finalize(job) {
    if (job.rejected) return 'wrong';
    return job.n
}
"#;
    let out = search(
        &[("jobs.js", job), ("other.js", other)],
        "How does processJob handle missing jobs before the queue?",
    );
    assert!(out.contains("return queue.finalize(job)"), "{out}");
    assert!(
        !out.contains("other.js") && !out.contains("'wrong'"),
        "{out}"
    );
}

const QUESTION: &str =
    "How does processJob determine the job reason after the queue receives a failed result?";
const EFFECT: &str = r#"result = queue.reject(result, "duplicate");"#;

fn outline(steps: usize, insertion: &str, question: &str) -> String {
    let mut src = String::from(
        r#"function processJob(job, queue) {
    if (!job) return null;
    let result = queue.fetch(job);
    if (job.rejected) {
        return 'failed';
    }
"#,
    );
    for i in 0..steps {
        if i == 12 {
            writeln!(src, "    {insertion}").unwrap();
        } else {
            writeln!(src, "    result = queue.step{i}(result);").unwrap();
        }
    }
    src.push_str(
        r#"
    if (result.failed) {
        job.reason = result.reason;
        job.count = 0;
    }
    return queue.finalize(job)
}
"#,
    );
    search(&[("jobs.js", &src)], question)
}

#[test]
fn a_short_gap_can_restore_a_missing_effect_with_its_source_position() {
    let out = outline(64, EFFECT, QUESTION);
    let effect = out.lines().find(|line| line.contains("queue.reject("));
    assert_eq!(
        effect.and_then(|line| line.split_whitespace().next()),
        Some("19"),
        "{out}"
    );
    assert_eq!(
        out.matches("job.reason = result.reason;").count(),
        1,
        "{out}"
    );
    assert!(out.contains("return queue.finalize(job)"), "{out}");
}

#[test]
fn repeating_a_query_identifier_does_not_reopen_a_large_gap() {
    let out = outline(100, EFFECT, QUESTION);
    assert!(out.contains("job.reason = result.reason;"), "{out}");
    assert!(!out.contains("queue.reject("), "{out}");
}

#[test]
fn a_term_found_only_inside_a_nested_helper_cannot_reopen_an_outline() {
    let out = outline(
        64,
        "function retry() { return queue.drop(job); }",
        "How does processJob handle a rejected job if the policy permits a fallback?",
    );
    assert!(out.contains("job.reason = result.reason;"), "{out}");
    assert!(!out.contains("queue.drop(job)"), "{out}");
}
