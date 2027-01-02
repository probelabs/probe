//! Exact operation names can fall back to a lexical page of callers or class headers.
use std::{fs, process::Command};

fn first_page(file: &str, source: &str, query: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(file), source).unwrap();
    search(&dir, query)
}

fn search(dir: &tempfile::TempDir, query: &str) -> String {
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
            "--format",
            "outline",
            "--max-tokens",
            "2000",
            "--allow-tests",
            "--session",
            "trial",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn once(page: &str, expected: &[&str]) {
    for line in expected {
        assert_eq!(
            page.matches(line).count(),
            1,
            "expected one {line} in {page}"
        );
    }
}

const PAIR: &str = "func By(n int) int {
    if n < 0 {
        return -1
    }
    return normalizeBy(n)
}

func normalizeBy(n int) int {
    if n == 0 {
        return 713
    }
    return n * 17
}
";

fn billing(pair: &str) -> String {
    // The callers fill a lexical page before either definition appears.
    let mut source = String::from("package billing\n");
    for n in 1..=80 {
        source.push_str(&format!(
            "
func invoiceDiscount{n}(amount int) int {{
    if amount == 0 {{
        return By({n})
    }}
    return normalizeBy(amount)
}}
"
        ));
    }
    source + "\n" + pair
}

#[test]
fn a_short_go_name_and_its_local_helper_survive_a_page_of_callers() {
    let source = billing(PAIR);
    for query in ["By normalizeBy", "normalizeBy By"] {
        let page = first_page("billing.go", &source, query);
        once(
            &page,
            &[
                "func By(n int)",
                "if n < 0",
                "return -1",
                "return normalizeBy(n)",
                "func normalizeBy(n int)",
                "if n == 0",
                "return 713",
                "return n * 17",
            ],
        );
    }
}

#[test]
fn a_shadowed_qualified_or_partial_match_cannot_establish_a_local_call() {
    for pair in [
        PAIR.replace(
            "return normalizeBy(n)",
            "normalizeBy := func(x int) int { return x }\n    return normalizeBy(n)",
        ),
        PAIR.replace("return normalizeBy(n)", "return remote.normalizeBy(n)"),
        PAIR.replace("normalizeBy", "normalizeByOffset"),
    ] {
        let page = first_page("billing.go", &billing(&pair), "By normalizeBy");
        assert!(page.contains("return normalizeBy(amount)"), "{page}");
        assert!(!page.contains("return 713"), "{pair}\n{page}");
    }
}

const FEES: &str = r#"class LateFee:
    def __init__(self, rate):
        self.rate = rate

    def __call__(self, n):
        """Charge a fixed minimum for zero.

        Otherwise scale by amount.
        """
        if n == 0:
            return 87
        return n * self.rate

class EarlyDiscount:
    def __init__(self, cutoff):
        """Record the eligibility cutoff."""
        self.cutoff = cutoff

    def __call__(self, n):
        if n < self.cutoff:
            return n // 3
        return n
"#;

const REBATE: &str = "
class BulkRebate:
    def __init__(self, minimum):
        self.minimum = minimum

    def __call__(self, n):
        if n > self.minimum:
            return n - 16
        return n
";

#[test]
fn two_or_three_callable_classes_show_only_the_requested_initializers_and_decisions() {
    let source = format!("{FEES}{REBATE}");
    for query in ["LateFee EarlyDiscount", "LateFee EarlyDiscount BulkRebate"] {
        let page = first_page("billing.py", &source, query);
        once(
            &page,
            &[
                "self.rate = rate",
                "if n == 0:",
                "return 87",
                "return n * self.rate",
                "self.cutoff = cutoff",
                "if n < self.cutoff:",
                "return n // 3",
            ],
        );
        for owner in query.split_whitespace() {
            assert!(
                page.contains(&format!("In {owner}\n"))
                    || page.contains(&format!("class {owner}:")),
                "missing owner {owner} in {page}"
            );
        }
        for method in ["def __init__(", "def __call__("] {
            assert_eq!(
                page.matches(method).count(),
                query.split_whitespace().count(),
                "{page}"
            );
        }
        for line in [
            "self.minimum = minimum",
            "if n > self.minimum:",
            "return n - 16",
        ] {
            assert_eq!(page.contains(line), query.contains("BulkRebate"), "{page}");
        }
    }
}

#[test]
fn a_partial_ambiguous_or_non_callable_class_cannot_supply_a_body() {
    for source in [
        format!("{FEES}{}", REBATE.replace("BulkRebate", "LateFee")),
        format!("{FEES}\n    def __call__(self, n): return 932\n"),
        FEES.replace("LateFee", "LateFeeWithTax"),
        FEES.replacen("    def __call__", "class Other:\n    def __call__", 1),
        format!("{FEES}\nLateFee = other\n"),
        format!("{FEES}\nOther = LateFee = EarlyDiscount\n"),
        format!("{FEES}\nLateFee.__call__ = EarlyDiscount.__call__\n"),
        format!("{FEES}\nsetattr(LateFee, '__call__', replacement)\n"),
        format!("{FEES}\nfrom replacement import *\n"),
        format!("{FEES}\n    __call__ = replacement\n"),
        format!("{FEES}\n    @property\n    def __call__(self): return self.fn\n"),
    ] {
        let page = first_page("billing.py", &source, "LateFee EarlyDiscount");
        assert!(page.contains("class EarlyDiscount:"), "{source}\n{page}");
        assert!(!page.contains("def __call__("), "{source}\n{page}");
    }
}

#[test]
fn skipping_docstrings_preserves_source_coordinates_and_leaves_the_caller_for_page_two() {
    let source = format!("{FEES}\ndef defaults():\n    return LateFee(2), EarlyDiscount(5)\n");
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("billing.py"), &source).unwrap();
    let first = search(&dir, "LateFee EarlyDiscount");
    let next = search(&dir, "LateFee EarlyDiscount");
    assert!(!first.contains("Charge a fixed minimum"), "{first}");
    assert!(!first.contains("Record the eligibility cutoff"), "{first}");
    let check_line = |page: &str, text: &str| {
        let number = source.lines().position(|line| line.trim() == text).unwrap() + 1;
        assert!(
            page.lines().any(|line| {
                line.trim()
                    .split_once(char::is_whitespace)
                    .is_some_and(|(n, body)| {
                        n.parse::<usize>() == Ok(number) && body.trim() == text
                    })
            }),
            "expected line {number} {text} in {page}"
        );
    };
    for line in [
        "if n == 0:",
        "return 87",
        "return n * self.rate",
        "self.cutoff = cutoff",
    ] {
        check_line(&first, line);
    }
    let caller = "return LateFee(2), EarlyDiscount(5)";
    assert!(!first.contains(caller), "{first}");
    check_line(&next, "def defaults():");
    check_line(&next, caller);
    assert!(!next.contains("def __call__("), "{next}");
}

#[test]
fn a_shared_base_can_construct_a_sibling_unless_its_name_is_shadowed() {
    let classes =
        format!("{FEES}{REBATE}").replace(":\n    def __init__", "(Fee):\n    def __init__");
    for (arg, prefix, constructed) in [
        ("self", "", true),
        ("self, BulkRebate", "", false),
        ("self", "lambda: ", false),
    ] {
        let source = format!(
            "class Fee:\n    def family({arg}):\n        return {prefix}BulkRebate(3)\n\n{classes}"
        );
        let page = first_page("billing.py", &source, "LateFee EarlyDiscount");
        once(
            &page,
            &["BulkRebate(3)", "self.rate = rate", "return n // 3"],
        );
        assert_eq!(page.contains("return n - 16"), constructed, "{page}");
    }
}

#[test]
fn folding_a_docstring_cannot_hide_a_decision_on_the_same_line() {
    let source = FEES.replace("self.cutoff = cutoff", r#""set"; self.cutoff = cutoff"#);
    let page = first_page("billing.py", &source, "LateFee EarlyDiscount");
    once(&page, &["self.cutoff = cutoff", "return n // 3"]);
}

#[test]
fn a_small_common_callee_must_be_called_by_both_operations() {
    for (arg, factor, shared, local) in [
        ("rounding(n)", "rounding(n)", true, false),
        ("n", "rounding(n)", false, true),
        ("n", "n", false, false),
    ] {
        let pair = PAIR
            .replace(
                "return normalizeBy(n)",
                &format!("return normalizeBy({arg})"),
            )
            .replace("return n * 17", &format!("return {factor} * 17"));
        let source = billing(&pair) + "\nfunc rounding(n int) int {\n    return n & 31\n}\n";
        let page = first_page("billing.go", &source, "By normalizeBy");
        once(&page, &["func By(n int)", "func normalizeBy(n int)"]);
        // Only shared callees are ranked. A visible call from just one
        // operation can still explain its output in the local supplement.
        let (ranked, extra) = page
            .split_once("Supporting context · local dependencies")
            .unwrap_or((&page, ""));
        assert_eq!(
            ranked.matches("return n & 31").count(),
            usize::from(shared),
            "{page}"
        );
        assert_eq!(
            extra.matches("return n & 31").count(),
            usize::from(local),
            "{page}"
        );
    }
}

#[test]
fn a_named_fee_calculation_keeps_the_guard_in_its_default_case() {
    let mut source = String::from(
        "package ledger

type FeeRules struct {
    rate int
}

func feeApplies(r *FeeRules, amount int) bool {
    if r.rate < 1 {
        return false
    }
    return amount > r.rate
}

func calculateFee(balance int) int {
",
    );
    // Enough tiers to outline the related definition even on a roomy page.
    for tier in 0..20 {
        source.push_str(&format!(
            "    if balance == {tier} {{\n        return {}\n    }}\n",
            tier * 113
        ));
    }
    source.push_str(
        "    switch balance {
    case -1:
        return 0
    default:
        if balance < -10 {
            return -713
        }
    }
    return -1
}
",
    );
    let page = first_page("fees.go", &source, "FeeRules feeApplies calculateFee");
    once(
        &page,
        &[
            "func feeApplies(",
            "func calculateFee(",
            "if balance == 19 {",
            "if balance < -10 {",
            "return -713",
            "return -1",
        ],
    );
}
