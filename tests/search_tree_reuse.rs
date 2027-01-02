//! Ordinary search can share its AST with the outline, even when a
//! caller uses an existing path for several different languages.
use probe_code::language::tree_cache::{get_or_parse_tree, get_or_parse_tree_pooled};
use std::process::Command;

#[test]
fn grammar_is_part_of_tree_identity_even_with_the_same_path_and_bytes() {
    let path = "virtual/source";
    let src = "run()\n";
    let python = get_or_parse_tree_pooled(path, src, "py").unwrap();
    assert_eq!(python.root_node().kind(), "module");
    let js = get_or_parse_tree_pooled(path, src, "js").unwrap();
    assert_eq!(js.root_node().kind(), "program");

    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_python::LANGUAGE.into())
        .unwrap();
    assert_eq!(
        get_or_parse_tree(path, src, &mut parser)
            .unwrap()
            .root_node()
            .kind(),
        "module"
    );
    assert_eq!(
        get_or_parse_tree_pooled(path, src, "js")
            .unwrap()
            .root_node()
            .kind(),
        "program"
    );
    let updated = get_or_parse_tree_pooled(path, "let n = 4;", "js").unwrap();
    assert_eq!(
        updated.root_node().named_child(0).unwrap().kind(),
        "lexical_declaration"
    );
}

#[test]
fn header_inference_is_not_forced_cpp() {
    let content = "int build(void);\n";
    let path = "virtual/engine.h";
    let cpp = get_or_parse_tree_pooled(path, content, "cpp").unwrap();
    let header = get_or_parse_tree_pooled(path, content, "h").unwrap();
    let c_lang: tree_sitter::Language = tree_sitter_c::LANGUAGE.into();
    assert!(*cpp.language() != c_lang);
    assert!(*header.language() == c_lang);
    let template = get_or_parse_tree_pooled(
        path,
        "template<class T> T build(T value) { return value; }",
        "h",
    )
    .unwrap();
    assert!(*template.language() == *cpp.language());
}

#[test]
fn outline_reuses_unchanged_trees_without_revealing_masked_tests() {
    let root = tempfile::tempdir().unwrap();
    for (name, code) in [
        ("reader.py", "def consume():\n    submit(record)\n"),
        (
            "reader.go",
            "package example\nfunc run() { submit(record) }\n",
        ),
        ("reader.js", "function flush() { submit(record); }\n"),
        (
            "reader.rs",
            "fn send() { submit(record); }\n#[cfg(test)]\nfn check() { submit(fixture); }\n",
        ),
    ] {
        std::fs::write(root.path().join(name), code).unwrap();
    }
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root.path())
        .env("HOME", root.path())
        .env("PROBE_DEBUG", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_TREE_CACHE_SIZE")
        .args(["search", "submit(", ".", "--exact", "--max-tokens", "5000"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    let log = String::from_utf8(out.stderr).unwrap();
    assert!(
        text.contains("fn send() { submit(record);") && !text.contains("submit(fixture)"),
        "{text}"
    );
    for file in ["reader.go", "reader.py", "reader.js"] {
        let count = |prefix: &str| {
            log.lines()
                .filter(|line| line.starts_with(prefix) && line.ends_with(file))
                .count()
        };
        assert_eq!(
            count("[DEBUG] Tree cache miss for file:"),
            1,
            "{file} {log}"
        );
        assert!(
            count("[DEBUG] Tree cache hit for file:") >= 1,
            "{file} {log}"
        );
    }
}
