//! Operator callees need a syntax site and a matching receiver.
use probe_code::search::context_graph::related;
use std::{fs, process::Command};
use tempfile::TempDir;

const RUBY: &str = r#"class Ledger
  def append(value)
    self << value
  end
  def combine(value)
    self + value
  end
  def <<(entry)
    record_entry(entry)
  end
  def +(entry)
    combine_entry(entry)
  end
  define_method(:label) { "ledger" }
end
class Other
  def <<(entry)
    unrelated_entry(entry)
  end
end
"#;

fn project(code: &str) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("ledger.rb"), code).unwrap();
    dir
}

fn prior(code: &str) -> String {
    let mut message = String::from("Pattern: append combine\n---\nFile: ledger.rb\n");
    for (i, line) in code.lines().enumerate().take(7).skip(1) {
        message.push_str(&format!("{:4} {line}\n", i + 1));
    }
    message
}

fn opening(dir: &TempDir) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .args(["search", "append combine", "."])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn ruby_instance_operators_in_the_opening_and_related_read() {
    let dir = project(RUBY);
    let opening = opening(&dir);
    let extra = related("append combine", dir.path(), 2000, &[prior(RUBY)], true).unwrap();
    for text in [&opening, &extra] {
        assert_eq!(text.matches("record_entry(entry)").count(), 1, "{text}");
        assert_eq!(text.matches("combine_entry(entry)").count(), 1, "{text}");
        assert!(!text.contains("unrelated_entry"), "{text}");
    }
    let repeated = related(
        "append combine",
        dir.path(),
        2000,
        &[prior(RUBY), extra],
        true,
    )
    .unwrap();
    assert!(!repeated.contains("record_entry(entry)"), "{repeated}");
}

#[test]
fn ruby_each_is_only_a_possible_link_for_an_explicit_related_read() {
    let code = RUBY.replace("self << value", "value.each { |item| self << item }");
    let dir = project(&code);
    let page = opening(&dir);
    assert!(page.contains("self << item"), "{page}");
    assert!(!page.contains("record_entry(entry)"), "{page}");
    let extra = related("append combine", dir.path(), 2000, &[prior(&code)], true).unwrap();
    assert!(extra.contains("record_entry(entry)"), "{extra}");
    assert!(!extra.contains("unrelated_entry"), "{extra}");
}

#[test]
fn ruby_operators_require_a_unique_method_and_direct_self() {
    for code in [
        RUBY.replace("self << value", "value << self"),
        RUBY.replace("self << value", "self.entries << value"),
        RUBY.replace("self << value", "value.instance_eval { self << value }"),
        RUBY.replace("self << value", "value.instance_exec { self << value }"),
        RUBY.replace("self << value", "value.map { self << value }"),
        RUBY.replace(
            "self << value",
            "value.each { value.each { self << value } }",
        ),
        RUBY.replace("self << value", "value # self << value"),
        RUBY.replace("def append", "def self.append"),
        RUBY.replace("def <<(entry)", "def self.<<(entry)"),
        RUBY.replace("def <<(entry)", "def <<(entry)\n  end\n  def <<(entry)"),
        RUBY.replace("def <<(entry)", "undef <<\n  def <<(entry)"),
        RUBY.replace("define_method(:label)", "define_method(:<<)"),
    ] {
        let dir = project(&code);
        let extra = related("append combine", dir.path(), 2000, &[prior(&code)], true).unwrap();
        assert!(!extra.contains("record_entry(entry)"), "{code}\n{extra}");
        assert!(!extra.contains("unrelated_entry"), "{code}\n{extra}");
    }
}

#[test]
fn ruby_bare_dispatch_requires_a_visible_same_owner_call() {
    let src = "class Ledger\n  def append(value)\n    verify_state\n  end\n  def combine(value)\n    self + value\n  end\n  def verify_state\n    raise 'closed' unless ready\n  end\nend\n";
    let dir = project(src);
    let text = related("append combine", dir.path(), 2000, &[prior(src)], true).unwrap();
    assert!(text.contains("raise 'closed'"), "{text}");
}
