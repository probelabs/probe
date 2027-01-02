//! CLI checks for explicit parent calls from a selected implementation.
use std::{fs, process::Command};

fn search(files: &[(&str, &str)], query: &str, args: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (name, code) in files {
        fs::write(dir.path().join(name), code).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env("HOME", dir.path())
        .args(["search", query, ".", "--format", "outline"])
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

const RECEIPT: &str = r#"import { LedgerWriter } from './ledger';
export class ReceiptWriter extends LedgerWriter {
  commitReceipt(amount: number) {
    if (amount < 0) throw new Error("Negative amount");
    return super.commitReceipt(amount);
  }
}
"#;
const LEDGER: &str = r#"export class LedgerWriter {
  commitReceipt(amount: number) {
    if (amount > 250) return "review";
    return "accepted";
  }
}
"#;

#[test]
fn imported_parent_precedes_unrelated_namesakes() {
    let decoy = LEDGER
        .replace("LedgerWriter", "PaperReceiptWriter")
        .replace("250", "750");
    let files = [
        ("receipt.ts", RECEIPT),
        ("ledger.ts", LEDGER),
        ("decoy.ts", &decoy),
    ];
    for query in [
        "ReceiptWriter.commitReceipt",
        "How does ReceiptWriter.commitReceipt handle amount?",
        "ReceiptWriter commitReceipt amount",
    ] {
        let page = search(&files, query, &["--max-results", "2"]);
        assert!(
            page.contains("super.commitReceipt(amount)")
                && page.contains("amount > 250")
                && !page.contains("amount > 750"),
            "{page}"
        );
    }
}

#[test]
fn parent_body_outside_lexical_matches_stays_in_scope() {
    let files = [
        ("receipt.py", "from .ledger import Balance as Base\nclass ReceiptWriter(Base):\n    def commit_receipt(self, amount):\n        return super().run(amount)\n"),
        ("ledger.py","class Balance:\n    def run(self, value):\n        return value > 250\n"),
    ];
    let q = "ReceiptWriter.commit_receipt";
    let page = search(&files, q, &[]);
    assert!(
        page.contains("super().run(amount)") && page.contains("return value > 250"),
        "{page}"
    );
    for flags in [["--ignore", "ledger.py"], ["--max-results", "1"]] {
        let page = search(&files, q, &flags);
        assert!(!page.contains("value > 250"), "{page}");
    }
}

#[test]
fn reject_shadowed_super_multiple_bases_and_nested_calls() {
    for (base, params, body) in [
        (
            "Balance",
            "self, amount, super",
            "return super().run(amount)",
        ),
        (
            "Balance, Other",
            "self, amount",
            "return super().run(amount)",
        ),
        (
            "Balance",
            "self, amount",
            "return lambda: super().run(amount)",
        ),
        ("Balance", "self, amount", "return 'super().run(amount)'"),
    ] {
        let caller = format!("from .ledger import Balance\nclass ReceiptWriter({base}):\n    def commit_receipt({params}):\n        {body}\n");
        let page = search(
            &[
                ("receipt.py", &caller),
                (
                    "ledger.py",
                    "class Balance:\n    def run(self,value):\n        return value > 250\n",
                ),
            ],
            "ReceiptWriter.commit_receipt",
            &[],
        );
        assert!(
            page.contains("def commit_receipt(") && !page.contains("value > 250"),
            "{page}"
        );
    }
}

#[test]
fn reject_patched_or_static_instance_target() {
    for target in [
        format!("{LEDGER}\nLedgerWriter.prototype.commitReceipt = replacement;"),
        LEDGER.replace("commitReceipt(", "static commitReceipt("),
    ] {
        let page = search(
            &[("receipt.ts", RECEIPT), ("ledger.ts", &target)],
            "ReceiptWriter.commitReceipt",
            &[],
        );
        assert!(
            page.contains("super.commitReceipt") && !page.contains("amount > 250"),
            "{page}"
        );
    }
}

#[test]
fn reject_dynamic_or_ambiguous_python_bindings() {
    let caller = "from .ledger import Balance\nclass ReceiptWriter(Balance):\n    def commit_receipt(self, amount):\n        return super().run(amount)\n";
    let base = "class Balance:\n    def run(self, value):\n        return value > 250\n";
    for (child, parent) in [
        (
            caller.replace(
                "class ReceiptWriter",
                "if swap: Balance = Replacement\nclass ReceiptWriter",
            ),
            base.to_owned(),
        ),
        (
            caller.replace("    def ", "    @wrapper\n    def "),
            base.to_owned(),
        ),
        (
            caller.to_owned(),
            base.replace("    def ", "    @wrapper\n    def "),
        ),
        (
            caller.to_owned(),
            format!("{base}    def run(self, value): return False\n"),
        ),
        (caller.to_owned(), format!("@factory\n{base}")),
        (
            caller
                .replace("from .ledger import Balance", "from . import ledger")
                .replace("(Balance)", "(ledger.Balance)"),
            base.to_owned(),
        ),
    ] {
        let page = search(
            &[("receipt.py", &child), ("ledger.py", &parent)],
            "ReceiptWriter.commit_receipt",
            &[],
        );
        assert!(
            page.contains("def commit_receipt(") && !page.contains("value > 250"),
            "{page}"
        );
    }
}

#[test]
fn compact_parent_keeps_the_called_decision() {
    let padding: String = (0..90)
        .map(|i| format!("    const calc{i} = amount + {i};\n"))
        .collect();
    let parent = LEDGER.replace("    if (amount", &format!("{padding}    if (amount"));
    let page = search(
        &[("receipt.ts", RECEIPT), ("ledger.ts", &parent)],
        "ReceiptWriter.commitReceipt",
        &["--max-tokens", "180"],
    );
    assert!(
        page.contains("called from receipt.ts:5")
            && page.contains("amount > 250")
            && !page.contains("calc48"),
        "{page}"
    );
}

#[test]
fn reject_mangled_names_and_replaced_prototypes() {
    let page = search(
        &[
            ("receipt.py", "from .ledger import Balance\nclass ReceiptWriter(Balance):\n    def commit_receipt(self, amount):\n        return super().__run(amount)\n"),
            ("ledger.py", "class Balance:\n    def __run(self,value):\n        return value > 250\n"),
        ],
        "ReceiptWriter.commit_receipt",
        &[],
    );
    assert!(
        page.contains("super().__run") && !page.contains("called from"),
        "{page}"
    );
    for api in ["Object", "Reflect"] {
        let source = format!("{RECEIPT}\n{api}.setPrototypeOf(ReceiptWriter.prototype, {{commitReceipt: () => false}});");
        let page = search(
            &[("receipt.ts", &source), ("ledger.ts", LEDGER)],
            "ReceiptWriter.commitReceipt",
            &[],
        );
        assert!(
            page.contains("super.commitReceipt") && !page.contains("called from"),
            "{page}"
        );
    }
}

#[test]
fn prefer_the_returned_parent_call_to_an_earlier_side_effect() {
    for (first, last) in [("record", "run"), ("run", "record")] {
        let caller = format!("from .ledger import Balance\nclass ReceiptWriter(Balance):\n    def commit_receipt(self, amount):\n        super().{first}(amount)\n        return super().{last}(amount)\n");
        let parent = "class Balance:\n    def run(self,value):\n        return value > 250\n    def record(self,value):\n        return value < 100\n";
        let page = search(
            &[("receipt.py", &caller), ("ledger.py", parent)],
            "ReceiptWriter.commit_receipt",
            &["--max-results", "2"],
        );
        assert!(
            page.contains(&format!("def {last}(")) && !page.contains(&format!("def {first}(")),
            "{page}"
        );
    }
}
