use std::{fs, path::Path, process::Command};
const PAIR: &str = r#""ProcessPayment" OR "CloseTicket""#;

fn search(dir: &Path, q: &str, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir)
        .env("HOME", dir)
        .env("USERPROFILE", dir)
        .env_remove("PROBE_SESSION_ID")
        .args(["search", q, "."])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn next(page: &str) -> &str {
    page.split_once("--session new:")
        .and_then(|(_, s)| s.split_whitespace().next())
        .expect(page)
}

#[test]
fn direct_method_lookup_prefers_declared_spelling_over_comment_spelling() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("generator.py"),
        "class Generator:\n    def generate(self):\n        \"\"\"Generate result.\"\"\"\n        return 67\n",
    )
    .unwrap();
    let args = ["--max-tokens", "5000"];
    let fallback = search(root, "Generate", &args);
    assert!(fallback.contains("return 67"), "{fallback}");
    for name in ["Sky", "Beam"] {
        fs::write(
            root.join(format!("{name}.cs")),
            format!("class {name} {{\n    public int Generate() {{ return 49; }}\n}}\n"),
        )
        .unwrap();
    }
    let reply = search(root, "Generate", &args);
    let primary = reply.split("Alternative").next().unwrap();
    assert!(primary.contains("public int Generate()"), "{reply}");
    assert!(reply.contains("def generate(self)"), "{reply}");
}

#[test]
fn quoted_member_calls_match_content_and_preserve_scope() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    for (name, call) in [
        ("Add", "Enqueue"),
        ("Take", "Dequeue"),
        ("Later", "EnqueueLater"),
        ("Skip", "Enqueue"),
    ] {
        fs::write(
            dir.join(format!("{name}.cs")),
            format!("class {name} {{ void Run() {{ jobs.{call}(); }} }}\n"),
        )
        .unwrap();
    }
    fs::write(dir.join("other.py"), "jobs.Enqueue()\n").unwrap();

    for scope in ["ext:cs", "lang:cs", "lang:csharp", "type:csharp"] {
        let query = format!(r#"{scope} (".Enqueue(" OR ".Dequeue(") -path:Skip.cs"#);
        let page = search(dir, &query, &[]);
        assert!(
            page.contains("Add.cs") && page.contains("Take.cs"),
            "{page}"
        );
        assert_eq!(page.matches("File: ").count(), 2, "{page}");
    }
}

#[test]
fn exact_preserves_boolean_text_and_explains_an_empty_match() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    fs::write(dir.join("use.py"), "load()\nsave()\n").unwrap();
    let query = "load OR save";
    let miss = search(dir, query, &["--exact"]);
    assert!(miss.contains("No results found"), "{miss}");
    assert!(miss.contains("omit --exact"), "{miss}");

    fs::write(dir.join("label.py"), "label = 'load OR save'\n").unwrap();
    let hit = search(dir, query, &["--exact"]);
    assert!(hit.contains("label.py") && !hit.contains("use.py"), "{hit}");
}

#[test]
fn invalid_pattern_explains_the_supported_alternative() {
    let d = tempfile::tempdir().unwrap();
    fs::write(d.path().join("calls.py"), "obj.load()\n").unwrap();
    let invalid = search(d.path(), r"ext:py /\.(load|save)\(/", &[]);
    assert!(invalid.contains("Invalid search expression"), "{invalid}");
    assert!(
        invalid.contains("/regex/") && invalid.contains(" OR "),
        "{invalid}"
    );
}

#[test]
fn literal_or_keeps_file_relevance_and_a_resumable_tail() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    fs::write(
        dir.join("a.py"),
        "def post():\n    return ProcessPayment()\n",
    )
    .unwrap();
    fs::write(
        dir.join("z.py"),
        "def CloseTicket():\n    return ProcessPayment(9)\n",
    )
    .unwrap();
    for cap in [
        vec!["--max-results", "1"],
        vec!["--max-results", "1", "--max-tokens", "10000"],
    ] {
        let first = search(dir, PAIR, &cap);
        assert!(first.contains("z.py") && !first.contains("a.py"), "{first}");
        let id = format!("new:{}", next(&first));
        let mut more = cap.clone();
        more.extend(["--session", &id]);
        let last = search(dir, PAIR, &more);
        assert!(last.contains("a.py") && !last.contains("z.py"), "{last}");
        assert!(
            !last.contains("--session <ID>") && !last.contains("matches omitted"),
            "{last}"
        );
    }
    let xml = search(
        dir,
        PAIR,
        &["--max-results", "1", "--format", "outline-xml"],
    );
    assert!(xml.contains("<truncated>true</truncated>"), "{xml}");
    let json = search(dir, PAIR, &["--max-results", "1", "--format", "json"]);
    let page: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(page["results"].as_array().unwrap().len(), 1);
    assert_eq!(page["skipped_files"].as_array().unwrap().len(), 1);
    assert!(
        page["results"][0]["file"]
            .as_str()
            .unwrap()
            .ends_with("z.py"),
        "{json}"
    );
    assert!(
        page["skipped_files"][0]["file"]
            .as_str()
            .unwrap()
            .ends_with("a.py"),
        "{json}"
    );
    let single = search(dir, r#""ProcessPayment""#, &["--max-results", "1"]);
    assert!(single.contains("a.py"), "{single}");
}

#[test]
fn a_session_only_recommends_repeating_if_it_made_progress() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    for file in ["b.py", "c.py"] {
        fs::write(
            dir.join(file),
            format!(
                "def send():\n    return ProcessPayment({}) + CloseTicket()\n",
                "1,".repeat(800)
            ),
        )
        .unwrap();
    }
    let args = [
        "--max-tokens",
        "512",
        "--session",
        "named",
        "--max-results",
        "1",
    ];
    let page = search(dir, PAIR, &args);
    assert!(
        page.contains("Increase --max-tokens") && !page.contains("--session <ID>"),
        "{page}"
    );
    fs::write(
        dir.join("a.py"),
        "def post():\n    return ProcessPayment()\n",
    )
    .unwrap();
    let first = search(dir, PAIR, &args);
    assert!(
        first.contains("return ProcessPayment()") && first.contains("--session <ID>"),
        "{first}"
    );
}

#[test]
fn hidden_source_files_are_distinguished_from_verified_matches() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    for n in 0..80 {
        fs::write(
            dir.join(format!("m{n}.py")),
            format!("def m{n}():\n    return ProcessPayment({n})\n"),
        )
        .unwrap();
    }
    let first = search(dir, PAIR, &["--max-tokens", "5000"]);
    assert!(first.contains("unchecked files"), "{first}");
    let id = format!("new:{}", next(&first));
    let more = search(dir, PAIR, &["--max-tokens", "5000", "--session", &id]);
    assert!(more.contains("return ProcessPayment("), "{more}");
}

#[test]
fn yaml_is_included_by_default_and_filtered_by_either_alias() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    fs::write(dir.join("route.yml"), "ProcessPayment: CloseTicket\n").unwrap();
    fs::write(dir.join("state.yaml"), "ProcessPayment: queue\n").unwrap();
    fs::write(dir.join("ignored.yaml"), "CloseTicket: absent\n").unwrap();
    fs::write(dir.join("other.py"), "ProcessPayment()\n").unwrap();
    let all = search(dir, PAIR, &[]);
    assert!(
        all.contains("state.yaml") && all.contains("route.yml") && all.contains("other.py"),
        "{all}"
    );
    for name in ["yaml", "yml"] {
        let out = search(dir, PAIR, &["-l", name, "--ignore", "ignored.yaml"]);
        assert!(
            out.contains("route.yml")
                && out.contains("state.yaml")
                && !out.contains("other.py")
                && !out.contains("ignored.yaml"),
            "{out}"
        );
    }
}

#[test]
fn an_opening_can_pause_before_weak_files_without_losing_them() {
    // Probe also retains the top-ranked path when it is split-only.
    check_continuation(false, false);
}

#[test]
fn a_popular_helper_cannot_promote_every_split_word_file() {
    check_continuation(true, false);
}

#[test]
fn a_unique_connection_is_visible_even_after_many_common_calls() {
    check_continuation(true, true);
}

fn check_continuation(shared: bool, distinct: bool) {
    let wrap = |n, expr: &str| {
        if distinct && n == 9 {
            format!("settleOrder({expr})")
        } else if shared {
            format!("commonHelper({expr})")
        } else {
            expr.to_owned()
        }
    };
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    for n in 1..=9 {
        let mut body = format!("def ownAPI{n}():\n");
        for j in 0..40 {
            let expr = wrap(n, &format!("ProcessPayment({j}) + CloseTicket({j})"));
            body.push_str(&format!("    x = {expr}\n"));
        }
        fs::write(dir.join(format!("direct{n}.py")), body).unwrap();
    }
    for n in 1..=11 {
        let expr = wrap(n, "process(payment) + close(ticket)");
        let body =
            format!("def weakFunc{n}(process, payment, close, ticket):\n    return {expr}\n");
        fs::write(dir.join(format!("weak{n}.py")), body).unwrap();
    }
    let pair = "ProcessPayment OR CloseTicket";
    let page = search(dir, pair, &["--max-tokens", "15000"]);
    assert!(
        page.contains("Outline paused") && !page.contains("for a larger first page"),
        "{page}"
    );
    let id = format!("new:{}", next(&page));
    let tail = search(dir, pair, &["--max-tokens", "15000", "--session", &id]);
    let paths = |s: &str| {
        s.lines()
            .filter_map(|line| line.strip_prefix("File: "))
            .map(str::to_owned)
            .collect::<std::collections::HashSet<_>>()
    };
    let (first, last) = (paths(&page), paths(&tail));
    for n in 1..=9 {
        assert!(first.iter().any(|p| p.ends_with(&format!("/direct{n}.py"))));
    }
    assert_eq!(first.len(), if shared { 11 } else { 10 });
    if distinct {
        assert!(first.iter().any(|p| p.ends_with("/weak9.py")), "{page}");
    }
    assert!(first.is_disjoint(&last));
    assert_eq!(first.len() + last.len(), 20);

    // With less space the ranker can admit every remaining file even
    // though the outline has to omit entire matches from some files.
    if shared && !distinct {
        let args = ["--max-tokens", "2400", "--session", "small-page"];
        let pages: Vec<_> = (0..4).map(|_| search(dir, pair, &args)).collect();
        assert!(pages[2].contains("(outline budget)"), "{}", pages[2]);
        assert!(pages[2].contains("--session <ID>"), "{}", pages[2]);
        assert!(
            pages[3].contains("File: ") && !pages[3].contains("--session <ID>"),
            "{}",
            pages[3]
        );
    }
}

fn calculation(name: &str, statements: usize) -> String {
    let mut code = format!("fn {name}(mut payload: i32) -> i32 {{\n");
    for i in 0..statements {
        code.push_str(&format!("    payload = (payload * 17 + {i}) % 113;\n"));
    }
    code.push_str("    return payload;\n}\n");
    code
}

#[test]
fn named_bodies_never_displace_another_direct_name() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    fs::write(dir.join("calc.rs"), calculation("calculateRate", 24)).unwrap();
    fs::write(dir.join("save.rs"), calculation("removeRecord", 37)).unwrap();
    for format in ["outline", "outline-xml"] {
        for (budget, body) in [("512", false), ("1700", true)] {
            let out = search(
                dir,
                "calculateRate OR removeRecord",
                &[
                    "--max-tokens",
                    budget,
                    "--session",
                    "new",
                    "--format",
                    format,
                ],
            );
            assert!(
                out.contains("fn calculateRate") && out.contains("fn removeRecord"),
                "{out}"
            );
            assert_eq!(out.contains("17 + 11) % 113"), body, "{out}");
            assert!(!out.contains("17 + 33) % 113"), "{out}");
        }
    }
}

#[test]
fn declared_functions_are_distinct_from_their_keyword_and_export_wrapper() {
    for ext in ["js", "jsx", "mjs", "cjs", "ts", "tsx"] {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path();
        let source = "function ProcessPayment(value) {\n    const amount = value + 15;\n    const limit = amount * 12;\n    const charge = limit - 100;\n    const discount = charge / 2;\n    const finalCost = limit - discount;\n    return finalCost;\n}\n";
        for header in ["", "export "] {
            fs::write(dir.join(format!("bill.{ext}")), format!("{header}{source}")).unwrap();
            let out = search(dir, PAIR, &["--max-tokens", "5000"]);
            assert!(out.contains("const charge = limit - 100;"), "{ext} {out}");
            let raw = search(dir, PAIR, &["--format", "json"]);
            let data: serde_json::Value = serde_json::from_str(&raw).unwrap();
            let block = &data["results"][0];
            assert_eq!(block["lines"], serde_json::json!([1, 8]), "{ext} {out}");
            assert!(block["code"]
                .as_str()
                .unwrap()
                .contains("return finalCost;"));
        }
    }
}

#[test]
fn a_large_explicit_declaration_stays_compact() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    fs::write(dir.join("calc.rs"), calculation("calculateRate", 120)).unwrap();
    let out = search(
        dir,
        r#""calculateRate" OR "removeRecord""#,
        &["--max-tokens", "20000"],
    );
    assert!(
        out.contains("fn calculateRate") && !out.contains("17 + 65) % 113"),
        "{out}"
    );
}

#[test]
fn generator_search_has_a_real_declaration_boundary() {
    for ext in ["js", "jsx", "mjs", "cjs", "ts", "tsx"] {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path();
        let file = dir.join(format!("queue.{ext}"));
        let source="function prior() {\n  return 1;\n}\n\nfunction* jumpSeries(buffer) {\n  yield* buffer;\n}\n\ntest('unrelated', () => {});\n";
        fs::write(&file, source).unwrap();
        for (q, args) in [
            ("jumpSeries", &["--format", "json", "--exact"][..]),
            ("jumpSeries OR reduceSeries", &["--format", "json"][..]),
        ] {
            let raw = search(dir, q, args);
            let data: serde_json::Value = serde_json::from_str(&raw).unwrap();
            let block = &data["results"][0];
            assert_eq!(block["lines"], serde_json::json!([5, 7]), "{ext} {raw}");
            assert!(block["code"].as_str().unwrap().contains("yield* buffer"));
            assert!(!raw.contains("unrelated"), "{raw}");
        }
        if ext.starts_with("ts") {
            fs::write(&file,"function prior() { return 2; }\nfunction jumpSeries(i: string): string;\nfunction other() { return 1; }\n").unwrap();
            let raw = search(dir, "jumpSeries", &["--format", "json", "--exact"]);
            let data: serde_json::Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(
                data["results"][0]["lines"],
                serde_json::json!([2, 2]),
                "{ext} {raw}"
            );
        }
    }
}

#[test]
fn too_large_exact_matches_are_distinct_from_absent_names() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    fs::write(
        dir.join("lib.ts"),
        format!(
            "function jumpSeries(i: number) {{\n{}  return i;\n}}\n",
            "  i = i * 2 + 8;\n".repeat(180)
        ),
    )
    .unwrap();
    let args = ["--exact", "--format", "plain", "--max-tokens", "512"];
    let limited = search(dir, "jumpSeries", &args);
    assert!(
        limited.contains("Matches found") && limited.contains("--format outline"),
        "{limited}"
    );
    assert!(!limited.contains("No results found") && !limited.contains("exact=false"));
    let missing = search(dir, "unrelatedName", &args);
    assert!(
        missing.contains("No results found") && missing.contains("exact=false"),
        "{missing}"
    );
}

#[test]
fn ambient_signatures_do_not_pull_in_unrelated_neighbors() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    fs::write(dir.join("apis.ts"),"function previous() {}\ndeclare function processMessages(i: number): string;\nfunction another() {}\n").unwrap();
    let out = search(dir, "processMessages", &["--exact", "--format", "json"]);
    let data: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        data["results"][0]["lines"],
        serde_json::json!([2, 2]),
        "{out}"
    );
}

#[test]
fn boolean_hint_respects_prose_and_explicit_literals() {
    let d = tempfile::tempdir().unwrap();
    fs::write(
        d.path().join("api.py"),
        "obj.load()\nobj.save()\n# /\\.load|save/\n",
    )
    .unwrap();
    let miss = search(d.path(), "read or write", &["--exact"]);
    assert!(!miss.contains("omit --exact"), "{miss}");
    let invalid = search(d.path(), r"ext:py /\.load|save/", &[]);
    assert!(
        invalid.contains("Invalid search expression") && !invalid.contains("File: "),
        "{invalid}"
    );
    let literal = search(d.path(), r"/\.load|save/", &["--exact"]);
    assert!(literal.contains("File: "), "{literal}");
}
