//! Exercise declaration conditions through the public graph renderer.
use probe_code::search::context_graph::related;

fn graph(query: &str, source: &str, cap: usize) -> String {
    let tree = tempfile::tempdir().unwrap();
    std::fs::write(tree.path().join("engine.rs"), source).unwrap();
    let reply = related(query, tree.path(), cap, &[], false).unwrap();
    assert!(reply.contains("File: engine.rs\n"), "{reply}");
    assert!(
        tiktoken_rs::cl100k_base()
            .unwrap()
            .encode_ordinary(&reply)
            .len()
            <= cap,
        "{reply}"
    );
    reply
}

#[test]
fn clipped_bodies_keep_both_conditions_and_their_declarations() {
    let body = "    state.advance(choose_next(state.offset()));\n".repeat(36);
    let source = format!(
        "fn dispatch() {{\n    execute();\n{body}}}\n\
         #[cfg(feature = \"batch\")]\nfn execute() {{\n{body}}}\n\
         #[cfg(not(feature = \"batch\"))]\nfn execute() {{\n{body}}}\n"
    );
    let reply = graph("dispatch execute", &source, 256);
    assert!(reply.ends_with("... (token limit)\n"), "{reply}");
    assert!(reply.contains("1 fn dispatch()"), "{reply}");
    for (index, row) in source
        .lines()
        .enumerate()
        .filter(|(_, s)| s.starts_with("#[cfg"))
    {
        let pair = format!("{} {row}\n{} fn execute() {{", index + 1, index + 2);
        assert_eq!(reply.matches(&pair).count(), 1, "{reply}");
    }
}

#[test]
fn only_real_condition_rows_follow_the_item_through_comments_and_hints() {
    let source = r#"fn dispatch() { execute(); }
#[cfg(unrelated)]
fn other() {}
#[cfg(any(
    target_arch = "arm",
    target_arch = "aarch64",
))]
// #[cfg(comment_only)]
#[cfg_attr(unix, cfg(feature = "fast"))]
#[inline]
fn execute() { run(); }
#[cfg(test)]
fn execute() { test_only(); }
"#;
    let reply = graph("dispatch execute run", source, 2000);
    for number in [4, 5, 6, 7, 9, 11] {
        let line = source.lines().nth(number - 1).unwrap();
        assert!(reply.contains(&format!("{number} {line}\n")), "{reply}");
    }
    assert!(reply.contains("7 ))]\n...\n9 #[cfg_attr"), "{reply}");
    for forbidden in ["unrelated", "comment_only", "cfg(test)", "test_only"] {
        assert!(!reply.contains(forbidden), "{reply}");
    }
}

#[test]
fn owner_and_method_share_a_single_copy_of_each_condition() {
    let source = r#"struct Engine;
impl Engine {
    #[cfg(debug_assertions)]
    fn execute(&self) { trace(); }
    #[cfg(not(debug_assertions))]
    fn execute(&self) { run(); }
}
"#;
    let reply = graph("Engine execute", source, 2000);
    for number in 3..=6 {
        let line = source.lines().nth(number - 1).unwrap();
        assert_eq!(
            reply.matches(&format!("{number} {line}\n")).count(),
            1,
            "{reply}"
        );
    }
}

#[test]
fn a_condition_can_finish_on_the_declaration_row() {
    let source = r#"fn dispatch() { execute(); }
#[cfg(unix)] fn execute() { run(); }
#[cfg(any(
    windows,
    target_os = "none",
))] fn execute() { fallback(); }
#[cfg(test)] fn execute() { test_only(); }
"#;
    let reply = graph("dispatch execute", source, 2000);
    for (i, line) in source.lines().take(6).enumerate() {
        assert_eq!(
            reply.matches(&format!("{} {line}\n", i + 1)).count(),
            1,
            "{reply}"
        );
    }
    assert!(!reply.contains("test_only"), "{reply}");
}

#[test]
fn an_oversized_condition_cannot_evict_a_query_hit_or_leave_a_fragment() {
    let source = format!(
        "#[cfg(any(\n    feature = \"{}\"\n))]\nfn execute() {{ run(); }}\nfn dispatch() {{ execute(); }}\n",
        "long_feature_".repeat(200)
    );
    let reply = graph("dispatch execute", &source, 256);
    assert!(reply.contains("4 fn execute()"), "{reply}");
    assert!(reply.contains("5 fn dispatch()"), "{reply}");
    for fragment in ["#[cfg", "long_feature_", "))]"] {
        assert!(!reply.contains(fragment), "{reply}");
    }
}
