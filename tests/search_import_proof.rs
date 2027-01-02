//! An alias explains a visible use only when the selected declaration agrees.
use std::{fs, process::Command};

fn search(ext: &str, binding: &str, params: &str, body: &str, flags: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    let invoice = format!(
        "{binding}\n\nexport function quoteInvoice({params}) {{\n  return adjust(amount);\n}}\n"
    );
    fs::write(dir.path().join(format!("invoice.{ext}")), invoice).unwrap();
    fs::write(dir.path().join(format!("tariff.{ext}")), body).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args([
            "search",
            "quoteInvoice addTax amount",
            ".",
            "--session",
            "new",
            "--max-tokens",
            "2500",
            "--allow-tests",
        ])
        .args(flags)
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    String::from_utf8(output.stdout).unwrap()
}

const FEE: &str = "export default function addTax(amount) {\n  return amount * 1.15;\n}\n";
const ALIAS: &str = "import adjust from './tariff';";

#[test]
fn a_visible_alias_explains_differently_named_definitions() {
    for ext in ["js", "ts"] {
        let page = search(ext, ALIAS, "amount", FEE, &[]);
        assert!(
            page.contains("return adjust(amount)") && page.contains("return amount * 1.15"),
            "{page}"
        );
        assert_eq!(page.matches(ALIAS).count(), 1, "{page}");
        let page = search(ext, ALIAS, "amount", FEE, &["--max-results", "2"]);
        assert!(!page.contains(ALIAS), "{page}");
    }
}

#[test]
fn same_file_decoys_and_parameters_do_not_link_to_imports() {
    for (binding, params, body) in [
        (ALIAS, "amount, adjust", FEE.to_owned()),
        (
            "import {unrelated as adjust} from './tariff';",
            "amount",
            FEE.replace("default ", ""),
        ),
        (ALIAS, "amount", FEE.replace("default ", "")),
        (
            "import type adjust from './tariff';",
            "amount",
            FEE.to_owned(),
        ),
    ] {
        let page = search("ts", binding, params, &body, &[]);
        assert!(page.contains("return adjust(amount)"), "{page}");
        assert!(!page.contains(binding), "{page}");
    }
}
