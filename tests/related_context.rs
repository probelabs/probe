//! Related source is a separate read. It may omit only delivered rows.
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

fn run(path: &Path, prior: &[&str], extra: &[&str]) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(path)
        .env("HOME", path)
        .env_remove("PROBE_SESSION_ID")
        .args(["related", "open close", ".", "--after-stdin"])
        .args(extra)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(prior).unwrap())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}
const START:&str="Pattern: open close\n---\nFile: io.py\n   1 def open():\n   2     return prepare()\n   4 def close():\n   5     return prepare()\n";
const CODE: &str = "def open():
    return prepare()

def close():
    return prepare()

def prepare():
    if ready:
        return 42
    return 33
";

#[test]
fn same_scope_omits_only_verified_rows_and_detects_changed_text() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("io.py");
    fs::write(&file, CODE).unwrap();
    let read="Probe version: 0.6.0\nFile: io.py\nLines: 7-9\nType: range\n```python\ndef prepare():\n    if ready:\n        return 42\n```\n";
    let suffix = run(dir.path(), &[START, read], &[]);
    assert!(suffix.contains("return 33"), "{suffix}");
    assert!(
        !suffix.contains("prepare") && !suffix.contains("return 42"),
        "{suffix}"
    );
    fs::write(file, CODE.replace("        return 42", "    return 43")).unwrap();
    let changed = run(dir.path(), &[START, read], &["--shared-only"]);
    assert!(changed.contains("return 43"), "{changed}");
    assert!(run(dir.path(), &["---\nFile: ../io.py\n1 def open():"], &[]).is_empty());
}

#[test]
fn no_discovery_from_ignored_test_or_linked_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("io.py"), CODE).unwrap();
    let extra = CODE.replace("42", "12345678");
    fs::write(root.join("test_io.py"), &extra).unwrap();
    fs::write(root.join("hidden.py"), &extra).unwrap();
    fs::write(root.join(".gitignore"), "hidden.py\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join("hidden.py"), root.join("indirect.py")).unwrap();
    let page = run(root, &[START], &[]);
    assert!(
        page.contains("return 42") && !page.contains("12345678"),
        "{page}"
    );
    let full = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root)
        .env("HOME", root)
        .args(["related", "open close"])
        .output()
        .unwrap();
    let text = String::from_utf8(full.stdout).unwrap();
    assert!(
        full.status.success() && text.contains("def open") && !text.contains("12345678"),
        "{text}"
    );
}

#[test]
fn malformed_extract_and_query_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("io.py"), CODE).unwrap();
    let broken = "File: io.py\nLines: 7-90\nType: range\n```py\n     1 def open():";
    assert!(run(dir.path(), &[START, broken], &[]).is_empty());
    for q in ["only", "one one", "one\ntwo", "x file:secret"] {
        let output = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .args(["related", q])
            .output()
            .unwrap();
        assert!(
            !output.status.success() && output.stdout.is_empty(),
            "{q:?}"
        );
    }
}

#[test]
fn related_caps_whole_reply_and_keeps_numbered_rows() {
    let dir = tempfile::tempdir().unwrap();
    let long = format!(
        "{CODE}{}",
        "    very_long_operation(data, key, value, timestamps, weights)\n".repeat(88)
    );
    fs::write(dir.path().join("io.py"), long).unwrap();
    let page = run(dir.path(), &[START], &["--max-tokens", "256"]);
    assert!(
        page.contains("return 42") && page.ends_with("... (token limit)\n"),
        "{page}"
    );
    assert!(
        tiktoken_rs::cl100k_base()
            .unwrap()
            .encode_ordinary(&page)
            .len()
            <= 256
    );
}

#[test]
fn focused_graph_history_skips_unchanged_rows_but_keeps_reindentation() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("io.py");
    fs::write(&file, CODE).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("PROBE_SESSION_ID")
        .args(["search", "--graph", "open close", ".", "--graph-file=io.py"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let page = String::from_utf8(out.stdout).unwrap();
    assert!(page.contains("9         return 42"), "{page}");
    assert!(run(dir.path(), &[&page], &["--shared-only"]).is_empty());

    fs::write(&file, CODE.replace("return 42", "    return 42")).unwrap();
    let extra = run(dir.path(), &[&page], &["--shared-only"]);
    assert!(extra.contains("   9             return 42"), "{extra}");
    assert!(!extra.contains("return prepare()") && !extra.contains("return 33"));
    assert!(run(dir.path(), &[&page, &extra], &["--shared-only"]).is_empty());
}

#[test]
fn a_column_zero_supplement_does_not_hide_a_later_indent_edit() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("io.js");
    let source = |spaces: &str| {
        format!(
            "function open() {{ return prepare(); }}\nfunction close() {{ return prepare(); }}\n{spaces}function prepare() {{ return 1; }}\n"
        )
    };
    fs::write(&file, source("  ")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .args(["related", "open close", "."])
        .output()
        .unwrap();
    assert!(out.status.success());
    let first = String::from_utf8(out.stdout).unwrap();
    assert!(first.contains("3   function prepare()"), "{first}");
    fs::write(&file, source("")).unwrap();
    let second = run(dir.path(), &[&first], &["--shared-only"]);
    assert!(second.contains("   3 function prepare()"), "{second}");
    fs::write(&file, source("    ")).unwrap();
    let third = run(dir.path(), &[&first, &second], &["--shared-only"]);
    assert!(third.contains("   3     function prepare()"), "{third}");
}

#[test]
fn changed_python_indentation_is_new_evidence() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("io.py"), CODE).unwrap();
    for stale in [
        "File: io.py\n   8     if ready:\n   9     return 42\n",
        "File: io.py\n8        if ready:\n9        return 42\n",
        "File: io.py\nLines: 9-9\nType: range\n```python\nreturn 42\n```\n",
    ] {
        let suffix = run(dir.path(), &[START, stale], &[]);
        assert!(suffix.contains("   9         return 42"), "{suffix}");
    }
}

#[test]
fn sibling_state_stays_inside_its_owner_and_skips_python_docstrings() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("io.py"),
        r#"class Reader:
    def __init__(self):
        """This is only documentation."""
        self.buffer = "initial"
    def open(self):
        return self.buffer
    def close(self):
        self.buffer = None
    def current(self):
        return self.buffer or "reset"

class Other:
    def __init__(self):
        self.buffer = "unrelated"
"#,
    )
    .unwrap();
    let prior="File: io.py\n   5 def open(self):\n   6         return self.buffer\n   7 def close(self):\n   8         self.buffer = None\n";
    let suffix = run(dir.path(), &[prior], &[]);
    assert!(
        suffix.contains("initial") && suffix.contains("reset"),
        "{suffix}"
    );
    assert!(
        !suffix.contains("unrelated") && !suffix.contains("documentation"),
        "{suffix}"
    );
}

#[test]
fn singleton_methods_connect_to_local_constructors_and_calls() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("io.rb"),
        r#"class Setup
  def self.open(input)
    Record.new(normalize(input))
  end
  def self.close
    nil
  end
  def self.normalize(value)
    value.strip
  end
end
class Record
  def initialize(number)
    @number = number.to_i
  end
end
class Other
  def initialize(number)
    @other = number.to_s
  end
end
"#,
    )
    .unwrap();
    let prior="File: io.rb\n   2 def self.open(input)\n   3     Record.new(normalize(input))\n   5 def self.close\n";
    let suffix = run(dir.path(), &[prior], &[]);
    assert!(
        suffix.contains("number.to_i") && suffix.contains("value.strip"),
        "{suffix}"
    );
    assert!(!suffix.contains("number.to_s"), "{suffix}");
}

#[test]
fn only_explicit_instance_fields_can_link_javascript_methods() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("io.js"),
        r#"class Slot {
  open(x) {
    this.ready = x;
  }
  close() {
    this.ready = false;
  }
  available() {
    return !!this.ready;
  }
  unrelated(other) {
    return other.ready;
  }
}
"#,
    )
    .unwrap();
    let prior="File: io.js\n   2 open(x) {\n   3     this.ready = x;\n   5 close() {\n   6     this.ready = false;\n";
    let suffix = run(dir.path(), &[prior], &[]);
    assert!(
        suffix.contains("!!this.ready") && !suffix.contains("other.ready"),
        "{suffix}"
    );
}

fn rust_receipt(name: &str, source: &str) -> String {
    let mut receipt = format!("Pattern: open close\n---\nFile: {name}\n");
    for (n, line) in source.lines().enumerate() {
        if line.starts_with("fn ") {
            receipt.push_str(&format!("{:4} {line}\n", n + 1));
        }
    }
    receipt
}

#[test]
fn displayed_call_and_compact_table_follow_explicit_macro_imports() {
    let dir = tempfile::tempdir().unwrap();
    let code="#[macro_use] mod rules;\nstatic ALLOWED: [bool;2] = create!();\nfn accepts() -> bool { ALLOWED[1] }\nfn open() { advance!(); accepts(); }\nfn close() {}\n";
    fs::write(dir.path().join("lib.rs"), code).unwrap();
    let definitions="macro_rules! create { () => { [true,false] } }\nmacro_rules! advance { () => { run_step() } }\nmacro_rules! noise { () => { other() } }\nfn private_detail() {}\n";
    fs::write(dir.path().join("rules.rs"), definitions).unwrap();
    let prior = rust_receipt("lib.rs", code);
    let reply = run(dir.path(), &[&prior], &[]);
    for marker in [
        "static ALLOWED",
        "macro_rules! create",
        "macro_rules! advance",
    ] {
        assert_eq!(reply.matches(marker).count(), 1, "{reply}");
    }
    assert!(
        !reply.contains("noise") && !reply.contains("private_detail"),
        "{reply}"
    );
    let shared = run(dir.path(), &[&prior], &["--shared-only"]);
    assert!(
        shared.contains("static ALLOWED") && !shared.contains("rules.rs"),
        "{shared}"
    );
    let already="Pattern: create\n---\nFile: rules.rs\n   1 macro_rules! create { () => { [true,false] } }\n";
    let more = run(dir.path(), &[&prior, already], &["--shared-only"]);
    assert!(
        !more.contains("macro_rules! create") && more.contains("macro_rules! advance"),
        "{more}"
    );
}

#[test]
fn inherit_only_from_an_explicit_parent_in_textual_order() {
    let dir = tempfile::tempdir().unwrap();
    let code = "fn open() { finish!(); }\nfn close() {}\n";
    fs::write(dir.path().join("reader.rs"), code).unwrap();
    let prior = rust_receipt("reader.rs", code);
    let target = dir.path().join("rules.rs");
    fs::write(&target, "macro_rules! finish { () => { end_read() } }").unwrap();
    let parent = dir.path().join("lib.rs");
    for header in [
        "mod reader;\n#[macro_use] mod rules;",
        "#[macro_use] mod rules;\nmod other;",
        "#[macro_use] #[path=\"alt.rs\"] mod rules;\nmod reader;",
        "#[macro_use] mod rules;\n#[path=\"alt.rs\"] mod reader;",
        "mod rules;\nmod reader;",
    ] {
        fs::write(&parent, header).unwrap();
        let out = run(dir.path(), &[&prior], &[]);
        assert!(!out.contains("end_read"), "{header}\n{out}");
    }
    fs::write(&parent, "#[macro_use] mod rules;\nmod reader;").unwrap();
    assert!(run(dir.path(), &[&prior], &[]).contains("end_read"));
    assert!(!run(dir.path(), &[&prior], &["--shared-only"]).contains("end_read"));
    fs::create_dir(dir.path().join("rules")).unwrap();
    fs::write(
        dir.path().join("rules/mod.rs"),
        "macro_rules! finish { () => { end_read() } }",
    )
    .unwrap();
    assert!(!run(dir.path(), &[&prior], &[]).contains("end_read"));
}

#[test]
fn macro_edges_require_unqualified_syntax_and_one_prior_definition() {
    let dir = tempfile::tempdir().unwrap();
    let def = "macro_rules! wrap { () => { edge_marker() } }";
    for (decl, body, after, expected) in [
        (def, "wrap!();", "", true),
        (def, "item.wrap(); wrap();", "", false),
        (def, "other::wrap!();", "", false),
        (def, "let _ = \"wrap!()\";", "", false),
        ("", "wrap!();", def, false),
        (def, "wrap!();", def, false),
        (
            "#[cfg(unix)]\nmacro_rules! wrap { () => { edge_marker() } }",
            "wrap!();",
            "",
            false,
        ),
        (
            "macro_rules! wrap { () => { #[test] fn edge_marker() {} } }",
            "wrap!();",
            "",
            false,
        ),
    ] {
        let code = format!("{decl}\nfn open() {{ {body} }}\nfn close() {{}}\n{after}\n");
        fs::write(dir.path().join("lib.rs"), &code).unwrap();
        let reply = run(dir.path(), &[&rust_receipt("lib.rs", &code)], &[]);
        assert_eq!(reply.contains("edge_marker"), expected, "{code}\n{reply}");
    }
}

#[cfg(unix)]
#[test]
fn macro_modules_do_not_override_walker_exclusions() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let code = "#[macro_use] mod rules;\nfn open(){ acquire!(); }\nfn close() {}\n";
    fs::write(dir.path().join("lib.rs"), code).unwrap();
    let receipt = rust_receipt("lib.rs", code);
    let content = "macro_rules! acquire { () => { forbidden() } }";
    let src = outside.path().join("rules.rs");
    let target = dir.path().join("rules.rs");
    fs::write(&src, content).unwrap();
    std::os::unix::fs::symlink(&src, &target).unwrap();
    assert!(!run(dir.path(), &[&receipt], &[]).contains("forbidden"));
    fs::remove_file(&target).unwrap();
    fs::write(&target, content).unwrap();
    fs::write(dir.path().join(".ignore"), "rules.rs\n").unwrap();
    assert!(!run(dir.path(), &[&receipt], &[]).contains("forbidden"));
}

#[test]
fn skip_shadowed_or_mixed_line_macros_from_external_modules() {
    let dir = tempfile::tempdir().unwrap();
    let code = "fn open() { step!(); }\nfn close() {}\n";
    fs::write(dir.path().join("reader.rs"), code).unwrap();
    let prior = rust_receipt("reader.rs", code);
    for (shadow, tail) in [
        ("macro_rules! step { () => { 3 } }", ""),
        ("", " fn extra() { unrelated(); }"),
    ] {
        fs::write(
            dir.path().join("lib.rs"),
            format!("#[macro_use] mod helpers;\n{shadow}\nmod reader;"),
        )
        .unwrap();
        fs::write(
            dir.path().join("helpers.rs"),
            format!("macro_rules! step {{ () => {{ wrong() }} }}{tail}"),
        )
        .unwrap();
        let reply = run(dir.path(), &[&prior], &[]);
        assert!(!reply.contains("helpers.rs"), "{reply}");
    }
}

#[test]
fn several_macros_leave_room_for_direct_callees() {
    let dir = tempfile::tempdir().unwrap();
    let mut code = String::new();
    for name in ["alpha", "beta", "gamma", "delta"] {
        code.push_str(&format!(
            "macro_rules! {name} {{ () => {{\n{} }} }}\n",
            "work();\n".repeat(28)
        ));
    }
    code.push_str(
        "fn open() { alpha!(); beta!(); gamma!(); delta!(); handoff(); }\nfn close() {}\n",
    );
    let prior = rust_receipt("lib.rs", &code);
    code.push_str("fn handoff() { transfer(); }\n");
    fs::write(dir.path().join("lib.rs"), code).unwrap();
    let reply = run(dir.path(), &[&prior], &[]);
    assert!(
        reply.contains("macro_rules! alpha") && reply.contains("transfer()"),
        "{reply}"
    );
    assert_eq!(reply.matches("work();").count(), 28, "{reply}");
}

#[test]
fn a_loop_receiver_must_come_from_the_initialized_collection() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let store = "class Bucket:\n    def open(self):\n        return 947\n";
    fs::write(root.join("storage.py"), store).unwrap();
    let src = "class Service:
    def __init__(self, config):
        self.buckets = [storage.Bucket(c) for c in config]
    def open(self):
        for bucket in self.buckets:
            bucket.open()
    def close(self):
        self.open()
";
    let check = |text: &str| {
        fs::write(root.join("service.py"), text).unwrap();
        let mut receipt = String::from("Pattern: open close\n---\nFile: service.py\n");
        for (i, line) in text.lines().enumerate().skip(3) {
            receipt.push_str(&format!("{:4} {line}\n", i + 1));
        }
        assert!(!run(root, &[&receipt], &["--shared-only"]).contains("947"));
        run(root, &[&receipt], &[])
    };
    assert!(check(src).contains("947"));
    for s in [
        src.replace("in self.buckets", "in self.others"),
        src.replace("bucket.open()", "bucket = other\n            bucket.open()"),
        src.replace("storage.Bucket", "unrelated.Bucket"),
        src.replace("self.buckets =", "self.buckets +="),
        src.replace("self, config", "self, storage, config"),
        src.replace("def open(self):", "def open(self, candidate):")
            .replace("bucket.open()", "candidate.open()"),
        src.replace("self.open()", "self.buckets = []\n        self.open()"),
    ] {
        assert!(!check(&s).contains("947"), "{s}");
    }
}

#[test]
fn an_instance_field_does_not_describe_a_static_or_nested_receiver() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("store.js"),
        "class Store {\n open() { return 947; }\n}\n",
    )
    .unwrap();
    let check = |init: &str, call: &str| {
        let src=format!("class Service {{\n constructor(config) {{\n   {init} }}\n {call}\n close() {{ this.open() }}\n}}\n");
        fs::write(root.join("service.js"), &src).unwrap();
        let prior=format!("Pattern: open close\n---\nFile: service.js\n   4  {call}\n   5  close() {{ this.open() }}\n");
        run(root, &[&prior], &[])
    };
    let init = "this.store = new Store(config);";
    let call = "open() { return this.store.open() }";
    assert!(check(init, call).contains("947"));
    assert!(!check(init, &format!("static {call}")).contains("947"));
    assert!(!check(
        init,
        "open() { function next() { return this.store.open() } }"
    )
    .contains("947"));
    assert!(!check("this.store += new Store(config);", call).contains("947"));
}

#[test]
fn graph_search_is_a_standalone_read_with_the_same_caps_and_paths() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/io.py"), CODE).unwrap();
    for root in [".", "src"] {
        for opts in [&[][..], &["--max-tokens", "256"], &["--max-tokens", "5000"]] {
            let capture = |mode: &[&str]| {
                let out = Command::new(env!("CARGO_BIN_EXE_probe"))
                    .current_dir(dir.path())
                    .env("HOME", dir.path())
                    .args(mode)
                    .args(["open close", root])
                    .args(opts)
                    .output()
                    .unwrap();
                assert!(
                    out.status.success(),
                    "{}",
                    String::from_utf8_lossy(&out.stderr)
                );
                String::from_utf8(out.stdout).unwrap()
            };
            let expected = capture(&["related"]);
            assert!(expected.contains("return 42"));
            assert_eq!(capture(&["search", "--graph"]), expected);
        }
    }
}

#[test]
fn graph_search_never_ignores_constraints_or_uses_a_page_session() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("io.py"), CODE).unwrap();
    for extra in [
        &["--ignore", "*.py"][..],
        &["--language", "go"],
        &["--allow-tests"],
        &["--session", "trial"],
        &["--format", "json"],
        &["--max-results", "1"],
        &["--max-tokens", "255"],
        &[".", "."],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .args(["search", "--graph", "open close"])
            .args(extra)
            .output()
            .unwrap();
        assert!(!out.status.success() && out.stdout.is_empty(), "{extra:?}");
    }
}

#[test]
fn graph_flag_handles_default_root_and_rejects_operators_and_parent_flags() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("io.py"), CODE).unwrap();
    let capture = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .args(args)
            .output()
            .unwrap()
    };
    let good = capture(&["search", "open close", "--graph"]);
    assert!(good.status.success());
    assert!(String::from_utf8(good.stdout)
        .unwrap()
        .contains("return 42"));
    for args in [
        &["search", "--graph", "open OR close"][..],
        &["search", "--graph", "123 close"],
        &["--ignore", "*.py", "search", "--graph", "open close"],
    ] {
        let out = capture(args);
        assert!(!out.status.success() && out.stdout.is_empty(), "{args:?}");
    }
}
