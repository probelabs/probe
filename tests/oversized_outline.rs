//! A raw lexical block may exceed the source limit even when its outline fits.
use std::{path::Path, process::Command};

fn search(root: &Path, query: &str, cap: &str, format: &str, args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root)
        .env("HOME", root)
        .env("XDG_CACHE_HOME", root)
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .args(["search", query, ".", "--max-tokens", cap, "-o", format])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn dense() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let mut body = String::from("function wrapper(){\n");
    for n in 0..600 {
        body.push_str(&format!("  var n{n} = alphaBeta({n});\n"));
    }
    body.push_str("}\n");
    std::fs::write(root.path().join("target.js"), body).unwrap();
    root
}

#[test]
fn clipped_matches_are_available_on_the_next_page() {
    let root = dense();
    let page = |cap| {
        search(
            root.path(),
            "alphaBeta",
            cap,
            "outline",
            &["--session", "read"],
        )
    };
    let first = page("2000");
    let tokens: usize = first
        .lines()
        .find_map(|l| l.strip_prefix("Total tokens returned: "))
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=2000).contains(&tokens));
    assert!(first.contains("Outline clipped"));
    assert!(first.contains("var n0 = "));
    assert!(!first.contains("var n599 = "));
    let second = page("20000");
    for n in 0..600 {
        let line = format!("var n{n} = alphaBeta({n});");
        assert!(
            first.contains(&line) || second.contains(&line),
            "lost {line}"
        );
    }
    assert!(page("20000").contains("All results retrieved"));
}

#[test]
fn explicit_queries_keep_their_retry_signal_and_scope() {
    let root = dense();
    let page = |cap| {
        search(
            root.path(),
            "alphaBeta AND wrapper",
            cap,
            "outline",
            &["--session", "boolean"],
        )
    };
    assert!(page("2000").contains("No source fit the token budget"));
    assert_eq!(page("20000").matches("= alphaBeta(").count(), 600);
    for extra in [
        &["--max-results", "0"][..],
        &["--max-bytes", "300"],
        &["--exact"],
        &["--reranker", "lexical"],
    ] {
        let out = search(root.path(), "alphaBeta", "2000", "outline", extra);
        assert!(!out.contains("var n0 = "), "{extra:?}");
    }
    assert!(!search(root.path(), "alphaBeta", "2000", "json", &[]).contains("var n0 = "));
    assert!(search(root.path(), "alphaBeta", "2", "outline", &[])
        .contains("No source fit the token budget"));
}

#[test]
fn alternatives_focus_on_real_identifiers_and_preserve_later_pages() {
    let root = dense();
    for (query, id) in [
        (r#""alphaBeta""#, "quoted"),
        ("missing OR alphaBeta", "alternatives"),
        (r#"missing OR "alphaBeta""#, "mixed"),
        (r#""missing" OR alphaBeta"#, "reverse"),
        (r#""missing" OR "alphaBeta""#, "literals"),
    ] {
        let page = |cap| search(root.path(), query, cap, "outline", &["--session", id]);
        let first = page("1000");
        assert!(
            first.contains("var n0 = alphaBeta(0)") && first.contains("Outline clipped"),
            "{query}: {first}"
        );
        assert!(!first.contains("var n599 ="));
        let next = page("20000");
        for n in 0..600 {
            let line = format!("var n{n} = alphaBeta({n});");
            assert!(
                first.contains(&line) || next.contains(&line),
                "lost {line} for {query}"
            );
        }
        assert!(page("20000").contains("All results retrieved"));
        assert!(search(root.path(), query, "511", "outline", &[]).contains("No source fit"));
        assert!(!search(root.path(), query, "1000", "json", &[]).contains("var n0 ="));
        let xml = search(root.path(), query, "1000", "outline-xml", &[]);
        assert!(xml.contains("alphaBeta(0)") && xml.contains("<max_tokens>1000</max_tokens>"));
    }
}

#[test]
fn quoted_matches_show_the_whole_name_before_suffixes() {
    let root = tempfile::tempdir().unwrap();
    let mut body = String::from("function caller(){\n");
    for n in 0..300 {
        body.push_str(&format!("  var n{n} = alphaBetaOther({n});\n"));
    }
    body.push_str("  return alphaBeta();\n}\n");
    std::fs::write(root.path().join("app.js"), body).unwrap();
    for (query, id) in [
        (r#""alphaBeta""#, "one"),
        (r#"missing OR "alphaBeta""#, "two"),
    ] {
        let page = |cap| search(root.path(), query, cap, "outline", &["--session", id]);
        let first = page("517");
        assert!(first.contains("return alphaBeta();"), "{query}: {first}");
        assert!(first.contains("Focused on exact names"), "{first}");
        let rest = page("20000");
        for n in 0..300 {
            let line = format!("alphaBetaOther({n});");
            assert!(
                first.contains(&line) || rest.contains(&line),
                "{query}: lost {line}"
            );
        }
        assert!(page("20000").contains("All results retrieved"));
    }
}

#[test]
fn a_populated_page_still_delivers_its_unshown_suffix_on_retry() {
    let root = tempfile::tempdir().unwrap();
    // Standalone calls are independently pageable, unlike the single
    // oversized declaration block in the previous test.
    let mut body = String::from("function caller(){\n");
    for n in 0..300 {
        body.push_str(&format!("  alphaBetaOther({n});\n"));
    }
    body.push_str("  return alphaBeta();\n}\n");
    std::fs::write(root.path().join("app.js"), body).unwrap();
    let page = |cap| {
        search(
            root.path(),
            r#""alphaBeta""#,
            cap,
            "outline",
            &["--session", "short"],
        )
    };
    let first = page("517");
    assert!(first.contains("alphaBetaOther(0);"));
    let next = page("20000");
    let both = format!("{first}\n{next}");
    assert_eq!(both.matches("return alphaBeta();").count(), 1);
    for n in 0..300 {
        assert_eq!(both.matches(&format!("alphaBetaOther({n});")).count(), 1);
    }
    assert!(page("20000").contains("All results retrieved"));
}

#[test]
fn an_empty_disjunction_prefers_a_block_connecting_both_names() {
    let root = tempfile::tempdir().unwrap();
    let mut body = String::from("function large(){\n");
    for n in 0..300 {
        body.push_str(&format!("  var n{n} = gammaRoute({n});\n"));
    }
    body.push_str("}\n");
    std::fs::write(root.path().join("a.js"), body).unwrap();
    std::fs::write(
        root.path().join("b.js"),
        "function betaRoute(){ return gammaRoute(1); }\n",
    )
    .unwrap();
    let page = |cap| {
        search(
            root.path(),
            r#""gammaRoute" OR "betaRoute""#,
            cap,
            "outline",
            &["--session", "pair"],
        )
    };
    let first = page("512");
    assert!(
        first.contains("function betaRoute(){ return gammaRoute(1); }"),
        "{first}"
    );
    let next = page("20000");
    assert_eq!(next.matches(" = gammaRoute(").count(), 300);
    assert!(page("20000").contains("All results retrieved"));
}

#[test]
fn disjoint_merges_cannot_consume_unshown_matches() {
    let root = tempfile::tempdir().unwrap();
    for index in 0..2 {
        let mut body = format!("def run_{index}(n):\n");
        for n in 0..460 {
            let value = match n % 6 {
                0 => "stage_one(n)".to_string(),
                3 => "stage_two(n)".to_string(),
                _ => (n + 1).to_string(),
            };
            body.push_str(&format!("    n += {value}\n"));
        }
        body.push_str("    return n\n");
        std::fs::write(root.path().join(format!("f{index}.py")), body).unwrap();
    }
    for (query, id) in [
        (r#""stage_one" OR stage_two"#, "mixed"),
        ("stage_one OR stage_two", "bare"),
    ] {
        let mut seen = std::collections::HashSet::new();
        let mut done = false;
        for _ in 0..15 {
            let out = search(root.path(), query, "512", "outline", &["--session", id]);
            if out.contains("All results retrieved") {
                done = true;
                break;
            }
            let before = seen.len();
            for file in out.split("File: ").skip(1) {
                let mut rows = file.lines();
                let path = rows.next().unwrap();
                for line in rows {
                    if line.contains("n += stage_") {
                        let n = line
                            .split_whitespace()
                            .next()
                            .unwrap()
                            .parse::<usize>()
                            .unwrap();
                        seen.insert((path.to_owned(), n));
                    }
                }
            }
            assert!(seen.len() > before, "did not advance: {out}");
        }
        assert!(done);
        assert_eq!(seen.len(), 308, "{query}");
    }
}

#[test]
fn do_not_reinterpret_a_conjunction_or_an_exclusion() {
    let root = dense();
    for query in [
        "alphaBeta AND wrapper",
        "alphaBeta NOT missing",
        r#""alphaBeta" AND "wrapper""#,
    ] {
        let reply = search(root.path(), query, "1000", "outline", &[]);
        assert!(
            reply.contains("No source fit") && !reply.contains("var n0 ="),
            "{query}: {reply}"
        );
    }
}

#[test]
fn focus_exact_identifiers_across_a_large_constant() {
    let root = tempfile::tempdir().unwrap();
    let names = ["openingRate", "eveningRate", "closingRate"];
    let mut body = String::from("const rates = {\n");
    for n in 0..1200 {
        let key = match n {
            10 => names[0],
            600 => names[1],
            1190 => names[2],
            _ => &format!("slot{n}"),
        };
        body.push_str(&format!("  {key}: {{ rate: {n}, label: \"café\" }},\n"));
    }
    body.push_str("};\n");
    std::fs::write(root.path().join("prices.js"), body).unwrap();
    for format in ["outline", "outline-xml"] {
        let page = |cap| {
            search(
                root.path(),
                &names.join(" "),
                cap,
                format,
                &["--max-results", "1"],
            )
        };
        assert!(!page("511").contains("eveningRate:"));
        for cap in ["512", "1000", "1999", "2000"] {
            let out = page(cap);
            for name in names {
                assert!(
                    out.contains(&format!("{name}:")),
                    "missing {name} in {format} at {cap}"
                );
            }
            assert!(!out.contains("slot300:"));
            if format == "outline-xml" {
                assert_eq!(out.matches("<limits>").count(), 1);
                assert!(out.contains("<focused>true</focused>"));
                assert!(out.contains(&format!("<max_tokens>{cap}</max_tokens>")));
            }
        }
    }
}

#[test]
fn ordinary_hits_merged_across_a_large_gap_are_unchanged() {
    let root = tempfile::tempdir().unwrap();
    let calls = "  alpha();\n".repeat(90);
    let gap = "3,".repeat(4000);
    let body = format!("function wrapper(){{\n  alphaBeta();\n{calls}}}\nconst unrelated = [{gap}];\nfunction second(){{\n{calls}  omegaDelta();\n}}\n");
    std::fs::write(root.path().join("run.js"), body).unwrap();
    let out = search(
        root.path(),
        "alphaBeta betaGamma omegaDelta",
        "2000",
        "outline",
        &[],
    );
    assert_eq!(out.matches("alpha();").count(), 180);
    assert!(!out.contains("Focused on exact names"));
}

#[test]
fn whole_name_beats_an_oversized_split_word_without_consuming_it() {
    let root = tempfile::tempdir().unwrap();
    let mut partial = String::from("function forward(){\n");
    for n in 0..900 {
        partial.push_str(&format!("  var n{n} = alphaBetaOtherOmegaDelta({n});\n"));
    }
    partial.push_str("}\n");
    std::fs::write(root.path().join("a.js"), partial).unwrap();
    let exact = format!(
        "function z(){{\n{}  return alphaBeta();\n}}\n",
        "  harmless();\n".repeat(300)
    );
    std::fs::write(root.path().join("b.js"), exact).unwrap();
    let page = |cap| {
        search(
            root.path(),
            "alphaBeta omegaDelta futureTask",
            cap,
            "outline",
            &["--session", "match", "--max-results", "1"],
        )
    };
    let first = page("2000");
    assert!(first.contains("return alphaBeta();"));
    assert!(!first.contains("alphaBetaOtherOmegaDelta("));
    assert!(first.contains("a.js"));
    let retry = page("50000");
    assert_eq!(retry.matches("alphaBetaOtherOmegaDelta(").count(), 900);
}

fn large_handler(tag: &str) -> String {
    format!(
        "def handle_request_{tag}(task):\n{}    return task\n",
        "    one(task)\n".repeat(180)
    )
}

#[test]
fn literal_outline_charges_labels_and_only_commits_displayed_files() {
    for format in ["outline", "outline-xml"] {
        let root = tempfile::tempdir().unwrap();
        for name in ["a", "b"] {
            std::fs::write(root.path().join(format!("{name}.py")), large_handler(name)).unwrap();
        }
        let page = |limit| {
            search(
                root.path(),
                "handle_request",
                limit,
                format,
                &["--session", "labels", "--exact"],
            )
        };
        // The XML format omits the Python closing label. Two outlines
        // would fit exactly at 24 there, versus 38 in text.
        let cap = if format == "outline-xml" { "23" } else { "24" };
        let first = page(cap);
        assert!(first.contains("def handle_request_a("), "{first}");
        assert!(
            !first.contains("def handle_request_b(") && !first.contains("outline budget"),
            "{first}"
        );
        let second = page(cap);
        assert!(
            second.contains("def handle_request_b(") && !second.contains("def handle_request_a("),
            "{second}"
        );
        assert!(!page("5000").contains("def handle_request_"));
    }
}

#[test]
fn literal_hit_in_an_oversized_function_fits_after_a_small_match() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("a.py"),
        "def handle_request_a(task):\n    return task\n",
    )
    .unwrap();
    std::fs::write(root.path().join("b.py"), large_handler("b")).unwrap();
    let run = |format, extra: &[&str]| {
        let mut flags = vec!["--exact"];
        flags.extend(extra);
        search(root.path(), "handle_request", "100", format, &flags)
    };
    let page = run("outline", &[]);
    assert!(
        page.contains("def handle_request_a(") && page.contains("def handle_request_b("),
        "{page}"
    );
    assert!(!page.contains("one(task)"));
    for out in [
        run("outline", &["--max-results", "1"]),
        run("outline", &["--max-bytes", "200"]),
        run("json", &[]),
        run("xml", &[]),
    ] {
        assert!(!out.contains("def handle_request_b("), "{out}");
    }
}

#[test]
fn bounded_literal_work_defers_extra_files_instead_of_hiding_the_page() {
    let root = tempfile::tempdir().unwrap();
    for n in 0..9 {
        std::fs::write(
            root.path().join(format!("source{n}.py")),
            large_handler(&n.to_string()),
        )
        .unwrap();
    }
    let page = || {
        search(
            root.path(),
            "handle_request",
            "200",
            "outline",
            &["--exact", "--session", "many"],
        )
    };
    let first = page();
    let second = page();
    assert!(
        first.contains("Skipped files") && second.contains("def handle_request_"),
        "{first}\n{second}"
    );
    for n in 0..9 {
        let name = format!("def handle_request_{n}(");
        assert_eq!(
            first.matches(&name).count() + second.matches(&name).count(),
            1
        );
    }
    assert!(page().contains("All results retrieved"));
}

#[test]
fn oversized_literal_functions_in_one_file_can_page_independently() {
    let root = tempfile::tempdir().unwrap();
    let body = (0..5)
        .map(|i| large_handler(&i.to_string()))
        .collect::<Vec<_>>()
        .join("\n\n");
    std::fs::write(root.path().join("many.py"), body).unwrap();
    let page = || {
        search(
            root.path(),
            "handle_request",
            "40",
            "outline",
            &["--exact", "--session", "methods"],
        )
    };
    let mut shown = String::new();
    for _ in 0..5 {
        let next = page();
        if next.contains("All results retrieved") {
            break;
        }
        assert!(
            next.contains("def handle_request_") && !next.contains("outline budget"),
            "{next}"
        );
        shown.push_str(&next);
    }
    for n in 0..5 {
        assert_eq!(
            shown.matches(&format!("def handle_request_{n}(")).count(),
            1,
            "{shown}"
        );
    }
}

#[test]
fn small_pages_advance_without_consuming_deferred_matches() {
    let root = dense();
    let page = |cap| {
        search(
            root.path(),
            "alphaBeta",
            cap,
            "outline",
            &["--session", "limited"],
        )
    };
    let first = page("512");
    let second = page("512");
    let rest = page("20000");
    for part in [&first, &second] {
        assert!(part.contains("= alphaBeta("), "{part}");
        let tokens: usize = part
            .lines()
            .find_map(|l| l.strip_prefix("Total tokens returned: "))
            .unwrap()
            .parse()
            .unwrap();
        assert!((1..=512).contains(&tokens));
    }
    assert!(!second.contains("var n0 = "), "{second}");
    for n in 0..600 {
        let line = format!("var n{n} = alphaBeta({n});");
        assert!(
            [&first, &second, &rest].iter().any(|r| r.contains(&line)),
            "lost {line}"
        );
    }
    assert!(page("20000").contains("All results retrieved"));
}

#[test]
fn color_does_not_spend_the_source_budget_or_repeat_an_empty_page() {
    let root = tempfile::tempdir().unwrap();
    let mut code = String::from("function wrapper() {\n");
    for n in 0..80 {
        code.push_str(&format!("  var n{n} = [{}];\n", "alphaBeta(1),".repeat(28)));
    }
    code.push_str("}\n");
    std::fs::write(root.path().join("wrapper.js"), code).unwrap();
    let page = |color| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_probe"));
        command
            .current_dir(root.path())
            .env("HOME", root.path())
            .env("XDG_CACHE_HOME", root.path())
            .env_remove("PROBE_SESSION_ID")
            .args([
                "search",
                "alphaBeta",
                ".",
                "--max-tokens",
                "512",
                "--session",
            ]);
        if color {
            command
                .arg("with-color")
                .env_remove("NO_COLOR")
                .env("CLICOLOR_FORCE", "1");
        } else {
            command
                .arg("plain")
                .env_remove("CLICOLOR_FORCE")
                .env("NO_COLOR", "1");
        }
        let output = command.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let ansi = regex::Regex::new(r"\x1b\[[0-9;]*m").unwrap();
    // Identifier splitting may paint the two words separately.
    let painted_name =
        regex::Regex::new(r"\x1b\[[0-9;]*malpha(?:\x1b\[0m\x1b\[[0-9;]*m)?Beta\x1b\[0m").unwrap();
    let mut prior = String::new();
    for _ in 0..2 {
        let painted = page(true);
        assert!(painted_name.is_match(&painted));
        let plain = page(false);
        let evidence = |s: &str| {
            s.lines()
                .filter(|r| {
                    r.contains("var n")
                        || r.starts_with("Total tokens returned:")
                        || r.starts_with("Total bytes returned:")
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let rows = evidence(&plain);
        assert!(rows.contains("alphaBeta(1)"));
        assert_ne!(rows, prior);
        assert_eq!(evidence(&ansi.replace_all(&painted, "")), rows);
        prior = rows;
    }
}

#[test]
fn a_named_caller_can_fit_as_an_outline_across_pages() {
    let root = tempfile::tempdir().unwrap();
    let source = format!(
        "void saveOrder(Order order) {{ commit(order); }}\nvoid processBatch(Order order) {{\n{}    if (order.ready) {{\n        saveOrder(order);\n    }}\n}}\n",
        "    audit(order);\n".repeat(1800)
    );
    std::fs::write(root.path().join("batch.cpp"), source).unwrap();
    let query = "caller:saveOrder processBatch";
    let page = || {
        search(
            root.path(),
            query,
            "5000",
            "outline",
            &["--max-results", "1", "--session", "read"],
        )
    };
    let first = page();
    assert!(
        first.contains("order.ready") && first.contains("saveOrder(order);"),
        "{first}"
    );
    assert!(!first.contains("commit(order)") && first.matches("audit(order)").count() < 40);
    let second = page();
    assert!(
        second.contains("commit(order)") && !second.contains("order.ready"),
        "{second}"
    );
    assert!(page().contains("All results retrieved"));
    let xml = search(root.path(), query, "5000", "outline-xml", &[]);
    assert!(
        xml.contains("order.ready") && xml.contains("saveOrder(order);"),
        "{xml}"
    );
    for extra in [&["--max-results", "0"][..], &["--max-bytes", "300"]] {
        let out = search(root.path(), query, "5000", "outline", extra);
        assert!(!out.contains("order.ready"), "{extra:?}: {out}");
    }
    assert!(!search(root.path(), query, "10", "outline", &[]).contains("order.ready"));
}

#[test]
fn other_callers_do_not_shrink_the_requested_callers_window() {
    let root = tempfile::tempdir().unwrap();
    let mut src = format!(
        "void processBatch(Order order) {{\n{}  if (order.target) {{\n    order.region = context.region;\n{}    saveOrder(order);\n  }}\n{}}}\n",
        "  audit(order);\n".repeat(44),
        "    audit(order);\n".repeat(5),
        "  audit(order);\n".repeat(60),
    );
    for i in 0..4 {
        src.push_str(&format!(
            "void ignoreBatch{i}(Order order) {{\n{}  if (order.ready{i}) {{\n    saveOrder(order);\n  }}\n{}}}\n",
            "  audit(order);\n".repeat(1600),
            "  audit(order);\n".repeat(1900),
        ));
    }
    std::fs::write(root.path().join("orders.cpp"), src).unwrap();
    let page = search(
        root.path(),
        "caller:saveOrder processBatch",
        "5000",
        "outline",
        &[],
    );
    assert!(page.contains("order.region = context.region;"), "{page}");
    assert!(!page.contains("ignoreBatch"), "{page}");
}

#[test]
fn a_named_caller_must_contain_an_invocation() {
    for mention in [
        "// saveOrder(order);",
        r#"log("saveOrder(order);");"#,
        "copy = saveOrder;",
        // Assign an existing variable. Declaring a new variable produces
        // a short independent lexical hit before the outline fit check.
        "later = [&]() { saveOrder(order); };",
    ] {
        let root = tempfile::tempdir().unwrap();
        let source = format!(
            "void processBatch(Order order) {{\n{}    if (order.ready) {{\n        {mention}\n    }}\n}}\n",
            "    audit(order);\n".repeat(1800)
        );
        std::fs::write(root.path().join("batch.cpp"), source).unwrap();
        let text = search(
            root.path(),
            "caller:saveOrder processBatch",
            "5000",
            "outline",
            &[],
        );
        assert!(!text.contains("order.ready"), "{text}");
    }
}

#[test]
fn multiline_caller_can_fit_without_its_oversized_neighbors() {
    let root = tempfile::tempdir().unwrap();
    let filler = "    audit(order);\n".repeat(1800);
    let source = format!(
        "void processBatch(\n    Order order\n) {{\n{filler}    if (order.ready) {{\n        saveOrder(order);\n    }}\n}}\nvoid otherBatch(Order order) {{\n{filler}    if (order.retry) {{\n        saveOrder(order);\n    }}\n}}\n"
    );
    std::fs::write(root.path().join("batch.cpp"), source).unwrap();
    let text = search(
        root.path(),
        "caller:saveOrder processBatch",
        "5000",
        "outline",
        &[],
    );
    assert!(
        text.contains("order.ready") && !text.contains("order.retry"),
        "{text}"
    );
    assert!(text.contains("omitted matches"), "{text}");
}

#[test]
fn caller_context_keeps_distant_outcomes_without_the_intervening_log() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("orders.py"),
        format!(
            "async def submit(order):\n    ticket = await enqueue(order)\n{}    if ticket.rejected:\n        return rollback(ticket)\n    return ticket.receipt\n",
            "    record_metric()\n".repeat(60)
        ),
    ).unwrap();
    let out = search(root.path(), "caller:enqueue submit", "5000", "outline", &[]);
    for s in [
        "await enqueue(order)",
        "if ticket.rejected:",
        "return rollback(ticket)",
        "return ticket.receipt",
    ] {
        assert!(out.contains(s), "{out}");
    }
    assert!(out.matches("record_metric()").count() < 10, "{out}");
}

#[test]
fn named_caller_preserves_short_transaction_and_qualified_actions() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("tx.py"),
        "def retry(order, session):\n    session.begin()\n    send(order)\n    reserve(order)\n    update(order)\n    calculate(order)\n    enqueue(order)\n    record(order)\n    session.commit()\n    notify(order)\n").unwrap();
    std::fs::write(root.path().join("delivery.py"),
        "def process(order):\n    status = send(order)\n    if status.failed:\n        schedule_retry(order)\n").unwrap();
    std::fs::write(
        root.path().join("queue.py"),
        "def queue(item):\n    return send(item)\n",
    )
    .unwrap();
    let page = || {
        search(
            root.path(),
            "caller:send retry",
            "10000",
            "outline",
            &["--session", "action"],
        )
    };
    let first = page();
    for s in [
        "session.commit()",
        "notify(order)",
        "if status.failed:",
        "schedule_retry(order)",
        "Matching callers shown first",
    ] {
        assert!(first.contains(s), "{first}");
    }
    assert!(!first.contains("queue(item)"), "{first}");
    let next = page();
    assert!(
        next.contains("queue(item)") && !next.contains("send(order)"),
        "{next}"
    );
}

#[test]
fn named_caller_keeps_unscored_call_sites_once() {
    let root = tempfile::tempdir().unwrap();
    for i in 0..10 {
        let comment = if i > 0 {
            "x".repeat(520)
        } else {
            String::new()
        };
        std::fs::write(
            root.path().join(format!("task{i}.py")),
            format!("def deliver(v):\n    return process(v) # job{i}{comment}\n"),
        )
        .unwrap();
    }
    let out = search(
        root.path(),
        "caller:process deliver",
        "10000",
        "outline",
        &["--max-results", "20"],
    );
    for i in 0..10 {
        assert_eq!(
            out.matches(&format!("return process(v) # job{i}")).count(),
            1,
            "{out}"
        );
    }
}

#[test]
fn caller_continuation_includes_unchecked_files() {
    let root = tempfile::tempdir().unwrap();
    for i in 0..25 {
        let owner = if i < 17 { "retry" } else { "worker" };
        std::fs::write(
            root.path().join(format!("u{i:02}.py")),
            format!("def {owner}(v):\n    return process(v)\n"),
        )
        .unwrap();
    }
    let first = search(
        root.path(),
        "caller:process retry",
        "10000",
        "outline",
        &["--max-results", "26"],
    );
    assert!(first.contains("unchecked"), "{first}");
    let cursor = first
        .split_once("--session ")
        .unwrap_or_else(|| panic!("{first}"))
        .1
        .split_whitespace()
        .next()
        .unwrap();
    let next = search(
        root.path(),
        "caller:process retry",
        "10000",
        "outline",
        &["--max-results", "26", "--session", cursor],
    );
    let both = format!("{first}\n{next}");
    assert_eq!(both.matches("return process(v)").count(), 25, "{both}");
    for i in 0..25 {
        assert_eq!(both.matches(&format!("u{i:02}.py")).count(), 1, "{both}");
    }
}

#[test]
fn caller_reports_registration_and_captured_values_without_crossing_a_shadow() {
    let root = tempfile::tempdir().unwrap();
    for parameter in ["item", "(item)"] {
        let js = format!(
            "function publish(queue) {{
  const item = unrelated();
  const flags = derive(queue);
{}  if (paused(queue)) {{
    return;
  }}
{}  const result = queue.map({parameter} => {{
    item = prepare(item);
{}    return sendPacket(item, flags);
  }});
  if (result.length) flush(result);
}}\n",
            "  audit(queue);\n".repeat(80),
            "  updateStats(queue);\n".repeat(24),
            "    observe();\n".repeat(6),
        );
        std::fs::write(root.path().join("worker.js"), js).unwrap();
        let out = search(
            root.path(),
            "caller:sendPacket publish",
            "5000",
            "outline",
            &[],
        );
        for s in [
            "const flags = derive(queue)",
            "if (paused(queue))",
            "queue.map",
            "item = prepare(item)",
            "sendPacket(item, flags)",
            "flush(result)",
        ] {
            assert!(out.contains(s), "{s}\n{out}");
        }
        assert!(!out.contains("unrelated()"), "{out}");
        assert!(out.matches("audit(queue)").count() < 4, "{out}");
    }
}

#[test]
fn receiver_does_not_select_a_local_callback_helper() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("jobs.js"),
        format!(
            "function publish(queue) {{
  function map(fn) {{ misleadingHelper(fn); }}
{}  return queue.map(item => sendPacket(item));
}}\n",
            "  audit(queue);\n".repeat(48)
        ),
    )
    .unwrap();
    let out = search(
        root.path(),
        "caller:sendPacket publish",
        "5000",
        "outline",
        &[],
    );
    assert!(
        out.contains("sendPacket(item)") && !out.contains("misleadingHelper(fn)"),
        "{out}"
    );
}

#[test]
fn long_callbacks_keep_local_checks_on_both_sides_of_the_owner_limit() {
    let root = tempfile::tempdir().unwrap();
    for outer_size in [60, 260] {
        let text = format!(
            "function publish(queue) {{
{}  const results = queue.map(item => {{
{}    validate(item);
    audit(item);
    const result = sendPacket(item);
    logSend();
    countDispatch();
    return result;
  }});
  if (results.length) flush(results);
  return results;
}}\n",
            "  audit(queue);\n".repeat(outer_size),
            "    watch();\n".repeat(32),
        );
        std::fs::write(root.path().join("jobs.js"), text).unwrap();
        let out = search(
            root.path(),
            "caller:sendPacket publish",
            "5000",
            "outline",
            &[],
        );
        for s in [
            "queue.map",
            "validate(item);",
            "audit(item);",
            "sendPacket(item);",
            "logSend();",
            "countDispatch();",
            "flush(results)",
        ] {
            assert!(out.contains(s), "{s}\n{out}");
        }
    }
}

#[test]
fn callback_capture_can_come_from_a_destructured_binding() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("jobs.rs"),
        format!(
            "fn dispatch(events: Events) {{
    let (tx, rx) = channel();
{}    events.visit(move |event| {{
        if live(event) {{
            send_packet(tx, event);
        }}
    }});
}}\n",
            "    count_event();\n".repeat(85)
        ),
    )
    .unwrap();
    let out = search(
        root.path(),
        "caller:send_packet dispatch",
        "5000",
        "outline",
        &[],
    );
    for s in [
        "(tx, rx) = channel()",
        "events.visit(move",
        "if live(event)",
        "send_packet(tx, event)",
    ] {
        assert!(out.contains(s), "{s}\n{out}");
    }
}

#[test]
fn captured_argument_keeps_conditional_write_and_excludes_shadowed_bindings() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("worker.js");
    for (declaration, expected, forbidden) in [
        ("", "payload = updated();", "nothingUnused()"),
        (
            "const { body: payload } = message;",
            "body: payload",
            "payload = updated();",
        ),
        (
            "let payload = local();",
            "payload = local()",
            "payload = updated();",
        ),
    ] {
        let padding = "    observe();\n".repeat(32);
        let source = format!(
            "function publish(bus, message) {{
  let payload = initial();
  nothingUnused();
{padding}  if (changed()) {{
    payload = updated();
  }}
{padding}  bus.listen(() => {{
    {declaration}
{padding}    sendPacket(payload);
  }});
}}\n"
        );
        std::fs::write(&path, source).unwrap();
        let out = search(
            root.path(),
            "caller:sendPacket publish",
            "5000",
            "outline",
            &[],
        );
        assert!(
            out.contains(expected) && out.contains("sendPacket(payload)"),
            "{out}"
        );
        assert!(!out.contains(forbidden), "{out}");
        assert_eq!(out.contains("initial()"), declaration.is_empty(), "{out}");
        assert_eq!(
            out.contains("if (changed())"),
            declaration.is_empty(),
            "{out}"
        );
    }
}

#[test]
fn callback_helper_comes_from_the_nearest_lexical_scope() {
    let root = tempfile::tempdir().unwrap();
    let text = format!(
        "function publish(queue) {{
  function schedule(handler) {{ unrelated(handler); }}
{}  if (queue.active) {{
    const schedule = fn => queue.register(fn);
{}    schedule(item => sendPacket(item));
  }}
}}\n",
        "  observe();\n".repeat(40),
        "    observe();\n".repeat(24),
    );
    std::fs::write(root.path().join("delivery.js"), text).unwrap();
    let out = search(
        root.path(),
        "caller:sendPacket publish",
        "5000",
        "outline",
        &[],
    );
    assert!(
        out.contains("queue.register(fn)") && !out.contains("unrelated(handler)"),
        "{out}"
    );
}

#[test]
fn caller_keeps_both_arms_of_an_input_selected_before_the_call() {
    let root = tempfile::tempdir().unwrap();
    let text = format!(
        "fn publish(mode: Mode) {{
{}    let payload = match mode {{
        Mode::Plain => {{
            let data = prepare();
            audit();
            inspect();
            data
        }}
        Mode::Packed => {{
            let data = compress();
            audit();
            inspect();
            data
        }}
    }};
    let packet = wrap(payload);
    emit(packet);
}}\n",
        "    observe();\n".repeat(40)
    );
    std::fs::write(root.path().join("delivery.rs"), text).unwrap();
    let out = search(root.path(), "caller:emit publish", "5000", "outline", &[]);
    for s in ["prepare()", "compress()", "wrap(payload)", "emit(packet)"] {
        assert!(out.contains(s), "{s}\n{out}");
    }
}

#[test]
fn unrelated_declarations_in_an_inline_callback_do_not_capture_the_outer_name() {
    let root = tempfile::tempdir().unwrap();
    for body in [
        "const r = sendPacket(item);\n    const flag = local();\n    check(flag);\n    return r;",
        "if (enabled()) {\n      const flag = local();\n      check(flag);\n    }\n    return sendPacket(item);",
    ] {
        let source = format!(
            "function publish(queue) {{
  const flag = unrelated();
{}  return queue.map(item => {{
    {body}
  }});
}}\n",
            "  observe();\n".repeat(48),
        );
        std::fs::write(root.path().join("jobs.js"), source).unwrap();
        let out = search(root.path(), "caller:sendPacket publish", "5000", "outline", &[]);
        assert!(out.contains("sendPacket(item)") && !out.contains("unrelated()"), "{out}");
    }
}

#[test]
fn guard_after_registration_reads_the_new_result() {
    let root = tempfile::tempdir().unwrap();
    let source = format!(
        "fn publish() {{
    let res = unrelated();
{}    let res = run(|| sendPacket());
    if res.is_empty() {{ return; }}
}}\n",
        "    observe();\n".repeat(60),
    );
    std::fs::write(root.path().join("jobs.rs"), source).unwrap();
    let out = search(
        root.path(),
        "caller:sendPacket publish",
        "5000",
        "outline",
        &[],
    );
    assert!(
        out.contains("if res.is_empty()") && !out.contains("unrelated()"),
        "{out}"
    );
}

#[test]
fn oversized_callback_row_does_not_hide_the_result_consumer() {
    let root = tempfile::tempdir().unwrap();
    let source = format!(
        "fn publish() {{
{}    let res = run(|| {{
        inspect(\"{}\");
{}        sendPacket()
    }});
    match res {{
        Ok(value) => {{
{}            flush(value)
        }}
        Err(error) => abort(error),
    }}
}}\n",
        "    observe();\n".repeat(300),
        "z".repeat(640),
        "        observe();\n".repeat(8),
        "            audit();\n".repeat(8),
    );
    std::fs::write(root.path().join("jobs.rs"), source).unwrap();
    let out = search(
        root.path(),
        "caller:sendPacket publish",
        "5000",
        "outline",
        &[],
    );
    assert!(
        out.contains("sendPacket()")
            && out.contains("flush(value)")
            && !out.contains(&"z".repeat(512)),
        "{out}"
    );
}

#[test]
fn callback_guard_does_not_pull_in_the_outer_value_of_a_branch_local() {
    for (ext, header, registration, test, local, end) in [
        (
            "rs",
            "fn publish() {\n let flag = outer();",
            "run(|| {",
            "if sendPacket() {",
            "let flag = local();",
            "});\n}",
        ),
        (
            "js",
            "function publish() {\n const flag = outer();",
            "run(() => {",
            "if (sendPacket()) {",
            "const flag = local();",
            "});\n}",
        ),
        (
            "java",
            "class Jobs { void publish() {\n int unrelatedFlag = outer();",
            "run(() -> {",
            "if (sendPacket()) {",
            "int flag = local();",
            "});\n} }",
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let text = format!(
            "{header}\n{}{registration}\n{} validate();\n {test}\n  {local}\n  useFlag(flag);\n }}\n{end}\n",
            " observe();\n".repeat(48),
            " watch();\n".repeat(35),
        );
        std::fs::write(root.path().join(format!("Jobs.{ext}")), text).unwrap();
        let out = search(
            root.path(),
            "caller:sendPacket publish",
            "5000",
            "outline",
            &[],
        );
        assert!(
            out.contains("sendPacket()") && out.contains("validate();"),
            "{ext}\n{out}"
        );
        assert!(!out.contains("outer();"), "{ext}\n{out}");
    }
}

#[test]
fn caller_owns_an_immediately_invoked_function_but_not_a_stored_one() {
    for (start, end) in [("function ()", ""), ("(function ()", ")"), ("(() =>", ")")] {
        let root = tempfile::tempdir().unwrap();
        let source = format!(
            "function publish(queue) {{
  const message = prepare(queue);
  const later = function () {{
    return sendPacket(unrelated(queue));
  }};
{}  const sent = {start} {{
    return sendPacket(message);
  }}{end}();
  if (sent) flush(queue);
  return later;
}}\n",
            "  observe();\n".repeat(80),
        );
        std::fs::write(root.path().join("jobs.js"), source).unwrap();
        let page = || {
            search(
                root.path(),
                "caller:sendPacket publish",
                "5000",
                "outline",
                &["--session", "nested"],
            )
        };
        let first = page();
        for s in [
            "const message = prepare(queue)",
            "const sent =",
            "sendPacket(message)",
            "if (sent) flush(queue)",
        ] {
            assert!(first.contains(s), "{s}\n{first}");
        }
        assert!(!first.contains("unrelated(queue)"), "{first}");
        let next = page();
        assert!(
            next.contains("sendPacket(unrelated(queue))") && !next.contains("sendPacket(message)"),
            "{next}"
        );
    }
}

#[test]
fn large_direct_caller_keeps_the_argument_binding_without_the_intervening_log() {
    for count in [200, 300] {
        let root = tempfile::tempdir().unwrap();
        let source = format!(
            "def publish(queue):
{}    message = prepare(queue)
{}    return sendPacket(message)

def retry(queue):
    return sendPacket(unrelated(queue))\n",
            "    observe()\n".repeat(30),
            "    observe()\n".repeat(count),
        );
        std::fs::write(root.path().join("jobs.py"), source).unwrap();
        let page = || {
            search(
                root.path(),
                "caller:sendPacket publish",
                "5000",
                "outline",
                &["--session", "direct"],
            )
        };
        let first = page();
        assert!(
            first.contains("message = prepare(queue)") && first.contains("sendPacket(message)"),
            "{first}"
        );
        assert!(first.matches("observe()").count() < 10, "{first}");
        assert!(!first.contains("unrelated(queue)"), "{first}");
        let next = page();
        assert!(
            next.contains("sendPacket(unrelated(queue))") && !next.contains("sendPacket(message)"),
            "{next}"
        );
    }
}

#[test]
fn named_caller_page_does_not_fill_a_gap_with_the_previous_method() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("Inbox.java"),
        "class Inbox {
void deliver() {
    sendPacket(1);
    sendPacket(2);
}
void retry() {
    sendPacket(3);
}
}
class Outbox {
void retry() {
    sendPacket(4);
}
}
",
    )
    .unwrap();
    let page = || {
        search(
            root.path(),
            "caller:sendPacket deliver",
            "5000",
            "outline",
            &["--session", "methods"],
        )
    };
    let first = page();
    let next = page();
    for n in 1..=4 {
        let call = format!("sendPacket({n})");
        assert_eq!(first.contains(&call), n < 3, "{first}");
        assert_eq!(next.contains(&call), n >= 3, "{next}");
    }
}

#[test]
fn limited_caller_pages_only_expand_their_own_calls() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("jobs.py"),
        "def deliver():
    sendPacket(1)
    log()
    sendPacket(2)
",
    )
    .unwrap();
    let page = || {
        search(
            root.path(),
            "caller:sendPacket deliver",
            "5000",
            "outline",
            &["--session", "split", "--max-results", "1"],
        )
    };
    let first = page();
    let next = page();
    assert_eq!(first.matches("sendPacket(").count(), 1, "{first}");
    assert_eq!(next.matches("sendPacket(").count(), 1, "{next}");
    assert_ne!(
        first.contains("sendPacket(1)"),
        next.contains("sendPacket(1)"),
        "{first}\n{next}"
    );
}

#[test]
fn caller_limit_preserves_multiline_statements_and_guard_conditions() {
    for (statement, signature) in [
        (
            "sendPacket(\n    argOne,\n    argTwo,\n    argThree\n  );",
            "sendPacket(",
        ),
        (
            "if (sendPacket(queue)) {\n    return argOne;\n  }",
            "if (sendPacket(queue))",
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("jobs.js"),
            format!("function deliver(queue) {{\n  sendPacket(queue);\n  observe();\n  {statement}\n}}\n")
        ).unwrap();
        for count in ["1", "10"] {
            let page = || {
                search(
                    root.path(),
                    "caller:sendPacket deliver",
                    "5000",
                    "outline",
                    &["--session", count, "--max-results", count],
                )
            };
            let first = page();
            let second = if count == "1" { page() } else { String::new() };
            for reply in [&first, &second] {
                if reply.contains("argOne") {
                    if signature == "sendPacket(" {
                        assert!(
                            reply.lines().any(|line| line.ends_with("sendPacket(")),
                            "{reply}"
                        );
                    } else {
                        assert!(reply.contains(signature), "{reply}");
                    }
                }
            }
            assert!(
                first.contains("argOne") || second.contains("argOne"),
                "{first}\n{second}"
            );
            assert!(
                first.contains("sendPacket(queue);") || second.contains("sendPacket(queue);"),
                "{first}\n{second}"
            );
        }
    }
}

#[test]
fn many_sibling_callers_do_not_bury_the_only_matching_method() {
    for position in [0, 47] {
        let root = tempfile::tempdir().unwrap();
        let mut source = String::new();
        for k in 0..48 {
            let name = if k == position {
                "deliver".to_owned()
            } else {
                format!("retry{k}")
            };
            source.push_str(&format!("def {name}():\n    sendPacket({k})\n\n"));
        }
        std::fs::write(root.path().join("tasks.py"), source).unwrap();
        let page = || {
            search(
                root.path(),
                "caller:sendPacket deliver",
                "10000",
                "outline",
                &["--session", "sibling"],
            )
        };
        let first = page();
        assert!(
            first.contains(&format!("sendPacket({position})")),
            "{first}"
        );
        assert_eq!(first.matches("sendPacket(").count(), 1, "{first}");
        let rest = page();
        for k in 0..48 {
            assert_eq!(
                rest.matches(&format!("sendPacket({k})")).count(),
                usize::from(k != position),
                "{rest}"
            );
        }
    }
}

#[test]
fn distant_call_result_survives_partial_parameter_shadowing_only_until_rebound() {
    let root = tempfile::tempdir().unwrap();
    let text = format!(
        "function submit(tasks) {{
{}  let [ticket, failure] = allocateTicket();
{}  record(settings.ticket);
  tasks.map(ticket => ignore(ticket));
  tasks.map(failure => deliver(ticket, failure));
  ticket = reset();
  archive(ticket);
}}\n",
        "  observe();\n".repeat(230),
        "  observe();\n".repeat(40)
    );
    std::fs::write(root.path().join("jobs.ts"), text).unwrap();
    let out = search(
        root.path(),
        "caller:allocateTicket submit",
        "5000",
        "outline",
        &[],
    );
    assert!(
        out.contains("allocateTicket()") && out.contains("deliver(ticket, failure)"),
        "{out}"
    );
    for misleading in [
        "record(settings.ticket)",
        "ignore(ticket)",
        "archive(ticket)",
    ] {
        assert!(!out.contains(misleading), "{out}");
    }
}

#[test]
fn a_local_definition_can_replace_a_call_result() {
    let root = tempfile::tempdir().unwrap();
    let text = format!(
        "def submit():
{}    ticket = allocateTicket()
{}    send(ticket)
    def ticket():
        return new_ticket()
    archive(ticket())
    observe()
",
        "    observe()\n".repeat(230),
        "    observe()\n".repeat(40)
    );
    std::fs::write(root.path().join("jobs.py"), text).unwrap();
    let out = search(
        root.path(),
        "caller:allocateTicket submit",
        "5000",
        "outline",
        &[],
    );
    assert!(
        out.contains("allocateTicket()") && out.contains("send(ticket)"),
        "{out}"
    );
    assert!(!out.contains("archive(ticket())"), "{out}");
}

#[test]
fn sibling_registrations_can_be_deferred_without_hiding_an_early_return() {
    let root = tempfile::tempdir().unwrap();
    let text = format!(
        "function enableAll(options) {{
  const queue = [];
  if (options.disabled) {{
    return stopEarly();
  }}
{}  if (options.express) {{
    queue.push(addExpress());
  }}
{}  if (options.reporting) {{
    queue.push(addReports());
  }}
{}  return queue;
}}\n",
        "  observe();\n".repeat(6),
        "  observe();\n".repeat(9),
        "  observe();\n".repeat(21)
    );
    std::fs::write(root.path().join("jobs.js"), text).unwrap();
    let out = search(
        root.path(),
        "caller:addExpress enableAll",
        "5000",
        "outline",
        &[],
    );
    for essential in [
        "options.disabled",
        "stopEarly()",
        "options.express",
        "addExpress()",
        "return queue",
    ] {
        assert!(out.contains(essential), "{out}");
    }
    assert!(!out.contains("addReports()"), "{out}");
}

#[test]
fn a_go_switch_on_a_result_preserves_branches_and_fallthrough() {
    for dispatch in [
        "switch classifyItem() {\ncase 1:",
        "switch state {\ncase 0:\n    classifyItem()\n    fallthrough\ncase 1:",
    ] {
        let root = tempfile::tempdir().unwrap();
        let src = format!(
            "package dispatch
func consume(state int) {{
    {dispatch}
        start()
        next := setup()
        if next != nil {{
            return
        }}
        finish()
    }}
{}}}\n",
            "    observe()\n".repeat(39)
        );
        std::fs::write(root.path().join("main.go"), src).unwrap();
        let out = search(
            root.path(),
            "caller:classifyItem consume",
            "5000",
            "outline",
            &[],
        );
        assert!(
            out.contains("classifyItem()")
                && out.contains("next := setup()")
                && out.contains("if next != nil"),
            "{out}"
        );
    }
}

#[test]
fn go_guard_initializer_is_local_and_projected_results_can_reach_callbacks() {
    let root = tempfile::tempdir().unwrap();
    let text = format!(
        "package users
func publish(err error) {{
{}    item, err2 := loadItem()
    key := item.Name
    if err2 != nil {{ return }}
    if err := checkItem(); err != nil {{ return }}
{}    schedule(func() {{
        deliver(key)
    }})
    schedule(func(key string) {{
        wrongKey(key)
    }})
    store(err)
}}\n",
        "    observe()\n".repeat(230),
        "    observe()\n".repeat(38)
    );
    std::fs::write(root.path().join("items.go"), text).unwrap();
    let page = |query| search(root.path(), query, "5000", "outline", &[]);
    let out = page("caller:loadItem publish");
    assert!(
        out.contains("deliver(key)") && out.contains("key := item.Name"),
        "{out}"
    );
    assert!(!out.contains("wrongKey(key)"), "{out}");
    let guard = page("caller:checkItem publish");
    assert!(
        guard.contains("checkItem()") && !guard.contains("store(err)"),
        "{guard}"
    );
}

#[test]
fn local_callee_can_supply_the_missing_body_of_an_event_handler() {
    let root = tempfile::tempdir().unwrap();
    let text = format!(
        "function subscribe(bus) {{
{}  const makeListener = key => event => {{
    if (event.type === key) {{
      forward(event);
    }}
  }};
  const handler = makeListener('resize');
  bus.listen(handler);
{} }}\n",
        "  observe();\n".repeat(200),
        "  observe();\n".repeat(83)
    );
    std::fs::write(root.path().join("events.js"), text).unwrap();
    let out = search(
        root.path(),
        "caller:makeListener subscribe",
        "5000",
        "outline",
        &[],
    );
    assert!(
        out.contains("forward(event)")
            && out.contains("makeListener('resize')")
            && out.contains("bus.listen(handler)"),
        "{out}"
    );
}

#[test]
fn short_guarded_consumers_fit_between_multiple_large_result_users() {
    let root = tempfile::tempdir().unwrap();
    let block = format!(
        "  if (ticket) {{\n{}    flush(ticket);\n  }}\n",
        "    audit();\n".repeat(49)
    );
    let text = format!(
        "function submit() {{
{}  const ticket = allocateTicket();
{}  if (diagnostic) {{
    send(ticket);
  }}
{block}{block}  notify(ticket);
}}\n",
        "  observe();\n".repeat(234),
        "  observe();\n".repeat(34)
    );
    std::fs::write(root.path().join("jobs.ts"), text).unwrap();
    let out = search(
        root.path(),
        "caller:allocateTicket submit",
        "5000",
        "outline",
        &[],
    );
    assert!(
        out.contains("if (diagnostic)")
            && out.contains("send(ticket)")
            && out.contains("notify(ticket)"),
        "{out}"
    );
    assert!(out.matches("audit();").count() < 98, "{out}");
}

#[test]
fn a_later_guard_checks_its_initializer_before_reading_a_call_result() {
    for (init, linked) in [
        ("err := retry()", false),
        ("err = retry()", false),
        ("err := retry(err)", true),
        ("aux := other()", true),
    ] {
        let root = tempfile::tempdir().unwrap();
        let source = format!(
            "package orders
func purchase() {{
{}    item, err := loadItem()
{}    if {init}; err != nil {{
        report(err)
    }}
    submit(item)
{} }}\n",
            "    watch()\n".repeat(230),
            "    debug()\n".repeat(42),
            "    wait()\n".repeat(30)
        );
        std::fs::write(root.path().join("orders.go"), source).unwrap();
        let page = search(
            root.path(),
            "caller:loadItem purchase",
            "5000",
            "outline",
            &[],
        );
        assert_eq!(page.contains("report(err)"), linked, "{init}: {page}");
        assert!(page.contains("submit(item)"), "{page}");
    }
}

#[test]
fn named_caller_separates_actions_from_incidental_words() {
    let root = tempfile::tempdir().unwrap();
    for (file, body) in [
        ("owner.rs", "fn retry() { fetch(request); }"),
        ("outcome.rs", "fn process() -> Outcome {\n    fetch(record);\n    return Outcome::Retry;\n}"),
        ("decision.py", "def guard(state):\n    if state.retry:\n        fetch(job)"),
        ("callback.ts", "function dispatch() {\n    run(() => {\n        fetch(ticket);\n        scheduleRetry();\n    });\n}"),
        ("metric.py", "def monitor(retry_count):\n    fetch(metric)\n    log(retry_count)"),
        ("note.py", "def noise():\n    fetch(note) # retry"),
        ("stored.ts", "function store() {\n    fetch(input);\n    const deferred = () => retry(input);\n}"),
    ] {
        std::fs::write(root.path().join(file), body).unwrap();
    }
    std::fs::write(
        root.path().join("long.py"),
        format!("def retry(item):\n    fetch(item) # {}\n", "x".repeat(520)),
    )
    .unwrap();
    let page = || {
        search(
            root.path(),
            "caller:fetch retry",
            "10000",
            "outline",
            &["--session", "actions"],
        )
    };
    let first = page();
    let next = page();
    for text in [
        "fetch(request)",
        "Outcome::Retry",
        "if state.retry",
        "scheduleRetry()",
        "fetch(item)",
    ] {
        assert!(
            first.contains(text) && !next.contains(text),
            "{text}\n{first}\n{next}"
        );
    }
    for text in ["fetch(metric)", "fetch(note)", "fetch(input)"] {
        assert!(
            !first.contains(text) && next.contains(text),
            "{text}\n{first}\n{next}"
        );
    }
}

#[test]
fn named_caller_follows_direct_bindings_across_long_bodies() {
    for (file, head, gap, reset, decision, tail) in [
        (
            "batch.php",
            "<?php\nfunction submit($id, $fallback) {\n    $result = fetchOrder($id);\n",
            "    heartbeat();\n",
            "    $result = $fallback;\n",
            "    if ($result > 0) {\n        enqueue($result);\n    }\n",
            "    return;\n}\n",
        ),
        (
            "batch.swift",
            "func submit(_ id: Int, _ fallback: Int) {\n    var result = fetchOrder(id)\n",
            "    heartbeat()\n",
            "    result = fallback\n",
            "    if result > 0 {\n        enqueue(result)\n    }\n",
            "    return\n}\n",
        ),
    ] {
        for linked in [true, false] {
            let root = tempfile::tempdir().unwrap();
            let middle = if linked { "" } else { reset };
            let logs = gap.repeat(30);
            std::fs::write(
                root.path().join(file),
                format!("{head}{logs}{middle}{logs}{decision}{tail}"),
            )
            .unwrap();
            let result = search(
                root.path(),
                "caller:fetchOrder submit",
                "10000",
                "outline",
                &[],
            );
            assert!(result.contains("= fetchOrder("), "{file} {result}");
            assert_eq!(result.contains("enqueue("), linked, "{file} {result}");
            assert_eq!(result.contains("result > 0"), linked, "{file} {result}");
            assert!(
                result.matches("heartbeat()").count() < 10,
                "{file} {result}"
            );
        }
    }
}

#[test]
fn distant_callback_must_capture_the_result() {
    for (file, head, gap, shadow, capture) in [
        (
            "worker.php",
            "<?php\nfunction submit($id) {\n    $result = fetchOrder($id);\n",
            "    heartbeat();\n",
            "    consume(function ($result) { unrelated($result); });",
            "    consume(function ($arg) use ($result) { deliver($result); });",
        ),
        (
            "worker.swift",
            "func submit(_ id: Int) {\n    let result = fetchOrder(id)\n",
            "    heartbeat()\n",
            "    consume { result in unrelated(result) }",
            "    consume { arg in deliver(result) }",
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let logs = gap.repeat(35);
        std::fs::write(
            root.path().join(file),
            format!("{head}{logs}{shadow}\n{logs}{capture}\n}}\n"),
        )
        .unwrap();
        let out = search(
            root.path(),
            "caller:fetchOrder submit",
            "10000",
            "outline",
            &[],
        );
        assert!(
            out.contains("deliver(") && !out.contains("unrelated("),
            "{file} {out}"
        );
    }
}

#[test]
fn action_hint_uses_the_receiver_and_method_but_not_arguments() {
    for (file, code) in [
        (
            "worker.rb",
            "def sync\n  fetch(item)\n  cache.invalidate(item)\nend",
        ),
        (
            "worker.php",
            "<?php function sync($cache) { fetch($item); $cache->invalidate($item); }",
        ),
        (
            "worker.swift",
            "func sync() { fetch(item); cache.invalidate(item) }",
        ),
        (
            "Worker.java",
            "class Worker { void sync() { fetch(item); cache.invalidate(item); } }",
        ),
        (
            "worker.ts",
            "function sync() { fetch(item); cache.invalidate(item); }",
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("owner.py"),
            "def cache_invalidate():\n    fetch(request)\n",
        )
        .unwrap();
        std::fs::write(
            root.path().join("other.py"),
            "def other():\n    fetch(job)\n    invalidate(cache)\n",
        )
        .unwrap();
        std::fs::write(root.path().join(file), code).unwrap();
        let out = search(
            root.path(),
            "caller:fetch cache_invalidate",
            "10000",
            "outline",
            &[],
        );
        assert!(
            out.contains("fetch(request)") && out.contains("invalidate("),
            "{file} {out}"
        );
        assert!(
            out.contains("fetch(item)") || out.contains("fetch($item)"),
            "{file} {out}"
        );
        assert!(!out.contains("fetch(job)"), "{file} {out}");
    }
}

#[test]
fn common_callee_can_reach_late_owners_without_losing_other_callers() {
    let root = tempfile::tempdir().unwrap();
    for i in 0..220 {
        std::fs::write(
            root.path().join(format!("a{i:03}.py")),
            format!("def beginBatch():\n    inspect()\n\ndef other{i}():\n    writeRecord({i})\n"),
        )
        .unwrap();
    }
    for (file, body) in [
        ("z1.py", "def beginBatch():\n    writeRecord(primary)\n"),
        (
            "z2.ts",
            "function beginBatch() {\n    writeRecord(secondary);\n}\n",
        ),
        (
            "z3.go",
            "package store\nfunc beginBatch() {\n    writeRecord(backup)\n}\n",
        ),
    ] {
        std::fs::write(root.path().join(file), body).unwrap();
    }
    let page = |query, session| {
        search(
            root.path(),
            query,
            "10000",
            "outline",
            &["--session", session],
        )
    };
    let first = page("caller:writeRecord beginBatch", "broad");
    for site in ["primary", "secondary", "backup"] {
        assert!(first.contains(&format!("writeRecord({site})")), "{first}");
    }
    let next = page("caller:writeRecord beginBatch", "broad");
    assert!(next.contains("def other"), "{next}");
    let fallback = page("caller:writeRecord noSuchOwner", "other");
    assert!(fallback.contains("def other"), "{fallback}");
}

#[test]
fn member_calls_use_the_method_name_for_named_callers() {
    for (file, prefix, header, receiver, suffix) in [
        ("w.php", "<?php", "function start($w)", "$w->", ""),
        ("w.php", "<?php", "function start($w)", "$w?->", ""),
        ("w.php", "<?php", "function start($w)", "Stream::", ""),
        ("w.cs", "class App {", "void start(Stream w)", "w?.", "}"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let other = header.replace("start", "stop");
        let body = format!(
            "{prefix}\n{header} {{\n  {receiver}send(1);\n}}\n{other} {{\n  {receiver}send(2);\n}}\n{suffix}"
        );
        std::fs::write(root.path().join(file), body).unwrap();
        let out = search(root.path(), "caller:send start", "10000", "outline", &[]);
        assert!(
            out.contains("send(1)") && !out.contains("send(2)"),
            "{receiver} {out}"
        );
    }
}

#[test]
fn split_action_remains_visible_beyond_the_caller_parse_budget() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("owner.py"),
        "def cache_invalidate():\n    fetch(request)\n",
    )
    .unwrap();
    let large = format!(
        "def sync():\n    fetch(item)\n    cache.invalidate(item)\n\n{}",
        "# unrelated filler\n".repeat(29000)
    );
    assert!(large.len() > 512 * 1024);
    std::fs::write(root.path().join("sync.py"), large).unwrap();
    let out = search(
        root.path(),
        "caller:fetch cache_invalidate",
        "10000",
        "outline",
        &[],
    );
    assert!(
        out.contains("fetch(request)") && out.contains("cache.invalidate(item)"),
        "{out}"
    );
}

#[test]
fn broad_exact_keeps_guards_when_filtering_leaves_a_fitting_page() {
    let root = tempfile::tempdir().unwrap();
    for i in 0..8 {
        let code = format!(
            "def dispatch_item(task):\n    worker = task.assign()\n{}    if task.ready:\n        dispatch_pending(worker, {i})\n        finally_commit()\n",
            "    prepare(task)\n".repeat(70)
        );
        std::fs::write(root.path().join(format!("file{i:03}.py")), code).unwrap();
    }
    std::fs::write(
        root.path().join("file008.rs"),
        "#[cfg(test)]\nfn dispatch_item() {}\n",
    )
    .unwrap();
    let out = search(
        root.path(),
        "dispatch_item(",
        "1600",
        "outline",
        &["--exact"],
    );
    assert_eq!(out.matches("def dispatch_item(task)").count(), 8, "{out}");
    assert_eq!(out.matches("if task.ready:").count(), 8, "{out}");
}

#[test]
fn test_only_prefix_cannot_force_an_unbounded_literal_scan() {
    let root = tempfile::tempdir().unwrap();
    for i in 0..450 {
        std::fs::write(
            root.path().join(format!("file{i:03}.rs")),
            "#[cfg(test)]\nfn route() {\n    dispatch_item(task);\n}\n",
        )
        .unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root.path())
        .env("HOME", root.path())
        .env_remove("PROBE_SESSION_ID")
        .args([
            "search",
            "dispatch_item(",
            ".",
            "--exact",
            "--max-tokens",
            "1024",
        ])
        .output()
        .unwrap();
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{output:?}");
    assert!(
        diagnostic.contains("unchecked files") && diagnostic.contains("Narrow the search path"),
        "{diagnostic}"
    );
    let out = search(
        root.path(),
        "dispatch_item(",
        "1024",
        "outline",
        &["--exact", "--allow-tests"],
    );
    assert!(out.contains("dispatch_item(task)"), "{out}");
}

#[test]
fn broad_exact_resumes_past_test_only_batches() {
    let root = tempfile::tempdir().unwrap();
    for i in 0..45 {
        let attr = if (1..42).contains(&i) {
            "#[cfg(test)]\n"
        } else {
            ""
        };
        let code = format!("{attr}fn route() {{\n    dispatch_item(task, {i});\n}}\n");
        std::fs::write(root.path().join(format!("file{i:03}.rs")), code).unwrap();
    }
    let next = || {
        search(
            root.path(),
            "dispatch_item(",
            "1024",
            "outline",
            &["--exact", "--session", "sparse"],
        )
    };
    let first = next();
    assert!(first.contains("dispatch_item(task, 0)"), "{first}");
    let second = next();
    for i in 42..45 {
        assert!(
            second.contains(&format!("dispatch_item(task, {i})")),
            "{second}"
        );
    }
    assert_eq!(second.matches("dispatch_item(task,").count(), 3, "{second}");
    assert!(next().contains("All results retrieved"));

    std::fs::remove_file(root.path().join("file000.rs")).unwrap();
    let only_late = search(
        root.path(),
        "dispatch_item(",
        "1024",
        "outline",
        &["--exact"],
    );
    assert_eq!(
        only_late.matches("dispatch_item(task,").count(),
        3,
        "{only_late}"
    );
}

#[test]
fn broad_exact_compacts_only_when_it_gains_sites_and_pages_every_hit_once() {
    let root = tempfile::tempdir().unwrap();
    for i in 0..58 {
        let code = format!(
            "def route_{i}(task):\n{}    if task.ready:\n        dispatch_item(task, {i})\n",
            "    prepare(task)\n".repeat(28)
        );
        std::fs::write(root.path().join(format!("file{i:02}.py")), code).unwrap();
    }
    let page = |cap| {
        search(
            root.path(),
            "dispatch_item(",
            cap,
            "outline",
            &["--exact", "--session", "inventory"],
        )
    };
    let first = page("1600");
    assert!(
        first.contains("task.ready") && first.contains("dispatch_item("),
        "{first}"
    );
    assert!(
        !first.contains("prepare(task)") && first.contains("--session"),
        "{first}"
    );
    let mut seen = String::new();
    seen.push_str(&first);
    for _ in 0..5 {
        let next = page("10000");
        if next.contains("All results retrieved") {
            break;
        }
        seen.push_str(&next);
    }
    for i in 0..58 {
        let key = format!("dispatch_item(task, {i})");
        assert_eq!(seen.matches(&key).count(), 1, "{key}\n{seen}");
    }
    assert!(page("10000").contains("All results retrieved"));

    let uncapped = search(
        root.path(),
        "dispatch_item(",
        "10000",
        "outline",
        &["--exact"],
    );
    assert_eq!(uncapped.matches("dispatch_item(task,").count(), 58);
    let capped = search(
        root.path(),
        "dispatch_item(",
        "10000",
        "outline",
        &["--exact", "--max-results", "2"],
    );
    assert_eq!(capped.matches("dispatch_item(task,").count(), 2, "{capped}");
}

#[test]
fn broad_exact_keeps_small_override_outcomes_and_omits_unrelated_arm_bodies() {
    let root = tempfile::tempdir().unwrap();
    for i in 0..28 {
        let source = format!(
            "class Worker{i} {{
    void Complete() {{
        throw new RetryException({i});
    }}
    void Flush(int n, Queue q) {{
        switch(n) {{
            case 1: Prepare(\"{}\");
                q.Complete();
                break;
        }}
    }}
}}\n",
            "z".repeat(1000)
        );
        std::fs::write(root.path().join(format!("Worker{i}.cs")), source).unwrap();
    }
    let out = search(root.path(), "Complete(", "5000", "outline", &["--exact"]);
    assert!(!out.contains("zzzzzz"), "{out}");
    assert_eq!(
        out.matches("throw new RetryException(").count(),
        28,
        "{out}"
    );
    assert_eq!(out.matches("q.Complete()").count(), 28, "{out}");
}
