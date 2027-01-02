//! Run the default lexical fallback when neither identifier has a definition.
use std::process::Command;
use tempfile::TempDir;

fn fixture(first: &str) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (file, src) in [
        ("incoming.py", first),
        ("outgoing.py", "data.write_as()\n"),
        ("alias.py", "data.ReadAs()\n"),
        (
            "caller.py",
            "def worker():\n    return f(data.read_as(),data.write_as())\n",
        ),
        ("weak.py", "def read(data):\n    return data.values\n"),
    ] {
        std::fs::write(dir.path().join(file), src).unwrap();
    }
    dir
}

fn search(dir: &TempDir, query: &str, flags: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .env_remove("PROBE_SESSION_ID")
        .env("HOME", dir.path())
        .current_dir(dir.path())
        .args(["search", query, "."])
        .args(flags)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn whole_names_preserve_callers_and_case_variants_on_the_first_page() {
    let dir = fixture("data.read_as()\n");
    for query in ["read_as write_as", "write_as read_as"] {
        let first = search(&dir, query, &["--session", "calls"]);
        for file in ["incoming.py", "outgoing.py", "alias.py", "caller.py"] {
            assert!(first.contains(file), "{first}");
        }
        assert!(!first.contains("weak.py"), "{first}");
        let second = search(&dir, query, &["--session", "calls"]);
        assert!(
            second.contains("weak.py") && !second.contains("caller.py"),
            "{second}"
        );
    }
}

#[test]
fn no_pruning_for_context_words_missing_identifiers_or_explicit_lexical_mode() {
    let dir = fixture("data.read_as()\n");
    for query in ["read_as write", "read_as write_to"] {
        let page = search(&dir, query, &[]);
        assert!(page.contains("weak.py"), "{page}");
    }
    let explicit = search(&dir, "read_as write_as", &["--reranker", "lexical"]);
    assert!(explicit.contains("weak.py"), "{explicit}");
    let dir = fixture("data.fake_read_as()\n");
    std::fs::remove_file(dir.path().join("caller.py")).unwrap();
    let page = search(&dir, "read_as write_as", &[]);
    assert!(page.contains("weak.py"), "{page}");
}

#[test]
fn prose_or_a_single_code_reference_cannot_displace_actual_definitions() {
    for source in [
        "description = \"legacy read_as write_as\"\n",
        "description = \"legacy write_as\"\ndata.read_as()\n",
        "data.read_as()  # replaced write_as\n",
    ] {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in [
            ("docs.py", source),
            ("first.py", "def read(x):\n    return x\n"),
            ("second.py", "def write(x):\n    return x\n"),
        ] {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        let page = search(&dir, "read_as write_as", &[]);
        assert!(
            page.contains("def read(x)") && page.contains("def write(x)"),
            "{page}"
        );
    }
}

#[test]
fn only_a_unique_one_way_call_can_direct_the_pair_outline() {
    let dir = tempfile::tempdir().unwrap();
    let write = |file: &str, text: &str| std::fs::write(dir.path().join(file), text).unwrap();
    write(
        "first.py",
        "def parseEntry(data):\n    return parse(data)\n",
    );
    write("third.py", "parse(other)\n");
    let direction = |query: &str, expected: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_probe"))
            .env_remove("PROBE_SESSION_ID")
            .env("PROBE_TRACE_RETRIEVAL", "1")
            .env("HOME", dir.path())
            .current_dir(dir.path())
            .args(["search", query, "."])
            .output()
            .unwrap();
        assert!(out.status.success());
        let log = String::from_utf8(out.stderr).unwrap();
        assert!(
            log.contains(&format!(r#"["pair_direction",{expected}]"#)),
            "{log}"
        );
    };
    write("second.py", "def parse(data):\n    return data\n");
    direction("parseEntry parse", "true");
    direction("parse parseEntry", "false");
    write(
        "second.py",
        "def parse(data):\n    return parseEntry(data)\n",
    );
    direction("parseEntry parse", "null");
    direction("parse parseEntry", "null");
    write("second.py", "def parse(data):\n    return data\n");
    write("another.py", "def parse(value):\n    return value + 1\n");
    direction("parseEntry parse", "null");
}

#[test]
fn mutual_calls_keep_other_references_when_both_declarations_are_visible() {
    let dir = tempfile::tempdir().unwrap();
    let write = |file: &str, text: &str| std::fs::write(dir.path().join(file), text).unwrap();
    write(
        "first.py",
        "def parseEntry(data):\n    return parseRecord(data)\n",
    );
    write("third.py", "parseRecord(other)\n");
    write("second.py", "def parseRecord(data):\n    return data\n");
    for query in ["parseEntry parseRecord", "parseRecord parseEntry"] {
        let one_way = search(&dir, query, &[]);
        assert!(
            one_way.contains("first.py") && one_way.contains("second.py"),
            "{one_way}"
        );
        assert!(!one_way.contains("third.py"), "{one_way}");
    }
    write(
        "second.py",
        "def parseRecord(data):\n    return parseEntry(data)\n",
    );
    for query in ["parseEntry parseRecord", "parseRecord parseEntry"] {
        let cycle = search(&dir, query, &[]);
        assert!(cycle.contains("third.py"), "{cycle}");
    }
}

#[test]
fn compact_switch_call_keeps_its_consumer_in_one_result_slot() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("parse.go"), "package example\n\nfunc parseRecord(data string) string {\n    return normalizeEntry(data)\n}\n\nfunc normalizeEntry(data string) string {\n    return strings.TrimSpace(data)\n}\n").unwrap();
    let mut code=String::from("package example\n\nfunc processRecord(mode int, data string) string {\n    switch mode {\n");
    for i in 0..33 {
        let callee = if i == 16 { "parseRecord" } else { "other" };
        code.push_str(&format!("    case {i}:\n        data = {callee}(data)\n"));
    }
    code.push_str("    }\n    return data\n}\n");
    std::fs::write(dir.path().join("dispatch.go"), code).unwrap();
    let out = search(&dir, "parseRecord normalizeEntry", &["--max-results", "3"]);
    for (line, source) in [
        (4, "switch mode {"),
        (38, "data = parseRecord(data)"),
        (72, "return data"),
    ] {
        assert!(
            out.lines().any(|s| s
                .trim_start()
                .split_once(char::is_whitespace)
                .is_some_and(|(n, body)| n == line.to_string() && body.trim() == source)),
            "{out}"
        );
    }
    assert!(
        out.contains("Found 3 search results") && !out.contains("data = other(data)"),
        "{out}"
    );
}

#[test]
fn ruby_constant_assignment_precedes_split_terms_and_keeps_references() {
    let dir = tempfile::tempdir().unwrap();
    for (file, source) in [
        ("converter.rb", "module Transport\n  class Response\n    DecodeRecord = lambda { |value|\n      value == \"ACK\" ? true : value\n    }\n  end\nend\n"),
        ("consumer.rb", "send_frame(&DecodeRecord)\n"),
        ("weak.rb", "def record(item); decode(item); end\n"),
    ] {
        std::fs::write(dir.path().join(file), source).unwrap();
    }
    let first = search(&dir, "DecodeRecord", &["--max-results", "1"]);
    assert!(first.contains("DecodeRecord = lambda"), "{first}");
    let all = search(&dir, "DecodeRecord", &["--session", "converter"]);
    assert!(
        all.contains("send_frame(&DecodeRecord)") && !all.contains("def record(item)"),
        "{all}"
    );
    let next = search(&dir, "DecodeRecord", &["--session", "converter"]);
    assert!(
        next.contains("def record(item)") && !next.contains("DecodeRecord = lambda"),
        "{next}"
    );
}

#[test]
fn ruby_qualified_or_conditional_writes_do_not_suppress_fragment_matches() {
    for source in [
        "Transport::DecodeRecord = 1\n",
        "if enabled\n  DecodeRecord = 2\nend\n",
        "module Response\n  def decode; DecodeRecord; end\nend\n",
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("other.rb"), source).unwrap();
        std::fs::write(
            dir.path().join("weak.rb"),
            "def record(item); decode(item); end\n",
        )
        .unwrap();
        let page = search(&dir, "DecodeRecord", &[]);
        assert!(page.contains("def record(item)"), "{page}");
    }
}

#[test]
fn compound_identifier_keeps_all_uses_and_pages_fragments() {
    let dir = tempfile::tempdir().unwrap();
    for (file, src) in [
        ("options.py", "MAX_QUEUE_DEPTH = 42\n"),
        ("caller.py", "queue = open_buffer(MAX_QUEUE_DEPTH)\n"),
        ("alias.py", "item.maxQueueDepth = 7\n"),
        ("weak.py", "def queue(depth): return depth\n"),
    ] {
        std::fs::write(dir.path().join(file), src).unwrap();
    }
    let first = search(&dir, "MAX_QUEUE_DEPTH", &["--session", "single"]);
    for name in ["options.py", "caller.py", "alias.py"] {
        assert!(first.contains(name), "{first}");
    }
    assert!(!first.contains("weak.py"), "{first}");
    let second = search(&dir, "MAX_QUEUE_DEPTH", &["--session", "single"]);
    assert!(
        second.contains("weak.py") && !second.contains("caller.py"),
        "{second}"
    );
    let all = search(&dir, "MAX_QUEUE_DEPTH", &["--reranker", "lexical"]);
    assert!(all.contains("weak.py"), "{all}");
}

#[test]
fn quoted_text_and_comments_cannot_force_identifier_focus() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("docs.py"),
        "# MAX_QUEUE_DEPTH\nconfig = 'MAX_QUEUE_DEPTH'\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("weak.py"),
        "def queue(depth): return depth\n",
    )
    .unwrap();
    let page = search(&dir, "MAX_QUEUE_DEPTH", &[]);
    assert!(page.contains("weak.py"), "{page}");
}

#[test]
fn matching_value_beats_case_folded_method_but_only_for_the_requested_spelling() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("network.py");
    let method = "def send_frame():\n    return 'method'\n";
    std::fs::write(
        &file,
        format!("SEND_FRAME = 90\n{method}\nstart(SEND_FRAME)\n"),
    )
    .unwrap();
    let value = search(&dir, "SEND_FRAME", &[]);
    assert!(
        value.contains("SEND_FRAME = 90") && value.contains("start(SEND_FRAME)"),
        "{value}"
    );
    for cap in [["--max-results", "1"], ["--max-bytes", "30"]] {
        let limited = search(&dir, "SEND_FRAME", &cap);
        assert!(
            limited.contains("SEND_FRAME = 90") && !limited.contains("def send_frame"),
            "{limited}"
        );
    }
    let call = search(&dir, "send_frame", &[]);
    assert!(
        call.contains("def send_frame()") && !call.contains("SEND_FRAME = 90"),
        "{call}"
    );
    std::fs::write(&file, format!("note = 'SEND_FRAME = 90'\n{method}")).unwrap();
    let folded = search(&dir, "SEND_FRAME", &[]);
    assert!(
        folded.contains("def send_frame()") && !folded.contains("note ="),
        "{folded}"
    );
}

#[test]
fn value_declaration_can_outrank_a_full_batch_of_case_folded_callers() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..30 {
        std::fs::write(
            dir.path().join(format!("call{i}.py")),
            "send_frame('test')\n".repeat(9),
        )
        .unwrap();
    }
    std::fs::write(dir.path().join("options.py"), "SEND_FRAME = 7\n").unwrap();
    std::fs::write(
        dir.path().join("handlers.py"),
        "def send_frame(message): return 2\n",
    )
    .unwrap();
    let first = search(
        &dir,
        "SEND_FRAME",
        &["--max-results", "1", "--session", "crowded"],
    );
    assert!(first.contains("SEND_FRAME = 7"), "{first}");
}

#[test]
fn compacted_use_keeps_secondary_matches_within_same_block() {
    let dir = tempfile::tempdir().unwrap();
    let filler = "    inp += 1;\n".repeat(20);
    std::fs::write(dir.path().join("work.rs"),format!("pub fn work(mut inp: i32) -> i32 {{\n    let v = MAX_QUEUE_DEPTH;\n{filler}    let data = queue.depth;\n{filler}    inp + v + data\n}}\n")).unwrap();
    let first = search(&dir, "MAX_QUEUE_DEPTH", &["--session", "body"]);
    assert!(
        first.contains("MAX_QUEUE_DEPTH;") && first.contains("queue.depth;"),
        "{first}"
    );
}

#[test]
fn a_folded_use_cannot_hide_a_related_default() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("client.py"),
        "def run(data): return data.max_queue_depth\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("options.py"),
        "DEFAULT_MAX_QUEUE_DEPTH = 17\n",
    )
    .unwrap();
    let out = search(&dir, "MAX_QUEUE_DEPTH", &[]);
    assert!(out.contains("DEFAULT_MAX_QUEUE_DEPTH"), "{out}");
}

#[test]
fn keep_the_calculation_after_a_named_default() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("limits.py"),
        "MAX_QUEUE_DEPTH = 8\n\ndef depth(queue):\n    return queue.depth * 2\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("worker.py"),
        "def queue(depth): return depth\n",
    )
    .unwrap();
    let out = search(&dir, "MAX_QUEUE_DEPTH", &[]);
    assert!(
        out.contains("queue.depth * 2") && !out.contains("worker.py"),
        "{out}"
    );
}

#[test]
fn reuse_verified_binding_across_many_files_and_comment_lines() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..11 {
        std::fs::write(
            dir.path().join(format!("call{i}.py")),
            "send_frame('hello')\n".repeat(9),
        )
        .unwrap();
    }
    std::fs::write(
        dir.path().join("handlers.py"),
        "def send_frame(message): return 2\n",
    )
    .unwrap();
    for filler in ["".to_owned(), "# Filler\n".repeat(62000)] {
        std::fs::write(
            dir.path().join("zoptions.py"),
            format!("{}SEND_FRAME = 7\n{filler}", "# SEND_FRAME\n".repeat(128)),
        )
        .unwrap();
        let out = search(&dir, "SEND_FRAME", &["--max-results", "1"]);
        assert!(out.contains("SEND_FRAME = 7"), "{out}");
    }
}

#[test]
fn nested_bindings_do_not_override_a_method() {
    for (name, src) in [
        ("A.java", "class A { A() { final int SEND_FRAME = 7; } }\n"),
        (
            "f.go",
            "package p\nvar f = func() { const SEND_FRAME = 9 }\n",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("handlers.py"),
            "def send_frame(message): return 2\n",
        )
        .unwrap();
        std::fs::write(dir.path().join(name), src).unwrap();
        let out = search(&dir, "SEND_FRAME", &["--max-results", "1"]);
        assert!(out.contains("def send_frame"), "{out}");
    }
}

#[test]
fn a_value_keeps_its_cross_file_initializer() {
    for (extension, alias, value) in [
        (
            "py",
            "MAX_QUEUE_DEPTH = DEFAULT_QUEUE_DEPTH + 1",
            "DEFAULT_QUEUE_DEPTH = 17",
        ),
        (
            "rs",
            "pub const MAX_QUEUE_DEPTH: usize = DEFAULT_QUEUE_DEPTH + 1;",
            "pub const DEFAULT_QUEUE_DEPTH: usize = 17;",
        ),
        (
            "go",
            "package p\nconst (MAX_QUEUE_DEPTH = DEFAULT_QUEUE_DEPTH + 1;)",
            "package p\nconst DEFAULT_QUEUE_DEPTH = 17",
        ),
        (
            "ts",
            "export const MAX_QUEUE_DEPTH = DEFAULT_QUEUE_DEPTH + 1;",
            "export const DEFAULT_QUEUE_DEPTH = 17;",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        for (stem, src) in [("limits", alias), ("defaults", value)] {
            std::fs::write(
                dir.path().join(format!("{stem}.{extension}")),
                format!("{src}\n"),
            )
            .unwrap();
        }
        std::fs::write(
            dir.path().join("unrelated.py"),
            "def queue(depth): return depth\n",
        )
        .unwrap();
        let out = search(&dir, "MAX_QUEUE_DEPTH", &[]);
        assert!(
            out.contains("defaults.") && out.contains("limits.") && !out.contains("unrelated.py"),
            "{extension}: {out}"
        );
    }
}

#[test]
fn a_generator_local_is_not_a_global_setting() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("handlers.py"),
        "def send_frame(message): return 2\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("worker.js"),
        "function* events() { const SEND_FRAME = 7; yield SEND_FRAME; }\n",
    )
    .unwrap();
    let out = search(&dir, "SEND_FRAME", &["--max-results", "1"]);
    assert!(out.contains("def send_frame"), "{out}");
}

#[test]
fn grouped_const_with_parser_recovery_keeps_fallback_context() {
    let dir = tempfile::tempdir().unwrap();
    // Some Go grammar versions insert a missing terminator here. An
    // incomplete parse must not cause the lexical results to disappear.
    std::fs::write(
        dir.path().join("settings.go"),
        "package p\nconst (MAX_QUEUE_DEPTH = DEFAULT_QUEUE_DEPTH + 1)\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("defaults.go"),
        "package p\nconst DEFAULT_QUEUE_DEPTH = 17\n",
    )
    .unwrap();
    let out = search(&dir, "MAX_QUEUE_DEPTH", &[]);
    assert!(
        out.contains("settings.go") && out.contains("defaults.go"),
        "{out}"
    );
}

#[test]
fn initializer_with_a_local_binding_does_not_need_an_unrelated_namesake() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("other.rs"),
        "pub const DEFAULT_QUEUE_DEPTH: usize = 40;\n",
    )
    .unwrap();
    let file = dir.path().join("settings.rs");
    for (prefix, external) in [("", false), ("other::", true)] {
        std::fs::write(&file,format!("const DEFAULT_QUEUE_DEPTH: usize = 12;\npub const MAX_QUEUE_DEPTH: usize = {prefix}DEFAULT_QUEUE_DEPTH + 1;\n")).unwrap();
        let out = search(&dir, "MAX_QUEUE_DEPTH", &[]);
        assert!(out.contains("settings.rs"), "{out}");
        assert_eq!(out.contains("other.rs"), external, "{out}");
    }
}

#[test]
fn a_common_conversion_in_a_value_does_not_promote_unrelated_calls() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("settings.py"),
        "MAX_QUEUE_DEPTH = int(1e3)\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("worker.py"),
        "def queue(depth): return int(depth)\n",
    )
    .unwrap();
    let out = search(&dir, "MAX_QUEUE_DEPTH", &[]);
    assert!(
        out.contains("settings.py") && !out.contains("worker.py"),
        "{out}"
    );
}

#[test]
fn direct_use_precedes_fragments_under_a_count_limit() {
    let dir = tempfile::tempdir().unwrap();
    for (name, source) in [
        ("cfg", "SEND_FRAME = 7"),
        ("call", "def send_frame(): return 2"),
        ("old", "def send(df): return df.frame"),
        ("worker", "def worker(): return SEND_FRAME"),
    ] {
        std::fs::write(dir.path().join(format!("{name}.py")), format!("{source}\n")).unwrap();
    }
    for limit in ["2", "3"] {
        let out = search(&dir, "SEND_FRAME", &["--max-results", limit]);
        // The footer names deferred files. Count only delivered source.
        let shown = out.split("Remaining files not shown:").next().unwrap();
        assert!(
            shown.contains("def worker(): return SEND_FRAME")
                && shown.contains("SEND_FRAME = 7")
                && !shown.contains("def send(df)"),
            "{out}"
        );
        assert_eq!(shown.contains("def send_frame()"), limit == "3", "{out}");
    }
}

#[test]
fn a_conversion_argument_can_reference_a_cross_file_default() {
    let dir = tempfile::tempdir().unwrap();
    for (name, source) in [
        ("cfg", "MAX_QUEUE_DEPTH = as_count(DEFAULT_QUEUE_DEPTH)"),
        ("convert", "def as_count(depth): return int(depth)"),
        ("defaults", "DEFAULT_QUEUE_DEPTH = 17"),
    ] {
        std::fs::write(dir.path().join(format!("{name}.py")), format!("{source}\n")).unwrap();
    }
    let out = search(&dir, "MAX_QUEUE_DEPTH", &[]);
    assert!(
        out.contains("defaults.py") && !out.contains("convert.py"),
        "{out}"
    );
}
