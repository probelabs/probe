//! Lexical Rust search must honor test attributes even on uncovered macro calls.
use std::{fs, process::Command};

fn search(source: &str, term: &str, allow_tests: bool) -> String {
    search_as(source, term, allow_tests, "outline")
}

fn search_as(source: &str, term: &str, allow_tests: bool, format: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("lib.rs"), source).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_probe"));
    command
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .args(["search", term, ".", "--format", format]);
    if allow_tests {
        command.arg("--allow-tests");
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn excludes_guarded_invocations_unless_requested() {
    for guard in [
        "#![cfg(test)]",
        "#[cfg(test)]",
        "# [ cfg ( test ) ]\n// Still guarded\n#[allow(dead_code)]",
    ] {
        let source = format!("{guard}\nactivate!(Aurora);\n");
        let hidden = search(&source, "Aurora", false);
        assert!(!hidden.contains("activate!"), "{guard}: {hidden}");
        let shown = search(&source, "Aurora", true);
        assert!(shown.contains("activate!(Aurora)"), "{guard}: {shown}");
    }
}

#[test]
fn mixed_rows_preserve_only_production_matches_and_source_positions() {
    let source =
        "#[cfg(test)]\nactivate!(Opacity);\nactivate!(Aurora); #[cfg(test)] activate!(Sapphire);\n";
    for format in ["outline", "outline-xml"] {
        let shown = search_as(source, "Aurora", false, format);
        let row = shown.lines().find(|s| s.contains("activate!(Aurora)"));
        assert_eq!(
            row.and_then(|s| s.split_whitespace().next()),
            Some("3"),
            "{shown}"
        );
        assert!(
            !shown.contains("Opacity")
                && !shown.contains("Sapphire")
                && !shown.contains("cfg(test)"),
            "{shown}"
        );
        let allowed = search_as(source, "Sapphire", true, format);
        assert!(allowed.contains("activate!(Sapphire)"), "{allowed}");
    }
    let hidden = search(source, "Sapphire", false);
    assert!(!hidden.contains("activate!"), "{hidden}");
}

#[test]
fn production_guards_and_literal_attributes_remain_searchable() {
    let source = "// #[cfg(test)]\n#[cfg(not(test))]\nactivate!(Aurora);\n";
    let shown = search(source, "Aurora", false);
    assert!(shown.contains("activate!(Aurora)"), "{shown}");
}

#[test]
fn compound_guards_require_an_actual_test_flag() {
    for guard in [
        r#"all(test, feature = "one")"#,
        "all(unix, /* flag */ test,)",
        "any(all(test, unix), all(windows, test))",
    ] {
        let src = format!("#[cfg({guard})]\nactivate!(Aurora);\n");
        assert!(
            !search(&src, "Aurora", false).contains("activate!(Aurora)"),
            "{guard}"
        );
        assert!(
            search(&src, "Aurora", true).contains("activate!(Aurora)"),
            "{guard}"
        );
    }
    for guard in [
        r#"any(test, feature = "one")"#,
        r#"all(unix, feature = "test")"#,
        "all(unix, not(test))",
        "any(test, all(unix, windows))",
    ] {
        let src = format!("#[cfg({guard})]\nactivate!(Aurora);\n");
        assert!(
            search(&src, "Aurora", false).contains("activate!(Aurora)"),
            "{guard}"
        );
    }
}

#[test]
fn ordinary_support_cannot_expose_a_test_only_inner_item() {
    let src = r#"
fn get_rate() -> usize {
    #[cfg(all(test, feature = "sample"))]
    fn hidden_check() { panic!() }
    42
}
fn resolve_amount() -> usize {
    get_rate()
}
"#;
    let page = search(src, "resolve_amount", false);
    assert!(
        page.contains("resolve_amount") && !page.contains("hidden_check"),
        "{page}"
    );
    assert!(search(src, "resolve_amount", true).contains("hidden_check"));
}
