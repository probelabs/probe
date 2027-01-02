//! Exercise the lexical fallback with the same outline, session, and
//! allow-tests settings as the default agent. A filename in a skipped
//! result preview is not evidence that the user received that file.
use std::{fs, path::Path, process::Command};
use tempfile::TempDir;

const QUESTION: &str = "Input (3.5). How does balance ledger round the leftover fraction?";

fn project() -> TempDir {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("records.py"),
        "def balance_ledger(amount):\n    return int(amount)\n",
    )
    .unwrap();
    fs::write(
        root.path().join("test_records.py"),
        "def test_quota_rounding():\n    # Balance ledger rounds a leftover fraction down to whole credits.\n    assert balance_ledger(3.5) == 3\n",
    )
    .unwrap();
    root
}

fn page(root: &TempDir, question: &str, session: &str, options: &[&str], limit: &str) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root.path())
        .env("HOME", root.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args([
            "search",
            "--session",
            session,
            "--allow-tests",
            "--max-results",
            limit,
            "--max-tokens",
            "20000",
        ])
        .args(options)
        .args([question, "."])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn files(text: &str) -> Vec<&str> {
    text.lines()
        .filter_map(|line| line.strip_prefix("File: "))
        .map(|path| Path::new(path).file_name().unwrap().to_str().unwrap())
        .collect()
}

#[test]
fn explicit_usage_filters_and_lexical_mode_preserve_the_best_word_match() {
    let root = project();
    let filtered = format!("ext:py {QUESTION}");
    for (session, question, options) in [
        ("lexical", QUESTION, &["--reranker", "lexical"][..]),
        ("filter", filtered.as_str(), &[][..]),
        (
            "usage",
            "Input (3.5). Where is balance ledger rounding verified?",
            &[][..],
        ),
        (
            "tests",
            "Input (3.5). Which test checks balance ledger rounding?",
            &[][..],
        ),
    ] {
        let output = page(&root, question, session, options, "1");
        assert_eq!(files(&output), ["test_records.py"], "{output}");
    }
}

#[test]
fn an_explicit_test_identifier_or_regression_question_can_still_lead() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("records.go"),
        "package ledger\nfunc StoreLedger(amount float64) int { return int(amount) }\n",
    )
    .unwrap();
    fs::write(
        root.path().join("records_test.go"),
        r#"package ledger
import "testing"
func TestQuotaRounding(t *testing.T) {
    // Balance ledger rounds a leftover fraction down to whole credits.
    if StoreLedger(3.5) != 3 { t.Fatal("rounding") }
}
"#,
    )
    .unwrap();
    for (session, question) in [
        (
            "named",
            "Why does TestQuotaRounding check 3.5 (leftover fraction) for a ledger?",
        ),
        (
            "regression",
            "Which regression covers rounding (3.5) when a ledger is empty?",
        ),
    ] {
        let output = page(&root, question, session, &[], "1");
        assert_eq!(files(&output), ["records_test.go"], "{output}");
        assert!(output.contains("func TestQuotaRounding"), "{output}");
    }
}

#[test]
fn unrelated_code_and_documentation_cannot_bury_the_only_assertion() {
    let root = project();
    fs::remove_file(root.path().join("records.py")).unwrap();
    for i in 0..22 {
        fs::write(
            root.path().join(format!("panel{i}.py")),
            format!("def choose_input_{i}():\n    return \"round ledger\"\n"),
        )
        .unwrap();
    }
    fs::write(
        root.path().join("README.md"),
        "# Migrating the ledger app\nThe round button selects balance and fraction charts.\n",
    )
    .unwrap();
    let first = page(&root, QUESTION, "weak", &[], "1");
    assert_eq!(files(&first), ["test_records.py"], "{first}");
    assert!(first.contains("assert balance_ledger(3.5) == 3"), "{first}");
    let default_page = page(&root, QUESTION, "default", &[], "20");
    assert!(
        default_page.contains("assert balance_ledger(3.5) == 3"),
        "{default_page}"
    );
}
