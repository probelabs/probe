//! Exercise the numbered source shown on the first outline page. Optional
//! reads can name a candidate even when its body isn't on the page.
use std::{fs, process::Command};

fn outline(files: &[(&str, &str)], query: &str, flags: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (name, source) in files {
        fs::write(dir.path().join(name), source).unwrap();
    }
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
        .args(flags)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

// Several consumers compete for space when the query also names closeBooks.
const GROUP: &str = "settleMonth outstanding closeBooks";
const BATCH: &str = "function closeBooks(invoice) {
  return settleMonth(invoice) === 'clear' && outstanding(invoice) <= 0;
}

function overdue(invoice) { return outstanding(invoice) > 0; }
function refundable(invoice) { return outstanding(invoice) < 0; }
function paid(invoice) { return outstanding(invoice) === 0; }
";

const BALANCE: &str = "let due = outstanding(invoice);";

fn ledger(query: &str, setup: &str, condition: &str, flags: &[&str]) -> String {
    ledger_with_entry(
        "  return calculateFees(invoice, 30);",
        query,
        setup,
        condition,
        flags,
    )
}

fn ledger_with_entry(
    entry: &str,
    query: &str,
    setup: &str,
    condition: &str,
    flags: &[&str],
) -> String {
    let mut source = format!(
        "function settleMonth(invoice) {{
{entry}
}}

function calculateFees(invoice, term) {{
"
    );
    for i in 0..32 {
        source.push_str(&format!("  audit.record(invoice.lines[{i}]);\n"));
    }
    source.push_str(&format!("  {setup}\n  if ({condition}) {{\n"));
    source.push_str(
        "    reserve(due);
    notify(invoice, term);
    return 'hold';
  }
",
    );
    for i in 0..32 {
        source.push_str(&format!("  audit.accept(invoice.lines[{i}]);\n"));
    }
    source.push_str(
        "  return 'clear';
}

function outstanding(invoice) {
  return invoice.total - invoice.credit;
}
",
    );
    outline(&[("batch.js", BATCH), ("ledger.js", &source)], query, flags)
}

#[test]
fn compact_intermediate_keeps_the_call_and_the_branch_using_its_result() {
    // The pair already has a direct caller excerpt. Adding closeBooks
    // must still show the same decision exactly once.
    for query in ["settleMonth outstanding", GROUP] {
        let page = ledger(query, BALANCE, "due > 0", &[]);
        for row in [
            "return calculateFees(invoice, 30);",
            "function calculateFees(invoice, term)",
            "let due = outstanding(invoice);",
            "if (due > 0)",
            "reserve(due);",
            "notify(invoice, term);",
            "return 'hold';",
            "return invoice.total - invoice.credit;",
        ] {
            assert_eq!(
                page.matches(row).count(),
                1,
                "expected {row} once in {page}"
            );
        }
        assert!(!page.contains("audit.record(invoice.lines[12])"), "{page}");
        assert!(!page.contains("audit.accept(invoice.lines[12])"), "{page}");
    }
}

#[test]
fn a_reassigned_result_or_unrelated_condition_leaves_the_branch_compact() {
    for page in [
        ledger(
            GROUP,
            &format!("{BALANCE}\n  due = invoice.minimum;"),
            "due > 0",
            &[],
        ),
        ledger(GROUP, BALANCE, "invoice.locked", &[]),
    ] {
        assert!(page.contains(BALANCE), "{page}");
        assert!(!page.contains("reserve(due);"), "{page}");
    }
}

#[test]
fn a_call_inside_a_callback_does_not_connect_the_outer_operations() {
    let page = ledger(
        GROUP,
        "schedule(() => outstanding(invoice));\n  let due = invoice.minimum;",
        "due > 0",
        &[],
    );
    assert!(
        page.contains("return calculateFees(invoice, 30);"),
        "{page}"
    );
    assert!(
        page.contains("return invoice.total - invoice.credit;"),
        "{page}"
    );
    assert!(
        !page.contains("schedule(() => outstanding(invoice))"),
        "{page}"
    );
}

#[test]
fn requested_operations_take_priority_when_the_intermediate_exceeds_the_budget() {
    for flags in [["--max-results", "3"], ["--max-tokens", "84"]] {
        let page = ledger(GROUP, BALANCE, "due > 0", &flags);
        for name in ["settleMonth", "outstanding", "closeBooks"] {
            assert!(page.contains(&format!("function {name}(")), "{page}");
        }
        assert!(!page.contains("function calculateFees("), "{page}");
    }
}

fn rust_page(local: &str) -> String {
    let root = format!(
        "mod legacy;
mod ledger;
use ledger::Ledger;
fn settle_month(ledger: &Ledger, cents: i32) -> i32 {{
    {local}let amount = Ledger::normalize(cents);
    ledger.charge(amount)
}}
"
    );
    let ledger = "pub struct Ledger;
impl Ledger {
    pub fn normalize(cents: i32) -> i32 {
        cents.max(0)
    }

    pub fn charge(&self, cents: i32) -> i32 {
        cents + 10
    }
}
";
    let legacy = "pub struct Legacy;
impl Legacy {
    pub fn normalize(cents: i32) -> i32 {
        cents / 100
    }
}
";
    outline(
        &[
            ("lib.rs", &root),
            ("ledger.rs", ledger),
            ("legacy.rs", legacy),
        ],
        "settle_month normalize charge",
        &[],
    )
}

#[test]
fn a_scoped_call_only_expands_the_method_on_the_imported_type() {
    let page = rust_page("");
    assert!(
        page.contains("let amount = Ledger::normalize(cents);"),
        "{page}"
    );
    assert!(page.contains("Related definition"), "{page}");
    assert_eq!(page.matches("cents.max(0)").count(), 1, "{page}");
    assert!(!page.contains("cents / 100"), "{page}");
    assert!(!page.contains("Ledger.normalize ·"), "{page}");
}

#[test]
fn a_local_alias_shadows_the_file_level_import() {
    let page = rust_page("use crate::legacy::Legacy as Ledger;\n    ");
    assert!(
        page.contains("let amount = Ledger::normalize(cents);"),
        "{page}"
    );
    assert!(!page.contains("cents.max(0)"), "{page}");
}

// Keep parse_payload outside the neighboring lines of the requested header.
// Its body should only be added when the call can refer to this Reader.
const DECODER: &str = "pub struct Reader;
impl Reader {
    pub fn parse_header(buf: &[u8]) -> usize {
        buf.len()
    }

    pub fn reset() {}
    pub fn close() {}
    pub fn parse_payload(root: usize) -> usize {
        root + 37
    }
}
";

const IMPLEMENTATION: &str = "pub type Reader = Actual;
pub struct Actual;
impl Actual {
    pub fn parse_header(buf: &[u8]) -> usize { buf.len() }
    pub fn parse_payload(root: usize) -> usize { root + 1000 }
}
";

const OPEN_PACKET: &str = "pub fn open_packet(buf: &[u8]) -> usize {
    let root = Reader::parse_header(buf);
    Reader::parse_payload(root)
}
";

fn packet_page(files: &[(&str, &str)]) -> String {
    let mut files = files.to_vec();
    files.push(("decoder.rs", DECODER));
    let page = outline(&files, "open_packet parse_header", &[]);
    assert!(
        page.contains("let root = Reader::parse_header(buf);"),
        "{page}"
    );
    assert!(page.contains("Reader::parse_payload(root)"), "{page}");
    page
}

#[test]
fn a_macro_can_shadow_the_imported_type_inside_the_caller() {
    let root = "mod decoder;
use decoder::Reader;
macro_rules! local_reader {
    () => {
        struct Reader;
        impl Reader {
            fn parse_header(buf: &[u8]) -> usize { buf.len() }
            fn parse_payload(root: usize) -> usize { root + 1000 }
        }
    }
}
pub fn open_packet(buf: &[u8]) -> usize {
    local_reader!();
    let root = Reader::parse_header(buf);
    Reader::parse_payload(root)
}
";
    let page = packet_page(&[("lib.rs", root)]);
    assert!(page.contains("local_reader!();"), "{page}");
    assert!(!page.contains("root + 37"), "{page}");
}

#[test]
fn a_crate_root_path_override_displaces_the_conventional_module_file() {
    let caller = format!("use crate::decoder::Reader;\n\n{OPEN_PACKET}");
    let search = |root: &str| {
        packet_page(&[
            ("lib.rs", root),
            ("caller.rs", &caller),
            ("implementation.inc", IMPLEMENTATION),
        ])
    };
    let direct = search("pub mod caller;\nmod decoder;\n");
    assert!(direct.contains("root + 37"), "{direct}");
    let redirected = search("pub mod caller;\n#[path = \"implementation.inc\"]\nmod decoder;\n");
    assert!(!redirected.contains("root + 37"), "{redirected}");
}

#[test]
fn a_disabled_reexport_does_not_establish_the_associated_function_owner() {
    let root =
        format!("mod decoder;\nmod actual;\nmod facade;\nuse facade::Reader;\n{OPEN_PACKET}");
    let facade = "#[cfg(any())]
pub use crate::decoder::Reader;
#[cfg(not(any()))]
pub use crate::actual::*;
";
    let page = packet_page(&[
        ("lib.rs", &root),
        ("facade.rs", facade),
        ("actual.rs", "include!(\"implementation.inc\");\n"),
        ("implementation.inc", IMPLEMENTATION),
    ]);
    assert!(!page.contains("root + 37"), "{page}");
}

fn routed(trailer: &str, leaf: &str) -> String {
    let padding = "    _ = 42\n".repeat(60);
    let source = format!(
        "def price_order(cost):
    fee = adjust_fees(cost)
{padding}    if fee > 15:
        return fee * 2
    return 0

def adjust_fees(cost):
    subtotal = lookup_total(cost)
{padding}    assert subtotal >= 0
    if subtotal < 10:
        return subtotal + 5
    return -1

def lookup_total(cost):
    net = raw_price(cost)
{padding}    if net > 7:
        return net - 6
    return 12

def raw_price(cost):
{leaf}
    return cost * 2

{trailer}
"
    );
    outline(&[("shop.py", &source)], "price_order raw_price", &[])
}

#[test]
fn a_helper_with_no_query_terms_connects_the_visible_entry_and_leaf() {
    let page = routed("", "");
    for part in [
        "subtotal = lookup_total(cost)",
        "assert subtotal >= 0",
        "return subtotal + 5",
        "return net - 6",
    ] {
        assert!(page.contains(part), "{page}");
    }
    assert!(page.matches("_ = 42").count() < 10, "{page}");
}

#[test]
fn an_uncertain_python_target_does_not_authorize_a_path() {
    for trailer in [
        "from overrides import *",
        "class adjust_fees: pass",
        "if debug:\n    adjust_fees = alternate",
    ] {
        let page = routed(trailer, "");
        assert!(!page.contains("return subtotal + 5"), "{page}");
    }
}

#[test]
fn another_caller_can_also_be_reached_through_the_leaf() {
    let source = "def price_order(cost):
    value = adjust_fees(cost)
    if value > 15:
        return value * 2
    return 0

def adjust_fees(cost):
    subtotal = raw_price(cost)
    if subtotal < 10:
        return subtotal + 5
    return -1

def refund_order(cost):
    total = raw_price(cost)
    if total > 7:
        return total - 6
    return 12

def raw_price(cost):
    if cost < 0:
        return refund_order(-cost)
    return cost * 2
";
    let page = outline(&[("shop.py", source)], "price_order raw_price", &[]);
    assert!(page.contains("return total - 6"), "{page}");
}

#[test]
fn an_already_visible_call_does_not_pull_in_another_route_to_the_same_endpoint() {
    let page = ledger_with_entry(
        "  if (outstanding(invoice) > 0) return 'clear';\n  return calculateFees(invoice, 30);",
        GROUP,
        BALANCE,
        "due > 0",
        &[],
    );
    assert!(page.contains("if (outstanding(invoice) > 0)"), "{page}");
    assert!(
        page.contains("return invoice.total - invoice.credit;"),
        "{page}"
    );
    assert!(!page.contains("reserve(due);"), "{page}");
}
