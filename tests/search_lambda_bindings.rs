//! A Python lambda parameter is local even if its spelling matches an import.
use std::{fs, process::Command};

fn lookup(expression: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("tariff.py"),
        "def addTax(amount):\n    return amount * 1.15\n",
    )
    .unwrap();
    fs::write(dir.path().join("invoice.py"), format!(
        "from tariff import addTax as adjust\n\ndef quoteInvoice(amount):\n    return {expression}\n"
    )).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args([
            "search",
            "quoteInvoice",
            ".",
            "--session",
            "new",
            "--max-tokens",
            "2500",
            "--allow-tests",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    let page = String::from_utf8(output.stdout).unwrap();
    assert!(page.contains(expression), "{page}");
    page
}

#[test]
fn a_lambda_argument_shadows_an_import_in_its_body() {
    for expression in [
        "(lambda adjust: adjust(amount))(round)",
        "list(map(lambda adjust: adjust(amount), [round]))",
    ] {
        let page = lookup(expression);
        assert!(!page.contains("return amount * 1.15"), "{page}");
    }
}

#[test]
fn a_closure_still_resolves_free_variables_and_outer_calls() {
    for expression in [
        "(lambda f: adjust(f(amount)))(round)",
        "(lambda adjust: adjust(amount))(round) + adjust(amount)",
    ] {
        let page = lookup(expression);
        assert!(page.contains("return amount * 1.15"), "{page}");
    }
}
