//! A constrained caller search must still locate the callee in the requested scope.
use std::{fs, process::Command};
use tempfile::TempDir;

fn project(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (path, source) in files {
        fs::write(dir.path().join(path), source).unwrap();
    }
    dir
}

fn search(dir: &TempDir, query: &str, flags: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .args(["search", query, "."])
        .args(flags)
        .output()
        .unwrap();
    assert!(out.status.success(), "{query} {flags:?} {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn conjunction_checks_the_enclosing_caller_and_keeps_the_call_line() {
    let dir = project(&[
        ("queue.ts", "import { saveInvoice } from './store';\nfunction publish(items) {\n  const batch = retryQueue(items);\n  batch.forEach(item => {\n    saveInvoice(item);\n  });\n}\n"),
        ("sibling.ts", "function submit() { saveInvoice(90); }\nfunction retryQueue() { return 91; }\n"),
        ("partial.ts", "function retryQueue() { saveInvoiceLater(92); }\n"),
        ("words.ts", "function retryQueue() { save(invoice); }\n"),
        ("comment.ts", "function retryQueue() { /* saveInvoice(93) */ }\n"),
    ]);
    let query = "caller:saveInvoice AND retry";
    for flags in [&["--max-tokens", "10000"][..], &["--format", "json"]] {
        let out = search(&dir, query, flags);
        assert!(out.contains("saveInvoice(item)"), "{out}");
        for name in ["sibling", "partial", "words", "comment"] {
            assert!(!out.contains(&format!("{name}.ts")), "{out}");
        }
    }
    let out = search(&dir, "caller:saveInvoice AND retry AND absentword", &[]);
    assert!(!out.contains("File: "), "{out}");
}

#[test]
fn inline_filters_constrain_the_original_callee_in_each_output_mode() {
    let dir = project(&[
        ("publish.ts", "function retry() { saveInvoice(101); }\n"),
        ("near.ts", "function retry() { saveInvoiceLater(909); }\n"),
        ("publish.js", "function retry() { saveInvoice(909); }\n"),
    ]);
    for query in [
        "caller:saveInvoice ext:ts",
        "caller:saveInvoice AND ext:ts",
        "caller:saveInvoice AND retry AND file:publish.ts",
        "caller:saveInvoice lang:typescript AND retry",
    ] {
        for flags in [&[][..], &["--files-only"]] {
            let out = search(&dir, query, flags);
            assert!(out.contains("publish.ts"), "{query}\n{out}");
            assert!(
                !out.contains("near.ts") && !out.contains("publish.js"),
                "{query}\n{out}"
            );
        }
    }
}

#[test]
fn pagination_uses_the_full_query_and_does_not_consume_other_qualifiers() {
    let dir = project(&[
        ("a.py", "def retry_batch():\n    saveInvoice(101)\n"),
        ("b.py", "def retry_batch():\n    saveInvoice(202)\n"),
    ]);
    let page = |query| {
        search(
            &dir,
            query,
            &["--session", "calls", "--max-results", "1", "-o", "json"],
        )
    };
    let first = page("caller:saveInvoice AND retry");
    let second = page("caller:saveInvoice AND retry");
    for text in ["saveInvoice(101)", "saveInvoice(202)"] {
        assert_ne!(
            first.contains(text),
            second.contains(text),
            "{first}\n{second}"
        );
    }
    for query in [
        "caller:saveInvoice AND batch",
        "caller:saveInvoice AND retry ext:py",
        "caller:saveInvoice",
    ] {
        let out = page(query);
        assert!(out.contains("saveInvoice("), "{query}\n{out}");
    }
}

#[test]
fn earlier_unqualified_calls_do_not_exhaust_the_scan() {
    let dir = project(&[("z.py", "def retry_job():\n    saveInvoice(101)\n")]);
    for i in 0..48 {
        fs::write(
            dir.path().join(format!("early{i}.py")),
            "def submit():\n    saveInvoice(909)\n    saveInvoice(909)\n",
        )
        .unwrap();
    }
    let out = search(
        &dir,
        "caller:saveInvoice AND retry",
        &["--max-results", "1"],
    );
    assert!(
        out.contains("saveInvoice(101)") && !out.contains("(909)"),
        "{out}"
    );
}

#[test]
fn literal_and_disjunction_keep_their_ordinary_search_meaning() {
    let dir = project(&[
        ("note.py", "# caller:saveInvoice AND retry\n"),
        ("source.py", "def retry():\n    saveInvoice(101)\n"),
        ("elsewhere.py", "def reconcile(): return 202\n"),
    ]);
    let text = search(&dir, "caller:saveInvoice AND retry", &["--exact"]);
    assert!(
        text.contains("note.py") && !text.contains("source.py"),
        "{text}"
    );
    let text = search(&dir, "caller:saveInvoice OR reconcile", &["--files-only"]);
    assert!(text.contains("elsewhere.py"), "{text}");
}

#[test]
fn stored_closures_and_nested_functions_cannot_satisfy_the_outer_filter() {
    let dir = project(&[
        (
            "nested.py",
            "def send():\n    def retry():\n        return 42\n    saveInvoice(5)\n",
        ),
        (
            "stored.ts",
            "function send() { const next = () => retry(); saveInvoice(10); }",
        ),
        (
            "inline.ts",
            "function send() { jobs.forEach(x => retry(x)); saveInvoice(20); }",
        ),
    ]);
    let text = search(&dir, "caller:saveInvoice AND retry", &[]);
    assert!(
        !text.contains("nested.py") && !text.contains("stored.ts"),
        "{text}"
    );
    assert!(text.contains("saveInvoice(20)"), "{text}");
}

#[test]
fn constrained_calls_still_fit_in_a_long_caller() {
    let queue = format!(
        "fn retry_batch() {{\n{}    saveInvoice(501);\n}}\nfn submit() {{ saveInvoice(999); }}\n",
        "    refresh();\n".repeat(1400)
    );
    let dir = project(&[("long.rs", &queue)]);
    for query in [
        "caller:saveInvoice ext:rs",
        "caller:saveInvoice AND retry",
        "caller:saveInvoice AND retry ext:rs",
    ] {
        let text = search(&dir, query, &["--max-tokens", "2000"]);
        assert!(text.contains("saveInvoice(501)"), "{query} {text}");
        if query.contains("retry") {
            assert!(!text.contains("saveInvoice(999)"), "{text}");
        }
    }
}

#[test]
fn caller_windows_show_why_a_distant_condition_passed() {
    for n in [12, 1400] {
        let src = format!("function publish() {{\n  function inner() {{\n    retry(909);\n  }}\n{}  const q = retry(121);\n{}  const next = pending(321);\n{}  saveInvoice(next);\n}}\n", "  read();\n".repeat(n), "  read();\n".repeat(n),"  read();\n".repeat(n));
        let dir = project(&[("input.ts", &src)]);
        let text = search(
            &dir,
            "caller:saveInvoice AND retry AND pending",
            &["--max-tokens", "2000"],
        );
        for evidence in ["saveInvoice(next)", "retry(121)", "pending(321)"] {
            assert!(text.contains(evidence), "{evidence}: {text}");
        }
    }
}

#[test]
fn filters_match_the_scope_outside_an_inline_callback() {
    let src = "function publish(batch) {\n  if (paused()) {\n    return;\n  }\n  clearQueue();\n  schedule(batch)\n    .then(items => {\n      items.forEach(x => {\n        saveInvoice(x);\n      });\n    })\n    .catch(err => {\n      warn(err);\n    });\n}\n";
    let dir = project(&[("queue.ts", src)]);
    let text = search(
        &dir,
        "caller:saveInvoice AND publish",
        &["--max-tokens", "5000"],
    );
    for evidence in ["paused()", "clearQueue()", "saveInvoice(x)", "warn(err)"] {
        assert!(text.contains(evidence), "{evidence}: {text}");
    }
}

#[test]
fn nested_call_can_show_its_qualifier_outside_the_matched_block() {
    let src = format!("function publish() {{\n  retry(111);\n{}  jobs.forEach(j => {{\n    saveInvoice(7);\n  }});\n}}\n", "  read();\n".repeat(70));
    let dir = project(&[("queue.ts", &src)]);
    let text = search(
        &dir,
        "caller:saveInvoice AND retry",
        &["--max-tokens", "5000"],
    );
    assert!(
        text.contains("saveInvoice(7)") && text.contains("retry(111)"),
        "{text}"
    );
    assert!(text.matches("read()").count() < 30, "{text}");
}

#[test]
fn unverified_syntax_offers_a_lexical_retry() {
    let dir = project(&[("data.txt", "set retry = true\nsaveInvoice(7)\n")]);
    let text = search(
        &dir,
        "caller:saveInvoice AND retry",
        &["--max-tokens", "5000"],
    );
    assert!(text.contains("Try caller:saveInvoice alone"), "{text}");
    let retry = search(&dir, "caller:saveInvoice", &["--max-tokens", "5000"]);
    assert!(retry.contains("saveInvoice(7)"), "{retry}");
}
