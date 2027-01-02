//! A cross-file call needs a visible site, an unambiguous binding and a target
//! in the current search scope. A named dependency may also be shown as a
//! related definition without claiming that runtime dispatch is proven.
use std::{fs, path::Path, process::Command};

fn search(root: &Path, query: &str, flags: &[&str]) -> String {
    let result = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root)
        .env("HOME", root)
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_NO_GITIGNORE")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", query, ".", "--format", "outline"])
        .args(flags)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

const QUERY: &str = "buildReceipt checkout subtotal total";
const APP: &str = "import {settle} from './rates';

export function buildReceipt(order: Order) {
    const total = order.subtotal;
    return settle(total);
}
";
const RATES: &str = "export function settle(value: number) {
    if (value < 0) return 0;
    return value * 137;
}
";

fn ts_project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("app.ts"), APP).unwrap();
    fs::write(dir.path().join("rates.ts"), RATES).unwrap();
    // A name-only fallback would pick this when the real import is excluded.
    fs::write(dir.path().join("mirror.ts"), RATES.replace("137", "711")).unwrap();
    dir
}

fn no_delegate(out: &str) {
    assert!(!out.contains("called from"), "{out}");
    assert!(!out.contains("return value *"), "{out}");
    assert!(!out.contains("Follow-up:"), "{out}");
}

fn linked(out: &str) {
    assert!(out.contains("return settle(total)"), "{out}");
    assert!(out.contains("called from app.ts:5"), "{out}");
    assert_eq!(out.matches("return value * 137").count(), 1, "{out}");
    assert!(!out.contains("return value * 711"), "{out}");
}

#[test]
fn excluded_import_never_falls_back_to_a_same_named_export() {
    let dir = ts_project();
    let root = dir.path();
    fs::create_dir(root.join(".git")).unwrap();
    fs::write(root.join(".gitignore"), "/rates.ts\n").unwrap();
    for flags in [&[][..], &["--no-gitignore", "--ignore", "rates.ts"]] {
        let out = search(root, QUERY, flags);
        assert!(out.contains("return settle(total)"), "{out}");
        no_delegate(&out);
    }
    linked(&search(root, QUERY, &["--no-gitignore"]));
}

#[test]
fn only_unshadowed_calls_to_the_import_are_edges() {
    let dir = ts_project();
    for caller in [
        APP.replace("order: Order", "order: Order, settle: Handler"),
        APP.replace(
            "const total",
            "const settle = order.callback;\n    const total",
        ),
        APP.replace("return settle(total)", "return order.settle(total)"),
        APP.replace("return settle(total)", "return settle"),
        APP.replace("return settle(total)", "return 'settle(total)'"),
        APP.replace("return settle(total)", "return total; // settle(total)"),
    ] {
        fs::write(dir.path().join("app.ts"), caller).unwrap();
        let out = search(dir.path(), QUERY, &[]);
        assert!(
            out.contains("function buildReceipt") && out.contains("settle"),
            "{out}"
        );
        no_delegate(&out);
    }
}

#[test]
fn same_package_call_requires_a_unique_unshadowed_declaration() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let caller = "package billing\n\nfunc buildReceipt(order Order) int {\n    total := order.subtotal\n    return settle(total)\n}\n";
    let target = "package billing\n\nfunc settle(value int) int {\n    if value < 0 { return 0 }\n    return value * 137\n}\n";
    fs::write(root.join("app.go"), caller).unwrap();
    fs::write(root.join("rates.go"), target).unwrap();
    let out = search(root, QUERY, &[]);
    assert!(
        out.contains("called from app.go:5") && out.contains("return value * 137"),
        "{out}"
    );
    let check = |source: &str| {
        fs::write(root.join("app.go"), source).unwrap();
        let out = search(root, QUERY, &[]);
        assert!(out.contains("return settle(total)"), "{out}");
        no_delegate(&out);
    };
    check(&caller.replace("order Order", "order Order, settle func(int) int"));
    check(&caller.replace("total :=", "settle := order.callback\n    total :="));
    fs::write(root.join("other.go"), target.replace("137", "711")).unwrap();
    check(caller);
}

#[test]
fn compacted_calls_do_not_authorize_reads_and_visible_calls_keep_real_coordinates() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let query = "build_receipt checkout subtotal total";
    let mut caller = String::from(
        "from rates import settle\n\ndef build_receipt(order):\n    total = order.subtotal\n",
    );
    for i in 0..100 {
        caller.push_str(&format!("    if order.zone == {i}:\n        return {i}\n"));
    }
    fs::write(
        root.join("rates.py"),
        "def settle(value):\n    if value < 0:\n        return 0\n    return value * 137\n",
    )
    .unwrap();
    let flags = ["--max-tokens", "90"];
    fs::write(
        root.join("app.py"),
        format!("{caller}    if order.late:\n        return settle(total)\n    return total\n"),
    )
    .unwrap();
    let hidden = search(root, query, &flags);
    assert!(
        hidden.contains("lines omitted") && !hidden.contains("settle(total)"),
        "{hidden}"
    );
    no_delegate(&hidden);
    fs::write(
        root.join("app.py"),
        format!("{caller}    return settle(total)\n"),
    )
    .unwrap();
    let visible = search(root, query, &flags);
    assert!(
        visible.contains("lines omitted") && visible.contains("return settle(total)"),
        "{visible}"
    );
    assert!(
        visible.contains("called from app.py:205") && visible.contains("return value * 137"),
        "{visible}"
    );
}

#[test]
fn limits_and_session_deduplication_also_apply_to_callees() {
    let dir = ts_project();
    for flags in [["--max-results", "1"], ["--max-tokens", "35"]] {
        let out = search(dir.path(), QUERY, &flags);
        assert!(out.contains("return settle(total)"), "{out}");
        // The caller is still visible, so a valid follow-up is permissible.
        assert!(
            !out.contains("called from") && !out.contains("return value *"),
            "{out}"
        );
    }
    let session = ["--session", "receipt-read"];
    linked(&search(dir.path(), QUERY, &session));
    let page = search(dir.path(), QUERY, &session);
    assert!(!page.contains("return settle(total)"), "{page}");
    no_delegate(&page);
    linked(&search(dir.path(), QUERY, &["--session", "fresh-read"]));
}

fn outline(files: &[(&str, &str)], query: &str, flags: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (name, src) in files {
        let file = dir.path().join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, src).unwrap();
    }
    search(dir.path(), query, flags)
}

#[test]
fn rust_self_field_must_have_the_requested_imported_type() {
    let app = "use crate::rates::RatePolicy;

struct Checkout {
    policy: RatePolicy,
}

impl Checkout {
    pub fn build_receipt(&self, order: Order) -> i64 {
        let subtotal = order.subtotal;
        self.policy.settle(subtotal)
    }
}
";
    // Short methods are already covered by the ordinary sibling selection.
    let mut rates = String::from(
        "pub struct RatePolicy;\n\nimpl RatePolicy {\n    pub fn settle(&self, value: i64) -> i64 {\n        if value < 0 { return 0; }\n",
    );
    for i in 0..14 {
        rates.push_str(&format!(
            "        if value == {i} {{ return {}; }}\n",
            i + 10
        ));
    }
    rates.push_str("        value * 137\n    }\n}\n");
    let run = |src: &str| {
        outline(
            &[("src/app.rs", src), ("src/rates.rs", &rates)],
            "build_receipt RatePolicy settle subtotal",
            &[],
        )
    };
    let out = run(app);
    assert!(
        out.contains("self.policy.settle(subtotal)") && out.contains("value * 137"),
        "{out}"
    );
    assert!(
        out.contains("Related definition") && !out.contains("called from"),
        "{out}"
    );
    // A non-matching method on another field must not terminate the walk.
    let two_fields = app
        .replace("policy: RatePolicy,", "policy: RatePolicy, other: Backup,")
        .replace(
            "self.policy.settle(subtotal)",
            "self.policy.settle(subtotal) + self.other.settle(subtotal)",
        );
    let mixed = run(&two_fields);
    assert!(mixed.contains("value * 137"), "{mixed}");
    for invalid in [
        app.replace("policy: RatePolicy", "policy: OtherPolicy"),
        app.replace("struct Checkout {", "struct Checkout<RatePolicy> {")
            .replace("impl Checkout {", "impl<RatePolicy> Checkout<RatePolicy> {"),
        app.replace("self.policy", "order.policy"),
        app.replace(
            "self.policy.settle(subtotal)",
            "\"self.policy.settle(subtotal)\"; subtotal",
        ),
    ] {
        let out = run(&invalid);
        assert!(
            out.contains("build_receipt(&self") && !out.contains("value * 137"),
            "{out}"
        );
    }
}

#[test]
fn nested_rust_helper_requires_a_live_unshadowed_public_reexport() {
    let app = "use crate::shipping::settle_amount;

pub fn build_receipt(order: Order) -> i64 {
    fn normalize(value: i64) -> i64 {
        let amount = value.abs();
        settle_amount(amount)
    }
    normalize(order.subtotal)
}
";
    let export = "pub use crate::rates::settle_amount;\n";
    let rates = "pub fn settle_amount(value: i64) -> i64 {\n    if value < 0 { return 0; }\n    value * 137\n}\n";
    let run = |caller: &str, binding: &str, flags: &[&str]| {
        outline(
            &[
                ("src/app.rs", caller),
                ("src/shipping.rs", binding),
                ("src/rates.rs", rates),
            ],
            "build_receipt settle_amount normalize subtotal",
            flags,
        )
    };
    let out = run(app, export, &[]);
    assert!(
        out.contains("normalize(order.subtotal)") && out.contains("settle_amount(amount)"),
        "{out}"
    );
    assert!(
        out.contains("value * 137") && !out.contains("called from"),
        "{out}"
    );
    let closure = run(
        &app.replace(
            "    normalize(order.subtotal)",
            "    let check = |a| a + 1;\n    normalize(order.subtotal)",
        ),
        export,
        &[],
    );
    assert!(closure.contains("value * 137"), "{closure}");
    let shadow = app.replace(
        "    fn normalize",
        "    fn settle_amount(v: i64) -> i64 { v }\n    fn normalize",
    );
    let unused = app.replace("normalize(order.subtotal)", "order.subtotal");
    for out in [
        run(&shadow, export, &[]),
        run(&unused, export, &[]),
        run(app, "use crate::rates::settle_amount;\n", &[]),
        run(app, export, &["--ignore", "shipping.rs"]),
    ] {
        assert!(
            out.contains("settle_amount(amount)") && !out.contains("value * 137"),
            "{out}"
        );
    }
}

#[test]
fn go_peer_method_can_surface_a_guard_only_on_the_same_receiver_path() {
    let app = "package billing

type Checkout struct { capacity int }

func (c *Checkout) buildReceipt(order Order) int {
    total := order.subtotal
    return c.settleAmount(total)
}
";
    let rates = "package billing

func (c *Checkout) settleAmount(value int) int {
    if value < 0 { return 0 }
    return c.commit(value * 137)
}

func (c *Checkout) commit(value int) int {
    if c.capacity > 0 {
        return reserve(value)
    }
    return value
}
";
    let run = |methods: &str, flags: &[&str]| {
        outline(
            &[("app.go", app), ("rates.go", methods)],
            "buildReceipt settleAmount reserve subtotal",
            flags,
        )
    };
    let out = run(rates, &[]);
    for line in [
        "c.settleAmount(total)",
        "c.commit(value * 137)",
        "if c.capacity > 0",
        "return reserve(value)",
    ] {
        assert!(out.contains(line), "{out}");
    }
    assert!(!out.contains("called from"), "{out}");
    let capped = run(rates, &["--max-results", "3"]);
    assert!(
        capped.contains("value * 137") && !capped.contains("if c.capacity > 0"),
        "{capped}"
    );
    for other in [
        rates.replace("c.commit(", "other.commit("),
        rates.replace("(c *Checkout) commit", "(c *Other) commit"),
        rates.replace("return reserve(value)", "return 0 // reserve(value)"),
    ] {
        let out = run(&other, &[]);
        assert!(
            out.contains("value * 137") && !out.contains("if c.capacity > 0"),
            "{out}"
        );
    }
    let foreign = run(&rates.replace("package billing", "package other"), &[]);
    assert!(
        foreign.contains("c.settleAmount(total)") && !foreign.contains("value * 137"),
        "{foreign}"
    );
}

#[test]
fn chained_call_uses_factory_return_type_to_disambiguate_identical_methods() {
    let app = "use crate::shipping::prepare_policy;

pub fn generate_invoice(order: Order) -> i64 {
    let amount = build_receipt(order);
    amount
}

pub fn build_receipt(order: Order) -> i64 {
    let amount = order.subtotal;
    prepare_policy(amount).settle()
}
";
    let rates = "pub fn prepare_policy(value: i64) -> RatePolicy {
    if value < 0 { return RatePolicy { amount: 0 }; }
    RatePolicy { amount: value }
}

pub struct RatePolicy { amount: i64 }
impl RatePolicy {
    pub fn settle(&self) -> i64 {
        self.amount * 137
    }
}

pub struct RefundPolicy { amount: i64 }
impl RefundPolicy {
    pub fn settle(&self) -> i64 {
        self.amount * 411
    }
}
";
    let run = |src: &str, policies: &str| {
        outline(
            &[
                ("src/app.rs", src),
                ("src/shipping.rs", "pub use crate::rates::prepare_policy;\n"),
                ("src/rates.rs", policies),
            ],
            "generate_invoice build_receipt prepare_policy settle",
            &[],
        )
    };
    for (ty, expected, wrong) in [("RatePolicy", "137", "411"), ("RefundPolicy", "411", "137")] {
        let out = run(app, &rates.replacen("RatePolicy", ty, 3));
        assert!(out.contains("prepare_policy(amount).settle()"), "{out}");
        assert!(
            out.contains(&format!("self.amount * {expected}"))
                && !out.contains(&format!("self.amount * {wrong}")),
            "{out}"
        );
    }
    let unrelated = app.replace(
        "prepare_policy(amount).settle()",
        "let v = prepare_policy(amount); order.settle()",
    );
    let out = run(&unrelated, rates);
    assert!(
        out.contains("order.settle()") && !out.contains("self.amount *"),
        "{out}"
    );
}
