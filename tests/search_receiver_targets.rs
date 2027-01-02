//! A requested method must be grounded in the displayed receiver. A read
//! suggestion or a declaration alone does not establish body coverage.
use std::{fs, process::Command};

fn search(files: &[(&str, &str)], query: &str, flags: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (name, source) in files {
        fs::write(dir.path().join(name), source).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("DEBUG")
        .env_remove("PROBE_DEBUG")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("XDG_CACHE_HOME")
        .args([
            "search",
            query,
            ".",
            "--format",
            "outline",
            "--session",
            "targets",
            "--max-tokens",
            "2500",
        ])
        .args(flags)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "search exited with {}",
        output.status
    );
    String::from_utf8(output.stdout).unwrap()
}

const SHIP: &str = "package dispatch

type Dock struct { stock int }

func (d *Dock) ShipOrder(reserved int) int {
    available := d.Count()
    if available < reserved {
        return 0
    }
    return available - reserved
}
";
const COUNT: &str = "package dispatch

func (d *Dock) Count() int {
    return d.stock / 13
}
";
const CART: &str = "package dispatch

type Cart struct{}
func (c *Cart) Count() int {
    return 333
}
";
const GO_QUERY: &str = "ShipOrder Count reserved";

#[test]
fn go_shows_the_requested_method_only_on_the_matching_receiver() {
    let files = [("ship.go", SHIP), ("count.go", COUNT), ("cart.go", CART)];
    let page = search(&files, GO_QUERY, &[]);
    assert!(page.contains("available := d.Count()"));
    assert!(page.contains("return d.stock / 13"));
    assert!(!page.contains("return 333"));

    for page in [
        search(&files, "ShipOrder available reserved", &[]),
        search(&files, GO_QUERY, &["--max-results", "1"]),
    ] {
        assert!(page.contains("available := d.Count()"));
        assert!(!page.contains("return d.stock / 13"));
    }
}

#[test]
fn go_does_not_bind_a_shadowed_receiver_or_choose_between_platform_files() {
    let shadow = SHIP.replace(
        "available := d.Count()",
        "available := 0\n    {\n        d := new(Cart)\n        available = d.Count()\n    }",
    );
    let page = search(
        &[("ship.go", &shadow), ("count.go", COUNT), ("cart.go", CART)],
        GO_QUERY,
        &[],
    );
    assert!(page.contains("available = d.Count()"));
    assert!(!page.contains("return d.stock / 13"));

    let other = COUNT.replace("/ 13", "/ 47");
    let page = search(
        &[
            ("ship.go", SHIP),
            ("count_linux.go", COUNT),
            ("count_darwin.go", &other),
        ],
        GO_QUERY,
        &[],
    );
    assert!(page.contains("available := d.Count()"));
    assert!(!page.contains("return d.stock / 13"));
    assert!(!page.contains("return d.stock / 47"));
}

const ROOT: &str = "mod gauge;
mod mixer;
use self::gauge::Gauge;
";
const MIXER: &str = "use super::Gauge;

pub struct Mixer {
    gauge: Gauge,
}

impl Mixer {
    pub fn refill_tank(&self, limit: u32) -> u32 {
        let measured = self.gauge.read();
        if measured >= limit {
            return 0;
        }
        limit - measured
    }
}
";
const GAUGE: &str = "pub struct Gauge(pub u32);

impl Gauge {
    pub fn read(&self) -> u32 {
        self.0 / 17
    }
}
";

fn field_search(root: &str, mixer: &str, gauge: &str) -> String {
    let page = search(
        &[("lib.rs", root), ("mixer.rs", mixer), ("gauge.rs", gauge)],
        "refill_tank read measured",
        &[],
    );
    assert!(page.contains("let measured = self.gauge.read();"));
    page
}

#[test]
fn rust_follows_a_parents_private_import_to_an_inherent_field_method() {
    assert!(field_search(ROOT, MIXER, GAUGE).contains("self.0 / 17"));
}

#[test]
fn rust_rejects_conditional_bindings_and_trait_methods() {
    let conditional = ROOT.replace("use self", "#[cfg(any())]\nuse self");
    let gated = GAUGE.replace("impl Gauge", "#[cfg(any())]\nimpl Gauge");
    let trait_impl = GAUGE.replace(
        "impl Gauge {\n    pub fn read",
        "pub trait Readout { fn read(&self) -> u32; }\nimpl Readout for Gauge {\n    fn read",
    );
    let imports = format!("use super::gauge::Readout;\n{MIXER}");
    for page in [
        field_search(&conditional, MIXER, GAUGE),
        field_search(ROOT, MIXER, &gated),
        field_search(ROOT, &imports, &trait_impl),
    ] {
        assert!(!page.contains("self.0 / 17"));
    }
}

#[test]
fn rust_question_requires_a_concrete_unshadowed_input() {
    let source = r#"struct Upper(u32);
struct Lower(u32);

impl Upper {
    fn round(&self, raw: u32) -> u32 {
        let higher = raw.div_ceil(self.0);
        higher * self.0
    }
}

fn render_report(scale: &Lower, raw: u32) -> String {
    let adjusted = scale.round(raw);
    format!("{} units", adjusted)
}

impl Lower {
    fn round(&self, raw: u32) -> u32 {
        let lower = raw / self.0;
        lower * self.0
    }
}
"#;
    let query = "How does render_report round a reading?";
    let page = search(&[("lib.rs", source)], query, &[]);
    assert!(page.contains("let adjusted = scale.round(raw)"));
    assert!(page.contains("lower * self.0"));
    assert!(!page.contains("higher * self.0"));

    for other in [
        source.replace(
            "scale.round(raw)",
            "(|scale: Upper| scale.round(raw))(Upper(2))",
        ),
        source.replace(
            "let adjusted",
            "let (scale, _) = (Upper(2), 3);\n    let adjusted",
        ),
        source.replace("render_report(", "render_report<Lower: Rounding>("),
        source.replace("impl Lower", "#[cfg(test)]\nimpl Lower"),
    ] {
        let page = search(&[("lib.rs", &other)], query, &[]);
        assert!(page.contains("scale.round(raw)"));
        assert!(!page.contains("lower * self.0"));
    }
}

#[test]
fn rust_field_does_not_pick_an_incompatible_specialization_or_borrow() {
    let specialized = GAUGE
        .replace("Gauge(pub u32)", "Gauge<T>(pub T)")
        .replace("impl Gauge", "impl Gauge<u32>");
    let specialized = format!(
        "{specialized}\nimpl Gauge<i32> {{ pub fn read(&self) -> u32 {{ self.0 as u32 * 31 }} }}"
    );
    let field = MIXER.replace("gauge: Gauge", "gauge: Gauge<i32>");
    assert!(!field_search(ROOT, &field, &specialized).contains("self.0 / 17"));

    let page = search(
        &[
            ("lib.rs", &format!("{ROOT}mod extra;")),
            ("mixer.rs", &format!("use super::extra::Readout;\n{MIXER}")),
            ("gauge.rs", &GAUGE.replace("&self", "&mut self")),
            ("extra.rs", "use super::Gauge;\npub trait Readout { fn read(&self) -> u32; }\nimpl Readout for Gauge { fn read(&self) -> u32 { self.0 * 31 } }"),
        ],
        "refill_tank read measured",
        &[],
    );
    assert!(page.contains("let measured = self.gauge.read();"));
    assert!(!page.contains("self.0 / 17"));
}

#[test]
fn a_standalone_call_can_compute_the_answer_by_mutating_an_input() {
    let invoice = r#"export class Checkout {
    finalizeInvoice(cart) {
        if (cart == null) return null;
        this.stamp(cart);
        this.recalculate(cart);
        return cart;
    }

    stamp(item) {
        item.updatedAt = Date.now();
    }

    recalculate(item) {
        let subtotal = 0;
        for (const line of item.lines) {
            if (line.cancelled) {
                continue;
            }
            subtotal += line.qty * line.price;
        }
        let discount = 0;
        if (item.member) {
            discount = subtotal * 0.1;
        }
        let shipping = 0;
        if (subtotal < 50) {
            shipping = 5;
        }
        const tax = (subtotal - discount) * 0.1;
        item.subtotal = subtotal;
        item.tax = tax;
        item.shipping = shipping;
        item.discount = discount;
        item.total = subtotal - discount + shipping + tax;
    }
}
"#;
    let page = search(
        &[("invoice.js", invoice)],
        "How does finalizeInvoice compute the final charge?",
        &[],
    );
    assert!(page.contains("this.recalculate(cart)"));
    assert!(page.contains("item.total = subtotal - discount + shipping + tax;"));
}

#[test]
fn requested_field_method_tracks_generic_instantiations_and_skips_ambiguous_sources() {
    let caller = "package supplies
type Warehouse[T any] struct { stock *Ledger[T] }
func (w *Warehouse[T]) Dispatch(amount int) bool {
    available := w.stock.Balance()
    if amount > available {
        return false
    }
    w.stock.Dispatch(amount)
    return true
}
";
    let ledger = "package supplies
type Ledger[T any] struct { total int }
func (l *Ledger[T]) Balance() int {
    return l.total - 37
}
func (l *Ledger[T]) Dispatch(amount int) {
    l.total -= amount
}
";
    let query = "Warehouse Dispatch Balance amount";
    for (caller, ledger) in [
        (caller.to_owned(), ledger.to_owned()),
        (
            caller.replace("Ledger[T]", "Ledger[string, T]"),
            ledger
                .replace("T any", "K, T any")
                .replace("Ledger[T]", "Ledger[K, T]"),
        ),
    ] {
        let files = [
            ("reservations.go", caller.as_str()),
            ("ledger.go", ledger.as_str()),
        ];
        let page = search(&files, query, &[]);
        assert!(page.contains("return l.total - 37"), "{page}");
        assert!(!page.contains("Ledger.Balance ·"), "{page}");
        assert!(!search(&files, query, &["--max-results", "1"]).contains("return l.total - 37"));
    }
    for other in [
        caller.replace("*Ledger[T]", "*remote.Ledger[T]"),
        caller.replace("*Ledger[T]", "*Ledger[T,T]"),
        caller
            .replace("*Ledger[T]", "T")
            .replace("T any", "Ledger interface { Balance() int }")
            .replace("stock T", "stock Ledger"),
    ] {
        let page = search(
            &[("reservations.go", &other), ("ledger.go", ledger)],
            query,
            &[],
        );
        assert!(!page.contains("return l.total - 37"), "{page}");
    }
}
