//! Bare names can identify candidates without establishing dispatch.
use std::{fs, process::Command};

fn search(files: &[(&str, &str)], query: &str, extra: &[&str]) -> String {
    let root = tempfile::tempdir().unwrap();
    for &(name, source) in files {
        fs::write(root.path().join(name), source).unwrap();
    }
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root.path())
        .env("HOME", root.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", query, "."])
        .args(extra)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn qualified_method_in_an_unexpanded_namespace_keeps_the_prototype() {
    let source = "LIB_BEGIN\nnamespace cache {\n\ntemplate<typename T>\nAPI bool Store<T>::find_entry(const T &key) {\n  auto slot = probe_slot(key);\n  if (slot == nullptr) return false;\n  return slot->valid();\n}\n}\nLIB_END\n";
    let declaration = "namespace cache {\nstruct Index {\n  bool find_entry(int key);\n};\n}\n";
    let page = search(
        &[("cache-inl.h", source), ("index.h", declaration)],
        "find_entry",
        &["--max-tokens", "1500"],
    );
    assert!(page.contains("return slot->valid()"), "{page}");
    assert!(page.contains("bool find_entry(int key)"), "{page}");
    assert!(!page.contains("In LIB_BEGIN"), "{page}");
}

#[test]
fn a_header_with_a_macro_does_not_hide_a_second_short_definition() {
    let common = "template<class T>\nunsigned int block_width(T n) {\n  return unpack(n) * 3;\n}\n";
    let other="NAMESPACE_BEGIN\nnamespace widths {\nnamespace detail {\n  template<class T>\n  EXPORT unsigned int block_width(T n) {\n    return measure(n) * 7;\n  }\n}\n}\nNAMESPACE_END\n";
    for cap in ["1000", "2000"] {
        let page = search(
            &[("normal.hpp", common), ("inline.h", other)],
            "block_width",
            &["--max-tokens", cap],
        );
        assert!(
            page.contains("return unpack(n) * 3;") && page.contains("return measure(n) * 7;"),
            "{page}"
        );
        assert_eq!(page.matches("return measure(n)").count(), 1, "{page}");
    }
    let page = search(
        &[
            ("normal.hpp", common),
            ("inline.h", other),
            (
                "extra.hpp",
                "struct Index {\n  bool block_width(int);\n};\n",
            ),
        ],
        "block_width",
        &["--max-tokens", "2000"],
    );
    assert!(page.contains("bool block_width(int)"), "{page}");
    assert!(
        page.contains("return unpack(n)") && page.contains("return measure(n)"),
        "{page}"
    );
}

#[test]
fn comment_and_inactive_code_cannot_switch_a_c_header_to_cpp() {
    let source = "#if 0\nnamespace io { template<class T> int inspect_value(T n) { return phantom(n); } }\n#endif\n// namespace syntax\nstatic int inspect_value(int class) {\n  return class + 19;\n}\n";
    let page = search(
        &[("api.h", source)],
        "inspect_value",
        &["--max-tokens", "1500"],
    );
    assert!(page.contains("return class + 19;"), "{page}");
}

#[test]
fn test_scopes_are_excluded_from_bare_candidates_unless_requested() {
    let files = [
        (
            "handlers.cpp",
            "int ReaderTest::decode_value(int n) { return sentinel_only(n); }\n",
        ),
        (
            "handler_test.hpp",
            "inline int decode_value(int n) { return mock_value(n); }\n",
        ),
        (
            "value.cpp",
            "int decode_value(int n) { return unpack_value(n); }\n",
        ),
    ];
    let page = search(&files, "decode_value", &["--max-tokens", "1000"]);
    assert!(page.contains("unpack_value"), "{page}");
    assert!(
        !page.contains("sentinel_only") && !page.contains("mock_value"),
        "{page}"
    );
    for name in ["sentinel_only", "mock_value"] {
        let page = search(&files, name, &["--allow-tests"]);
        assert!(page.contains(&format!("return {name}(n)")), "{page}");
    }
}

#[test]
fn an_inactive_definition_is_not_an_unconditional_candidate() {
    let file = "namespace colors {\n#if 0\ntemplate<class T>\nEXPORT int select_color(T n) {\n  return retired(n);\n}\n#endif\ntemplate<class T>\nint select_color(T n) {\n  return active(n);\n}\n}\n";
    let page = search(
        &[("color.hpp", file)],
        "select_color",
        &["--max-tokens", "1500"],
    );
    assert!(page.contains("return active(n)"), "{page}");
    assert!(
        !page.contains("return retired(n)") || page.contains("#if 0"),
        "{page}"
    );
}
