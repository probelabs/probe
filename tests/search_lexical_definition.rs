//! A named operation and a question containing a literal can take the
//! lexical route. Verify the rendered page and the actual session receipt.
use std::{fs, process::Command};
use tempfile::TempDir;

const QUESTION: &str = "rate What happens to the billing account discount when the invoice product price has a balance of `15=units` for delivery?";
const PY: &str = "def rate(x):
    return adjust(x)

def adjust(x):
    return x * 72

def anything(x):
    # billing account discount balance invoice price delivery product
    return x
";

fn search(dir: &TempDir, session: &str, format: &str, cap: &str, q: &str) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path().join("impl"))
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .args([
            "search",
            q,
            ".",
            "--session",
            session,
            "--max-tokens",
            "20000",
            "--max-results",
            cap,
            "--format",
            format,
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn project(file: &str, source: &str) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("impl");
    fs::create_dir(&root).unwrap();
    fs::write(root.join(file), source).unwrap();
    dir
}

#[test]
fn lexical_page_adds_an_unseen_local_call_once() {
    let dir = project("billing.py", PY);
    for format in ["outline", "outline-xml"] {
        let page = search(&dir, format, format, "20", QUESTION);
        for needle in [
            "def rate(x)",
            "Related definition",
            "def anything(x)",
            "def adjust(x)",
            "return x * 72",
        ] {
            assert!(page.contains(needle), "{page}");
        }
        assert_eq!(page.matches("def adjust(x)").count(), 1);
        let next = search(&dir, format, format, "20", QUESTION);
        assert!(
            !next.contains("return x * 72") && !next.contains("Related definition"),
            "{next}"
        );
    }
}

#[test]
fn does_not_promote_a_shadowed_or_ambiguous_helper() {
    for source in [
        PY.to_owned() + "\nfrom another import adjust\n",
        PY.replace("rate(x)", "rate(x, adjust)"),
        PY.to_owned() + "\ndef adjust(y):\n    return y + 8\n",
    ] {
        let dir = project("billing.py", &source);
        let page = search(&dir, "billing", "outline", "20", QUESTION);
        assert!(!page.contains("return x * 72"), "{page}");
    }
}

#[test]
fn small_pages_and_structured_queries_keep_their_lexical_limits() {
    let dir = project("billing.py", PY);
    for cap in ["1", "2"] {
        for _ in 0..2 {
            let page = search(&dir, cap, "outline", cap, QUESTION);
            assert!(!page.contains("Related definition"), "{page}");
        }
    }
    for (i, operand) in [
        "OR",
        "Or",
        "path:billing.py",
        "(price discount)",
        "-archive",
        "callers",
    ]
    .iter()
    .enumerate()
    {
        let q = QUESTION.replace("billing", &format!("{operand} billing"));
        let page = search(&dir, &format!("guard{i}"), "outline", "20", &q);
        assert!(!page.contains("Related definition"), "{page}");
    }
}

#[test]
fn javascript_expressions_keep_their_binding() {
    let dir = project(
        "billing.js",
        "const rate = x => adjust(x);
function adjust(x) {
    return x * 72
}
function anything(x) {
    // billing account discount balance invoice price delivery product
    return x
}
",
    );
    let page = search(&dir, "arrow", "outline", "20", QUESTION);
    assert!(
        page.contains("const rate = x => adjust(x)") && !page.contains("Related definition"),
        "{page}"
    );
}

fn alternative(owner: &str) -> String {
    let mut source = String::from(
        "def rate(x):\n    # billing account discount balance invoice price delivery product\n",
    );
    for i in 0..60 {
        source.push_str(&format!("    if x == {i}: return {}\n", i + 1));
    }
    source + &format!("    return \"{owner}-answer\"\n")
}

#[test]
fn qualified_implementation_defers_the_other_owner_for_one_page_only() {
    let dir = project("billing.py", &alternative("billing"));
    fs::write(
        dir.path().join("impl/secondary.py"),
        alternative("secondary"),
    )
    .unwrap();
    for format in ["outline", "outline-xml"] {
        let first = search(&dir, format, format, "20", QUESTION);
        assert!(
            first.contains("billing-answer") && !first.contains("secondary-answer"),
            "{first}"
        );
        assert!(first.contains("secondary.py"), "{first}");
        let next = search(&dir, format, format, "20", QUESTION);
        assert!(
            next.contains("secondary-answer") && !next.contains("billing-answer"),
            "{next}"
        );
        let fresh = search(&dir, &format!("{format}-new"), format, "20", QUESTION);
        assert!(
            fresh.contains("billing-answer") && !fresh.contains("secondary-answer"),
            "{fresh}"
        );
        let both = search(
            &dir,
            &format!("{format}-both"),
            format,
            "20",
            &QUESTION.replace("billing account", "billing and secondary account"),
        );
        assert!(
            both.contains("billing-answer") && both.contains("secondary-answer"),
            "{both}"
        );
    }
}

#[test]
fn competing_file_can_also_supply_a_helper() {
    let dir = project(
        "billing.py",
        &alternative("billing").replace("return \"billing-answer\"", "return fee(x)"),
    );
    let mixed = alternative("secondary")
        + "\ndef fee(x):\n    # billing account discount invoice product price balance delivery\n    return x * 907\n";
    fs::write(dir.path().join("impl/secondary.py"), mixed).unwrap();
    let first = search(&dir, "mixed", "outline", "20", QUESTION);
    assert!(
        first.contains("return fee(x)") && first.contains("return x * 907"),
        "{first}"
    );
}

#[test]
fn keep_a_state_reader_even_when_it_defines_no_requested_operation() {
    let dir = project(
        "billing.py",
        &alternative("billing").replace("return \"billing-answer\"", "return x.openBalance"),
    );
    let other = alternative("secondary")
        .replace("def rate(x)", "def adjust(x)")
        .replace("return \"secondary-answer\"", "return x.openBalance + 901");
    fs::write(dir.path().join("impl/secondary.py"), other).unwrap();
    let first = search(&dir, "state", "outline", "20", QUESTION);
    assert!(first.contains("return x.openBalance + 901"), "{first}");
}

#[test]
fn path_affinity_cannot_hide_a_distinct_condition_in_the_other_implementation() {
    let base = alternative("billing").replace("discount", "claim");
    let dir = project("billing.py", &base);
    for (id, value) in [("mode", "\"refund\""), ("field", "x.refund")] {
        let other = alternative("secondary").replace(
            "return \"secondary-answer\"",
            &format!("if {value}: return \"secondary-answer\""),
        );
        fs::write(dir.path().join("impl/secondary.py"), other).unwrap();
        let first = search(
            &dir,
            id,
            "outline",
            "20",
            &QUESTION.replace("discount", "refund"),
        );
        assert!(
            first.contains("billing-answer") && first.contains("secondary-answer"),
            "{first}"
        );
    }
}

#[test]
fn visible_calls_can_reach_a_file_without_search_terms() {
    for (user, helper, source, target, marker) in [
        (
            "billing.go",
            "tools.go",
            "package work\nfunc rate(x int) int {\n return adjust(x)\n}\n",
            "package work\nfunc adjust(x int) int {return x * 72}\n",
            "//",
        ),
        (
            "billing.py",
            "tools.py",
            "from tools import adjust\ndef rate(x):\n    return adjust(x)\n",
            "def adjust(x):\n    return x * 72\n",
            "#",
        ),
        (
            "billing.rs",
            "tools.rs",
            "use crate::tools::adjust;\npub fn rate(x:i32)->i32 {\n return adjust(x);\n}\n",
            "pub fn adjust(x:i32)->i32 {x * 72}\n",
            "//",
        ),
        (
            "billing.js",
            "tools.js",
            "import {adjust} from './tools.js';\nfunction rate(x) {\n return adjust(x);\n}\n",
            "export function adjust(x) {return x * 72;}\n",
            "//",
        ),
    ] {
        let dir=project(user,&format!("{source}{marker} billing account discount balance invoice price delivery product\n"));
        fs::write(dir.path().join("impl").join(helper), target).unwrap();
        if user.ends_with(".rs") {
            fs::write(
                dir.path().join("impl/lib.rs"),
                "pub mod tools; pub mod billing;\n",
            )
            .unwrap();
        }
        for format in ["outline", "outline-xml"] {
            let page = search(&dir, format, format, "20", QUESTION);
            assert!(
                page.contains(helper) && page.matches("x * 72").count() == 1,
                "{user} {page}"
            );
            let next = search(&dir, format, format, "20", QUESTION);
            assert!(!next.contains("x * 72"), "{user} {next}");
        }
    }
}

#[test]
fn local_type_conversion_or_case_binding_is_not_a_package_call() {
    for (arg, body) in [
        ("x int", "type adjust int\n return int(adjust(x))"),
        ("x int", "type adjust = int\n return int(adjust(x))"),
        (
            "x any",
            "switch adjust:=x.(type) {case func(int)int: return adjust(11)}; return 0",
        ),
        (
            "ch chan func(int)int",
            "select { case adjust := <-ch: return adjust(2) }",
        ),
    ] {
        let dir=project("billing.go",&format!("package work\nfunc rate({arg}) int {{\n {body}\n}}\n// billing account discount balance invoice price delivery product\nfunc bill() {{}}"));
        fs::write(
            dir.path().join("impl/tools.go"),
            "package work\nfunc adjust(x int) int {return x * 72}",
        )
        .unwrap();
        let page = search(&dir, "shadow", "outline", "20", QUESTION);
        assert!(
            page.contains("adjust(") && !page.contains("x * 72"),
            "{page}"
        );
    }
}
