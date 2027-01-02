//! Cross-file expansion should follow the edge that replenishes the worklist.
use std::{fs, process::Command};

const ROOT: &str = r#"mod record;
pub use crate::record::Record;
#[cfg(feature = "walk")]
mod pending;
"#;

const RECORD: &str = r#"#[derive(Clone)]
pub enum Record<'a> {
    Branch(&'a [Record<'a>]),
    Leaf,
}

impl<'a> Record<'a> {
    pub fn links(&self) -> &'a [Record<'a>] {
        match self {
            Self::Branch(records) => records,
            Self::Leaf => &[],
        }
    }
}
"#;

const PENDING: &str = r#"use crate::Record;

pub struct Pending<'a> {
    agenda: Vec<&'a Record<'a>>,
}

impl<'a> Pending<'a> {
    pub fn walk_pending(&mut self, max_count: usize) -> usize {
        let mut seen = 0;
        while let Some(record) = self.agenda.pop() {
            self.agenda.extend(record.links());
            seen += 1;
            if seen == max_count {
                break;
            }
        }
        seen
    }
}
"#;

fn search(root: &str, caller: &str, target: &str, flags: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (file, src) in [
        ("lib.rs", root),
        ("pending.rs", caller),
        ("record.rs", target),
    ] {
        fs::write(dir.path().join(file), src).unwrap();
    }
    let result = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("XDG_CACHE_HOME")
        .env_remove("PROBE_DEBUG")
        .env_remove("PROBE_SESSION_ID")
        .args([
            "search",
            "How does walk_pending traverse a backlog?",
            ".",
            "--format",
            "outline",
            "--session",
            "walk",
            "--max-tokens",
            "2500",
        ])
        .args(flags)
        .output()
        .unwrap();
    assert!(result.status.success());
    let out = String::from_utf8(result.stdout).unwrap();
    assert!(out.contains("while let Some(record)"), "{out}");
    out
}

#[test]
fn worklist_reaches_the_unrequested_method_through_a_root_export() {
    let page = search(ROOT, PENDING, RECORD, &[]);
    assert!(page.contains("Self::Branch(records) => records"), "{page}");
    assert!(page.contains("Self::Leaf => &[]"), "{page}");
    let limited = search(ROOT, PENDING, RECORD, &["--max-results", "1"]);
    assert!(!limited.contains("Self::Branch(records) => records"));
}

#[test]
fn worklist_abstains_when_the_popped_binding_or_destination_changes() {
    for code in [
        PENDING.replace(
            "self.agenda.extend",
            "let record = replacement();\n            self.agenda.extend",
        ),
        PENDING.replace("self.agenda.extend", "self.finished.extend"),
        PENDING.replace("record.links()", "other.links()"),
    ] {
        let page = search(ROOT, &code, RECORD, &[]);
        assert!(!page.contains("Self::Branch(records) => records"), "{page}");
    }
}

#[test]
fn worklist_requires_an_unambiguous_source_and_inherent_implementation() {
    for (root, target) in [
        (
            ROOT.replace("mod record;", "#[cfg(any())]\nmod record;"),
            RECORD.to_owned(),
        ),
        (
            ROOT.replace("mod pending;", "#[path = \"other.rs\"]\nmod pending;"),
            RECORD.to_owned(),
        ),
        (
            ROOT.to_owned(),
            RECORD.replace("impl<'a>", "#[cfg(any())]\nimpl<'a>"),
        ),
        (
            ROOT.to_owned(),
            RECORD.replace("pub fn links", "#[cfg(any())]\n    pub fn links"),
        ),
        (
            ROOT.to_owned(),
            RECORD
                .replace("impl<'a> Record", "impl<'a> Links for Record")
                .replace("pub fn", "fn"),
        ),
    ] {
        let page = search(&root, PENDING, &target, &[]);
        assert!(!page.contains("Self::Branch(records) => records"), "{page}");
    }
}

#[test]
fn worklist_checks_the_owner_before_expanding_a_queue() {
    let caller = PENDING
        .replace(
            "use crate::Record;",
            "use std::collections::VecDeque;\nuse crate::record::Record;",
        )
        .replace("Vec<", "VecDeque<")
        .replace("pop()", "pop_front()");
    let target = format!("{RECORD}\nstruct Other;\nimpl Other {{\n    fn links(&self) -> i32 {{\n        123456\n    }}\n}}\n");
    let page = search("mod record;\nmod pending;", &caller, &target, &[]);
    assert!(page.contains("Self::Branch(records) => records"), "{page}");
    assert!(!page.contains("123456"));
}

#[test]
fn worklist_rejects_repeated_targets_and_conditional_imports() {
    let duplicate = format!("{RECORD}\nimpl<'a> Record<'a> {{\n    pub fn links(&self) -> &'a [Record<'a>] {{\n        &[]\n    }}\n}}\n");
    let gated = format!("#[cfg(any())]\n{PENDING}");
    for page in [
        search(ROOT, PENDING, &duplicate, &[]),
        search(ROOT, &gated, RECORD, &[]),
        search(
            &ROOT.replace("mod pending;", "mod pending;\nmod pending;"),
            PENDING,
            RECORD,
            &[],
        ),
    ] {
        assert!(!page.contains("Self::Branch(records) => records"), "{page}");
    }
}
