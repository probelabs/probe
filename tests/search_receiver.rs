//! A dotted caller is a receiver spelling. Do not silently widen it to a keyword search.
use std::{
    fs,
    process::{Command, Output},
};
use tempfile::TempDir;

const QUERY: &str = "caller:audit.send";

fn project(files: &[(&str, &str)]) -> TempDir {
    let root = tempfile::tempdir().unwrap();
    for (path, text) in files {
        fs::write(root.path().join(path), text).unwrap();
    }
    root
}

fn run(root: &TempDir, query: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root.path())
        .env("HOME", root.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", query, "."])
        .args(args)
        .output()
        .unwrap()
}

fn outline(root: &TempDir, query: &str, args: &[&str]) -> String {
    let out = run(root, query, args);
    assert!(out.status.success(), "{query} {args:?} {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn check_late_call(decoy: &str, count: usize, call: &str) {
    let root = project(&[("z.js", call)]);
    for i in 0..count {
        fs::write(root.path().join(format!("a{i:03}.js")), decoy).unwrap();
    }
    for flags in [
        &[][..],
        &["--max-tokens", "5000"],
        &["--max-tokens", "10000"],
    ] {
        let page = outline(&root, QUERY, flags);
        assert!(page.contains("(301)"), "{flags:?}\n{page}");
        assert!(!page.contains("(909)"), "{flags:?}\n{page}");
    }
}

#[test]
fn late_optional_receiver_survives_common_method_name() {
    check_late_call(
        "function job() { other.send(909); }\n",
        300,
        "function job() { audit?.send(301); }\n",
    );
}

#[test]
fn literal_distractors_cannot_fill_the_entire_syntax_batch() {
    check_late_call(
        "function job() { return \"audit.send(909)\"; }\n",
        220,
        "function job() { audit.send(301); }\n",
    );
}

#[test]
fn matches_only_complete_receiver_identifiers() {
    let root = project(&[
        ("job.js", "function job() { audit.send(101); }\n"),
        ("longer.js", "function job() { notaudit.send(909); }\n"),
        (
            "underscore.js",
            "function job() { other_audit.send(909); }\n",
        ),
        ("dollar.js", "function job() { $audit.send(909); }\n"),
        (
            "private.js",
            "class Job { #audit; run() { this.#audit.send(909); } }\n",
        ),
        // U+0301 is a valid identifier continuation in JavaScript.
        (
            "accent.js",
            "function job() { cafe\u{301}audit.send(909); }\n",
        ),
        ("reference.js", "function job() { return audit.send; }\n"),
        (
            "unbound.js",
            "function job() { const handler = audit.send; other.send(909); }\n",
        ),
    ]);
    let out = outline(&root, QUERY, &[]);
    assert!(out.contains("audit.send(101)"), "{out}");
    assert!(
        !out.contains("(909)") && !out.contains("reference.js"),
        "{out}"
    );
}

#[test]
fn dotted_suffix_checks_every_component_and_accepts_optional_access() {
    let root = project(&[
        (
            "receiver.ts",
            "function save() { this.services.audit.send(101); }\n",
        ),
        (
            "chain.ts",
            "function save() { app?.services?.audit?.send(102); }\n",
        ),
        (
            "spaces.ts",
            "function save() { services . audit . send(103); }\n",
        ),
        (
            "prefix.ts",
            "function save() { notservices.audit.send(909); }\n",
        ),
        ("other.ts", "function save() { other.audit.send(909); }\n"),
        (
            "nested.ts",
            "function save() { services.other.audit.send(909); }\n",
        ),
    ]);
    let out = outline(&root, "caller:services.audit.send", &[]);
    for n in 101..=103 {
        assert!(out.contains(&format!("({n})")), "missing {n}\n{out}");
    }
    assert!(!out.contains("(909)"), "{out}");
}

#[test]
fn recognized_receiver_calls_across_languages() {
    let root = project(&[
        ("router.go", "package p\nfunc route() { audit.send(101) }\n"),
        ("router.py", "def route():\n    return audit.send(102)\n"),
        ("router.ts", "function route() { audit?.send(103); }\n"),
        ("router.rs", "fn route() { audit.send::<u32>(104); }\n"),
        (
            "Router.java",
            "class Router { void route() { audit.send(105); } }\n",
        ),
        (
            "Router.cs",
            "class Router { void Route() { audit?.send(106); } }\n",
        ),
        ("router.cpp", "void route() { audit.send(107); }\n"),
        ("router.rb", "def route\n  audit.send(108)\nend\n"),
    ]);
    let out = outline(&root, QUERY, &[]);
    for n in 101..=108 {
        assert!(out.contains(&format!("({n})")), "missing {n}\n{out}");
    }
}

fn mixed() -> TempDir {
    project(&[
        ("match.js", "function save() { audit.send(101); }\n"),
        ("other.js", "function save() { other.send(909); }\n"),
        ("comment.js", "// audit.send(909)\n"),
        ("quoted.js", "const example = \"audit.send(909)\";\n"),
        ("literal.js", "const query = \"caller:audit.send\";\n"),
    ])
}

#[test]
fn exact_bypasses_receiver_parsing() {
    let out = outline(&mixed(), QUERY, &["--exact"]);
    assert!(
        out.contains("literal.js") && out.contains("const query"),
        "{out}"
    );
    assert!(!out.contains("match.js") && !out.contains("(909)"), "{out}");
}

#[test]
fn unsupported_options_cannot_fall_back_to_unrelated_matches() {
    let root = mixed();
    for (query, flags) in [
        (QUERY, &["--format", "json"][..]),
        (QUERY, &["--format", "xml"]),
        (QUERY, &["--files-only"]),
        (QUERY, &["--dry-run"]),
        (QUERY, &["--no-merge"]),
        (QUERY, &["--max-results", "4"]),
        (QUERY, &["--reranker", "lexical"]),
        ("caller:audit.send ext:js", &[]),
        ("caller:audit.send save", &[]),
    ] {
        let out = run(&root, query, flags);
        let text = String::from_utf8(out.stdout).unwrap();
        if !out.status.success() {
            let error = format!("{text}\n{}", String::from_utf8_lossy(&out.stderr)).to_lowercase();
            assert!(
                (error.contains("caller") || error.contains("receiver"))
                    && ["use ", "try ", "requires", "remove ", "without", "only"]
                        .iter()
                        .any(|s| error.contains(s)),
                "{query} {flags:?}\n{error}"
            );
            continue;
        }
        assert!(text.contains("match.js"), "{query} {flags:?}\n{text}");
        for excluded in ["other.js", "comment.js", "quoted.js", "literal.js", "(909)"] {
            assert!(
                !text.contains(excluded),
                "{query} {flags:?} leaked {excluded}\n{text}"
            );
        }
        if flags == ["--format", "json"] {
            let json: serde_json::Value = serde_json::from_str(&text).unwrap();
            let hits = json["results"].as_array().unwrap();
            assert!(
                hits.iter().any(|hit| hit["code"]
                    .as_str()
                    .is_some_and(|code| code.contains("audit.send(101)"))),
                "{text}"
            );
        }
    }
}

#[test]
fn caller_spelling_survives_trivia_without_accepting_invalid_strings() {
    let root = project(&[
        (
            "worker.ts",
            "function run() { audit /* local */ . /* op */ send(301); }\n",
        ),
        (
            "worker.go",
            "package worker\nfunc run() { audit /* local */ . send(302) }\n",
        ),
        ("broken.py", "def run():\n    log(\"audit.send(909)\n"),
        ("worker.rs", "fn run() { audit./* op */send(303); }\n"),
    ]);
    let page = outline(&root, QUERY, &[]);
    for n in [301, 302, 303] {
        assert!(page.contains(&format!("({n})")), "{page}");
    }
    assert!(!page.contains("909"), "{page}");
    let result = run(&root, "(caller:audit.send)", &[]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("--exact"));
}

#[test]
fn unresolved_macro_input_is_discoverable_but_does_not_count_as_a_call() {
    let root = project(&[("x.rs", "fn examine() { opaque!(audit.send(909)); }\n")]);
    for with_call in [false, true] {
        if with_call {
            fs::write(root.path().join("y.rs"), "fn run() { audit.send(202); }\n").unwrap();
        }
        let page = outline(&root, QUERY, &[]);
        assert_eq!(page.contains("202"), with_call, "{page}");
        assert!(!page.contains("909"), "{page}");
        assert!(
            page.contains("Unverified macro rows: 1") && page.contains("--exact 'audit.send'"),
            "{page}"
        );
    }
}

fn captions(page: &str) -> Vec<&str> {
    page.lines()
        .filter(|line| line.starts_with("Calls "))
        .collect()
}

#[test]
fn receiver_captions_separate_matching_rows_from_context_and_inline_callbacks() {
    let root = project(&[(
        "dispatch.js",
        "function dispatch(items, audit) {
  other.send(90);
  audit.send(1);
  other.send(91);
  audit.send(2);
  items.forEach(item => audit.send(item));
}
function first() { audit.send(3); } function second() { audit.send(4); }
",
    )]);
    for args in [&[][..], &["--format", "outline", "--max-tokens", "5000"]] {
        let page = outline(&root, QUERY, args);
        assert!(
            page.contains("other.send(90)") && page.contains("other.send(91)"),
            "{page}"
        );
        // Two owners share line 8. A single name would misattribute one call.
        assert_eq!(
            captions(&page),
            [
                "Calls 3,5 in dispatch (L1)",
                "Calls 6 inside anonymous function under dispatch (L1)",
                "Calls 8",
            ],
            "{page}"
        );
    }
}

#[test]
fn receiver_caption_does_not_attribute_a_stored_lambda_to_its_creator() {
    let root = project(&[(
        "schedule.py",
        "def schedule(audit):\n    pending = lambda: audit.send(1)\n    return pending\n",
    )]);
    let page = outline(&root, QUERY, &["--max-tokens", "10000"]);
    assert!(page.contains("audit.send(1)"), "{page}");
    assert_eq!(captions(&page), ["Calls 2"], "{page}");
}

#[test]
fn receiver_captions_respect_format_and_budget() {
    let root = mixed();
    for args in [
        &["--files-only"][..],
        &["--max-bytes", "2000"],
        &["--max-tokens", "500"],
        &["--format", "json"],
    ] {
        let page = outline(&root, QUERY, args);
        assert!(page.contains("match.js"), "{args:?}\n{page}");
        assert!(!page.contains("Calls "), "{args:?}\n{page}");
        if args != ["--files-only"] {
            assert!(page.contains("audit.send(101)"), "{args:?}\n{page}");
        }
        if args == ["--format", "json"] {
            let json: serde_json::Value = serde_json::from_str(&page).unwrap();
            assert_eq!(json["results"].as_array().unwrap().len(), 1, "{page}");
        }
    }
}

#[test]
fn stateless_receiver_replay_hashes_only_captions_that_fit() {
    let root = project(&[]);
    for j in 0..5 {
        let source: String = (j * 25..j * 25 + 25)
            .map(|i| format!(
                "function dispatch{i:03}(audit) {{\n  guard();\n  audit.send({i});\n  after();\n}}\n"
            ))
            .collect();
        fs::write(root.path().join(format!("calls{j}.js")), source).unwrap();
    }
    let file = root.path().join("calls0.js");
    let original = fs::read_to_string(&file).unwrap();
    let renamed = original.replacen("dispatch000", "dispatchZZZ", 1);
    for count in ["2", "85"] {
        let mut args = vec!["--max-tokens", "2000", "--max-results", count];
        let page = outline(&root, QUERY, &args);
        assert!(page.contains("audit.send(0);"), "{page}");
        assert!(!page.contains("function dispatch000"), "{page}");
        if count == "2" {
            assert!(
                captions(&page).contains(&"Calls 3 in dispatch000 (L1)"),
                "{page}"
            );
        } else {
            assert!(captions(&page).is_empty(), "{page}");
        }
        let cursor = page.split_whitespace().last().unwrap();
        assert!(cursor.starts_with("new:"), "{page}");
        args.extend(["--session", cursor]);
        let check_resume = |next: &str| {
            assert!(next.contains(&format!("audit.send({count});")), "{next}");
            assert!(!next.contains("audit.send(0);"), "{next}");
        };
        check_resume(&outline(&root, QUERY, &args));

        // The changed identifier lies outside every visible source window.
        // Only the shorter first page had room to show it in a caption.
        fs::write(&file, &renamed).unwrap();
        let replay = run(&root, QUERY, &args);
        fs::write(&file, &original).unwrap();
        if count == "2" {
            assert!(!replay.status.success(), "{replay:?}");
            assert!(
                String::from_utf8_lossy(&replay.stderr).contains("first page changed"),
                "{replay:?}"
            );
        } else {
            assert!(replay.status.success(), "{replay:?}");
            check_resume(&String::from_utf8(replay.stdout).unwrap());
        }
    }
}

#[test]
fn session_offers_unseen_receiver_calls_across_whole_files_and_stops_at_the_end() {
    let root = project(&[]);
    for j in 0..3 {
        let src = (j * 25..(j + 1) * 25)
            .map(|i| {
                format!(
            "function dispatch{i:03}(audit) {{\n  guard();\n  audit.send({i});\n  after();\n}}\n"
        )
            })
            .collect::<String>();
        fs::write(root.path().join(format!("calls{j}.js")), src).unwrap();
    }
    let mut session = String::from("new");
    let mut seen = std::collections::HashSet::new();
    for page in 1..=3 {
        let out = outline(
            &root,
            QUERY,
            &[
                "--max-results",
                "25",
                "--max-tokens",
                "5000",
                "--session",
                &session,
            ],
        );
        assert_eq!(out.contains("--session <ID>"), page < 3, "{out}");
        if page == 1 {
            session = out
                .lines()
                .find_map(|s| s.strip_prefix("Session ID: "))
                .unwrap()
                .to_owned();
        }
        for line in out.lines() {
            if let Some((_, suffix)) = line.split_once("audit.send(") {
                assert!(seen.insert(suffix.to_string()), "duplicate {line}");
            }
        }
        assert_eq!(seen.len(), page * 25, "{out}");
    }
}

#[test]
fn receiver_forms_verify_the_called_member_before_suggesting_a_line() {
    // A rival field access can legitimately be visible as context. Only
    // actual matches should have a Calls label.
    for (path, src, want) in [
        ("relay.php", "<?php\nfunction publish($audit) {\n  $audit->send(...);\n  $audit?->send(...$items);\n  $audit->send(5);\n  return $audit->send;\n}\n", "Calls 4,5 in publish (L2)"),
        ("Relay.kt", "fun publish(audit: Audit) {\n  audit?.send(3)\n  audit. /* payload */ send<String>(s)\n  val saved = audit.send\n}\n", "Calls 2,3 in publish (L1)"),
        ("Relay.scala", "object Relay {\n  def publish(audit: Audit) = {\n    audit.send[String](s)\n    audit.send\n  }\n}\n", "Calls 3 in publish (L2)"),
        ("relay.lua", "function publish(audit)\n  audit:send(3)\n  audit.send(4)\n  local saved = audit.send\nend\n", "Calls 2,3 in publish (L1)"),
        ("relay.dart", "class Relay {\n  void publish(Audit audit) {\n    audit.send<String>(s);\n    audit?.send(5);\n    final saved = audit.send;\n  }\n}\n", "Calls 3,4 in publish (L2)"),
        ("relay.cpp", "void publish(Audit* audit) {\n  audit->send<int>(5);\n  app::audit::send();\n}\n", "Calls 2,3 in publish (L1)"),
        ("relay.ts", "function publish(audit?: Audit) {\n  audit!.send(5);\n}\n", "Calls 2 in publish (L1)"),
    ] {
        let root=project(&[(path,src)]);
        let out=outline(&root,QUERY,&["--max-tokens","5000"]);
        assert_eq!(captions(&out),[want],"{path}\n{out}");
    }
}

#[test]
fn labels_do_not_cross_the_callee_or_treat_a_write_as_a_call() {
    let root=project(&[
        ("post.php","<?php function f($audit) {\n $audit . send();\n $$audit->send();\n $obj->$audit->send();\n $audit->send(...);\n}\n"),
        ("post.js","const callback = audit => send();\n"),
        ("post.rb", "def update(audit)\n  audit.send = 2\nend\n"),
        ("post.dart","void f() { /* nested /* ignored */ audit.send(5); */ }\n"),
        ("Post.java","class Post { void run() { accept(audit -> send()); } }\n"),
        ("post.kt","val x = audit::send\n"),
        ("post.cpp","int dispatch() { return ::send(); }\n"),
    ]);
    for q in [QUERY, "caller:return.send"] {
        let out = outline(&root, q, &["--max-tokens", "5000"]);
        assert!(!out.contains("File: "), "{q}\n{out}");
    }
}

#[test]
fn wrapped_calls_keep_the_receiver_and_outer_context() {
    let root=project(&[("calls.kt", "fun publish() {\n  before()\n  path\n    .audit\n    ?.send(7)\n  after()\n  other.send(8)\n}\n")]);
    for cap in ["5000", "10000"] {
        let out = outline(&root, "caller:path.audit.send", &["--max-tokens", cap]);
        assert_eq!(captions(&out), ["Calls 5 in publish (L1)"], "{out}");
        for text in ["before()", "  path\n", ".audit\n", "?.send(7)", "after()"] {
            assert!(out.contains(text), "{out}");
        }
        assert!(!out.contains("other.send"), "{out}");
    }
}

#[test]
fn module_aliases_and_method_references_do_not_share_receiver_labels() {
    let root = project(&[(
        "post.ex",
        "App.Audit.send(1)\nApp.Audit.send do :ok end\nApp.Audit.send\n",
    )]);
    for q in ["caller:App.Audit.send", "caller:Audit.send"] {
        let page = outline(&root, q, &[]);
        assert_eq!(captions(&page), ["Calls 1,2"], "{page}");
    }
}

#[test]
fn unrelated_lines_cannot_crowd_out_a_wrapped_call() {
    check_late_call(
        "function job(audit) {\n  let x = audit.pending;\n  other.send(909);\n}\n",
        690,
        "function job(audit) {\n  audit /* keep\n  this comment\n  */.send(301);\n}\n",
    );
}

#[test]
fn invocation_labels_distinguish_executable_uses_and_callback_boundaries() {
    for (path, query, src, want) in [
        (
            "publish.cpp", QUERY,
            "template<class T> void submit(T *audit) {\n bool b = noexcept(audit->send());\n using Out = decltype(audit->send());\n audit->template send<int>(1);\n}\n",
            "Calls 4 in submit (L1)",
        ),
        (
            "publish.php", QUERY,
            "<?php function submit($audit) {\n Config::$$audit->send();\n Config::$audit->send();\n}\n",
            "Calls 3 in submit (L1)",
        ),
        (
            "publish.scala", QUERY,
            "object C {\n def submit() = xs.map(audit.send(_: Int))\n}\n",
            "Calls 2 inside anonymous function under submit (L2)",
        ),
        (
            "publish.kt", QUERY,
            "fun submit(audit: Audit?) {\n  audit!!.send()\n}\n",
            "Calls 2 in submit (L1)",
        ),
        (
            "publish.ex", "caller:Audit.send",
            "@spec submit() :: Audit.send()\nquote(do: Audit.send())\nquote(do: unquote(Audit.send()))\nquote(unquote: false, do: unquote(Audit.send()))\n",
            "Calls 3",
        ),
    ] {
        let root = project(&[(path, src)]);
        let out = outline(&root, query, &["--max-tokens", "5000"]);
        assert_eq!(captions(&out), [want], "{path}\n{out}");
    }
}

#[test]
fn a_busy_project_cannot_hide_an_exact_receiver_behind_similar_spellings() {
    check_late_call(
        "function task() {\n workaudit.send(909);\n auditA.send(909);\n audit.pending; other.send(909);\n /* duplicate */ other.send(909);\n}\n",
        690,
        "function job(audit) {\n audit // audit from the caller\n .send(301);\n}\n",
    );
}

#[test]
fn comments_and_static_properties_preserve_the_receiver_chain() {
    for (path, query, src, want) in [
        (
            "publish.js", QUERY,
            "function submit(audit) {\n audit\n /*\n transport\n send */ .send(1)\n}\n",
            "Calls 5 in submit (L1)",
        ),
        (
            "publish.lua", QUERY,
            "function submit(audit)\n audit\n --[[\n transport\n ]] :send(1)\nend\n",
            "Calls 5 in submit (L1)",
        ),
        (
            "publish.php", "caller:App.audit.send",
            "<?php function submit() {\n App::$$audit->send(1);\n App::$audit->send(2);\n}\n",
            "Calls 3 in submit (L1)",
        ),
        (
            "submit.ex", "caller:Audit.send",
            "quote([unquote: false], do: unquote(Audit.send()))\nquote([bind_quoted: [x: Audit.send()]], do: x)\n",
            "Calls 2",
        ),
    ] {
        let root = project(&[(path, src)]);
        let out = outline(&root, query, &["--max-tokens", "5000"]);
        assert_eq!(captions(&out), [want], "{path}\n{out}");
    }
}

#[test]
fn literal_rust_keywords_and_lua_long_brackets_are_verified_by_syntax() {
    for (file, query, code, want) in [
        (
            "filter.rs", "caller:match.type",
            "fn run(r#match: Hooks) {\n r#match.r#type();\n r#match.subtype();\n}\n",
            "Calls 2 in run (L1)",
        ),
        (
            "queue.lua", QUERY,
            "local function submit(audit)\n audit --[==[ literal ]]\n   send the event\n ]==]\n :send(7)\nend\n",
            "Calls 5 in submit (L1)",
        ),
    ] {
        let root=project(&[(file, code)]);
        let out=outline(&root, query,&["--max-tokens","5000"]);
        assert_eq!(captions(&out),[want],"{file}\n{out}");
    }
}

#[test]
fn multiline_comment_contents_do_not_hide_verified_calls() {
    for (file, source, want) in [
        (
            "report.rb",
            "def run(audit)\naudit.\n=begin\n=end\nsend()\nend\n",
            "Calls 5 in run (L1)",
        ),
        (
            "report.cpp",
            "void run(Audit *audit) {\n audit-> // \\\n previous transport\n send();\n}\n",
            "Calls 4 in run (L1)",
        ),
    ] {
        let root = project(&[(file, source)]);
        let out = outline(&root, QUERY, &["--max-tokens", "5000"]);
        assert_eq!(captions(&out), [want], "{file}\n{out}");
    }
}
