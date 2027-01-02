//! A factory and a named type can expose behavior in methods that have
//! no lexical hits. Only the selected type should supply those methods.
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
            "types",
        ])
        .args(flags)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

const AUDIT: &str = r#"class AuditTrail:
    def __init__(self, target):
        if target is None:
            raise ValueError("target missing")
        self.target = target
        self._records = {}

    def label(self):
        return self.target.label

    def put(self, key, value):
        self._records[key] = value

    def entries(self):
        return self._records

def collect_changes(source):
    trail = AuditTrail(source)
    source.visit(trail)
    return trail.entries()
"#;

#[test]
fn a_constructed_adapter_keeps_the_accessor_and_the_field_it_exposes() {
    let dir = fixture(&[("audit.py", AUDIT)]);
    let page = search(&dir, "collect_changes AuditTrail", &[]);
    for expected in [
        "trail = AuditTrail(source)",
        "return trail.entries()",
        "raise ValueError(\"target missing\")",
        "self._records = {}",
        "self._records[key] = value",
        "return self._records",
    ] {
        assert!(page.contains(expected), "missing {expected} in {page}");
    }
}

fn assert_unrelated_trail(source: &str) {
    let dir = fixture(&[("audit.py", source)]);
    let page = search(&dir, "collect_changes AuditTrail", &[]);
    assert!(page.contains("return trail.entries()"), "{page}");
    assert!(!page.contains("target missing"), "{page}");
    assert!(!page.contains("self._records"), "{page}");
}

#[test]
fn a_python_local_can_hide_a_class_in_the_same_module() {
    for (original, replacement) in [
        (
            "collect_changes(source)",
            "collect_changes(source, AuditTrail)",
        ),
        ("trail =", "AuditTrail = source.type\n    trail ="),
        ("trail =", "from other import AuditTrail\n    trail ="),
        ("trail = AuditTrail", "trail = source.AuditTrail"),
    ] {
        assert_unrelated_trail(&AUDIT.replace(original, replacement));
    }
}

#[test]
fn a_second_class_with_no_methods_still_rebinds_the_name() {
    let source = AUDIT.replace(
        "def collect_changes",
        "class AuditTrail:\n    pass\n\ndef collect_changes",
    );
    assert_unrelated_trail(&source);
}

#[test]
fn a_module_assignment_can_replace_a_constructor() {
    for assignment in [
        "AuditTrail = replacement",
        "if enabled:\n    AuditTrail = replacement",
    ] {
        let source = AUDIT.replace(
            "def collect_changes",
            &format!("{assignment}\n\ndef collect_changes"),
        );
        assert_unrelated_trail(&source);
    }
}

#[test]
fn a_nested_type_is_not_in_scope_for_a_module_level_factory() {
    let (class, factory) = AUDIT.split_once("\n\ndef collect_changes").unwrap();
    let indented = class.replace('\n', "\n    ");
    let source = format!("class Wrapper:\n    {indented}\n\ndef collect_changes{factory}");
    assert_unrelated_trail(&source);
}

const GATE_QUERY: &str = "makeGate RateGate";
const GATE_TS: &str = "class RateGate {
  private readonly active: boolean;
  private count = 0;

  constructor(rate: number) {
    this.active = rate > 0;
  }

  next(): number {
    if (!this.active) {
      return -1;
    }
    this.count += 1;
    return this.count;
  }
}

export function makeGate(rate: number) {
  return new RateGate(rate);
}
";

#[test]
fn a_visible_constructor_still_needs_the_method_that_checks_its_flag() {
    let test_copy = GATE_TS
        .replace("rate > 0", "rate > 2534")
        .replace("-1", "-2534");
    let dir = fixture(&[("gate.ts", GATE_TS), ("gate.test.ts", &test_copy)]);
    let page = search(&dir, GATE_QUERY, &[]);
    assert!(!page.contains("gate.test.ts"), "{page}");
    assert!(!page.contains("2534"), "{page}");
    for expected in [
        "return new RateGate(rate)",
        "this.active = rate > 0",
        "if (!this.active)",
        "return -1",
        "return this.count",
    ] {
        assert!(page.contains(expected), "missing {expected} in {page}");
    }
    assert_eq!(page.matches("this.active = rate > 0").count(), 1, "{page}");
}

#[test]
fn an_explicit_result_limit_keeps_the_factory_first() {
    let dir = fixture(&[("gate.ts", GATE_TS)]);
    let page = search(&dir, GATE_QUERY, &["--max-results", "1"]);
    assert!(page.contains("Found 1 search results"), "{page}");
    assert!(page.contains("return new RateGate(rate)"), "{page}");
    assert!(!page.contains("this.active"), "{page}");
}

#[test]
fn a_sibling_method_cannot_evict_its_initializer_under_a_tight_budget() {
    let dir = fixture(&[("gate.ts", GATE_TS)]);
    let page = search(&dir, GATE_QUERY, &["--max-tokens", "70"]);
    assert!(page.contains("return new RateGate(rate)"), "{page}");
    assert!(page.contains("this.active = rate > 0"), "{page}");
}

const GATE_JS: &str = "export class RateGate {
  constructor(rate) {
    this.count = 0;
    this.active = rate > 0;
  }

  next() {
    if (!this.active) {
      return -1;
    }
    this.count += 1;
    return this.count;
  }
}
";

const FACTORY_JS: &str = "import { RateGate } from './gate.js';
export function makeGate(rate) {
  return new RateGate(rate);
}
";

#[test]
fn a_direct_import_keeps_the_implementation_in_the_other_file() {
    let dir = fixture(&[("make.js", FACTORY_JS), ("gate.js", GATE_JS)]);
    let page = search(&dir, GATE_QUERY, &[]);
    for expected in [
        "return new RateGate(rate)",
        "this.active = rate > 0",
        "if (!this.active)",
        "return this.count",
    ] {
        assert!(page.contains(expected), "missing {expected} in {page}");
    }
}

#[test]
fn a_shadowed_import_cannot_supply_the_constructor() {
    for (original, replacement) in [
        ("makeGate(rate)", "makeGate(rate, RateGate)"),
        ("makeGate(rate)", "makeGate(rate, RateGate = custom)"),
        ("makeGate(rate)", "makeGate({ RateGate, rate })"),
        ("return new", "const RateGate = rate.type;\n  return new"),
        ("return new", "return (RateGate) => new"),
    ] {
        let source = FACTORY_JS.replace(original, replacement);
        let dir = fixture(&[("make.js", &source), ("gate.js", GATE_JS)]);
        let page = search(&dir, GATE_QUERY, &[]);
        assert!(page.contains("new RateGate(rate)"), "{page}");
        assert!(!page.contains("this.active"), "{page}");
        assert!(!page.contains("this.count"), "{page}");
    }
}

#[test]
fn a_property_is_not_the_imported_class_with_the_same_name() {
    let source = FACTORY_JS.replace("new RateGate", "new rate.RateGate");
    let dir = fixture(&[("make.js", &source), ("gate.js", GATE_JS)]);
    let page = search(&dir, GATE_QUERY, &[]);
    assert!(page.contains("return new rate.RateGate(rate)"), "{page}");
    assert!(!page.contains("this.active"), "{page}");
    assert!(!page.contains("this.count"), "{page}");
}

#[test]
fn a_field_only_import_does_not_borrow_methods_from_another_module() {
    let dir = fixture(&[
        ("make.js", FACTORY_JS),
        ("gate.js", "export class RateGate {\n  active = true;\n}\n"),
        ("legacy.js", GATE_JS),
    ]);
    let page = search(&dir, GATE_QUERY, &[]);
    assert!(page.contains("return new RateGate(rate)"), "{page}");
    assert!(page.contains("active = true"), "{page}");
    assert!(!page.contains("this.active"), "{page}");
    assert!(!page.contains("this.count"), "{page}");
}

#[test]
fn competing_classes_without_a_binding_cannot_supply_an_owner() {
    let (_, factory) = FACTORY_JS.split_once('\n').unwrap();
    let other = GATE_JS.replace("rate > 0", "rate > 99");
    let dir = fixture(&[
        ("make.js", factory),
        ("gate.js", GATE_JS),
        ("legacy.js", &other),
    ]);
    let page = search(&dir, GATE_QUERY, &[]);
    assert!(page.contains("return new RateGate(rate)"), "{page}");
    assert!(!page.contains("this.active"), "{page}");
    assert!(!page.contains("this.count"), "{page}");
}

#[test]
fn a_public_alias_does_not_expose_the_private_class_with_its_export_name() {
    let source = GATE_JS.replace("export class", "class")
        + "\nexport { ActiveTrail as RateGate } from './other.js';\n";
    let dir = fixture(&[
        ("make.js", FACTORY_JS),
        ("gate.js", &source),
        ("other.js", "export class ActiveTrail { active = true; }\n"),
    ]);
    let page = search(&dir, GATE_QUERY, &[]);
    assert!(page.contains("new RateGate(rate)"), "{page}");
    assert!(!page.contains("this.active"), "{page}");
}

#[test]
fn a_wildcard_import_can_replace_the_original_class() {
    let source = AUDIT.replace(
        "def collect_changes",
        "from other import *\n\ndef collect_changes",
    );
    let dir = fixture(&[
        ("audit.py", &source),
        (
            "other.py",
            "__all__ = ['AuditTrail']\nclass AuditTrail:\n    pass\n",
        ),
    ]);
    let page = search(&dir, "collect_changes AuditTrail", &[]);
    assert!(page.contains("trail = AuditTrail(source)"), "{page}");
    assert!(!page.contains("self._records"), "{page}");
}
