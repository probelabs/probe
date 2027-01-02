//! Scoped CLI searches must retain path syntax through parsing and ranking.
use probe_code::search::{elastic_query::parse_query, filters::SearchFilters};
use std::{fs, process::Command};
use tempfile::tempdir;

#[test]
fn filters_are_literal_operands_in_grouped_queries() {
    let query =
        r#"(fetch OR write) AND file:src/**/*.rs ext:rs,ts dir:snake_case filename:TaskQueue.rs"#;
    let (filters, terms) = SearchFilters::extract_and_simplify(parse_query(query, false).unwrap());
    assert_eq!(filters.file_patterns, ["src/**/*.rs"]);
    assert_eq!(filters.extensions, ["rs", "ts"]);
    assert_eq!(filters.dir_patterns, ["snake_case"]);
    assert_eq!(filters.exact_filenames, ["TaskQueue.rs"]);
    assert!(terms.is_some());
}

#[test]
fn relative_paths_and_globs_are_rooted_and_preserve_directory_scope() {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for sub in ["", "client_api", "old"] {
        let folder = root.join(sub);
        fs::create_dir_all(&folder).unwrap();
        fs::write(
            folder.join("job_state.py"),
            "def fetch_item():\n    return 23\n\ndef store_item():\n    return 42\n",
        )
        .unwrap();
    }
    let full = root.join("old/job_state.py");
    for (i, (filter, expected)) in [
        ("file:job_state.py", "job_state.py"),
        ("path:client_api/job_state.py", "client_api/job_state.py"),
        ("file:client_api/*.py", "client_api/job_state.py"),
        ("file:**/job_state.py dir:old", "old/job_state.py"),
        (
            "filename:job_state.py dir:client_api",
            "client_api/job_state.py",
        ),
        ("filename:\"job_state.py\" dir:missing", ""),
        ("filename:job_state.py file:nope/*.py", ""),
        (&format!("file:{}", full.display()), "old/job_state.py"),
    ]
    .iter()
    .enumerate()
    {
        let output = Command::new(env!("CARGO_BIN_EXE_probe"))
            .env("HOME", &root)
            .env_remove("PROBE_DEBUG")
            .env_remove("DEBUG")
            .args([
                "search",
                &format!(r#"{filter} ("fetch_item" OR "store_item")"#),
            ])
            .arg(&root)
            .args(["--format", "json", "--session", &format!("scope-{i}")])
            .output()
            .unwrap();
        assert!(output.status.success(), "{filter}: {:?}", output.stderr);
        let page: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let rows = page["results"].as_array().unwrap();
        assert_eq!(rows.is_empty(), expected.is_empty(), "{filter} {page}");
        for row in rows {
            assert_eq!(
                root.join(row["file"].as_str().unwrap()),
                root.join(expected),
                "{filter}"
            );
        }
    }
}

#[test]
fn a_directory_is_a_component_and_recursion_is_explicit() {
    use std::path::Path;
    for (hint, expected) in [
        ("dir:lib", [true, true, false]),
        ("file:./lib/*.py", [true, false, false]),
        ("file:lib/**/*.py", [true, true, false]),
        ("file:*.py", [true, true, true]),
    ] {
        let (filters, _) = SearchFilters::extract_and_simplify(parse_query(hint, false).unwrap());
        let actual = ["lib/job.py", "lib/nested/job.py", "lib2/job.py"]
            .map(|file| filters.matches_file(Path::new(file)));
        assert_eq!(actual, expected, "{hint}");
    }
}

#[test]
fn exclusions_cannot_become_inclusions() {
    use std::path::Path;
    let ast = parse_query(
        "needle ext:py|ext:js -dir:cache -file: src/skip_me.py",
        false,
    )
    .unwrap();
    for (filters, rest) in [
        SearchFilters::extract_and_simplify(ast.clone()),
        SearchFilters::extract_and_simplify_with_autodetect(ast),
    ] {
        assert!(rest.is_some());
        assert_eq!(filters.extensions, ["py", "js"]);
        for f in [
            "cache/foo.py",
            "src/cache/a.js",
            "src/skip_me.py",
            "src/app.rs",
        ] {
            assert!(!filters.matches_file(Path::new(f)), "{f}");
        }
        for f in ["cache2/foo.py", "src/a.js", "skip_me.py"] {
            assert!(filters.matches_file(Path::new(f)), "{f}");
        }
    }
}

#[test]
fn inline_scope_limits_the_definition_pool_and_preserves_session_identity() {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for sub in ["src", "elsewhere"] {
        fs::create_dir(root.join(sub)).unwrap();
    }
    let file = root.join("src/work.py");
    fs::write(
        &file,
        concat!(
            "from elsewhere.util import charge_card\n\n",
            "def build_invoice(amount):\n    return charge_card(amount) + 81\n\n",
            "def run_job(x):\n    return build_invoice(x)\n",
        ),
    )
    .unwrap();
    fs::write(
        root.join("elsewhere/util.py"),
        concat!(
            "def charge_card(value):\n    return value + 999\n\n",
            "def build_invoice(amount):\n    return charge_card(amount) + 91\n",
        ),
    )
    .unwrap();
    let run = |query: &str, args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_probe"))
            .env("HOME", &root)
            .env("PROBE_TRACE_RETRIEVAL", "1")
            .env("PROBE_CAPTURE_SPANS", "1")
            .env_remove("PROBE_SESSION_ID")
            .env_remove("PROBE_DEBUG")
            .args(["search", query])
            .arg(&root)
            .args(["--format", "outline"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{query} {out:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        let trace = String::from_utf8(out.stderr).unwrap();
        assert!(trace.contains("PROBE_FOLLOW_SCOPE filtered"), "{trace}");
        assert!(
            !text.contains(" + 999") && !text.contains(" + 91") && !text.contains("util.py"),
            "{query} {text}"
        );
        for line in trace
            .lines()
            .filter_map(|s| s.strip_prefix("probe-retrieval "))
        {
            let stage: serde_json::Value = serde_json::from_str(line).unwrap();
            if stage[0] == "scope" {
                assert_eq!(stage[1], serde_json::json!([file]), "{query}");
            }
        }
        text
    };
    for query in [
        "dir:src build_invoice charge_card",
        "build_invoice path:src/**/*.py",
        "build_invoice AND dir:src",
        "path:src/work.py AND build_invoice",
        "filename:work.py build_invoice run_job",
        "build_invoice run_job path:src/*.py charge_card",
    ] {
        let result = run(query, &[]);
        assert!(
            result.contains("Implementation") && result.contains(" + 81"),
            "{query} {result}"
        );
        if query.contains(" AND ") {
            assert!(
                result.contains("return build_invoice(x)"),
                "{query} {result}"
            );
        }
    }
    for query in [
        "dir:src (build_invoice OR charge_card)",
        "build_invoice AND charge_card dir:src",
        "build_invoice AND dir:src charge_card",
        "dir:src build_invoice callers",
        "build_invoice -dir:elsewhere",
        "dir:src \"build_invoice\"",
        "dir:src +build_invoice",
        "dir:src build_invoice()",
    ] {
        assert!(!run(query, &[]).contains("Implementation"), "{query}");
    }
    assert!(!run("dir:src build_invoice", &["--reranker", "lexical"]).contains("Implementation"));
    assert!(!run("build_invoice AND dir:src", &["--no-merge"]).contains("Implementation"));
    assert!(
        !run("build_invoice AND dir:src", &["--reranker", "lexical"]).contains("Implementation")
    );
    let opts = ["--session", "scope", "--max-results", "1"];
    let first = run("dir:src build_invoice", &opts);
    let next = run("dir:src build_invoice", &opts);
    assert!(
        first.contains(" + 81") && !first.contains("return build_invoice(x)"),
        "{first}"
    );
    assert!(
        !next.contains(" + 81") && next.contains("return build_invoice(x)"),
        "{next}"
    );
    assert!(!run("dir:src build_invoice", &opts).contains("File:"));
    // The explicit spelling has its own cursor, even though it ranks the
    // same definition first and retains callers for the next page.
    assert!(run("build_invoice AND dir:src", &opts).contains(" + 81"));
    assert!(run("build_invoice AND dir:src", &opts).contains("return build_invoice(x)"));
    assert!(run("build_invoice path:src/work.py", &opts).contains(" + 81"));
}

#[test]
fn exact_search_keeps_a_literal_conjunction_and_filter_spelling() {
    let dir = tempdir().unwrap();
    let query = "startTask AND dir:src";
    fs::write(dir.path().join("notice.txt"), query).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .env("HOME", dir.path())
        .env_remove("PROBE_SESSION_ID")
        .args(["search", "--exact", query])
        .arg(dir.path())
        .output()
        .unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        output.status.success() && text.contains("notice.txt"),
        "{text}"
    );
    assert!(!text.contains("Implementation"), "{text}");
}

#[test]
fn an_empty_scope_suggests_only_verified_alternatives_without_widening_the_search() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("pkg")).unwrap();
    fs::write(
        root.join("pkg/jobs.py"),
        "def schedule_job(): return 12345\n",
    )
    .unwrap();
    fs::write(root.join("main.py"), "def other(): pass\n").unwrap();
    fs::write(
        root.join("pkg/main.py"),
        "def schedule_job(): return 22345\n",
    )
    .unwrap();
    let run = |q: &str, opts: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(root)
            .env("HOME", root)
            .env_remove("PROBE_SESSION_ID")
            .env_remove("PROBE_DEBUG")
            .args(["search", q, "."])
            .args(opts)
            .output()
            .unwrap();
        assert!(out.status.success(), "{q} {out:?}");
        let result = String::from_utf8(out.stdout).unwrap();
        assert!(
            !result.contains("12345") && !result.contains("22345"),
            "{q} {result}"
        );
        result
    };
    let outline = ["--format", "outline"];
    for query in [
        "schedule_job path:pkg",
        "(schedule_job OR publish_job) path:pkg",
        "path:pkg (schedule_job AND publish_job)",
        "schedule_job file:pkg/",
        r#"(schedule_job OR "publish_job" OR run_job) path:./pkg/"#,
    ] {
        let specific = run(query, &outline);
        assert!(
            specific.contains(
                "No files match the literal path. To search this directory, use path:pkg/**/*"
            ),
            "{query} {specific}"
        );
        assert!(!specific.contains("No searchable files"));
    }
    assert!(run("schedule_job ext:rs", &outline).contains("Check the file filters"));
    assert!(!run("missing_symbol ext:py", &outline).contains("No searchable files"));
    for query in [
        "schedule_job file:jobs.py",
        "file:jobs.py (schedule_job OR publish_job)",
        "schedule_job OR publish_job OR delete_job file:jobs.py",
    ] {
        let result = run(query, &outline);
        assert!(result.contains("use filename:jobs.py"), "{query} {result}");
    }
    for query in [
        "schedule_job file:main.py",
        "bogus_value path:pkg/jobs.py",
        "schedule_job file:absent.py",
        "file:jobs.py",
        "path:pkg",
        "schedule_job file:jobs.py dir:missing",
        "schedule_job file:*.js",
        "schedule_job OR path:pkg",
        "schedule_job OR publish_job OR file:jobs.py",
        "schedule_job OR -publish_job file:jobs.py",
        "path:pkg OR schedule_job",
        "schedule_job file:jobs.py/",
        "schedule_job path:pkg//",
        "(schedule_job OR publish_job) OR path:pkg",
        "path:pkg (schedule_job) OR (publish_job)",
        "(schedule_job OR -publish_job) path:pkg",
        "path:pkg (schedule_job AND NOT publish_job)",
        "(schedule_job OR publish_job) path:pkg ext:py",
        r#"path:pkg (schedule_job OR "jobs.py")"#,
    ] {
        let result = run(query, &outline);
        assert!(
            !result.contains("use path:") && !result.contains("use filename:"),
            "{query} {result}"
        );
    }
    assert!(!run(
        "(schedule_job OR publish_job) path:pkg/",
        &["--ignore", "pkg/**"]
    )
    .contains("use path:"));
    assert!(!run("schedule_job path:pkg", &["--language", "rust"]).contains("use path:"));
    let json = run("schedule_job file:jobs.py", &["--format", "json"]);
    assert!(!json.contains("use filename:"));
    serde_json::from_str::<serde_json::Value>(&json).unwrap();
}

#[test]
fn a_nested_directory_retry_keeps_the_original_scope_empty() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    for parent in ["first", "second"] {
        let folder = root.join(parent).join("jobs");
        fs::create_dir_all(&folder).unwrap();
        fs::write(
            folder.join(format!("{parent}.py")),
            format!("def schedule_job(): return '{parent}'\n"),
        )
        .unwrap();
    }
    let run = |query: &str, flags: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(root)
            .env("HOME", root)
            .env_remove("PROBE_SESSION_ID")
            .env_remove("PROBE_DEBUG")
            .args(["search", query, "."])
            .args(flags)
            .output()
            .unwrap();
        assert!(out.status.success(), "{query} {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    for field in ["path:jobs", "file:jobs/"] {
        let text = run(&format!("schedule_job {field}"), &[]);
        assert!(text.contains("use dir:jobs"), "{text}");
        assert!(
            !text.contains("File: ") && !text.contains("def schedule_job"),
            "{text}"
        );
    }
    let retry = run("schedule_job dir:jobs", &[]);
    assert!(
        retry.contains("first.py") && retry.contains("second.py"),
        "{retry}"
    );
    for query in [
        "schedule_job path:./jobs",
        "schedule_job path:missing/jobs",
        "schedule_job path:jobs ext:rs",
        "schedule_job OR path:jobs",
        "schedule_job path:job*",
        "schedule_job path:absent",
    ] {
        let text = run(query, &[]);
        assert!(!text.contains("use dir:"), "{query} {text}");
    }
    for flags in [
        ["--language", "rust"],
        ["--ignore", "**/jobs/**"],
        ["--format", "json"],
    ] {
        let text = run("schedule_job path:jobs", &flags);
        assert!(!text.contains("use dir:"), "{flags:?} {text}");
    }
}

#[test]
fn an_incidental_stem_match_cannot_hide_the_requested_identifier() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/other.py"), "def emptiness(): return 777\n").unwrap();
    fs::write(
        root.join("src/check.py"),
        "def is_empty(items): return not items\n",
    )
    .unwrap();
    for q in [
        "is_empty",
        "dir:src is_empty",
        "is_empty filename:check.py",
        "is_empty lang:python",
        "is_empty items path:src/*.py",
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(root)
            .env("HOME", root)
            .env_remove("PROBE_SESSION_ID")
            .args(["search", q, ".", "--format", "outline"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{q} {out:?}");
        let page = String::from_utf8(out.stdout).unwrap();
        assert!(page.contains("def is_empty("), "{q}: {page}");
    }
}

#[test]
fn all_stop_word_components_still_identify_a_literal_symbol() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("valid.py"), "def is_it(): return True\n").unwrap();
    fs::write(dir.path().join("wrong.py"), "def is_it(): return False\n").unwrap();
    for q in ["is_it filename:valid.py", "file:valid.py is_it is_in"] {
        let out = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .env_remove("PROBE_SESSION_ID")
            .args(["search", q, ".", "--format", "outline"])
            .output()
            .unwrap();
        let page = String::from_utf8(out.stdout).unwrap();
        assert!(
            out.status.success() && page.contains("def is_it()") && !page.contains("wrong.py"),
            "{q}: {page}"
        );
    }
}

#[test]
fn command_examples_keep_filename_and_directory_restrictions() {
    for (query, expected) in [
        (
            r#"How does "--debug" compare to --dry-run in "options.rs"?"#,
            "options.rs",
        ),
        (
            r#"filename:driver.py parse_options --tag=blue"#,
            "driver.py",
        ),
        (r#"Which flags affect --max-count=3 in "ui.ts"?"#, "ui.ts"),
    ] {
        let ast = parse_query(query, false).unwrap();
        let (filters, content) = SearchFilters::extract_and_simplify_with_autodetect(ast);
        assert_eq!(filters.exact_filenames, [expected], "{query}");
        assert!(content.is_some());
    }
    let ast = parse_query("file:src/*.go parse_args --quiet -deprecated", false).unwrap();
    let (filters, content) = SearchFilters::extract_and_simplify_with_autodetect(ast);
    assert_eq!(filters.file_patterns, ["src/*.go"]);
    assert!(content.is_some());
    for query in [
        r#""cli.rs" --dry-run AND"#,
        "parse_args ) filename:cli.rs --debug",
        r#"lookup ext:rs AND "unterminated"#,
    ] {
        assert!(parse_query(query, false).is_err(), "{query}");
    }
}

#[test]
fn scope_recovery_never_leaks_into_another_file_or_breaks_json() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    for file in ["host.py", "other.py"] {
        fs::write(
            root.join(file),
            format!("def hydrate_config():\n    return '{file}'\n"),
        )
        .unwrap();
    }
    let run = |q: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(root)
            .env("HOME", root)
            .env_remove("PROBE_SESSION_ID")
            .env_remove("PROBE_DEBUG")
            .env_remove("DEBUG")
            .args(["search", "--format", "json", "--", q, "."])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let s = String::from_utf8(out.stdout).unwrap();
        serde_json::from_str::<serde_json::Value>(&s).unwrap_or_else(|e| panic!("{q} {e} {s}"));
        s
    };
    for q in [
        r#""host.py" hydrate_config --quiet"#,
        "filename:host.py hydrate_config --set=abc",
    ] {
        let s = run(q);
        assert!(s.contains("host.py") && !s.contains("other.py"), "{q}: {s}");
    }
    for q in [
        "filename:host.py hydrate_config AND",
        "hydrate_config file:",
        "hydrate_config ext:,",
        "hydrate_config file:(host.py)",
        "hydrate_config --quiet file:",
        "hydrate_config --quiet file:(host.py)",
        "hydrate_config --quiet ext:,",
        "hydrate_config ) file:host.py --quiet",
        r#"hydrate_config file:host.py AND "a"#,
        r#"hydrate_config --dry-run in "host.py": what happens?"#,
    ] {
        let s = run(q);
        assert!(!s.contains("other.py"), "{q}: {s}");
    }
}

#[test]
fn prose_with_an_option_can_point_to_a_nested_basename_without_reading_it() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(
        root.join("src/start.py"),
        "def RenderList(): return 776255\n",
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root)
        .env("HOME", root)
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .args([
            "search",
            r#"How does --one-line affect "RenderList" output? Check file:start.py"#,
            ".",
            "--format",
            "outline",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("use filename:start.py"), "{text}");
    assert!(!text.contains("776255"));
}

#[test]
fn filename_can_supply_a_required_term_for_an_existing_content_hit() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let text = "def encode_value():\n    return 125\n";
    for name in ["widget.py", "other.py"] {
        fs::write(root.join(name), text).unwrap();
    }
    let run = |query: &str, extra: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(root)
            .env("HOME", root)
            .env_remove("PROBE_SESSION_ID")
            .env_remove("PROBE_DEBUG")
            .args(["search", query, ".", "--format", "outline"])
            .args(extra)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    for query in [
        r#"+"widget missing" +encode"#,
        r#"other +"widget missing" +encode"#,
    ] {
        let s = run(query, &[]);
        assert!(!s.contains("encode_value"), "{query}: {s}");
    }
    let found = run("+widget +encode", &[]);
    assert!(
        found.contains("widget.py")
            && found.contains("encode_value")
            && !found.contains("other.py"),
        "{found}"
    );
    assert!(!run("+widget +encode ext:rs", &[]).contains("encode_value"));
    assert!(!run("+widget +encode", &["--exclude-filenames"]).contains("encode_value"));
}

#[test]
fn command_examples_respect_intersecting_scopes_and_reject_conflicts() {
    let query = r#"path:src/* "args.rs" --color=always"#;
    let ast = parse_query(query, false).unwrap();
    let (filters, _) = SearchFilters::extract_and_simplify_with_autodetect(ast);
    assert!(filters.matches_file(std::path::Path::new("src/args.rs")));
    assert!(!filters.matches_file(std::path::Path::new("tools/args.rs")));
    assert!(!filters.matches_file(std::path::Path::new("src/args.py")));
    assert!(parse_query(r#"ext:py "args.rs" --color"#, false).is_err());
    for operand in [r#"-"skipped.rs""#, r#"+"needed.rs""#] {
        let ast = parse_query(&format!("parse_args --color {operand}"), false).unwrap();
        let (filters, _) = SearchFilters::extract_and_simplify_with_autodetect(ast);
        assert!(filters.is_empty());
    }
}

#[test]
fn quoted_empty_example_is_distinct_from_an_absent_operand() {
    let q = r#"Which parser handles a value with type: "" when no header is present?"#;
    assert!(parse_query(q, false).is_ok());
    for q in ["lookup ext:,", "lookup file:", "lookup file:(main.rs)"] {
        assert!(parse_query(q, false).is_err(), "{q}");
    }
}

#[test]
fn basename_hint_identifies_only_one_safe_searchable_path() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    for file in [
        "app/services/queue.py",
        "web/Sender.py",
        "api/sender.py",
        "a/shared.rs",
        "b/shared.rs",
        "unsafe name/hidden.py",
        "unsafe\u{202e}name/direction.py",
        "日本語/設定.py",
        "ignored/queue.py",
        "ignored/private.rs",
        "app/skip_test.go",
    ] {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "def schedule_job():\n    return 872452\n").unwrap();
    }
    fs::create_dir(root.join(".git")).unwrap();
    fs::write(root.join(".gitignore"), "ignored/\n").unwrap();
    let run = |query: &str, args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(root)
            .env("HOME", root)
            .env_remove("PROBE_SESSION_ID")
            .env_remove("PROBE_DEBUG")
            .args(["search", query, ".", "--format", "outline"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{query} {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let query = "schedule_job file:queue.py";
    let msg = run(query, &[]);
    assert!(msg.contains("Found app/services/queue.py."), "{msg}");
    assert!(
        !msg.contains("872452") && !msg.contains("ignored/"),
        "{msg}"
    );
    let (_, filter) = msg.trim_end().rsplit_once("use ").unwrap();
    assert_eq!(filter, "filename:queue.py");
    assert!(run(&format!("schedule_job {filter}"), &[]).contains("872452"));
    assert!(run("schedule_job file:設定.py", &[]).contains("Found 日本語/設定.py."));
    for file in ["sender.py", "shared.rs", "hidden.py", "direction.py"] {
        let msg = run(&format!("schedule_job file:{file}"), &[]);
        assert!(
            msg.contains(&format!("use filename:{file}")) && !msg.contains("Found "),
            "{msg}"
        );
    }
    for (query, args) in [
        ("schedule_job file:private.rs", &[][..]),
        ("schedule_job file:skip_test.go", &[]),
        ("schedule_job file:queue", &[]),
        ("schedule_job file:wrong/queue.py", &[]),
        // Preserve the existing exact-spelling requirement for advice.
        ("schedule_job file:Queue.py", &[]),
        ("schedule_job file:queue.py/", &[]),
        (query, &["--ignore", "app/**"]),
        (query, &["--language", "rust"]),
    ] {
        let msg = run(query, args);
        assert!(
            !msg.contains("use filename:")
                && !msg.contains("Found app/")
                && !msg.contains("Found ignored/"),
            "{query} {args:?} {msg}"
        );
    }
}

#[test]
fn scoped_preview_preserves_uses_when_adjusting_limits_and_sharing_lines() {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(
        root.join("src/work.py"),
        "def build_invoice(amount):\n    return amount + 81\n\ndef run_job(x):\n    return build_invoice(x)\n\ndef generate_invoice(amount):\n    return amount + 42\n",
    ).unwrap();
    let run = |query: &str, args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(&root)
            .env("HOME", &root)
            .env_remove("PROBE_SESSION_ID")
            .env_remove("PROBE_DEBUG")
            .args(["search", query, ".", "--format", "outline"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{query} {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    for opts in [&[][..], &["--max-results", "20"], &["--max-bytes", "30000"]] {
        let msg = run("build_invoice AND dir:src", opts);
        assert!(
            msg.contains("+ 81") && msg.contains("return build_invoice(x)"),
            "{opts:?} {msg}"
        );
        if opts.first() == Some(&"--max-results") {
            assert!(msg.contains("generate_invoice"), "{msg}");
        }
    }
    for (i, source) in [
        "function startServer() {\n console.log('Ready');\n} startServer();\n",
        "startServer(); function startServer() { return 42; }\n",
        "function startServer() { return 1; } export function entry() { return startServer(); }\n",
    ]
    .iter()
    .enumerate()
    {
        fs::write(root.join("src/app.js"), source).unwrap();
        let msg = run(
            "startServer AND file:src/app.js",
            &["--session", &format!("entry-{i}"), "--max-results", "1"],
        );
        assert_eq!(msg.matches("startServer();").count(), 1, "{msg}");
        assert_eq!(msg.matches("function startServer").count(), 1, "{msg}");
    }
}

#[test]
fn a_body_hit_keeps_a_matched_short_function_without_expanding_large_ones() {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::create_dir(root.join("logic")).unwrap();
    let file = root.join("logic/cache.py");
    let run = |source: &str| {
        fs::write(&file, source).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(&root)
            .env("HOME", &root)
            .env_remove("PROBE_SESSION_ID")
            .env_remove("PROBE_DEBUG")
            .args(["search", "prune AND dir:logic", ".", "--max-tokens", "5000"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let start="def prune(items):\n    count = prune_rate\n    while count:\n        key = choose(items)\n        items.pop(key)\n        count -= 1\n";
    let msg = run(&format!("{start}    save(items)\n"));
    assert_eq!(msg.matches("save(items)").count(), 1, "{msg}");
    let msg = run(&format!(
        "{start}{}    save(items)\n",
        "    inspect(items)\n".repeat(80)
    ));
    assert!(
        msg.contains("prune_rate") && msg.matches("inspect(items)").count() < 10,
        "{msg}"
    );
}

#[test]
fn small_limits_keep_the_smaller_match_and_full_pages_avoid_duplicates() {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::create_dir(root.join("src")).unwrap();
    let file = root.join("src/app.js");
    let run = |query: &str, args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(&root)
            .env("HOME", &root)
            .env_remove("PROBE_SESSION_ID")
            .env_remove("PROBE_DEBUG")
            .args(["search", query, "."])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    fs::write(
        &file,
        "function startServer() {return 42;} startServer();\n",
    )
    .unwrap();
    let query = "startServer AND file:src/app.js";
    let limited = run(query, &["--max-bytes", "45"]);
    assert!(
        limited.contains("return 42;") && !limited.contains("startServer();"),
        "{limited}"
    );
    let whole = run(query, &[]);
    assert!(
        whole.contains("Implementation") && whole.contains("startServer();"),
        "{whole}"
    );
    fs::write(
        &file,
        "function startServer() {return 42;} function run() {\n startServer();\n}\n",
    )
    .unwrap();
    let whole = run(query, &["--max-results", "20"]);
    assert_eq!(whole.matches("function startServer").count(), 1, "{whole}");
    assert!(whole.contains("startServer();"), "{whole}");
    fs::write(
        &file,
        "function startServer() {return 42;} function run() {\n log();\n startServer();\n}\n",
    )
    .unwrap();
    let whole = run(query, &["--max-results", "20"]);
    assert_eq!(whole.matches("function startServer").count(), 1, "{whole}");
    assert!(
        whole.contains("Implementation") && whole.contains("startServer();"),
        "{whole}"
    );
    fs::write(root.join("src/work.py"),
        "def prune(items):\n    count = prune_rate\n    while count:\n        key = choose(items)\n        items.pop(key)\n        count -= 1\n    save(items)\n").unwrap();
    for args in [["--max-bytes", "60"], ["--max-tokens", "16"]] {
        let msg = run("prune", &args);
        assert!(msg.contains("prune_rate"), "{msg}");
    }
    let body = fs::read_to_string(root.join("src/work.py")).unwrap();
    let method = format!("    {}", body.trim_end().replace('\n', "\n    "));
    fs::write(
        root.join("src/work.py"),
        format!("class Cache:\n{method}\n"),
    )
    .unwrap();
    // A tree-sitter node starts after the leading four spaces.
    for bytes in method.len() - 5..=method.len() {
        let msg = run("prune", &["--max-bytes", &bytes.to_string()]);
        assert!(msg.contains("prune_rate"), "{bytes} {msg}");
    }
}

#[test]
fn scoped_continuation_only_offers_matches_the_outline_did_not_show() {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::create_dir(root.join("src")).unwrap();
    let run = |pattern: &str, args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_probe"))
            .env("HOME", &root)
            .env_remove("PROBE_DEBUG")
            .env_remove("PROBE_SESSION_ID")
            .current_dir(&root)
            .args(["search", pattern, ".", "--max-tokens", "10000"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };

    fs::write(root.join("src/jobs.py"), "def list_jobs(batch):\n    return [j for j in batch if j.ready]\n\ndef collect(batch):\n    tasks = list_jobs(batch)\n    return [run(item) for item in tasks]\n\ndef list_jobs_pending(batch):\n    return [j for j in batch if not j.ready]\n\ndef list_other_jobs(batch):\n    return len(batch)\n").unwrap();
    let pattern = "list_jobs AND dir:src";
    for opts in [
        &[][..],
        &["--max-results", "20"][..],
        &["--max-bytes", "30000"][..],
    ] {
        let first = run(pattern, opts);
        assert!(
            first.contains("tasks = list_jobs(batch)") && !first.contains("list_jobs_pending"),
            "{first}"
        );
        let session = first
            .split("--session ")
            .nth(1)
            .and_then(|s| s.split_whitespace().next())
            .unwrap_or_else(|| panic!("{first}"));
        assert!(session.starts_with("new:"), "{first}");
        let mut args = opts.to_vec();
        args.extend(["--session", session]);
        let next = run(pattern, &args);
        assert!(
            next.contains("list_jobs_pending") && next.contains("list_other_jobs"),
            "{next}"
        );
        assert!(
            !next.contains("def list_jobs(") && !next.contains("tasks = list_jobs("),
            "{next}"
        );
    }

    // The caller's return is also a weak match in a separate block.
    let gap = "    path = normalize(path)\n".repeat(6);
    fs::write(root.join("src/mini.py"),format!("def fetch_token(path):\n    return path.read_text()\n\n\ndef launch(path):\n{gap}    active = fetch_token(path)\n{gap}    return fetch_token_backup(active)\n")).unwrap();
    let query = "fetch_token AND file:src/mini.py";
    for opts in [
        &["--max-results", "3"][..],
        &["--max-results", "3", "--session", "scoped-return"][..],
    ] {
        let first = run(query, opts);
        assert!(
            first.contains("return fetch_token_backup(active)"),
            "{first}"
        );
        assert!(
            !first.contains("deferred") && !first.contains("next page"),
            "{first}"
        );
    }
}

#[test]
fn scoped_owner_signatures_leave_room_for_an_earlier_outcome() {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::create_dir(root.join("src")).unwrap();
    for owner in ["Red", "Green", "Blue"] {
        fs::write(
            root.join(format!("src/{owner}.py")),
            format!(
                "class {owner}:
    def settle(self):
        if self.settle_rate == 0:
            self.clear()
            self.reset()
        else:
            limit = self.size // self.settle_rate
            for entry in self.oldest(limit):
                self.remove(entry)
                self.audit(entry)
"
            ),
        )
        .unwrap();
    }
    for opts in [&[][..], &["--max-results", "20"], &["--max-bytes", "30000"]] {
        let out = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(&root)
            .env("HOME", &root)
            .env_remove("PROBE_SESSION_ID")
            .env_remove("PROBE_DEBUG")
            .args(["search", "settle AND dir:src", ".", "--max-tokens", "10000"])
            .args(opts)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let body = String::from_utf8(out.stdout).unwrap();
        assert_eq!(body.matches("self.audit(entry)").count(), 3, "{body}");
    }
}

#[test]
fn a_scoped_extract_hint_does_not_replace_the_continuation() {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::create_dir(root.join("large")).unwrap();
    for owner in ["Alpha", "Beta"] {
        let mut code = format!(
            "package scoped\ntype {owner} struct {{}}\nfunc (a {owner}) SendPacket(v int) int {{\n"
        );
        for i in 0..50 {
            if i == 22 {
                code.push_str("    v += Alpha{}.SendPacket(22)\n");
            } else {
                code.push_str(&format!("    v += Observe({i})\n"));
            }
        }
        code.push_str(&format!("    return v\n}}\nfunc Client{owner}() int {{\n    return {owner}{{}}.SendPacket(11)\n}}\nfunc Other{owner}() int {{\n    return Send(300)\n}}\n"));
        fs::write(root.join(format!("large/{owner}.go")), code).unwrap();
    }
    let run = |opts: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(&root)
            .env("HOME", &root)
            .env_remove("PROBE_SESSION_ID")
            .env_remove("PROBE_DEBUG")
            .args([
                "search",
                "SendPacket AND dir:large",
                ".",
                "--max-tokens",
                "300",
            ])
            .args(opts)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let first = run(&[]);
    let token = first
        .split("--session ")
        .nth(1)
        .and_then(|s| s.split_whitespace().next())
        .unwrap_or_else(|| panic!("{first}"));
    assert!(
        first.contains("extract") && token.starts_with("new:"),
        "{first}"
    );
    let second = run(&["--session", token]);
    assert!(
        second.contains("Session ID:") && second.contains("SendPacket(22)"),
        "{second}"
    );
}
