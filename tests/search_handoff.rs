//! Exact follow-ups must refer only to unrendered code at real source coordinates.
use serde_json::Value;
use std::{fs, path::Path, process::Command};

fn cli(root: &Path, args: &[&str]) -> String {
    let cmd = Command::new(env!("CARGO_BIN_EXE_probe"))
        .args(args)
        .current_dir(root)
        .env("HOME", root)
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .output()
        .unwrap();
    assert!(
        cmd.status.success(),
        "{}",
        String::from_utf8_lossy(&cmd.stderr)
    );
    String::from_utf8(cmd.stdout).unwrap()
}

fn job_source() -> String {
    let mut src = String::from(
        r#"const workPool = capacity => {
    const waiting = [];
    let runningCount = 0;
    const finish = () => {
        runningCount--;
        if (waiting.length > 0) {
            const wake = waiting.shift();
            wake();
        }
    };

    const start = async task => {
        runningCount++;
        const token = beginTransaction();
        try {
            const value = await task();
            record(value);
        } finally {
            release(token);
        }
        finish();
    };
    const submit = fn => {
        waiting.push(() => start(fn));
        if (runningCount < capacity) {
            waiting.shift()();
        }
    };
"#,
    );
    for i in 1..=12 {
        src.push_str(&format!(
            "    const item{i} = () => {{\n        return capacity;\n    }};\n"
        ));
    }
    src.push_str("    return submit;\n};\n");
    src
}

const QUERY: &str = "workPool finish start submit";
const FILE: &str = "task, queue.js";

#[test]
fn one_literal_read_recovers_two_named_helpers_without_expanding_the_container() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FILE);
    let src = larger_job();
    fs::write(&path, &src).unwrap();
    let out = cli(dir.path(), &["search", QUERY, "."]);
    assert!(
        !out.contains("wake();") && !out.contains("record(value);"),
        "{out}"
    );
    let hints: Vec<Value> = out
        .lines()
        .filter_map(|l| l.strip_prefix("Follow-up: "))
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(hints.len(), 1, "{out}");
    assert_eq!(hints[0]["arguments"]["exact_lines"], true);
    let file = path.canonicalize().unwrap().display().to_string();
    assert_eq!(
        hints[0]["arguments"]["targets"],
        format!("\"{file}:5-9\", \"{file}:13-24\"")
    );
    let read = cli(
        dir.path(),
        &[
            "extract",
            "--format",
            "json",
            "--exact-lines",
            "--",
            &format!("{file}:5-9"),
            &format!("{file}:13-24"),
        ],
    );
    let result: Value = serde_json::from_str(&read).unwrap();
    let blocks = result["results"].as_array().unwrap();
    assert_eq!(blocks.len(), 2);
    for (block, (a, b)) in blocks.iter().zip([(5, 9), (13, 24)]) {
        assert_eq!(
            block["code"],
            src.lines()
                .skip(a - 1)
                .take(b - a + 1)
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
    let xml = cli(
        dir.path(),
        &["search", QUERY, ".", "--format", "outline-xml"],
    );
    assert!(
        xml.contains("<follow_up>") && xml.contains(":5-9") && xml.contains(":13-24"),
        "{xml}"
    );
}

#[test]
fn a_clipped_or_ignored_target_is_not_offered() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join(".git")).unwrap();
    fs::write(dir.path().join(".gitignore"), "/package/\n").unwrap();
    let pkg = dir.path().join("package");
    fs::create_dir(&pkg).unwrap();
    fs::write(pkg.join(FILE), larger_job()).unwrap();
    let out = cli(&pkg, &["search", QUERY, "."]);
    assert!(out.contains("runningCount"), "{out}");
    assert!(!out.contains("Follow-up:"), "{out}");
    fs::write(dir.path().join(".gitignore"), "").unwrap();
    let short = cli(&pkg, &["search", QUERY, ".", "--max-tokens", "20"]);
    assert!(!short.contains("Follow-up:"), "{short}");
}

#[test]
fn compact_named_definition_only_suggests_readable_continuations() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join(".git")).unwrap();
    let pkg = dir.path().join("package");
    fs::create_dir(&pkg).unwrap();
    let body = format!(
        "def process_records(values):\n{}    return len(values)\n",
        "    trace(values)\n".repeat(24)
    );
    fs::write(pkg.join("records.py"), body).unwrap();
    let args = ["search", "process_records", ".", "--max-tokens", "100"];
    let readable = cli(&pkg, &args);
    assert!(
        readable.contains("Continue reading the named definition"),
        "{readable}"
    );
    fs::write(dir.path().join(".gitignore"), "/package/\n").unwrap();
    let ignored = cli(&pkg, &args);
    assert!(ignored.contains("def process_records"), "{ignored}");
    assert!(!ignored.contains("Follow-up:"), "{ignored}");
}

#[test]
fn visible_delegate_must_be_readable_by_exact_extract() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join(".git")).unwrap();
    let pkg = dir.path().join("package");
    fs::create_dir(&pkg).unwrap();
    fs::write(
        pkg.join("billing.py"),
        r#"def calculate_discounted_price(order):
    price = order.price
    return apply_discount(price, order)

def apply_discount(price, order):
    if order.loyalty:
        return price * 0.75
    return price
"#,
    )
    .unwrap();
    let args = [
        "search",
        "How do we calculate the discounted price of an order?",
        ".",
        "--max-results",
        "1",
    ];
    let readable = cli(&pkg, &args);
    assert!(
        readable.contains("apply_discount invoked at line 3"),
        "{readable}"
    );
    fs::write(dir.path().join(".gitignore"), "/package/\n").unwrap();
    let ignored = cli(&pkg, &args);
    assert!(ignored.contains("return apply_discount("), "{ignored}");
    assert!(!ignored.contains("Follow-up:"), "{ignored}");
}

fn larger_job() -> String {
    job_source().replace("record(value);", "record(value);\n            dispatch(value);\n            checkpoint(value);\n            notify(value);\n            archive(value);")
}

#[test]
fn tiny_gaps_do_not_need_another_call() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(FILE), job_source()).unwrap();
    let out = cli(
        dir.path(),
        &["search", "workPool finish waiting submit", "."],
    );
    assert!(
        out.contains("runningCount--;") && out.contains("wake();"),
        "{out}"
    );
    assert!(!out.contains("Follow-up:"), "{out}");
    assert!(!out.contains("record(value)"), "{out}");
}

#[test]
fn the_requested_name_must_appear_in_a_visible_call() {
    let source = r#"class SizeCounter:
    def record(self, item):
        if item is None:
            return False
        self.used += len(item)
        return self.used > self.maximum

def dispatchRecord(item, maximum):
    counter = SizeCounter(maximum)
    return counter.record(item)
"#;
    let dir = tempfile::tempdir().unwrap();
    for (use_site, offered) in [
        ("counter.record(item)", true),
        ("'counter.record(item)'", false),
        ("counter.record", false),
    ] {
        fs::write(
            dir.path().join("cache.py"),
            source.replace("counter.record(item)", use_site),
        )
        .unwrap();
        let out = cli(
            dir.path(),
            &[
                "search",
                "dispatchRecord SizeCounter record maximum",
                ".",
                "--max-results",
                "1",
            ],
        );
        assert_eq!(out.contains("Compare record at line 10"), offered, "{out}");
        if offered {
            assert!(out.contains("cache.py:2-6"), "{out}");
        }
    }
}

#[test]
fn lexical_default_limits_rendered_source_and_leaves_the_rest_for_paging() {
    use std::collections::BTreeSet;
    let dir = tempfile::tempdir().unwrap();
    for i in 0..65 {
        let src: String = (0..32)
            .map(|j| format!("record_{i}_{j} = \"classic marker with pattern {i} unit {j}\"\n"))
            .collect();
        fs::write(dir.path().join(format!("module{i}.py")), src).unwrap();
    }
    let search = |extra: &[&str]| {
        let mut args = vec!["search", "classic marker", "."];
        args.extend(extra);
        cli(dir.path(), &args)
    };
    fn records(text: &str) -> BTreeSet<&str> {
        text.lines()
            .filter_map(|line| line.split_once("record_").map(|(_, suffix)| suffix))
            .collect()
    }
    let args = ["--session", "lexical-pages"];
    let first = search(&args);
    let second = search(&args);
    let wide = search(&["--max-results", "99999"]);
    let tokens = first
        .lines()
        .find_map(|line| line.strip_prefix("Total tokens returned: "))
        .unwrap()
        .parse::<usize>()
        .unwrap();
    assert!(tokens > 0 && tokens <= 20_000);
    assert!(first.contains("Default outline ceiling: 20000"));
    assert!(first.contains("probe extract --bounded-lines file:start-end"));
    assert!(first.contains("same query and --session"));
    let standalone = search(&[]);
    assert!(standalone.contains("probe extract --bounded-lines file:start-end"));
    assert!(standalone.contains("Increase --max-tokens"));
    assert!(!standalone.contains("same query and --session"));
    let token = standalone
        .split_once("--session ")
        .unwrap()
        .1
        .split_whitespace()
        .next()
        .unwrap();
    assert!(token.starts_with("new:"));
    let resumed = search(&["--session", token]);
    assert_eq!(records(&standalone), records(&first));
    assert_eq!(records(&resumed), records(&second));
    assert!(!wide.contains("Default outline ceiling:"));
    assert_eq!(records(&wide).len(), 65 * 32);
    assert!(!records(&second).is_empty());
    assert!(records(&first).is_disjoint(&records(&second)));
    assert_eq!(&records(&first) | &records(&second), records(&wide));
    let xml = search(&["--format", "outline-xml"]);
    assert!(!xml.contains("--session new:"));
    assert!(xml.contains("<max_tokens>20000</max_tokens><truncated>true</truncated>"));
    assert_eq!(records(&xml).len(), records(&first).len());
}

#[test]
fn a_type_header_does_not_unbound_its_lexical_tail() {
    use std::collections::BTreeSet;
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("ClassicMarker.py"),
        "class ClassicMarker:\n    pass\n",
    )
    .unwrap();
    for i in 0..12 {
        let code: String = (0..150)
            .map(|j| format!("record_{i}_{j} = ClassicMarker(\"classic marker with pattern {i} unit {j}\")\n"))
            .collect();
        fs::write(dir.path().join(format!("module{i}.py")), code).unwrap();
    }
    let search = |flags: &[&str]| {
        let mut args = vec!["search", "ClassicMarker", "."];
        args.extend(flags);
        cli(dir.path(), &args)
    };
    fn records(body: &str) -> BTreeSet<&str> {
        body.lines()
            .filter_map(|s| s.split_once("record_")?.1.split_whitespace().next())
            .collect()
    }
    let first = search(&["--session", "mixed"]);
    let second = search(&["--session", "mixed"]);
    let full = search(&["--max-results", "99999"]);
    assert!(first.contains("Implementation\n") && first.contains("class ClassicMarker"));
    assert!(first.contains("Default outline ceiling: 20000"));
    assert!(first.contains("same query and --session"));
    let tokens = first
        .lines()
        .find_map(|s| s.strip_prefix("Total tokens returned: "))
        .unwrap()
        .parse::<usize>()
        .unwrap();
    assert!((1..=20_000).contains(&tokens));
    assert!(!full.contains("Default outline ceiling"));
    assert_eq!(records(&full).len(), 1800);
    assert!(!records(&second).is_empty());
    assert!(records(&first).is_disjoint(&records(&second)));
    assert_eq!(&records(&first) | &records(&second), records(&full));
    let xml = search(&["--format", "outline-xml"]);
    assert!(xml.contains("<max_tokens>20000</max_tokens><truncated>true</truncated>"));
    assert_eq!(records(&xml), records(&first));
}

#[test]
fn a_quoted_spelling_cannot_hide_the_corresponding_identifier() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("direct.py"), "sample = \"FooBar\"\n").unwrap();
    fs::write(
        dir.path().join("impl.py"),
        "def foo_bar(x):\n    return x * 137\n",
    )
    .unwrap();
    for i in 0..6 {
        fs::write(
            dir.path().join(format!("client{i}.py")),
            "def process(i):\n    return foo_bar(i)\n",
        )
        .unwrap();
    }
    let text = cli(dir.path(), &["search", "FooBar", "."]);
    assert!(
        text.contains("def foo_bar(x)") && text.contains("return x * 137"),
        "{text}"
    );
    assert_eq!(text.matches("return foo_bar(i)").count(), 6, "{text}");
}

#[test]
fn excluding_filename_matches_also_disables_owner_priority() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("InvoiceRate.py"),
        "def compute():\n    return invoice * rate\n",
    )
    .unwrap();
    for i in 0..6 {
        fs::write(
            dir.path().join(format!("helper{i}.py")),
            format!("def invoke_{i}():\n    return get_setting(\"InvoiceRate\")\n"),
        )
        .unwrap();
    }
    let mut args = vec!["search", "InvoiceRate", ".", "--max-tokens", "2000"];
    let normal = cli(dir.path(), &args);
    assert!(
        normal.find("return invoice * rate").unwrap() < normal.find("return get_setting").unwrap()
    );
    args.push("--exclude-filenames");
    let content = cli(dir.path(), &args);
    assert_eq!(
        content.matches("return get_setting").count(),
        6,
        "{content}"
    );
    assert!(
        content.rfind("return get_setting").unwrap()
            < content.find("return invoice * rate").unwrap()
    );
}

#[test]
fn a_large_leading_method_keeps_its_outline_on_a_one_result_page() {
    let dir = tempfile::tempdir().unwrap();
    let mut source = String::from("def foo_bar(x):\n");
    for i in 0..460 {
        source.push_str(&format!("    x += {i}\n"));
    }
    source.push_str("    return x * 137\n");
    fs::write(dir.path().join("impl.py"), source).unwrap();
    fs::write(
        dir.path().join("other.py"),
        "description = \"FooBar guide\"\n",
    )
    .unwrap();
    let text = cli(
        dir.path(),
        &[
            "search",
            "FooBar",
            ".",
            "--max-tokens",
            "2000",
            "--max-results",
            "1",
        ],
    );
    assert!(
        text.contains("def foo_bar(x)") && text.contains("return x * 137"),
        "{text}"
    );
}

#[test]
fn whole_identifier_file_paging_reaches_split_terms_without_repeating() {
    use std::collections::BTreeSet;
    let dir = tempfile::tempdir().unwrap();
    let refs: String = (0..180)
        .map(|n| format!("result_{n} = read_value('RoutePlan', {n})\n"))
        .collect();
    fs::write(dir.path().join("binding.py"), refs).unwrap();
    for n in 0..12 {
        fs::write(
            dir.path().join(format!("other{n}.py")),
            format!("part_{n} = 'choose a route and a plan for delivery'\n"),
        )
        .unwrap();
    }
    let search = |flags: &[&str]| {
        let mut args = vec!["search", "RoutePlan", "."];
        args.extend(flags);
        cli(dir.path(), &args)
    };
    fn shown(out: &str) -> BTreeSet<&str> {
        out.lines()
            .filter_map(|l| l.split_whitespace().nth(1))
            .filter(|word| word.starts_with("result_") || word.starts_with("part_"))
            .collect()
    }
    let first = search(&["--session", "compound"]);
    let rest = search(&["--session", "compound"]);
    let full = search(&["--max-results", "99999"]);
    assert_eq!(shown(&full).len(), 192);
    assert!(
        first.contains("Outline paused") && first.contains("same query and --session"),
        "{first}"
    );
    // Include the leading lexical file even when only split words matched.
    assert_eq!(first.matches("result_").count(), 180);
    assert!(first.contains("part_0"));
    assert_eq!(shown(&first).len(), 181);
    assert_eq!(shown(&rest).len(), 11);
    assert!(shown(&first).is_disjoint(&shown(&rest)));
    assert_eq!(&shown(&first) | &shown(&rest), shown(&full));
    let xml = search(&["--format", "outline-xml"]);
    assert!(xml.contains("<remaining_files>11</remaining_files>"));
    assert!(xml.contains("<truncated>true</truncated>"));
    assert!(xml.contains("part_0"));
    assert_eq!(xml.matches("result_").count(), 180);
}

#[test]
fn single_line_alternative_uses_the_normal_ast_reader() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join(".git")).unwrap();
    fs::write(root.path().join(".gitignore"), "/pkg/\n").unwrap();
    let pkg = root.path().join("pkg");
    fs::create_dir(&pkg).unwrap();
    fs::write(
        pkg.join("modes.py"),
        r#"class Writer:
    def write_report(self, data):
        return data.replace(" ", "_")

class Reader:
    def write_report(self, text):
        return text.split()
"#,
    )
    .unwrap();
    let args = ["search", "write_report", "."];
    let ignored = cli(&pkg, &args);
    assert!(ignored.contains("def write_report"), "{ignored}");
    assert!(!ignored.contains("Follow-up:"), "{ignored}");
    fs::write(root.path().join(".gitignore"), "").unwrap();
    let out = cli(&pkg, &args);
    let hint: Value = serde_json::from_str(
        out.lines()
            .find_map(|l| l.strip_prefix("Follow-up: "))
            .unwrap_or_else(|| panic!("{out}")),
    )
    .unwrap();
    let args = &hint["arguments"];
    assert!(args.get("exact_lines").is_none(), "{hint}");
    let target = args["targets"].as_str().unwrap();
    let read = cli(&pkg, &["extract", "--format", "json", "--", target]);
    let implementation: Value = serde_json::from_str(&read).unwrap();
    let code = implementation["results"][0]["code"].as_str().unwrap();
    assert!(
        code.contains("def write_report") && code.contains("return "),
        "{code}"
    );
}

#[test]
fn setting_search_separates_typed_reads_from_other_owners_and_shadow_names() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("configure.rs"),
        r#"
struct QueryOptions { strict_mode: bool }
impl QueryOptions {
    fn strict_mode(mut self, yes: bool) -> Self {
        self.strict_mode = yes;
        self
    }
}
"#,
    )
    .unwrap();
    fs::write(
        root.join("parser.rs"),
        r#"
fn parse(options: &QueryOptions) {
    if options.strict_mode { forbid_unknown_tokens(); }
}
"#,
    )
    .unwrap();
    fs::write(
        root.join("other.rs"),
        r#"
impl Receipt {
    fn print(&self) -> bool {
        if self.strict_mode { return unrelated() }
        false
    }
}
fn database(strict_mode: &Database) -> bool {
    if strict_mode.ready() { return unrelated() }
    true
}
fn issue(job: &Job) {
    if job.strict_mode { return unrelated(); }
}
"#,
    )
    .unwrap();
    fs::write(
        root.join("other.py"),
        "def other(options):\n    if options.strict_mode:\n        return unrelated()\n",
    )
    .unwrap();
    fs::write(
        root.join("app.rs"),
        r#"
fn configure() -> QueryOptions {
    QueryOptions::new().strict_mode(true)
}
"#,
    )
    .unwrap();
    let out = cli(
        root,
        &["search", "strict_mode", "--session", "settings-owner"],
    );
    assert!(
        out.contains("self.strict_mode = yes")
            && out.contains("forbid_unknown_tokens")
            && out.contains("QueryOptions::new()"),
        "{out}"
    );
    assert!(
        !out.contains("unrelated") && !out.contains("same-name use"),
        "{out}"
    );
    let single = cli(root, &["search", "strict_mode", "--max-results", "1"]);
    assert!(
        !single.contains("forbid_unknown_tokens") && !single.contains("QueryOptions::new()"),
        "{single}"
    );
}

#[test]
fn same_spelling_does_not_qualify_a_callback_or_nested_test() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("parser.js"),
        r#"
class Parser {
    strictMode(yes) { this.strictMode = yes; }
    run() {
        if (this.strictMode) { return strictParse() }
    }
}
function configure() {
    test('option', () => {
        return new Parser().strictMode(true);
    });
    return new Parser();
}
function computeTax(order) { return order.price; }
function setValues(computeTax) { return {computeTax: computeTax(3)}; }
function invoice(config) {
    if (config.computeTax) return 'extra';
}
"#,
    )
    .unwrap();
    let out = cli(root, &["search", "strictMode"]);
    assert!(
        out.contains("strictParse") && !out.contains("strictMode(true)"),
        "{out}"
    );
    let out = cli(root, &["search", "computeTax"]);
    assert!(!out.contains("'extra'"), "{out}");
}

#[test]
fn closing_labels_cannot_spend_the_next_files_match_budget() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let source = format!("def send(job, other):\n    size = 1\n{}    if job.valid:\n        notify(job)\n        size = job.limit\n    log(job)\n    trace(job)\n    emit(STRICT_MODE, size)\n{}    return job\n", "    log(job)\n".repeat(15), "    warn(job)\n".repeat(12));
    fs::write(root.join("engine.py"), source).unwrap();
    fs::write(
        root.join("z.py"),
        "def x():\n    return key(STRICT_MODE, item)\n",
    )
    .unwrap();
    for (flag, cap) in [
        ("--max-bytes", "155"),
        ("--max-bytes", "156"),
        ("--max-bytes", "157"),
        ("--max-tokens", "50"),
    ] {
        let out = cli(root, &["search", "STRICT_MODE", flag, cap]);
        assert!(
            out.contains("emit(STRICT_MODE")
                && out.contains("def x()")
                && out.contains("return key(STRICT_MODE"),
            "{flag} {cap}\n{out}"
        );
    }
}

#[test]
fn restoring_a_call_input_does_not_add_a_nested_side_effect() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for i in 0..6 {
        fs::write(root.join(format!("job{i}.js")), format!("function send{i}(job) {{\n    let size = 0;\n    if (job.valid) {{\n        if (job.shouldSendAlerts) {{\n            alert(job);\n        }}\n        size = job.limit;\n    }}\n    log(job);\n    trace(job);\n    emit(STRICT_MODE, size);\n}}\n")).unwrap();
    }
    let out = cli(root, &["search", "STRICT_MODE"]);
    assert_eq!(out.matches("emit(STRICT_MODE").count(), 6, "{out}");
    assert_eq!(out.matches("size = job.limit").count(), 6, "{out}");
    assert!(
        !out.contains("shouldSendAlerts") && !out.contains("alert(job)"),
        "{out}"
    );
}

#[test]
fn show_a_local_decision_without_expanding_the_entire_caller() {
    let dir = tempfile::tempdir().unwrap();
    let src = format!(
        "def read_limit(x):\n    return x.limit\n\ndef process(x):\n{}    limit = read_limit(x)\n    if limit > 0:\n        return emit(limit)\n    return None\n",
        "    audit(x)\n".repeat(30)
    );
    fs::write(dir.path().join("worker.py"), src).unwrap();
    let out = cli(
        dir.path(),
        &["search", "read_limit", "--max-tokens", "2000"],
    );
    for text in [
        "35     limit = read_limit(x)",
        "if limit > 0:",
        "return emit(limit)",
    ] {
        assert!(out.contains(text), "{out}");
    }
    assert!(!out.contains("audit(x)"), "{out}");
    let one = cli(dir.path(), &["search", "read_limit", "--max-results", "1"]);
    assert!(
        one.contains("return x.limit") && !one.contains("emit(limit)"),
        "{one}"
    );
}

#[test]
fn go_return_keeps_the_method_called_on_the_helper_result() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clock.go");
    let src = r#"package clock
import "time"

func readStamp(raw int64) time.Time {
    return time.Unix(raw, 0)
}

func display(raw int64) string {
    stamp := readStamp(raw)
    return stamp.String()
}
"#;
    fs::write(&path, src).unwrap();
    let out = cli(dir.path(), &["search", "readStamp"]);
    assert!(
        out.contains("stamp := readStamp(raw)") && out.contains("return stamp.String()"),
        "{out}"
    );
    let rebound = src.replace("return stamp.", "stamp = time.Now()\n    return stamp.");
    fs::write(&path, rebound).unwrap();
    let out = cli(dir.path(), &["search", "readStamp"]);
    assert!(
        out.contains("return time.Unix") && !out.contains("return stamp.String()"),
        "{out}"
    );
}

#[test]
fn long_java_caller_keeps_only_the_guard_on_the_switch_input() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Router.java");
    let src = r#"class Router {
    int routeCode(int value) {
        return value % 4;
    }

    int dispatch(int value, boolean paused) {
        value++;
        if (value < 0) return -1;
        switch (routeCode(value)) {
            case 0: return 10;
            default: return 20;
        }
    }
}
"#
    .replace("        value++;\n", &"        value++;\n".repeat(160));
    for (guard, expected) in [("value < 0", true), ("paused", false)] {
        fs::write(&path, src.replace("value < 0", guard)).unwrap();
        let out = cli(dir.path(), &["search", "routeCode"]);
        assert!(
            out.contains("int dispatch(")
                && out.contains("switch (routeCode(value))")
                && out.contains("case 0: return 10;")
                && out.contains("default: return 20;")
                && !out.contains("value++;"),
            "{out}"
        );
        assert_eq!(out.contains("return -1;"), expected, "{out}");
    }
}

#[test]
fn python_static_call_requires_an_unshadowed_class_name() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gate.py");
    let src = r#"class Gate:
    @staticmethod
    def read_code(ticket):
        return ticket.code

    def admit(self, ticket):
        if Gate.read_code(ticket) == 7:
            return "accepted"
        return "denied"
"#;
    for (params, expected) in [("self, ticket", true), ("self, ticket, Gate", false)] {
        fs::write(&path, src.replace("self, ticket", params)).unwrap();
        let out = cli(dir.path(), &["search", "read_code"]);
        assert!(out.contains("return ticket.code"), "{out}");
        assert_eq!(out.contains("if Gate.read_code(ticket)"), expected, "{out}");
        assert_eq!(out.contains("return \"accepted\""), expected, "{out}");
    }
}

#[test]
fn rust_match_requires_an_inherent_function_and_unshadowed_type() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("packet.rs");
    let src = r#"struct Decoder;
impl Decoder {
    fn decode_tag(tag: u8) -> u8 {
        tag & 7
    }
}

fn describe(tag: u8) -> &'static str {
    match Decoder::decode_tag(tag) {
        0 => "empty",
        _ => "payload",
    }
}
"#;
    fs::write(&path, src).unwrap();
    let out = cli(dir.path(), &["search", "decode_tag"]);
    assert!(
        out.contains("match Decoder::decode_tag(tag)")
            && out.contains("0 => \"empty\"")
            && out.contains("_ => \"payload\""),
        "{out}"
    );
    for other in [
        src.replace("impl Decoder", "impl Parse for Decoder"),
        src.replace("    match", "    use other::Decoder;\n    match"),
        format!(
            "{}\n}}",
            src.replace(
                "fn describe",
                "impl<Decoder: Parse> Parser<Decoder> {\nfn describe"
            )
        ),
    ] {
        fs::write(&path, other).unwrap();
        let out = cli(dir.path(), &["search", "decode_tag"]);
        assert!(
            out.contains("tag & 7") && !out.contains("=> \"payload\""),
            "{out}"
        );
    }
}

#[test]
fn guarded_call_keeps_its_input_and_only_the_reaching_default() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meter.py");
    let src = r#"class Meter:
    @staticmethod
    def render_hours(x):
        return str(round(x))

    def show(self, hours, scale):
        extra = 1
        if scale is None:
            scale = 60
        extra += 1
        scaled = hours * scale if scale else 0
        label = Meter.render_hours(scaled) if scale else "unknown"
        return label
"#;
    for (write, expected) in [("", true), ("        scale = hours\n", false)] {
        let noise = "        extra = 1\n".repeat(140);
        fs::write(
            &path,
            src.replace("        extra = 1\n", &noise).replace(
                "        extra += 1\n",
                &("        extra += 1\n".repeat(5) + write),
            ),
        )
        .unwrap();
        let out = cli(dir.path(), &["search", "render_hours"]);
        assert!(
            out.contains("Meter.render_hours(scaled)")
                && out.contains("scaled = hours")
                && !out.contains("extra ="),
            "{out}"
        );
        assert_eq!(out.contains("scale = 60"), expected, "{out}");
    }
}

#[test]
fn property_assignment_must_consume_the_unique_local_helper() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("parser.js");
    let src = r#"export default (api) => {
  const splitPair = (value) => {
    return value.split(':')
  }

  api.read = function (raw) {
    const [left, right] = splitPair(raw)
    return left + right
  }
}
"#;
    for (params, expected) in [
        ("raw", true),
        ("raw, splitPair", false),
        ("raw, {splitPair}", false),
    ] {
        fs::write(
            &path,
            src.replace("function (raw)", &format!("function ({params})")),
        )
        .unwrap();
        let out = cli(dir.path(), &["search", "splitPair"]);
        assert!(out.contains("value.split("), "{out}");
        assert_eq!(out.contains("return left + right"), expected, "{out}");
    }
}

#[test]
fn unrelated_bindings_must_not_suggest_a_caller() {
    for (file, src) in [
        ("app.go", "package app\nfunc check_enabled(x int) bool { return x > 0 }\nfunc process(x int) {\n    var first, second = false, check_enabled(x)\n    if first { println(\"ACCEPTED\") }\n    _ = second\n}\n"),
        ("app.go", "package app\nfunc check_enabled(x int) bool { return x > 0 }\nfunc process(x int) {\n    ok := check_enabled(x)\n    if ok := override(); ok { println(\"ACCEPTED\") }\n    _ = ok\n}\n"),
        ("app.js", "function check_enabled(value) { return !!value }\nfunction process(value) {\n    let ok = check_enabled(value);\n    const other = (ok = false);\n    if (ok) return 'ACCEPTED';\n}\n"),
        ("app.py", "def check_enabled(value):\n    return bool(value)\n\ndef process(value, flags):\n    ok = check_enabled(value)\n    if any(ok for ok in flags):\n        return 'ACCEPTED'\n"),
        ("App.cs", "class App {\n    bool check_enabled() { return true; }\n    string Run(System.Func<bool> check_enabled) {\n        if (check_enabled()) return \"ACCEPTED\";\n        return null;\n    }\n}\n"),
        ("App.cs", "class App {\n    bool check_enabled() { return true; }\n    string Run(App other) {\n        var flag = check_enabled();\n        if (other.flag) return \"ACCEPTED\";\n        return null;\n    }\n}\n"),
        ("app.py", "def check_enabled(value):\n    return bool(value)\n\nfrom other import check_enabled\n\ndef process(value):\n    if check_enabled(value):\n        return 'ACCEPTED'\n"),
        ("app.py", "def check_enabled(value):\n    return bool(value)\n\ndef process(value):\n    active = check_enabled(value)\n    active = override()\n    if active:\n        return 'ACCEPTED'\n"),
        ("app.js", "function check_enabled(value) {\n    return !!value;\n}\ncheck_enabled = replacement;\nfunction process(value) {\n    if (check_enabled(value)) return 'ACCEPTED';\n}\n"),
        ("app.rs", "struct Flags { enabled: bool }\nimpl Flags {\n    fn check_enabled(&self) -> bool { self.enabled }\n}\nstruct State { flags: Flags }\nimpl State {\n    fn process(&self) -> bool {\n        let unused = || { if self.flags.check_enabled() { println!(\"ACCEPTED\"); } };\n        false\n    }\n}\n"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(file), src).unwrap();
        let out = cli(dir.path(), &["search", "check_enabled"]);
        assert!(out.contains("check_enabled") && !out.contains("ACCEPTED"), "{file}: {out}");
    }
}

#[test]
fn typed_field_calls_keep_the_complete_chain() {
    let dir = tempfile::tempdir().unwrap();
    let src = "struct Settings { limit: usize }
impl Settings {
    fn read_limit(&self) -> usize {
        self.limit
    }
}
struct Worker { settings: Settings }
impl Worker {
    fn run(&self) {
        Factory::new()
            .configure(self.settings.read_limit())
            .finish();
    }
}
";
    let path = dir.path().join("worker.rs");
    fs::write(&path, src).unwrap();
    let out = cli(dir.path(), &["search", "read_limit"]);
    assert!(
        out.contains(".configure(") && out.contains(".finish();"),
        "{out}"
    );
    fs::write(path, src.replace("settings: Settings", "settings: Other")).unwrap();
    let out = cli(dir.path(), &["search", "read_limit"]);
    assert!(!out.contains(".finish();"), "{out}");
}

#[test]
fn rust_field_checks_can_span_inherent_implementations() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("worker.rs"),
        "struct Record { check_enabled: bool }
impl Record {
    fn check_enabled(&mut self, v: bool) { self.check_enabled = v; }
}
impl Record {
    fn process(&self) -> bool {
        if self.check_enabled { return true; }
        false
    }
}
",
    )
    .unwrap();
    let out = cli(dir.path(), &["search", "check_enabled"]);
    assert!(out.contains("if self.check_enabled"), "{out}");
}

#[test]
fn assignment_guards_and_incompatible_rust_implementations_are_not_evidence() {
    for (file, src) in [
        ("desk.js", "function check_ticket(pass) { return pass; }\nfunction admit(pass, station) {\n  let ticket = check_ticket(pass);\n  if (ticket = station.last) { return true; }\n  return false;\n}\n"),
        ("desk.py", "def check_ticket(user):\n    return user.ticket\n\ndef admit(user):\n    ticket = check_ticket(user)\n    if (ticket := user.previous):\n        return True\n    return False\n"),
        ("desk.rs", "struct Reader;\n#[cfg(feature = \"left\")]\nimpl Reader {\n fn check_ticket(&self) -> bool { true }\n}\n#[cfg(not(feature = \"left\"))]\nimpl Reader {\n fn admit(&self) -> bool {\n  if self.check_ticket() { return true; }\n  false\n }\n}\n"),
        ("desk.rs", "struct Reader<T>(T);\nimpl<T: Clone> Reader<T> {\n fn check_ticket(&self) -> bool { true }\n}\nstruct NoClone;\nstruct Gate { reader: Reader<NoClone> }\nimpl Gate {\n fn admit(&self) -> bool {\n  if self.reader.check_ticket() { return true; }\n  false\n }\n}\n"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(file), src).unwrap();
        let out = cli(dir.path(), &["search", "check_ticket"]);
        assert!(out.contains("check_ticket(") && !out.contains("admit("), "{src}\n{out}");
    }
}

#[test]
fn repeated_alternatives_preserve_the_outer_decision() {
    let dir = tempfile::tempdir().unwrap();
    let src = format!("function encodeKey(v) {{ return v.trim(); }}\nfunction store(v) {{\n{}    if (enabled(v)) {{\n        emit(encodeKey(v));\n    }} else {{\n        fallback(encodeKey(v));\n    }}\n}}\n", "    track(v);\n".repeat(30));
    fs::write(dir.path().join("adapter.js"), src).unwrap();
    let out = cli(dir.path(), &["search", "encodeKey"]);
    assert!(
        out.contains("if (enabled(v))")
            && out.contains("fallback(encodeKey(v))")
            && !out.contains("track(v);"),
        "{out}"
    );
}

#[test]
fn a_guessed_compound_keeps_a_shorter_operation_and_pages_split_words() {
    let dir = tempfile::tempdir().unwrap();
    let mut source = "def delivery_window(day):\n    return day + 1\n".to_owned();
    for n in 0..245 {
        source.push_str(&format!("result_{n} = delivery_window({n})\n"));
    }
    fs::write(dir.path().join("logic.py"), source).unwrap();
    for n in 0..16 {
        fs::write(
            dir.path().join(format!("other{n}.py")),
            format!("part_{n} = 'estimate next delivery window'\n"),
        )
        .unwrap();
    }
    let search = |flags: &[&str]| {
        let mut args = vec!["search", "EstimateDeliveryWindow", "."];
        args.extend(flags);
        cli(dir.path(), &args)
    };
    let first = search(&["--session", "estimated"]);
    let rest = search(&["--session", "estimated"]);
    let full = search(&["--max-results", "99999"]);
    let xml = search(&["--format", "outline-xml"]);
    for page in [&first, &xml] {
        assert!(
            page.contains("def delivery_window(day)") && !page.contains("part_"),
            "{page}"
        );
        assert_eq!(page.matches("result_").count(), 245);
    }
    assert!(first.contains("same query and --session"));
    assert!(xml.contains("<remaining_files>16</remaining_files>"));
    assert!(!rest.contains("result_"));
    assert_eq!(rest.matches("part_").count(), 16);
    assert_eq!(full.matches("part_").count(), 16);
    assert_eq!(full.matches("result_").count(), 245);
}

#[test]
fn compound_fallback_cannot_page_a_real_operation_behind_a_string() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("logic.py"),
        "def delivery_window(day):\n    return day + 1\n",
    )
    .unwrap();
    let examples: String = (0..245)
        .map(|n| format!("sample_{n} = \"estimate delivery window delivery_window({n})\"\n"))
        .collect();
    fs::write(dir.path().join("examples.py"), examples).unwrap();
    for n in 0..16 {
        fs::write(
            dir.path().join(format!("other{n}.py")),
            format!("part_{n} = 'estimate next delivery window'\n"),
        )
        .unwrap();
    }
    let page = cli(dir.path(), &["search", "EstimateDeliveryWindow"]);
    assert!(page.contains("def delivery_window(day)"), "{page}");
    assert!(
        page.find("def delivery_window(day)") < page.find("sample_0"),
        "{page}"
    );
}

#[test]
fn a_second_declarator_does_not_supply_the_first_value() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("app.js"), "function parseTicket(pass) { return pass; }\nfunction checkIn(pass, flag) {\n    const other = flag, value = parseTicket(pass);\n    if (other) { return 'bad'; }\n    return value;\n}\n").unwrap();
    let page = cli(dir.path(), &["search", "parseTicket"]);
    assert!(
        page.contains("parseTicket(pass)") && !page.contains("checkIn("),
        "{page}"
    );
}

#[test]
fn shorter_operation_can_start_with_a_visibility_modifier() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("Logic.java"),
        "class Logic {\n  private int deliveryWindow(int day) {\n    return day + 1;\n  }\n}\n",
    )
    .unwrap();
    let examples: String = (0..245)
        .map(|n| format!("sample_{n} = \"estimate delivery window deliveryWindow({n})\"\n"))
        .collect();
    fs::write(dir.path().join("examples.py"), examples).unwrap();
    for n in 0..16 {
        fs::write(
            dir.path().join(format!("other{n}.py")),
            format!("part_{n} = 'estimate next delivery window'\n"),
        )
        .unwrap();
    }
    let page = cli(dir.path(), &["search", "EstimateDeliveryWindow"]);
    assert!(
        page.contains("private int deliveryWindow(int day)"),
        "{page}"
    );
    assert!(
        page.find("private int deliveryWindow").unwrap() < page.find("sample_0").unwrap(),
        "{page}"
    );
}
