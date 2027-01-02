//! Selection across copies must preserve pagination and different implementations.
use std::{fs, path::Path, process::Command};

const TYPE: &str = r#"class MessageQueue {
  constructor(items) {
    this.items = items;
    this.flush();
  }
  flush() {
    const next = this.items.shift();
    while (this.items.length > 0) {
      this.emit(next);
      this.items.pop();
    }
    return this.items;
  }
  emit(next) { console.log(next); }
}"#;

fn bundle(code: &str) -> String {
    format!(
        r#"(function(factory) {{
  if (typeof define === 'function' && define.amd) define(factory);
  else module.exports = factory();
}})(function() {{
{code}
return MessageQueue;
}});
"#
    )
}

fn page(root: &Path, query: &str, cap: &str) -> String {
    let run = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root)
        .env("HOME", root)
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args([
            "search",
            query,
            ".",
            "--session",
            "copies",
            "--max-tokens",
            cap,
            "--allow-tests",
        ])
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    String::from_utf8(run.stdout).unwrap()
}

#[test]
fn exact_class_twins_use_source_first_and_keep_the_bundle_on_continuation() {
    for cap in ["2000", "5000"] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.js"), bundle(TYPE)).unwrap();
        fs::write(dir.path().join("src.js"), format!("export default {TYPE}")).unwrap();
        let query = "MessageQueue flush items";
        let first = page(dir.path(), query, cap);
        assert!(
            first.contains("src.js") && !first.contains("/a.js") && first.contains("flush() {"),
            "{first}"
        );
        let more = page(dir.path(), query, cap);
        assert!(
            more.contains("a.js") && more.contains("flush() {"),
            "{more}"
        );
    }
}

#[test]
fn shared_methods_do_not_imply_shared_classes() {
    for code in [
        bundle(&TYPE.replace("this.items = items;", "this.items = items.slice();")),
        format!("export default {TYPE}"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.js"), code).unwrap();
        fs::write(dir.path().join("src.js"), format!("export default {TYPE}")).unwrap();
        let result = page(dir.path(), "MessageQueue flush items", "2500");
        assert!(
            result.contains("a.js") && result.contains("src.js"),
            "{result}"
        );
    }
}

#[test]
fn bundle_only_implementations_are_still_retrieved() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a.js"), bundle(TYPE)).unwrap();
    let result = page(dir.path(), "MessageQueue flush items", "2500");
    assert!(
        result.contains("a.js") && result.contains("flush() {"),
        "{result}"
    );
}

#[test]
fn a_compacted_constructor_retains_explicit_base_initialization() {
    for ext in ["js", "ts"] {
        let dir = tempfile::tempdir().unwrap();
        let attrs = (0..90)
            .map(|i| format!("    this.field{i} = {i};\n"))
            .collect::<String>();
        let src=format!("export class Inbox extends Collection {{\n  constructor(opts) {{\n    super({{\n      enabled: opts.enabled,\n      retries: 3\n    }});\n{attrs}  }}\n}}");
        fs::write(dir.path().join(format!("inbox.{ext}")), src).unwrap();
        let result = page(dir.path(), "Inbox.constructor", "2000");
        assert!(
            result.contains("super({")
                && result.contains("enabled: opts.enabled")
                && result.contains("retries: 3"),
            "{result}"
        );
        assert!(!result.contains("this.field50 ="), "{result}");
    }
}

#[test]
fn a_bundle_can_indent_code_but_must_preserve_multiline_literals() {
    for literal in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let class = if literal {
            TYPE.replace("return this.items;", "return `first\nsecond`;")
        } else {
            TYPE.to_owned()
        };
        let indented = class.replace('\n', "\n    ");
        fs::write(dir.path().join("a.js"), bundle(&indented)).unwrap();
        fs::write(dir.path().join("src.js"), format!("export default {class}")).unwrap();
        let result = page(dir.path(), "MessageQueue flush items", "2500");
        assert!(result.contains("src.js"), "{result}");
        assert_eq!(result.contains("a.js"), literal, "{result}");
    }
}
