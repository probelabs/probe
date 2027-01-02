//! Check visible operation dependencies and the boundaries of compact search.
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

const BILLING: &str = "package billing

func Charge(n int) int {
    return account.Charge(n)
}

func EstimateFee(n int) int {
    return n / 100
}

type Ledger struct {
    limit int
}

func (book *Ledger) Charge(n int) int {
    if n < 0 {
        return -713
    }
    if n > book.limit {
        return book.limit
    }
    return n + 59
}

func init() {
    account = Ledger{limit: 500}
}

var account Ledger
";

const QUERY: &str = "EstimateFee Charge Ledger";

#[test]
fn a_visible_wrapper_can_complete_the_requested_method_in_spare_space() {
    let pointer = BILLING
        .replace("var account Ledger", "var account *Ledger")
        .replace("account = Ledger{", "account = &Ledger{");
    for source in [
        BILLING.to_owned(),
        pointer.clone(),
        pointer.replace("var account *Ledger", "var account = &Ledger{}"),
    ] {
        let page = first_page("billing.go", &source, QUERY);
        once(
            &page,
            &[
                "return n / 100",
                "return account.Charge(n)",
                "func (book *Ledger) Charge",
                "return -713",
                "return n + 59",
            ],
        );
        assert!(!page.contains("Ledger.Charge ·"), "{page}");
    }
}

#[test]
fn keep_the_read_for_a_shadowed_conflicting_or_indirect_receiver() {
    for source in [
        BILLING.replace("func Charge(n int)", "func Charge(account Other, n int)"),
        BILLING.replace("var account Ledger", "var account Other"),
        BILLING
            .replace(
                "var account Ledger",
                "var account interface{ Charge(int) int }",
            )
            .replace("account = Ledger{", "account = &Ledger{"),
        BILLING.to_owned() + "var account Other\n",
        BILLING.to_owned() + "var backup, account Other\n",
        BILLING.replace("return account.Charge(n)", "return account.Charge(n) + 1"),
        BILLING.replace(
            "return account.Charge(n)",
            "return account.Charge(n) + account.Charge(n)",
        ),
        BILLING.to_owned() + "func (book *Ledger) Charge(n int) int { return 777 }\n",
    ] {
        let page = first_page("billing.go", &source, QUERY);
        assert!(page.contains("Ledger.Charge ·"), "{source}\n{page}");
        assert!(!page.contains("return -713"), "{source}\n{page}");
    }
}

#[test]
fn keep_a_read_if_the_full_target_exceeds_the_remaining_budget() {
    let source = BILLING.replace(
        "return n + 59",
        &format!("return {}59", "n + ".repeat(1100)),
    );
    let page = first_page("billing.go", &source, QUERY);
    once(
        &page,
        &[
            "return n / 100",
            "return account.Charge(n)",
            "Ledger.Charge ·",
        ],
    );
    assert!(!page.contains("return -713"), "{page}");
}

#[test]
fn a_single_constructor_can_support_a_wrapper_but_a_rebinding_cannot() {
    let source = "def charge(n):
    return account.charge(n)

def estimate_fee(n):
    return n // 100

class Ledger:
    def charge(self, n):
        if n < 0:
            return -713
        return n + 59

account = Ledger()
";
    let query = "estimate_fee charge Ledger";
    let page = first_page("billing.py", source, query);
    once(
        &page,
        &["return account.charge(n)", "return -713", "return n + 59"],
    );
    assert!(!page.contains("Ledger.charge ·"), "{page}");
    for source in [
        source.to_owned() + "account = Other()\n",
        source.to_owned() + "account.charge = audit\n",
    ] {
        let page = first_page("billing.py", &source, query);
        assert!(page.contains("Ledger.charge ·"), "{page}");
        assert!(!page.contains("return -713"), "{page}");
    }
}

#[test]
fn a_const_binding_cannot_rule_out_an_overwritten_method() {
    let source = "function charge(n) {
    return account.charge(n)
}

function estimateFee(n) {
    return Math.floor(n / 100)
}

class Ledger {
    charge(n) {
        if (n < 0) return -713;
        return n + 59;
    }
}

const account = new Ledger()
";
    let query = "estimateFee charge Ledger";
    let page = first_page("billing.js", source, query);
    once(
        &page,
        &["return account.charge(n)", "return -713", "return n + 59"],
    );
    assert!(!page.contains("Ledger.charge ·"), "{page}");
    for constructor in [
        "constructor() { return { charge: () => 295 }; }",
        "constructor() { Object.assign(this, { charge: () => 295 }); }",
    ] {
        let src = source.replace(
            "class Ledger {",
            &format!("class Ledger {{\n    {constructor}"),
        );
        let page = first_page("billing.js", &src, query);
        assert!(!page.contains("return -713"), "{page}");
    }
    for change in ["account.charge = audit", "Ledger.prototype.charge = audit"] {
        let page = first_page("billing.js", &format!("{source}\n{change}\n"), query);
        assert!(page.contains("Ledger.charge ·"), "{page}");
        assert!(!page.contains("return -713"), "{page}");
    }
}
const CHARGES: &str = "let fallback: number;
if (enabled('legacy')) {
    fallback = 375;
} else if (enabled('beta')) {
    fallback = 217;
}

function computeCharge(amount: number, customRate: number) {
    if (customRate !== undefined) {
        fallback = customRate;
    }
    const rate = amount > 0 ? fallback : 0;
    return rate * amount;
}
";

#[test]
fn a_visible_conditional_overwrite_still_needs_the_module_initializer() {
    let page = first_page("fees.ts", CHARGES, "computeCharge customRate");
    once(
        &page,
        &[
            "let fallback: number;",
            "if (enabled('legacy'))",
            "fallback = 375;",
            "else if (enabled('beta'))",
            "fallback = 217;",
            "fallback = customRate;",
            "const rate = amount > 0 ? fallback : 0;",
        ],
    );
}

#[test]
fn shadowing_write_only_and_incomplete_histories_do_not_pull_in_a_guard() {
    for source in [
        CHARGES.replace("customRate: number", "customRate: number, fallback: number"),
        CHARGES.replace("? fallback :", "? customRate :"),
        CHARGES.replace("fallback = 217;", "surcharge = 217;"),
        CHARGES.replace("fallback = 217;", "fallback = 217; notify();"),
        format!("{CHARGES}if (override()) fallback = 0;\n"),
        format!("{CHARGES}function refresh() {{ fallback++; }}\n"),
    ] {
        let page = first_page("fees.ts", &source, "computeCharge customRate");
        assert!(page.contains("return rate * amount;"), "{page}");
        assert!(!page.contains("fallback = 375;"), "{source}\n{page}");
    }
}

#[test]
fn sibling_shipment_operations_show_how_the_shared_plan_prices_freight() {
    let source = r#"export function quoteShipment(order, rules) {
    return planShipment(order, rules).cost;
}

export function acceptShipment(order, rules) {
    return planShipment(order, rules).status === 'ready';
}

export function planShipment(order, rules) {
    if (order.lines.length === 0) {
        return { status: 'empty' };
    }

    const packages = [];
    const held = [];
    let totalWeight = 0;
    let declaredValue = 0;
    for (const line of order.lines) {
        if (line.quantity <= 0) {
            continue;
        }

        const item = rules.catalog.get(line.id);
        if (!item || item.stock < line.quantity) {
            held.push(line.id);
            continue;
        }

        const weight = item.weight * line.quantity;
        const price = item.price * line.quantity;
        totalWeight += weight;
        declaredValue += price;
        packages.push({
            id: line.id,
            count: line.quantity,
            weight,
            price,
        });
    }

    if (held.length && !rules.partial) {
        return { status: 'backorder', held };
    }

    const zone = rules.zones.get(order.postcode);
    const service = zone?.service ?? rules.fallback;
    const insured = declaredValue >= rules.insurance;
    const pickup = service.pickupOnly;
    const surcharge = insured ? rules.premium : 0;
    const freight = service.rate * totalWeight;
    const cost = chargeTotal(pickup, freight, surcharge);
    if (!pickup && totalWeight > service.limit) {
        return { status: 'oversize', totalWeight };
    }

    return {
        status: 'ready',
        packages,
        held,
        cost,
        insured,
    };
}

function planShipmentPreview() {
    return 'preview-only';
}


function chargeTotal(pickup, freight, surcharge) {
    if (pickup) return 0;
    return Math.max(15, freight + surcharge);
}
"#;
    let page = first_page("packing.js", source, "quoteShipment acceptShipment");
    once(
        &page,
        &[
            "export function quoteShipment(",
            "export function acceptShipment(",
            "export function planShipment(",
            "const cost = chargeTotal(pickup, freight, surcharge)",
            "if (pickup) return 0",
            "return Math.max(15, freight + surcharge)",
        ],
    );
    assert!(!page.contains("preview-only"), "{page}");
    for assignment in [
        "const actual = chargeTotal = () => 991;",
        "({chargeTotal} = {chargeTotal: () => 991});",
    ] {
        let page = first_page(
            "packing.js",
            &format!("{source}\n{assignment}\n"),
            "quoteShipment acceptShipment",
        );
        assert!(page.contains("const cost = chargeTotal("), "{page}");
        assert!(!page.contains("Math.max(15, freight"), "{page}");
    }
}

#[test]
fn singleton_wrappers_show_the_shared_seat_update() {
    let source = r#"package tickets

type booth struct {
    seats int
    held int
    blocked bool
}

var counter = &booth{seats: 120}

func ReserveSeats(n int) bool {
    return counter.ReserveSeats(n)
}

type archive struct{}

func (a archive) ReserveSeats(n int) bool {
    return n == 971
}

type kiosk struct{}

func (k kiosk) ReserveSeats(n int) bool {
    return n == 283
}

func (b *booth) ReserveSeats(n int) bool {
    if b.blocked {
        return false
    }
    if n < 1 || n > b.seats - b.held {
        return false
    }
    if n > 8 {
        return false
    }
    b.adjust(-n)
    if b.seats == b.held {
        b.blocked = true
    }
    return true
}

func ReleaseSeats(n int) bool {
    return counter.ReleaseSeats(n)
}

func (b *booth) ReleaseSeats(n int) bool {
    if n < 1 || n > 120 - b.seats {
        return false
    }
    b.adjust(n)
    b.blocked = false
    return true
}

func (b *booth) adjust(delta int) {
    b.seats += delta
    if b.seats < 4 {
        b.held = 0
    }
}
"#;
    let page = first_page("tickets.go", source, "ReserveSeats ReleaseSeats counter");
    once(
        &page,
        &[
            "return counter.ReserveSeats(n)",
            "return counter.ReleaseSeats(n)",
            "b.adjust(-n)",
            "b.adjust(n)",
            "b.seats += delta",
            "b.held = 0",
        ],
    );
    assert!(!page.contains("return n == 971"), "{page}");
    assert!(!page.contains("return n == 283"), "{page}");
}

#[test]
fn named_pump_transitions_show_the_nested_recording_step() {
    let source = r#"pub struct Pump {
    remaining: u32,
    running: bool,
    total: u64,
}

impl Pump {
    pub fn dispense_volume(&mut self, amount: u32) -> bool {
        if !self.start_flow(amount) {
            return false;
        }
        self.finish_flow(amount);
        true
    }

}

impl Pump {
    fn start_flow(&mut self, amount: u32) -> bool {
        if self.running || amount > self.remaining {
            return false;
        }
        self.running = true;
        true
    }

    fn record_draw(&mut self, amount: u32) {
        self.remaining -= amount;
        self.total += u64::from(amount);
    }

    fn finish_flow(&mut self, amount: u32) {
        self.record_draw(amount);
        self.running = false;
    }
}

struct Gauge(u32);

impl Gauge {
    fn record_draw(&mut self, amount: u32) {
        self.0 = amount;
    }

    fn finish_flow(&mut self, amount: u32) {
        self.0 += amount;
    }
}
"#;
    for query in [
        "Pump dispense_volume",
        "dispense_volume start_flow finish_flow",
    ] {
        let page = first_page("pump.rs", source, query);
        once(
            &page,
            &[
                "pub fn dispense_volume(",
                "if !self.start_flow(amount)",
                "if self.running || amount > self.remaining",
                "self.running = true",
                "self.record_draw(amount)",
                "self.remaining -= amount",
                "self.total += u64::from(amount)",
                "self.running = false",
            ],
        );
        assert!(!page.contains("self.0 = amount"), "{page}");
        assert!(!page.contains("self.0 += amount"), "{page}");
    }
}
#[test]
fn peer_impls_must_be_unconditional_and_unique() {
    let caller = "pub struct Furnace(i32);
impl Furnace {
    pub fn run_cycle(&mut self) -> i32 {
        self.charge()
    }
}
";
    let inactive = "impl Furnace {
    fn charge(&mut self) -> i32 {
        self.0 += 937;
        self.0
    }
}
";
    for prefix in [
        "#[cfg(test)]",
        "#[cfg(feature = \"hot\")]",
        "impl Furnace { fn charge(&mut self) -> i32 { 630 } }",
    ] {
        let page = first_page(
            "oven.rs",
            &format!("{caller}{prefix}\n{inactive}"),
            "Furnace run_cycle",
        );
        assert!(page.contains("self.charge()"), "{page}");
        assert!(!page.contains("self.0 += 937"), "{page}");
    }
}

#[test]
fn peer_helper_conditions_apply_to_the_method_as_well_as_its_impl() {
    let source = r#"pub struct Kiln(i32);
impl Kiln {
    pub fn run_cycle(&mut self) -> i32 {
        self.charge()
    }
}
impl Kiln {
    #[inline]
    fn charge(&mut self) -> i32 {
        self.0 += 937;
        self.0
    }
}
"#;
    for (attr, visible) in [
        ("#[inline]", true),
        ("#[cfg_attr(feature = \"hot\", inline)]", true),
        (
            "#[cfg(feature = \"hot\")]\n    // helper\n    #[inline]",
            false,
        ),
        ("#[cfg_attr(feature = \"hot\", cfg(unix))]", false),
        (
            "#[cfg_attr(unix, cfg_attr(debug_assertions, cfg(test)))]",
            false,
        ),
        ("#[cfg_attr(unix, test)]", false),
        ("#[cfg_attr(unix, path = \"other.rs\")]", false),
    ] {
        let page = first_page(
            "oven.rs",
            &source.replace("#[inline]", attr),
            "Kiln run_cycle",
        );
        assert!(page.contains("self.charge()"), "{page}");
        assert_eq!(page.contains("self.0 += 937"), visible, "{page}");
    }
}

#[test]
fn anonymous_operation_recovers_inner_decisions_without_expanding_a_large_body() {
    let source = r#"
module.exports = function (records, options) {
    var subtotal = openval(records);
    var rebate = options.rebate || 0;
    var surcharge = options.surcharge || 0;
    var handling = options.handling;
    if (handling == null) {
        handling = 892;
    }
    for (const item of records) {
        if (item.count < 1) continue;
        const price = item.rate * item.count;
        if (price < rebate) {
            subtotal += surcharge;
            continue;
        }
        const gross = price + handling;
        const fee = Math.floor(gross * 0.025);
        const tax = Math.floor(gross * 0.011);
        const total = gross + fee + tax;
        if (rebate > 0) {
            subtotal += total - rebate;
        } else {
            subtotal += total;
        }
        if (subtotal > 5000) surcharge = 0;
    }
    for (const item of records) {
        if (!item.coupon) {
            surcharge += 10;
            continue;
        }
        const coupons = item.coupon.split(',');
        if (coupons.length === 0) continue;
        let budget = rebate;
        for (const coupon of coupons) {
            if (coupon.startsWith('code')) {
                budget -= 10;
            } else {
                budget -= 4;
            }
            if (budget < 0) break;
        }
        if (budget > 10) {
            subtotal -= rebate;
        } else if (budget > 0) {
            subtotal -= 5;
        } else {
            subtotal += surcharge;
        }
    }
    return subtotal + surcharge;
};

function openval(records) {
    return records.length * 10;
}
"#;
    let names = "rebate surcharge openval";
    let page = first_page("invoice.js", source, names);
    once(
        &page,
        &[
            "handling = 892;",
            "budget -= 10;",
            "return subtotal + surcharge;",
        ],
    );
    let large = source.replace("handling = 892;", &"handling += 122;\n".repeat(128));
    let compact = first_page("invoice.js", &large, names);
    assert!(compact.contains("surcharge"), "{compact}");
    assert!(
        compact.matches("handling += 122;").count() < 10,
        "{compact}"
    );
}

#[test]
fn static_and_explicit_receiver_definitions_block_a_competing_trait_method() {
    let source = "struct Furnace(i32);
impl Furnace {
    fn run_cycle(&mut self) -> i32 {
        Self::charge()
    }
}
trait Power { fn charge(&mut self) -> i32; }
impl Power for Furnace {
    fn charge(&mut self) -> i32 {
        self.0 += 937;
        self.0
    }
}
impl Furnace { fn charge() -> i32 { 630 } }
";
    for sample in [
        source.to_owned(),
        source
            .replace("Self::charge()", "self.charge()")
            .replace("fn charge()", "fn charge(self: &mut Self)"),
    ] {
        let page = first_page("oven.rs", &sample, "Furnace run_cycle");
        assert!(page.contains("fn run_cycle"), "{page}");
        assert!(!page.contains("self.0 += 937"), "{page}");
    }
}

#[test]
fn siblings_on_the_same_physical_row_are_not_separate_reads() {
    let src = "struct Furnace(i32);
impl Furnace {
    fn run_cycle(&mut self) -> i32 {
        self.charge() + self.unload()
    }
}
impl Furnace {
    fn charge(&mut self) -> i32 { 630 } fn unload(&mut self) -> i32 { 831 }
}
";
    let page = first_page("oven.rs", src, "Furnace run_cycle");
    assert!(page.contains("fn run_cycle"), "{page}");
    assert!(
        page.lines()
            .filter(|l| l.split_whitespace().next() == Some("8"))
            .count()
            <= 1,
        "{page}"
    );
}

#[test]
fn a_visible_callback_helper_can_show_its_own_direct_dependency() {
    let src = r#"
exports.adjustPrecision = adjustPrecision
exports.formatCharge = formatCharge
exports.formatCharges = formatCharges

function formatCharge (row) {
  var label = row.label || ''
  var raw = row.amount
  var result = ''
  if (raw > 0 && label.length > 0) {
    result = label + '=' + adjustPrecision(raw)
  }
  return result
}

function splitRows (text) {
  var result = []
  text.split(';').forEach(function (entry) {
    var fields = entry.split(':')
    result.push({label: fields[0], amount: Number(fields[1])})
  })
  return result
}

function formatCharges (invoiceText) {
  var rows = splitRows(invoiceText)
  var output = ''
  rows.forEach(function (row) {
    output += formatCharge(row)
  })
  return output
}

function adjustPrecision (raw) {
  if (!Number.isFinite(raw)) {
    throw new RangeError("expected an amount")
  }
  if (raw === 0) {
    return 0
  }
  if (raw < 0) {
    return NaN
  }
  raw = Math.min(raw, 99999)
  const scale = 100
  const cents = Math.round(raw * scale)
  return cents / scale
}
"#
    .trim();
    let query = "formatCharges invoiceText";
    let page = first_page("transform.js", src, query);
    once(
        &page,
        &[
            "const cents = Math.round(raw * scale)",
            "return cents / scale",
        ],
    );
    assert!(page.contains("called from line 10"), "{page}");
    for altered in [
        src.replace(
            "function formatCharge (row)",
            "function formatCharge (row, adjustPrecision)",
        ),
        src.replace("adjustPrecision(raw)", "formatter.adjustPrecision(raw)"),
        format!("{src}\nadjustPrecision = customRound"),
    ] {
        let out = first_page("transform.js", &altered, query);
        assert!(!out.contains("const cents ="), "{out}");
    }
}

#[test]
fn chosen_return_can_live_in_an_unranked_sibling_file() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("config.go"),
        "package config

type Router struct{}
type Target int
const Secondary Target = 3

func (r Router) RoutePayload(key Target, requestID string) string {
    switch key {
    case Secondary:
        return r.forward(requestID)
    default:
        return backup(requestID)
    }
}
",
    )
    .unwrap();
    fs::write(
        dir.path().join("forward.go"),
        "package config
func (r Router) forward(s string) string {
    if len(s)==0 {
        return \"missing\"
    }
    return \"chosen:\"+s
}
",
    )
    .unwrap();
    fs::write(
        dir.path().join("fallback.go"),
        "package config
func backup(s string) string {
    return \"alternate:\"+s
}
",
    )
    .unwrap();
    let page = search(&dir, "RoutePayload Secondary requestID");
    once(
        &page,
        &[
            "return r.forward(requestID)",
            "return backup(requestID)",
            "return \"chosen:\"+s",
        ],
    );
    assert!(!page.contains("return \"alternate:\""), "{page}");
}
