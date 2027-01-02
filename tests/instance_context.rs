//! Local data flow around a bare receiver.member hit in the default outline.
use std::{fs, process::Command};

fn search(files: &[(&str, &str)], query: &str, flags: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (path, source) in files {
        fs::write(dir.path().join(path), source).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", query, "."])
        .args(flags)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn cleanup_keeps_the_result_computed_before_it_and_returned_after_it() {
    let source = r#"package catalog
func loadEntry(stream *Stream) Entry {
    metrics.Start()
    refreshCatalog()
    checkQuota()
    logRequest()
    entry := decodeEntry(stream)
    stream.Close()
    return entry
}
"#;
    let test = r#"package catalog
func TestDecode(t *testing.T) {
    sample := decodeFixture(stream)
    stream.Close()
    verifySample(sample)
}
"#;
    let page = search(
        &[("catalog.go", source), ("catalog_test.go", test)],
        "stream.Close",
        &[],
    );
    for step in [
        "entry := decodeEntry(stream)",
        "stream.Close()",
        "return entry",
    ] {
        assert_eq!(page.matches(step).count(), 1, "{page}");
    }
    assert!(!page.contains("refreshCatalog()"), "{page}");
    assert!(!page.contains("decodeFixture"), "{page}");
}

#[test]
fn a_typed_result_can_be_returned_after_cleanup() {
    let source = "class Labels {\n    String finish(Buffer buf) {\n        String label = decode(buf);\n        buf.clear();\n        return label;\n    }\n}\n";
    let page = search(&[("Labels.java", source)], "buf.clear", &[]);
    assert!(page.contains("String label = decode(buf);"), "{page}");
    assert!(page.contains("return label;"), "{page}");
}

#[test]
fn field_write_keeps_setup_and_handoff_but_stops_at_an_unrelated_call() {
    let source = r#"function dispatch(pool: Pool, bytes: Uint8Array, topic: string) {
    const frame = pool.take();
    frame.reset();
    frame.channel = topic;
    frame.payload = bytes;
    outbound.push(frame);
    updateStatistics();
    recordLatency(frame);
    flushMetrics();
    notifyObservers();
}
"#;
    let page = search(&[("dispatch.ts", source)], "frame.payload", &[]);
    for step in [
        "const frame = pool.take();",
        "frame.reset();",
        "frame.channel = topic;",
        "frame.payload = bytes;",
        "outbound.push(frame);",
    ] {
        assert_eq!(page.matches(step).count(), 1, "{page}");
    }
    assert!(!page.contains("updateStatistics()"), "{page}");
    assert!(!page.contains("recordLatency(frame)"), "{page}");
    let page = search(&[("dispatch.ts", source)], "frame.channel", &[]);
    assert!(page.contains("frame.payload = bytes;"), "{page}");
    assert!(page.contains("outbound.push(frame);"), "{page}");
}

#[test]
fn receiver_reassignment_ends_the_chain() {
    let source = r#"def rotate(spool, records):
    spool = acquire()
    spool.append(records)
    spool.flush()
    spool = open_next_segment()
    spool.write_header()
    register_segment(spool)
    update_manifest()
    return spool
"#;
    let page = search(&[("segments.py", source)], "spool.flush", &[]);
    assert!(page.contains("spool.flush()"), "{page}");
    assert!(!page.contains("spool.write_header()"), "{page}");
    assert!(!page.contains("register_segment(spool)"), "{page}");
    let tuple = source.replace("spool = open_next", "spool, meta = open_next");
    let page = search(&[("segments.py", &tuple)], "spool.flush", &[]);
    assert!(!page.contains("spool.write_header()"), "{page}");
    let same = source.replace("spool = open_next_segment()\n    ", "");
    let page = search(&[("segments.py", &same)], "spool.flush", &[]);
    assert!(page.contains("spool.write_header()"), "{page}");
}

#[test]
fn an_omitted_assignment_cannot_license_a_later_return() {
    let source = r#"function save(stream) {
    const conn = open(stream);
    conn.start();
    const ticket = read(conn); alertUser();
    return ticket;
}
"#;
    let page = search(&[("stream.js", source)], "conn.start", &[]);
    assert!(page.contains("conn.start();"), "{page}");
    assert!(!page.contains("alertUser()"), "{page}");
    assert!(!page.contains("return ticket;"), "{page}");
    let single = source.replace(" alertUser();", "");
    let page = search(&[("stream.js", &single)], "conn.start", &[]);
    assert!(page.contains("return ticket;"), "{page}");
}

#[test]
fn a_result_can_drive_a_short_decision() {
    let source = r#"def upload(pool):
    token = pool.reserve()
    if not token:
        schedule_retry()
        return False
    report_progress()
    acquire_session()
    return send_request()
"#;
    let page = search(&[("send.py", source)], "pool.reserve", &[]);
    assert!(page.contains("schedule_retry()"), "{page}");
    assert!(page.contains("return False"), "{page}");
    assert!(!page.contains("report_progress()"), "{page}");
    let direct = source.replace(
        "token = pool.reserve()\n    if not token:",
        "if not pool.reserve():",
    );
    let page = search(&[("send.py", &direct)], "pool.reserve", &[]);
    assert!(page.contains("schedule_retry()"), "{page}");
    assert!(!page.contains("report_progress()"), "{page}");
}

#[test]
fn unrelated_constructor_fields_are_not_dependencies() {
    let source = r#"class Batch:
    def __init__(self, queue):
        self.tracing = False
        self.started = None
        self.queue = queue
        self.logger = get_logger()
        self.reporter = None
"#;
    let page = search(&[("batch.py", source)], "self.queue", &[]);
    assert!(page.contains("self.queue = queue"), "{page}");
    assert!(
        !page.contains("self.started") && !page.contains("self.logger"),
        "{page}"
    );
}

#[test]
fn nested_writes_and_unpacking_stop_a_value_chain() {
    let js = "function check(stream) {\n let ticket = stream.read();\n reset(ticket = fresh());\n return ticket;\n}\n";
    let page = search(&[("check.js", js)], "stream.read", &[]);
    assert!(page.contains("stream.read()"), "{page}");
    assert!(!page.contains("return ticket"), "{page}");
    let py = "def check():\n    stream = open_first()\n    stream, meta = stream.open_next()\n    upload(stream)\n";
    let page = search(&[("check.py", py)], "stream.open_next", &[]);
    assert!(page.contains("stream.open_next()"), "{page}");
    assert!(!page.contains("upload(stream)"), "{page}");
}

#[test]
fn nested_property_does_not_refer_to_a_same_named_local() {
    let source = r#"def store(self, frame):
    audit(frame)
    self.frame.payload = build()
    enqueue(frame)
    flush()
    trim()
    finish()
"#;
    let page = search(&[("dispatch.py", source)], "frame.payload", &[]);
    assert!(page.contains("self.frame.payload"), "{page}");
    assert!(!page.contains("audit(frame)"), "{page}");
    assert!(!page.contains("enqueue(frame)"), "{page}");
}

#[test]
fn an_assignment_does_not_supply_a_preceding_use() {
    let source = r#"def rotate(stream, value):
    audit_previous(value)
    value = stream.read()
    return value
"#;
    let page = search(&[("rotate.py", source)], "stream.read", &[]);
    assert!(page.contains("return value"), "{page}");
    assert!(!page.contains("audit_previous"), "{page}");
}

#[test]
fn an_access_that_replaces_the_receiver_separates_its_next_lifetime() {
    let source = r#"def rotate(stream):
    stream.sync()
    stream = stream.open_next()
    upload(stream)
    log_event()
    finish()
    return stream
"#;
    let page = search(&[("rotate.py", source)], "stream.open_next", &[]);
    assert!(page.contains("stream.sync()"), "{page}");
    assert!(!page.contains("upload(stream)"), "{page}");
}

#[test]
fn a_callback_parameter_with_the_same_name_is_a_different_receiver() {
    let source = r#"function complete(batch) {
    const receipt = seal(batch);
    batch.release();
    retryLater((batch) => {
        batch.reopen();
        resubmit(batch);
    });
    publish(receipt);
}
"#;
    let page = search(&[("queue.js", source)], "batch.release", &[]);
    assert!(page.contains("batch.release();"), "{page}");
    assert!(!page.contains("batch.reopen();"), "{page}");
    assert!(!page.contains("resubmit(batch);"), "{page}");
}

#[test]
fn a_tight_source_budget_preserves_both_ranked_hits() {
    let north = r#"function scanNorth(lens) {
    const frame = capture(lens);
    lens.reset();
    return frame;
}
"#;
    let south = north.replace("scanNorth", "scanSouth");
    let files = [("north.js", north), ("south.js", south.as_str())];
    // Admit both functions at ranking time, leaving little room for outline labels.
    let cap = north.len() + south.len();
    let page = search(&files, "lens.reset", &["--max-bytes", &cap.to_string()]);
    assert!(page.contains("function scanNorth"), "{page}");
    assert!(page.contains("function scanSouth"), "{page}");
    assert_eq!(page.matches("lens.reset();").count(), 2, "{page}");
    let bytes = page
        .lines()
        .find_map(|line| line.strip_prefix("Total bytes returned: "))
        .unwrap()
        .parse::<usize>()
        .unwrap();
    assert!(bytes <= cap, "{page}");
}
