//! Receiver evidence in a two-identifier query stays within the page budget.
use std::{fs, process::Command};

fn search(source: &str, file: &str, query: &str, flags: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(file), source).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("DEBUG")
        .args([
            "search",
            query,
            ".",
            "--format",
            "outline",
            "--session",
            "pair",
        ])
        .args(flags)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn a_requested_receiver_method_is_visible_once() {
    let source = "package label
type Label struct{ width int }
func (l *Label) printLabel() int {
    return l.measure()
}
func (l *Label) measure() int {
    return l.width + 37
}";
    let page = search(source, "label.go", "printLabel measure", &[]);
    assert!(page.contains("l.measure()"), "{page}");
    assert_eq!(page.matches("return l.width + 37").count(), 1, "{page}");
    let limited = search(
        source,
        "label.go",
        "printLabel measure",
        &["--max-results", "1"],
    );
    assert!(!limited.contains("Additional context"), "{limited}");
}

#[test]
fn a_foreign_call_does_not_supplement_an_unrelated_prototype() {
    let source = "Label.prototype.printLabel = function (printer) {
    return printer.measure();
};
Label.prototype.measure = function () { return 9187; };";
    let page = search(source, "label.js", "printLabel measure", &[]);
    assert!(page.contains("printer.measure()"), "{page}");
    if let Some((_, supplemental)) = page.split_once("Additional context") {
        assert!(!supplemental.contains("return 9187"), "{page}");
    }
}
