use std::{fs, process::Command};

#[test]
fn quoted_names_share_the_first_page_with_a_caller_and_page_other_hits_once() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // Both callers mention both names, but only one fits the first page.
    for i in 0..2 {
        let padding = "  item += 2;\n".repeat(200);
        let code = format!(
            "int process{i}(int item) {{\n{padding}  return snapGrid(smoothStep(item));\n}}\n"
        );
        fs::write(root.join(format!("example{i}.c")), code).unwrap();
    }
    for (file, code) in [
        ("grid.c", "int\nsnapGrid(int x) { return x + 42; }\n"),
        (
            "other.c",
            "static int\nsnapGrid(int x) { return x + 37; }\n",
        ),
        ("step.c", "int\nsmoothStep(int x) { return x - 33; }\n"),
        ("cold.c", "int cold(int x) { return snapGrid(x); }\n"),
    ] {
        fs::write(root.join(file), code).unwrap();
    }

    let page = || {
        let output = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(root)
            .env("HOME", root)
            .env("NO_COLOR", "1")
            .env_remove("PROBE_SESSION_ID")
            .env_remove("PROBE_DEBUG")
            .env_remove("DEBUG")
            .args(["search", r#""snapGrid" OR "smoothStep""#, "."])
            .args(["--session", "quoted", "--max-tokens", "1000"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };

    let first = page();
    for hit in [
        "snapGrid(smoothStep(item))",
        "snapGrid(int x)",
        "smoothStep(int x)",
    ] {
        assert_eq!(first.matches(hit).count(), 1, "{first}");
    }
    assert!(!first.contains("int cold("), "{first}");

    let second = page();
    assert!(second.contains("int cold("), "{second}");
    assert!(!second.contains("smoothStep(int x)"), "{second}");
    // Either implementation of snapGrid may win. Both must remain reachable.
    let both = first + &second;
    for hit in [
        "int process0(",
        "int process1(",
        "return x + 42;",
        "return x + 37;",
    ] {
        assert_eq!(both.matches(hit).count(), 1, "{hit}\n{both}");
    }
}

fn search(source: &str, query: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("lib.rs"), source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", query, ".", "--max-tokens", "20000"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn keep_local_actions_without_restoring_the_rest_of_the_function() {
    let code=format!("fn render_it() {{\n  let raw = load_config();\n  let v = decode(raw);\n  let item = parse(v);\n  let mut out = validate(item);\n  out.format();\n  out.trim();\n  store_entry(out);\n{}}}\n","  filler();\n".repeat(60));
    let out = search(&code, "load_config OR store_entry");
    for s in [
        "load_config()",
        "out.format()",
        "out.trim()",
        "store_entry(out)",
    ] {
        assert!(out.contains(s), "{out}");
    }
    assert!(!out.contains("filler()"), "{out}");
}

#[test]
fn avoid_spurious_context_between_repetitions_and_across_scopes() {
    let repeated = "  store_entry();\n".to_string() + &"  irrelevant();\n".repeat(6);
    let filler = "  filler();\n".repeat(60);
    for code in [
        format!("fn load_config() {{\n{}  store_entry();\n}}", repeated.repeat(6)),
        format!("fn other() {{ store_entry(); }}\nfn apply() {{\n  load_config();\n{}  load_config();\n{filler}}}", "  irrelevant();\n".repeat(5)),
        format!("fn load_config() {{\n  store_entry();\n  log();\n  fn irrelevant() {{ discard(); }}\n  other();\n  store_entry();\n{filler}}}"),
        format!("fn other() {{\n  let text = \"load_config()\";\n  irrelevant();\n  audit();\n  something();\n  store_entry();\n{filler}}}"),
    ] {
        let out=search(&code,"load_config OR store_entry");
        assert!(out.contains("store_entry()") && out.contains("load_config"),"{out}");
        assert!(!out.contains("irrelevant()"),"{out}");
    }
}

#[test]
fn first_action_does_not_reopen_a_long_guard() {
    let code = format!(
        "fn run() {{\n    if load_entry() {{\n        prime();\n{}        store_entry();\n{}    }}\n}}\n",
        "        unrelated();\n".repeat(3),
        "        filler();\n".repeat(60)
    );
    let out = search(&code, r#""load_entry" OR "store_entry""#);
    for name in ["load_entry()", "prime()", "store_entry()"] {
        assert!(out.contains(name), "{out}");
    }
    assert!(
        !out.contains("unrelated()") && !out.contains("filler()"),
        "{out}"
    );
}

#[test]
fn two_hits_must_surround_the_gap_and_include_a_specific_name() {
    let gap = "    unrelated();\n".repeat(5);
    let filler = "    filler();\n".repeat(60);
    for (query, calls) in [
        (
            "load_entry OR store_entry",
            format!("{gap}    load_entry(store_entry());"),
        ),
        (
            "load_entry OR store_entry",
            format!("{gap}    load_entry();\n    store_entry();"),
        ),
        (
            "parse_manifest OR get OR set",
            format!("    get();\n{gap}    set();"),
        ),
        (
            "parse_manifest OR get OR set",
            format!("    let _ = \"parse_manifest\";\n    get();\n{gap}    set();"),
        ),
    ] {
        let out = search(&format!("fn run() {{\n{calls}\n{filler}}}"), query);
        assert!(
            out.contains("store_entry()") || out.contains("set()"),
            "{out}"
        );
        assert!(!out.contains("unrelated()"), "{out}");
    }
}
