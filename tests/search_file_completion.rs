//! Agent session outlines should close small gaps without expanding unrelated source.
use std::{fs, path::Path, process::Command};

const LIMITS: &str = "DEFAULT_LIMIT = 60
RETRY_LIMIT = 3

def timeout_for(payload):
    if not payload:
        return 0
    return min(DEFAULT_LIMIT, len(payload) * 2)

def retry_after(payload, attempt):
    if attempt > RETRY_LIMIT:
        return None
    return timeout_for(payload) * attempt

DEFAULT_LIMIT = 10
";
const RETRY_QUERY: &str = "retry_after timeout_for DEFAULT_LIMIT";

const PLAN: &str = "const premiumRate = 4;
const standardRate = 2;

function quoteParcel(weight, express) {
    return weight * (express ? premiumRate : standardRate);
}

function finalPrice(weight, express, voucher) {
    const raw = quoteParcel(weight, express);
    return Math.max(0, raw - voucher);
}

const quote = (weight, voucher) => finalPrice(weight, false, voucher);
module.exports = { quote, quoteParcel };
";
const DISPATCH_QUERY: &str =
    "When I call quote, does quoteParcel use the premiumRate or standardRate?";

fn fixture(file: &str, source: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(file), source).unwrap();
    dir
}

fn page(dir: &Path, query: &str) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir)
        .env("HOME", dir)
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args([
            "search",
            query,
            ".",
            "--session",
            "completion",
            "--format",
            "outline",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

// Match the actual numbered source, excluding optional reads and query text.
fn occurrences(output: &str, source: &str, line: usize) -> usize {
    let body = source.lines().nth(line - 1).unwrap().trim();
    output
        .lines()
        .filter(|row| {
            row.trim_start()
                .split_once(char::is_whitespace)
                .is_some_and(|(num, text)| {
                    num.parse::<usize>().ok() == Some(line) && text.trim() == body
                })
        })
        .count()
}

#[test]
fn retry_after_shows_both_bindings_on_the_first_page_only() {
    let dir = fixture("limits.py", LIMITS);
    let first = page(dir.path(), RETRY_QUERY);
    let second = page(dir.path(), RETRY_QUERY);
    // The last binding changes the timeout used at call time.
    for line in [1, 2, 7, 12, 14] {
        assert_eq!(occurrences(&first, LIMITS, line), 1, "line {line}\n{first}");
        assert_eq!(
            occurrences(&second, LIMITS, line),
            0,
            "repeated line {line}\n{second}"
        );
    }
}

#[test]
fn dispatch_shows_the_forwarded_flag_without_a_redundant_extract_hint() {
    let dir = fixture("plan.js", PLAN);
    let first = page(dir.path(), DISPATCH_QUERY);
    let second = page(dir.path(), DISPATCH_QUERY);
    // The wrapper fixes express=false. Only finalPrice shows how it reaches quoteParcel.
    for line in [1, 2, 5, 9, 13] {
        assert_eq!(occurrences(&first, PLAN, line), 1, "line {line}\n{first}");
        assert_eq!(
            occurrences(&second, PLAN, line),
            0,
            "repeated line {line}\n{second}"
        );
    }
    assert!(!first.contains("plan.js:8-11"), "{first}");
}

#[test]
fn completion_skips_unrelated_trailing_functions() {
    let source = format!(
        "{LIMITS}\ndef flush_journal(stream):\n    stream.write('debug-byte')\n    return 42\n"
    );
    let dir = fixture("limits.py", &source);
    let first = page(dir.path(), RETRY_QUERY);
    assert_eq!(occurrences(&first, LIMITS, 12), 1, "{first}");
    assert!(
        !first.contains("flush_journal") && !first.contains("debug-byte"),
        "{first}"
    );
}

#[test]
fn completion_skips_unrelated_module_data() {
    let source =
        format!("{LIMITS}\nDISPLAY_THEMES = {{\n    'sky': 'blue',\n    'night': 'navy',\n}}\n");
    let dir = fixture("limits.py", &source);
    let first = page(dir.path(), RETRY_QUERY);
    assert_eq!(occurrences(&first, LIMITS, 14), 1, "{first}");
    assert!(
        !first.contains("DISPLAY_THEMES") && !first.contains("navy"),
        "{first}"
    );
}

#[test]
fn call_in_a_comment_does_not_pull_in_the_function() {
    let mut source = LIMITS.replace(" * attempt", " * attempt  # flush_journal(stream)");
    source.push_str("\ndef flush_journal(stream):\n    stream.write('debug-byte')\n");
    let dir = fixture("limits.py", &source);
    let first = page(dir.path(), RETRY_QUERY);
    assert_eq!(occurrences(&first, &source, 12), 1, "{first}");
    assert!(
        !first.contains("def flush_journal") && !first.contains("debug-byte"),
        "{first}"
    );
}

#[test]
fn parameter_shadowing_excludes_module_values_from_the_first_page() {
    let source = LIMITS.replace(
        "timeout_for(payload):",
        "timeout_for(payload, DEFAULT_LIMIT=12):",
    );
    let dir = fixture("limits.py", &source);
    let first = page(dir.path(), RETRY_QUERY);
    assert_eq!(occurrences(&first, &source, 4), 1, "{first}");
    for line in [1, 14] {
        assert_eq!(occurrences(&first, &source, line), 0, "{first}");
    }
}

#[test]
fn completion_leaves_other_matching_definitions_available_for_continuation() {
    let source =
        format!("{LIMITS}\ndef legacy_method(payload):\n    return DEFAULT_LIMIT * len(payload)\n");
    let dir = fixture("limits.py", &source);
    let first = page(dir.path(), RETRY_QUERY);
    let second = page(dir.path(), RETRY_QUERY);
    assert_eq!(occurrences(&first, &source, 14), 1, "{first}");
    assert_eq!(occurrences(&first, &source, 17), 0, "{first}");
    assert_eq!(occurrences(&second, &source, 14), 0, "{second}");
    assert_eq!(occurrences(&second, &source, 17), 1, "{second}");
}

#[test]
fn question_word_does_not_select_an_unrelated_method() {
    // "use" in the question is a verb. No visible expression references Unrelated.use.
    let source = format!("{PLAN}\nclass Unrelated {{\n  use(message) {{\n    return logger.write('irrelevant', message);\n  }}\n}}\n");
    let dir = fixture("plan.js", &source);
    let first = page(dir.path(), DISPATCH_QUERY);
    assert_eq!(occurrences(&first, PLAN, 9), 1, "{first}");
    assert!(!first.contains("irrelevant"), "{first}");
}

#[test]
fn completion_does_not_leak_a_test_sharing_an_export_line() {
    let source = format!(
        "{} test('hidden test fixture', () => quoteParcel(0, true));\n",
        PLAN.trim_end()
    );
    let dir = fixture("plan.js", &source);
    let first = page(dir.path(), DISPATCH_QUERY);
    assert_eq!(occurrences(&first, PLAN, 5), 1, "{first}");
    assert!(!first.contains("hidden test fixture"), "{first}");
}

#[test]
fn completion_keeps_large_forwarding_functions_compact() {
    let adjustments: String = (1..=64).map(|n| format!("    amount += {n};\n")).collect();
    let source = PLAN.replace(
        "    return Math.max(0, raw - voucher);",
        &format!("    let amount = raw;\n{adjustments}    return Math.max(0, amount - voucher);"),
    );
    let dir = fixture("plan.js", &source);
    let first = page(dir.path(), DISPATCH_QUERY);
    assert_eq!(occurrences(&first, PLAN, 5), 1, "{first}");
    assert!(first.matches("amount +=").count() < 8, "{first}");
}

#[test]
fn a_second_statement_on_the_same_row_stays_private() {
    let source = LIMITS.replace(
        "DEFAULT_LIMIT = 10",
        "DEFAULT_LIMIT = 10; unrelated = 'side channel'",
    );
    let dir = fixture("limits.py", &source);
    let first = page(dir.path(), RETRY_QUERY);
    assert_eq!(occurrences(&first, &source, 12), 1, "{first}");
    assert!(!first.contains("side channel"), "{first}");
    assert_eq!(occurrences(&first, LIMITS, 1), 0, "obsolete value\n{first}");
}

#[test]
fn a_computed_final_binding_does_not_leave_an_obsolete_value_alone() {
    let source = LIMITS.replace("DEFAULT_LIMIT = 10", "DEFAULT_LIMIT = int('10')");
    let dir = fixture("limits.py", &source);
    let first = page(dir.path(), RETRY_QUERY);
    for line in [1, 14] {
        assert_eq!(occurrences(&first, &source, line), 1, "{first}");
    }
}

#[test]
fn unrelated_receivers_comments_and_strings_are_not_declaration_references() {
    let src = r#"def update_record(row):
    # Never use purge_record or reconcile_data on this path.
    note = "reset_balance"
    return row.save(), note

def purge_record():
    return "unexpected purge"

def reconcile_data():
    return "unexpected reconciliation"

def reset_balance():
    return "unexpected reset"

class Ledger:
    def save(self):
        return "unexpected owner"
"#;
    let dir = fixture("records.py", src);
    let result = page(dir.path(), "how does update_record work?");
    assert!(result.contains("return row.save(), note"), "{result}");
    assert!(!result.contains("unexpected"), "{result}");
}

#[test]
fn local_assignment_excludes_same_named_module_declaration() {
    let src="def apply_coupon(order):\n    discount = order.discount\n    return order.price - discount\n\ndiscount = 40\n";
    let dir = fixture("cart.py", src);
    let result = page(dir.path(), "how does apply_coupon work?");
    assert!(result.contains("discount = order.discount"), "{result}");
    assert!(!result.contains("discount = 40"), "{result}");
}

#[test]
fn declaration_read_keeps_small_values_with_oversized_neighbors() {
    let payload = (0..800).map(|i| format!("p{i} ")).collect::<String>();
    let src=format!("def calculate_rate(hours):\n    return hours * hourly_rate, payload\n\nhourly_rate = 10\npayload = \"{payload}\"\n");
    let dir = fixture("schedule.py", &src);
    let result = page(dir.path(), "how does calculate_rate work?");
    assert_eq!(occurrences(&result, &src, 4), 1, "{result}");
    assert!(!result.contains("p795"), "{result}");
}

#[test]
fn declaration_read_recovers_a_module_value_without_duplicate_coordinates() {
    let src = "def calculate_rate(hours):\n    return hours * hourly_rate\n\nhourly_rate = 10\n";
    let dir = fixture("schedule.py", src);
    let result = page(dir.path(), "how does calculate_rate work?");
    for i in [1, 2, 4] {
        assert_eq!(occurrences(&result, src, i), 1, "{result}");
    }
}

#[test]
fn supplemental_value_must_not_hide_a_rebinding() {
    for update in [
        "vat_rate /= 100",
        "if settings.is_exempt:\n    vat_rate = 0.0",
        "from config import vat_rate",
        "vat_rate, _ = load_regional_settings()",
    ] {
        let source = format!("def calculate_total(items):\n    return sum(x.price for x in items) * (1 + vat_rate)\n\nvat_rate = 15\n{update}\n");
        let dir = fixture("billing.py", &source);
        let result = page(dir.path(), "how does calculate_total work?");
        assert_eq!(occurrences(&result, &source, 2), 1, "{result}");
        assert_eq!(occurrences(&result, &source, 4), 0, "{update}\n{result}");
    }
}

#[test]
fn supplemental_method_does_not_override_an_instance_assignment() {
    let source = "class Invoice:
    def __init__(self, policy):
        self.tax_rate = policy.tax_rate

    def calculate_total(self, items):
        return sum(x.price for x in items) * (1 + self.tax_rate())

    def tax_rate(self):
        return 0.15
";
    let dir = fixture("billing.py", source);
    let result = page(dir.path(), "how does Invoice.calculate_total work?");
    assert_eq!(occurrences(&result, source, 6), 1, "{result}");
    assert_eq!(occurrences(&result, source, 9), 0, "{result}");
}

#[test]
fn supplemental_bindings_do_not_expand_a_multi_name_declaration() {
    for (file, source) in [
        (
            "billing.go",
            "package billing
func CalculateTotal(price float64) float64 {
    return price * (1 + vatRate)
}
const (
    vatRate = 0.15
    unrelatedSetting = \"unused\"
)
",
        ),
        (
            "billing.js",
            "function CalculateTotal(price) {
    return price * (1 + vatRate);
}
const vatRate = 0.15,
      unrelatedSetting = 'unused';
",
        ),
    ] {
        let dir = fixture(file, source);
        let result = page(dir.path(), "how does CalculateTotal work?");
        assert!(result.contains("return price"), "{result}");
        assert!(!result.contains("unrelatedSetting"), "{result}");
    }
}
