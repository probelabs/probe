//! Admission and rendering should agree on which exact matches fit the page.
use std::{fs, process::Command};

#[test]
fn parent_docs_do_not_displace_a_second_implementation() {
    let dir = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    for (class, fee) in [("Pricing", 5), ("Rates", 7)] {
        let doc = " * Public interface documentation and examples for callers.\n".repeat(42);
        let steps = "    logStep();\n".repeat(120);
        let text = format!(
            "/**\n{doc} */\nclass {class} {{\n  int invoice(int units) {{\n    int adjustedQuota = units * 2;\n{steps}    if (units == 0) {{\n      return 0;\n    }}\n    return adjustedQuota + {fee};\n  }}\n}}\n"
        );
        fs::write(dir.path().join(format!("{class}.java")), text).unwrap();
    }
    for format in ["outline", "outline-xml"] {
        let run = || {
            let result = Command::new(env!("CARGO_BIN_EXE_probe"))
                .current_dir(dir.path())
                .env("HOME", home.path())
                .env("TMPDIR", home.path())
                .env("NO_COLOR", "1")
                .env("PROBE_ENABLE_LSP", "0")
                .args([
                    "search",
                    "adjustedQuota",
                    "--exact",
                    "--max-tokens",
                    "140",
                    "--format",
                    format,
                    "--session",
                    &format!("docs-{format}"),
                    ".",
                ])
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            String::from_utf8(result.stdout).unwrap()
        };
        let page = run();
        for expected in [
            "class Pricing",
            "class Rates",
            "return adjustedQuota + 5;",
            "return adjustedQuota + 7;",
        ] {
            assert!(page.contains(expected), "{expected} missing from {page}");
        }
        assert!(!page.contains("Public interface documentation"), "{page}");
        assert!(page.matches("logStep();").count() < 10, "{page}");
        let next = run();
        assert!(!next.contains("return adjustedQuota"), "{next}");
    }
}
