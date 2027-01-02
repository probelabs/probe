//! A short forwarding body can be the only evidence for the next definition.
use std::{fs, path::Path, process::Command};

fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, code) in files {
        let path = dir.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, code).unwrap();
    }
    dir
}

fn search(dir: &Path, query: &str, flags: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir)
        .env_remove("PROBE_SESSION_ID")
        .env("HOME", dir)
        .args(["search", query, ".", "--format", "outline"])
        .args(flags)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

const RECEIPT: &str = r#"import { postEntry } from "./posting";
export function commitReceipt(amount: number) {
  if (amount < 0) throw new Error("Negative amount");
  return postEntry(amount);
}
"#;
const POSTING: &str = r#"import { evaluateRisk as decide } from "./rules";
export function postEntry(input: number) {
  return decide(input);
}
"#;
const RULES: &str = r#"export function evaluateRisk(value: number) {
  if (value > 250) return "review";
  return "accepted";
}
"#;

fn typescript(wrapper: &str, target: &str) -> tempfile::TempDir {
    project(&[
        ("receipt.ts", RECEIPT),
        ("posting.ts", wrapper),
        ("rules.ts", target),
        ("decoy.ts", &RULES.replace("250", "750")),
    ])
}

#[test]
fn follows_a_returned_alias_within_scope_and_budget() {
    let dir = typescript(POSTING, RULES);
    for q in [
        "commitReceipt",
        "How does commitReceipt handle negative amounts?",
    ] {
        let page = search(dir.path(), q, &[]);
        assert!(
            page.contains("called from receipt.ts:4")
                && page.contains("called from posting.ts:3")
                && page.contains("value > 250")
                && !page.contains("value > 750"),
            "{page}"
        );
    }
    for flags in [
        ["--ignore", "rules.ts"],
        ["--max-results", "2"],
        ["--max-bytes", "230"],
        ["--max-tokens", "60"],
    ] {
        let page = search(dir.path(), "commitReceipt", &flags);
        assert!(
            page.contains("return decide(input)") && !page.contains("value >"),
            "{page}"
        );
    }
}

#[test]
fn reject_same_line_default_call_and_indirect_returns() {
    for wrapper in [
        POSTING.replace(
            "(input: number) {\n  return decide(input);",
            "(input: number=decide(1)) { return missing(input);",
        ),
        POSTING.replace("decide(input)", "decide(validate(input))"),
        POSTING.replace("decide(input)", "decide(() => input)"),
        POSTING.replace("input: number", "input: number, decide"),
        POSTING.replace("import {", "import type {"),
    ] {
        let dir = typescript(&wrapper, RULES);
        let page = search(dir.path(), "commitReceipt", &[]);
        assert!(
            page.contains("function postEntry") && !page.contains("value >"),
            "{page}"
        );
    }
}

#[test]
fn reject_missing_replaced_and_ambiguous_exports() {
    for target in [
        format!("{RULES}\nevaluateRisk = fake;\n"),
        format!("{RULES}{RULES}"),
        RULES.replace("export ", ""),
        RULES.replace("evaluateRisk", "other"),
    ] {
        let dir = typescript(POSTING, &target);
        let page = search(dir.path(), "commitReceipt", &[]);
        assert!(
            page.contains("return decide(input)") && !page.contains("value >"),
            "{page}"
        );
    }
}

#[cfg(unix)]
#[test]
fn never_follow_a_missing_or_linked_target_to_a_namesake() {
    let dir = typescript(POSTING, RULES);
    let target = dir.path().join("rules.ts");
    fs::remove_file(&target).unwrap();
    let outside = project(&[("other.ts", RULES)]);
    for linked in [false, true] {
        if linked {
            std::os::unix::fs::symlink(outside.path().join("other.ts"), &target).unwrap();
        }
        let page = search(dir.path(), "commitReceipt", &[]);
        assert!(
            page.contains("return decide(input)") && !page.contains("value >"),
            "{page}"
        );
    }
}

#[test]
fn python_alias_rust_tail_expression_and_go_package_peer() {
    let python = project(&[
        ("receipt.py","from .posting import post_entry\ndef commit_receipt(amount):\n    if amount < 0: raise ValueError()\n    return post_entry(amount)\n"),
        ("posting.py","from .rules import evaluate as decide\ndef post_entry(value):\n    return decide(value)\n"),
        ("rules.py","def evaluate(x):\n    return x > 250\n"),
    ]);
    let rust = project(&[
        ("src/lib.rs","pub mod receipt; pub mod posting; pub mod rules;\n"),
        ("src/receipt.rs","use crate::posting::post_entry;\npub fn commit_receipt(amount: i32) -> bool {\n    if amount < 0 {return false;}\n    post_entry(amount)\n}\n"),
        ("src/posting.rs","use crate::rules::evaluate as decide;\npub fn post_entry(value: i32) -> bool {\n    decide(value)\n}\n"),
        ("src/rules.rs","pub fn evaluate(x: i32) -> bool {\n    x > 250\n}\n"),
    ]);
    let go = project(&[
        ("receipt.go","package ticket\n\nfunc CommitReceipt(amount int) bool {\n    if amount < 0 { return false }\n    return postEntry(amount)\n}\n"),
        ("posting.go","package ticket\n\nfunc postEntry(value int) bool {\n    return decide(value)\n}\n"),
        ("rules.go","package ticket\n\nfunc decide(x int) bool {\n    return x > 250\n}\n"),
    ]);
    for (dir, q, site) in [
        (python, "commit_receipt", "posting.py:3"),
        (rust, "commit_receipt", "posting.rs:3"),
        (go, "CommitReceipt", "posting.go:4"),
    ] {
        let page = search(dir.path(), q, &[]);
        assert!(
            page.contains("decide(value)")
                && page.contains(&format!("called from {site}"))
                && page.contains("x > 250"),
            "{page}"
        );
    }
}

#[test]
fn deleted_or_rebound_python_names_cannot_prove_a_forwarded_call() {
    for (module, change) in [
        ("posting.py", "del decide"),
        ("posting.py", "del post_entry"),
        ("rules.py", "class evaluate:\n    pass"),
        ("rules.py", "del evaluate"),
        ("rules.py", "from .external import *"),
        ("rules.py", "if alternate:\n    evaluate = replacement"),
    ] {
        let dir = project(&[
            ("receipt.py","from .posting import post_entry\ndef commit_receipt(amount):\n    return post_entry(amount)\n"),
            ("posting.py","from .rules import evaluate as decide\ndef post_entry(value):\n    return decide(value)\n"),
            ("rules.py","def evaluate(x):\n    return x > 250\n"),
        ]);
        let path = dir.path().join(module);
        let code = fs::read_to_string(&path).unwrap();
        fs::write(path, format!("{code}\n{change}\n")).unwrap();
        let output = search(dir.path(), "commit_receipt", &[]);
        assert!(
            output.contains("def commit_receipt") && !output.contains("x > 250"),
            "{change}: {output}"
        );
    }
}

fn go_imports(posting: &str) -> tempfile::TempDir {
    project(&[
        ("go.mod", "module example.org/store\n"),
        (
            "api/receipt.go",
            "package api\nimport \"example.org/store/posting\"\nfunc CommitReceipt() any {\n    return posting.PostEntry(1)\n}\n",
        ),
        ("posting/posting.go", posting),
        (
            "rules/check.go",
            "package rules\nfunc Evaluate(v int) bool { return v > 250 }\nvar Current = struct{ Evaluate func(int) bool }{Evaluate}\nfunc evaluate(v int) bool { return v > 650 }\n",
        ),
        (
            "legacy/check.go",
            "package legacy\nfunc Evaluate(v int) bool { return v > 750 }\n",
        ),
    ])
}

#[test]
fn go_follows_only_the_exported_function_in_the_imported_package() {
    for (alias, qualifier) in [("", "rules"), ("gate ", "gate")] {
        let dir = go_imports(&format!(
            "package posting\nimport {alias}\"example.org/store/rules\"\nfunc PostEntry(v int) bool {{\n    return {qualifier}.Evaluate(v)\n}}\n"
        ));
        let page = search(dir.path(), "CommitReceipt", &[]);
        assert!(
            page.contains("called from posting.go:4")
                && page.contains("v > 250")
                && !page.contains("v > 750"),
            "{page}"
        );
        fs::write(
            dir.path().join("rules/other.go"),
            "package rules\nfunc Evaluate(v int) bool { return v > 350 }\n",
        )
        .unwrap();
        let page = search(dir.path(), "CommitReceipt", &[]);
        assert!(
            page.contains("func PostEntry") && !page.contains("v >"),
            "{page}"
        );
    }
}

#[test]
fn go_rejects_shadowed_imports_and_receiver_selectors() {
    for wrapper in [
        "func PostEntry(gate evaluator) evaluator { return gate.Evaluate(1) }",
        "func PostEntry(v int) (gate evaluator) { return gate.Evaluate(v) }",
        "func PostEntry(v int) bool { gate := gate.Current; return gate.Evaluate(v) }",
        "func PostEntry(v int) bool { return gate.Current.Evaluate(v) }",
        "func PostEntry(v int) bool { return gate.evaluate(v) }",
        "func PostEntry(v int) bool { if v < 0 { return false }; return gate.Evaluate(v) }",
    ] {
        let dir = go_imports(&format!(
            "package posting\nimport gate \"example.org/store/rules\"\nvar _ = gate.Evaluate\ntype evaluator int\nfunc (e evaluator) Evaluate(v int) evaluator {{ return e }}\n{wrapper}\n"
        ));
        let page = search(dir.path(), "CommitReceipt", &[]);
        assert!(
            page.contains("func PostEntry") && !page.contains("v >"),
            "{wrapper}\n{page}"
        );
    }
}

#[test]
fn local_target_bindings_must_be_stable() {
    for change in [
        "",
        "if __name__ == '__main__': decide(4)",
        "if True:\n    decide = lambda x: False",
        "del decide",
        "class decide: pass",
    ] {
        let posting = format!("def post_entry(value):\n    return decide(value)\n\ndef decide(x):\n    return x > 250\n{change}\n");
        let dir = project(&[
            ("receipt.py","from .posting import post_entry\ndef commit_receipt(amount):\n    return post_entry(amount)\n"),
            ("posting.py",&posting),
        ]);
        let output = search(dir.path(), "commit_receipt", &[]);
        assert!(output.contains("def post_entry"), "{output}");
        assert_eq!(
            output.contains("x > 250"),
            change.is_empty() || change.contains("__main__"),
            "{change} {output}"
        );
    }
}
