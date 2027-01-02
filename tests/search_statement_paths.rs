//! Multiple requested functions can share a lexical result. Check the numbered
//! source rows an agent receives, independently of suggested follow-up reads.
use std::{fs, process::Command};

fn outline(file: &str, source: &str, query: &str) -> String {
    copies(file, source, query, 1)
}

fn copies(file: &str, source: &str, query: &str, count: usize) -> String {
    let dir = tempfile::tempdir().unwrap();
    for i in 1..count {
        fs::write(dir.path().join(format!("{i}-{file}")), source).unwrap();
    }
    fs::write(dir.path().join(file), source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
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

fn assert_shown(page: &str, source: &str, text: &str) {
    let number = source.lines().position(|s| s.trim() == text).unwrap() + 1;
    let hits = page
        .lines()
        .filter(|line| {
            line.trim_start()
                .split_once(char::is_whitespace)
                .is_some_and(|(n, body)| {
                    n.parse::<usize>().ok() == Some(number) && body.trim() == text
                })
        })
        .count();
    assert_eq!(hits, 1, "expected line {number} once in {page}");
}

const ORDERS: &str = r#"/** Quote an item after a bulk discount. */
function quote(item, units) {
    if (units <= 0) {
        throw new Error("positive units required");
    }
    const base = item.price * units;
    if (units >= 10) {
        return base * 0.90;
    }
    return base;
}

/** Tax in cents. */
function tax(amount, exempt) {
    if (exempt) {
        return 0;
    }
    return Math.round(amount * 0.06);
}

/** Total after coupons. */
function total(items, coupons) {
    let amount = 0;
    for (const entry of items) {
        amount += entry.price * entry.units;
    }
    if (amount === 0) {
        return 0;
    }
    let credit = 0;
    for (const voucher of coupons) {
        credit += voucher.value;
    }
    const net = amount - credit;
    if (net < 0) {
        return 0;
    }
    return Math.ceil(net);
}
"#;

#[test]
fn requested_javascript_calculation_keeps_its_guard_and_return() {
    let page = outline("orders.js", ORDERS, "quote tax total");
    for line in [
        "return base * 0.90;",
        "return Math.round(amount * 0.06);",
        "credit += voucher.value;",
        "const net = amount - credit;",
        "if (net < 0) {",
        "return Math.ceil(net);",
    ] {
        assert_shown(&page, ORDERS, line);
    }
}

#[test]
fn adjacent_long_helper_stays_compact() {
    let mut source = ORDERS.to_owned();
    source.push_str(
        r#"
function report(items) {
    const received = items.map(item => quote(item, item.units));
    let checksum = 0;
"#,
    );
    for i in 0..60 {
        source.push_str(&format!("    checksum ^= received[{i}] || 0;\n"));
    }
    source.push_str("    return checksum;\n}\n");
    let page = outline("orders.js", &source, "quote tax total");
    assert_shown(
        &page,
        &source,
        "const received = items.map(item => quote(item, item.units));",
    );
    assert!(!page.contains("checksum ^= received[30]"), "{page}");
}

#[test]
fn requested_go_method_keeps_the_limit_and_state_change() {
    let source = r#"package account

type Wallet struct {
    amount int
    reserve int
    locked bool
}

func (w *Wallet) Debit(cents int) bool {
    if w.locked || cents <= 0 || cents > w.amount {
        return false
    }
    w.amount -= cents
    return true
}

func (w *Wallet) Credit(cents int) {
    if cents > 0 {
        w.amount += cents
    }
}

func (w *Wallet) Freeze() int {
    if w.locked {
        return 0
    }
    pending := w.amount
    if pending < 0 {
        pending = 0
    }
    remaining := 1000 - w.reserve
    if pending > remaining {
        pending = remaining
    }
    w.reserve, w.amount, w.locked = w.reserve + pending, w.amount - pending, true
    return w.reserve
}
"#;
    let page = outline("wallet.go", source, "Debit Credit Freeze");
    for line in [
        "w.amount -= cents",
        "w.amount += cents",
        "remaining := 1000 - w.reserve",
        "if pending > remaining {",
        "pending = remaining",
        "w.reserve, w.amount, w.locked = w.reserve + pending, w.amount - pending, true",
        "return w.reserve",
    ] {
        assert_shown(&page, source, line);
    }
}

#[test]
fn repeated_files_do_not_each_earn_the_same_function_body() {
    let page = copies("orders.js", ORDERS, "quote tax total", 12);
    assert!(page.matches("orders.js").count() > 1);
    assert_shown(&page, ORDERS, "return Math.ceil(net);");
}
