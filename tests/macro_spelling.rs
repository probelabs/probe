//! Only explicit Rust macro spellings should promote macro_rules! blocks.
use std::process::Command;
use tempfile::TempDir;

fn fixture() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let write = |file: &str, text: &str| std::fs::write(dir.path().join(file), text).unwrap();
    write(
        "worker.rs",
        "fn resolve_map() -> usize { 14 }\nfn resolve_again() -> usize { resolve_map!() }\n",
    );
    write(
        "decoy.rs",
        r#"macro_rules! resolve_map_more { () => { resolve_map!() } }
macro_rules! Resolve_Map { () => { 12 } }
fn docs() -> &'static str { "macro_rules! resolve_map { () => { 177 } }" }
"#,
    );
    write(
        "helper.rs",
        "macro_rules! resolve_map {\n    () => {\n        314\n    };\n}\n",
    );
    dir
}

fn search(dir: &TempDir, query: &str, flags: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .env_remove("PROBE_SESSION_ID")
        .env("HOME", dir.path())
        .current_dir(dir.path())
        .args(["search", query, "."])
        .args(flags)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn promote_the_real_definition_and_preserve_callers_on_the_next_page() {
    let dir = fixture();
    let page = search(
        &dir,
        "resolve_map!",
        &["--session", "spell", "--max-results", "1"],
    );
    assert!(
        page.contains("macro_rules! resolve_map {") && page.contains("314"),
        "{page}"
    );
    assert!(
        !page.contains("177") && !page.contains("resolve_map_more"),
        "{page}"
    );
    let more = search(&dir, "resolve_map!", &["--session", "spell"]);
    assert!(
        more.contains("resolve_again") && !more.contains("314"),
        "{more}"
    );
}

#[test]
fn ordinary_symbol_literal_and_scoped_queries_retain_their_meaning() {
    let dir = fixture();
    let bare = search(&dir, "resolve_map", &["--max-results", "1"]);
    assert!(
        bare.contains("fn resolve_map()") && !bare.contains("314"),
        "{bare}"
    );
    for (query, flags) in [
        ("resolve_map!", &["--exact"][..]),
        ("resolve_map! file:worker.rs", &[]),
    ] {
        let page = search(&dir, query, flags);
        assert!(
            page.contains("resolve_again") && !page.contains("314"),
            "{page}"
        );
    }
}

#[test]
fn oversized_macro_uses_an_outline_under_tight_limits() {
    let dir = tempfile::tempdir().unwrap();
    let mut code = String::from("macro_rules! large_operation {\n");
    for i in 0..105 {
        code.push_str(&format!("    ({i}) => {{ {} }};\n", i + 1));
    }
    code.push_str("}\n");
    std::fs::write(dir.path().join("large.rs"), code).unwrap();
    let page = search(
        &dir,
        "large_operation!",
        &["--max-tokens", "140", "--max-results", "1"],
    );
    assert!(
        page.contains("macro_rules! large_operation {") && page.contains("outline"),
        "{page}"
    );
    assert!(!page.contains("(55) => { 56 };"), "{page}");
}

#[test]
fn raw_string_gap_markers_cannot_shift_source_line_numbers() {
    let dir = tempfile::tempdir().unwrap();
    let mut code = String::from(
        "macro_rules! lines_omitted {\n    () => { r#\"\n... 99 lines omitted ...\nend\"# };\n",
    );
    for i in 0..105 {
        code.push_str(&format!("    ({i}) => {{ {} }};\n", i + 1));
    }
    code.push_str("}\n");
    std::fs::write(dir.path().join("opaque.rs"), code).unwrap();
    std::fs::write(
        dir.path().join("use.rs"),
        "fn sample() -> usize { lines_omitted!(1) }\n",
    )
    .unwrap();
    let page = search(
        &dir,
        "lines_omitted!",
        &["--max-tokens", "140", "--max-results", "1"],
    );
    assert!(
        page.contains("fn sample()") && !page.contains("208 }"),
        "{page}"
    );
}
