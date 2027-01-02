//! Query-scoped expansion checks. An independent match can help explain a
//! decision without asserting that the runtime invokes that implementation.
use std::{fs, process::Command};

fn search(files: &[(&str, &str)], query: &str, extra: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (path, body) in files {
        fs::write(dir.path().join(path), body).unwrap();
    }
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .args(["search", query, ".", "--format", "outline"])
        .args(extra)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn translation_unit_is_scoped_and_not_a_verified_binding() {
    let api="int checkoutVoucher(int wallet) {\n    if (!wallet) return 0;\n    return storeLedgerRedeem(wallet);\n}\n";
    let dependency="int storeLedgerRedeem(int value) {\n    if (value < 0) return -73;\n    return value;\n}\n";
    let files = [("api.c", api), ("ledger.c", dependency)];
    let q = "How does checkout voucher handle a missing wallet and redeem it?";
    let s = search(&files, q, &[]);
    assert!(
        s.contains("storeLedgerRedeem(wallet)") && s.contains("return -73"),
        "{s}"
    );
    assert!(!s.contains("called from"), "{s}");
    for flags in [["--ignore", "ledger.c"], ["--max-results", "1"]] {
        let limited = search(&files, q, &flags);
        assert!(
            limited.contains("storeLedgerRedeem(wallet)") && !limited.contains("return -73"),
            "{limited}"
        );
    }
    let internal = format!("static {dependency}");
    let s = search(&[("api.c", api), ("ledger.c", &internal)], q, &[]);
    assert!(!s.contains("return -73"), "{s}");
}

#[test]
fn next_file_can_settle_a_policy_without_being_a_caller() {
    let files=[
        ("schedule.py","def schedule_invoice_payment(invoice, overdue):\n    if overdue:\n        return invoice.hold()\n    return invoice.submit()\n"),
        ("rules.py","def payment_penalty(invoice, grace):\n    if invoice.days > grace:\n        return invoice.total * 0.03\n    return 0\n"),
        ("news.py","def welcome():\n    # invoice payment grace penalty\n    return 'news'\n")
    ];
    let q = "How is invoice payment scheduled when overdue and when is a grace penalty applied?";
    let s = search(&files, q, &[]);
    assert!(
        s.contains("invoice.hold()") && s.contains("invoice.total * 0.03"),
        "{s}"
    );
    assert!(
        !s.contains("called from") && !s.contains("return 'news'"),
        "{s}"
    );
    let s = search(&files, "schedule_invoice_payment", &[]);
    assert!(!s.contains("invoice.total * 0.03"), "{s}");
}

#[test]
fn competing_defaults_have_numbered_outcomes_without_dumping_the_body() {
    let implementation = |fallback: i32| {
        let mut code = String::from("def choose_delivery_window(order):\n");
        for i in 0..50 {
            code.push_str(&format!("    check_step_{i}(order)\n"));
        }
        code.push_str(&format!(
            "    if order.hold:\n        return 0\n    return {fallback}\n"
        ));
        code
    };
    let a = implementation(41);
    let b = implementation(73);
    let s = search(
        &[("a.py", &a), ("b.py", &b)],
        "How to choose a delivery window when the order is on hold?",
        &[],
    );
    let alt = s
        .split_once("Alternative")
        .unwrap_or_else(|| panic!("{s}"))
        .1;
    assert!(
        alt.contains("54     return 73") || alt.contains("54     return 41"),
        "{s}"
    );
    assert!(
        alt.contains("52     if order.hold:") && !alt.contains("check_step_22"),
        "{s}"
    );
    assert!(!alt.contains("called from"), "{s}");
}

#[test]
fn long_usage_retains_guard_and_call_but_not_an_entire_caller() {
    let report =
        "pub fn publish_attestation(report: &str) {\n    println!(\"attestation: {}\", report);\n}";
    let runner=format!("fn launch(report: &str, allow_publication: bool) {{\n{}    if allow_publication && report.len() > 19 {{\n        publish_attestation(report);\n    }}\n}}", "    ordinary_work();\n".repeat(200));
    let files = [("report.rs", report), ("runner.rs", &runner)];
    let question =
        "When can a report publish an attestation and how does publication use the report?";
    let output = search(&files, question, &[]);
    assert!(
        output.contains("attestation: {}")
            && output.contains("report.len() > 19")
            && output.contains("publish_attestation(report)"),
        "{output}"
    );
    assert!(
        !output.contains("ordinary_work") && !output.contains("called from"),
        "{output}"
    );
    let single = search(&files, question, &["--max-results", "1"]);
    assert!(
        !single.contains("ordinary_work") && !single.contains("report.len() > 19"),
        "{single}"
    );
}

#[test]
fn unsupported_driver_shows_fallible_factory_and_handler_without_guessing_a_binding() {
    let api="def open_archive(driver, archive):\n    stream = ArchiveProvider.create_stream(driver)\n    try:\n        return stream.open(archive)\n    except RuntimeError:\n        return False\n";
    let provider="class ArchiveProvider:\n    @staticmethod\n    def create_stream(driver):\n        if driver == 'opaque':\n            return LocalStream()\n        raise ValueError('unknown storage')\n";
    let files = [("api.py", api), ("provider.py", provider)];
    let question = "Can an unsupported driver error be caught when we open the archive?";
    let output = search(&files, question, &[]);
    assert!(
        output.contains("except RuntimeError") && output.contains("unknown storage"),
        "{output}"
    );
    let filtered = search(&files, question, &["--ignore", "provider.py"]);
    assert!(!filtered.contains("unknown storage"), "{filtered}");
}

#[test]
fn second_policy_in_same_class_is_visible_without_displacing_the_primary() {
    let code = r#"class Quota:
    def schedule_parcel_delivery(self, parcel, deadline, capacity):
        if parcel.size > capacity:
            return False
        return self.scheduler.start(parcel, deadline)

    def send_receipt(self, parcel):
        return self.mail(parcel.address)

    def expire(self, parcel):
        if parcel.deadline < self.now():
            return self.requeue(parcel)
        return None

    def archive(self, parcel):
        # schedule parcel delivery when capacity is full
        return "wrong"
"#;
    let files = [("quota.py", code)];
    let query =
        "How does parcel delivery handle capacity and what happens when the deadline passes?";
    let full = search(&files, query, &[]);
    assert!(
        full.contains("if parcel.deadline") && full.contains("self.requeue(parcel)"),
        "{full}"
    );
    assert!(
        !full.contains("wrong") && !full.contains("mail(") && !full.contains("called from"),
        "{full}"
    );
    for flags in [["--max-results", "1"], ["--max-bytes", "235"]] {
        let out = search(&files, query, &flags);
        assert!(
            out.contains("parcel.size > capacity") && !out.contains("self.requeue(parcel)"),
            "{out}"
        );
    }
    assert!(!search(&files, "schedule_parcel_delivery", &[]).contains("self.requeue(parcel)"));
}

#[test]
fn go_delegating_receiver_is_related_without_duplicating_an_alternative() {
    let page = r#"package catalog

type Page struct { Label string }

func (p *Page) Restore(label string) bool {
    if label == "" {
        return false
    }
    p.Label = label
    return true
}
"#;
    let wrapper = r#"package catalog

type OptionalPage struct { Page Page; Valid bool }

func (o *OptionalPage) Restore(raw string) bool {
    ok := o.Page.Restore(raw)
    o.Valid = ok
    return ok
}
"#;
    let query = "How does restoring a page with an empty label affect the original label?";
    let files = [("page.go", page), ("optional.go", wrapper)];
    let output = search(&files, query, &[]);
    let (primary, related) = output
        .split_once("Related definition")
        .unwrap_or_else(|| panic!("{output}"));
    assert!(primary.contains("p.Label = label"), "{output}");
    assert!(related.contains("o.Page.Restore(raw)"), "{output}");
    assert_eq!(output.matches("o.Valid = ok").count(), 1, "{output}");
    assert!(!output.contains("called from"), "{output}");

    // A matching method name on another receiver cannot establish delegation.
    let other = wrapper
        .replace("Page Page", "Archive interface { Restore(string) bool }")
        .replace("o.Page", "o.Archive");
    let output = search(&[("page.go", page), ("optional.go", &other)], query, &[]);
    assert!(output.contains("p.Label = label"), "{output}");
    assert!(!output.contains("Related definition"), "{output}");
}

#[test]
fn js_related_definition_requires_an_unshadowed_matching_receiver_and_spare_budget() {
    let app = r#"const policy = require('./policy');
function prepareInvoice(invoice, customer) {
    if (!customer) return null;
    return policy.finalize(invoice, customer);
}
"#;
    let policy = r#"function finalize(invoice, customer) {
    return invoice.total * customer.discount;
}
module.exports = {finalize};
"#;
    let query = "How is the invoice prepared with or without a customer?";
    let files = [("app.js", app), ("policy.js", policy)];
    let output = search(&files, query, &[]);
    let (primary, related) = output
        .split_once("Related definition")
        .unwrap_or_else(|| panic!("{output}"));
    assert!(primary.contains("policy.finalize("), "{output}");
    assert!(
        related.contains("invoice.total * customer.discount"),
        "{output}"
    );
    assert!(!output.contains("called from"), "{output}");

    for flags in [
        ["--max-results", "1"],
        ["--max-tokens", "50"],
        ["--max-bytes", "188"],
        ["--ignore", "policy.js"],
    ] {
        let limited = search(&files, query, &flags);
        assert!(limited.contains("policy.finalize("), "{flags:?} {limited}");
        assert!(
            !limited.contains("customer.discount"),
            "{flags:?} {limited}"
        );
    }

    let shadowed = app.replace("customer) {", "customer, policy) {");
    let different = app.replace("policy", "rules").replace("./rules", "rules");
    for source in [shadowed, different] {
        let output = search(&[("app.js", &source), ("policy.js", policy)], query, &[]);
        assert!(output.contains(".finalize("), "{output}");
        assert!(!output.contains("customer.discount"), "{output}");
    }
}
