//! Ensure the graph has room for actual consumers even under high fan-out.
use probe_code::search::context_graph::related;
use std::fs::write;

#[test]
fn repeated_object_keys_do_not_crowd_out_the_decision() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let query = "authorize check convert";
    write(root.join("binding.js"), "function authorize(x) { return x.valid; }\nconst handlers = {\n check: authorize,\n convert: transform\n};\n").unwrap();
    for i in 0..36 {
        write(
            root.join(format!("other{i}.js")),
            "const other = {\n check: unrelated,\n convert: unused\n};\n",
        )
        .unwrap();
    }
    write(
        root.join("application.test.js"),
        "function dispatch(x) { return x.check() && x.convert(TEST_ONLY); }",
    )
    .unwrap();
    for inverted in ["!", ""] {
        let branch = format!("if ({inverted}pipeline.check (value)) return null;");
        write(root.join("application.js"), format!("function dispatch(pipeline, value) {{\n  {branch}\n  return pipeline.convert(value);\n}}\n")).unwrap();
        for cap in [256, 2000] {
            let out = related(query, root, cap, &[], false).unwrap();
            for text in [
                "check: authorize",
                &branch,
                "return pipeline.convert(value)",
            ] {
                assert!(out.contains(text), "{out}");
            }
            assert!(
                !out.contains("unrelated") && !out.contains("TEST_ONLY"),
                "{out}"
            );
        }
    }
}

#[test]
fn retain_competing_implementations_and_real_calls() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root.join("binding.js"),"function authorize(x) { return x.valid; }\nconst handlers = {check: authorize, convert: transform};\n").unwrap();
    write(
        root.join("inline.js"),
        "const second = {check: value => value.available, convert: other};",
    )
    .unwrap();
    write(
        root.join("actual.js"),
        "const another = {check: other, convert: next};\nconst use = another.check(value);",
    )
    .unwrap();
    let out = related("authorize check convert", root, 2000, &[], false).unwrap();
    assert!(
        out.contains("value.available") && out.contains("another.check(value)"),
        "{out}"
    );
}

#[test]
fn keep_alternate_registrations_without_shortlist_pressure() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root.join("binding.js"),"function authorize(x) { return x.valid; }\nconst handlers = {check: authorize, convert: transform};\n").unwrap();
    write(
        root.join("alt.js"),
        "const second = {check: backup, convert: other};",
    )
    .unwrap();
    let out = related("authorize check convert", root, 2000, &[], false).unwrap();
    assert!(
        out.contains("check: backup") && out.contains("check: authorize"),
        "{out}"
    );
}
