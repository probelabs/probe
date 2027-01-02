//! The owner spelling may occur directly in the implementation.
//! Preserve real literal hits and never turn a candidate into a resolved call.
use std::{fs, process::Command};
use tempfile::{tempdir, TempDir};

fn project(files: &[(&str, &str)]) -> TempDir {
    let dir = tempdir().unwrap();
    for (file, code) in files {
        fs::write(dir.path().join(file), code).unwrap();
    }
    dir
}

fn run(dir: &TempDir, q: &str, extra: &[&str]) -> String {
    let result = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env("DO_NOT_TRACK", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", q, "."])
        .args(extra)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn a_literal_definition_keeps_its_operations_and_only_one_copy_of_each_overload() {
    let source="namespace store {\nvoid Table::reset(int n) {\n  buffer.release();\n  entries.resize(n);\n  notify();\n}\nvoid Table::reset() {\n  entries.clear();\n  notify();\n}\n}\n";
    let dir = project(&[
        ("api.cpp", source),
        ("aaa.html", "<div>Table::reset</div>\n"),
        ("uses.cpp", "void apply() { Table::reset(1); }\n"),
    ]);
    for mode in ["outline", "outline-xml"] {
        let body = run(
            &dir,
            "Table::reset",
            &["--max-tokens", "1000", "--format", mode],
        );
        for line in [
            "entries.resize(n);",
            "entries.clear();",
            "buffer.release();",
            "Table::reset(1)",
        ] {
            assert_eq!(body.matches(line).count(), 1, "{body}");
        }
        assert!(body.contains("aaa.html"), "{body}");
        assert!(
            body.find("api.cpp").unwrap() < body.find("aaa.html").unwrap(),
            "{body}"
        );
    }
    let page = run(&dir, "Table::reset", &["--max-results", "1"]);
    assert!(
        page.contains("api.cpp") && !page.contains("aaa.html"),
        "{page}"
    );
    let exact = run(&dir, "Table::reset", &["--exact", "--max-results", "1"]);
    assert!(exact.contains("aaa.html"), "{exact}");
}

#[test]
fn documentation_cannot_fill_the_first_batch_before_source() {
    let dir = project(&[("zzz.cpp", "void Table::reset() { entries.clear(); }\n")]);
    for i in 0..120 {
        fs::write(
            dir.path().join(format!("aaa{i:03}.html")),
            "<div>Table::reset</div>\n",
        )
        .unwrap();
    }
    let page = run(&dir, "Table::reset", &["--max-results", "1"]);
    assert!(
        page.contains("zzz.cpp") && !page.contains(".html"),
        "{page}"
    );
}

#[test]
fn repeated_lowercase_path_never_falls_back_to_unrelated_keyword_results() {
    let dir=project(&[("stream.cpp","namespace lib {\nAPI void channel::flush_buffer() {\n  notify();\n  release();\n  reset_queue();\n}\n}\n"),("decoy.cpp","void channel_task() { flush_buffer(); }\n")]);
    let args = ["--session", "distinct", "--max-tokens", "500"];
    let first = run(&dir, "channel::flush_buffer", &args);
    assert!(
        first.contains("reset_queue()") && !first.contains("channel_task"),
        "{first}"
    );
    for _ in 0..2 {
        let later = run(&dir, "channel::flush_buffer", &args);
        assert!(
            !later.contains("channel_task")
                && !later.contains("reset_queue")
                && !later.contains("File: "),
            "{later}"
        );
    }
}

#[test]
fn module_paths_keep_real_occurrences_on_each_page() {
    let dir = project(&[
        ("app.rs", "fn run() { jobs::submit_job(117); }\n"),
        ("later.rs", "fn defer() { jobs::submit_job(213); }\n"),
        (
            "jobs.rs",
            "fn submit_job(value: i32) { unrelated(value); }\n",
        ),
        ("docs.cpp", "void example() { submit_job(919); }\n"),
    ]);
    fs::write(
        dir.path().join("module.h"),
        "struct jobs { int unassigned; };\n",
    )
    .unwrap();
    let miss = run(&dir, "jobs::missing_task", &[]);
    assert!(
        miss.contains("No results found") && !miss.contains("File: "),
        "{miss}"
    );
    let args = ["--session", "module-pages", "--max-results", "1"];
    let first = run(&dir, "jobs::submit_job", &args);
    let second = run(&dir, "jobs::submit_job", &args);
    let last = run(&dir, "jobs::submit_job", &args);
    // Both calls must occur once across distinct pages. BM25 can rank
    // the shorter function ahead of the alphabetically earlier path.
    let calls = ["jobs::submit_job(117)", "jobs::submit_job(213)"];
    for page in [&first, &second] {
        assert_eq!(
            calls.iter().filter(|c| page.contains(**c)).count(),
            1,
            "{page}"
        );
    }
    for call in calls {
        assert_eq!(
            first.matches(call).count() + second.matches(call).count(),
            1,
            "{first}\n{second}"
        );
    }
    for page in [&first, &second, &last] {
        assert!(
            !page.contains("unrelated") && !page.contains("919"),
            "{page}"
        );
    }
    assert!(!last.contains("File: "), "{last}");
}

#[test]
fn an_inline_definition_still_competes_with_a_literal_in_another_language() {
    let dir = project(&[
        ("queue.cpp","struct task_queue {\n  int pending_jobs() const {\n    return active.size() + held.size();\n  }\n};\n"),
        ("app.rs","fn run() { task_queue::pending_jobs(); }\n")
    ]);
    let answer = run(&dir, "task_queue::pending_jobs", &[]);
    assert!(answer.contains("active.size() + held.size()"), "{answer}");
    let quoted = run(&dir, "\"task_queue::pending_jobs\"", &[]);
    assert!(
        quoted.contains("app.rs") && !quoted.contains("active.size()"),
        "{quoted}"
    );
}

#[test]
fn both_inline_and_separate_overloads_survive_literal_coverage() {
    let dir = project(&[(
        "defs.cpp",
        r#"class Widget {
  int run(int x) { return 491; }
  int run(double y);
};
int Widget::run(double y) {
    return 782;
}
"#,
    )]);
    for format in ["outline", "outline-xml"] {
        let answer = run(&dir, "Widget::run", &["--format", format]);
        assert_eq!(answer.matches("return 491").count(), 1, "{answer}");
        assert_eq!(answer.matches("return 782").count(), 1, "{answer}");
        assert!(!answer.contains("Implementation"), "{answer}");
    }
    let page = run(&dir, "Widget::run", &["--max-results", "1"]);
    assert!(
        page.contains("Widget::run(double") && !page.contains("Implementation"),
        "{page}"
    );
}

#[test]
fn macro_return_type_is_never_a_method_owner() {
    let dir = project(&[(
        "defs.cpp",
        r#"namespace demo {

API_FN count_type task_list::remove_item(const char* name, tag& hint)
{
    auto found = items.at(index);
    used -= found.size();
    return found;
}
}
"#,
    )]);
    let result = run(&dir, "task_list::remove_item", &[]);
    assert!(
        result.contains("used -= found.size()") && !result.contains("Implementation"),
        "{result}"
    );
    let other = run(&dir, "count_type::remove_item", &[]);
    assert!(
        !other.contains("Implementation") && !other.contains("Candidate"),
        "{other}"
    );
}

#[test]
fn compact_a_large_caller_before_adding_overload_choices() {
    let padding = "  work();\n".repeat(300);
    let caller = format!("void run(int id) {{\n{padding}  Queue::poll(id);\n{padding}}}\n");
    let dir = project(&[
        ("queue.cpp", "class Queue {\n  bool poll(int id) { return id > 71; }\n  bool poll(float f) { return f > 85; }\n};\n"),
        ("runner.cpp", &caller),
    ]);
    for format in ["outline", "outline-xml"] {
        let answer = run(
            &dir,
            "Queue::poll",
            &["--format", format, "--max-tokens", "500"],
        );
        for line in ["Queue::poll(id)", "poll(int id)", "poll(float f)"] {
            assert_eq!(answer.matches(line).count(), 1, "{answer}");
        }
        assert!(answer.matches("work();").count() < 10, "{answer}");
    }
}

#[test]
fn broken_external_bodies_do_not_verify_the_inline_sibling() {
    let dir = project(&[("queue.cpp", "struct Queue {\n  bool poll() { return ready(); }\n  bool poll(int id);\n};\nbool Queue::poll(int id) { return +; }\n")]);
    let page = run(&dir, "Queue::poll", &[]);
    assert!(
        !page.contains("Implementation") && page.contains("Queue::poll(int"),
        "{page}"
    );
}

#[test]
fn nested_broken_declaration_does_not_become_a_candidate() {
    let dir = project(&[("list.cpp", "void outer() {\n\nAPI_FN count_type task_list::remove_item(int key)\n{\n  auto size = items.at(key);\n  return size;\n}\n}\n")]);
    let answer = run(&dir, "task_list::remove_item", &[]);
    assert!(
        !answer.contains("Implementation") && !answer.contains("Candidate"),
        "{answer}"
    );
}

#[test]
fn compound_preview_pages_keep_literal_calls_before_stem_matches() {
    let dir = project(&[
        ("registry-inl.h", "LIB_BEGIN\nnamespace cache {\n\ntemplate<typename T>\nAPI bool Store<T>::find_entry(const T &key) {\n  auto slot = probe_slot(key);\n  if (slot == nullptr) return false;\n  return slot->valid();\n}\n}\nLIB_END\n"),
        ("index.h", "struct Index { bool find_entry(int key); };\n"),
        ("touch.cpp", "void touch(Index& index) { index.find_entry(47); }\n"),
        ("other.cpp", "void find_things(int entry) { other(entry); }\n"),
    ]);
    let next = || run(&dir, "find_entry", &["--session", "find-entry"]);
    let page = next();
    for line in [
        "return slot->valid()",
        "bool find_entry(int key)",
        "index.find_entry(47)",
    ] {
        assert!(page.contains(line), "{page}");
    }
    assert!(!page.contains("other(entry)"), "{page}");
    let tail = next();
    assert!(
        tail.contains("other(entry)") && !tail.contains("slot->valid()"),
        "{tail}"
    );
    assert!(!next().contains("File: "));
    let explicit = run(&dir, "find_entry", &["--max-results", "10"]);
    assert!(explicit.contains("other(entry)"), "{explicit}");
}

#[test]
fn a_private_type_can_be_the_owner_of_a_method() {
    let dir = project(&[("state.ts","export class _State {\n  transition(n: number) {\n    const i = n * 17;\n    return i + 41;\n  }\n}\n")]);
    let answer = run(&dir, "_State.transition", &[]);
    assert!(
        answer.contains("const i = n * 17") && answer.contains("return i + 41"),
        "{answer}"
    );
    let quoted = run(&dir, "\"_State.transition\"", &[]);
    assert!(!quoted.contains("return i + 41"), "{quoted}");
}

#[test]
fn dynamic_registration_only_previews_the_original_declaration() {
    let body = "class Gauge {\n  scale(n) {\n    return n * 317;\n  }\n}\n";
    for (file, install) in [
        (
            "gauge.js",
            "register(k => { Gauge.prototype[k] = function() { return 81; }; });",
        ),
        (
            "gauge.ts",
            "register((k: string) => { Gauge.prototype[k] = () => 81; });",
        ),
        (
            "gauge.js",
            "register(function(entry) { methods[entry.key] = () => 81; });",
        ),
        (
            "gauge.js",
            "register(pair => { methods[pair[0]] = () => 81; });",
        ),
    ] {
        let source = format!("{body}const methods = Gauge.prototype;\n{install}\n");
        let dir = project(&[
            (file, &source),
            ("notes.md", "Gauge.scale handles numbers\n"),
        ]);
        let page = run(&dir, "Gauge.scale", &["--session", "dynamic"]);
        assert!(
            page.contains("return n * 317")
                && page.contains("owner unverified")
                && page.contains("handles numbers")
                && !page.contains("Implementation"),
            "{file} {install}\n{page}"
        );
        let later = run(&dir, "Gauge.scale", &["--session", "dynamic"]);
        assert!(!later.contains("return n * 317"), "{later}");
        let exact = run(&dir, "Gauge.scale", &["--exact"]);
        assert!(
            !exact.contains("return n * 317") && exact.contains("handles numbers"),
            "{exact}"
        );
        for change in [
            "methods.scale = other;",
            "delete methods[key];",
            "Gauge = Other;",
            "methods['scale'] = () => 61;",
        ] {
            let stale = format!("{source}{change}\n");
            let dir = project(&[(file, &stale)]);
            let page = run(&dir, "Gauge.scale", &[]);
            assert!(
                !page.contains("return n * 317"),
                "{file} {install} {change}\n{page}"
            );
        }
    }
}

#[test]
fn known_or_modified_keys_are_not_dynamic_registrations() {
    for install in [
        "register(k => { k = 'scale'; methods[k] = () => 0; });",
        "register(k => { k.key = 'scale'; methods[k.key] = () => 0; });",
        "register(k => { Gauge = Other; Gauge.prototype[k] = () => 0; });",
        "register(k => { delete methods[k]; });",
        "register(k => { methods[k]++; });",
        "register(k => { methods['scale'] = () => 0; });",
        "register((k = 'scale') => { methods[k] = () => 0; });",
        "const key = 'scale'; register(k => { methods[key] = () => 0; });",
        "const ctor = Gauge; register(k => { ctor[k] = () => 0; });",
        "['scale'].forEach(k => { methods[k] = () => 0; });",
        r"['\x73cale'].forEach(k => { methods[k] = () => 0; });",
        r"['sc\u0061le'].forEach(k => { methods[k] = () => 0; });",
    ] {
        let src=format!("class Gauge {{\n  scale(n) {{ return n * 317; }}\n}}\nconst methods = Gauge.prototype;\n{install}\n");
        let dir = project(&[("gauge.js", &src)]);
        let page = run(&dir, "Gauge.scale", &[]);
        assert!(!page.contains("return n * 317"), "{install}\n{page}");
    }
}

#[test]
fn named_instance_replacements_hide_the_stale_declaration() {
    let src="class Gauge {\n  constructor() { const key = 'scale'; this[key] = replacement; }\n  scale(n) {\n    return n * 317;\n  }\n}\n";
    let dir = project(&[("meter.js", src)]);
    let page = run(&dir, "Gauge.scale", &[]);
    assert!(!page.contains("return n * 317"), "{page}");
}

#[test]
fn instance_writes_allow_an_unverified_declaration_but_never_prove_dispatch() {
    for store in [
        "this[key] = value",
        r"this[key] = value; log('\n')",
        "this [key] = value",
        "(this)[key] = value",
        "this['scale'] = value",
        "this.scale = value",
        "delete this[key]",
        "this[key]++",
        "++this[key]",
    ] {
        let src=format!("class Gauge {{\n  update(key, value) {{ {store}; }}\n  scale(n) {{\n    return n * 317;\n  }}\n}}\n");
        let dir = project(&[("meter.js", &src)]);
        let result = run(&dir, "Gauge.scale", &[]);
        assert!(!result.contains("Implementation"), "{store}\n{result}");
        assert_eq!(
            result.contains("return n * 317"),
            store.contains("[key] ="),
            "{store}\n{result}"
        );
    }
}
