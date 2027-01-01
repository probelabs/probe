use std::process::Command;

fn search(query: &str, options: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    let source = format!(
        "package sample\nfunc setup() {{\n{}    register(UniqueHandler) // <route> & test\n}}\n",
        "    configure()\n".repeat(400)
    );
    let file = dir.path().join("setup.go");
    std::fs::write(&file, source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .arg("search")
        .args(options)
        .arg(query)
        .arg(file)
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn outline_previews_a_match_inside_an_oversized_function() {
    let text = search("\"UniqueHandler\"", &["--max-tokens", "200"]);
    assert!(text.contains("setup.go:403"), "{text}");
    assert!(text.contains("register(UniqueHandler)"), "{text}");
    assert!(text.contains("limit"), "{text}");
    assert!(text.contains("No matching code blocks found"), "{text}");
    assert!(!text.contains("No results found"), "{text}");
    assert!(!text.contains("configure()"), "{text}");
}

#[test]
fn budget_hint_respects_limits_and_dry_run() {
    for options in [
        &["--max-tokens", "1"][..],
        &["--max-bytes", "1"],
        &["--max-tokens", "200", "--dry-run"],
    ] {
        let text = search("\"UniqueHandler\"", options);
        assert!(text.contains("limit"), "{text}");
        assert!(!text.contains("No results found"), "{text}");
        assert!(!text.contains("register(UniqueHandler)"), "{text}");
    }
}

#[test]
fn genuine_misses_and_machine_readable_results_are_unchanged() {
    let miss = search("\"AbsentHandler\"", &["--max-tokens", "200"]);
    assert!(miss.contains("No results found"), "{miss}");
    let json = search(
        "\"UniqueHandler\"",
        &["--max-tokens", "200", "--format", "json"],
    );
    let response: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(response["results"], serde_json::json!([]));
    assert_eq!(response["skipped_files"].as_array().unwrap().len(), 1);
}

#[test]
fn xml_outline_preserves_the_match_and_escapes_source_text() {
    let text = search(
        "\"UniqueHandler\"",
        &["--max-tokens", "200", "--format", "outline-xml"],
    );
    let (_, body) = text.split_once("<matches>").unwrap();
    let fragment = format!("<matches>{body}");
    let xml = roxmltree::Document::parse(&fragment).unwrap();
    let file = xml.root_element().first_element_child().unwrap();
    assert!(file.attribute("path").unwrap().ends_with("setup.go"));
    assert!(file
        .text()
        .unwrap()
        .contains("403     register(UniqueHandler) // <route> & test"));
}

#[test]
fn mixed_query_prefers_a_specific_symbol_over_earlier_common_terms() {
    let text = search("\"UniqueHandler\" configure", &["--max-tokens", "200"]);
    assert!(text.contains("setup.go:403"), "{text}");
    assert!(text.contains("register(UniqueHandler)"), "{text}");
}
