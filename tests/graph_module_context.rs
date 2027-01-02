//! Optional graph context for a short unnamed function behind a selected call.
use probe_code::search::context_graph::{related_page, GraphPage};
use std::fs;

fn graph(query: &str, ext: &str, entry: &str, helper: &str, limit: usize) -> GraphPage {
    let root = tempfile::tempdir().unwrap();
    for (name, source) in [("app/entry", entry), ("ops/predicate", helper)] {
        let path = root.path().join(name).with_extension(ext);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
    }
    related_page(query, root.path(), limit, &[], false).unwrap()
}

const ENTRY: &str = r#"define(["../ops/predicate"], function(predicate) {
    function route(input) {
        return predicate(input);
    }
});"#;
const HELPER: &str = r#"define(function() { unrelated();
    // predicate
    return function(input) {
        input = input || 0;
        return input > 0 &&
            check(input);
    };
});"#;

#[test]
fn a_selected_assignment_gets_its_returned_function_without_expanding_the_file() {
    for ext in ["js", "ts"] {
        let page = graph("route predicate", ext, ENTRY, HELPER, 5000);
        let base = page.source.clone();
        assert!(base.contains("4         input = input || 0;"), "{base}");
        assert!(!base.contains("check(input)"), "{base}");
        let text = page.full();
        for row in base.lines().filter(|s| *s != "...") {
            assert!(text.lines().any(|s| s == row), "{text}");
        }
        assert!(text.contains("3     return function(input)"), "{text}");
        assert!(text.contains("6             check(input);"), "{text}");
        assert_eq!(text.matches("input = input").count(), 1, "{text}");
        assert!(
            !text.contains("unrelated") && !text.contains("//"),
            "{text}"
        );
        assert_eq!(
            graph("route predicate", ext, ENTRY, HELPER, 2000).full(),
            base
        );
    }
}

#[test]
fn an_incomplete_return_keeps_the_last_operand_and_omits_comments() {
    let entry = r#"import predicate from "../ops/predicate";
export function route(item) { return predicate(item) && validate(item) && check(item); }"#;
    let helper = format!(
        "export default (value: number) => {{\n    return validate(value) && check(value) &&\n{}        accepts(value);\n}};",
        "        // explanation\n".repeat(5)
    );
    let page = graph("route predicate validate check", "ts", entry, &helper, 5000);
    assert!(page.source.contains("check(value) &&"));
    assert!(!page.source.contains("accepts(value)"));
    let text = page.full();
    assert!(text.contains("8         accepts(value);\n9 };"), "{text}");
    assert!(!text.contains("explanation"), "{text}");
    for decoy in [
        entry.replace("import predicate", "import alias"),
        entry.replace("import predicate", "import type predicate"),
        entry.replace("import predicate", "import {predicate}"),
        entry.replace("route(item)", "route(item, predicate)"),
        entry.replace("predicate(item)", "$predicate(item)"),
        entry.replace(
            "import predicate from \"../ops/predicate\"",
            "log('../ops/predicate')",
        ),
    ] {
        let text = graph(
            "route predicate validate check",
            "ts",
            &decoy,
            &helper,
            5000,
        )
        .full();
        assert!(!text.contains("accepts(value)"), "{text}");
    }
}

#[test]
fn require_a_visible_bare_call_and_the_matching_relative_path() {
    for entry in [
        ENTRY.replace("predicate(input)", "other.predicate(input)"),
        ENTRY.replace("predicate(input)", "apply(predicate, input)"),
        ENTRY.replace("predicate(input)", "'predicate(input)'"),
        ENTRY.replace("predicate(input)", "$predicate(input)"),
        ENTRY.replace("../ops", "../other"),
        ENTRY.replace("\"../ops/predicate\"", "/* '../ops/predicate' */"),
        ENTRY.replace("define", "register"),
        ENTRY.replace("route(input)", "route(input, predicate)"),
        ENTRY.replace("function(predicate)", "function(alias)"),
        ENTRY.replace("function(predicate)", "function(other, predicate)"),
        ENTRY.replace("[\"../ops/predicate\"]", "\"../ops/predicate\""),
    ] {
        let text = graph("route predicate", "js", &entry, HELPER, 5000).full();
        assert!(text.contains("input = input || 0;"), "{text}");
        assert!(!text.contains("check(input)"), "{text}");
    }
}

#[test]
fn pair_the_parameter_by_position_and_only_follow_a_module_return() {
    let entry = ENTRY
        .replace("define([", "require(['./other', /* slot */ ")
        .replace("function(predicate)", "function(other, predicate)");
    let text = graph("route predicate", "js", &entry, HELPER, 5000).full();
    assert!(text.contains("check(input)"), "{text}");
    for (caller, target) in [
        (
            entry.replace("function(other, predicate)", "function(predicate, other)"),
            HELPER.into(),
        ),
        (entry.replace("['./other'", "[,'./other'"), HELPER.into()),
        (entry.clone(), HELPER.replace("define", "require")),
        (entry.clone(), HELPER.replace("define", "register")),
        (
            entry.clone(),
            HELPER.replace("function(input)", "function nested(input)"),
        ),
        (
            entry.clone(),
            HELPER
                .replace("unrelated();", "function unrelated() {")
                .replace("});", "}\n    return 0;\n});"),
        ),
    ] {
        let text = graph("route predicate", "js", &caller, &target, 5000).full();
        assert!(!text.contains("check(input)"), "{text}");
    }
}

#[test]
fn a_large_body_stays_compact_even_when_the_module_is_missing() {
    let large = HELPER.replace(
        "        return input",
        &format!(
            "{}        return input",
            "        audit(input);\n".repeat(32)
        ),
    );
    let text = graph("route predicate", "js", ENTRY, &large, 10000).full();
    assert!(text.contains("input = input || 0;"), "{text}");
    assert!(
        !text.contains("audit") && !text.contains("check(input)"),
        "{text}"
    );
    let absent = large.replace("input", "data").replace("// predicate", "");
    let text = graph("route predicate", "js", ENTRY, &absent, 10000).full();
    assert!(!text.contains("File: ops/predicate.js"), "{text}");
}

#[test]
fn a_direct_import_can_supply_an_anonymous_export_without_any_source_hit() {
    let caller =
        "import predicate from '../ops/predicate';\nfunction route(x) { return predicate(x); }";
    let target =
        "const unrelated = 2;\nexport default item => {\n    item.active = ready(item);\n};";
    for ext in ["js", "ts"] {
        let page = graph("route predicate", ext, caller, target, 5000);
        assert!(!page.source.contains("item.active"));
        let base = page.source.clone();
        let full = page.full();
        assert!(full.starts_with(&base), "{full}");
        assert!(full.contains("3     item.active = ready(item);"), "{full}");
        assert!(!full.contains("unrelated"), "{full}");
        assert_eq!(
            graph("route predicate", ext, caller, target, 2000).full(),
            base
        );
    }
    for decoy in [
        caller.replace("predicate(x)", "other.predicate(x)"),
        caller.replace("predicate(x)", "consume(predicate, x)"),
        caller.replace("predicate(x)", "$predicate(x)"),
        caller.replace("route(x)", "route(x, predicate)"),
        caller.replace("import predicate", "import alias"),
    ] {
        let text = graph("route predicate", "js", &decoy, target, 5000).full();
        assert!(!text.contains("item.active"), "{text}");
    }
}

#[test]
fn a_verified_factory_call_can_recover_a_short_unranked_module() {
    let module = HELPER.replace("input", "data");
    for target in [&module, &module.replace("// predicate", "")] {
        let page = graph("route predicate", "js", ENTRY, target, 5000);
        assert!(!page.source.contains("File: ops/predicate.js"));
        let text = page.full();
        assert!(text.contains("check(data)"), "{text}");
        assert!(!text.contains("unrelated"), "{text}");
    }
}

#[test]
fn an_import_never_widens_the_graph_inventory() {
    for dir in ["ops", "node_modules", "tests"] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().canonicalize().unwrap().join("entry.js");
        let entry = ENTRY.replace("../ops", &format!("./{dir}"));
        fs::write(&path, entry).unwrap();
        fs::create_dir(root.path().join(dir)).unwrap();
        fs::write(
            root.path().join(dir).join("predicate.js"),
            "define(function() {\n    return data => forbidden(data);\n});",
        )
        .unwrap();
        if dir == "ops" {
            let single = related_page("route predicate", &path, 5000, &[], false)
                .unwrap()
                .full();
            assert!(!single.contains("forbidden"), "{single}");
            fs::write(root.path().join(".gitignore"), "ops/\n").unwrap();
        }
        let text = related_page("route predicate", root.path(), 5000, &[], false)
            .unwrap()
            .full();
        assert!(!text.contains("forbidden"), "{text}");
    }
}

#[test]
fn an_extensionless_import_requires_one_candidate_even_for_a_ranked_file() {
    for (entry, module) in [
        (ENTRY, HELPER),
        ("import predicate from '../ops/predicate';\nfunction route(input) { return predicate(input); }",
         "export default input => check(input);"),
    ] {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("app")).unwrap();
        fs::create_dir(root.path().join("ops")).unwrap();
        fs::write(root.path().join("ops/predicate.js"), module).unwrap();
        fs::write(root.path().join("ops/predicate.ts"), "export default () => other();").unwrap();
        let run = |entry: &str| {
            fs::write(root.path().join("app/entry.js"), entry).unwrap();
            related_page("route predicate", root.path(), 5000, &[], false).unwrap().full()
        };
        let ambiguous = run(entry);
        if module == HELPER {
            assert!(ambiguous.contains("input = input || 0"), "{ambiguous}");
        }
        assert!(!ambiguous.contains("check(input)") && !ambiguous.contains("other()"), "{ambiguous}");
        let explicit = run(&entry.replace("../ops/predicate", "../ops/predicate.js"));
        assert!(explicit.contains("check(input)") && !explicit.contains("other()"), "{explicit}");
    }
}

#[test]
fn do_not_restore_an_unrelated_neighbor_on_an_export_line() {
    let caller =
        "import predicate from '../ops/predicate';\nfunction route(x) { return predicate(x); }";
    for target in [
        "export default x => x; unrelated();",
        "unrelated(); export default x => x;",
        "export default x => {\n    return x;\n}; unrelated();",
    ] {
        let text = graph("route predicate", "js", caller, target, 5000).full();
        assert!(!text.contains("File: ops/predicate.js"), "{text}");
    }
    let amd = "define(function() {\n    unrelated(); return x => x;\n});";
    let text = graph("route predicate", "js", ENTRY, amd, 5000).full();
    assert!(!text.contains("File: ops/predicate.js"), "{text}");
}
