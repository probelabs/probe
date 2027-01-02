//! The same operation name can represent distinct requested definitions.
//! Check the numbered evidence on page one, including its source file.
use std::{fs, path::Path, process::Command};

fn page_one(query: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    for owner in ["Premium", "Savings", "Current", "Mortgage", "Equity"] {
        let (invalid, debit) = if owner == "Savings" {
            ("value < 10", "value + 2")
        } else {
            ("value <= 0", "value")
        };
        let code = format!(
            "class {owner}:
    def deposit(self, value):
        if {invalid}:
            return False
        self.balance += value
        return True

    def reset(self):
        self.balance = 0
        self.history.clear()

    def withdraw(self, value):
        if self.balance < value:
            return False
        self.balance -= {debit}
        return True
"
        );
        fs::write(dir.path().join(format!("{owner}.py")), code).unwrap();
    }

    search(dir.path(), query)
}

fn search(dir: &Path, query: &str) -> String {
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
            "first",
            "--format",
            "outline",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn shows(page: &str, file: &str, line: usize, body: &str) -> bool {
    let mut selected = false;
    page.lines().any(|row| {
        if let Some(path) = row.strip_prefix("File: ") {
            selected = Path::new(path.trim()).ends_with(file);
        }
        selected
            && row
                .trim_start()
                .split_once(char::is_whitespace)
                .is_some_and(|(num, text)| {
                    num.parse::<usize>().ok() == Some(line) && text.trim() == body
                })
    })
}

#[test]
fn shared_operations_show_both_owners_implementations() {
    let page = page_one("How do Savings and Premium implement deposit and withdraw?");
    for (file, n, statement) in [
        ("Savings.py", 3, "if value < 10:"),
        ("Savings.py", 15, "self.balance -= value + 2"),
        ("Premium.py", 3, "if value <= 0:"),
        ("Premium.py", 15, "self.balance -= value"),
    ] {
        assert!(
            shows(&page, file, n, statement),
            "missing {file}:{n}\n{page}"
        );
    }
    for other in ["Current.py", "Mortgage.py", "Equity.py"] {
        assert!(!page.contains(other), "unrequested owner {other}\n{page}");
    }
}

#[test]
fn separately_paired_operations_do_not_cross_owners() {
    let page = page_one("How do Savings deposit and Premium withdraw compare?");
    assert!(shows(&page, "Savings.py", 3, "if value < 10:"), "{page}");
    assert!(
        shows(&page, "Premium.py", 15, "self.balance -= value"),
        "{page}"
    );
    assert!(!shows(&page, "Premium.py", 3, "if value <= 0:"), "{page}");
    assert!(
        !shows(&page, "Savings.py", 15, "self.balance -= value + 2"),
        "{page}"
    );
}

#[test]
fn comparing_methods_preserves_the_fee_decision() {
    let dir = tempfile::tempdir().unwrap();
    let body = "def calculate_fee(cents):
    if cents >= 100:
        return 1
    return 3

class Savings:
    def debit(self, cents):
        if self.active:
            self.balance -= cents + calculate_fee(cents)
        return self.balance

class Premium:
    def debit(self, cents):
        self.balance -= cents
        return self.balance
";
    fs::write(dir.path().join("account.py"), body).unwrap();
    let page = search(
        dir.path(),
        "How do Savings and Premium debit values under 100 cents?",
    );
    for (n, statement) in [
        (9, "self.balance -= cents + calculate_fee(cents)"),
        (14, "self.balance -= cents"),
        (2, "if cents >= 100:"),
        (4, "return 3"),
    ] {
        assert!(
            shows(&page, "account.py", n, statement),
            "missing line {n}\n{page}"
        );
    }
}

#[test]
fn a_named_parameter_does_not_request_an_unrelated_function() {
    let dir = tempfile::tempdir().unwrap();
    let body = "def compute_rate(cost, scale):
    if scale == 0:
        return cost
    return cost / scale

def scale(value):
    if value == 0:
        return 5
    return value
";
    fs::write(dir.path().join("rate.py"), body).unwrap();
    let page = search(dir.path(), "How does compute_rate handle a zero scale?");
    assert!(shows(&page, "rate.py", 2, "if scale == 0:"), "{page}");
    assert!(shows(&page, "rate.py", 3, "return cost"), "{page}");
    assert!(!shows(&page, "rate.py", 8, "return 5"), "{page}");
}

#[test]
fn comparisons_include_the_values_read_by_each_method() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("pricing.py"),
        r#"DEFAULT_FEE = 3
TRIAL_FEE = 1
UNUSED_FEE = 7

class Savings:
    def debit(self, cents):
        if self.active:
            self.balance -= cents + DEFAULT_FEE
        return self.balance

class Premium:
    def debit(self, cents):
        self.balance -= cents + TRIAL_FEE
        return self.balance
"#,
    )
    .unwrap();
    let page = search(
        dir.path(),
        "How do Savings and Premium debit values and how much are the fees?",
    );
    assert!(shows(&page, "pricing.py", 1, "DEFAULT_FEE = 3"), "{page}");
    assert!(shows(&page, "pricing.py", 2, "TRIAL_FEE = 1"), "{page}");
    assert!(!page.contains("UNUSED_FEE"), "{page}");
}
