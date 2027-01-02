//! Related declarations should preserve a decision without expanding the
//! entire implementation, or claiming a binding through a shadowed name.
use std::{fs, process::Command};

fn search(code: &str, args: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("checkout.ts"), code).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args([
            "search",
            "computeCharge applyDiscount recordCharge minimumCharge",
            ".",
            "--format",
            "outline",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn fixture() -> String {
    let mut body = r#"export function computeCharge(invoice, config) {
  const base = invoice.start;
  if (!config.enabled) return base;
  const adjusted = applyDiscount(base, invoice);
  if (adjusted == null) return base;
  if (invoice.persist) recordCharge(invoice, adjusted);
  return adjusted;
}
function recordCharge(invoice, adjusted) {
  invoice.current = adjusted;
}
function applyDiscount(base, invoice) {
"#
    .to_owned();
    for n in 1..=45 {
        if n == 21 {
            body.push_str("  if (invoice.feeWaived) {\n    recordCharge(invoice, 0);\n    return invoice.minimumCharge;\n  }\n");
        }
        body.push_str(&format!(
            "  if (invoice.category === {n}) return base - {n};\n"
        ));
    }
    body.push_str("  return base;\n}\n");
    body
}

#[test]
fn related_region_keeps_coordinates_and_drops_distant_branches() {
    let output = search(&fixture(), &[]);
    assert!(output.contains("Related definition"), "{output}");
    assert!(output.contains("if (invoice.feeWaived)"), "{output}");
    assert!(
        output.lines().any(|l| l
            .split_whitespace()
            .eq(["35", "return", "invoice.minimumCharge;"])),
        "{output}"
    );
    assert_eq!(
        output.matches("function applyDiscount(").count(),
        1,
        "{output}"
    );
    assert!(
        output.lines().any(|l| l.split_whitespace().eq(["36", "}"])),
        "{output}"
    );
    assert!(!output.contains("category === 45"), "{output}");
}

#[test]
fn parameter_shadow_does_not_add_an_unrelated_implementation() {
    let src = fixture().replace(
        "computeCharge(invoice, config)",
        "computeCharge(invoice, config, applyDiscount)",
    );
    let output = search(&src, &[]);
    assert!(
        output.contains("const adjusted = applyDiscount"),
        "{output}"
    );
    assert!(
        !output.contains("return invoice.minimumCharge;"),
        "{output}"
    );
}

#[test]
fn ranked_region_respects_result_limit() {
    let output = search(&fixture(), &["--max-results", "1"]);
    assert!(
        output.contains("const adjusted = applyDiscount"),
        "{output}"
    );
    assert!(
        !output.contains("return invoice.minimumCharge;"),
        "{output}"
    );
}

#[test]
fn identifiers_in_strings_comments_and_nested_functions_cannot_move_the_window() {
    for decoy in [
        r#"audit("computeCharge applyDiscount recordCharge");"#,
        "audit(base); /* minimumCharge recordCharge applyDiscount */",
        "const example = () => computeCharge(recordCharge, invoice.minimumCharge);",
    ] {
        let src = fixture().replace("if (invoice.category === 44) return base - 44;", decoy);
        let output = search(&src, &[]);
        assert!(output.contains("if (invoice.feeWaived)"), "{output}");
        assert!(output.contains("return invoice.minimumCharge;"), "{output}");
        assert!(!output.contains(decoy), "{output}");
    }
}
