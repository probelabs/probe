//! Static JavaScript properties are useful question evidence even when
//! there is no proof that a call invokes the corresponding callback.
use std::{fs, process::Command};

fn search(path: &str, code: &str, question: &str, args: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(path), code).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .args(["search", question, ".", "--format", "outline"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn question_ranks_static_property_and_preserves_its_label() {
    let code = r#"export const rules = {
  unrelated: () => 'do not include',
  priceDiscount: (amount: number) => {
    if (amount < 10) return 0;
    return amount / 4;
  }
};"#;
    let question = "How is the price discount calculated for a small amount?";
    let out = search("pricing.ts", code, question, &["--max-results", "1"]);
    assert!(
        out.contains("Implementation")
            && out.contains("priceDiscount: (amount: number)")
            && out.contains("amount < 10")
            && out.contains("return amount / 4")
            && !out.contains("unrelated"),
        "{out}"
    );
}

#[test]
fn named_function_assignment_uses_the_exported_property() {
    let code = r#"module.exports.expiryDelay = function compute(value) {
  return value < 0 ? 17 : value;
};"#;
    let out = search(
        "timer.js",
        code,
        "How is expiry delay determined for a negative value?",
        &[],
    );
    assert!(
        out.contains("Implementation")
            && out.contains("module.exports.expiryDelay = function compute")
            && out.contains("value < 0 ? 17"),
        "{out}"
    );
}

#[test]
fn unrelated_object_property_cannot_resolve_an_unqualified_call() {
    let code = r#"function computeShippingRate(weight) {
  return shippingRate(weight);
}
const overrides = {
  shippingRate: weight => weight * 14
};"#;
    let out = search(
        "shipping.js",
        code,
        "How do we compute the shipping rate from weight?",
        &[],
    );
    assert!(
        out.contains("shippingRate(weight)") && !out.contains("called from"),
        "{out}"
    );
    let by_name = search("shipping.js", code, "computeShippingRate", &[]);
    assert!(!by_name.contains("weight * 14"), "{by_name}");
}

#[test]
fn computed_property_is_not_a_static_declaration() {
    let code = r#"const overrides = {
  [discountRate]: amount => amount * 14
};"#;
    let out = search(
        "discount.js",
        code,
        "How is the discount rate calculated from amount?",
        &[],
    );
    assert!(!out.contains("Implementation"), "{out}");
}

#[test]
fn class_fields_preserve_their_declared_names_in_prose_searches() {
    for (path, field) in [
        ("policy.js", "delayPenalty = days => {"),
        ("policy.ts", "readonly delayPenalty = (days: number) => {"),
    ] {
        let code = format!(
            "class Billing {{\n    {field}\n        if (days > 3) return 12;\n        return 0;\n    }};\n}}"
        );
        let out = search(
            path,
            &code,
            "How is the delay penalty computed from days?",
            &["--max-results", "1"],
        );
        assert!(
            out.contains("Implementation")
                && out.contains(field)
                && out.contains("if (days > 3) return 12;"),
            "{out}"
        );
    }
}

#[test]
fn go_literals_require_a_single_named_initializer() {
    let query = "How is the delay penalty computed from days?";
    let body = "func(days int) int {\n    if days > 3 { return 12 }\n    return 0\n}";
    let declaration = format!("package billing\nvar delayPenalty = {body}\n");
    let out = search("policy.go", &declaration, query, &["--max-results", "1"]);
    assert!(
        out.contains("Implementation")
            && out.contains("var delayPenalty = func")
            && out.contains("days > 3"),
        "{out}"
    );
    let tuple = format!("package billing\nvar delayPenalty, fallback = {body}, 3\n");
    let out = search("policy.go", &tuple, query, &[]);
    assert!(!out.contains("Implementation"), "{out}");
}

#[test]
fn compact_initializer_shows_only_writes_that_explain_the_question() {
    let code = r#"package instrument
type Meter struct {
    threshold int
    observer Observer
}

func (m *Meter) Setup() {
    m.threshold = 17
    m.observer = newObserver()
    load()
    calibrate()
    initialize()
    subscribe()
    start()
    collect()
    sample()
    warmup()
    update()
    measure()
    save()
    flush()
    close()
}

func (m *Meter) AcceptReading(value int) bool {
    m.observer.Observe(value)
    return value >= m.threshold
}
"#;
    let out = search(
        "meter.go",
        code,
        "How does the meter accept a reading and what threshold is used?",
        &[],
    );
    assert!(out.contains("m.threshold = 17"), "{out}");
    assert!(!out.contains("newObserver()"), "{out}");
}
