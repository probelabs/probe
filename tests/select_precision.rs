//! Exercise ranked declarations through the same outline and follow-up calls
//! an agent sees. Several declarations deliberately share method names.
use serde_json::Value;
use std::{fs, path::Path, process::Command};

fn cli(root: &Path, args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root)
        .env("HOME", root)
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn a_same_class_caller_must_call_the_right_receiver() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("queue.py"),
        r#"class Queue:
    def reserve_job(self, payload):
        if not payload.valid:
            return False
        if self.pending.full():
            return False
        self.pending.append(payload)
        return True

    def display_status(self, payload):
        if payload:
            return Monitor.reserve_job(payload)
        return None
"#,
    )
    .unwrap();
    let out = cli(root, &["search", "Queue reserve_job payload", "."]);
    assert!(out.contains("self.pending.append(payload)"), "{out}");
    assert!(!out.contains("Monitor.reserve_job(payload)"), "{out}");
}

#[test]
fn ruby_constant_call_cannot_select_an_unrelated_instance_method() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("worker.rb"),
        r#"class Worker
  def execute_task(blob)
    value = blob.read
    return nil unless value
    Database.commit_record(value)
  end
end
"#,
    )
    .unwrap();
    fs::write(
        root.join("audit.rb"),
        r#"class AuditLogger
  def commit_record(value)
    return false unless audit_ready?
    File.write("audit.log", value)
  end
end
"#,
    )
    .unwrap();
    let out = cli(
        root,
        &["search", "execute_task commit_record Database", "."],
    );
    assert!(out.contains("Database.commit_record(value)"), "{out}");
    assert!(
        !out.contains("audit.log") && !out.contains("audit.rb:"),
        "{out}"
    );
}

#[test]
fn a_returned_type_does_not_match_the_same_name_in_another_rust_module() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("cache.rs"),
        "pub struct Ticket { pub id: usize }\n",
    )
    .unwrap();
    fs::write(
        root.join("orders.rs"),
        r#"use crate::cache::Ticket;

pub fn create_ticket(cache: &Cache, key: String) -> Ticket {
    let id = cache.allocate(key);
    Ticket { id }
}
"#,
    )
    .unwrap();
    fs::write(
        root.join("support.rs"),
        r#"struct Ticket { author: User, status: Status }

impl Ticket {
    pub fn close(&mut self, user: User) -> bool {
        if user != self.author { return false; }
        self.status = Status::Closed;
        true
    }
}
"#,
    )
    .unwrap();
    let out = cli(root, &["search", "create_ticket close allocate", "."]);
    assert!(out.contains("cache.allocate(key)"), "{out}");
    assert!(
        !out.contains("Status::Closed") && !out.contains("support.rs:"),
        "{out}"
    );
}

const RATES: &str = r#"type TaxRate struct { BasisPoints int }
type ShippingRate struct { Cents int }

func (r TaxRate) Apply(amount int) int {
    if amount < 0 { return amount }
    return amount + amount * r.BasisPoints / 10000
}

func (r ShippingRate) Apply(amount int) int {
    if amount > 5000 { return amount }
    return amount + r.Cents
}
"#;

#[test]
fn named_receivers_can_contribute_distinct_decisions_without_crossing_packages() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("prices.go"),
        format!("package invoices\n\n{RATES}"),
    )
    .unwrap();
    fs::write(
        root.join("checkout.go"),
        r#"package invoices

func InvoiceTotal(cart Cart, tax TaxRate, shipping ShippingRate) int {
    subtotal := cart.Subtotal()
    if cart.Exempt() { return shipping.Apply(subtotal) }
    return shipping.Apply(tax.Apply(subtotal))
}
"#,
    )
    .unwrap();
    let query = "InvoiceTotal TaxRate ShippingRate Apply";
    let page = || cli(root, &["search", query, ".", "--session", "invoice"]);
    let first = page();
    for statement in [
        "shipping.Apply(tax.Apply(subtotal))",
        "r.BasisPoints / 10000",
        "return amount + r.Cents",
    ] {
        assert_eq!(first.matches(statement).count(), 1, "{first}");
    }
    let next = page();
    assert!(
        !next.contains("r.BasisPoints / 10000") && !next.contains("return amount + r.Cents"),
        "{next}"
    );
    let limited = cli(root, &["search", query, ".", "--max-results", "1"]);
    assert!(
        limited.contains("shipping.Apply(tax.Apply(subtotal))") && !limited.contains("func (r "),
        "{limited}"
    );

    fs::create_dir(root.join("old")).unwrap();
    fs::write(
        root.join("old/prices.go"),
        format!("package old\n\n{RATES}")
            .replace("10000", "50000")
            .replace("r.Cents", "r.Cents * 2"),
    )
    .unwrap();
    let noisy = cli(root, &["search", query, "."]);
    assert!(
        noisy.contains("r.BasisPoints / 10000") && noisy.contains("return amount + r.Cents"),
        "{noisy}"
    );
    assert!(
        !noisy.contains("r.BasisPoints / 50000")
            && !noisy.contains("r.Cents * 2")
            && !noisy.contains("old/prices.go:"),
        "{noisy}"
    );
}

#[test]
fn an_interface_call_does_not_identify_a_concrete_implementation() {
    let dir = tempfile::tempdir().unwrap();
    let source = r#"package invoices

type Adjustment interface { Apply(int) int }

func InvoiceTotal(cart Cart, policy Adjustment) int {
    amount := cart.Subtotal()
    if cart.Exempt() { return amount }
    return policy.Apply(amount)
}
"#;
    fs::write(dir.path().join("checkout.go"), format!("{source}\n{RATES}")).unwrap();
    let out = cli(
        dir.path(),
        &["search", "InvoiceTotal Adjustment Apply amount", "."],
    );
    assert!(
        out.contains("return policy.Apply(amount)") && out.contains("type Adjustment interface"),
        "{out}"
    );
    assert!(
        !out.contains("r.BasisPoints") && !out.contains("r.Cents") && !out.contains("called from"),
        "{out}"
    );
}

fn codecs() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("codec.py"),
        r#"class WireCodec:
    def decode(self, payload):
        if not payload.startswith(b"W"):
            raise ValueError("invalid frame")
        return payload[1:].decode("ascii")
"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("display.py"),
        r#"class DisplayCodec:
    def decode(self, payload):
        if not payload:
            return "unknown encoding"
        return payload.decode("utf-8", errors="replace")
"#,
    )
    .unwrap();
    dir
}

const READER: &str = "from codec import WireCodec

def read_packet(packet, codec: WireCodec):
    if not packet.valid:
        return None
    payload = packet.payload
";

#[test]
fn matching_a_common_member_call_does_not_justify_unrelated_callers() {
    let dir = codecs();
    let mut source = format!("{READER}    return codec.decode(payload)\n");
    for name in ["diagnose_packet", "replay_packet"] {
        source.push_str(&format!(
            "
def {name}(packet, codec):
    if not packet.valid:
        return None
    payload = packet.payload
    return codec.decode(payload)
"
        ));
    }
    fs::write(dir.path().join("reader.py"), source).unwrap();
    let out = cli(
        dir.path(),
        &["search", "read_packet WireCodec decode payload", "."],
    );
    assert!(
        out.contains("def read_packet(") && out.contains("invalid frame"),
        "{out}"
    );
    assert_eq!(
        out.matches("return codec.decode(payload)").count(),
        1,
        "{out}"
    );
    assert!(
        !out.contains("unknown encoding") && !out.contains("display.py:"),
        "{out}"
    );
}

#[test]
fn a_compacted_branch_remains_recoverable_without_claiming_a_hidden_call() {
    let dir = codecs();
    let root = dir.path();
    let mut source = String::from(READER);
    for i in 0..90 {
        source.push_str(&format!("    if packet.kind == {i}: return \"{i}\"\n"));
    }
    source.push_str(
        "    if packet.compressed:\n        return codec.decode(payload)\n    return payload\n",
    );
    fs::write(root.join("reader.py"), source).unwrap();
    let search = |q| cli(root, &["search", q, ".", "--max-tokens", "125"]);
    let out = search("read_packet WireCodec valid compressed");
    assert!(out.contains("lines omitted"), "{out}");
    if !out.contains("return codec.decode(payload)") {
        assert!(!out.contains("called from"), "{out}");
    }
    assert!(!out.contains("unknown encoding"), "{out}");
    // An inline decision and an exact read are both useful. A read of a
    // guessed callee cannot explain the condition that invokes it.
    if !out.contains("if packet.compressed:") || !out.contains("return codec.decode(payload)") {
        let hint: Value = out
            .lines()
            .find_map(|line| line.strip_prefix("Follow-up: "))
            .and_then(|json| serde_json::from_str(json).ok())
            .unwrap_or_else(|| panic!("{out}"));
        assert_eq!(hint["tool"], "extract");
        assert_eq!(hint["arguments"]["exact_lines"], true);
        let target = hint["arguments"]["targets"]
            .as_str()
            .unwrap()
            .trim_matches('"');
        let read = cli(
            root,
            &["extract", "--exact-lines", "--format", "json", "--", target],
        );
        let result: Value = serde_json::from_str(&read).unwrap();
        let code = result["results"][0]["code"].as_str().unwrap();
        assert!(
            code.contains("if packet.compressed:\n        return codec.decode(payload)"),
            "{read}"
        );
    }
    let visible = search("read_packet WireCodec valid payload decode");
    assert!(
        visible.contains("lines omitted")
            && visible.contains("return codec.decode(payload)")
            && visible.contains("invalid frame"),
        "{visible}"
    );
    assert!(!visible.contains("unknown encoding"), "{visible}");
}

#[test]
fn a_visible_call_on_another_receiver_cannot_replace_an_omitted_self_call() {
    let dir = tempfile::tempdir().unwrap();
    let mut source = String::from(
        "class Pipeline:
    def collect_jobs(self, other, queue):
        jobs = queue.pending
        if jobs:
            other.run(jobs)
",
    );
    for i in 0..60 {
        source.push_str(&format!("        if queue.ready({i}): queue.drain({i})\n"));
    }
    source.push_str(
        "        if queue.finished:
            self.run(jobs)
        return other.run(jobs)

    def run(self, items):
        if not items:
            return None
        return self.backend.submit(items)
",
    );
    fs::write(dir.path().join("pipeline.py"), source).unwrap();
    let search = |limit| {
        cli(
            dir.path(),
            &[
                "search",
                "collect_jobs run pending jobs",
                ".",
                "--max-tokens",
                limit,
            ],
        )
    };
    let compact = search("90");
    assert!(
        compact.contains("other.run(jobs)") && !compact.contains("self.run(jobs)"),
        "{compact}"
    );
    assert!(!compact.contains("self.backend.submit(items)"), "{compact}");
    let wider = search("150");
    assert!(
        wider.contains("self.run(jobs)") && wider.contains("self.backend.submit(items)"),
        "{wider}"
    );
}

#[test]
fn a_generic_parameter_shadows_the_input_type_in_rust() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jobs.rs");
    let query = "build_index print_label values";
    let source = r#"struct Record { title: String }
impl Record {
    pub fn print_label(&self) -> String {
        format!("label: {}", self.title)
    }
}

pub fn build_index<Record>(records: Record, values: &[i32]) -> usize {
    if values.is_empty() { return 0; }
    let index = values.len();
    index
}
"#;
    fs::write(&path, source).unwrap();
    let first = cli(dir.path(), &["search", query, "."]);
    assert!(
        first.contains("index") && !first.contains("label:"),
        "{first}"
    );
    fs::write(&path, source.replace("<Record>", "")).unwrap();
    let same_type = cli(dir.path(), &["search", query, "."]);
    assert!(
        same_type.contains("label:") && !same_type.contains("called from"),
        "{same_type}"
    );
}

#[test]
fn a_generic_parameter_shadows_the_input_type_in_go() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jobs.go");
    let query = "BuildIndex PrintLabel values";
    let source = r#"package workers

type Record struct { Title string }

func (x Record) PrintLabel() string {
    return "label:" + x.Title
}

func BuildIndex[Record any](records Record, values []string) int {
    if len(values) == 0 { return 0 }
    index := len(values)
    return index
}
"#;
    fs::write(&path, source).unwrap();
    let first = cli(dir.path(), &["search", query, "."]);
    assert!(
        first.contains("index") && !first.contains("label:"),
        "{first}"
    );
    fs::write(&path, source.replace("[Record any]", "")).unwrap();
    let same_type = cli(dir.path(), &["search", query, "."]);
    assert!(
        same_type.contains("label:") && !same_type.contains("called from"),
        "{same_type}"
    );
}

#[test]
fn skip_a_name_in_another_module() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jobs.rs");
    let query = "build_index print_label values";
    let source = r#"mod history {
    struct Record { title: String }
    impl Record {
        pub fn print_label(&self) -> String {
            format!("label: {}", self.title)
        }
    }
}
struct Record { items: Vec<i32> }
pub fn build_index(records: Record, values: &[i32]) -> usize {
    if values.is_empty() { return 0; }
    let index = records.items.len();
    index
}
"#;
    fs::write(&path, source).unwrap();
    let first = cli(dir.path(), &["search", query, "."]);
    assert!(
        first.contains("index") && !first.contains("label:"),
        "{first}"
    );
}

#[test]
fn skip_a_name_in_another_named_module() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jobs.rs");
    let query = "Record build_index print_label values";
    let source = r#"mod history {
    struct Record { title: String }
    impl Record {
        pub fn print_label(&self) -> String {
            format!("label: {}", self.title)
        }
    }
}
struct Record { items: Vec<i32> }
impl Record {
    pub fn build_index(&self, values: &[i32]) -> usize {
        if values.is_empty() { return 0; }
        let index = self.items.len();
        index
    }
}
"#;
    fs::write(&path, source).unwrap();
    let first = cli(dir.path(), &["search", query, "."]);
    assert!(
        first.contains("index") && !first.contains("label:"),
        "{first}"
    );
}

#[test]
fn keyword_property_keys_keep_the_assignment_and_registration() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("storage.js"),
        r#"exports.chooseWriter = function chooseWriter(mode) {
    if (mode === 'streaming') return sendStream
    return buffer
}
"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("ui.js"),
        r#"register(ui, "output", function output() {
    const writeData = this.channel
    if (writeData) return writeData(this.contents)
    return null
})
"#,
    )
    .unwrap();
    let text = cli(
        dir.path(),
        &["search", "output chooseWriter writeData streaming", "."],
    );
    assert!(
        text.contains("exports.chooseWriter = function")
            && text.contains("register(ui,")
            && text.contains("return writeData(")
            && !text.contains("called from"),
        "{text}"
    );
}

#[test]
fn a_go_receiver_type_argument_is_a_local_type_parameter() {
    let dir = tempfile::tempdir().unwrap();
    let source = r#"package workers
type Record struct { Title string }
func (x Record) PrintLabel() string {
    return "label:" + x.Title
}

type Bank[T any] struct{}
func (b *Bank[Record]) BuildIndex(records Record, values []string) int {
    if len(values) == 0 { return 0 }
    index := len(values)
    return index
}
"#;
    for receiver in ["*Bank", "Bank"] {
        fs::write(
            dir.path().join("jobs.go"),
            source.replace("*Bank", receiver),
        )
        .unwrap();
        let text = cli(dir.path(), &["search", "BuildIndex PrintLabel values", "."]);
        assert!(text.contains("index") && !text.contains("label:"), "{text}");
    }
}

#[test]
fn nested_class_is_not_a_top_level_parameter_type() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("jobs.py"),
        r#"class History:
    class Record:
        def print_label(self):
            return self.title

class Record:
    items: list

def build_index(record: Record, values: list):
    if not values:
        return 0
    return len(record.items)
"#,
    )
    .unwrap();
    let text = cli(
        dir.path(),
        &["search", "build_index print_label values", "."],
    );
    assert!(
        text.contains("record.items") && !text.contains("self.title"),
        "{text}"
    );
}

#[test]
fn reads_ignore_identifiers_in_comments_and_strings() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("work.py"),
        r#"def run_dispatch(payload, fallback):
    if not payload:
        return fallback
    # never call legacy_handler
    return "legacy_handler"

def legacy_handler(payload):
    if payload:
        return 4
    return 5
"#,
    )
    .unwrap();
    let text = cli(
        dir.path(),
        &[
            "search",
            "run_dispatch payload fallback",
            ".",
            "--session",
            "reads",
        ],
    );
    assert!(
        text.contains("run_dispatch") && !text.contains("Optional reads"),
        "{text}"
    );
}

#[test]
fn optional_exact_reads_preserve_compaction_and_escape_paths() {
    let dir = tempfile::tempdir().unwrap();
    let query = "run_dispatch payload fallback";
    let mut src =
        "def run_dispatch(payload, fallback):\n    if not payload:\n        return fallback\n"
            .to_string();
    for i in 0..92 {
        src.push_str(&format!("    result{i} = payload + {i}\n"));
    }
    src.push_str("    return result91\n");
    fs::write(dir.path().join("work & queue.py"), src).unwrap();
    let args = ["search", query, ".", "--session", "reads"];
    let first = cli(dir.path(), &args);
    assert!(
        first.contains("- \"work & queue.py:6-94\"  run_dispatch")
            && first.contains("result1 = payload + 1")
            && first.contains("result91 = payload + 91")
            && first.contains("return result91")
            && !first.contains("result60"),
        "{first}"
    );
    assert!(!cli(dir.path(), &args).contains("Optional reads"));
    let gap = cli(
        dir.path(),
        &["extract", "work & queue.py:6-94", "--exact-lines"],
    );
    assert!(
        gap.contains("result2 = payload + 2")
            && gap.contains("result60")
            && gap.contains("result90 = payload + 90")
            && !gap.contains("return result91"),
        "{gap}"
    );
    let xml = cli(
        dir.path(),
        &[
            "search",
            query,
            ".",
            "--session",
            "xml",
            "--format",
            "outline-xml",
        ],
    );
    assert!(
        xml.contains("<read_option symbol=\"run_dispatch\"")
            && xml.contains("work &amp; queue.py:6-94")
            && xml.contains("exact_lines=\"true\""),
        "{xml}"
    );
    for extra in [
        vec![],
        vec!["--session", "budget", "--max-tokens", "1000"],
        vec!["--session", "single", "--max-results", "1"],
    ] {
        let mut args = vec!["search", query, "."];
        args.extend(extra);
        assert!(!cli(dir.path(), &args).contains("Optional reads"));
    }
}

const JOIN_ENTRIES: &str = r#"function joinEntries(entries, minLength) {
    if (!entries.length) { return ''; }
    return entries.filter(e => e.length >= minLength).join(',');
}
"#;
const LOAD_ENTRIES: &str = r#"const loadEntries = (input) => {
    return joinEntries(input);
};
"#;

fn entries_page(module: &str, caller: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("other.js"), module).unwrap();
    fs::write(dir.path().join("work.js"), caller).unwrap();
    cli(
        dir.path(),
        &["search", "joinEntries loadEntries entries minLength", "."],
    )
}

#[test]
fn renamed_import_with_same_local_name_is_not_a_link() {
    let out = entries_page(
        &format!("export {JOIN_ENTRIES}"),
        &format!(
            "import {{ joinEntries as otherName }} from './other';\n\
             const joinEntries = JSON.stringify;\n{LOAD_ENTRIES}"
        ),
    );
    assert!(
        out.contains("entries.filter") && !out.contains("return joinEntries(input)"),
        "{out}"
    );
}

#[test]
fn requested_importers_keep_direct_and_separate_exports() {
    let named = "import {joinEntries} from './other';";
    for (module, binding) in [
        (format!("export {JOIN_ENTRIES}"), named),
        (format!("{JOIN_ENTRIES}export {{joinEntries}};"), named),
        (
            format!("export default {JOIN_ENTRIES}"),
            "import joinEntries from './other';",
        ),
        (
            format!("{JOIN_ENTRIES}module.exports = {{joinEntries}};"),
            "const {joinEntries} = require('./other');",
        ),
        (
            format!("{JOIN_ENTRIES}module.exports = joinEntries;"),
            "const joinEntries = require('./other');",
        ),
    ] {
        let out = entries_page(&module, &format!("{binding}\n{LOAD_ENTRIES}"));
        assert!(
            out.contains("entries.filter") && out.contains("return joinEntries(input)"),
            "{module}\n{binding}\n{out}"
        );
    }
}

#[test]
fn a_shadowed_import_or_conditional_export_write_cannot_restore_a_caller() {
    let module = format!("export {JOIN_ENTRIES}");
    for (source, caller) in [
        (
            module.clone(),
            LOAD_ENTRIES.replace("(input) =>", "(input, joinEntries) =>"),
        ),
        (
            format!("{module}if (legacy) {{ joinEntries = JSON.stringify; }}"),
            LOAD_ENTRIES.to_owned(),
        ),
    ] {
        let out = entries_page(
            &source,
            &format!("import {{joinEntries}} from './other';\n{caller}"),
        );
        assert!(
            out.contains("entries.filter") && !out.contains("return joinEntries(input)"),
            "{source}\n{caller}\n{out}"
        );
    }
}

#[test]
fn identical_local_receiver_spellings_do_not_link_implementations() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("jobs.rs"),
        r#"impl Ledger {
    fn finish_queue(&mut self, status: QueueStatus) {
        self.pending = status;
    }
}
trait SendMail { fn finish_queue(&self, name: &str); }
impl Report {
    pub fn export_pdf(&self, ctx: &impl SendMail) {
        ctx.finish_queue("pdf");
    }
    pub fn export_html(&self, ctx: &impl SendMail) {
        ctx.finish_queue("html");
    }
}
"#,
    )
    .unwrap();
    let out = cli(
        dir.path(),
        &[
            "search",
            "finish_queue QueueStatus export_pdf export_html pending",
            ".",
        ],
    );
    assert!(
        out.contains("self.pending") && !out.contains("ctx.finish_queue"),
        "{out}"
    );
}

#[test]
fn keyword_page_retains_small_lexical_matches() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("compute.py"),
        r#"def locate_record(items, price, currency):
    if items:
        return items.get(price, currency)
    return 0

def export_cache():
    print("disjoint")

CONFIG = {"rounding": "half_up", "currency": "EUR"}
"#,
    )
    .unwrap();
    let args = [
        "search",
        "locate_record export_cache items price currency rounding",
        ".",
        "--session",
        "quotes",
    ];
    let first = cli(dir.path(), &args);
    let second = cli(dir.path(), &args);
    assert!(
        first.contains("items.get") && second.contains("half_up"),
        "{first}\n{second}"
    );
}

#[test]
fn matching_class_name_in_another_file_does_not_set_the_receiver() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("live.py"),
        r#"class Registry:
    def submit_job(self, queue, priority):
        if not queue:
            return False
        self.queue.append(priority)
        return True

    def apply_job(self, priority):
        self.priority = priority
        return True
"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("archived.py"),
        r#"class Archive:
    class Registry:
        def retrieve_job(self):
            return self.stale_pending_items
"#,
    )
    .unwrap();
    let out = cli(
        dir.path(),
        &[
            "search",
            "Registry submit_job retrieve_job apply_job queue priority",
            ".",
        ],
    );
    assert!(
        out.contains("self.queue.append") && !out.contains("self.stale_pending_items"),
        "{out}"
    );
}

#[test]
fn a_reassigned_export_cannot_connect_two_functions() {
    for assignment in [
        "joinEntries = JSON.stringify;",
        "({joinEntries} = require('./modern'));",
        "if (legacy) { joinEntries = JSON.stringify; }",
    ] {
        let out = entries_page(
            &format!("{JOIN_ENTRIES}{assignment}\nmodule.exports = {{joinEntries}};\n"),
            &format!("const {{joinEntries}} = require('./other');\n{LOAD_ENTRIES}"),
        );
        assert!(
            out.contains("entries.filter") && !out.contains("return joinEntries(input)"),
            "{assignment}\n{out}"
        );
    }
}

#[test]
fn requested_sibling_can_explain_the_other_operation_without_a_call_label() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("ledgers.rs"),
        r#"impl Ledger {
    pub fn close_store(&self) {
        self.transaction().mark_state(Message::Shutdown);
    }
    pub fn cancel_write(&self) {
        self.transaction().mark_state(Message::Cancelled);
    }
}
"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("txn.rs"),
        r#"impl Transaction {
    pub fn mark_state(&mut self,event:Message) {
        if event == Message::Cancelled {
            self.pending.clear();
        }
        self.commit(event);
    }
}
"#,
    )
    .unwrap();
    let out = cli(
        dir.path(),
        &[
            "search",
            "close_store cancel_write mark_state Cancelled",
            ".",
        ],
    );
    assert!(
        out.contains("Message::Shutdown")
            && out.contains("transaction().mark_state(Message::Cancelled)")
            && out.contains("self.pending.clear()")
            && !out.contains("called from"),
        "{out}"
    );
}

#[test]
fn compact_importer_keeps_the_call_that_connects_it() {
    let mut src = String::from("const {joinEntries} = require('./other');\nclass Session {\n  loadEntries(input) {\n    if (input == null) {\n      return null;\n    }\n");
    for i in 0..45 {
        src.push_str(&format!("    input = this.transform(input, {i});\n"));
    }
    src.push_str("    return joinEntries(input);\n  }\n}\n");
    let out = entries_page(
        &format!("{JOIN_ENTRIES}module.exports = {{joinEntries}};\n"),
        &src,
    );
    assert!(
        out.contains("entries.filter")
            && out.contains("return joinEntries(input)")
            && !out.contains("this.transform(input, 21)"),
        "{out}"
    );
}

#[test]
fn change_only_the_field_type_and_constructor_to_switch_the_visible_helper() {
    let dir = tempfile::tempdir().unwrap();
    for (owner, wanted, wrong) in [
        ("FrontCache", "key * 23", "key + 71"),
        ("BackCache", "key + 71", "key * 23"),
    ] {
        fs::write(
            dir.path().join("page.ts"),
            r#"class FrontCache {
    probeSlot(key: number) {
        return key * 23;
    }
}
class BackCache {
    probeSlot(key: number) {
        return key + 71;
    }
}
class ReadPlan {
    private pages: OWNER = new OWNER();
    lookupBlock(key: number, capacity: number) {
        if (capacity <= 0) return 0;
        const slot = this.pages.probeSlot(key);
        return slot % capacity;
    }
}
"#
            .replace("OWNER", owner),
        )
        .unwrap();
        let out = cli(
            dir.path(),
            &["search", "lookupBlock probeSlot capacity slot", "."],
        );
        assert!(
            out.contains("this.pages.probeSlot") && out.contains(wanted) && !out.contains(wrong),
            "{out}"
        );
        let path = dir.path().join("page.ts");
        let code = fs::read_to_string(&path).unwrap();
        for write in [
            r#"this["pages"] = new BackCache();"#,
            "Object.assign(this, { pages: new FrontCache() });",
        ] {
            fs::write(
                &path,
                code.replace("const slot", &format!("{write}\n        const slot")),
            )
            .unwrap();
            let out = cli(
                dir.path(),
                &["search", "lookupBlock probeSlot capacity slot", "."],
            );
            assert!(
                out.contains("this.pages.probeSlot")
                    && !out.contains(wanted)
                    && !out.contains(wrong),
                "{out}"
            );
        }
    }
}

#[test]
fn tuple_assignment_invalidates_constructor_evidence() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("router.py"),
        r#"class PersistedStore:
    def issue_hash(self, key):
        return hash(key[0]) ^ 31

class MemoryStore:
    def issue_hash(self, key):
        return hash(key) + 123

class Dispatcher:
    def __init__(self, remote):
        self.store = PersistedStore()
        self.store, self.old = remote, self.store

    def select_shard(self, key, partitions):
        if partitions < 1:
            return 0
        hashed = self.store.issue_hash(key)
        return hashed % partitions
"#,
    )
    .unwrap();
    let out = cli(
        dir.path(),
        &["search", "select_shard issue_hash partitions hashed", "."],
    );
    assert!(
        out.contains("self.store.issue_hash") && !out.contains("return hash("),
        "{out}"
    );
}

#[test]
fn overriding_an_instance_method_invalidates_the_constructor_hint() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("router.js"),
        r#"class PersistedStore {
    issueHash(key) {
        return key.length + 31;
    }
}
class MemoryStore {
    issueHash(key) {
        return key.length + 123;
    }
}
function selectShard(incoming, key, partitions) {
    if (partitions < 1) return 0;
    const store = new PersistedStore();
    store.issueHash = incoming.issueHash.bind(incoming);
    const hashed = store.issueHash(key);
    return hashed % partitions;
}
"#,
    )
    .unwrap();
    let out = cli(
        dir.path(),
        &["search", "selectShard issueHash partitions hashed", "."],
    );
    assert!(
        out.contains("store.issueHash(key)") && !out.contains("return key.length"),
        "{out}"
    );
}

#[test]
fn optional_reads_target_a_local_passage_in_large_functions() {
    let dir = tempfile::tempdir().unwrap();
    let mut src = String::from("def rebuild_queue(payload, fallback):\n");
    for i in 0..200 {
        src.push_str(&format!("    result{i} = {i}\n"));
    }
    src.push_str("    if not payload:\n        return fallback\n    return result199\n");
    fs::write(dir.path().join("main.py"), &src).unwrap();
    let first = cli(
        dir.path(),
        &[
            "search",
            "rebuild_queue payload fallback",
            ".",
            "--session",
            "local",
            "--max-results",
            "20",
            "--max-tokens",
            "8000",
        ],
    );
    assert!(!first.contains("result195 ="), "{first}");
    let row = first.lines().find(|s| s.starts_with("- main.py:")).unwrap();
    assert!(row.ends_with("partial body"), "{first}");
    let target = row.split_whitespace().nth(1).unwrap();
    let (_, span) = target.split_once(':').unwrap();
    let (lo, hi) = span.split_once('-').unwrap();
    let (lo, hi) = (lo.parse::<usize>().unwrap(), hi.parse::<usize>().unwrap());
    // The branch itself is already visible. The read should expose the
    // preceding local passage without duplicating the branch.
    assert!(
        first.contains("if not payload:") && first.contains("return fallback"),
        "{first}"
    );
    assert!(lo <= 197 && hi == 200 && hi - lo < 120, "{row}");
    let exact = cli(
        dir.path(),
        &["extract", "--exact-lines", "--format", "json", "--", target],
    );
    let parsed: Value = serde_json::from_str(&exact).unwrap();
    assert_eq!(
        parsed["results"][0]["code"],
        src.lines()
            .skip(lo - 1)
            .take(hi - lo + 1)
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn explicit_calls_retain_names_literal_quotes_and_scope_filters() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("store.rs"),
        "fn is_empty() -> bool { true }\nfn copy() {}\nfn readMessage(value: i32) {}\n",
    )
    .unwrap();
    fs::write(
        root.join("other.py"),
        "def readMessage(data): return data\n",
    )
    .unwrap();
    for query in ["copy()", "is_empty()", "is_empty() AND ext:rs"] {
        let result = cli(root, &["search", query, "."]);
        assert!(
            result.contains(&format!("fn {}", query.split_whitespace().next().unwrap())),
            "{result}"
        );
    }
    for query in [
        r#""readMessage"() AND type:"rs""#,
        "readMessage() AND ext:rs",
        "store::readMessage() ext:rs",
    ] {
        let result = cli(root, &["search", query, "."]);
        assert!(result.contains("fn readMessage(value"), "{query}: {result}");
        assert!(!result.contains("other.py"), "{query}: {result}");
    }
    for query in [r#""readMessage"() AND type:"go""#, r#""readMessage()""#] {
        let result = cli(root, &["search", query, "."]);
        assert!(result.contains("No results found."), "{result}");
        assert!(!result.contains("Failed to parse"), "{result}");
    }
}

#[test]
fn a_quoted_symbol_does_not_erase_a_caller_or_a_literal_comparison() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("lib.py"),
        "def parseHeader(data): return data\ndef normal(): return 'placeholder'\n",
    )
    .unwrap();
    fs::write(
        root.join("client.py"),
        "def invoke(data): return parseHeader(data)\ndef check(response): return response == \"normal\"\n",
    )
    .unwrap();
    for query in [
        r#"Where is "parseHeader" used?"#,
        "Which methods invoke parseHeader()?",
        r#"Where is "normal" checked in the response?"#,
    ] {
        let result = cli(root, &["search", query, "."]);
        assert!(result.contains("client.py"), "{query}: {result}");
    }
    for query in [
        r#"How does "parseHeader"() work?"#,
        r#"How does "parseHeader" work and what does it do?"#,
    ] {
        let result = cli(root, &["search", query, "."]);
        assert!(
            result.contains("def parseHeader(data)"),
            "{query}: {result}"
        );
    }
}

#[test]
fn a_named_call_reaches_its_declaration_despite_common_question_words() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for i in 0..40 {
        fs::write(
            root.join(format!("metrics{i}.py")),
            format!("def other_{i}(values):\n    return values\n"),
        )
        .unwrap();
    }
    fs::write(
        root.join("converter.py"),
        "def convert(data):\n    return data.json()\n",
    )
    .unwrap();
    let result = cli(
        root,
        &[
            "search",
            "Which values does convert() return",
            ".",
            "--max-results",
            "1",
        ],
    );
    assert!(result.contains("def convert(data)"), "{result}");
}

#[test]
fn a_requested_read_does_not_cross_the_named_owner() {
    let dir = tempfile::tempdir().unwrap();
    let mut names = vec![
        "price_ticket",
        "calculate_fare",
        "grant_discount",
        "price_route",
        "check_cost",
        "meter_charge",
        "surcharge_fee",
        "assess_path",
        "refresh_rate",
    ];
    for (i, name) in names.iter().enumerate() {
        let code = if *name == "meter_charge" {
            "class LegacyParking:\n    def meter_charge(self, minutes, price):\n        if minutes > 5:\n            return price * 5\n        return price\n".to_owned()
        } else {
            format!("def {name}(distance, price):\n    if distance > {i}:\n        return price * {i}\n    return price\n")
        };
        fs::write(dir.path().join(format!("{name}.py")), code).unwrap();
    }

    for (i, operation) in [
        "meter_charge",
        "RailTicket.meter_charge",
        "RailTicket::meter_charge",
        "LegacyParking.meter_charge",
    ]
    .into_iter()
    .enumerate()
    {
        names[5] = operation;
        let query = format!("How do {} charge for a long trip?", names.join(" and "));
        for format in ["outline", "outline-xml"] {
            let output = cli(
                dir.path(),
                &[
                    "search",
                    &query,
                    ".",
                    "--session",
                    &format!("owner-{format}-{i}"),
                    "--format",
                    format,
                ],
            );
            let read = output.lines().find(|line| {
                (line.starts_with("- ") || line.starts_with("<read_option "))
                    && line.contains("meter_charge.py:")
            });
            if i == 0 {
                assert!(read.is_some(), "{output}");
            } else if i == 3 {
                assert!(
                    output.contains("LegacyParking") && output.contains("def meter_charge"),
                    "{output}"
                );
            } else {
                assert!(read.is_none(), "{output}");
            }
        }
    }
}
