//! Test question interpretation and supporting evidence through the shipped CLI.
use std::{fs, process::Command};

fn outline(files: &[(&str, &str)], query: &str, flags: &[&str]) -> String {
    let root = tempfile::tempdir().unwrap();
    for (name, code) in files {
        fs::write(root.path().join(name), code).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root.path())
        .env("HOME", root.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args([
            "search",
            query,
            ".",
            "--max-tokens",
            "2000",
            "--session",
            "new",
            "--allow-tests",
            "--format",
            "outline",
        ])
        .args(flags)
        .output()
        .unwrap();
    assert!(output.status.success(), "{query} {:?}", output.stderr);
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn a_comparison_compacts_both_large_methods_and_preserves_the_read_path() {
    let method = |name: &str| {
        let statements = (0..65)
            .map(|i| format!("    n += record({i})\n"))
            .collect::<String>();
        format!("package stores\ntype {name} struct{{}}\nfunc(s *{name}) FlushBatch(n int) int {{\n{statements}    if n > 10 {{return n}}\n    return 42\n}}\n")
    };
    let left = method("FastStore");
    let right = method("SlowStore");
    let other = method("Decoy");
    let page = outline(
        &[
            ("fast.go", &left),
            ("slow.go", &right),
            ("other.go", &other),
        ],
        "Compare how FastStore and SlowStore implement FlushBatch.",
        &[],
    );
    assert!(
        page.contains("func(s *FastStore)") && page.contains("func(s *SlowStore)"),
        "{page}"
    );
    assert!(!page.contains("Decoy"), "{page}");
    assert!(page.matches("lines omitted").count() >= 2, "{page}");
    assert!(page.contains("\"tool\":\"extract\""), "{page}");
}

#[test]
fn comparative_prose_obeys_result_limits() {
    let code="class MainQueue:\n    def next_item(self):\n        return 42\nclass WorkQueue:\n    def next_item(self):\n        return 25\n";
    let query = "Contrast next_item in MainQueue and WorkQueue.";
    let page = outline(&[("queues.py", code)], query, &[]);
    assert!(
        page.contains("return 42") && page.contains("return 25"),
        "{page}"
    );
    let limited = outline(&[("queues.py", code)], query, &["--max-results", "1"]);
    assert!(
        limited.contains("return 42") ^ limited.contains("return 25"),
        "{limited}"
    );
}
