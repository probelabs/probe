//! A compacted body may still show an unambiguous imported call.
use std::{fs, process::Command};

const HELPER: &str = "module.exports = (value) => {\n  return Math.ceil(value * 1.25);\n};\n";
const IMPORT: &str = "const adjustFee = require('./cost');";
const CALL: &str = "if (applySurcharge) report.total += adjustFee(amount);";

fn page(import: &str, statement: &str, filler: usize, helper: &str, flags: &[&str]) -> String {
    let extra: String = (0..filler)
        .map(|i| format!("  report.item{i} = items[{i}].amount;\n"))
        .collect();
    render(import, statement, &extra, helper, flags)
}

fn render(import: &str, statement: &str, extra: &str, helper: &str, flags: &[&str]) -> String {
    search(
        import,
        statement,
        extra,
        helper,
        flags,
        "summarizeInvoices applySurcharge adjustFee total",
    )
}

fn search(
    import: &str,
    statement: &str,
    extra: &str,
    helper: &str,
    flags: &[&str],
    query: &str,
) -> String {
    let body = format!(
        "{import}
function summarizeInvoices(items, applySurcharge) {{
  const report = {{}};
  items.forEach((amount) => {{
    {statement}
  }});
{extra}  return report;
}}
"
    );
    run(&body, helper, flags, query)
}

fn run(body: &str, helper: &str, flags: &[&str], query: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("report.js"), body).unwrap();
    fs::write(dir.path().join("cost.js"), helper).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("XDG_CACHE_HOME", dir.path())
        .env("DO_NOT_TRACK", "1")
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args([
            "search",
            query,
            ".",
            "--session",
            "first",
            "--format",
            "outline",
            "--allow-tests",
        ])
        .args(flags)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn retained_callback_finds_one_definition_without_expanding_its_parent() {
    let result = page(IMPORT, CALL, 175, HELPER, &[]);
    assert!(result.contains(CALL), "{result}");
    assert!(!result.contains("report.item80"), "{result}");
    assert_eq!(result.matches("Math.ceil").count(), 1, "{result}");
    for flags in [&["--max-results", "2"], &["--ignore", "cost.js"]] {
        let capped = page(IMPORT, CALL, 175, HELPER, flags);
        assert!(capped.contains(CALL), "{capped}");
        assert!(!capped.contains("Math.ceil"), "{capped}");
    }
}

#[test]
fn apparent_calls_and_unsafe_bindings_do_not_add_export_context() {
    for (import, statement) in [
        (
            IMPORT,
            "if (applySurcharge) report.total += obj.adjustFee(amount);",
        ),
        (
            IMPORT,
            "if (applySurcharge) report.total += 'adjustFee(amount)';",
        ),
        (
            IMPORT,
            "if (applySurcharge) report.total += amount; // adjustFee(amount)",
        ),
        (
            IMPORT,
            "const adjustFee = Math.floor; if (applySurcharge) report.total += adjustFee(amount);",
        ),
        (
            "const adjustFee = require('./cost'); function other(adjustFee) {}",
            CALL,
        ),
        (
            "const adjustFee = require('./cost'); function other(require) {}",
            CALL,
        ),
        ("const adjustFee = require('./cost'); adjustFee = fn;", CALL),
    ] {
        let result = page(import, statement, 175, HELPER, &[]);
        assert!(result.contains("summarizeInvoices(items"), "{result}");
        assert!(!result.contains("Math.ceil"), "{result}");
    }
    let large = HELPER.replace(
        "  return",
        &format!("{}  return", "  value++;\n".repeat(34)),
    );
    let result = page(IMPORT, CALL, 175, &large, &[]);
    assert!(!result.contains("Math.ceil"), "{result}");
}

#[test]
fn visible_mentions_do_not_authorize_a_hidden_call() {
    let extra: String = (0..270)
        .map(|i| match i {
            157 => "  report.item157 = adjustFee(items[157].amount);\n".to_owned(),
            _ if i % 6 == 0 => {
                format!("  if (applySurcharge) report.total += items[{i}].amount; // adjustFee\n")
            }
            _ => format!("  report.item{i} = items[{i}].amount;\n"),
        })
        .collect();
    let result = render(
        IMPORT,
        "if (applySurcharge) report.total += amount;",
        &extra,
        HELPER,
        &[],
    );
    assert!(result.contains("// adjustFee"), "{result}");
    assert!(!result.contains("item157"), "{result}");
    assert!(!result.contains("Math.ceil"), "{result}");
}

#[test]
fn package_calls_do_not_exhaust_the_local_import_budget() {
    let imports = format!(
        "{IMPORT}
const taxA = require('a');
const taxB = require('b');
const taxC = require('c');
const taxD = require('d');"
    );
    let calls = format!("taxA(); taxB(); taxC(); taxD(); {CALL}");
    for size in [3, 175] {
        let extra: String = (0..size)
            .map(|i| format!("  report.item{i} = items[{i}].amount;\n"))
            .collect();
        let result = search(
            &imports,
            &calls,
            &extra,
            HELPER,
            &[],
            "summarizeInvoices applySurcharge adjustFee total taxA taxB taxC taxD",
        );
        assert!(result.contains(&calls), "{result}");
        assert_eq!(result.matches("Math.ceil").count(), 1, "{result}");
    }
}

#[test]
fn visible_helper_keeps_priority_over_callback_registration() {
    let query = "summarizeInvoices applySurcharge adjustFee total invoiceHandler";
    let source = format!(
        "{IMPORT}
function summarizeInvoices(items, applySurcharge) {{
  const report = {{}};
  items.forEach((amount) => {{
    {CALL}
  }});
  return report;
}}
const marker = true;
module.exports = {{invoiceHandler: summarizeInvoices, active: true}};
"
    );
    let registration = "invoiceHandler: summarizeInvoices";
    let result = run(&source, HELPER, &[], query);
    assert!(result.contains("Math.ceil"), "{result}");
    assert!(!result.contains(registration), "{result}");

    let without = source.replace("adjustFee(amount)", "amount");
    let result = run(&without, HELPER, &[], query);
    assert!(!result.contains("Math.ceil"), "{result}");
    assert!(result.contains(registration), "{result}");
}
