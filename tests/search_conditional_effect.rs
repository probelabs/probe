//! A helper can be the effect of a decision without returning a tested value.
use std::{fs, process::Command};

fn search(file: &str, source: &str, flags: &[&str]) -> String {
    search_query(file, source, "saveOrder", flags)
}

fn search_query(file: &str, source: &str, query: &str, flags: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(file), source).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", query, "."])
        .args(flags)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn render(effect: &str) -> String {
    format!("function saveOrder(order) {{ commit(order); }}\nfunction processBatch(order) {{\n{}{}\n{} }}\n",
        "    audit(order);\n".repeat(55), effect, "    flush();\n".repeat(25))
}

#[test]
fn retain_guard_and_call_inside_a_compact_caller() {
    let js = render("    if (order.ready) {\n        saveOrder(order);\n    }");
    let py=format!("def saveOrder(order):\n    commit(order)\n\ndef processBatch(order):\n{}    if order.ready:\n        saveOrder(order)\n", "    audit(order)\n".repeat(55));
    let go=format!("package batch\nfunc saveOrder(order Order) {{ commit(order) }}\nfunc processBatch(order Order) {{\n{}    if order.ready {{\n        saveOrder(order)\n    }}\n}}\n", "    audit(order)\n".repeat(55));
    let rs=format!("fn saveOrder(order: Order) {{ commit(order); }}\nfn processBatch(order: Order) {{\n{}    if order.ready {{\n        saveOrder(order);\n    }}\n}}\n", "    audit(order);\n".repeat(55));
    for (file, source) in [
        ("orders.js", js),
        ("orders.py", py),
        ("orders.go", go),
        ("orders.rs", rs),
    ] {
        for flags in [&[][..], &["--session", "first", "--max-tokens", "5000"]] {
            let out = search(file, &source, flags);
            assert!(
                out.contains("commit(order)")
                    && out.contains("order.ready")
                    && out.contains("processBatch")
                    && out.matches("saveOrder(order").count() >= 2,
                "{file}: {out}"
            );
            assert!(
                !out.contains("audit(order)") && !out.contains("flush()"),
                "{file}: {out}"
            );
        }
        let one = search(file, &source, &["--max-results", "1"]);
        assert!(
            one.contains("commit(order)") && !one.contains("order.ready"),
            "{file}: {one}"
        );
    }
}

#[test]
fn unrelated_calls_and_large_branches_do_not_trigger_the_preview() {
    for body in [
        "    if (order.veto) {\n        other.saveOrder(order);\n    }\n    saveOrder(order);"
            .to_string(),
        "    if (order.veto) {\n        const run = () => saveOrder(order);\n    }".to_string(),
        "    if (order.veto) {\n        // saveOrder(order);\n    }".to_string(),
        format!(
            "    if (order.veto) {{\n{}        saveOrder(order);\n    }}",
            "        log(order);\n".repeat(24)
        ),
    ] {
        let out = search("orders.js", &render(&body), &[]);
        assert!(!out.contains("order.veto"), "{out}");
    }
}

#[test]
fn never_attribute_a_different_receiver_guard_to_this_method() {
    let source=format!("class Batch {{\n    saveOrder(order) {{ commit(order); }}\n    run(order, other) {{\n{}        if (order.veto) {{\n            other.saveOrder(order);\n        }}\n        this.saveOrder(order);\n    }}\n}}\n", "        audit(order);\n".repeat(55));
    let out = search("batch.js", &source, &["--session", "first"]);
    assert!(
        out.contains("commit(order)") && !out.contains("order.veto"),
        "{out}"
    );
}

#[test]
fn include_braceless_condition_and_preceding_alternative() {
    for body in [
        "    if (order.ready) saveOrder(order);",
        "    if (order.cancelled) {\n        release(order);\n    } else if (order.ready) {\n        saveOrder(order);\n    }",
        "    if (order.cancelled) {\n        release(order);\n    } else {\n        saveOrder(order);\n    }",
    ] {
        let out = search("orders.js", &render(body), &[]);
        for line in body.lines() {
            assert!(out.contains(line.trim()), "{line}: {out}");
        }
    }
}

#[test]
fn prefer_a_caller_that_checks_the_result_over_repeated_effects() {
    let mut source = render(
        "    if (order.queued) {\n        saveOrder(order);\n        saveOrder(order);\n    }",
    );
    source.push_str("function confirmOrder(order) {\n    const saved = saveOrder(order);\n    if (!saved) {\n        return false;\n    }\n    return true;\n}\n");
    let out = search("orders.js", &source, &[]);
    assert!(
        out.contains("if (!saved)") && !out.contains("order.queued"),
        "{out}"
    );
}

#[test]
fn ruby_preserves_postfix_decisions_and_checks_the_entire_caller() {
    for (params, call) in [
        ("(order)", "save_order order unless blocked"),
        ("(order)", "self.save_order(order) if !blocked"),
        ("", "save_order unless blocked"),
        ("", "mark_blocked if self.save_order"),
    ] {
        let source = format!(
            "class Shop\n  class << self\n    def save_order{params}\n      commit\n    end\n    def submit(order)\n{}      {call}\n    end\n  end\nend\n",
            "      # save_order\n".repeat(30)
        );
        let out = search_query("shop.rb", &source, "save_order", &[]);
        assert!(
            out.contains("commit") && out.contains(call) && !out.contains("# save_order"),
            "{out}"
        );
        let one = search_query("shop.rb", &source, "save_order", &["--max-results", "1"]);
        assert!(one.contains("commit") && !one.contains("blocked"), "{one}");
    }
}

#[test]
fn ruby_rejects_setters_non_calls_and_ambiguous_decisions() {
    for body in [
        "if live\n      class << self\n        save_order()\n      end\n    end".to_string(),
        "self.save_order = order if live".to_string(),
        "other.save_order if live".to_string(),
        "puts defined?(save_order()) if live".to_string(),
        "if live\n      orders.each { save_order() }\n    end".to_string(),
        "save_order = order\n    save_order if live".to_string(),
        format!(
            "save_order if live\n{}    save_order if ready",
            "    # save_order\n".repeat(30)
        ),
    ] {
        let source = format!("class Shop\n  def save_order\n    commit\n  end\n  def run(order)\n    {body}\n  end\nend\n");
        let out = search_query("shop.rb", &source, "save_order", &[]);
        assert!(
            out.contains("commit") && !out.contains("live"),
            "{body}: {out}"
        );
    }
    let meta = "class Shop\n  def save_order(order)\n    commit(order)\n  end\n  class << self\n    def run(order)\n      save_order(order) if live\n    end\n  end\nend\n";
    let out = search_query("shop.rb", meta, "save_order", &[]);
    assert!(out.contains("commit") && !out.contains("live"), "{out}");
}

#[test]
fn swift_matches_labels_and_trailing_defaults_through_comments() {
    let source = format!("class Shop {{\n    func saveOrder(named order: Int, now: Bool = true) {{ commit(order) }}\n    func submit(_ order: Int) {{\n{}        if ready {{\n            log(saveOrder: true)\n            self.saveOrder(named: order)\n        }}\n    }}\n}}\n", "        // saveOrder\n".repeat(30));
    let out = search("shop.swift", &source, &["--session", "first"]);
    assert!(
        out.contains("commit(order)")
            && out.contains("if ready")
            && out.contains("self.saveOrder(named: order)")
            && !out.contains("// saveOrder"),
        "{out}"
    );
}

#[test]
fn swift_ignores_references_shadowing_and_static_mismatches() {
    for (modifier, call) in [
        ("", "self.saveOrder?(order)"),
        ("", "saveOrder(order) { commit(order) }"),
        ("", "print(saveOrder[order])"),
        ("", "print(self.saveOrder[order])"),
        ("", "let `saveOrder` = store\n            saveOrder(order)"),
        ("", "let fn = saveOrder(_:)"),
        ("", "let selector = #selector(self.saveOrder(_:))"),
        ("", "let saveOrder = store\n            saveOrder(order)"),
        ("", "queue.async { saveOrder(order) }"),
        ("", "saveOrder(named: order)"),
        ("", "other.saveOrder(order)"),
        ("public class ", "saveOrder(order)"),
        ("static ", "saveOrder(order)"),
    ] {
        let source = format!("class Shop {{\n    {modifier}func saveOrder(_ order: Int) {{ commit(order) }}\n    func submit(_ order: Int) {{\n        if ready {{\n            {call}\n        }}\n    }}\n}}\n");
        let out = search("shop.swift", &source, &[]);
        assert!(
            out.contains("commit(order)") && !out.contains("if ready"),
            "{call}: {out}"
        );
    }
}

#[test]
fn swift_directed_outline_keeps_short_decision_and_arguments() {
    for invocation in ["saveOrder", "self.saveOrder"] {
        let source = format!("class Shop {{\n    func saveOrder(_ order: Int, now: Bool) {{ commit(order) }}\n    func submit(_ order: Int) {{\n{}        guard ready,\n              valid else {{\n            {invocation}(\n                order,\n                now: false)\n            return\n        }}\n{}    }}\n}}\n", "        audit(order)\n".repeat(75), "        audit(order)\n".repeat(55));
        let out = search_query(
            "shop.swift",
            &source,
            "caller:saveOrder submit",
            &["--max-tokens", "5000"],
        );
        for part in ["guard ready,", "valid else", "now: false)", "return"] {
            assert!(out.contains(part), "{part}: {out}");
        }
        assert!(out.matches("audit(order)").count() < 10, "{out}");
    }
}

#[test]
fn swift_guard_is_a_decision_even_without_a_surrounding_if() {
    let source = "class Shop {\n    func saveOrder(_ order: Int) { commit(order) }\n    func submit(_ order: Int) {\n        guard ready else {\n            saveOrder(order)\n            return\n        }\n    }\n}\n";
    let out = search("shop.swift", source, &[]);
    assert!(
        out.contains("guard ready else")
            && out.contains("saveOrder(order)")
            && out.contains("return"),
        "{out}"
    );
}
