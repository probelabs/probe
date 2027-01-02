use std::process::Command;

fn search(source: &str, query: &str, format: &str, budget: &str) -> String {
    search_file(source, query, format, budget, "sample.go")
}

fn search_file(source: &str, query: &str, format: &str, budget: &str, file: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(file);
    std::fs::write(&path, source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .args([
            "search",
            query,
            file,
            "--format",
            format,
            "--max-tokens",
            budget,
        ])
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env("PROBE_ENABLE_LSP", "0")
        .env("RAYON_NUM_THREADS", "2")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn bare_predicate_keeps_the_branch_return_and_its_binding() {
    let padding = "        notify(v)\n".repeat(30);
    for tail in [
        "berthID := reserve(v)\n        return berthID",
        "return reserve(v)",
    ] {
        let source = format!(
            r#"package marina

func berth(v Vessel) int {{
    if v.DraftExceedsLimit && v.Heavy {{
{padding}        log(v.DraftExceedsLimit)
        {tail}
    }}
    return 0
}}
"#
        );
        for format in ["outline", "outline-xml"] {
            let out = search(&source, "DraftExceedsLimit", format, "256");
            assert!(out.contains("if v.DraftExceedsLimit"), "{out}");
            for line in tail.lines() {
                assert_eq!(out.matches(line.trim()).count(), 1, "{out}");
            }
            assert!(!out.contains("notify(v)"), "{out}");
        }
    }
}

#[test]
fn named_function_keeps_its_only_small_gap_when_it_fits() {
    let coupons = (0..9)
        .map(|i| format!("    if order.HasCoupon({i}) {{\n        redeem(ticket, {i})\n    }}\n"))
        .collect::<String>();
    let source = format!(
        r#"package cinema

func printTicket(order Order) int {{
    ticket := order.Ticket
    index := order.Seat
    // Do not reissue a seat.
    // Keep the first reservation.
{coupons}    return index
}}
"#
    );
    for format in ["outline", "outline-xml"] {
        let out = search(&source, "printTicket", format, "512");
        assert!(out.contains("Do not reissue a seat."), "{out}");
        assert!(out.contains("Keep the first reservation."), "{out}");
        assert!(out.contains("return index"), "{out}");

        let tight = search(&source, "printTicket", format, "160");
        assert!(tight.contains("func printTicket"), "{tight}");
        assert!(tight.contains("return index"), "{tight}");
        assert!(!tight.contains("Keep the first reservation."), "{tight}");
    }
}

fn quoted_guard(first: &str, format: &str) -> String {
    let padding = "        notify(v)\n".repeat(30);
    let source = format!(
        r#"package marina

func berth(v Vessel) int {{
    if v.DraftExceedsLimit {{
        {first}
{padding}        return 1
    }}
    unrelated(v)
    if v.StormWarning {{
        return retreat(v)
    }}
    return 0
}}
"#
    );
    let query = r#""DraftExceedsLimit" OR "StormWarning""#;
    let out = search(&source, query, format, "512");
    assert!(out.contains("if v.DraftExceedsLimit"), "{out}");
    assert!(out.contains("if v.StormWarning"), "{out}");
    assert!(
        !out.contains("notify(v)") && !out.contains("unrelated(v)"),
        "{out}"
    );
    out
}

#[test]
fn quoted_alternatives_keep_the_first_complete_statement_of_a_long_branch() {
    let first = "reserve(\n            v,\n            v.Weight,\n        )";
    for format in ["outline", "outline-xml"] {
        let out = quoted_guard(first, format);
        let rows = out
            .lines()
            .filter_map(|line| line.trim_start().split_once(' '))
            .filter(|(n, _)| matches!(*n, "5" | "6" | "7" | "8"))
            .map(|(_, text)| text.trim())
            .collect::<Vec<_>>();
        assert_eq!(rows, ["reserve(", "v,", "v.Weight,", ")"], "{out}");
    }
}

#[test]
fn quoted_alternatives_skip_partial_statements_nested_functions_and_siblings() {
    for first in [
        "reserve(\n            v,\n            v.Weight,\n            v.Position,\n        )",
        "defer func() {\n            nestedOnly(v)\n        }()",
        "reserve(v); unrelatedSameLine(v)",
        "reserve(v); unrelatedSameLine(v)\n        alert(v.StormWarning)",
    ] {
        let out = quoted_guard(first, "outline");
        for omitted in ["reserve(", "nestedOnly(v)", "unrelatedSameLine(v)"] {
            assert!(!out.contains(omitted), "{out}");
        }
    }
}

#[test]
fn long_branches_skip_comment_nodes_when_finding_the_first_statement() {
    let page = quoted_guard("// reserve early\n        reserve(v)", "outline");
    assert!(page.contains("reserve(v)"), "{page}");
}

#[test]
fn outcome_does_not_enter_a_lambda_passed_to_a_call() {
    let source = format!(
        r#"class Berth {{
    int berth(Vessel v) {{
        if (v.DraftExceedsLimit) {{
            queue(() -> {{
                nestedOnly(v);
            }});
{}            return 1;
        }}
        unrelated(v);
        if (v.StormWarning) {{
            return retreat(v);
        }}
        return 0;
    }}
}}
"#,
        "            notify(v);\n".repeat(30)
    );
    let page = search_file(
        &source,
        r#""DraftExceedsLimit" OR "StormWarning""#,
        "outline",
        "512",
        "sample.java",
    );
    assert!(page.contains("if (v.DraftExceedsLimit)"), "{page}");
    assert!(!page.contains("nestedOnly(v)"), "{page}");
}

#[test]
fn swift_uses_the_first_arm_only() {
    let body = "        notify(v)\n".repeat(30);
    for (first, expected) in [("        reserve(v)\n", true), ("", false)] {
        let source=format!("func berth(_ v: Vessel) -> Int {{\n    if v.DraftExceedsLimit {{\n{first}    }} else {{\n        unrelated(v)\n{body}    }}\n    if v.StormWarning {{ return retreat(v) }}\n    return 0\n}}\n");
        let page = search_file(
            &source,
            r#""DraftExceedsLimit" OR "StormWarning""#,
            "outline",
            "512",
            "sample.swift",
        );
        assert!(page.contains("if v.DraftExceedsLimit"), "{page}");
        assert_eq!(page.contains("reserve(v)"), expected, "{page}");
        assert!(!page.contains("unrelated(v)"), "{page}");
    }
}
