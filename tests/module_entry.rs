//! A file name is only a starting point. The exported value must be a
//! declaration and its helper must be an unshadowed local import.
use std::{fs, process::Command};

const API: &str = r#"var make = require('./adapter'), mergeItems = require('./worker');
var collectItems = make(function(rows) {
  return mergeItems(rows);
});
module.exports = collectItems;
"#;

fn search(api: &str, query: &str, args: &[&str]) -> String {
    search_with(api, query, args, None)
}

fn search_with(api: &str, query: &str, args: &[&str], other: Option<(&str, &str)>) -> String {
    let dir = tempfile::tempdir().unwrap();
    if let Some((path, code)) = other {
        fs::write(dir.path().join(path), code).unwrap();
    }
    fs::write(dir.path().join("collectItems.js"), api).unwrap();
    fs::write(
        dir.path().join("worker.js"),
        r#"function mergeItems(rows) {
  if (!rows.length) return [];
  return rows.filter(valid);
}
module.exports = mergeItems;
"#,
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("DEBUG")
        .env_remove("PROBE_DEBUG")
        .args(["search", query, ".", "--session", "entry"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn named_wrapper_and_imported_decision_share_an_outline() {
    for q in [
        "collectItems valid rows",
        "I use collectItems. How are valid rows selected?",
    ] {
        let page = search(API, q, &[]);
        assert!(
            page.contains("collectItems.js\n\nImplementation")
                && page.contains("return mergeItems(rows);")
                && page.contains("return rows.filter(valid);"),
            "{page}"
        );
    }
    let page = search(API, "collectItems valid rows", &["--max-results", "1"]);
    assert!(!page.contains("Found 2 search results"), "{page}");
}

#[test]
fn computed_values_and_shadowed_or_reassigned_helpers_do_not_qualify() {
    for s in [
        API.replace("function(rows)", "function(rows, mergeItems)"),
        API.replace(
            "var collectItems",
            "mergeItems = replace;\nvar collectItems",
        ),
        API.replace(
            "make(function(rows) {\n  return mergeItems(rows);\n})",
            "mergeItems([])",
        ),
        API.replace(
            "module.exports = collectItems;",
            "module.exports = collectItems;\nmodule.exports = fallback;",
        ),
    ] {
        let page = search(&s, "collectItems valid rows", &[]);
        assert!(
            !page.contains("collectItems.js\n\nImplementation")
                || !page.contains("worker.js\n\nRelated definition"),
            "{page}"
        );
    }
}

#[test]
fn file_stem_does_not_replace_a_competing_definition() {
    for other in [
        ("manager.py", "def collectItems(rows):\n    # Return only valid rows\n    return [row for row in rows if valid(row)]\n"),
        ("engine.js", "function collectItems(rows) {\n  // collectItems only takes valid rows\n  return rows.filter(valid);\n}\n"),
    ] {
        let page = search_with(API, "collectItems valid rows", &[], Some(other));
        assert!(page.contains(other.0), "{page}");
    }
}

#[test]
fn deferred_nested_callbacks_are_not_direct_calls() {
    for body in [
        "return () => mergeItems(rows);",
        "return function() { return mergeItems(rows); };",
    ] {
        let page = search(
            &API.replace("return mergeItems(rows);", body),
            "collectItems valid rows",
            &[],
        );
        assert!(
            !page.contains("collectItems.js\n\nImplementation"),
            "{page}"
        );
    }
}

#[test]
fn duplicate_bundled_source_can_still_use_the_standalone_module() {
    let wrapper = "function collectItems(rows) {\n  return mergeItems(rows);\n}";
    let api = format!(
        "var mergeItems = require('./worker');\n{wrapper}\nmodule.exports = collectItems;\n"
    );
    let bundle = format!(
        "function bundle() {{\n  {}\n}}\n",
        wrapper.replace('\n', "\n  ")
    );
    let page = search_with(
        &api,
        "collectItems valid rows",
        &[],
        Some(("bundle.js", &bundle)),
    );
    assert!(
        page.contains("collectItems.js\n\nImplementation")
            && page.contains("return rows.filter(valid);"),
        "{page}"
    );
}
