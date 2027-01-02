//! A question can add one literal read batch without changing the ordinary outline.
use serde_json::Value;
use std::{collections::HashSet, fs, path::Path, process::Command};

const QUERY: &str = "rebuild_queue payload fallback";
const QUESTION: &str = "What happens in rebuild_queue when test_policy() runs?";
const PREFIX: &str = "Optional batch: ";

fn cli(root: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root)
        .env("HOME", root)
        .env("XDG_CACHE_HOME", root)
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn source() -> String {
    let mut s = String::from("def rebuild_queue(payload, fallback):\n");
    for i in 0..90 {
        s.push_str(&format!("    result{i} = {i}\n"));
        if i == 1 {
            s.push_str("    if not payload:\n        retry(payload)\n        flush(payload)\n        return fallback\n");
        }
    }
    s.push_str("    return result89\n");
    s
}

fn batch(page: &str) -> Value {
    let mut actions = page.lines().filter_map(|line| line.strip_prefix(PREFIX));
    let action: Value =
        serde_json::from_str(actions.next().unwrap_or_else(|| panic!("{page}"))).unwrap();
    assert!(actions.next().is_none(), "{page}");
    assert_eq!(action["tool"], "extract");
    assert_eq!(action["arguments"]["exact_lines"], true);
    action
}

#[test]
fn a_scoped_batch_is_literal_disjoint_and_identical_in_xml() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let src = source();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/task & queue.py"), &src).unwrap();
    fs::write(root.join("outside.py"), src.replace("result", "outside")).unwrap();
    let search = |id: &str, format: &str, extra: &[&str]| {
        let mut args = vec!["search", QUERY, "src", "--session", id, "--format", format];
        args.extend_from_slice(extra);
        cli(root, &args)
    };
    let plain = search("plain", "outline", &[]);
    let page = search("aware", "outline", &["--question", QUESTION]);
    assert!(!plain.contains(PREFIX));
    assert!(!search("empty", "outline", &["--question", "   "]).contains(PREFIX));
    assert_eq!(
        plain.replace("Session ID: plain", "Session ID: aware"),
        page.split_once(PREFIX).unwrap().0
    );
    let action = batch(&page);
    let xml = search("xml", "outline-xml", &["--question", QUESTION]);
    let doc = roxmltree::Document::parse(&xml).unwrap();
    let mut tags = doc
        .descendants()
        .filter(|n| n.has_tag_name("optional_batch"));
    let tag = tags.next().unwrap_or_else(|| panic!("{xml}"));
    assert_eq!(
        serde_json::from_str::<Value>(tag.text().unwrap()).unwrap(),
        action
    );
    assert!(tags.next().is_none());

    let targets =
        serde_json::Deserializer::from_str(action["arguments"]["targets"].as_str().unwrap())
            .into_iter::<String>()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
    assert!((2..=8).contains(&targets.len()), "{action}");
    let mut args = vec!["extract", "--exact-lines", "--format", "json", "--"];
    args.extend(targets.iter().map(String::as_str));
    let result: Value = serde_json::from_str(&cli(root, &args)).unwrap();
    let blocks = result["results"].as_array().unwrap();
    assert_eq!(blocks.len(), targets.len());
    let lines: Vec<_> = src.lines().collect();
    let shown: HashSet<usize> = page
        .lines()
        .filter_map(|line| line.split_whitespace().next()?.parse().ok())
        .collect();
    let mut fresh = HashSet::new();
    for target in &targets {
        let span = target
            .strip_prefix("src/task & queue.py:")
            .unwrap_or_else(|| panic!("{target}"));
        let (lo, hi) = span.split_once('-').unwrap();
        let (lo, hi) = (lo.parse::<usize>().unwrap(), hi.parse::<usize>().unwrap());
        assert!(lo > 0 && lo <= hi && hi <= lines.len());
        for n in lo..=hi {
            assert!(
                !shown.contains(&n) && fresh.insert(n),
                "repeated line {n} in {action}"
            );
        }
        let block = blocks
            .iter()
            .find(|b| b["lines"] == serde_json::json!([lo, hi]))
            .unwrap();
        assert_eq!(block["code"], lines[lo - 1..hi].join("\n"));
    }
    assert!(fresh.len() <= 80);
}

#[test]
fn test_functions_in_an_eligible_file_are_still_filtered() {
    let dir = tempfile::tempdir().unwrap();
    let code = source();
    let start = code.lines().count() + 2;
    fs::write(dir.path().join("queue.py"),code+"\ndef test_policy():\n    checker()\n    hidden_result=runner()\n    verify(hidden_result)\n").unwrap();
    for allow in [false, true] {
        let mut args = vec![
            "search",
            QUERY,
            ".",
            "--session",
            if allow { "all" } else { "prod" },
            "--question",
            QUESTION,
            "--format",
            "outline",
        ];
        if allow {
            args.push("--allow-tests");
        }
        let action = batch(&cli(dir.path(), &args));
        let targets = action["arguments"]["targets"].as_str().unwrap();
        let includes_test = targets.split_whitespace().any(|s| {
            let hi = s.rsplit_once('-').unwrap().1.parse::<usize>().unwrap();
            hi >= start
        });
        assert_eq!(includes_test, allow, "{action}");
    }
}

#[test]
fn the_second_page_has_source_but_does_not_replan() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("one.py"), source()).unwrap();
    fs::write(
        dir.path().join("other.py"),
        source().replace("result", "other_"),
    )
    .unwrap();
    let page = || {
        cli(
            dir.path(),
            &[
                "search",
                QUERY,
                ".",
                "--session",
                "paging",
                "--question",
                QUESTION,
                "--max-results",
                "1",
                "--format",
                "outline",
            ],
        )
    };
    let first = page();
    batch(&first);
    let second = page();
    assert!(second.contains("def rebuild_queue"), "{second}");
    assert!(!second.contains(PREFIX), "{second}");
    let file = |s: &str| {
        s.lines()
            .find(|l| l.starts_with("File: "))
            .unwrap()
            .to_owned()
    };
    assert_ne!(file(&first), file(&second));
}

fn rust_page(test_item: bool) -> (String, usize) {
    let dir = tempfile::tempdir().unwrap();
    let mut source = String::from("fn rebuild_queue(payload: i32, fallback: i32) -> i32 {\n");
    for i in 0..90 {
        source.push_str(&format!("    let result{i} = {i};\n"));
        if i == 2 {
            source.push_str("    if payload == 0 { return fallback; }\n");
        }
        if i == 12 && test_item {
            source.push_str("    #[cfg(test)] fn hidden_test() { secret(); }\n");
        }
    }
    source.push_str("    result89\n}\n");
    fs::write(dir.path().join("pipeline.rs"), &source).unwrap();
    let n = if test_item {
        source
            .lines()
            .position(|line| line.contains("hidden_test"))
            .unwrap()
            + 1
    } else {
        source.lines().count()
    };
    let page = cli(
        dir.path(),
        &[
            "search",
            QUERY,
            ".",
            "--session",
            "rust",
            "--question",
            QUESTION,
            "--format",
            "outline",
        ],
    );
    (page, n)
}

fn assert_absent_from_batch(page: &str, n: usize) {
    if page.contains(PREFIX) {
        let action = batch(page);
        for target in action["arguments"]["targets"]
            .as_str()
            .unwrap()
            .split_whitespace()
        {
            let (lo, hi) = target.rsplit_once(':').unwrap().1.split_once('-').unwrap();
            let range = lo.parse::<usize>().unwrap()..=hi.parse::<usize>().unwrap();
            assert!(!range.contains(&n), "line {n} in {target}\n{page}");
        }
    }
}

#[test]
fn a_closing_brace_with_a_rendered_label_is_already_visible() {
    let (page, closing) = rust_page(false);
    assert!(page.contains("} // function rebuild_queue"), "{page}");
    assert!(page.contains(PREFIX), "{page}");
    assert_absent_from_batch(&page, closing);
}

#[test]
fn exact_reads_cannot_bridge_over_a_hidden_rust_test_item() {
    let (page, test_line) = rust_page(true);
    assert!(page.contains("fn rebuild_queue"), "{page}");
    assert!(!page.contains("hidden_test"), "{page}");
    for line in page.lines().filter(|s| s.starts_with("- pipeline.rs:")) {
        for target in line[2..].split("  ").next().unwrap().split_whitespace() {
            let (lo, hi) = target.rsplit_once(':').unwrap().1.split_once('-').unwrap();
            assert!(
                !(lo.parse::<usize>().unwrap()..=hi.parse::<usize>().unwrap()).contains(&test_line),
                "{page}"
            );
        }
    }
    assert_absent_from_batch(&page, test_line);
}

#[test]
fn question_can_offer_a_ranked_callee_without_changing_the_search_page() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(
        root.join("src/caller.js"),
        "function runTask(x) {\n    const a = x.adjustPrice()\n    return x.roundValue(a)\n}\n",
    )
    .unwrap();
    fs::write(root.join("src/logic.js"),"Item.prototype.adjustPrice = function(opts) {\n    return this.price + opts\n}\nItem.prototype.roundValue = function(total) {\n    return Math.round(total)\n}\n").unwrap();
    let search = |extra: &[&str]| {
        let mut args = vec![
            "search",
            "runTask adjustPrice",
            "src",
            "--format",
            "outline",
            "--max-results",
            "1",
        ];
        args.extend_from_slice(extra);
        cli(root, &args)
    };
    let prompt = ["--question", "How does adjustPrice affect the total?"];
    let page = search(&prompt);
    assert_eq!(search(&[]), page.split_once(PREFIX).unwrap().0);
    let action = batch(&page);
    assert_eq!(action["arguments"]["targets"], "src/logic.js:1-3");
    assert!(!search(&[prompt[0], prompt[1], "--ignore", "*logic.js"]).contains("logic.js"));
    let read = cli(
        root,
        &["extract", "--exact-lines", "--", "src/logic.js:1-3"],
    );
    assert!(read.contains("return this.price + opts") && !read.contains("roundValue"));
}

#[test]
fn missing_first_root_does_not_hide_a_batch_for_another_scope() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/task.py"), source()).unwrap();
    let absent = root.join("absent");
    let args = ["--format", "outline", "--question", QUESTION];
    let single = cli(root, &[&["search", QUERY, "src"][..], &args].concat());
    let multiple = cli(
        root,
        &[
            &["search", QUERY, absent.to_str().unwrap(), "src"][..],
            &args,
        ]
        .concat(),
    );
    assert_eq!(batch(&single), batch(&multiple));
}
