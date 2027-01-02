//! Exercise the actual CLI, including its default formatter and result limits.
use serde_json::Value;
use std::process::Command;
use tempfile::TempDir;

fn project(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, source) in files {
        std::fs::write(dir.path().join(name), source).unwrap();
    }
    dir
}

fn search(dir: &TempDir, query: &str, flags: &[&str]) -> String {
    let result = Command::new(env!("CARGO_BIN_EXE_probe"))
        .env_remove("PROBE_SESSION_ID")
        .env("HOME", dir.path())
        .current_dir(dir.path())
        .args(["search", query, "."])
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

fn json_results(text: &str) -> Vec<Value> {
    let mut value: Value = serde_json::from_str(text).unwrap_or_else(|err| panic!("{err}\n{text}"));
    value["results"].as_array_mut().unwrap().to_owned()
}

#[test]
fn definition_beats_repeated_caller_and_support_follows_implementation() {
    let dir = project(&[
        ("a.py", "def render():\n    return [decode_frame_size(b) for b in buffers if decode_frame_size(b)]\n"),
        ("z.py", "HEADER = 4\nUNUSED = 73\n\ndef decode_frame_size(data):\n    return int.from_bytes(data[:HEADER], 'big')\n"),
        ("test_z.py", "def decode_frame_size(data):\n    return 'mock'\n"),
    ]);
    for query in [
        "decode frame size",
        "decode_frame_size",
        "how is frame size decoded?",
    ] {
        let out = search(&dir, query, &["-o", "json"]);
        let results = json_results(&out);
        assert_eq!(results[0]["context_role"], "primary", "{out}");
        assert!(
            results[0]["code"]
                .as_str()
                .unwrap()
                .contains("int.from_bytes"),
            "{out}"
        );
        assert_eq!(results[1]["context_role"], "support", "{out}");
        assert!(
            out.contains("HEADER = 4")
                && !out.contains("UNUSED")
                && !out.contains("mock")
                && !out.contains("render()"),
            "{out}"
        );
    }
    let out = search(
        &dir,
        "decode_frame_size",
        &["-o", "json", "--max-results", "1"],
    );
    assert_eq!(json_results(&out).len(), 1);
    assert!(!out.contains("HEADER = 4"));
}

#[test]
fn focused_outlines_keep_guards_bindings_and_actual_operation_under_budget() {
    let mut src = String::from("fn merge_records(records: &[Record], limit: Option<usize>) {\n    let threshold = limit.unwrap_or(5);\n    if records.is_empty() { return; }\n");
    for i in 0..150 {
        src.push_str(&format!(
            "    println!(\"merge records diagnostic {i}\");\n"
        ));
    }
    src.push_str("    for item in records {\n        let distance = item.distance();\n        if distance <= threshold {\n            merge_adjacent_records(item);\n        }\n    }\n}\n");
    let dir = project(&[("logic.rs", &src)]);
    for args in [
        vec![],
        vec!["--max-tokens", "250"],
        vec!["--max-bytes", "900", "-o", "outline-xml"],
    ] {
        let out = search(&dir, "merge adjacent records", &args);
        for expected in [
            "fn merge_records",
            "limit.unwrap_or(5)",
            "records.is_empty()",
            "let distance",
            "if distance",
            "merge_adjacent_records(item)",
            "...",
        ] {
            assert!(out.contains(expected), "{expected} absent from {out}");
        }
        assert!(!out.contains("diagnostic 75"), "{out}");
    }
    let out = search(
        &dir,
        "merge adjacent records",
        &["--max-bytes", "900", "-o", "json"],
    );
    let results = json_results(&out);
    assert_eq!(results[0]["context_role"], "focused");
    assert!(results[0]["code"].as_str().unwrap().len() <= 900);
    assert_eq!(results[0]["lines"][1], 160);
}

#[test]
fn ambiguous_matches_get_signatures_and_deterministic_order() {
    let dir = project(&[
        (
            "b.go",
            "package b\nfunc ParseRecord(data string) string { return second(data) }\n",
        ),
        (
            "a.go",
            "package a\nfunc ParseRecord(data string) string { return first(data) }\n",
        ),
    ]);
    let out = search(&dir, "ParseRecord", &["-o", "json"]);
    let results = json_results(&out);
    assert!(
        results[0]["file"].as_str().unwrap().ends_with("a.go"),
        "{out}"
    );
    assert_eq!(results[1]["context_role"], "alternative");
    assert!(
        out.contains("return first") && !out.contains("return second"),
        "{out}"
    );
}

#[test]
fn usage_and_literal_modes_do_not_collapse_callers() {
    let dir = project(&[
        (
            "api.js",
            "export async function loadRecords() { return store.read(); }\n",
        ),
        ("app.js", "function show() { return loadRecords(); }\n"),
    ]);
    for (query, args) in [
        ("loadRecords", vec!["--reranker", "lexical"]),
        ("loadRecords", vec!["--exact"]),
        ("loadRecords OR show", vec![]),
        ("who calls loadRecords", vec![]),
        ("Where can loadRecords be called from?", vec![]),
        ("Where is loadRecords called?", vec![]),
    ] {
        let out = search(&dir, query, &args);
        assert!(
            out.contains("show()") && !out.contains("Implementation\n"),
            "{out}"
        );
    }
    let out = search(&dir, "loadRecords", &["-o", "outline-xml"]);
    assert!(
        out.contains("export async function loadRecords") && !out.contains("show()"),
        "{out}"
    );
}

#[test]
fn short_queries_can_explicitly_request_definitions() {
    let dir = project(&[(
        "lib.ts",
        "export const unpack = (bytes: Uint8Array) => bytes.slice(4);\n",
    )]);
    let out = search(&dir, "unpack", &["--reranker", "definitions", "-o", "json"]);
    assert_eq!(json_results(&out)[0]["context_role"], "primary", "{out}");
    assert!(out.contains("bytes.slice(4)"));
}

#[test]
fn pagination_shows_each_function_once_even_with_a_matching_doc_comment() {
    let dir = project(&[
        (
            "a.py",
            "# convert invoice total\ndef convert_invoice_total(amount):\n    return amount * 2\n",
        ),
        (
            "b.py",
            "def convert_invoice_total(amount):\n    return amount * 3\n",
        ),
    ]);
    let page = || {
        search(
            &dir,
            "convert invoice total",
            &["--session", "invoice", "-o", "json"],
        )
    };
    let first = page();
    assert!(
        first.contains("return amount * 2") && first.contains("alternative"),
        "{first}"
    );
    let second = page();
    assert!(
        second.contains("return amount * 3") && !second.contains("return amount * 2"),
        "{second}"
    );
    let third = page();
    assert!(!third.contains("return amount"), "{third}");
}

#[test]
fn many_callers_cannot_hide_the_only_definition() {
    let dir = project(&[(
        "zzz.py",
        "def convert_invoice_total(amount):\n    return amount * 3\n",
    )]);
    for i in 0..25 {
        std::fs::write(
            dir.path().join(format!("caller_{i}.py")),
            "def render(amount):\n    return convert_invoice_total(amount)\n",
        )
        .unwrap();
    }
    let out = search(&dir, "convert_invoice_total", &["--max-results", "1"]);
    assert!(
        out.contains("return amount * 3") && !out.contains("def render"),
        "{out}"
    );
}

#[test]
fn extension_filters_apply_to_filename_hits_as_well_as_content() {
    let dir = project(&[
        ("mango.py", "def calculate(): pass\n"),
        ("mango.rs", "fn calculate() {}\n"),
    ]);
    let out = search(&dir, "mango AND ext:py", &["-o", "json"]);
    assert!(
        out.contains("mango.py") && !out.contains("mango.rs"),
        "{out}"
    );
}

#[test]
fn prose_matches_cannot_displace_a_definition_from_the_shortlist() {
    let dir = project(&[(
        "logic.py",
        "def format_price(amount):\n    return round(amount, 2)\n",
    )]);
    for i in 0..30 {
        std::fs::write(
            dir.path().join(format!("notes_{i}.md")),
            "Format price amount".repeat(20),
        )
        .unwrap();
    }
    let out = search(&dir, "format price amount", &["--max-results", "1"]);
    assert!(
        out.contains("return round(amount, 2)") && out.contains("Implementation"),
        "{out}"
    );
}

#[test]
fn documented_local_terminology_needs_independent_evidence() {
    let handlers = "def redeem_cash(amount):\n    return cash(amount)\n\ndef redeem_coupon(amount):\n    return discount(amount)\n";
    let issue =
        "def issue_coupon():\n    \"\"\"Issue a voucher for purchases.\"\"\"\n    return 1\n";
    let void = "def void_coupon():\n    \"\"\"Void a voucher permanently.\"\"\"\n    return 0\n";
    let dir = project(&[("payments.py", &format!("{handlers}{issue}{void}"))]);
    let out = search(&dir, "redeem voucher amount", &["-o", "json"]);
    assert!(
        json_results(&out)[0]["code"]
            .as_str()
            .unwrap()
            .contains("discount(amount)"),
        "{out}"
    );
    let other = project(&[("payments.py", &format!("{handlers}{issue}"))]);
    let out = search(&other, "redeem voucher amount", &["-o", "json"]);
    assert!(
        json_results(&out)[0]["code"]
            .as_str()
            .unwrap()
            .contains("cash(amount)"),
        "{out}"
    );
}

#[test]
fn disambiguates_method_owners_and_labels_the_alternative() {
    let dir = project(&[("shipping.py", "class Air:\n    def route_package(self, package):\n        return 1\n\nclass Ocean:\n    def route_package(self, package):\n        return 2\n")]);
    let out = search(&dir, "route ocean package", &["--format", "outline"]);
    assert!(
        out.contains("Implementation\nIn Ocean") && out.contains("return 2"),
        "{out}"
    );
    assert!(
        out.contains("Alternative\nIn Air") && !out.contains("return 1"),
        "{out}"
    );
}

#[test]
fn an_imported_check_can_be_explained_by_its_rejection_path() {
    let dir = project(&[
        ("validation.py", "def verify_record(data):\n    return data.valid\n"),
        ("api.py", "from validation import verify_record as check\n\ndef submit(data):\n    if not check(data):\n        raise ValueError('rejected')\n    return store(data)\n"),
        ("other.py", "def warn(data):\n    if not verify_record(data):\n        raise ValueError('rejected elsewhere')\n"),
    ]);
    let out = search(&dir, "verify record rejected", &["--format", "outline"]);
    assert!(
        out.contains("return data.valid")
            && out.contains("if not check(data)")
            && out.contains("ValueError('rejected')")
            && !out.contains("elsewhere"),
        "{out}"
    );
    let out = search(&dir, "verify_record", &["-o", "json"]);
    assert_eq!(json_results(&out).len(), 1, "{out}");
}

#[test]
fn follows_only_scoped_delegates_and_stops_at_a_cycle() {
    let dir = project(&[
        ("api.py", "from prices import charge as fee\n\ndef invoice_total(n):\n    return fee(n)\n"),
        ("prices.py", "def charge(n):\n    return compute(n)\n\ndef compute(n):\n    return charge(n - 1) if n > 10 else n * 2\n"),
    ]);
    let out = search(&dir, "invoice_total", &["-o", "json"]);
    let hits = json_results(&out);
    assert_eq!(hits.len(), 3, "{out}");
    assert!(out.contains("else n * 2"), "{out}");
    let out = search(
        &dir,
        "invoice_total",
        &["--ignore", "prices.py", "-o", "json"],
    );
    assert_eq!(json_results(&out).len(), 1, "{out}");
}

#[test]
fn compacts_large_imported_helpers_with_guards_and_respects_limits() {
    let mut helper = String::from("export function price(n: number) {\n");
    for i in 0..75 {
        helper.push_str(&format!("  console.log('diagnostic {i}');\n"));
    }
    helper.push_str("  if (n < 0) {\n    throw new Error('negative');\n  }\n  return n * 2;\n}\n");
    let dir = project(&[
        ("api.ts", "import {price as fee} from './price';\nexport function invoiceTotal(n: number) { return fee(n); }\n"),
        ("price.ts", &helper)
    ]);
    let out = search(&dir, "invoiceTotal", &["-o", "json", "--max-bytes", "750"]);
    assert!(
        out.contains("n < 0")
            && out.contains("n * 2")
            && out.contains("omitted")
            && !out.contains("diagnostic 40"),
        "{out}"
    );
    let out = search(&dir, "invoiceTotal", &["-o", "json", "--max-results", "1"]);
    assert_eq!(json_results(&out).len(), 1, "{out}");
}

#[test]
fn prose_conjunctions_and_explicit_operators_remain_distinct() {
    let dir = project(&[("unit.py","def join_labels(left, right):\n    return left + right\n\ndef render():\n    return join_labels('x','y')\n")]);
    let prose = search(
        &dir,
        "How are left and right labels joined?",
        &["-o", "json"],
    );
    assert_eq!(
        json_results(&prose)[0]["context_role"],
        "primary",
        "{prose}"
    );
    let inverted = search(
        &dir,
        "Left and right labels are joined how?",
        &["-o", "json"],
    );
    assert_eq!(
        json_results(&inverted)[0]["context_role"],
        "primary",
        "{inverted}"
    );
    for q in [
        "left and right",
        "How are left AND right labels joined?",
        "left OR right",
    ] {
        let literal = search(&dir, q, &["-o", "json"]);
        assert!(
            !literal.contains("\"context_role\": \"primary\""),
            "{literal}"
        );
    }
}

#[test]
fn a_single_plain_word_must_identify_one_definition() {
    let dir = project(&[("convert.py", "def flatten(items):\n    return items[0]\n")]);
    let out = search(&dir, "flatten", &["-o", "json"]);
    assert_eq!(json_results(&out)[0]["context_role"], "primary", "{out}");
    let ambiguous = project(&[
        ("a.py", "def flatten(x):\n    return x\n"),
        ("b.py", "def flatten(y):\n    return y\n"),
    ]);
    let out = search(&ambiguous, "flatten", &["-o", "json"]);
    assert!(
        out.contains("return x") && out.contains("return y"),
        "{out}"
    );
}

#[test]
fn a_string_that_looks_like_a_call_cannot_create_a_decision() {
    let dir = project(&[("api.py","def verify_record(data):\n    return data.valid\n\ndef submit(data):\n    message = 'if not verify_record(data): rejected'\n    info(message)\n    return verify_record(data)\n")]);
    let out = search(&dir, "verify record rejected", &["--format", "outline"]);
    assert!(
        out.contains("return data.valid") && !out.contains("message ="),
        "{out}"
    );
}

#[test]
fn a_wrapper_leaves_room_for_a_compacted_local_delegate() {
    let mut src = String::from("def decode_envelope(data):\n    return decode_payload(data)\n\ndef decode_payload(data):\n");
    for i in 0..90 {
        src.push_str(&format!("    # long comment {i} about the payload\n"));
    }
    src.push_str("    if len(data) < 4:\n        raise ValueError('short')\n    return data[4:]\n");
    let dir = project(&[("wire.py", &src)]);
    let out = search(
        &dir,
        "decode_envelope",
        &["--max-tokens", "160", "-o", "json"],
    );
    let hits = json_results(&out);
    assert_eq!(hits.len(), 2, "{out}");
    assert!(
        out.contains("len(data) < 4")
            && out.contains("data[4:]")
            && out.contains("omitted")
            && !out.contains("long comment 35"),
        "{out}"
    );
}

#[test]
fn follow_a_short_local_callback_to_the_actual_predicate() {
    let dir = project(&[("items.ts", "export function normalizeValues(items: number[]) { return items.map(normalize); }\nfunction normalize(x: number) { return positive(x) ? x : 0; }\nfunction positive(x: number) { return x > 0; }\nfunction unrelated() { return false; }\n")]);
    let out = search(&dir, "normalizeValues", &["--format", "outline"]);
    assert!(
        out.contains("positive(x) ? x") && out.contains("x > 0") && !out.contains("unrelated"),
        "{out}"
    );
}

#[test]
fn machine_output_is_a_single_document_including_session_and_literal_code() {
    let src = "def compare_limits(a, b):\n    return a < b and 'x&y'\n";
    let dir = project(&[("a&b.py", src)]);
    let args = ["--session", "new", "--format", "json"];
    let out = search(&dir, "compare_limits", &args);
    let page: Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e} {out}"));
    let session = page["session"].as_str().unwrap();
    assert!(!session.is_empty() && session != "new");
    assert!(page.get("follow_ups").is_none(), "{out}");
    assert!(page["results"][0]["code"]
        .as_str()
        .unwrap()
        .contains("a < b"));
    let next: Value = serde_json::from_str(&search(
        &dir,
        "compare_limits",
        &["-o", "json", "--session", session],
    ))
    .unwrap();
    assert_eq!(next["summary"]["count"], 0);
    assert_eq!(next["session"], session);
    for format in ["xml", "outline-xml"] {
        for query in ["compare_limits", "missing_lookup"] {
            let out = search(&dir, query, &["--session", "new", "-o", format]);
            let doc = roxmltree::Document::parse(&out).unwrap_or_else(|e| panic!("{e} {out}"));
            assert!(doc
                .descendants()
                .any(|n| n.has_tag_name("session") && n.text().is_some()));
            if query == "compare_limits" {
                assert!(
                    doc.descendants()
                        .any(|n| n.text().is_some_and(|t| t.contains("a < b and 'x&y'"))),
                    "{out}"
                );
            }
        }
    }
    assert!(!search(&dir, "compare_limits", &[]).contains("Follow-up:"));
}

#[test]
fn alternative_hint_replays_through_extract() {
    let dir = project(&[
        ("a.py", "def compute_balance():\n    return 1\n"),
        ("b.py", "def compute_balance():\n    return 2\n"),
    ]);
    let out = search(&dir, "compute_balance", &["-o", "json"]);
    let page: Value = serde_json::from_str(&out).unwrap();
    let hint = &page["follow_ups"][0];
    assert_eq!(hint["tool"], "extract", "{out}");
    let target = hint["arguments"]["targets"].as_str().unwrap();
    assert!(target.ends_with("b.py:1"), "{target}");
    let read = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .args(["extract", target, "-o", "json"])
        .output()
        .unwrap();
    assert!(read.status.success());
    let block: Value = serde_json::from_slice(&read.stdout).unwrap();
    assert!(block["results"][0]["code"]
        .as_str()
        .unwrap()
        .contains("return 2"));
    let xml = search(&dir, "compute_balance", &["-o", "outline-xml"]);
    let doc = roxmltree::Document::parse(&xml).unwrap();
    let item = doc
        .descendants()
        .find(|n| n.has_tag_name("follow_up"))
        .unwrap();
    assert_eq!(
        &serde_json::from_str::<Value>(item.text().unwrap()).unwrap(),
        hint
    );
    let limited = search(&dir, "compute_balance", &["--max-results", "1"]);
    assert!(!limited.contains("Follow-up:"), "{limited}");
}

#[test]
fn two_slots_prefer_the_guard_to_a_shared_constant() {
    let dir = project(&[("gate.py", "DEFAULT = 2\n\ndef permits(x):\n    if x < 1:\n        return False\n    return True\n\ndef validate_request(x):\n    return permits(x or DEFAULT)\n")]);
    let out = search(
        &dir,
        "How is a request validated",
        &["--max-results", "2", "-o", "json"],
    );
    let hits = json_results(&out);
    assert_eq!(hits.len(), 2, "{out}");
    assert!(
        hits[0]["code"]
            .as_str()
            .unwrap()
            .contains("def validate_request"),
        "{out}"
    );
    assert!(
        hits[1]["code"].as_str().unwrap().contains("if x < 1"),
        "{out}"
    );
}

#[test]
fn joined_terms_count_only_with_independent_query_evidence() {
    let dir = project(&[("sizes.rs","fn skip_header(bytes: usize) -> bool { bytes == 10 }\nfn skip_packetsize(bytes: usize) -> bool { bytes > 1500 }\n")]);
    let out = search(
        &dir,
        "Does the decoder skip a packet when the size exceeds the limit?",
        &["--max-results", "1", "-o", "json"],
    );
    assert!(
        json_results(&out)[0]["code"]
            .as_str()
            .unwrap()
            .contains("bytes > 1500"),
        "{out}"
    );
}

#[test]
fn budgeted_gaps_offer_one_bounded_extract_with_valid_coordinates() {
    let mut src = String::from("def assemble_packet(payload):\n");
    for i in 1..120 {
        src.push_str(&format!("    payload = step_{i}(payload)\n"));
    }
    src.push_str("    return payload\n");
    let dir = project(&[("wire format.py", &src)]);
    let out = search(
        &dir,
        "assemble_packet",
        &["--max-bytes", "480", "-o", "json"],
    );
    let page: Value = serde_json::from_str(&out).unwrap();
    let hints = page["follow_ups"]
        .as_array()
        .unwrap_or_else(|| panic!("{out}"));
    assert_eq!(hints.len(), 1);
    assert_eq!(hints[0]["tool"], "extract");
    let address = hints[0]["arguments"]["targets"].as_str().unwrap();
    assert!(
        address.starts_with('"') && address.ends_with('"'),
        "{address}"
    );
    let (path, span) = address.trim_matches('"').rsplit_once(':').unwrap();
    assert!(path.ends_with("wire format.py"));
    let (a, b) = span.split_once('-').unwrap();
    let (a, b) = (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap());
    assert!(a > 1 && a <= b && b - a < 40 && b < 121);
    let shown = page["results"][0]["code"].as_str().unwrap();
    for n in a..=b {
        assert!(!shown.contains(&format!("step_{}(", n - 1)), "{out}");
    }
    let unbounded = search(&dir, "assemble_packet", &["-o", "json"]);
    assert!(serde_json::from_str::<Value>(&unbounded)
        .unwrap()
        .get("follow_ups")
        .is_none());
}

#[test]
fn direct_wrapper_can_surface_the_decision_in_its_callee() {
    let dir=project(&[("geometry.py", "def evaluate_shapes(a,b):\n    return compare_shapes(a,b)\n\ndef compare_shapes(a,b):\n    return matches(a,b)\n\ndef matches(a,b):\n    \"\"\"Evaluate if two shapes have equal geometry.\"\"\"\n    if a is None or b is None:\n        return False\n    return a.position == b.position\n")]);
    let out = search(&dir, "How are shapes evaluated for equal geometry?", &[]);
    assert!(out.contains("return a.position == b.position"), "{out}");
}

#[test]
fn a_behavior_question_can_find_a_nested_operation_across_prose_clauses() {
    let dir = project(&[(
        "meter.ts",
        r#"export function makeMeter() {
    function discardSample(sample: number) {
        if (sample < 0) return true;
        return false;
    }
    return { discardSample };
}
"#,
    )]);
    let question = "When is a sample discarded and what happens afterwards?";
    let out = search(&dir, question, &["--format", "json"]);
    let hits = json_results(&out);
    assert!(
        hits[0]["code"]
            .as_str()
            .unwrap()
            .starts_with("function discardSample("),
        "{out}"
    );
    let boolean = search(&dir, "sample AND nonexistent", &["--format", "json"]);
    assert!(json_results(&boolean).is_empty(), "{boolean}");
}

#[test]
fn versioned_api_retains_the_implementation_for_a_behavior_question() {
    let dir = project(&[(
        "client.js",
        r#"function compressv2(buffer) {
    return encode(buffer);
}"#,
    )]);
    let out = search(
        &dir,
        "How does compress process a buffer?",
        &["--format", "json"],
    );
    assert_eq!(json_results(&out)[0]["context_role"], "primary", "{out}");
    assert!(out.contains("return encode(buffer)"));
}

#[test]
fn python_rebinding_uses_last_identical_declaration_and_skips_conflicting_bodies() {
    for (last, expected) in [("value + 1", true), ("value * 4", false)] {
        let src = format!("def adjust(value):\n    return value + 1\n\ndef adjust(value):\n    return {last}\n\ndef scaled_total(value):\n    return adjust(value)\n");
        let dir = project(&[("totals.py", &src)]);
        let out = search(&dir, "scaled_total", &["--format", "json"]);
        let hits = json_results(&out);
        assert_eq!(hits.len(), if expected { 2 } else { 1 }, "{out}");
        if expected {
            assert_eq!(hits[1]["lines"][0], 4, "{out}");
        }
    }
}

#[test]
fn php_unqualified_calls_resolve_without_guessing_receivers() {
    let dir = project(&[(
        "rates.php",
        r#"<?php
function adjust($v) { return $v + 1; }
function scale($v) { return $v * 10; }
function scaled_total($obj, $v) { return adjust($obj->scale($v)); }
"#,
    )]);
    let out = search(&dir, "scaled_total", &["--format", "json"]);
    assert!(out.contains("return $v + 1"), "{out}");
    assert!(!out.contains("$v * 10"), "{out}");
}

#[test]
fn rust_attribute_stacks_keep_non_test_impls_and_hide_async_tests() {
    let dir = project(&[(
        "lib.rs",
        r#"
#[cfg(not(test))]
fn refresh_cache() { refresh_storage(); }
#[tokio::test]
#[allow(dead_code)]
async fn refresh_cache_fixture() { refresh_cache(); }
"#,
    )]);
    let output = search(&dir, "refresh_cache", &["-o", "outline"]);
    assert!(output.contains("refresh_storage();"), "{output}");
    assert!(!output.contains("refresh_cache_fixture"), "{output}");
}

#[test]
fn test_name_repetition_cannot_displace_a_matching_implementation() {
    let dir = project(&[(
        "retry.py",
        "def retry_backoff(delay):\n    return delay * 2\n",
    )]);
    for i in 0..25 {
        std::fs::write(
            dir.path().join(format!("test_schedule_{i}.py")),
            "def test_retry_backoff_delay_double():\n    assert retry_backoff(4) == 8\n",
        )
        .unwrap();
    }
    let output = search(
        &dir,
        "How does retry backoff double a delay?",
        &["-o", "outline", "--allow-tests", "--max-results", "1"],
    );
    assert!(output.contains("return delay * 2"), "{output}");
}

#[test]
fn exact_extract_ranges_do_not_expand_the_enclosing_function() {
    let dir = project(&[(
        "source file.py",
        "def huge():\n    value = 1\n    value += 2\n    value += 3\n    return value\n",
    )]);
    let read = |target: &str| {
        Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(dir.path())
            .args(["extract", target, "--exact-lines", "-o", "json"])
            .output()
            .unwrap()
    };
    let result = read("source file.py:3-4");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let page: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(page["results"][0]["lines"], serde_json::json!([3, 4]));
    assert_eq!(page["results"][0]["code"], "    value += 2\n    value += 3");
    for target in [
        "source file.py:2-50",
        "source file.py",
        "source file.py#huge",
    ] {
        assert!(!read(target).status.success(), "{target}");
    }
}

#[test]
fn question_alternatives_without_missing_terms_do_not_trigger_an_extract() {
    let dir = project(&[
        (
            "alpha.py",
            "def retry_after_delay(delay):\n    return delay + 1\n",
        ),
        (
            "beta.py",
            "def retry_after_delay(delay):\n    return delay + 2\n",
        ),
    ]);
    let out = search(&dir, "How does retry after delay work?", &["-o", "outline"]);
    assert!(out.contains("Alternative"), "{out}");
    assert!(!out.contains("Follow-up:"), "{out}");
}

#[test]
fn literal_follow_ups_obey_file_scope_and_byte_limits() {
    let dir = project(&[
        ("read_test.go", "package read\nfunc example() {}\n"),
        ("data.txt", &"x\n".repeat(500)),
    ]);
    let read = |target: &str, flags: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(dir.path())
            .args(["extract", target, "--exact-lines", "-o", "json"])
            .args(flags)
            .output()
            .unwrap()
    };
    assert!(!read("read_test.go:1-2", &[]).status.success());
    assert!(read("read_test.go:1-2", &["--allow-tests"])
        .status
        .success());
    assert!(read("data.txt:1-401", &[]).status.success());
    let overshoot = read("data.txt:1-501", &[]);
    assert!(!overshoot.status.success() && overshoot.stdout.is_empty());
    assert!(String::from_utf8_lossy(&overshoot.stderr).contains("last line 500"));
    let mut large = std::fs::File::create(dir.path().join("large.txt")).unwrap();
    use std::io::{Seek, SeekFrom, Write};
    large.seek(SeekFrom::Start(16 * 1024 * 1024)).unwrap();
    large.write_all(b"\nshort\n").unwrap();
    assert!(!read("large.txt:1-1", &[]).status.success());
    assert!(!read("large.txt:2-2", &[]).status.success());
}

#[test]
fn two_distinct_guards_outrank_a_single_predicate() {
    let dir = project(&[(
        "routing.ts",
        r#"
function isPickup(order: Order) { return order.kind === 1; }
function isDelivery(order: Order) { return order.kind === 2; }
function routeOrder(order: Order) {
    if (isPickup(order)) return desk(order);
    if (isDelivery(order)) return ship(order);
    return reject(order);
}
"#,
    )]);
    let out = search(
        &dir,
        "How do orders route between pickup and delivery?",
        &["-o", "json"],
    );
    let hits = json_results(&out);
    assert!(
        hits[0]["code"].as_str().unwrap().contains("reject(order)"),
        "{out}"
    );
    assert!(
        out.contains("kind === 1") && out.contains("kind === 2"),
        "{out}"
    );
}

#[test]
fn trace_is_opt_in_and_does_not_change_the_rendered_body() {
    let dir = project(&[(
        "main.py",
        "def route_packets(packets):\n    return packets[:37]\n",
    )]);
    let run = |flag| {
        Command::new(env!("CARGO_BIN_EXE_probe"))
            .env_remove("PROBE_SESSION_ID")
            .env("PROBE_TRACE_RETRIEVAL", flag)
            .env("HOME", dir.path())
            .current_dir(dir.path())
            .args(["search", "How are packets routed?", ".", "-o", "outline"])
            .output()
            .unwrap()
    };
    let normal = run("0");
    let traced = run("1");
    assert!(normal.status.success() && traced.status.success());
    assert_eq!(normal.stdout, traced.stdout);
    assert!(!String::from_utf8_lossy(&normal.stderr).contains("probe-retrieval "));
    let trace = String::from_utf8(traced.stderr).unwrap();
    for stage in [
        "scope",
        "lexical",
        "parsed",
        "candidates",
        "ranked",
        "connected",
        "selected",
        "budget",
    ] {
        assert!(
            trace.contains(&format!("probe-retrieval [\"{stage}\"")),
            "{trace}"
        );
    }
    assert!(!trace.contains("packets[:37]"));
}

#[test]
fn second_hop_follows_imports_and_stops_before_a_third_module() {
    let dir=project(&[
        ("api.py","from .transport import deliver\ndef deliver_priority_packet(packet):\n    return deliver(packet)\n"),
        ("transport.py","from .limit import accept\ndef deliver(packet):\n    return accept(packet)\n"),
        ("limit.py","from .extra import audit\ndef accept(packet):\n    if packet.expired:\n        return False\n    return audit(packet)\n"),
        ("extra.py","def audit(packet):\n    return 905\n")
    ]);
    let question = "How does deliver priority packet handle an expired packet?";
    let out = search(&dir, question, &["-o", "outline"]);
    assert!(
        out.contains("if packet.expired:")
            && out.contains("def deliver_priority_packet")
            && !out.contains("905"),
        "{out}"
    );
    let single = search(&dir, question, &["-o", "outline", "--max-results", "1"]);
    assert!(!single.contains("if packet.expired:"), "{single}");
}

#[test]
fn prose_compounds_and_two_sentence_questions_keep_definition_search() {
    let dir = project(&[
        (
            "app.py",
            "def read_utf8_buffer(buffer):\n    return buffer.decode('utf8')\n",
        ),
        (
            "other.py",
            "def print_output():\n    return 'read buffer'\n",
        ),
    ]);
    for query in [
        "How is a UTF-8 buffer read?",
        "How is a buffer read in version 3.12?",
        "When every buffer is read, how does decode work?",
        "How is a buffer read between calls and decoded?",
        "How can decode be called on a buffer during a read?",
        "How is a buffer read? What does decode use?",
    ] {
        let text = search(&dir, query, &["-o", "json"]);
        let first = &json_results(&text)[0];
        assert!(
            first["context_role"] == "primary"
                && first["code"].as_str().unwrap().contains("buffer.decode"),
            "{text}"
        );
    }
    for query in [
        "How is a buffer read -decode?",
        "How is a buffer read AND decode?",
        "How is a buffer read --decode?",
    ] {
        let text = search(&dir, query, &["-o", "json"]);
        assert!(!text.contains("context_role"), "{text}");
    }
}

#[test]
fn continuation_can_finish_the_last_definition_then_exhaust_and_refresh_after_edit() {
    let mut source = String::from("def dispatch_packet(packet):\n");
    for n in 0..80 {
        source.push_str(&format!("    dispatch_packet_to_bus(packet, {n})\n"));
    }
    source.push_str("    return True\n");
    let dir = project(&[("process.py", &source)]);
    let query = "How does dispatch packet to bus work?";
    let args = ["--session", "one", "--format", "outline"];
    let first = search(&dir, query, &args);
    assert!(
        first.contains("def dispatch_packet") && !first.contains("packet, 24)"),
        "{first}"
    );
    let second = search(&dir, query, &args);
    assert!(
        second.contains("packet, 24)") && !second.contains("def dispatch_packet"),
        "{second}"
    );
    assert!(!second.contains("packet, 79)"), "{second}");
    let third = search(&dir, query, &args);
    assert!(!third.contains("packet, 24)"), "{third}");
    let fresh = search(&dir, query, &["--session", "two", "--format", "outline"]);
    assert!(fresh.contains("def dispatch_packet"), "{fresh}");
    std::fs::write(
        dir.path().join("process.py"),
        source.replace("packet, 0)", "packet, 9)"),
    )
    .unwrap();
    let edited = search(&dir, query, &args);
    assert!(
        edited.contains("def dispatch_packet") && !edited.contains("packet, 0)"),
        "{edited}"
    );
}

#[test]
fn coverage_cannot_reopen_a_previous_scope() {
    let body = format!(
        "def dispatch_packet(packet):\n{}    return True\n",
        "    dispatch_packet_to_bus(packet)\n".repeat(60)
    );
    let dir = project(&[
        ("private.py", &body),
        ("public.py", "def dispatch_bus():\n    return False\n"),
    ]);
    let query = "How does dispatch packet to bus work?";
    let first = search(&dir, query, &["--session", "scope", "--format", "outline"]);
    assert!(first.contains("private.py"), "{first}");
    let next = search(
        &dir,
        query,
        &[
            "--session",
            "scope",
            "--format",
            "outline",
            "--ignore",
            "private.py",
        ],
    );
    assert!(
        !next.contains("private.py") && !next.contains("dispatch_packet_to_bus"),
        "{next}"
    );
}

#[test]
fn qualified_namesake_shows_one_line_alternative_and_local_helper() {
    for (ext, query, entry, backend) in [
        ("rs","resolve_cost","pub fn resolve_cost() -> u32 { engine::resolve_cost() }","pub fn resolve_cost() -> u32 { item_cost() }\nfn item_cost() -> u32 { 27 }"),
("go","ResolveCost","package a\nfunc ResolveCost() int { return engine.ResolveCost() }","package b\nfunc ResolveCost() int { return itemCost() }\nfunc itemCost() int { return 27 }"),
("py","resolve_cost","def resolve_cost():\n    return engine.resolve_cost()","def resolve_cost(): return item_cost()\ndef item_cost(): return 27"),
("ts","resolveCost","export function resolveCost() { return engine.resolveCost() }","export function resolveCost() { return itemCost() }\nfunction itemCost() { return 27 }"),
("js","resolveCost","function resolveCost() { return engine.resolveCost() }","function resolveCost() { return itemCost() }\nfunction itemCost() { return 27 }"),
("java","resolveCost","class Entry {\n  public int resolveCost() { return engine.resolveCost(); }\n}","class Backend {\n  public int resolveCost() { return itemCost(); }\n  int itemCost() { return 27; }\n}"),
    ] {
        let dir=project(&[(&format!("a.{ext}"),entry),(&format!("b.{ext}"),backend)]);
        let out=search(&dir,query,&["-o","json"]);
        let hits=json_results(&out);
        assert_eq!(hits.len(),3,"{ext}: {out}");
        assert_eq!(hits[1]["context_role"],"alternative","{ext}: {out}");
        assert!(hits[1]["code"].as_str().unwrap().contains("item"),"{ext}: {out}");
        assert_eq!(hits[2]["context_role"],"support");
        assert!(hits[2]["code"].as_str().unwrap().contains("27"),"{ext}: {out}");
    }
}

#[test]
fn recursive_shadowed_or_quoted_names_do_not_link_unrelated_bodies() {
    for entry in [
        "def resolve_cost(n): return resolve_cost(n - 1)",
        "def resolve_cost(resolve_cost): return resolve_cost(7)",
        "def resolve_cost(self): return self.resolve_cost()",
        "def resolve_cost(x=engine.resolve_cost()): return 0",
        "def resolve_cost(): engine.resolve_cost(); return 0",
        "def resolve_cost(): return 'engine.resolve_cost()'",
        "def resolve_cost(): return engine.resolve_cost(f())",
    ] {
        let dir = project(&[
            ("a.py", entry),
            (
                "b.py",
                "def resolve_cost(): return item_cost()\ndef item_cost(): return 27",
            ),
        ]);
        let out = search(&dir, "resolve_cost", &["-o", "json"]);
        assert!(
            out.contains("alternative") && !out.contains("item_cost"),
            "{entry}: {out}"
        );
    }
}

#[test]
fn recursion_through_a_named_receiver_is_not_forwarding() {
    let dir=project(&[
        ("a.go","package a\ntype Engine struct{}\nfunc (e Engine) ResolveCost() int { return e.ResolveCost() }"),
        ("b.go","package b\nfunc ResolveCost() int { return itemCost() }\nfunc itemCost() int { return 27 }")
    ]);
    let out = search(&dir, "ResolveCost", &["-o", "json"]);
    assert!(
        out.contains("e.ResolveCost()") && !out.contains("itemCost()"),
        "{out}"
    );
}

#[test]
fn namesake_helper_requires_a_single_unambiguous_call() {
    for backend in [
        "def resolve_cost(): return f() + item_cost()\ndef f(): return 12\ndef item_cost(): return 27",
        "def resolve_cost(): return item_cost()\ndef item_cost(): return 27\ndef item_cost(): return 28",
    ] {
        let dir=project(&[("a.py","def resolve_cost(): return engine.resolve_cost()"),("b.py",backend)]);
        let out=search(&dir,"resolve_cost",&["-o","json"]);
        assert_eq!(json_results(&out).len(),2,"{out}");
        assert!(!out.contains("return 27") && !out.contains("return 28"),"{out}");
    }
}

#[test]
fn namesake_context_only_spends_spare_budget() {
    use probe_code::search::search_tokens::count_block_tokens;
    let dir = project(&[
        ("a.py", "def resolve_cost(): return engine.resolve_cost()"),
        (
            "b.py",
            "def resolve_cost(): return item_cost()\ndef item_cost(): return 27",
        ),
    ]);
    let run = |flag: &str, n: usize| {
        json_results(&search(
            &dir,
            "resolve_cost",
            &["-o", "json", flag, &n.to_string()],
        ))
    };
    let hits = run("--max-results", 3);
    assert_eq!(hits.len(), 3);
    assert_eq!(run("--max-results", 1).len(), 1);
    assert_eq!(run("--max-results", 2).len(), 2);
    let code: Vec<_> = hits.iter().map(|v| v["code"].as_str().unwrap()).collect();
    for (flag, limit) in [
        ("--max-bytes", code.iter().map(|s| s.len()).sum::<usize>()),
        (
            "--max-tokens",
            code.iter().map(|s| count_block_tokens(s)).sum::<usize>(),
        ),
    ] {
        assert_eq!(run(flag, limit).len(), 3, "{flag} {limit}");
        let trimmed = run(flag, limit - 1);
        assert_eq!(trimmed.len(), 2, "{flag} {trimmed:?}");
        assert_eq!(trimmed[1]["code"], hits[1]["code"]);
    }
    let first = search(
        &dir,
        "resolve_cost",
        &["--session", "forward", "-o", "json"],
    );
    assert!(first.contains("return 27"));
    let next = search(
        &dir,
        "resolve_cost",
        &["--session", "forward", "-o", "json"],
    );
    assert!(!next.contains("return 27"), "{next}");
}

const FILTER_SOURCE: &str = r#"package frame
func ApplyFilter(hook FilterHook, value int) (int,error) {
    return hook(value)
}
type FilterHook func(int)(int,error)
"#;

#[test]
fn joint_identifier_usage_is_bounded_and_keeps_source_coordinates() {
    let body = format!("package frame\nfunc decode(value int, cfg Config) (int, error) {{\n{}    if cfg.FilterHook != nil {{\n        var err error\n        value, err = ApplyFilter(cfg.FilterHook, value)\n        if err != nil {{\n            return 0, err\n        }}\n    }}\n    return value, nil\n}}\n", "    value++\n".repeat(40));
    let dir = project(&[("filter.go", FILTER_SOURCE), ("decoder.go", &body)]);
    let query = "ApplyFilter FilterHook error decoding";
    let out = search(&dir, query, &["-o", "outline"]);
    let row = out
        .lines()
        .find(|l| l.contains("err = ApplyFilter(cfg."))
        .unwrap_or_else(|| panic!("{out}"));
    assert!(row.trim().starts_with("45 "), "{out}");
    assert!(out.matches("value++").count() < 12, "{out}");
    for flags in [
        &["--max-results", "1"],
        &["--max-bytes", "120"],
        &["--max-tokens", "28"],
    ] {
        let out = search(&dir, query, flags);
        assert!(!out.contains("err = ApplyFilter(cfg."), "{out}");
    }
}

#[test]
fn joint_identifier_usage_ignores_nested_callbacks_comments_and_strings() {
    for unrelated in [
        "// ApplyFilter(cfg.FilterHook, value)",
        "println(\"ApplyFilter(cfg.FilterHook, value)\")",
        "defer func() { ApplyFilter(cfg.FilterHook, value) }()",
    ] {
        let body=format!("package frame\nfunc decode(value int, cfg Config) (int,error) {{\n    if cfg.FilterHook != nil {{\n        {unrelated}\n    }}\n    return value,nil\n}}\n");
        let dir = project(&[("filter.go", FILTER_SOURCE), ("decoder.go", &body)]);
        let out = search(
            &dir,
            "ApplyFilter FilterHook error decoding",
            &["-o", "json"],
        );
        assert!(!out.contains("decoder.go"), "{out}");
    }
}

#[test]
fn followup_finds_a_pair_of_requested_fields_without_displacing_the_primary() {
    let dir = project(&[(
        "ranges.py",
        r#"class DisplayRange:
    def __init__(self, first_col, last_col):
        self.first_col = first_col
        self.last_col = last_col

    def size(self):
        return self.last_col - self.first_col

def decode_range(cfg, first_col, last_col):
    if cfg.active:
        return DisplayRange(first_col, last_col)
    else:
        return None
"#,
    )]);
    let query = "decode_range first_col last_col";
    let result = search(&dir, query, &["-o", "outline"]);
    let size = "return self.last_col - self.first_col";
    assert!(result.contains(size), "{result}");
    for cap in [["--max-results", "1"], ["--max-bytes", "150"]] {
        let page = search(&dir, query, &["-o", "outline", cap[0], cap[1]]);
        assert!(
            page.contains("def decode_range") && !page.contains(size),
            "{page}"
        );
    }
}

#[test]
fn generic_operands_do_not_imply_a_related_operation() {
    let dir = project(&[(
        "ranges.py",
        r#"def copy_values(items, start, end):
    return items[start:end]

def unrelated_billing(start, end):
    return start + end + 7254
"#,
    )]);
    let result = search(&dir, "copy_values start end", &["-o", "outline"]);
    assert!(
        result.contains("items[start:end]") && !result.contains("7254"),
        "{result}"
    );
}

#[test]
fn only_a_real_constructor_call_supports_a_missing_method() {
    for (call, visible) in [
        ("Panel (visible_panel)", true),
        ("OtherPanel(visible_panel)", false),
        ("visible_panel  # Panel(visible_panel)", false),
        ("'Panel(visible_panel)'", false),
    ] {
        let source = format!(
            r#"def create_panel(visible_panel):
    return {call}

class Panel:
    def audit(self, external):
        return external.normalize(7123)
"#
        );
        let dir = project(&[("panel.py", &source)]);
        let result = search(
            &dir,
            "create_panel visible_panel normalize",
            &["-o", "outline"],
        );
        assert!(result.contains("def create_panel"), "{result}");
        assert_eq!(result.contains("7123"), visible, "{result}");
    }
}

#[test]
fn an_indexed_write_is_paired_only_with_a_returned_test() {
    for (body, visible) in [
        ("return optionValues[optionName] === undefined;", true),
        ("return optionValues[optionName] + 7356;", false),
        (
            "const debug = optionValues[optionName] === undefined; return true;",
            false,
        ),
    ] {
        let source = format!(
            r#"export function auditDefaultOption(optionValues, optionName) {{
  {body}
}}
export function storeDefaultOption(optionValues, optionName, value) {{
  optionValues[optionName] = value;
}}
"#
        );
        let dir = project(&[("options.js", &source)]);
        let result = search(
            &dir,
            "storeDefaultOption optionValues optionName",
            &["-o", "outline"],
        );
        assert!(
            result.contains("optionValues[optionName] = value"),
            "{result}"
        );
        assert_eq!(result.contains(body), visible, "{result}");
    }
}

#[test]
fn named_constructor_pairs_a_transformation_with_the_consumer() {
    let source = r#"class TaskQueue:
    def __init__(self, tasks):
        self.tasks = list(reversed(tasks))

    def process(self):
        for item in self.tasks:
            item.run()

def schedule_tasks(tasks, priority_order):
    if priority_order:
        return TaskQueue(tasks)
    return tasks
"#;
    let query = "schedule_tasks TaskQueue priority_order";
    let dir = project(&[("tasks.py", source)]);
    let result = search(&dir, query, &["-o", "outline"]);
    assert!(
        result.contains("list(reversed(tasks))") && result.contains("for item in self.tasks:"),
        "{result}"
    );
    for flags in [["--max-results", "1"], ["--max-bytes", "120"]] {
        let page = search(&dir, query, &["-o", "outline", flags[0], flags[1]]);
        assert!(
            page.contains("schedule_tasks(") && !page.contains("reversed(tasks)"),
            "{page}"
        );
    }
    for negative in [
        source.replace("in self.tasks:", "in self.pending:"),
        source.replace("return TaskQueue(tasks)", "return tasks # TaskQueue(tasks)"),
        source.replace(
            "tasks, priority_order):",
            "tasks, priority_order, TaskQueue):",
        ),
    ] {
        let dir = project(&[("tasks.py", &negative)]);
        let page = search(&dir, query, &["-o", "outline"]);
        assert!(!page.contains("reversed(tasks)"), "{page}");
    }
}

#[test]
fn class_and_field_request_exposes_only_the_initialization_of_that_field() {
    let source = r#"class RangeCodec {
    constructor(settings: any) {
        this.byteWidth = parseInt(settings.byteWidth, 10);
        this.tag = settings.secret;
    }
    encodeValue(number: number) {
        return number.toString(16);
    }
}
"#;
    let dir = project(&[("codec.ts", source)]);
    let result = search(&dir, "RangeCodec encodeValue byteWidth", &["-o", "outline"]);
    assert!(
        result.contains("parseInt(settings.byteWidth, 10)") && !result.contains("settings.secret"),
        "{result}"
    );
}

#[test]
fn qualified_questions_keep_the_owner_and_the_unstemmed_operation() {
    let dir = project(&[
        ("_impl.py", "class Drawer:\n    def copy(self):\n        return self\n    def readItem(self):\n        return self.selection\nclass Basket:\n    def copy(self):\n        return Basket.create_clone(self)\n    def is_empty(self):\n        return self.count == 0\n    def readItem(self):\n        return self.items.pop()\n"),
        ("callers.py", "def existing_copy():\n    return Basket.copy()\n\ndef cleanup(basket):\n    return basket.readItem()\n"),
    ]);
    for (question, answer) in [
        (
            "How does Basket.copy() work?",
            "return Basket.create_clone(self)",
        ),
        (
            "What does Basket::copy return?",
            "return Basket.create_clone(self)",
        ),
        ("How does Basket.is_empty() work?", "return self.count == 0"),
        (
            "How does Basket.readItem behave?",
            "return self.items.pop()",
        ),
        ("How does Drawer.readItem behave?", "return self.selection"),
    ] {
        let out = search(&dir, question, &["--format", "json"]);
        let results = json_results(&out);
        assert_eq!(results[0]["context_role"], "primary", "{question}\n{out}");
        assert!(
            results[0]["code"].as_str().unwrap().contains(answer),
            "{question}\n{out}"
        );
    }
}

#[test]
fn member_syntax_does_not_swallow_usage_filters_or_other_calls() {
    let dir = project(&[
        ("models.py", "class Basket:\n    def readItem(self):\n        return self.items.pop()\n    def copy(self):\n        return Basket(self)\n"),
        ("client.py", "def cleanup(basket):\n    return basket.readItem()\n\ndef dispatch():\n    return Basket.readItem()\n"),
    ]);
    for query in [
        "Where is Basket.readItem() used?",
        "How do I find a caller that uses readItem()?",
        "How can I tell which code uses readItem()?",
        "How does Basket.readItem work with \"chargeInvoice\"?",
        "How does Basket.copy() work with readItem()?",
        "What does Basket.readItem do AND lang:python?",
        "How does Basket.readItem work -dispatch?",
    ] {
        let out = search(&dir, query, &["--format", "json"]);
        let hits = json_results(&out);
        assert!(
            hits.iter().all(|r| r["context_role"].is_null()),
            "{query}\n{out}"
        );
        if query.contains(" uses ") || query.ends_with(" used?") {
            assert!(out.contains("return basket.readItem()"), "{query}\n{out}");
        }
    }
}

#[test]
fn operation_followed_by_a_question_about_an_input_is_not_a_caller_search() {
    let dir = project(&[("billing.py","def compute_charge(subtotal, discount):\n    return subtotal - normalize(discount)\n\ndef normalize(value):\n    return max(0, value)\n")]);
    for query in [
        "When compute_charge calculates a price which function uses the discount parameter?",
        "How does compute_charge pass the discount and which function uses it?",
    ] {
        let out = search(&dir, query, &["--format", "json"]);
        let rows = json_results(&out);
        assert_eq!(rows[0]["context_role"], "primary", "{out}");
        assert!(
            out.contains("subtotal - normalize(discount)") && out.contains("return max(0, value)"),
            "{out}"
        );
    }
}

#[test]
fn method_questions_check_the_local_base_and_shadowing_before_claiming_an_owner() {
    let question = "How does GoldCard.computeFee() calculate the customer discount?";
    let py = "class Pricing:
    def computeFee(self):
        return self.calculate_customer_discount() + 724
class Ledger:
    def computeFee(self):
        return 168
class GoldCard(Ledger):
    pass
";
    let js = "class Pricing {
    computeFee() {
        return this.calculate_customer_discount() + 724;
    }
}
class Ledger {
    computeFee() {
        return 168;
    }
}
class GoldCard extends Ledger {
}
";
    for (file, source) in [("fees.py", py), ("fees.js", js), ("fees.ts", js)] {
        let dir = project(&[(file, source)]);
        let page = search(&dir, question, &["-o", "outline"]);
        assert!(
            page.contains("Implementation\nIn Ledger") && page.contains("return 168"),
            "{page}"
        );
    }
    for (file, source) in [
        ("fees.py", py.replace("pass","def __init__(self):\n        self.computeFee = Pricing().computeFee")),
        ("fees.py", py.replace("class GoldCard", "Ledger = Pricing\nclass GoldCard")),
        ("fees.py", py.replace("return 168", "\"\"\"Returns a fee\"\"\"\n        ...")),
        ("fees.js", js.replace("extends Ledger {", "extends Ledger {\n    computeFee = Pricing.prototype.computeFee;")),
        ("fees.ts", js.replace("extends Ledger {", "extends Ledger {\n    constructor() {super(); this.computeFee = Pricing.prototype.computeFee;}"))
    ] {
        let dir = project(&[(file,&source)]);
        let page = search(&dir,question,&["-o","outline"]);
        assert!(page.contains("File:") && !page.contains("\nImplementation"), "{page}");
    }
}

#[test]
fn unverified_owner_preserves_a_free_function_without_asserting_dispatch() {
    let question = "What does EventLoop.schedule do with a negative delay?";
    let dir = project(&[(
        "utility.py",
        "def schedule(delay):\n    return delay + 909\n",
    )]);
    let page = search(&dir, question, &["-o", "outline"]);
    assert!(
        page.contains("Candidate (owner unverified)") && page.contains("return delay + 909"),
        "{page}"
    );
    let out = search(&dir, question, &["--format", "json"]);
    assert_eq!(json_results(&out)[0]["context_role"], "candidate", "{out}");
    let code = format!(
        "def schedule(delay):\n{}    if delay < 0:\n        return 0\n    return delay\n",
        "    unrelated()\n".repeat(100)
    );
    let dir = project(&[("utility.py", &code)]);
    let page = search(&dir, question, &["-o", "outline"]);
    assert!(
        page.contains("Candidate (outline, owner unverified)")
            && page.contains("if delay < 0")
            && page.matches("unrelated()").count() < 10,
        "{page}"
    );
}

#[test]
fn qualified_method_traces_renamed_imports_and_shows_the_declaring_class() {
    let dir = project(&[
        ("storage.py", "class Store:\n    def flush(self):\n        return self.commit()\n"),
        ("proxy.py", "from storage import Store as Local\nclass Proxy(Local):\n    pass\n"),
        ("queue.py", "from proxy import Proxy\nclass Queue(Proxy):\n    def stop(self):\n        self.flush()\n"),
        ("unrelated.py", "class Other:\n    def flush(self):\n        return self.discard()\n"),
    ]);
    let query = "How does Queue.flush() work?";
    let out = search(&dir, query, &["--format", "json"]);
    let v = json_results(&out);
    assert_eq!(v[0]["context_role"], "primary", "{out}");
    assert_eq!(
        v[0]["owner_resolution"],
        serde_json::json!({"kind":"inherited","chain":["Queue","Proxy","Store"]}),
        "{out}"
    );
    let outline = search(&dir, query, &[]);
    for part in [
        "Inherited via Queue → Proxy → Store",
        "In Store",
        "return self.commit()",
        "class Proxy(Local):",
    ] {
        assert!(outline.contains(part), "{outline}");
    }
    assert!(!outline.contains("discard"), "{outline}");
    let limited = search(&dir, query, &["--format", "json", "--max-results", "1"]);
    assert_eq!(json_results(&limited).len(), 1, "{limited}");
    std::fs::write(
        dir.path().join("proxy.py"),
        "from vendor import Remote\nclass Proxy(Remote):\n    pass\n",
    )
    .unwrap();
    let unresolved = search(&dir, query, &["--format", "json"]);
    let hit = &json_results(&unresolved)[0];
    assert_eq!(hit["context_role"], "candidate", "{unresolved}");
    assert_eq!(
        hit["owner_resolution"],
        serde_json::json!({"kind":"unresolved_base","owner":"Queue","base":"Remote"}),
        "{unresolved}"
    );
}

#[test]
fn qualified_method_checks_exports_before_following_a_base() {
    for (parent,source, child,import) in [
        ("storage.ts","export class Store {\n  flush() {\n    return this.commit();\n  }\n}\n","queue.ts","import { Store as Base } from './storage';\nclass Queue extends Base {}\n"),
        ("storage.js","class Store {\n  flush() {\n    return this.commit();\n  }\n}\nexports.Store = Store;\n","queue.js","const lib = require('./storage');\nclass Queue extends lib.Store {}\n"),
    ] {
        let dir=project(&[(parent,source),(child,import)]);
        let query = "How does Queue.flush() work?";
        let out=search(&dir,query,&["--format","json"]);
        assert_eq!(json_results(&out)[0]["owner_resolution"]["chain"],serde_json::json!(["Queue","Store"]),"{out}");
        std::fs::write(dir.path().join(parent),source.replace("export class","class").replace("exports.Store = Store;","exports.Store = Other;")).unwrap();
        let out=search(&dir,query,&["--format","json"]);
        assert!(json_results(&out).iter().all(|hit|hit["context_role"]!="primary" && hit["owner_resolution"]["kind"]!="inherited"),"{out}");
    }
}

#[test]
fn masked_or_cyclic_methods_never_claim_a_verified_implementation() {
    let storage = "class Store:\n    def flush(self):\n        return self.commit()\nclass Other:\n    def flush(self):\n        return self.discard()\n";
    for class in [
        "from storage import Store, Other\nStore.flush = Other.flush\nclass Queue(Store):\n    pass\n",
        "from storage import Store, Other\nclass Queue(Store):\n    pass\nAlias = Queue\nsetattr(Alias, 'flush', Other.flush)\n",
        "from storage import Store, Other\nclass Queue(Store):\n    def flush(self):\n        return 7\nQueue.flush = Other.flush\n",
        "from storage import Store\nclass Queue(Store):\n    def __init__(self):\n        self.flush = lambda: 1\n",
        "class Queue(Proxy):\n    pass\nclass Proxy(Queue):\n    def flush(self):\n        return 7\n",
    ] {
        let dir = project(&[("storage.py",storage),("queue.py",class)]);
        let out=search(&dir,"How does Queue.flush() work?", &[]);
        assert!(!out.contains("Implementation") && !out.contains("Inherited via"),"{class}\n{out}");
    }
    for mask in [
        "\"flush\"() { return 7; }",
        "constructor(public flush: () => number) { super(); }",
    ] {
        let src=format!("class Store {{\n  flush() {{\n    return this.commit();\n  }}\n}}\nclass Queue extends Store {{\n  {mask}\n}}\n");
        let dir = project(&[("queue.ts", &src)]);
        let out = search(&dir, "How does Queue.flush() work?", &[]);
        assert!(
            !out.contains("Implementation") && !out.contains("Inherited via"),
            "{src}\n{out}"
        );
    }
}

#[test]
fn visible_method_replacement_is_evidence_without_a_dispatch_claim() {
    let classes = "class Store:\n    def flush(self):\n        return self.commit()\nclass Backup:\n    def flush(self):\n        return self.discard()\nclass Queue(Store):\n    pass\n";
    let patch = "Queue.flush = Backup.flush";
    let query = "How does Queue.flush() work?";
    let dir = project(&[("storage.py", &format!("{classes}{patch}\n"))]);
    let out = search(&dir, query, &[]);
    assert!(
        out.contains("Candidate (owner unverified)") && out.contains(patch),
        "{out}"
    );
    assert!(
        out.find("return self.discard()").unwrap() < out.find("return self.commit()").unwrap(),
        "{out}"
    );
    assert!(
        !out.contains("Implementation") && !out.contains("Follow-up:"),
        "{out}"
    );
    let limited = search(&dir, query, &["--max-results", "2"]);
    assert!(
        limited.matches("File: ").count() <= 2 && !limited.contains("Implementation"),
        "{limited}"
    );
    std::fs::write(
        dir.path().join("storage.py"),
        format!("{classes}def install():\n    {patch}\n"),
    )
    .unwrap();
    let out = search(&dir, query, &["--format", "json"]);
    let v = json_results(&out);
    assert_ne!(v[0]["context_role"], "primary", "{out}");
    assert!(
        !v[0]["code"]
            .as_str()
            .unwrap()
            .contains("return self.discard()"),
        "{out}"
    );
}

fn compact_argument_example(call: &str, parameters: &str, decision: &str) -> String {
    let pad = "    value += 1\n".repeat(110);
    let src = format!("def fetch_card(active):\n    return assemble({call})\n\ndef assemble({parameters}):\n    value = 5\n{pad}{decision}\n{pad}    return value\n");
    let dir = project(&[("cards.py", &src)]);
    let out = search(&dir, "How does fetch_card work?", &["--max-tokens", "2000"]);
    assert!(
        out.contains("def assemble(") && out.contains("lines omitted"),
        "{out}"
    );
    out
}

#[test]
fn compact_delegates_keep_the_decision_for_visible_arguments() {
    let branches = "    if wake and mode == 'idle':\n        return 'wrong branch'\n    if not wake and mode == 'idle':\n        return 'suspended'";
    for call in ["mode='idle'", "wake=False, mode='idle'"] {
        let out = compact_argument_example(call, "mode, *, wake=False", branches);
        assert!(
            out.contains("if not wake and mode") && out.contains("'suspended'"),
            "{out}"
        );
        assert!(!out.contains("wrong branch"), "{out}");
    }
    let out = compact_argument_example(
        "-2",
        "amount",
        "    if amount < 0:\n        return 'refund'",
    );
    assert!(out.contains("'refund'"), "{out}");
}

#[test]
fn compact_delegates_abstain_on_unknown_or_invalidated_bindings() {
    for (call, params, guard) in [
        ("active + 1", "limit=3", "    if limit == 3:"),
        ("limit=active", "limit=3", "    if limit == 3:"),
        ("**active", "limit=3", "    if limit == 3:"),
        ("False", "enabled", "    if enabled and value:"),
        ("True", "enabled", "    if enabled and unknown(value):"),
        (
            "7",
            "limit",
            "    for limit in [0]: pass\n    if limit == 7:",
        ),
        ("7", "limit", "    limit = 2\n    if limit == 7:"),
        ("False", "enabled", "    if enabled != 0:"),
    ] {
        let out =
            compact_argument_example(call, params, &format!("{guard}\n        return 'decoy'"));
        assert!(!out.contains("decoy"), "{call} {out}");
    }
    let out = compact_argument_example(
        "False, 7",
        "enabled, mode",
        "    if enabled:\n        if mode == 7:\n            return 'unreachable'",
    );
    assert!(!out.contains("unreachable"), "{out}");
}

#[test]
fn imported_constants_preserve_calls_and_respect_rebinding() {
    let config = "LIMIT = 7\ndef FACTORY():\n    return 'called'\n";
    for (prefix, expected) in [
        ("", true),
        ("config.LIMIT = 1986\n", false),
        ("config = other\n", false),
    ] {
        let src = format!("import config\n{prefix}def fetch_card(count):\n    if count > config.LIMIT:\n        return None\n    return count\n");
        let dir = project(&[("config.py", config), ("cards.py", &src)]);
        let out = search(&dir, "How does fetch_card handle the limit?", &[]);
        assert_eq!(out.contains("LIMIT = 7"), expected, "{out}");
    }
    let src="import config\ndef fetch_card(count):\n    item = config.FACTORY()\n    return item, config.FACTORY\n";
    let dir = project(&[("config.py", config), ("cards.py", src)]);
    let out = search(&dir, "How does fetch_card work?", &[]);
    assert!(out.contains("return 'called'"), "{out}");
}

#[test]
fn go_literal_initializers_must_explain_a_visible_reference() {
    let src="package card\nvar DefaultLimit = 71\nconst (\n  MaxRetries = 33\n  OtherRetries = 67\n)\nfunc FetchCard(n int) int {\n  if n > MaxRetries { return 0 }\n  return calculate(n, DefaultLimit)\n}\n";
    let dir = project(&[("cards.go", src)]);
    let out = search(
        &dir,
        "How does FetchCard choose the default limit and handle retries?",
        &[],
    );
    assert!(
        out.contains("var DefaultLimit = 71") && out.contains("MaxRetries = 33"),
        "{out}"
    );
    assert!(!out.contains("OtherRetries"), "{out}");
}

#[test]
fn a_recovered_parent_guard_cannot_reintroduce_a_false_nested_branch() {
    let out = compact_argument_example("True, 1","active, mode",
        "    if active:\n        if mode == 7:\n            return 'unreachable'\n        return 'working'");
    assert!(out.contains("return 'working'"), "{out}");
    assert!(!out.contains("unreachable"), "{out}");
}

#[test]
fn a_recovered_delegate_requires_a_real_flag_and_shows_the_parameter_list() {
    let pad = "    amount += 1\n".repeat(110);
    for (call, expected) in [("assemble(7, True)", true), ("assemble(7) # False", false)] {
        let src = format!("def fetch_card():\n    x = 5\n    a = x + 4\n    z = a + 4\n    {call}\n    return x + a + z\n\ndef assemble(\n    limit,\n    flag=False,\n):\n    amount = 0\n{pad}    if limit == 7:\n        return 'seven'\n{pad}    return amount\n");
        let dir = project(&[("cards.py", &src)]);
        let out = search(&dir, "How does fetch_card work?", &[]);
        assert_eq!(out.contains("return 'seven'"), expected, "{out}");
        if expected {
            assert!(
                out.contains("flag=False") && out.contains("lines omitted"),
                "{out}"
            );
        }
    }
}

#[test]
fn restoring_a_flag_does_not_inline_an_unrelated_callback() {
    let out = compact_argument_example("True","enabled",
        "    if enabled:\n        callback = lambda: 'delayed'\n    if enabled:\n        return 'immediate'");
    assert!(out.contains("return 'immediate'"), "{out}");
    assert!(!out.contains("'delayed'"), "{out}");
}

#[test]
fn a_lexical_question_follows_an_unpacked_import_to_its_parameter_guard() {
    let entry = r#"from workshop import mark_lane

def consign_parcel(ticket):
    if not ticket:
        return None
    code = ticket.strip()
    token, allowed = mark_lane(code)
    if allowed:
        return token
    return None
"#;
    let mut workshop =
        String::from("def mark_lane(code):\n    if not code:\n        return None, False\n");
    for zone in 0..28 {
        workshop.push_str(&format!(
            "    if code == \"R{zone}\":\n        return \"zone{zone}\", True\n"
        ));
    }
    workshop.push_str(
        r#"    if code.startswith("XL-"):
        code = code.removeprefix("XL-")
        return code, True
    return None, False
"#,
    );
    let dir = project(&[("entry.py", entry), ("workshop.py", &workshop)]);
    let query = "How does consign_parcel(ticket) choose oversized crate tokens?";
    for flags in [&[][..], &["--max-tokens", "2000"][..]] {
        let out = search(&dir, query, flags);
        for evidence in [
            "token, allowed = mark_lane(code)",
            "called from entry.py:7",
            "def mark_lane(code):",
            "if code.startswith(\"XL-\"):",
            "code = code.removeprefix(\"XL-\")",
            "return code, True",
            "lines omitted",
        ] {
            assert!(out.contains(evidence), "missing {evidence:?} in {out}");
        }
        assert!(!out.contains("zone14"), "{out}");
    }

    let small = search(&dir, query, &["--max-results", "1"]);
    assert!(
        small.contains("token, allowed = mark_lane(code)"),
        "{small}"
    );
    assert!(!small.contains("def mark_lane("), "{small}");

    // No credit for a different call sharing the line, a shadowed binding,
    // an incompatible signature, or a result overwritten before the guard.
    for variant in [
        entry.replace(
            "token, allowed = mark_lane(code)",
            "mark_lane(code); token, allowed = other(code)",
        ),
        entry.replace("def consign", "from other import *\n\ndef consign"),
        entry.replace("= mark_lane(code)", "= mark_lane(code, ticket)"),
        entry.replace(
            "    if allowed:",
            "    token, allowed = 'pending', True\n    if allowed:",
        ),
    ] {
        let dir = project(&[
            ("entry.py", &variant),
            ("workshop.py", &workshop),
            ("other.py", "def mark_lane(code): return 42, False\n"),
        ]);
        let out = search(&dir, query, &[]);
        assert!(out.contains("def consign_parcel"), "{out}");
        assert!(!out.contains("def mark_lane("), "{out}");
    }
}

#[test]
fn inline_examples_do_not_turn_questions_into_boolean_filters() {
    for note in [
        "",
        "# Rounding a budget for 73 credits, reducing payload cost when the cache overflows.\n",
    ] {
        let dir = project(&[
            ("unit.py", "def round_budget(n):\n    return min(n, 77)\n"),
            ("notes.py", note),
        ]);
        for q in [
            "How does round_budget handle 73, 94 credits; does the cache overflow and reduce payload cost?",
            "What does round_budget return when called with 94 and 100 credits?",
            "What does (round_budget) return when given 94 and 100 credits?",
            "How does round_budget(12) work for zero and 105 credits?",
            "What does round_budget return for [-1, 2] and 100 credits?",
        ] {
            let text = search(&dir, q, &["-o", "json", "--max-results", "1"]);
            let results = json_results(&text);
            assert!(results.first().is_some_and(|item| {
                item["context_role"] == "primary"
                    && item["code"].as_str().is_some_and(|s| s.contains("min(n, 77)"))
            }), "{q}\n{text}");
        }
    }
}

#[test]
fn inline_examples_preserve_explicit_query_syntax() {
    let dir = project(&[
        ("unit.py", "def round_budget(n):\n    return min(n, 77)\n"),
        ("notes.py", "# credits\n"),
    ]);
    for q in [
        "How does (round_budget or credits) handle 94 and 100 credits?",
        "How does (round_budget) handle 94 AND 100 credits?",
        "How does (round_budget) handle 94 and -notes credits?",
        "How does (round_budget) handle 94 and 100 credits lang:rust?",
        "How does (round_budget) handle 94 and \"100 credits\"?",
        "Where is round_budget(94) called from?",
        "budget and (round_budget) or credits?",
    ] {
        let text = search(&dir, q, &["-o", "json"]);
        assert!(
            !text.contains("\"context_role\": \"primary\""),
            "{q}\n{text}"
        );
    }
}

#[test]
fn mentioning_a_parenthesized_name_does_not_make_a_neighbor_its_implementation() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..6 {
        std::fs::write(
            dir.path().join(format!("memo{i}.py")),
            format!("# seat chart adjust_width aisle margin cushion fold\ndef memo{i}(n):\n    return n + {i}\n"),
        ).unwrap();
    }
    let q = "How does the aisle margin change when a seat cushion folds, given that a note mentions (adjust_width) in passing?";
    let run = || search(&dir, q, &["-o", "json", "--max-results", "3"]);
    let absent = run();
    assert!(
        json_results(&absent)
            .iter()
            .all(|item| item["context_role"] != "primary"),
        "{absent}"
    );

    std::fs::write(
        dir.path().join("unit.py"),
        "def adjust_width(n):\n    return 2 * n\n",
    )
    .unwrap();
    let present = run();
    assert!(
        json_results(&present)
            .first()
            .is_some_and(|item| item["code"]
                .as_str()
                .is_some_and(|s| s.contains("return 2 * n"))),
        "{present}"
    );
}

#[test]
fn a_named_api_needs_more_than_a_leading_comment_to_promote_the_next_function() {
    let query = "How does flush_spool handle stale packets when the buffer reaches capacity and another packet arrives?";
    for mention in ["", "flush_spool "] {
        let source = format!(
            "# {mention}handles stale packets after the buffer reaches capacity.\ndef unrelated(key):\n    return key\n"
        );
        let dir = project(&[("app.py", &source)]);
        let missing = search(&dir, query, &["-o", "json"]);
        let results = json_results(&missing);
        assert!(
            results.iter().any(|item| item["code"]
                .as_str()
                .is_some_and(|s| s.contains("stale packets"))),
            "{missing}"
        );
        assert!(
            results.iter().all(|item| item["context_role"] != "primary"),
            "{missing}"
        );

        let documented = search(&dir, "How does the import handle stale packets when the buffer reaches capacity and another packet arrives?", &["-o", "json"]);
        assert!(!json_results(&documented).is_empty(), "{documented}");

        std::fs::write(
            dir.path().join("app.py"),
            format!("{source}\ndef flush_spool(messages):\n    return messages[-1]\n"),
        )
        .unwrap();
        let present = search(&dir, query, &["-o", "json"]);
        assert!(
            json_results(&present)
                .first()
                .is_some_and(|item| item["context_role"] == "primary"
                    && item["code"]
                        .as_str()
                        .is_some_and(|s| s.contains("return messages[-1]"))),
            "{present}"
        );
    }
}

#[test]
fn a_parenthetical_aside_cannot_override_an_explicit_api() {
    let dir = project(&[(
        "unit.py",
        "def parse_config(payload):\n    return payload.get('timeouts')\n\ndef optional(value):\n    return value is not None\n",
    )]);
    for q in [
        "How does parse_config handle timeouts (optional)?",
        "How does parse_config handle (optional) timeouts?",
    ] {
        let text = search(&dir, q, &["-o", "json", "--max-results", "1"]);
        assert!(
            json_results(&text).first().is_some_and(|item| item["code"]
                .as_str()
                .is_some_and(|s| s.contains("def parse_config"))),
            "{q}\n{text}"
        );
    }
}

#[test]
fn typed_namesake_returns_the_small_implementation_as_an_alternative() {
    for (ext,query,source) in [
        ("go","ApplyFee","package fees\nvar local = &Policy{}\ntype Policy struct{}\nfunc ApplyFee(n int) int { return local.ApplyFee(n) }\nfunc (p *Policy) ApplyFee(n int) int {\n if n < 0 { return 0 }\n return n + 73\n}"),
        ("py","apply_fee","def apply_fee(n):\n    return local.apply_fee(n)\n\nclass Policy:\n    def apply_fee(self,n):\n        if n < 0: return 0\n        return n + 73\n\nlocal = Policy()"),
        ("rs","apply_fee","pub fn apply_fee(n:i32)->i32 { LOCAL.apply_fee(n) }\nstruct Policy;\nimpl Policy {\n fn apply_fee(&self,n:i32)->i32 {\n if n<0 {return 0;}\n n + 73\n }\n}\nstatic LOCAL: Policy = Policy;"),
        ("js","applyFee","function applyFee(n) { return local.applyFee(n); }\nclass Policy {\n  applyFee(n) {\n    if (n < 0) return 0;\n    return n + 73;\n  }\n}\nconst local = new Policy();"),
        ("ts","applyFee","function applyFee(n: number) { return local.applyFee(n); }\nclass Policy {\n  applyFee(n: number) {\n    if (n < 0) return 0;\n    return n + 73;\n  }\n}\nconst local = new Policy();")
    ] {
        let dir=project(&[(&format!("service.{ext}"),source)]);
        let hits=json_results(&search(&dir,query,&["-o","json"]));
        let implementation=hits.iter().find(|r| r["context_role"]=="alternative").unwrap_or_else(||panic!("{ext} {hits:?}"));
        let code=implementation["code"].as_str().unwrap();
        assert!(code.contains("n + 73"),"{ext}: {hits:?}");
        let lo=implementation["lines"][0].as_u64().unwrap();
        let hi=implementation["lines"][1].as_u64().unwrap();
        assert_eq!(hi-lo+1, code.lines().count() as u64);
        let shown=search(&dir,query,&[]);
        assert!(shown.contains("n + 73") && !shown.contains("Inspect the other definition"),"{ext}: {shown}");
        assert!(!search(&dir,query,&["--max-results","1"]).contains("n + 73"));
    }
}

#[test]
fn typed_namesake_requires_visible_unshadowed_binding_and_spare_room() {
    for (args, binding) in [
        ("n", "local = Different()"),
        ("local, n", "local = Policy()"),
        ("n", "local = Policy()\nlocal = Different()"),
        ("n", "# local = Policy()"),
        ("n", "def misleading():\n    local = Policy()"),
        ("n", "local = Policy()"),
    ] {
        let code=format!("def apply_fee({args}):\n    return local.apply_fee(n)\n\nclass Policy:\n    def apply_fee(self,n):\n        if n < 0: return 0\n        return n + 73\n\n{binding}\n");
        let dir = project(&[("fees.py", &code)]);
        let limit = &["--max-bytes", "100"][..];
        let flags = if args == "n" && binding == "local = Policy()" {
            limit
        } else {
            &[]
        };
        let shown = search(&dir, "apply_fee", flags);
        assert!(
            shown.contains("local.apply_fee") && !shown.contains("n + 73"),
            "{shown}"
        );
    }
}

#[test]
fn single_word_operation_can_show_a_guarded_caller_only_in_spare_space() {
    let dir = project(&[(
        "registry.py",
        "class Registry:
    def release(self, request):
        if request.blocked:
            return False
        if self.accept(request):
            return self.process(request)
        return False

    def accept(self, request):
        return self.policy.permits(request) and request.enabled
",
    )]);
    let query = "accept policy blocked";
    let normal = search(&dir, query, &[]);
    assert!(
        normal.contains("def accept") && normal.contains("if request.blocked:"),
        "{normal}"
    );
    for args in [
        ["--max-results", "1"],
        ["--max-tokens", "40"],
        ["--max-bytes", "160"],
    ] {
        let tight = search(&dir, query, &args);
        assert!(
            tight.contains("def accept") && !tight.contains("def release"),
            "{tight}"
        );
    }
}

#[test]
fn instance_forwarding_does_not_assume_static_or_interface_dispatch() {
    for (file, query, source) in [
        ("fees.js","applyFee","function applyFee(n) { return local.applyFee(n); }\nclass Policy {\n static applyFee(n) {\n  return n + 73;\n }\n}\nconst local = new Policy();\n"),
        ("fees.go","ApplyFee","package fees\ntype Selector interface { ApplyFee(int) int }\nvar local Selector = &Policy{}\ntype Policy struct{}\nfunc ApplyFee(n int) int {return local.ApplyFee(n)}\nfunc (p *Policy) ApplyFee(n int) int {\n return n + 73\n}\n")
    ] {
        let dir = project(&[(file,source)]);
        let shown=search(&dir,query,&[]);
        assert!(shown.contains("local.") && !shown.contains("n + 73"),"{shown}");
    }
}

#[test]
fn forwarding_alternative_keeps_one_short_specialization_after_its_call() {
    for (statement, modifier, method, expected) in [
        ("return this.applyRateBands(n);", "", "applyRateBands", true),
        (
            "this.applyRateBands(n); return n;",
            "",
            "applyRateBands",
            false,
        ),
        (
            "return this.applyRateBands(n);",
            "static ",
            "applyRateBands",
            false,
        ),
        ("return this.applyRateable(n);", "", "applyRateable", false),
        (
            "return other.applyRateBands(n);",
            "",
            "applyRateBands",
            false,
        ),
    ] {
        let src = format!(
            "function applyRate(n) {{ return local.applyRate(n); }}
class Policy {{
  applyRate(n) {{
    {statement}
  }}
  {modifier}{method}(n) {{
    return n + 73;
  }}
}}
const local = new Policy();
"
        );
        let dir = project(&[("fees.js", &src)]);
        let text = search(&dir, "applyRate", &[]);
        assert!(text.contains("local.applyRate(n)"), "{text}");
        assert_eq!(text.contains("n + 73"), expected, "{text}");
        if expected {
            assert!(text.contains("called from line 4"), "{text}");
            assert!(text.find(statement).unwrap() < text.find("n + 73").unwrap());
            for args in [
                ["--max-bytes", "130"],
                ["--max-tokens", "36"],
                ["--max-results", "3"],
            ] {
                let limited = search(&dir, "applyRate", &args);
                assert!(
                    limited.contains("local.applyRate(n)") && !limited.contains("n + 73"),
                    "{limited}"
                );
            }
        }
    }
}

#[test]
fn static_and_instance_calls_require_the_same_receiver_kind() {
    for (caller, callee) in [
        ("", ""),
        ("static ", "static "),
        ("", "static "),
        ("static ", ""),
    ] {
        let src = format!(
            "class Invoice {{
  {caller}processInvoice(amount) {{
    if (!amount) return 0;
    const total = this.regionalAdjustment(amount);
    return total;
  }}
  {callee}regionalAdjustment(amount) {{
    return amount + 73;
  }}
}}
"
        );
        let dir = project(&[("bill.js", &src)]);
        let shown = search(&dir, "process invoice regional adjustment", &[]);
        assert!(shown.contains("this.regionalAdjustment"), "{shown}");
        assert_eq!(
            shown.contains("called from line 4"),
            caller == callee,
            "{shown}"
        );
    }
}

#[test]
fn same_name_is_not_enough_to_link_a_shadowed_method() {
    for replacement in [
        "applyRateBands = n => n + 28;",
        "constructor() { this.applyRateBands = n => n + 28; }",
        "constructor() { this['applyRateBands'] = n => n + 28; }",
        "applyRate = n => n + 28;",
    ] {
        let src = format!(
            "function applyRate(n) {{ return local.applyRate(n); }}
class Policy {{
  {replacement}
  applyRate(n) {{
    return this.applyRateBands(n);
  }}
  applyRateBands(n) {{
    return n + 73;
  }}
}}
const local = new Policy();
"
        );
        let dir = project(&[("fees.js", &src)]);
        let text = search(&dir, "applyRate", &[]);
        assert!(
            text.contains("local.applyRate(n)") && !text.contains("n + 73"),
            "{text}"
        );
    }
    for replacement in [
        "applyRateBands = lambda self, n: n + 28",
        "def __init__(self): self.applyRateBands = lambda n: n + 28",
    ] {
        let src = format!(
            "def applyRate(n):
    return local.applyRate(n)
class Policy:
    def applyRate(self, n):
        return self.applyRateBands(n)
    def applyRateBands(self, n):
        return n + 73
    {replacement}
local = Policy()
"
        );
        let dir = project(&[("fees.py", &src)]);
        let text = search(&dir, "applyRate", &[]);
        assert!(
            text.contains("local.applyRate(n)") && !text.contains("n + 73"),
            "{text}"
        );
    }
}

#[test]
fn related_definitions_respect_conditional_scopes() {
    for (caller, callee) in [
        (
            "class Invoice extends Prior {\n  processInvoice",
            "class Invoice {\n  regionalAdjustment",
        ),
        ("function processInvoice", "function regionalAdjustment"),
    ] {
        let class = caller.starts_with("class");
        let receiver = if class { "this." } else { "" };
        let end = if class { "}" } else { "" };
        let src = format!(
            "if (window.ready) {{
  {caller}(amount) {{
    if (!amount) return 0;
    const total = {receiver}regionalAdjustment(amount);
    return total;
  }}
  {end}
}} else {{
  {callee}(amount) {{
    return amount + 73;
  }}
  {end}
}}
"
        );
        let dir = project(&[("bill.js", &src)]);
        let shown = search(&dir, "process invoice regional adjustment", &[]);
        assert!(
            shown.contains("regionalAdjustment(amount)") && !shown.contains("called from line"),
            "{shown}"
        );
    }
}

#[test]
fn catch_and_iteration_bindings_hide_outer_delegates() {
    for statement in [
        "for (const applyRateBands of fees) { return applyRateBands(n); }",
        "try { throw options.adjust; } catch (applyRateBands) { return applyRateBands(n); }",
    ] {
        let src = format!(
            "function applyRate(n) {{ return local.applyRate(n); }}
class Policy {{
  applyRate(n) {{
    {statement}
  }}
}}
function applyRateBands(n) {{
  return n + 73;
}}
const local = new Policy();
"
        );
        let dir = project(&[("fees.js", &src)]);
        let text = search(&dir, "applyRate", &[]);
        assert!(
            text.contains(statement) && !text.contains("n + 73"),
            "{text}"
        );
    }
}

#[test]
fn follow_return_values_but_do_not_follow_discarded_work() {
    let src = "def net_charge(n):
    return normalize_price(n)
def normalize_price(n):
    if n < 0: return 0
    return choose_rate(n)
def choose_rate(n):
    if n == 0: return 0
    return apply_band(n)
def apply_band(n):
    return n * 73
";
    for query in ["net_charge", "net charge", "calculate net charge"] {
        let dir = project(&[("bill.py", src)]);
        let text = search(&dir, query, &["--session", "checkout"]);
        assert!(
            text.contains("n * 73") && text.contains("called from line 8"),
            "{text}"
        );
        assert_eq!(text.matches("n * 73").count(), 1);
        let page = search(&dir, query, &["--session", "checkout"]);
        assert!(!page.contains("n * 73"), "{page}");
        let limited = search(&dir, query, &["--max-results", "2"]);
        assert!(!limited.contains("n * 73"), "{limited}");
    }
    let discarded = src.replace(
        "return normalize_price(n)",
        "normalize_price(n)\n    return n + 9",
    );
    let dir = project(&[("bill.py", &discarded)]);
    let text = search(&dir, "net_charge", &[]);
    assert!(
        text.contains("return n + 9") && !text.contains("n * 73"),
        "{text}"
    );
}

#[test]
fn trailing_comments_and_generous_caps_preserve_short_return_paths() {
    let dir = project(&[("bill.py","def net_charge(n):\n    return calculate_tax(n)  # include VAT\ndef calculate_tax(x):\n    return x * 73\n")]);
    for flags in [["--max-tokens", "500"], ["--max-bytes", "1024"]] {
        let text = search(&dir, "net charge", &flags);
        assert!(
            text.contains("x * 73") && text.contains("called from line 2"),
            "{text}"
        );
    }
    for flags in [["--max-tokens", "15"], ["--max-bytes", "55"]] {
        let text = search(&dir, "net charge", &flags);
        assert!(!text.contains("x * 73"), "{text}");
    }
}

#[test]
fn wildcard_imports_can_override_module_delegates() {
    for (suffix, linked) in [
        ("from discounts import *", false),
        ("if enabled:\n    from discounts import *", false),
        ("import discounts\n# from discounts import *", true),
    ] {
        let src = format!("def net_charge(n):\n    return calculate_tax(n)\ndef calculate_tax(x):\n    return x * 73\n{suffix}\n");
        let dir = project(&[("bill.py", &src)]);
        for query in ["net charge", "net_charge"] {
            let text = search(&dir, query, &[]);
            assert!(text.contains("return calculate_tax(n)"), "{text}");
            assert_eq!(text.contains("x * 73"), linked, "{text}");
        }
    }
}

#[test]
fn lexical_return_paths_reject_shadowed_and_discarded_calls() {
    for statement in [
        "(calculate_tax := lambda x: x * 3)",
        "calculate_tax, *others = values",
        "class calculate_tax: pass",
        "match values:\n        case [calculate_tax]: pass",
    ] {
        let src = format!("def net_charge(n):\n    {statement}\n    return calculate_tax(n)\ndef calculate_tax(x):\n    return x * 73\n");
        let dir = project(&[("bill.py", &src)]);
        let text = search(&dir, "net charge", &[]);
        assert!(
            text.contains("net_charge") && !text.contains("x * 73"),
            "{text}"
        );
    }
    for (prefix, suffix) in [("", ";"), ("use other::calculate_tax;", "")] {
        let src = format!("fn net_charge(n: u64) {{\n    {prefix}\n    calculate_tax(n){suffix}\n}}\nfn calculate_tax(x: u64) -> u64 {{\n    x * 73\n}}\n");
        let dir = project(&[("bill.rs", &src)]);
        let text = search(&dir, "net charge", &[]);
        assert!(
            text.contains("net_charge") && !text.contains("x * 73"),
            "{text}"
        );
    }
}

#[test]
fn lexical_header_only_hits_need_an_unambiguous_return() {
    for (suffix, expected) in [
        ("", true),
        ("if (override) calculateTax = n => n + 3;", false),
    ] {
        let src=format!("function netCharge(n) {{\n    return calculateTax(n);\n}}\nfunction calculateTax(x) {{\n    return x * 73;\n}}\n{suffix}\n");
        let dir = project(&[("bill.js", &src)]);
        let text = search(&dir, "net charge", &[]);
        assert!(text.contains("return calculateTax(n)"), "{text}");
        assert_eq!(text.contains("x * 73"), expected, "{text}");
    }
}

#[test]
fn repeating_one_helper_does_not_hide_a_visible_later_decision() {
    let mut src = String::from("def settleLedger(v):\n");
    src.push_str(&"    v = convert(v)\n".repeat(27));
    src.push_str("    v = taxRate(v)\n    return v\n\ndef convert(v):\n    return v+1\n\ndef taxRate(v):\n    if v < 5:\n        return 1\n");
    for i in 6..20 {
        src.push_str(&format!("    if v < {i}: return {}\n", i + 2));
    }
    src.push_str("    return 531\n");
    let dir = project(&[("payments.py", &src)]);
    let text = search(&dir, "settle ledger tax rate", &[]);
    assert!(
        text.contains("v = taxRate(v)") && text.contains("called from line 29"),
        "{text}"
    );
    assert_eq!(text.matches("return 531").count(), 1, "{text}");
}

#[test]
fn owner_preference_keeps_another_implementation_with_missing_query_evidence() {
    let src = "class Ledger:
    def commit(self,v):
        if v.enabled:
            return self.save(v)
        return False
class Peer:
    def commit(self,v):
        if v.enabled:
            return self.flush(v)
        return False
";
    let dir = project(&[("payments.py", src)]);
    let named = search(&dir, "Ledger commit flush", &[]);
    assert!(named.contains("self.flush(v)"), "{named}");
    let same = search(&dir, "Ledger commit enabled", &[]);
    assert!(
        same.contains("self.save(v)") && !same.contains("self.flush(v)"),
        "{same}"
    );
    let other=project(&[("queue.py","class Ledger:\n    def send_packet(self):\n        return self.first\nclass Peer:\n    def packet_count(self):\n        return self.decoy\n")]);
    let text = search(&other, "Ledger send packet count", &[]);
    assert!(!text.contains("self.decoy"), "{text}");
}

#[test]
fn guard_result_must_be_from_the_same_binding() {
    for (setup, linked) in [
        ("", true),
        ("batchReady, _ = adapters", false),
        ("[_, batchReady] = adapters", false),
    ] {
        let src=format!("def batchReady(items):\n    return len(items) > 9\n\ndef archiveMonitor(items, adapters):\n    {setup}\n    if batchReady(items):\n        return process(items)\n    return False\n");
        let dir = project(&[("archive.py", &src)]);
        let text = search(&dir, "batch ready archive", &[]);
        assert!(text.contains("len(items) > 9"), "{text}");
        assert_eq!(text.contains("return process(items)"), linked, "{text}");
    }
}

#[test]
fn single_identifier_helper_must_control_the_result() {
    for (call, want) in [
        ("self.send_message_header(v)?;", true),
        ("self.send_message_header(v);", false),
        ("other.send_message_header(v)?;", false),
    ] {
        let mut src=format!("struct Out;\nimpl Out {{\n    fn send_message(&self,v: u32,other:&Out)->Result<u32,()> {{\n        if v==0 {{return Err(());}}\n        let v = v + 1;\n        {call}\n        self.send_body(v)\n    }}\n\n    fn send_message_header(&self,v: u32)->Result<u32,()>{{\n        let mut acc = 0;\n");
        for i in 1..15 {
            src.push_str(&format!("        if v=={i} {{acc+= {i};}}\n"));
        }
        src.push_str("        Ok(acc+843)\n    }\n}\n");
        let dir = project(&[("payments.rs", &src)]);
        let text = search(&dir, "send_message", &[]);
        assert!(text.contains(call), "{text}");
        assert_eq!(text.contains("Ok(acc+843)"), want, "{text}");
        let one = search(&dir, "send_message", &["--max-results", "1"]);
        assert!(!one.contains("Ok(acc+843)"), "{one}");
    }
}

#[test]
fn methods_share_a_go_receiver_type_across_declarations() {
    let src = "package worker
type Ledger struct { pending bool; state bool }
func (b *Ledger) commit() bool {
    return b.flush()
}
func (b *Ledger) revoke() bool {
    return b.cancel()
}
func (b *Ledger) flush() bool {
    return b.pending
}
func (b *Ledger) cancel() bool {
    return b.pending
}
func (b *Ledger) restore() bool {
    if b.pending {return b.commit()}
    return false
}
";
    let dir = project(&[("worker.go", src)]);
    let text = search(&dir, "Ledger commit revoke pending", &[]);
    assert!(
        text.contains("return b.cancel()") && text.contains("func (b *Ledger) cancel()"),
        "{text}"
    );
}

#[test]
fn specializations_do_not_resolve_through_imports_or_instance_rebinding() {
    for (prefix, edge) in [
        ("use other::process_order_fast;", false),
        ("use other::*;", false),
        ("/* use the fast path */", true),
        (r#"let _ = "must use";"#, true),
    ] {
        let mut rust = format!("fn process_order(x: u32)->Result<u32,()> {{\n    {prefix}\n    if x==0 {{return Err(());}}\n    let v=x+1;\n    process_order_fast(v)?;\n    Ok(x)\n}}\nfn process_order_fast(x:u32)->Result<u32,()>{{\n");
        for i in 1..15 {
            rust.push_str(&format!("    if x=={i} {{return Err(());}}\n"));
        }
        rust.push_str("    Ok(x+843)\n}\n");
        let dir = project(&[("order.rs", &rust)]);
        let text = search(&dir, "process_order", &[]);
        assert!(
            text.contains("process_order_fast(v)?;") && text.contains("Ok(x+843)") == edge,
            "{text}"
        );
    }
    let mut python = String::from(
        "class Ledger:
    def __init__(self, impls):
        self.process_order_fast, self.log = impls
    def process_order(self, x):
        prepare()
        check(x)
        validate(x)
        return self.process_order_fast(x)
    def process_order_fast(self,x):
",
    );
    for i in 1..15 {
        python.push_str(&format!("        if x=={i}: return False\n"));
    }
    python.push_str("        return x+843\n");
    let dir = project(&[("order.py", &python)]);
    let text = search(&dir, "process_order", &[]);
    assert!(
        text.contains("self.process_order_fast(x)") && !text.contains("return x+843"),
        "{text}"
    );
}

#[test]
fn cramped_or_long_caller_keeps_the_decision_in_the_outline() {
    for count in [12, 24] {
        let audits = "    audit(items)\n".repeat(count);
        let code=format!("def batchReady(items):\n    return len(items) > 9\n\ndef archiveMonitor(items):\n{audits}    if batchReady(items):\n        return process(items)\n    return False\n");
        let dir = project(&[("queue.py", &code)]);
        let text = search(&dir, "batch ready archive", &["--max-tokens", "58"]);
        assert!(
            text.contains("if batchReady(items):")
                && text.contains("return process(items)")
                && !text.contains("audit(items)"),
            "{text}"
        );
    }
}

#[test]
fn identifier_pair_preserves_bindings_and_stops_when_exhausted() {
    let dir = project(&[
        ("input.py","def parseRecord(data):\n    if not data:\n        return None\n    return data.strip()\n"),
        ("codec.py","def decode_record(data):\n    item = parseRecord(data)\n    if item is None:\n        return False\n    return item.upper()\n"),
        ("bindings.py","CHOICES = {\n    \"plain\": parseRecord,\n    \"caps\": decode_record,\n}\n"),
        ("test_mock.py", "def parseRecord(data): return 'mock'\n"),
    ]);
    let query = "parseRecord decode_record";
    for format in ["outline", "outline-xml"] {
        let flags = ["--session", format, "-o", format];
        let first = search(&dir, query, &flags);
        for line in [
            "def parseRecord(",
            "def decode_record(",
            "CHOICES = ",
            "item.upper()",
        ] {
            assert_eq!(first.matches(line).count(), 1, "{first}");
        }
        assert!(!first.contains("mock"), "{first}");
        let next = search(&dir, query, &flags);
        assert!(
            !next.contains("CHOICES")
                && !next.contains("def parseRecord(")
                && !next.contains("item.upper()"),
            "{next}"
        );
        if format == "outline" {
            assert!(next.contains("All results retrieved"), "{next}");
        }
    }
    for n in ["1", "2"] {
        let out = search(&dir, query, &["--max-results", n]);
        assert_eq!(
            out.matches("File: ").count(),
            n.parse::<usize>().unwrap(),
            "{out}"
        );
    }
    for flags in [
        vec!["--exact"],
        vec!["--no-merge"],
        vec!["--reranker", "lexical"],
    ] {
        let out = search(&dir, query, &flags);
        assert!(
            !out.contains("Implementation") && !out.contains("Supporting context"),
            "{out}"
        );
    }
}

#[test]
fn identifier_pair_only_supplements_from_code_with_specific_evidence() {
    let dir = project(&[
        ("api.rs","pub fn store_item(package: u8) -> u8 {\n    package + 5\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn unrelated() {\n        let package = 55382;\n        assert_eq!(store_item(package), 99999);\n    }\n}\n"),
        ("junk.py","msg = \"\"\"\nstore_item package\n\"\"\"\nx = 42 # store_item package\n"),
        ("other.py","def worker(package):\n    return package + 100\n"),
    ]);
    let out = search(&dir, "store_item package", &[]);
    assert!(
        out.contains("Implementation") && out.contains("package + 5"),
        "{out}"
    );
    for marker in ["55382", "99999", "junk.py", "package + 100"] {
        assert!(!out.contains(marker), "{out}");
    }
    let allowed = search(&dir, "store_item package", &["--allow-tests"]);
    assert!(allowed.contains("99999"), "{allowed}");
}

#[test]
fn identifier_pair_never_brings_in_an_unmatched_neighboring_function() {
    let dir = project(&[("router.py", "def update_email(address):\n    user = User.get(address)\n    user.set_email(address)\n    return user.save()\n\ndef store_item(package):\n    return package + 8\n")]);
    let out = search(&dir, "store_item package", &[]);
    assert!(out.contains("return package + 8"), "{out}");
    assert!(
        !out.contains("update_email") && !out.contains("user.save()"),
        "{out}"
    );
}

#[test]
fn identifier_pair_keeps_acronym_bindings_with_both_spellings() {
    for name in ["HTTPServer", "HttpServer"] {
        let dir = project(&[
            (
                "server.py",
                &format!("def {name}(config):\n    return config.port\n"),
            ),
            ("routes.py", &format!("ROUTES = {{'/': {name}}}\n")),
        ]);
        let out = search(&dir, &format!("{name} config"), &[]);
        assert!(
            out.contains("config.port") && out.contains("ROUTES = "),
            "{out}"
        );
    }
}

#[test]
fn bare_member_uses_the_requested_type_and_keeps_its_dependency() {
    let dir = project(&[(
        "scheduler.py",
        "class BatchQueue:
    def flush_items(self):
        return self.remaining()
    def remaining(self):
        return self.depth - self.paused

class AsyncQueue:
    def flush_items(self):
        return self.other_count()
    def other_count(self):
        return 999
",
    )]);
    for query in [
        "BatchQueue.flush_items",
        "BatchQueue.flush_items()",
        "BatchQueue::flush_items",
    ] {
        let out = search(&dir, query, &["--format", "json"]);
        let hits = json_results(&out);
        assert_eq!(hits[0]["context_role"], "primary", "{out}");
        assert!(
            out.contains("return self.remaining()") && out.contains("self.depth - self.paused"),
            "{out}"
        );
        assert!(
            !out.contains("other_count") && !out.contains("999"),
            "{out}"
        );
    }
    for query in [
        "AsyncQueue.unknown_value",
        "AbsentQueue::flush_items",
        "\"BatchQueue.flush_items\"",
    ] {
        let out = search(&dir, query, &[]);
        assert!(
            !out.contains("Implementation") && !out.contains("return self.remaining()"),
            "{out}"
        );
    }
    // Instance searches keep ordinary lexical matches.
    let out = search(&dir, "queue.flush_items", &[]);
    assert!(!out.contains("Implementation"), "{out}");
    let out = search(&dir, "BatchQueue.flush_items", &["--exact"]);
    assert!(!out.contains("return self.remaining()"), "{out}");
}

#[test]
fn bare_member_cannot_claim_shadowed_or_nested_owners() {
    let method = "class TicketBook:\n    def full_cost(self):\n        return 12345\n";
    for (name,src) in [
        ("local.py","def TicketBook():\n    def full_cost():\n        return 12345\n    return full_cost".to_string()),
        ("factory.py","class TicketBook:\n    if enabled:\n        def full_cost(self):\n            return 12345\n".into()),
        ("stale.py",format!("{method}TicketBook = Other\n")),
        ("replace.py",format!("{method}def TicketBook():\n    return None\n")),
        ("shadow.py",format!("{method}if enabled:\n    TicketBook = Other\n")),
        ("remove.py",format!("{method}del TicketBook\n")),
        ("loop.py",format!("{method}for TicketBook in items:\n    pass\n")),
        ("decorator.py",format!("@replace\n{method}")),
        ("walrus.py",format!("{method}if (TicketBook := make()):\n    pass\n")),
        ("attr.py",format!("{method}    def configure(self,key):\n        setattr(self,key,42)\n")),
        ("wild.py",format!("{method}from plugin import *\n")),
        ("local.js","const Outer = class TicketBook { full_cost() { return 12345; } };".into()),
        ("delete.js","class TicketBook { full_cost() { return 12345; } }\ndelete TicketBook.prototype.full_cost;".into()),
        ("nested.rs","fn TicketBook() { fn full_cost() -> i32 { 12345 } }".into()),
    ] {
        let dir=project(&[(name,&src)]);
        let out=search(&dir,"TicketBook.full_cost",&[]);
        assert!(!out.contains("Implementation") && !out.contains("12345"),"{name}\n{out}");
    }
}

#[test]
fn bare_member_preserves_literal_references_and_does_not_page_into_other_owners() {
    let dir = project(&[(
        "fees.go",
        "package fees
type Wallet struct{}
func (w Wallet) Balance() int { return 54321 }
type Purse struct{}
func (p Purse) Balance() int { return 12345 }
func call(other interface{ Balance() int }) int { return other.Balance() }
",
    )]);
    let session = ["--session", "qualified"];
    let first = search(&dir, "Wallet.Balance", &session);
    assert!(
        first.contains("54321") && !first.contains("12345"),
        "{first}"
    );
    let second = search(&dir, "Wallet.Balance", &session);
    assert!(
        !second.contains("12345") && !second.contains("54321"),
        "{second}"
    );
    let dir = project(&[(
        "call.py",
        "def submit():\n    return RemoteCart.total_cost()\n",
    )]);
    let fallback = search(&dir, "RemoteCart.total_cost", &[]);
    assert!(
        fallback.contains("return RemoteCart.total_cost()") && !fallback.contains("Implementation"),
        "{fallback}"
    );
}

#[test]
fn member_lookup_tracks_module_order_and_direct_receiver_writes() {
    let dir = project(&[(
        "fees.py",
        "from defaults import *
class FareBook:
    def apply_fee(self, n):
        return n * self.cost
    def configure(self, key, opt):
        setattr(self.entries[key], opt, True)
",
    )]);
    let out = search(&dir, "FareBook.apply_fee", &[]);
    assert!(
        out.contains("Implementation") && out.contains("n * self.cost"),
        "{out}"
    );
    let dir = project(&[(
        "call.py",
        "def submit(order):\n    return RemoteCart.total_cost(order)\n",
    )]);
    let out = search(&dir, "RemoteCart.total_cost()", &[]);
    assert!(
        out.contains("return RemoteCart.total_cost(order)") && !out.contains("Implementation"),
        "{out}"
    );
}

#[test]
fn computed_object_keys_and_computed_class_members_have_different_scopes() {
    let dir = project(&[(
        "store.js",
        "class FileStore {
    settings(key, value) { return { [key]: value }; }
    flush() { return 4567; }
}
class OtherStore {
    flush() { return 7654; }
    [key]() { return 8888; }
}",
    )]);
    let result = search(&dir, "FileStore.flush", &[]);
    assert!(
        result.contains("Implementation") && result.contains("4567"),
        "{result}"
    );
    let ambiguous = search(&dir, "OtherStore.flush", &[]);
    assert!(!ambiguous.contains("Implementation"), "{ambiguous}");
}

#[test]
fn multi_symbol_search_preserves_the_default_export_and_pagination() {
    let dir = project(&[
        ("main.js", "import calculateCharge from './charge.js';\nimport { roundCents } from './round.js';\nexport const registry = [calculateCharge, roundCents];\n"),
        ("charge.js", "import { roundCents } from './round.js';\nexport default function(value) {\n    return roundCents(value * 1.21);\n}\n"),
        ("round.js", "export function roundCents(value) {\n    if (!value) return 0;\n    return Math.round(value * 100);\n}\n"),
    ]);
    let q = "calculateCharge roundCents value";
    let first = search(&dir, q, &["--session", "charges"]);
    assert!(
        first.contains("Math.round(value * 100)") && first.contains("roundCents(value * 1.21)"),
        "{first}"
    );
    assert!(!first.contains("called from"), "{first}");
    let next = search(&dir, q, &["--session", "charges"]);
    assert!(!next.contains("roundCents(value * 1.21)"), "{next}");
    let capped = search(&dir, q, &["--max-results", "1"]);
    assert!(
        capped.contains("Math.round") && !capped.contains("value * 1.21"),
        "{capped}"
    );
    std::fs::write(
        dir.path().join("other.js"),
        "import calculateCharge from './second.js';\nexport const fee = calculateCharge;\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("second.js"),
        "export default function(fee){ return fee * 1.18; }\n",
    )
    .unwrap();
    let ambiguous = search(&dir, q, &["--session", "ambiguous"]);
    assert!(
        !ambiguous.contains("value * 1.21") && !ambiguous.contains("fee * 1.18"),
        "{ambiguous}"
    );
}

#[test]
fn named_macro_requires_an_ordinary_visible_declaration() {
    for (attr, expected) in [
        ("", true),
        ("#[cfg(test)]\n", false),
        (
            "#[cfg(test)]\n// test helper\n#[allow(unused_macros)]\n",
            false,
        ),
    ] {
        let code = format!("{attr}macro_rules! apply_scale {{\n    ($i:expr) => {{ $i * 789 }}\n}}\n\npub fn scale_amount(v: i32) -> i32 {{\n    v + 17\n}}\n");
        let dir = project(&[("lib.rs", &code)]);
        let first = search(
            &dir,
            "apply_scale scale_amount scale",
            &["--session", "numbers"],
        );
        assert!(first.contains("v + 17"), "{first}");
        assert_eq!(first.contains("* 789"), expected, "{first}");
    }
}

#[test]
fn explicit_pair_keeps_unlabelled_dependencies() {
    let source = r#"pub struct Bucket {
    pub count: usize,
    pub weight: usize,
}
impl Bucket {
    pub fn try_count(self, v: usize) -> Option<Self> {
        Some(self.count_unchecked(v.checked_mul(2)?))
    }

    pub fn try_weight(self, v: usize) -> Option<Self> {
        Some(self.weight_unchecked(v.checked_mul(4)?))
    }

    fn count_unchecked(mut self, number: usize) -> Self {
        self.count = number;
        self
    }

    fn weight_unchecked(mut self, number: usize) -> Self {
        self.weight = number;
        self
    }

    fn weight_from_config(&self) -> usize {
        self.weight * 33
    }
}
"#;
    let dir = project(&[("scales.rs", source)]);
    let output = search(
        &dir,
        "try_count try_weight",
        &["-o", "outline", "--session", "bucket"],
    );
    assert!(
        output.contains("self.count = number") && output.contains("self.weight = number"),
        "{output}"
    );
}

#[test]
fn explicit_module_extensions_allow_default_imports() {
    let root = project(&[
        ("main.mjs", "import estimateTax from './charge.mjs';\nimport { roundPrice } from './round.mjs';\nexport const registry = [estimateTax, roundPrice];\n"),
        ("charge.mjs", "import { roundPrice } from './round.mjs';\nexport default function(value) {\n    return roundPrice(value * 1.09);\n}\n"),
        ("round.mjs", "export function roundPrice(value) {\n    if (!value) return 0;\n    return Math.round(value * 100);\n}\n"),
    ]);
    let output = search(
        &root,
        "estimateTax roundPrice value",
        &["--session", "modules"],
    );
    assert!(
        output.contains("value * 1.09") && output.contains("Math.round(value * 100)"),
        "{output}"
    );
}

#[test]
fn a_single_checked_local_helper_can_explain_an_early_exit() {
    let helper = format!(
        "def is_invalid(x):\n{}    return x < 0\n",
        "    x = normalize(x)\n".repeat(14)
    );
    let source = format!("{helper}\ndef select_price(x):\n    prepare(x)\n    base = price(x)\n    if is_invalid(x):\n        return 0\n    return base\n");
    let dir = project(&[("pricing.py", &source)]);
    let page = search(&dir, "select_price", &[]);
    assert!(page.contains("return x < 0"), "{page}");
    let page = search(&dir, "select_price", &["--max-results", "1"]);
    assert!(!page.contains("return x < 0"), "{page}");
    let discarded = source.replace("if is_invalid(x):", "is_invalid(x)\n    if x == 0:");
    let dir = project(&[("pricing.py", &discarded)]);
    let page = search(&dir, "select_price", &[]);
    assert!(!page.contains("return x < 0"), "{page}");
}

#[test]
fn exact_name_session_offers_bounded_uses_without_claiming_dispatch() {
    let src = "def choose_price(x):\n    return x * 2\n\ndef describe():\n    return 'choose_price(too)'\n\ndef settle(x):\n    due = choose_price(x)\n    return send(due)\n";
    let dir = project(&[("pricing.py", src)]);
    let page = search(&dir, "choose_price", &["--session", "offers"]);
    assert!(
        page.contains("pricing.py:7-9")
            && page.contains("settle")
            && page.contains("same-name use"),
        "{page}"
    );
    assert!(
        !page.contains("describe") && !page.contains("send(due)"),
        "{page}"
    );
    let page = search(
        &dir,
        "choose_price",
        &["--session", "limited", "--max-results", "1"],
    );
    assert!(!page.contains("same-name use"), "{page}");
}

#[test]
fn exact_name_reads_skip_shadowed_and_unrelated_member_calls() {
    let src = "def choose_price(x):\n    return x * 2\n\ndef shadow(choose_price, x):\n    return choose_price(x)\n\ndef other(x):\n    return x.choose_price()\n\ndef apply(x):\n    return choose_price(x)\n";
    let dir = project(&[("pricing.py", src)]);
    let page = search(&dir, "choose_price", &["--session", "choices"]);
    assert!(
        page.contains("apply") && page.matches("same-name use").count() == 1,
        "{page}"
    );
}

#[test]
fn checked_helpers_never_introduce_excluded_tests() {
    let src = format!("fn is_invalid(x: i32) -> bool {{\n    #[cfg(test)]\n    fn hidden_test() {{ secret(); }}\n{}    x < 0\n}}\nfn select_price(x: i32) -> i32 {{\n    prepare(x);\n    let base = price(x);\n    if is_invalid(x) {{ return 0; }}\n    base\n}}\n", "    audit(x);\n".repeat(14));
    let dir = project(&[("pricing.rs", &src)]);
    let page = search(&dir, "select_price", &[]);
    assert!(
        page.contains("if is_invalid") && !page.contains("hidden_test"),
        "{page}"
    );
}

#[test]
fn markdown_examples_keep_the_behavior_question() {
    let src = "def pick_capacity(size, ceiling):\n    if size > ceiling:\n        return ceiling\n    return size\n";
    let dir = project(&[("quota.py", src)]);
    for query in [
        "pick_capacity How is size compared with `ceiling` and when is the size returned?",
        "How does pick_capacity compare `size` to `ceiling` and return the result?",
    ] {
        let page = search(&dir, query, &[]);
        assert!(
            page.contains("Implementation") && page.contains("return ceiling"),
            "{page}"
        );
        let literal = search(&dir, query, &["--exact"]);
        assert!(!literal.contains("Implementation"), "{literal}");
    }
}

#[test]
fn code_spans_do_not_override_scope_or_explicit_syntax() {
    let dir = project(&[("quota.py", "def pick_capacity(size):\n    return size\n")]);
    for q in [
        "How does `pick_capacity` compare `size` to `ceiling` ext:go?",
        "How does `pick_capacity` compare `size` AND `ceiling`?",
        "Where is `pick_capacity` used with `size`?",
        "How does `pick_capacity` compare `size` to `./quota.py`?",
        "How does `pick_capacity` compare `size` to `ceiling?",
        "How does `pick_capacity` compare size to ceiling?",
    ] {
        let page = search(&dir, q, &[]);
        assert!(!page.contains("Implementation"), "{q}: {page}");
    }
}

#[test]
fn markdown_subject_outranks_example_words() {
    let dir = project(&[
        ("api.py", "def pick_capacity(size, ceiling):\n    return min(size, ceiling)\n"),
        ("decoy.py", "def compare_size_to_ceiling(size, ceiling):\n    if size > ceiling:\n        return ceiling\n    return size\n"),
    ]);
    for q in [
        "How does `pick_capacity` compare `size` to `ceiling`?",
        "How does pick_capacity compare `size` to `ceiling`?",
    ] {
        let page = search(&dir, q, &["--max-results", "1"]);
        assert!(
            page.contains("api.py") && !page.contains("decoy.py"),
            "{q}: {page}"
        );
    }
    for q in [
        "How does `missing_api` compare `size` to `ceiling`?",
        "How does `.` compare size with `..`?",
        "How does `size` compare size with `size`?",
    ] {
        let page = search(&dir, q, &[]);
        assert!(!page.contains("Implementation"), "{q}: {page}");
    }
}

#[test]
fn markdown_usage_questions_preserve_callers() {
    let dir = project(&[
        (
            "api.py",
            "def pick_capacity(size, ceiling):\n    return min(size, ceiling)\n",
        ),
        (
            "client.py",
            "def settle(size):\n    return pick_capacity(size, 50)\n",
        ),
        (
            "other.py",
            "def charge(size):\n    return pick_capacity(size, 60)\n",
        ),
    ]);
    for q in [
        "Which methods call `pick_capacity` with `size`?",
        "Which functions invoke `pick_capacity` with `size`?",
        "Which routines use `pick_capacity` with `size`?",
        "Where and how is `pick_capacity` used with `size`?",
    ] {
        let page = search(&dir, q, &[]);
        assert!(
            page.contains("client.py") && page.contains("other.py"),
            "{q}: {page}"
        );
    }
}

#[test]
fn optional_calls_exclude_values_and_shadowed_parameters() {
    for (args, expr, expected) in [
        ("miles", "computeTax(miles)", true),
        ("miles", "receipt.computeTax(miles)", true),
        ("computeTax, miles", "computeTax(miles)", false),
        ("miles", "receipt.computeTax", false),
        ("miles", "computeTax.process(miles)", false),
    ] {
        let text = format!("def computeTax(miles):\n    return miles + 5\n\ndef invoice({args}):\n    amount = {expr}\n{}    return amount\n", "    amount += 1\n".repeat(75));
        let dir = project(&[("bill.py", &text)]);
        let page = search(&dir, "How does computeTax work?", &["--session", "invoice"]);
        assert!(
            page.contains("invoice") && page.contains("same-name use") == expected,
            "{expr}: {page}"
        );
    }
}

#[test]
fn rust_generic_values_are_not_call_sites() {
    for (expr, expected) in [
        ("T::computeTax::<i32>", false),
        ("T::computeTax::<i32>(miles)", true),
        ("quote!(receipt.computeTax(miles))", true),
    ] {
        let text = format!("fn computeTax(miles: i32) -> i32 {{\n    miles + 5\n}}\n\nfn invoice(miles: i32) -> i32 {{\n    let mut amount = {expr};\n{}    amount\n}}\n", "    amount += 1;\n".repeat(75));
        let dir = project(&[("bill.rs", &text)]);
        let page = search(&dir, "How does computeTax work?", &["--session", "generic"]);
        assert!(
            page.contains("invoice") && page.contains("same-name use") == expected,
            "{expr}: {page}"
        );
    }
}

#[test]
fn qualified_lists_page_the_requested_pairs_without_namesakes() {
    let dir = project(&[
        ("left.rs", "struct Left<T>(T);\nimpl<T> Left<T> {\n pub fn read(&self) -> u32 { 12345 }\n pub fn send(&self) -> u32 { 77777 }\n}\n"),
        ("right.rs", "struct Right;\nimpl Right {\n pub fn read(&self) -> u32 { 43210 }\n pub fn send(&self) -> u32 { 88888 }\n}\n"),
        ("helpers.rs","fn decode_blob() -> i32 { 65432 }\n"),
        ("other.rs","struct Other;\nimpl Other { fn read(&self) -> u32 { 99999 } }\n"),
    ]);
    let flags = [
        "--max-results",
        "1",
        "--session",
        "pairs",
        "--format",
        "outline",
    ];
    let query = "decode_blob Left::read Right::read";
    for expected in ["65432", "12345", "43210"] {
        let view = search(&dir, query, &flags);
        for value in ["65432", "12345", "43210", "99999", "77777", "88888"] {
            assert_eq!(view.contains(value), value == expected, "{view}");
        }
    }
    let empty = search(&dir, query, &flags);
    assert!(
        !empty.contains("File:") && empty.contains("All results retrieved"),
        "{empty}"
    );
    let swapped = search(&dir, "Left::send Right::read", &["-o", "json"]);
    assert_eq!(json_results(&swapped).len(), 2, "{swapped}");
    assert!(
        swapped.contains("77777") && swapped.contains("43210"),
        "{swapped}"
    );
    assert!(
        !swapped.contains("12345") && !swapped.contains("88888"),
        "{swapped}"
    );
}

#[test]
fn qualified_lists_report_unresolved_owners_without_claiming_ambiguous_declarations() {
    let dir=project(&[
        ("a.py","class Request:\n    def fill(self):\n        return 'keep-this'\nclass Alias:\n    def fill(self):\n        return 'ambiguous-one'\n"),
        ("b.py","class Alias:\n    def fill(self):\n        return 'ambiguous-two'\n"),
        ("c.py","class Other:\n    def fill(self):\n        return 'wrong-method'\n"),
    ]);
    let query = "Alias.fill Request.fill Missing.fill";
    for format in ["outline", "outline-xml"] {
        let out = search(&dir, query, &["--format", format]);
        assert!(out.contains("keep-this"), "{out}");
        assert!(
            !out.contains("ambiguous-") && !out.contains("wrong-method"),
            "{out}"
        );
        if format == "outline" {
            assert!(
                out.contains("Unresolved: Alias.fill, Missing.fill"),
                "{out}"
            );
        } else {
            assert!(
                out.contains("<unresolved>Alias.fill</unresolved>")
                    && out.contains("<unresolved>Missing.fill</unresolved>"),
                "{out}"
            );
        }
    }
}

#[test]
fn common_method_hits_do_not_exhaust_the_owner_shortlist() {
    let dir=project(&[
        ("types.go","package app\ntype Queue struct{}\nfunc (q Queue) Open() int { return 8392 }\ntype Box struct{}\nfunc (b Box) Open() int { return 1293 }\n"),
    ]);
    for i in 0..210 {
        std::fs::write(
            dir.path().join(format!("external{i}.go")),
            format!("package app\nfunc read{i}() {{ service.Open() }}\n"),
        )
        .unwrap();
    }
    let view = search(&dir, "Queue.Open Box.Open", &["--format", "outline"]);
    assert!(view.contains("8392") && view.contains("1293"), "{view}");
    assert!(!view.contains("service.Open"), "{view}");
}

#[test]
fn qualified_and_bare_names_keep_both_distinct_declarations() {
    let dir = project(&[("models.py","def read():\n    return 'outer-value'\nclass Header:\n    def read(self):\n        return 'header-value'\nclass Frame:\n    def read(self):\n        return 'frame-value'\n")]);
    for query in ["read Header.read", "Header.read read"] {
        let out = search(&dir, query, &["--format", "json"]);
        assert!(
            out.contains("outer-value") && out.contains("header-value"),
            "{out}"
        );
        assert!(
            !out.contains("frame-value") && !out.contains("unresolved"),
            "{out}"
        );
    }
    let partial = search(&dir, "read Missing.read", &["--format", "json"]);
    let json: Value = serde_json::from_str(&partial).unwrap();
    assert_eq!(
        json["unresolved"],
        serde_json::json!(["Missing.read"]),
        "{partial}"
    );
    assert_eq!(json["results"].as_array().unwrap().len(), 1);
    assert!(partial.contains("outer-value"));
}

#[test]
fn a_broad_operand_cannot_erase_a_resolved_qualified_target() {
    let dir = project(&[(
        "unique.py",
        "class Label:\n    def freeze(self):\n        return 'unique-label'\n",
    )]);
    for i in 0..205 {
        std::fs::write(
            dir.path().join(format!("external{i}.py")),
            format!("def decode():\n    return {i}\n"),
        )
        .unwrap();
    }
    let view = search(&dir, "decode Label.freeze", &["-o", "outline"]);
    assert!(
        view.contains("unique-label") && view.contains("Unresolved: decode."),
        "{view}"
    );
    assert!(!view.contains("def decode"), "{view}");
}

#[test]
fn prepared_support_marks_skipped_edges_and_identifies_local_delegate() {
    let dir = project(&[(
        "colors.js",
        r#"function choose(value, defaultColor) {
  return value || defaultColor
}

const DEFAULT_INK = 'blue'
const INK_VALUE = '#ff0000'

module.exports.chooseInk = text =>
  choose(text, INK_VALUE || DEFAULT_INK)
module.exports.DEFAULT_INK = DEFAULT_INK

const DEFAULT_PAPER = 'white'
const PAPER_VALUE = '#ffffff'

module.exports.choosePaper = text =>
  choose(text, PAPER_VALUE || DEFAULT_PAPER)
module.exports.DEFAULT_PAPER = DEFAULT_PAPER
"#,
    )]);
    let output = search(
        &dir,
        "choosePaper chooseInk",
        &["--session", "colors", "--format", "outline"],
    );
    assert!(
        output.contains("Supporting context · called from line 16"),
        "{output}"
    );
    assert!(
        output.contains("6 const INK_VALUE = '#ff0000'\n...\n   8 module.exports.chooseInk"),
        "{output}"
    );
    assert!(
        output.contains("5 const DEFAULT_INK = 'blue'\n   6 const INK_VALUE"),
        "{output}"
    );
}

#[test]
fn sparse_switch_outlines_keep_each_visible_value_with_its_case() {
    for query in ["route_cost", "Route", "convert"] {
        let mut source =
            format!("package routing\nfunc {query}(k int) int {{\n    switch (k) {{\n");
        for n in 1..=48 {
            source.push_str(&format!("    case {n}:\n        return {};\n", 1000 + n));
        }
        source.push_str("    default:\n        return 0;\n    }\n}\n");
        let dir = project(&[("route.go", &source)]);
        let output = search(&dir, query, &["--session", "routes", "--format", "outline"]);
        let mut seen = 0;
        for n in 1..=48 {
            if output.contains(&format!("return {};", 1000 + n)) {
                seen += 1;
                assert!(output.contains(&format!("case {n}:")), "{output}");
            }
        }
        assert!((1..48).contains(&seen), "{output}");
    }
}

#[test]
fn caller_questions_keep_the_call_and_its_local_context() {
    let dir = project(&[
        ("emit.py", "def emit(text):\n    if text:\n        key = text.strip()\n        value = read_utf8(key)\n        return value.upper()\n    return None\n\ndef elsewhere():\n    return 'unrelated'\n"),
        ("decoy.py", "def check(key): return read_utf8_buffer(key)\n"),
        ("lib.py", "def read_utf8(key): return key\n"),
    ]);
    for query in [
        "Who calls read_utf8 and why?",
        "Where is read_utf8 called, and how?",
        "Which function uses read_utf8()",
        "What calls read_utf8 and When?",
    ] {
        let out = search(&dir, query, &[]);
        assert!(
            out.contains("def emit(")
                && out.contains("read_utf8(key)")
                && out.contains("return value.upper()"),
            "{out}"
        );
        assert!(
            !out.contains("decoy.py") && !out.contains("unrelated"),
            "{out}"
        );
    }
    let question = "Who calls read_utf8 and why?";
    for flag in ["--files-only", "--dry-run"] {
        let out = search(&dir, question, &[flag]);
        assert!(
            out.contains("emit.py") && !out.contains("decoy.py"),
            "{out}"
        );
    }
    let exact = search(&dir, question, &["--exact"]);
    assert!(!exact.contains("emit.py"), "{exact}");
    let small = search(&dir, question, &["--max-tokens", "18"]);
    let count: usize = small
        .lines()
        .find_map(|s| s.strip_prefix("Total tokens returned: "))
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        count <= 18 && small.contains("value = read_utf8(key)"),
        "{small}"
    );
}

#[test]
fn caller_lookup_preserves_question_sessions_and_large_function_compaction() {
    let source=format!("function run(input) {{\n{}    const value = normalizeText(input);\n    return value.trim();\n}}\n",
        (0..100).map(|i|format!("    work({i});\n")).collect::<String>());
    let dir = project(&[("run.js", &source)]);
    let query = "Which method calls normalizeText and why?";
    let args = ["--session", "usage"];
    let out = search(&dir, query, &args);
    assert!(
        out.contains("normalizeText(input)")
            && out.contains("value.trim()")
            && !out.contains("work(57)"),
        "{out}"
    );
    let second = search(&dir, query, &args);
    assert!(!second.contains("normalizeText(input)"), "{second}");
    let other = search(&dir, "Where is normalizeText called?", &args);
    assert!(other.contains("normalizeText(input)"), "{other}");
}

#[test]
fn caller_questions_rank_the_original_qualifiers_before_limits() {
    let dir = project(&[
        ("aa.py", "def read_utf8(key): return key\n"),
        (
            "zz.py",
            "def reader(key):\n    value = read_utf8(key)\n    return value.strip()\n",
        ),
    ]);
    let query = "Who calls read_utf8 in a reader?";
    let out = search(&dir, query, &["--max-results", "1"]);
    assert!(
        out.contains("value = read_utf8(key)") && !out.contains("def read_utf8("),
        "{out}"
    );
    let full = search(&dir, query, &[]);
    assert!(full.contains("return value.strip()"), "{full}");
}

#[test]
fn actual_calls_outrank_strings_and_references_before_json_limit() {
    let dir = project(&[
        ("a.py", "def first(): return 'read_utf8()'\n"),
        ("b.py", "def second(): return visit(read_utf8)\n"),
        ("c.py", "def third(): return reader.read_utf8(text)\n"),
    ]);
    let out = search(
        &dir,
        "Who calls read_utf8?",
        &["--max-results", "1", "-o", "json"],
    );
    let results = json_results(&out);
    assert_eq!(results.len(), 1, "{out}");
    assert!(
        results[0]["code"]
            .as_str()
            .unwrap()
            .contains("reader.read_utf8(text)"),
        "{out}"
    );
}

#[test]
fn caller_qualifiers_distinguish_identical_statements_in_different_functions() {
    let dir = project(&[
        (
            "a.py",
            "def writer(key):\n    value = read_utf8(key)\n    return value.lower()\n",
        ),
        (
            "z.py",
            "def reader(key):\n    value = read_utf8(key)\n    return value.upper()\n",
        ),
    ]);
    for (owner, path) in [("reader", "z.py"), ("writer", "a.py")] {
        let q = format!("Who calls read_utf8 in a {owner}?");
        let out = search(&dir, &q, &["--max-results", "1", "-o", "json"]);
        assert!(
            json_results(&out)[0]["file"]
                .as_str()
                .unwrap()
                .ends_with(path),
            "{out}"
        );
    }
}

#[test]
fn two_callers_fit_before_a_declaration_at_a_two_result_limit() {
    let dir = project(&[
        ("a.py", "def read_utf8(key): return key\n"),
        (
            "b.py",
            "def emit(text):\n    value = read_utf8(text)\n    return value.upper()\n",
        ),
        (
            "c.py",
            "def scan(text):\n    value = read_utf8(text)\n    return value.lower()\n",
        ),
    ]);
    let query = "What Calls read_utf8?";
    let out = search(&dir, query, &["--max-results", "2", "-o", "json"]);
    let results = json_results(&out);
    assert_eq!(results.len(), 2, "{out}");
    assert!(
        results
            .iter()
            .all(|r| r["code"].as_str().unwrap().contains("read_utf8(text)")),
        "{out}"
    );
    let outline = search(&dir, query, &["--max-results", "2"]);
    assert!(
        outline.contains("value.upper()") && outline.contains("value.lower()"),
        "{outline}"
    );
}

#[test]
fn caller_noun_phrases_rank_calls_before_declarations() {
    let dir = project(&[
        ("a.py", "def fetch_packets(): return 1\n"),
        ("b.py", "def receiver(): return fetch_packets()\n"),
    ]);
    for query in [
        "Where are calls to fetch_packets?",
        "Where are the callers of fetch_packets?",
        "Where are usages of fetch_packets?",
        "Where are references to fetch_packets?",
    ] {
        let out = search(&dir, query, &["--max-results", "1"]);
        assert!(
            out.contains("return fetch_packets()") && !out.contains("def fetch_packets("),
            "{query}\n{out}"
        );
    }
}

#[test]
fn caller_outline_links_conditional_arguments_and_distant_result_uses() {
    let gap = "    tick()\n".repeat(7);
    let source = format!(
        "def execute(source, use_backup):
    if use_backup:
        source = backup_source()
{gap}    before_call()
    data, error = fetch_packets(source)
    after_call()
{gap}    if error:
        return report_failure(error)
    dispatch(data)
{gap}    return True
"
    );
    let dir = project(&[("caller.py", &source)]);
    let question = "Who calls fetch_packets?";
    for format in ["outline", "outline-xml"] {
        let out = search(&dir, question, &["--format", format]);
        for expected in [
            "if use_backup:",
            "source = backup_source()",
            "data, error = fetch_packets(source)",
            "if error:",
            "return report_failure(error)",
            "dispatch(data)",
        ] {
            assert!(out.contains(expected), "{expected} absent from {out}");
        }
        assert!(out.contains("..."), "{out}");
    }

    // A rejected expansion should leave the original nearby lines intact.
    for flags in [["--max-tokens", "70"], ["--max-bytes", "245"]] {
        let out = search(&dir, question, &flags);
        assert!(
            out.contains("before_call()")
                && out.contains("fetch_packets(source)")
                && out.contains("after_call()"),
            "{out}"
        );
    }
}

#[test]
fn caller_outline_keeps_guarded_context_together_at_the_line_limit() {
    let gap = "    tick()\n".repeat(7);
    let work = "        tick()\n".repeat(7);
    let source = format!(
        "def execute(source, use_backup):
    if use_backup:
        source = backup_source()
{gap}{gap}{gap}    data = fetch_packets(source)
{gap}    if data:
{work}        return dispatch(data)
{gap}    return None
"
    );
    let out = search(
        &project(&[("caller.py", &source)]),
        "Who calls fetch_packets?",
        &[],
    );
    assert!(out.contains("data = fetch_packets(source)"), "{out}");
    assert_eq!(
        out.contains("if use_backup:"),
        out.contains("source = backup_source()"),
        "{out}"
    );
    assert_eq!(
        out.contains("if data:"),
        out.contains("return dispatch(data)"),
        "{out}"
    );
}

#[test]
fn caller_outline_stops_at_tuple_reassignment() {
    let gap = "    tick()\n".repeat(7);
    for assignment in [
        "    data, error = fetch_replacement()",
        "    if choose_backup:
        data, error = cached()
    else:
        data, error = fresh()",
    ] {
        let source = format!(
            "def execute(source, choose_backup):
{gap}    data, error = fetch_packets(source)
{gap}{assignment}
{gap}    if error:
        report_replacement_failure()
    use_replacement(data)
{gap}    return True
"
        );
        let out = search(
            &project(&[("caller.py", &source)]),
            "Who calls fetch_packets?",
            &[],
        );
        assert!(out.contains("data, error = fetch_packets(source)"), "{out}");
        assert!(
            !out.contains("report_replacement_failure()") && !out.contains("use_replacement(data)"),
            "{assignment}\n{out}"
        );
    }
}

#[test]
fn caller_outline_does_not_follow_a_shadowed_local_out_of_its_block() {
    let gap = "    tick();\n".repeat(7);
    for (declaration, reaches_outer) in [("", true), ("        let data = null;\n", false)] {
        let source = format!(
            "function execute(source) {{
    let data = untouchedValue();
    if (source) {{
{declaration}        data = fetchPackets(source);
    }}
{gap}    useOuter(data);
{gap}    return true;
}}
"
        );
        let out = search(
            &project(&[("caller.js", &source)]),
            "Who calls fetchPackets?",
            &[],
        );
        assert!(out.contains("data = fetchPackets(source)"), "{out}");
        assert_eq!(out.contains("useOuter(data)"), reaches_outer, "{out}");
    }
}

#[test]
fn caller_outline_uses_only_the_matching_initializer() {
    let gap = "    tick();\n".repeat(7);
    let js = format!(
        "function execute(source) {{
{gap}    const decoy = old(), data = fetchPackets(source);
{gap}    report(decoy);
    deliver(data);
{gap}    return true;
}}
"
    );
    let out = search(
        &project(&[("caller.js", &js)]),
        "Who calls fetchPackets?",
        &[],
    );
    assert!(
        out.contains("deliver(data)") && !out.contains("report(decoy)"),
        "{out}"
    );

    let gap = "    tick()\n".repeat(7);
    let py = format!(
        "def execute(source):
{gap}    data, decoy = fetch_packets(source), old()
{gap}    report(decoy)
{gap}    return True
"
    );
    let out = search(
        &project(&[("caller.py", &py)]),
        "Who calls fetch_packets?",
        &[],
    );
    assert!(
        out.contains("fetch_packets(source)") && !out.contains("report(decoy)"),
        "{out}"
    );
}

#[test]
fn caller_followup_keeps_the_later_decision_within_its_owner() {
    let gap = "    poll()\n".repeat(7);
    let source = format!(
        "def download(source):
{gap}    packet = read_packet(source)
{gap}    if cancelled():
        release_resources()
        return None
{gap}{gap}    return packet

def unrelated():
    avoid_this_body()
"
    );
    let dir = project(&[("worker.py", &source)]);
    let question = "Which routine calls read_packet, and how does it handle cancellation?";
    let out = search(&dir, question, &[]);
    assert!(
        out.contains("packet = read_packet(source)")
            && out.contains("if cancelled():")
            && out.contains("release_resources()")
            && !out.contains("avoid_this_body()"),
        "{out}"
    );
    let small = search(&dir, question, &["--max-tokens", "90"]);
    assert!(
        small.contains("packet = read_packet(source)") && !small.contains("avoid_this_body()"),
        "{small}"
    );
}

#[test]
fn caller_outline_distinguishes_block_targets_from_input_values() {
    let gap = "    poll()\n".repeat(7);
    for (statement, survives) in [
        ("for packet in backups:\n        log(packet)", false),
        ("for key, packet in pairs:\n        log(key)", false),
        ("with open_backup() as packet:\n        log(packet)", false),
        (
            "try:\n        work()\n    except Exception as packet:\n        log(packet)",
            false,
        ),
        ("[packet, other] = backups", false),
        ("if (packet := fallback):\n        log(packet)", false),
        (
            "match fallback:\n        case packet:\n            log(packet)",
            false,
        ),
        ("class packet:\n        pass", false),
        ("del packet[0]", true),
        ("del lookup[packet]", true),
        ("for other in source:\n        packet = other", false),
        ("for other in packet:\n        log(other)", true),
        ("with display(packet) as stream:\n        log(stream)", true),
    ] {
        let source = format!(
            "def download(source):
{gap}    packet = fetch_packets(source)
{gap}    {statement}
{gap}    deliver(packet)
{gap}    return True
"
        );
        let out = search(
            &project(&[("worker.py", &source)]),
            "Who calls fetch_packets?",
            &[],
        );
        assert!(out.contains("packet = fetch_packets(source)"), "{out}");
        assert_eq!(
            out.contains("deliver(packet)"),
            survives,
            "{statement}\n{out}"
        );
    }
}

#[test]
fn caller_outline_distinguishes_scoped_loop_names_and_outer_writes() {
    let gap = "    poll();\n".repeat(7);
    for (body, survives) in [
        ("for packet in replacements { log(packet); }", true),
        ("for value in replacements { packet = value; }", false),
    ] {
        let source = format!(
            "fn download(source: Source) {{
{gap}    let mut packet = fetch_packets(source);
{gap}    {body}
{gap}    deliver(packet);
{gap}    done();
}}
"
        );
        let out = search(
            &project(&[("worker.rs", &source)]),
            "Who calls fetch_packets?",
            &[],
        );
        assert!(out.contains("fetch_packets(source)"), "{out}");
        assert_eq!(out.contains("deliver(packet)"), survives, "{body}\n{out}");
    }
}

#[test]
fn caller_context_ranks_the_call_and_keeps_the_followup() {
    let gap = "    poll()\n".repeat(9);
    let source = format!(
        "def download(conn):\n{gap}    packet = read_packet(conn)\n{gap}    if not packet:\n        return retry()\n{gap}    return packet\n"
    );
    let dir = project(&[
        ("a.py", "def read_packet(conn):\n    return conn.read()\n"),
        ("worker.py", &source),
    ]);
    for q in [
        "Who calls read_packet? What happens if the result is empty?",
        "During server startup, which reader calls read_packet? Does it retry?",
    ] {
        let out = search(&dir, q, &["--max-results", "1"]);
        assert!(out.contains("packet = read_packet(conn)"), "{out}");
        assert!(out.contains("return retry()"), "{out}");
        assert!(!out.contains("def read_packet("), "{out}");
    }
}

#[test]
fn explicit_caller_ranks_simple_targets_and_scopes_pages_by_qualifier() {
    let dir = project(&[
        ("a.py", "def writer(data):\n    return send(data)\n"),
        ("b.py", "def retry_request(data):\n    return send(data)\n"),
        ("c.py", "def send(data): return data\n"),
    ]);
    let flags = ["--session", "calls", "--max-results", "1", "-o", "json"];
    let page = |query| {
        let text = search(&dir, query, &flags);
        let results = json_results(&text);
        assert_eq!(results.len(), 1, "{text}");
        results[0]["file"].as_str().unwrap().to_owned()
    };
    assert!(page("caller:send retryRequest").ends_with("b.py"));
    assert!(page("caller:send retryRequest").ends_with("a.py"));
    assert!(page("caller:send writer").ends_with("a.py"));
    assert!(page("send").ends_with("c.py"));
}

#[test]
fn explicit_caller_preserves_compaction_and_literal_escape() {
    let source=format!("function run(input) {{\n{}    const value = normalizeText(input);\n    return value.trim();\n}}\n",
        (0..100).map(|i|format!("    work({i});\n")).collect::<String>());
    let dir = project(&[
        ("run.js", &source),
        ("note.js", "// caller:normalizeText\n"),
    ]);
    let out = search(&dir, "caller:normalizeText run", &[]);
    assert!(
        out.contains("normalizeText(input)")
            && out.contains("return value.trim()")
            && !out.contains("work(30)"),
        "{out}"
    );
    let exact = search(&dir, "caller:normalizeText", &["--exact", "-o", "json"]);
    assert!(
        exact.contains("note.js") && !exact.contains("normalizeText(input)"),
        "{exact}"
    );
}

#[test]
fn qualified_caller_can_reach_beyond_the_early_batch_without_changing_scope() {
    let dir = project(&[
        (
            "zzz.py",
            "def retry_delivery(data):\n    return send(data)\n",
        ),
        (
            "zzz_ignored.py",
            "def retry_delivery(data):\n    return send(data) # excluded\n",
        ),
        (".ignore", "zzz_ignored.py\n"),
    ]);
    for i in 0..30 {
        std::fs::write(
            dir.path().join(format!("item{i}.py")),
            "def ordinary(data):\n    return send(data)\n",
        )
        .unwrap();
    }
    let flags = ["--session", "deep", "--max-results", "1", "-o", "json"];
    let first = search(&dir, "caller:send retryDelivery", &flags);
    assert!(
        json_results(&first)[0]["file"]
            .as_str()
            .unwrap()
            .ends_with("zzz.py"),
        "{first}"
    );
    let second = search(&dir, "caller:send retryDelivery", &flags);
    assert!(
        json_results(&second)[0]["file"]
            .as_str()
            .unwrap()
            .contains("item"),
        "{second}"
    );
    for q in ["caller:send", "caller:send nonexistent"] {
        let plain = search(&dir, q, &flags);
        assert!(
            json_results(&plain)[0]["file"]
                .as_str()
                .unwrap()
                .contains("item"),
            "{plain}"
        );
    }
}

#[test]
fn qualified_caller_preserves_a_late_outcome_across_pages() {
    // The qualifier appears only after the call. Compacting an alternative
    // based on its signature and call alone can discard the only answer.
    let dir = project(&[]);
    for i in 0..32 {
        let action = if i == 9 { "abort_cleanup" } else { "fail" };
        let source = format!(
            "def relay{i}(packet):
    if not ready(packet):
        return False
    ticket = submit(packet)
    if not ticket:
        {action}(packet)
    return finalized(ticket)
"
        );
        std::fs::write(dir.path().join(format!("a{i:02}.py")), source).unwrap();
    }
    for format in ["outline", "outline-xml"] {
        for budget in ["2000", "5000"] {
            let session = format!("late-{format}-{budget}");
            let page = || {
                search(
                    &dir,
                    "caller:submit abort cleanup",
                    &["--max-tokens", budget, "--session", &session, "-o", format],
                )
            };
            let first = page();
            let second = page();
            let pages = format!("{first}\n{second}");
            assert_eq!(pages.matches("abort_cleanup(packet)").count(), 1, "{pages}");
            for i in 0..32 {
                let caller = format!("def relay{i}(");
                assert_eq!(pages.matches(&caller).count(), 1, "{caller}\n{pages}");
            }
        }
    }
}

#[test]
fn module_fallback_is_searchable_without_a_bare_caller_edge() {
    let dir = project(&[
        ("read.js", "export default enabled && function readChunk(value) {\n    if (!value.length) return -1;\n    return value.byteLength;\n};\n"),
        ("caller.js", "function runner(value) { return readChunk(value); }\n"),
    ]);
    let result = search(&dir, "How does readChunk handle empty input?", &[]);
    assert!(result.contains("Implementation"), "{result}");
    assert!(
        result.contains("export default enabled && function readChunk"),
        "{result}"
    );
    assert!(result.contains("return -1"), "{result}");
    assert!(!result.contains("runner("), "{result}");
    let references = search(&dir, "caller:readChunk", &[]);
    assert!(references.contains("runner("), "{references}");
}

#[test]
fn example_call_arguments_do_not_hide_the_implementation() {
    let dir = project(&[
        (
            "units.py",
            "def scale_units(amount, factor):\n    return amount * factor\n",
        ),
        (
            "other.py",
            "# scale units for a quoted input and a negative factor\n",
        ),
    ]);
    for query in [
        r#"How does scale_units("12", -0.25) handle a negative factor?"#,
        "What does scale_units(0xff, 1.2e-4) produce for a small factor?",
    ] {
        let reply = search(&dir, query, &[]);
        assert!(
            reply.contains("Implementation") && reply.contains("amount * factor"),
            "{reply}"
        );
        let exact = search(&dir, query, &["--exact"]);
        assert!(!exact.contains("Implementation"), "{exact}");
    }
    for query in [
        r#"Where is scale_units("12", 5) called from?"#,
        r#"How does scale_units("12", 5) handle -1.25 elsewhere?"#,
        r#"How does scale_units("12", 5) OR another routine round?"#,
        r#"How does scale_units("12", 5) work in lang:go?"#,
        r#"Why does scale_units("12", 5) yield "this phrase"?"#,
        r#"Why does scale_units("12", 5 fail for a string?"#,
    ] {
        let reply = search(&dir, query, &["-o", "json"]);
        assert!(
            !reply.contains("\"context_role\": \"primary\""),
            "{query}\n{reply}"
        );
    }
}

#[test]
fn quoted_compound_lookup_keeps_exact_use_context() {
    let dir = project(&[("schema.py", "def decodeBatch(values):\n    return tuple(values)\n\ndef load(source):\n    values = source.read()\n    return decodeBatch(values)\n")]);
    let query = r#""decodeBatch""#;
    let page = search(
        &dir,
        query,
        &[
            "--session",
            "quoted",
            "--max-results",
            "3",
            "--max-tokens",
            "3000",
        ],
    );
    assert!(page.contains("return tuple(values)"), "{page}");
    assert!(
        page.contains("values = source.read()") && page.contains("return decodeBatch(values)"),
        "{page}"
    );
    assert!(!page.contains("same-name use"), "{page}");
    let plain = search(
        &dir,
        "decodeBatch",
        &[
            "--session",
            "plain",
            "--max-results",
            "3",
            "--max-tokens",
            "3000",
        ],
    );
    assert!(
        plain.contains("same-name use") && !plain.contains("source.read()"),
        "{plain}"
    );
    let limited = search(&dir, query, &["--session", "one", "--max-results", "1"]);
    assert!(
        !limited.contains("same-name use") && !limited.contains("source.read()"),
        "{limited}"
    );
}
