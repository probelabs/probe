//! Keep visible guards with their short outcomes for two requested symbols.
use std::{fs, process::Command};

fn search(files: &[(&str, &str)], query: &str, flags: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (file, body) in files {
        fs::write(dir.path().join(file), body).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .env("HOME", dir.path())
        .args(["search", query, ".", "--format", "outline"])
        .args(flags)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

const PAIR: &str = r#""collect_fees" "with_rebate""#;

fn fees() -> String {
    format!(
        "def collect_fees(invoice, with_rebate=True):
{}    kind = invoice.kind
    totals = invoice.copy()

    if with_rebate and invoice.valid:
        table = get_rebates(invoice)
        discount = table.get(kind)
        if discount:
            totals.setdefault(kind, discount)
    return totals
",
        (0..23)
            .map(|i| format!("    process_line(invoice, {i})\n"))
            .collect::<String>()
    )
}

#[test]
fn named_predicate_preserves_its_inputs_and_effects() {
    let body = fees();
    let out = search(&[("fees.py", &body)], PAIR, &[]);
    assert!(out.contains("kind = invoice.kind"), "{out}");
    assert!(out.contains("totals = invoice.copy()"), "{out}");
    assert!(
        out.lines()
            .any(|line| line.split_whitespace().next() == Some("32")
                && line.contains("totals.setdefault(kind, discount)")),
        "{out}"
    );
    assert!(!out.contains("process_line("), "{out}");
}

#[test]
fn avoids_unrelated_and_nested_branches() {
    for body in [
        fees().replace(
            "with_rebate and invoice.valid",
            "invoice.valid and invoice.unrelated",
        ),
        fees().replace(
            "        table =",
            "        def nested():\n            return 901\n        table =",
        ),
    ] {
        let out = search(&[("fees.py", &body)], PAIR, &[]);
        assert!(out.contains("def collect_fees("), "{out}");
        assert!(!out.contains("totals.setdefault("), "{out}");
    }
}

#[test]
fn visible_tests_retain_single_line_exits_and_assignments() {
    let body = format!(
        "pub fn read_units(x: u32) -> u32 {{
    if x == 0 {{
        return 5;
    }}
    read_units_relaxed(x)
}}

pub fn read_units_relaxed(mut x: u32) -> u32 {{
    if x > 100 {{
        return 19;
    }}
    if x == 100 {{
        x = 99;
    }}
{}    x
}}
",
        (0..30)
            .map(|i| format!("    calculate(x, {i});\n"))
            .collect::<String>()
    );
    let out = search(
        &[("units.rs", &body)],
        r#""read_units" "read_units_relaxed""#,
        &[],
    );
    assert!(out.contains("return 19;"), "{out}");
    assert!(out.contains("x = 99;"), "{out}");
    assert!(!out.contains("calculate("), "{out}");
}

#[test]
fn already_expanded_helper_still_identifies_the_callers_branch() {
    let body = format!(
        "def is_ready(item):
    flags = item.tags
    base = len(flags)
    score = item.state + base
    valid = score >= 2
    return valid

{}",
        fees().replace("if with_rebate and", "if is_ready(invoice) and")
    );
    let out = search(&[("policy.py", &body)], r#""is_ready" "collect_fees""#, &[]);
    assert!(out.contains("score = item.state + base"), "{out}");
    assert!(out.contains("totals.setdefault(kind, discount)"), "{out}");
    assert!(!out.contains("process_line("), "{out}");
}
