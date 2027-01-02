//! A list of operation names needs both the implementations and the statements
//! connecting them, even when the containing function must be outlined.
use std::{fs, process::Command};
use tempfile::TempDir;

fn fixture(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (path, source) in files {
        fs::write(dir.path().join(path), source).unwrap();
    }
    dir
}

fn search(dir: &TempDir, query: &str, flags: &[&str]) -> String {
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
            "--format",
            "outline",
            "--session",
            "ops",
        ])
        .args(flags)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

const QUERY: &str = "route_event send_batch send_single";

const SERIES: &str = "readSeed scaleValue hashTag";
const CALL: &str = "return hashTag(scaleValue(readSeed(),";

fn series(callers: usize, factor: &str) -> TempDir {
    let dir = fixture(&[
        (
            "source.go",
            "package series\nfunc readSeed() int { return 17 }\n",
        ),
        (
            "checksum.go",
            "package series\nfunc hashTag(v int) int { return v ^ 31 }\n",
        ),
        (
            "adjust.go",
            &format!(
                "package series\nfunc scaleValue(v, {factor} int) int {{ return v * {factor} }}\n"
            ),
        ),
    ]);
    for i in 0..callers {
        fs::write(
            dir.path().join(format!("caller{i}.go")),
            format!("package series\nfunc compute{i}() int {{ return hashTag(scaleValue(readSeed(), {})) }}\n", i + 1),
        )
        .unwrap();
    }
    dir
}

#[test]
fn independent_definitions_precede_callers_without_losing_the_next_page() {
    for callers in [4, 80] {
        let dir = series(callers, "factor");
        let page = || search(&dir, SERIES, &["--max-tokens", "2000"]);
        let first = page();
        let next = page();
        for body in ["return 17", "return v * factor", "return v ^ 31"] {
            assert!(first.contains(body), "missing {body} in {first}");
            assert!(!next.contains(body), "repeated {body} in {next}");
        }
        assert!(!first.contains(CALL), "{first}");
        assert_eq!(first.matches("--session <ID>").count(), 1, "{first}");
        assert!(
            first.contains(
                "For possible callers, repeat with the returned session ID (--session <ID>)."
            ),
            "{first}"
        );
        assert!(next.contains(CALL), "{next}");
        assert!(!next.contains("possible callers"), "{next}");
    }
}

#[test]
fn documentation_and_partial_uses_do_not_suggest_a_caller_page() {
    for uses in [
        "// hashTag(scaleValue(readSeed(), 5))",
        "func other() string { return \"hashTag(scaleValue(readSeed(), 5))\" }",
        "func other() int { return scaleValue(readSeed(), 5) }",
    ] {
        let dir = series(0, "factor");
        fs::write(
            dir.path().join("other.go"),
            format!("package series\n{uses}\n"),
        )
        .unwrap();
        let page = search(&dir, SERIES, &["--max-tokens", "2000"]);
        assert!(!page.contains("possible callers"), "{page}");
    }
}

#[test]
fn leading_comments_do_not_crowd_out_requested_implementations() {
    let dir = fixture(&[]);
    let query = "load_users pack_orders export_items";
    let comments = "  # migration notes for archived records\n".repeat(65);
    for (i, name) in query.split_whitespace().enumerate() {
        fs::write(
            dir.path().join(format!("part{i}.rb")),
            format!("def {name}\n{comments}  return {}\nend\n", 400 + i),
        )
        .unwrap();
    }
    for i in 0..6 {
        fs::write(
            dir.path().join(format!("client{i}.rb")),
            format!("def gather{i}\n  return load_users() + pack_orders() + export_items()\nend\n"),
        )
        .unwrap();
    }
    let page = search(&dir, query, &["--max-tokens", "175"]);
    for (i, name) in query.split_whitespace().enumerate() {
        assert!(page.contains(&format!("def {name}")), "{page}");
        assert!(page.contains(&format!("return {}", 400 + i)), "{page}");
    }
    assert!(!page.contains("migration notes"), "{page}");
    assert!(!page.contains("def gather"), "{page}");
}

#[test]
fn a_multiline_signature_does_not_anchor_following_comments() {
    for (ext, colon, end) in [("py", ":", ""), ("rb", "", "end\n")] {
        let dir = fixture(&[]);
        let query = "load_users pack_orders export_items";
        let params = "  user_id,\n  group_id,\n  slices,\n  saved_items,\n  key,\n  mask";
        let comments = "  # preface explaining constraints\n".repeat(60);
        for (i, name) in query.split_whitespace().enumerate() {
            fs::write(
                dir.path().join(format!("part{i}.{ext}")),
                format!(
                    "def {name}(\n{params}\n){colon}\n{comments}  return {}\n{end}",
                    400 + i
                ),
            )
            .unwrap();
        }
        let page = search(&dir, query, &["--max-tokens", "275"]);
        assert!(page.contains("return 400"), "{page}");
        assert!(page.contains("user_id,") && page.contains("mask"), "{page}");
        assert!(!page.contains("preface explaining"), "{page}");
    }
}

#[test]
fn a_decorated_declaration_keeps_the_wrapper_signature_and_body_coordinates() {
    let dir = fixture(&[]);
    let query = "charge_refund renew_permits save_report";
    let gap = "    # preface between signature and executable code\n".repeat(54);
    for (i, name) in query.split_whitespace().enumerate() {
        fs::write(
            dir.path().join(format!("part{i}.py")),
            format!(
                "@cache(limit=2)\ndef {name}(\n  rows: list[str],\n  threshold: int = 5\n) -> int:\n{gap}    return {}\n", 400 + i
            ),
        )
        .unwrap();
    }
    let page = search(&dir, query, &["--max-tokens", "290"]);
    for (i, name) in query.split_whitespace().enumerate() {
        for (line, text) in [
            (1, "@cache(limit=2)".to_owned()),
            (2, format!("def {name}(")),
            (5, ") -> int:".to_owned()),
            (60, format!("return {}", 400 + i)),
        ] {
            assert!(
                page.lines().any(|row| {
                    let mut tokens = row.split_whitespace();
                    tokens.next().and_then(|n| n.parse::<usize>().ok()) == Some(line)
                        && tokens.eq(text.split_whitespace())
                }),
                "missing {line} {text} in {page}"
            );
        }
    }
    assert!(!page.contains("preface between"), "{page}");
}

#[test]
fn gap_text_in_a_decorator_or_comment_is_source() {
    let dir = fixture(&[]);
    let query = "charge_refund renew_permits save_report";
    let gap = "    # ... 14 lines omitted ...\n".repeat(54);
    for (i, name) in query.split_whitespace().enumerate() {
        fs::write(
            dir.path().join(format!("part{i}.py")),
            format!(
                "@cache('... 25 lines omitted ...')\ndef {name}(\n  rows: list[str],\n  threshold: int = 5\n) -> int:\n{gap}    return {}\n", 400 + i
            ),
        )
        .unwrap();
    }
    let page = search(&dir, query, &["--max-tokens", "290"]);
    for (i, name) in query.split_whitespace().enumerate() {
        for (line, text) in [
            (1, "@cache('... 25 lines omitted ...')".to_owned()),
            (2, format!("def {name}(")),
            (5, ") -> int:".to_owned()),
            (60, format!("return {}", 400 + i)),
        ] {
            assert!(
                page.lines().any(|row| {
                    let mut tokens = row.split_whitespace();
                    tokens.next().and_then(|n| n.parse::<usize>().ok()) == Some(line)
                        && tokens.eq(text.split_whitespace())
                }),
                "missing {line} {text} in {page}"
            );
        }
    }
    assert!(!page.contains("preface between"), "{page}");
}

#[test]
fn a_wrapped_group_must_fit_every_decorator_and_argument_in_the_budget() {
    let query = "charge_refund renew_permits save_report";
    for budget in ["290", "25"] {
        let dir = fixture(&[]);
        let comments = "    # migration notes for archived records\n".repeat(55);
        for (i, name) in query.split_whitespace().enumerate() {
            fs::write(
                dir.path().join(format!("part{i}.py")),
                format!(
                    "@trace\n@cache(\n    max_age=20,\n    # scope matters\n    scope='tenant',\n)\ndef {name}():\n{comments}    return {}\n",
                    400 + i
                ),
            )
            .unwrap();
        }
        let page = search(&dir, query, &["--max-tokens", budget]);
        if budget == "25" {
            assert!(!page.contains("Implementation"), "{page}");
            continue;
        }
        for (n, expected) in [
            (1, "@trace"),
            (2, "@cache("),
            (3, "max_age=20,"),
            (4, "# scope matters"),
            (5, "scope='tenant',"),
            (6, ")"),
        ] {
            let shown = page.lines().filter(|line| {
                let mut words = line.split_whitespace();
                words.next().and_then(|word| word.parse::<usize>().ok()) == Some(n)
                    && words.eq(expected.split_whitespace())
            });
            assert_eq!(shown.count(), 3, "{expected} in {page}");
        }
        assert_eq!(page.matches("return 4").count(), 3, "{page}");
    }
}

#[test]
fn decorated_groups_decline_competing_bindings() {
    let query = "charge_refund renew_permits save_report";
    for first in [
        "@memo\ndef charge_refund(): return 400\ncharge_refund = other\n",
        "@memo\ndef charge_refund(): return 400\ncharge_refund, backup = replacements\n",
        "@memo\ndef charge_refund(): return 400\nclass charge_refund: pass\n",
        "@memo(charge_refund)\ndef charge_refund(): return 400\n",
        "class Processor:\n    @memo\n    def charge_refund(self): return 400\n",
        "@memo((charge_refund := other))\ndef charge_refund(): return 400\n",
    ] {
        let dir = fixture(&[
            ("charge.py", first),
            ("renew.py", "def renew_permits(): return 401\n"),
            ("save.py", "def save_report(): return 402\n"),
        ]);
        let page = search(&dir, query, &["--max-tokens", "290"]);
        assert!(!page.contains("Implementation"), "{first}\n{page}");
    }
}

#[test]
fn evaluated_python_headers_can_rebind_an_earlier_operation() {
    let query = "charge_refund renew_permits save_report";
    for prefix in ["", "@memo\n"] {
        for (later, safe) in [
            (
                "def redirect(other=(charge_refund := backup)):\n    pass",
                false,
            ),
            (
                "redirect = lambda other=(charge_refund := backup): 1",
                false,
            ),
            ("class Replacement((charge_refund := Factory)): pass", false),
            ("class charge_refund: pass", false),
            ("type charge_refund = str", false),
            ("type charge_refund[T] = list[T]", false),
            ("type Alias[charge_refund] = list[charge_refund]", true),
            ("def local():\n    marker = (charge_refund := backup)", true),
        ] {
            let first = format!("{prefix}def charge_refund(): return 400\n{later}\n");
            let dir = fixture(&[
                ("charge.py", &first),
                ("renew.py", "def renew_permits(): return 401\n"),
                ("save.py", "def save_report(): return 402\n"),
            ]);
            let page = search(&dir, query, &["--max-tokens", "290"]);
            assert_eq!(page.contains("Implementation"), safe, "{first}\n{page}");
        }
    }
}

#[test]
fn a_duplicate_outside_the_shortlist_keeps_lexical_call_sites() {
    let dir = series(80, "factor");
    fs::create_dir(dir.path().join("legacy")).unwrap();
    // A comment between the keyword and name defeats a literal declaration scan.
    fs::write(
        dir.path().join("legacy/zz.go"),
        "package fallback\nfunc /* legacy */ readSeed() int { return 9 }\n",
    )
    .unwrap();
    let page = search(&dir, SERIES, &["--max-tokens", "2000"]);
    assert!(page.contains(CALL), "{page}");
    assert!(
        !page.lines().any(|l| l.trim() == "Implementation"),
        "{page}"
    );
}

#[test]
fn a_grouped_go_parameter_shadowing_an_operation_keeps_call_sites() {
    let dir = series(4, "readSeed");
    let page = search(&dir, SERIES, &["--max-tokens", "2000"]);
    assert!(page.contains("scaleValue(v, readSeed int)"), "{page}");
    assert!(page.contains(CALL), "{page}");
}

#[test]
fn an_indented_method_signature_already_shown_needs_no_separate_extract() {
    let source = "class Buffer:
    def push_item(self, value):
        self.pending.append(value)

    def clear(self):
        self.pending.clear()

    def pop(self):
        return self.pending.pop()
";
    let dir = fixture(&[("buffer.py", source)]);
    let page = search(&dir, "push_item clear pop", &[]);
    for line in source
        .lines()
        .skip(1)
        .filter(|line| !line.trim().is_empty())
    {
        assert!(page.contains(line.trim()), "missing {line} in {page}");
    }
    for target in ["buffer.py:5-", "buffer.py:8-"] {
        assert!(
            !page.contains(target),
            "redundant read of {target} in {page}"
        );
    }
}

#[test]
fn a_deferred_method_fits_beside_existing_context_without_a_redundant_read() {
    let source = "package buffer
type Buffer struct { pending []int }

func (b *Buffer) PushItem(value int) {
    b.pending = append(b.pending, value)
}

func (b *Buffer) Clear() {
    b.pending = nil
}

func (b *Buffer) Pop() int {
    i := len(b.pending) - 1
    value := b.pending[i]
    b.pending = b.pending[:i]
    return value
}
";
    let dir = fixture(&[("buffer.go", source)]);
    let page = search(&dir, "PushItem Clear Pop", &[]);
    for expected in [
        "type Buffer struct",
        "b.pending = append(b.pending, value)",
        "b.pending = nil",
        "value := b.pending[i]",
        "b.pending = b.pending[:i]",
        "return value",
    ] {
        assert!(page.contains(expected), "missing {expected} in {page}");
    }
    assert!(!page.contains("Buffer.Pop ·"), "{page}");
}

#[test]
fn repeated_invocations_cannot_displace_the_only_call_to_another_requested_helper() {
    let mut source = String::from("def route_event(kind, item):\n");
    for n in 0..18 {
        source.push_str(&format!(
            "    if kind == {n}:\n        return send_batch(item, {n})\n"
        ));
    }
    source.push_str(
        "    if kind == 73:
        return send_single(item)
",
    );
    for n in 100..135 {
        source.push_str(&format!("    audit_event(kind, {n})\n"));
    }
    source.push_str(
        "    return None

def send_batch(item, count):
    return [item] * count

def send_single(item):
    return [item]
",
    );
    let dir = fixture(&[("events.py", &source)]);
    for query in [QUERY, "send_single route_event send_batch"] {
        let page = search(&dir, query, &["--max-tokens", "1200"]);
        for expected in [
            "def route_event(",
            "return send_batch(item,",
            "if kind == 73:",
            "return send_single(item)",
            "def send_batch(",
            "return [item] * count",
            "def send_single(",
        ] {
            assert!(page.contains(expected), "missing {expected} in {page}");
        }
        assert!(page.matches("audit_event(kind,").count() < 35, "{page}");
    }
}

#[test]
fn a_compact_rust_caller_keeps_both_updates_and_skips_test_only_duplicates() {
    let padding = "    observe(value);\n".repeat(31);
    let source = format!(
        "fn build_frame(mut value: i32) -> i32 {{
{padding}    value = shift_left(value);
{padding}    value = mask_bits(value);
    value
}}
fn shift_left(value: i32) -> i32 {{ value << 3 }}
fn mask_bits(value: i32) -> i32 {{ value & 255 }}

#[cfg(test)]
mod checks {{
    fn shift_left(value: i32) -> i32 {{ value + 9876 }}
    fn mask_bits(value: i32) -> i32 {{ value - 9876 }}
}}
"
    );
    let dir = fixture(&[("frame.rs", &source)]);
    let page = search(&dir, "build_frame shift_left mask_bits", &[]);
    for expected in [
        "fn build_frame(",
        "value = shift_left(value);",
        "value = mask_bits(value);",
        "value << 3",
        "value & 255",
    ] {
        assert!(page.contains(expected), "missing {expected} in {page}");
    }
    assert!(page.matches("observe(value)").count() < 62, "{page}");
    assert!(!page.contains("9876"), "{page}");
}

const ROUTER: &str = "def route_event(item):
    if item:
        return send_batch(item)
    return send_single(item)

def send_batch(item):
    return [item, item]

def send_single(item):
    return [item]
";

#[test]
fn competing_declarations_do_not_get_promoted_as_three_unambiguous_implementations() {
    let dir = fixture(&[
        ("events.py", ROUTER),
        ("other.py", "def send_single(item):\n    return str(item)\n"),
    ]);
    let page = search(&dir, QUERY, &[]);
    assert!(page.contains("return send_single(item)"), "{page}");
    assert!(
        page.lines()
            .filter(|l| l.trim() == "Implementation")
            .count()
            < 3,
        "{page}"
    );
}

#[test]
fn explicit_result_limit_takes_precedence_over_the_named_group() {
    let dir = fixture(&[("events.py", ROUTER)]);
    let page = search(&dir, QUERY, &["--max-results", "1"]);
    assert!(page.contains("Found 1 search results"), "{page}");
}

#[test]
fn a_session_can_continue_from_all_three_implementations_to_an_external_caller() {
    let dir = fixture(&[
        ("events.py", ROUTER),
        (
            "worker.py",
            "def consume(item):\n    return route_event(item)\n",
        ),
    ]);
    let first = search(&dir, QUERY, &[]);
    for op in ["def route_event(", "def send_batch(", "def send_single("] {
        assert!(first.contains(op), "{first}");
    }
    assert!(!first.contains("def consume("), "{first}");
    let next = search(&dir, QUERY, &[]);
    assert!(next.contains("return route_event(item)"), "{next}");
    assert!(!next.contains("def route_event("), "{next}");
}

#[test]
fn a_complete_pair_keeps_the_imported_guard_and_call_site() {
    let dir = fixture(&[
        ("report.py", "from normalize import normalize\n\ndef buildReport(x):\n    if not normalize(x): return None\n    return closeReport(x)\n\ndef closeReport(x):\n    return x.strip()\n"),
        ("normalize.py", "def normalize(x):\n    if x is None: raise ValueError('required')\n    return len(x)>3\n"),
    ]);
    let page = search(&dir, "buildReport closeReport", &["--max-tokens", "2000"]);
    for evidence in [
        "from normalize import normalize",
        "return closeReport(x)",
        "return x.strip()",
        "raise ValueError('required')",
        "return len(x)>3",
    ] {
        assert!(page.contains(evidence), "{evidence} missing from {page}");
    }
}

#[test]
fn a_short_existing_outline_keeps_repeated_calls() {
    let mut text = String::from("def startTask():\n");
    for i in 0..49 {
        text.push_str(&format!(
            "    {}({i})\n",
            if i % 7 == 0 {
                "finishTask"
            } else {
                "memo.store"
            }
        ));
    }
    text.push_str("    return True\n\ndef finishTask(k):\n    return k\n");
    let dir = fixture(&[("task.py", &text)]);
    let page = search(&dir, "startTask finishTask", &["--max-tokens", "2000"]);
    for i in (0..49).step_by(7) {
        assert!(page.contains(&format!("finishTask({i})")), "{page}");
    }
    assert!(page.contains("called from line"), "{page}");
}

#[test]
fn a_direct_call_does_not_hide_callback_registration_in_the_same_body() {
    let mut close = String::from("def closeReport(x):\n");
    for i in 0..54 {
        match i {
            6 => close.push_str("    prepareReport(x)\n"),
            9 | 19 | 27 | 35 | 42 | 44 => close.push_str("    pending.append(prepareReport)\n"),
            _ => close.push_str(&format!("    memo.store({i}, \"xyzxyzxy\")\n")),
        }
    }
    close.push_str("    return render(x)\n");
    let dir = fixture(&[
        ("a.py", "def buildReport(x):\n    x = prepareReport(x)\n    x = render(x)\n    x = closeReport(x)\n    return x+0\n"),
        ("b.py", "def prepareReport(x):\n    return x+1\n"),
        ("c.py", "def render(x):\n    return x+2\n"),
        ("d.py", &close),
    ]);
    let first = search(
        &dir,
        "buildReport prepareReport render closeReport",
        &["--max-tokens", "2000"],
    );
    assert_eq!(
        first.matches("pending.append(prepareReport)").count(),
        6,
        "{first}"
    );
    assert!(first.contains("return render(x)"), "{first}");
}

#[test]
fn a_declarator_or_a_single_arrow_parameter_can_shadow_an_operation() {
    for files in [
        [
            ("a.c", "int readSeed() { return 17; }"),
            (
                "b.c",
                "int scaleValue(int v, int readSeed) { return v * readSeed; }",
            ),
            ("c.c", "int hashTag(int v) { return v ^ 31; }"),
            (
                "d.c",
                "int compute() { return hashTag(scaleValue(readSeed(), 3)); }",
            ),
        ],
        [
            ("a.js", "function readSeed() { return 17; }"),
            (
                "b.js",
                "function scaleValue(v, factor) { return v * factor; }",
            ),
            ("c.js", "const hashTag = readSeed => readSeed ^ 31;"),
            (
                "d.js",
                "function compute() { return hashTag(scaleValue(readSeed(), 3)); }",
            ),
        ],
    ] {
        let dir = fixture(&files);
        let page = search(&dir, SERIES, &["--max-tokens", "2000"]);
        assert!(page.contains(CALL), "{page}");
    }
}

#[test]
fn nested_and_reassigned_javascript_names_do_not_hide_their_uses() {
    for shadow in [
        "function readSeed() { return 91; }",
        "let newer; newer = readSeed = () => 92;",
    ] {
        let dir = fixture(&[
            ("a.js", "function readSeed() { return 17; }"),
            ("b.js", "function scaleValue(v, factor) { return v * factor; }"),
            ("c.js", "function hashTag(v) { return v ^ 31; }"),
            ("d.js", &format!("function compute() {{\n    {shadow}\n    return hashTag(scaleValue(readSeed(), 3));\n}}")),
        ]);
        let page = search(&dir, SERIES, &["--max-tokens", "2000"]);
        assert!(page.contains(CALL), "{page}");
    }
}

#[test]
fn caller_advice_respects_explicit_test_scope() {
    for allow in [true, false] {
        let dir = series(0, "factor");
        fs::write(
            dir.path().join("series_test.go"),
            "package series\nfunc buildTest() int { return hashTag(scaleValue(readSeed(), 3)) }\n",
        )
        .unwrap();
        let mut flags = vec!["--max-tokens", "2000"];
        if allow {
            flags.push("--allow-tests");
        }
        let first = search(&dir, SERIES, &flags);
        let next = search(&dir, SERIES, &flags);
        assert_eq!(first.contains("possible callers"), allow, "{first}");
        assert_eq!(next.contains("buildTest"), allow, "{next}");
    }
}

#[test]
fn same_file_and_generic_calls_offer_another_page() {
    for generic in [false, true] {
        let args = if generic { "::<u32>" } else { "" };
        let params = if generic { "<T>" } else { "" };
        let query = "scale_value read_seed hash_tag";
        let dir = fixture(&[]);
        for (i, name) in query.split_whitespace().enumerate() {
            let mut body = format!("fn {name}{params}() -> i32 {{ {i} }}\n");
            if i == 0 {
                body.push_str(&format!("fn compute() -> i32 {{ scale_value{args}() + read_seed{args}() + hash_tag{args}() }}\n"));
            }
            fs::write(dir.path().join(format!("{name}.rs")), body).unwrap();
        }
        let first = search(&dir, query, &["--max-tokens", "2000"]);
        let next = search(&dir, query, &["--max-tokens", "2000"]);
        assert!(
            first.contains("possible callers") && !first.contains("fn compute"),
            "{first}"
        );
        assert!(
            next.contains("fn compute") && !next.contains("possible callers"),
            "{next}"
        );
    }
}

#[test]
fn a_repeated_operation_name_in_decorator_text_keeps_lexical_search() {
    for route in ["'/charge_refund'", "f'/{charge_refund}'", "'charge_refund'"] {
        let query = "charge_refund renew_permits save_report";
        let dir = fixture(&[]);
        for (i, name) in query.split_whitespace().enumerate() {
            let decorator = if i == 0 {
                format!("@route({route})")
            } else {
                "@memo".to_owned()
            };
            let gap = "    # gap\n".repeat(54);
            fs::write(
                dir.path().join(format!("part{i}.py")),
                format!("{decorator}\ndef {name}():\n{gap}    return {i}\n"),
            )
            .unwrap();
        }
        let page = search(&dir, query, &["--max-tokens", "290"]);
        assert!(!page.contains("Implementation"), "{page}");
    }
}

#[test]
fn supplemental_and_related_definitions_keep_multiline_decorators() {
    let enqueue = "def enqueue_package(parcel, weight):\n    if weight > 30:\n        raise ValueError(\"oversize parcel\")\n    return weight\n";
    let reset = "def reset():\n    return 0\n";
    let mut ship = "@register(\n    field_0=0,\n)\ndef ship_package(parcel):\n    if not parcel:\n        return False\n".to_owned();
    for i in 0..41 {
        ship.push_str(&format!("    value_{i} = {i}\n"));
    }
    ship.push_str("    return True\n");
    for separate in [true, false] {
        let dir = if separate {
            fixture(&[
                ("item0.py", enqueue),
                ("item1.py", &ship),
                ("item2.py", reset),
            ])
        } else {
            fixture(&[("item.py", &format!("{enqueue}\n{ship}\n{reset}"))])
        };
        let page = search(
            &dir,
            "enqueue_package ship_package reset",
            &["--max-tokens", "2000", "--allow-tests"],
        );
        let mut lines = page.lines().skip_while(|line| !line.contains("@register("));
        for expected in ["@register(", "field_0=0,", ")", "def ship_package(parcel):"] {
            assert!(
                lines
                    .next()
                    .is_some_and(|line| line.trim_end().ends_with(expected)),
                "{page}"
            );
        }
        assert!(
            page.contains("return True") && !page.contains("value_20 ="),
            "{page}"
        );
    }
}
