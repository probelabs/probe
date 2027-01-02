//! Real calls remain literal. A requester can inspect every competing
//! signature even when the owner has many forwarding methods.
use std::process::Command;
use tempfile::TempDir;

fn fixture(src: &str) -> TempDir {
    let root = TempDir::new().unwrap();
    std::fs::write(root.path().join("Ledger.java"), src).unwrap();
    root
}
fn search(root: &TempDir, q: &str, cap: usize, fmt: &str, flags: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root.path())
        .env("HOME", root.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .args([
            "search",
            q,
            ".",
            "--max-tokens",
            &cap.to_string(),
            "--format",
            fmt,
        ])
        .args(flags)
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
fn parent_docs_cannot_hide_the_method_at_a_larger_budget() {
    let mut src = format!(
        "/**\n{} */\npublic class Ledger {{\n",
        " * Introductory paragraph with context about the ledger.\n".repeat(50)
    );
    for (k, ty) in ["int", "long"].iter().enumerate() {
        src.push_str(&format!("    /**\n{}     */\n    public int adjust({ty} number) {{\n        if (number < 0) {{\n            return {};\n        }}\n        if (number > 900) {{\n            number /= 2;\n        }}\n        if (number < 1) {{\n            number++;\n        }}\n        return (int)number * {};\n    }}\n","     * Ledger.adjust(12) rounds money.\n".repeat(3), k+30,k+115));
    }
    src.push_str("}\n");
    let root = fixture(&src);
    for fmt in ["outline", "outline-xml"] {
        for cap in [550, 650, 750, 2000] {
            let page = search(&root, "Ledger.adjust", cap, fmt, &[]);
            assert_eq!(
                page.matches("Ledger.adjust(12)").count(),
                6,
                "{fmt} {cap}\n{page}"
            );
            for check in ["* 115;", "* 116;"] {
                assert_eq!(page.matches(check).count(), 1, "{fmt} {cap}\n{page}");
            }
            if cap == 2000 {
                assert!(page.contains("Introductory paragraph"), "{page}");
            }
        }
    }
}

fn overloads(n: usize) -> String {
    let mut src = String::from("class Ledger {\n");
    for k in 1..n {
        src.push_str(&format!(
            "  public Ledger save(Item{k} v) {{\n    return save(v.value);\n  }}\n"
        ));
    }
    src.push_str("  public Ledger save(int v) {\n    if (v < 0) {\n      throw new IllegalArgumentException();\n    }\n    this.total += v;\n    return this;\n  }\n}\n");
    src
}
#[test]
fn qualified_small_forwarders_are_kept_together_or_declined() {
    let root = fixture(&overloads(24));
    for fmt in ["outline", "outline-xml"] {
        let page = search(&root, "Ledger.save", 2000, fmt, &["--session", fmt]);
        assert_eq!(page.matches("public Ledger save(").count(), 24, "{page}");
        assert_eq!(page.matches("this.total += v").count(), 1, "{page}");
        assert!(!page.contains("Implementation"), "{page}");
        let again = search(&root, "Ledger.save", 2000, fmt, &["--session", fmt]);
        assert!(!again.contains("public Ledger save("), "{again}");
    }
    for (cap, flags) in [
        (2000, &["--exact"][..]),
        (2000, &["--max-results", "20"][..]),
        (150, &[][..]),
    ] {
        let page = search(&root, "Ledger.save", cap, "outline", flags);
        assert!(!page.contains("public Ledger save("), "{page}");
    }
}
#[test]
fn boolean_ordering_prefers_substantive_methods_in_either_order() {
    let src = overloads(24).replace(
        "  public Ledger save(Item",
        "  /** Associates each item with the current ledger. */\n  public Ledger save(Item",
    );
    let root = fixture(&src);
    for query in ["Ledger AND save", "save AND Ledger"] {
        let page = search(&root, query, 550, "outline", &[]);
        assert!(page.contains("this.total += v;"), "{query}\n{page}");
    }
}

#[test]
fn substantive_method_and_remaining_forwarders_are_pageable() {
    let root = fixture(&overloads(64));
    for fmt in ["outline", "outline-xml"] {
        let flags = ["--session", fmt];
        let page = search(&root, "Ledger AND save", 550, fmt, &flags);
        assert!(page.contains("this.total += v;"), "{page}");
        let again = search(&root, "Ledger AND save", 550, fmt, &flags);
        assert!(!again.contains("this.total += v;"), "{again}");
        assert!(again.contains("return save("), "{again}");
        let all = search(
            &root,
            "Ledger AND save",
            10000,
            fmt,
            &["--max-results", "90"],
        );
        assert_eq!(all.matches("public Ledger save(").count(), 64, "{all}");
    }
}

#[test]
fn conjunction_respects_scope_and_negation() {
    let root = fixture(&overloads(24));
    std::fs::write(
        root.path().join("Client.java"),
        "class Client {\n   int use(Ledger l) {\n       return l.save(42);\n   }\n}\n",
    )
    .unwrap();
    for q in [
        "Ledger AND save file:Client.java",
        "Ledger AND save -total -Item",
    ] {
        let page = search(&root, q, 2000, "outline", &[]);
        assert!(page.contains("l.save(42)"), "{q}\n{page}");
        assert!(!page.contains("this.total +="), "{q}\n{page}");
    }
}

#[test]
fn ordinary_pair_keeps_the_caller_and_a_roomy_boolean_search_has_no_hidden_limit() {
    let root = fixture(&overloads(24));
    std::fs::write(
        root.path().join("Client.java"),
        "class Client {\n   int use(Ledger l) {\n       return l.save(42);\n   }\n}\n",
    )
    .unwrap();
    for q in ["Ledger save", "Ledger AND save"] {
        let page = search(&root, q, 6000, "outline", &[]);
        assert!(page.contains("l.save(42)"), "{q}\n{page}");
        assert_eq!(page.matches("public Ledger save(").count(), 24, "{page}");
        assert_eq!(page.matches("this.total += v;").count(), 1, "{page}");
    }
}

#[test]
fn an_unresolved_member_can_show_its_enclosing_body_without_asserting_ownership() {
    let root = TempDir::new().unwrap();
    for i in 0..5 {
        let call = if i == 0 {
            "    w.otherWriter.Write(data)\n"
        } else {
            ""
        };
        let src = format!("package more{i}\ntype Writer struct{{}}\nfunc (w *Writer) Write(data []byte) (int, error) {{\n{}{call}{}    w.finished = true\n    return len(data), nil\n}}\n", "    w.first = true\n".repeat(5), "    w.extra = true\n".repeat(8));
        std::fs::write(root.path().join(format!("more{i}.go")), src).unwrap();
    }
    for fmt in ["outline", "outline-xml"] {
        let page = search(&root, "Writer.Write", 2000, fmt, &[]);
        for line in ["otherWriter.Write(data)", "w.finished = true"] {
            assert_eq!(page.matches(line).count(), 1, "{page}");
        }
        assert!(!page.contains("Implementation"), "{page}");
        let exact = search(&root, "Writer.Write", 2000, fmt, &["--exact"]);
        assert!(exact.contains("otherWriter.Write(data)"), "{exact}");
        assert!(!exact.contains("w.finished = true"), "{exact}");
    }
}
