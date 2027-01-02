//! A matching description should not hide a branch or a direct value.
use std::{fs, process::Command};

fn search(query: &str, primary: &str, other: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("policy.js"), primary).unwrap();
    fs::write(dir.path().join("other.js"), other).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("XDG_CACHE_HOME")
        .args(["search", query, ".", "--format", "outline"])
        .output()
        .unwrap();
    assert!(result.status.success());
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn preserve_a_direct_value_when_another_branch_shares_its_terms() {
    for direct in [
        "const rentalDays = Math.ceil(hours / 24);",
        "const rentalDays = 3;",
    ] {
        let answer=search("How are incomplete rental days charged?",
            &format!("// Charge incomplete rental days at the full daily rate.\n{direct}\n"),
            "const days = Number(process.argv[2]);\nif (days > 30) {\n    console.info('long rental', days);\n}\n");
        assert!(answer.contains(direct), "{answer}");
    }
}

#[test]
fn show_the_branch_that_changes_the_result() {
    let answer=search("How long does the transfer window stay open after boarding?",
        "const transferWindow = 90;
// Minutes since the boarding scan are supplied by the terminal.
const age = Number(process.argv[2]);
if (age >= 0 && age < transferWindow) {
    console.log('included');
} else {
    console.log('pay');
}
",
        "// Boarding gate transfer window display.\nconst open = process.argv.includes('open');\nconsole.log(open);\n");
    assert!(answer.contains("age < transferWindow"), "{answer}");
    assert!(answer.contains("console.log('included')"), "{answer}");
    assert!(!answer.contains("console.log(open)"), "{answer}");
}
