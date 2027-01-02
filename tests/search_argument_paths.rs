//! Swap only the consumer names. The correct helper bodies and the call site
//! for the shared transform must follow the argument to send_batch.
use std::{fs, process::Command};

fn outline(files: &[(&str, &str)], budget: usize) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (name, source) in files {
        fs::write(dir.path().join(name), source).unwrap();
    }
    let result = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args([
            "search",
            "prepare_batch send_batch",
            ".",
            "--session",
            "trial",
            "--format",
            "outline",
            "--max-tokens",
            &budget.to_string(),
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let page = String::from_utf8(result.stdout).unwrap();
    let tokens: usize = page
        .lines()
        .find_map(|l| l.strip_prefix("Total tokens returned: "))
        .unwrap_or_else(|| panic!("{page}"))
        .parse()
        .unwrap();
    assert!(tokens <= budget, "{page}");
    page.split("Optional reads").next().unwrap().to_owned()
}

const PY_CALLER: &str = r#"from orders import load_refunds, load_sales, flatten, enable_refunds, enable_sales, send_batch, sample

def prepare_batch(db):
    returns = flatten(load_refunds(db))
    receipts = flatten(load_sales(db))
    if enable_refunds(returns):
        sample(returns)
    if enable_sales(receipts):
        send_batch(receipts)
"#;

const PY_ORDERS: &str = r#"def load_sales(db):
    return db["charges"]

def load_refunds(db):
    return db["credits"]

def flatten(items):
    return sorted(items)

def enable_sales(items):
    return len(items) >= 12

def enable_refunds(items):
    return len(items) >= 35

def send_batch(items):
    print("delivery", items)

def sample(items):
    print("audit", items)
"#;

const GO_CALLER: &str = r#"package orders

func prepare_batch(db map[string]int) {
    refunded := load_refunds(db)
    returns := flatten(refunded)
    sold := load_sales(db)
    total := flatten(sold)
    receipts := total
    if enable_refunds(returns) {
        sample(returns)
    }
    if enable_sales(receipts) {
        send_batch(receipts)
    }
}
"#;

const GO_ORDERS: &str = r#"package orders

func load_sales(db map[string]int) int {
    return db["charges"]
}

func load_refunds(db map[string]int) int {
    return db["credits"]
}

func flatten(items int) int {
    return items * 100
}

func enable_sales(items int) bool {
    return items >= 12
}

func enable_refunds(items int) bool {
    return items >= 35
}

func send_batch(items int) {
    println("delivery", items)
}

func sample(items int) {
    println("audit", items)
}
"#;

fn assert_transform_site(page: &str, source: &str, location: &str, index: usize) {
    let (row, _) = source
        .lines()
        .enumerate()
        .filter(|(_, line)| line.contains("= flatten("))
        .nth(index)
        .unwrap();
    let line = row + 1;
    let site = format!("called from {location}{line}");
    let cited = page.lines().zip(page.lines().skip(1)).any(|(header, row)| {
        header.ends_with(&site) && (row.contains("def flatten(") || row.contains("func flatten("))
    });
    assert!(cited, "expected flatten {site}: {page}");
}

fn assert_swaps(file: &str, caller: &str, helpers: (&str, &str), transform: &str) {
    let swapped = caller
        .replace("sample(returns)", "send_batch(returns)")
        .replace("send_batch(receipts)", "sample(receipts)");
    let sales = [r#"db["charges"]"#, ">= 12"];
    let refunds = [r#"db["credits"]"#, ">= 35"];
    for (source, chosen, other, call, index) in [
        (caller, sales, refunds, "send_batch(receipts)", 1),
        (swapped.as_str(), refunds, sales, "send_batch(returns)", 0),
    ] {
        let page = outline(&[(file, source), helpers], 2000);
        assert_transform_site(&page, source, &format!("{file}:"), index);
        for marker in [chosen[0], chosen[1], call, transform, "\"delivery\""] {
            assert!(page.contains(marker), "missing {marker}: {page}");
        }
        for marker in [other[0], other[1], "\"audit\""] {
            assert!(!page.contains(marker), "unexpected {marker}: {page}");
        }
    }
}

#[test]
fn nested_python_inputs_follow_the_consumer() {
    assert_swaps(
        "run.py",
        PY_CALLER,
        ("orders.py", PY_ORDERS),
        "return sorted(items)",
    );
}

#[test]
fn go_alias_preserves_the_source_and_its_guard() {
    assert_swaps(
        "run.go",
        GO_CALLER,
        ("orders.go", GO_ORDERS),
        "return items * 100",
    );
}

#[test]
fn parameter_shadows_imported_producer() {
    let caller = PY_CALLER.replace("prepare_batch(db)", "prepare_batch(db, load_sales)");
    let page = outline(&[("run.py", &caller), ("orders.py", PY_ORDERS)], 2000);
    assert!(
        page.contains("return sorted(items)") && page.contains(">= 12"),
        "{page}"
    );
    assert!(!page.contains(r#"db["charges"]"#), "{page}");
}

#[test]
fn same_file_transform_cites_selected_call_and_keeps_independent_support() {
    let caller = PY_CALLER
        .split_once('\n')
        .unwrap()
        .1
        .replace("    returns =", "    announce(db)\n    returns =");
    let source = format!("{caller}\n{PY_ORDERS}\ndef announce(db):\n    print('queued', db)\n");
    let page = outline(&[("run.py", &source)], 2000);
    assert!(page.contains("print('queued', db)"), "{page}");
    assert_transform_site(&page, &source, "line ", 1);
}

#[test]
fn small_budget_keeps_requested_call_without_unrelated_bodies() {
    let page = outline(&[("run.py", PY_CALLER), ("orders.py", PY_ORDERS)], 96);
    assert!(page.contains("send_batch(receipts)"), "{page}");
    assert!(
        !page.contains(r#"db["credits"]"#) && !page.contains(">= 35"),
        "{page}"
    );
}

const PY_POLICY: &str = r#"def normalize(x):
    return x * 13579

def audit_event(x):
    print('logged', x)
"#;

#[test]
fn consumer_expands_live_values_but_not_unused_or_overwritten_values() {
    for (body, needed) in [
        ("debug = normalize(x)\n    return x", false),
        (
            "memo = normalize(x)\n    memo = None\n    return memo",
            false,
        ),
        ("memo = normalize(x)\n    return memo", true),
    ] {
        let caller = format!(
            "from policy import normalize\n\ndef prepare_batch(data):\n    items = data\n    send_batch(items)\n\ndef send_batch(x):\n    {body}\n"
        );
        let page = outline(&[("run.py", &caller), ("policy.py", PY_POLICY)], 2000);
        assert!(page.contains("= normalize(x)"), "{page}");
        assert_eq!(page.contains("x * 13579"), needed, "{page}");
    }
}

#[test]
fn unrelated_call_on_the_same_line_is_not_an_input() {
    let caller = r#"from policy import audit_event

def prepare_batch(data):
    items = data
    send_batch(items); audit_event(None)

def send_batch(x):
    return x
"#;
    let page = outline(&[("run.py", caller), ("policy.py", PY_POLICY)], 2000);
    assert!(
        page.contains("send_batch(items); audit_event(None)"),
        "{page}"
    );
    assert!(!page.contains("print('logged', x)"), "{page}");
}

const PY_BRANCHES: &str = r#"def prepare_batch(data, secure, debug):
    if secure:
        x = normalize(data)
        enforce_policy(x)
    if debug:
        y = normalize(data)
        send_batch(y)

def normalize(x):
    return x + 2

def send_batch(x):
    return enforce_policy(x)

def enforce_policy(x):
    return x * 13579
"#;

#[test]
fn shared_policy_cites_the_call_inside_the_selected_consumer() {
    let page = outline(&[("run.py", PY_BRANCHES)], 2000);
    let row = PY_BRANCHES
        .lines()
        .position(|line| line.contains("return enforce_policy("))
        .unwrap()
        + 1;
    let site = format!("called from line {row}");
    assert!(
        page.lines()
            .zip(page.lines().skip(1))
            .any(|(header, decl)| header.ends_with(&site) && decl.contains("def enforce_policy(")),
        "{page}"
    );
    assert!(page.contains("x * 13579"), "{page}");

    // A call label can only reference an already displayed line. If the
    // helper comes first, keep its body without citing the competing call.
    let (caller, tail) = PY_BRANCHES.split_once("def send_batch").unwrap();
    let (consumer, helper) = tail.split_once("def enforce_policy").unwrap();
    let reversed = format!("{caller}def enforce_policy{helper}\ndef send_batch{consumer}");
    let page = outline(&[("run.py", &reversed)], 2000);
    let support = page.split("Additional context").next().unwrap();
    assert!(support.contains("x * 13579"), "{page}");
    assert!(!support.contains("called from line 4\n"), "{page}");
}

#[test]
fn independent_policy_call_or_unresolved_consumer_preserves_support() {
    let caller = PY_BRANCHES.replace("return enforce_policy(x)", "return x");
    for source in [
        caller.replace("    if debug:", "    enforce_policy(data)\n    if debug:"),
        caller.replace("send_batch(y)", "data.send_batch(y)"),
    ] {
        let page = outline(&[("run.py", &source)], 2000);
        // The formatter may fill extra space without preserving the call site.
        let support = page.split("Additional context").next().unwrap();
        assert!(support.contains("x * 13579"), "{page}");
    }
}

#[test]
fn rust_shadowed_or_disabled_definition_is_not_a_call_target() {
    for (local, attr, import, visible) in [
        ("    use crate::other::normalize;\n", "", "", false),
        (
            "",
            "#[cfg(any())]\n",
            "#[cfg(not(any()))]\nuse other::normalize;\n",
            false,
        ),
        ("", "", "", true),
    ] {
        // Avoid the short-wrapper expansion path.
        let padding = "    // padding\n".repeat(24);
        let source = format!(
            r#"pub fn prepare_batch(data: u32) -> u32 {{
    let items = data;
    send_batch(items)
}}
fn send_batch(x: u32) -> u32 {{
{local}{padding}    return normalize(x);
}}
{attr}fn normalize(x: u32) -> u32 {{ x + 123456 }}
{import}mod other {{ pub fn normalize(x: u32) -> u32 {{ x + 321 }} }}
"#
        );
        let page = outline(&[("lib.rs", &source)], 2000);
        assert!(page.contains("return normalize(x)"), "{page}");
        assert_eq!(page.contains("x + 123456"), visible, "{page}");
    }
}

#[test]
fn preceding_guard_can_change_the_selected_value() {
    let caller = r#"def prepare_batch(data, secure, debug):
    x = normalize(data)
    if secure:
        x = normalize(redact(data))
        audit(x)
    if debug:
        send_batch(x)

def normalize(x):
    return x + 2

def redact(data):
    return data * 13579

def audit(x):
    print(x)

def send_batch(x):
    return x
"#;
    let page = outline(&[("run.py", caller)], 2000);
    assert!(page.contains("return data * 13579"), "{page}");
}

#[test]
fn independent_call_on_a_competing_line_keeps_its_body() {
    let caller = PY_BRANCHES
        .replace(
            "enforce_policy(x)\n    if debug",
            "enforce_policy(x); announce(data)\n    if debug",
        )
        .replace("return enforce_policy(x)", "return x");
    let source = format!("{caller}\ndef announce(data):\n    print('queued', data)\n");
    let page = outline(&[("run.py", &source)], 2000);
    assert!(page.contains("print('queued', data)"), "{page}");
}
