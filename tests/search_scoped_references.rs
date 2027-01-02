//! A path filter should preserve the evidence available in a compact outline.
use std::{fs, process::Command};

fn search(files: &[(&str, &str)], query: &str, flags: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    page(&dir, files, query, flags)
}

fn page(dir: &tempfile::TempDir, files: &[(&str, &str)], query: &str, flags: &[&str]) -> String {
    for (path, source) in files {
        let file = dir.path().join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, source).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("USERPROFILE", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", query, ".", "--format", "outline"])
        .args(flags)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn a_path_filter_keeps_the_steps_of_an_assigned_function() {
    let source = "exports.retryBudget = function (request) {
  if (!request || !request.query) {
    return 0;
  }
  const { factor } = request.query;
  const parsed = +factor;
  if (parsed > 7) {
    report(parsed);
    return 7;
  }
  return Math.floor(parsed);
};
";
    for query in ["retryBudget", "retryBudget path:client.js"] {
        let page = search(&[("client.js", source)], query, &["--max-tokens", "5000"]);
        for step in [
            "return 0;",
            "const parsed = +factor;",
            "report(parsed);",
            "return Math.floor(parsed);",
        ] {
            assert!(page.contains(step), "missing {step} in {page}");
        }
    }
}

const FIELD: &str = "retry_budget path:worker.rs";

fn worker() -> String {
    // The declaration fits first. The raw method is over budget but its outline is tiny.
    format!(
        "struct Worker {{
    retry_budget: usize,
}}

impl Worker {{
    fn reset(&mut self) {{
        self.retry_budget = 11;
{}        self.retry_budget += 3;
    }}
}}
",
        "        println!(\"progress\");\n".repeat(1000)
    )
}

#[test]
fn a_large_method_keeps_both_distant_field_uses_in_the_outline() {
    let page = search(
        &[("worker.rs", &worker())],
        FIELD,
        &["--max-tokens", "5000"],
    );
    for step in [
        "retry_budget: usize",
        "self.retry_budget = 11;",
        "self.retry_budget += 3;",
    ] {
        assert!(page.contains(step), "missing {step} in {page}");
    }
    assert!(page.matches("println!").count() < 10, "{page}");
}

#[test]
fn a_compact_method_cannot_bypass_an_explicit_result_or_byte_limit() {
    let source = worker();
    for (limit, value) in [("--max-results", "1"), ("--max-bytes", "60")] {
        let page = search(
            &[("worker.rs", &source)],
            FIELD,
            &["--max-tokens", "5000", limit, value],
        );
        assert!(page.contains("retry_budget: usize"), "{page}");
        assert!(!page.contains("self.retry_budget"), "{page}");
    }
}

#[test]
fn a_directory_search_keeps_executable_uses_when_another_file_mentions_a_variant() {
    let model = "def budget(ctx):\n    return ctx.retry.budget + ctx.retry.budget\n";
    let prose = "def describe():\n    return \"The retry_budget setting was removed last year \
        to keep the client consistent with other services in our stack.\"\n";
    let handler = "def setup(req):
    req.retryBudget = 4
    return req

def run(req):
    if req.retryBudget <= 0:
        raise TimeoutError
    return send(req)

def done(req):
    return normalize(req.retryBudget, defaults=4)
";
    let files = [
        ("src/model.py", model),
        ("src/figure.py", prose),
        ("src/handler.py", handler),
    ];
    let page = search(&files, "retryBudget dir:src", &["--max-tokens", "95"]);
    for step in [
        "req.retryBudget = 4",
        "if req.retryBudget <= 0",
        "normalize(req.retryBudget,",
    ] {
        assert!(page.contains(step), "missing {step} in {page}");
    }
}

#[test]
fn finish_the_selected_branch_without_dumping_the_whole_function() {
    let body = format!(
        "package stream
func consume(reader Source) Result {{
{}    if !reader.Active() {{
        return Uninitialized
    }}
    defer reader.Close()
    reader.Mark()
    batch := reader.pendingBatch
    if batch == nil {{
        return Empty
    }}
    event := batch.Open()
    if event.closed {{
        return Offline
    }}
    for event.Read() {{
        if event.Valid() {{
            send(event)
        }}
    }}
    return event.Finish()
}}
",
        "    reader.Prepare()\n".repeat(42)
    );
    for flags in [&[][..], &["--max-tokens", "5000"][..]] {
        let text = search(
            &[("stream.go", &body)],
            "pendingBatch path:stream.go",
            flags,
        );
        assert!(
            text.contains("send(event)") && text.contains("return event.Finish()"),
            "{text}"
        );
        assert!(text.matches("reader.Prepare()").count() < 10, "{text}");
    }
}

fn mixed_source(count: usize) -> String {
    let mut src = String::from(
        "package sample
func choose(ctx State) int { return ctx.retryBudget }
func increase(ctx State) {ctx.retryBudget++}
",
    );
    for i in 0..count {
        src.push_str(&format!(
            "func update_{i}(ctx State) int {{
    n := ctx.retry + ctx.budget
{}    return finish_{i}(n)
}}

",
            "    n += adjust(n)\n".repeat(24)
        ));
    }
    src
}

#[test]
fn a_short_split_match_list_with_spare_budget_stays_visible() {
    let src = mixed_source(7);
    let text = search(
        &[("sample.go", &src)],
        "retryBudget path:sample.go",
        &["--max-tokens", "20000"],
    );
    for i in 0..7 {
        assert!(text.contains(&format!("func update_{i}(")), "{text}");
    }
    assert!(!text.contains("matches ranked first"), "{text}");
}

#[test]
fn follow_the_printed_cursor_to_every_deferred_function_once() {
    follow(mixed_source(20), true);
}

#[test]
fn continuation_also_keeps_exact_uses_over_multiple_pages() {
    follow(
        mixed_source(20).replacen("ctx.retry + ctx.budget", "ctx.retryBudget", 18),
        false,
    );
}

fn follow(src: String, deferred: bool) {
    let dir = tempfile::tempdir().unwrap();
    let query = "retryBudget path:sample.go";
    let first = page(
        &dir,
        &[("sample.go", &src)],
        query,
        &["--max-tokens", "2000"],
    );
    if deferred {
        assert!(
            first.contains("Full identifier matches ranked first"),
            "{first}"
        );
    } else {
        assert!(!first.contains("func update_17("), "{first}");
    }
    let cursor = first
        .split_once("--session new:")
        .unwrap_or_else(|| panic!("{first}"))
        .1
        .split_whitespace()
        .next()
        .unwrap();
    let mut session = format!("new:{cursor}");
    let mut pages = vec![first];
    for _ in 0..6 {
        let next = page(
            &dir,
            &[],
            query,
            &["--max-tokens", "2000", "--session", &session],
        );
        if !next.contains("File: ") {
            break;
        }
        session = next
            .lines()
            .find_map(|s| s.strip_prefix("Session ID: "))
            .unwrap()
            .to_owned();
        pages.push(next);
    }
    assert!(pages.len() > 1);
    for name in (0..20)
        .map(|i| format!("update_{i}"))
        .chain(["choose".to_owned(), "increase".to_owned()])
    {
        let signature = format!("func {name}(");
        assert_eq!(
            pages.iter().filter(|p| p.contains(&signature)).count(),
            1,
            "{name} across {pages:?}"
        );
    }
}

#[test]
fn a_compact_large_method_leaves_room_for_small_related_helpers() {
    let mut src = worker();
    for i in 0..4 {
        src.push_str(&format!(
            "\nfn helper_{i}(retry: usize, budget: usize) -> usize {{ retry + budget + {i} }}\n"
        ));
    }
    let first = search(&[("worker.rs", &src)], FIELD, &["--max-tokens", "5000"]);
    assert!(first.contains("self.retry_budget += 3;"), "{first}");
    for i in 0..4 {
        assert!(first.contains(&format!("fn helper_{i}(")), "{first}");
    }
}
