use std::{fs, process::Command};

const SOURCE: &str = r#"class Ledger
  def register_field!(key)
    return if @fields.key?(key)
    setter = make_writer(key)
    @fields[key] = setter
  end

  private def dispatch_write(name, value)
    if value
      assign_field!(name, value)
    end
  end

  def []=(key, value)
    register_field!(key)
    @values[key] = value
  end
  alias_method :assign_field!, :[]=
end
"#;

fn search(code: &str, args: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("ledger.rb"), code).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args([
            "search",
            "Ledger dispatch_write register_field setter",
            ".",
            "--format",
            "outline",
        ])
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
fn alias_declaration_connects_shown_methods_once() {
    let out = search(SOURCE, &[]);
    for line in [
        "assign_field!(name, value)",
        "def register_field!(key)",
        "@values[key] = value",
        "alias_method :assign_field!, :[]=",
    ] {
        assert_eq!(out.matches(line).count(), 1, "{out}");
    }
    let limited = search(SOURCE, &["--max-results", "2"]);
    assert!(!limited.contains("alias_method"), "{limited}");
}

#[test]
fn do_not_resolve_conditional_dynamic_or_conflicting_aliases() {
    for replacement in [
        "alias_method :assign_field!, :[]= if enabled",
        "alias_method :assign_field!, :[]=\n  undef assign_field!",
        "alias_method :assign_field!, :[]=\n  undef :assign_field!",
        "alias_method selected_name, :[]=",
        "alias_method :assign_field!, :[]=\n  alias_method selected_name, :alternate",
        "class << self\n    alias_method :assign_field!, :[]=\n  end",
        "self.alias_method :assign_field!, :[]=",
        "alias_method :assign_field!, selected_target",
        "alias_method :assign_field!, :[]=\n  alias_method :assign_field!, :alternate",
        "alias_method :assign_field!, :[]=\n  def assign_field!(key, value)\n    fallback(key, value)\n  end",
    ] {
        let out = search(&SOURCE.replace("alias_method :assign_field!, :[]=", replacement), &[]);
        assert!(!out.contains("alias_method"), "{out}");
    }
}

#[test]
fn unrelated_receivers_do_not_supply_a_link() {
    for name in [
        "assign_field!(name, value)",
        "register_field!(key)\n    @values",
    ] {
        let out = search(&SOURCE.replace(name, &format!("other.{name}")), &[]);
        assert!(!out.contains("alias_method"), "{out}");
    }
}
