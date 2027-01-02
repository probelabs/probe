//! Check source rows seen by an agent through the real CLI.
use serde_json::Value;
use std::process::{Command, Output};
use tempfile::TempDir;

fn project(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, text) in files {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    dir
}

fn run(dir: &TempDir, query: &str, flags: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_probe"))
        .env_remove("PROBE_SESSION_ID")
        .env("HOME", dir.path())
        .current_dir(dir.path())
        .args(["search", query, "."])
        .args(flags)
        .output()
        .unwrap()
}

fn search(dir: &TempDir, query: &str, flags: &[&str]) -> String {
    let out = run(dir, query, flags);
    assert!(
        out.status.success(),
        "{query}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

// Every fixture routes 101 to the requested declaration and 909 elsewhere.
// Test the source itself, since a path alone cannot distinguish these calls.
fn check(query: &str, files: &[(&str, &str)], call: &str) {
    let out = search(&project(files), query, &[]);
    assert!(
        out.contains(call) && !out.contains("(909)"),
        "{query}\n{out}"
    );
}

#[test]
fn go_module_alias_and_lexical_shadow_are_distinct() {
    check(
        "caller:billing/rates.go#Cost",
        &[
            ("go.mod", "module example.org/shop\n\ngo 1.22\n"),
            (
                "billing/rates.go",
                "package billing\nfunc Cost(x int) int { return x }\n",
            ),
            (
                "other/rates.go",
                "package other\nfunc Cost(x int) int { return x * 3 }\n",
            ),
            (
                "main.go",
                r#"package main
import (
    bill "example.org/shop/billing"
    "example.org/shop/other"
)
func total() int {
    extra := other.Cost(909)
    return extra + bill.Cost(101)
}
func local(bill interface{ Cost(int) int }) int {
    return bill.Cost(909)
}
"#,
            ),
        ],
        "bill.Cost(101)",
    );
}

#[test]
fn python_import_rename_is_hidden_by_local_parameter() {
    check("caller:rates.py#cost", &[
        ("rates.py", "def cost(x):\n    return x * 2\n"),
        ("cart.py", "from rates import cost as bill\ndef total():\n    return bill(101)\ndef local(bill):\n    return bill(909)\n"),
        ("other.py", "def total():\n    return cost(909)\n"),
    ], "bill(101)");
}

#[test]
fn rust_alias_and_inner_let_have_different_scopes() {
    check(
        "caller:src/rates.rs#cost",
        &[
            ("src/rates.rs", "pub fn cost(x: i32) -> i32 { x * 2 }\n"),
            (
                "src/lib.rs",
                r#"mod rates;
use crate::rates::cost as bill;
fn total() -> i32 {
    {
        let bill = |x| x;
        bill(909);
    }
    bill(101)
}
"#,
            ),
        ],
        "bill(101)",
    );
}

#[test]
fn javascript_and_typescript_imports_bind_to_one_module() {
    for ext in ["js", "ts"] {
        check(&format!("caller:rates.{ext}#cost"), &[
            (&format!("rates.{ext}"), "export function cost(x) { return x * 2; }\n"),
            (&format!("cart.{ext}"), "import {cost as bill} from './rates';\nexport function total() { return bill(101); }\nexport function local(bill) { return bill(909); }\n"),
            (&format!("other.{ext}"), "export function total(x) { return x.cost(909); }\n"),
        ], "bill(101)");
    }
}

#[test]
fn php_use_function_alias_excludes_unrelated_namespaces() {
    check(
        "caller:rates.php#cost",
        &[
            (
                "rates.php",
                "<?php\nnamespace Shop;\nfunction cost($x) { return $x * 2; }\n",
            ),
            (
                "cart.php",
                r#"<?php
namespace Cart;
use function Shop\cost as bill;
function total() {
    $extra = \Local\cost(909);
    return $extra + bill(101);
}
"#,
            ),
        ],
        "bill(101)",
    );
}

#[test]
fn cpp_includes_and_namespaces_distinguish_same_spelling() {
    check(
        "caller:rates.hpp#cost",
        &[
            (
                "rates.hpp",
                "namespace shop { inline int cost(int x) { return x * 2; } }\n",
            ),
            (
                "cart.cpp",
                r#"#include "rates.hpp"
namespace other { int cost(int); }
int total() {
    int extra = other::cost(909);
    return extra + shop::cost(101);
}
"#,
            ),
        ],
        "shop::cost(101)",
    );
}

#[test]
fn declaration_scope_errors_do_not_revert_to_spelling_search() {
    let dir = project(&[
        ("rates.py", "def cost(x): return x * 2\n"),
        (
            "cart.py",
            "from rates import cost\nprint(cost(101))\nprint(missing(909))\n",
        ),
        ("notes.py", "# caller:rates.py#cost\n"),
    ]);
    for (query, flags) in [
        ("caller:rates.py#missing", &[][..]),
        ("caller:sub/../rates.py#cost", &[][..]),
        ("caller:rates.py#cost", &["--ignore", "rates.py"][..]),
    ] {
        let out = run(&dir, query, flags);
        assert!(
            !out.status.success() && !out.stderr.is_empty(),
            "{query}\n{out:?}"
        );
    }
    let literal = search(&dir, "caller:rates.py#cost", &["--exact", "-o", "json"]);
    assert!(
        literal.contains("notes.py") && !literal.contains("cost(101)"),
        "{literal}"
    );
}

#[test]
fn json_pages_keep_their_target_and_honor_ignored_callers() {
    let dir = project(&[
        ("rates.py", "def cost(x): return x * 2\n"),
        ("other.py", "def cost(x): return x * 3\n"),
        ("a.py", "from rates import cost\nprint(cost(101))\n"),
        ("b.py", "from rates import cost\nprint(cost(102))\n"),
        ("c.py", "from other import cost\nprint(cost(103))\n"),
        ("hidden.py", "from rates import cost\nprint(cost(909))\n"),
        (".ignore", "hidden.py\n"),
    ]);
    let page = |query| {
        let text = search(
            &dir,
            query,
            &["--session", "costs", "--max-results", "1", "-o", "json"],
        );
        let json: Value = serde_json::from_str(&text).unwrap();
        let rows = json["results"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{text}");
        let path = rows[0]["file"].as_str().unwrap();
        let code = rows[0]["code"].as_str().unwrap();
        for (file, call) in [
            ("a.py", "cost(101)"),
            ("b.py", "cost(102)"),
            ("c.py", "cost(103)"),
        ] {
            if path.ends_with(file) {
                assert!(code.contains(call) && !code.contains("(909)"), "{text}");
                return file;
            }
        }
        panic!("unexpected caller: {text}");
    };
    let first = page("caller:rates.py#cost");
    assert_eq!(page("caller:other.py#cost"), "c.py");
    let second = page("caller:rates.py#cost");
    assert!(matches!(
        (first, second),
        ("a.py", "b.py") | ("b.py", "a.py")
    ));
}
#[test]
fn cpp_guarded_include_and_using_directives_keep_lexical_scope() {
    check(
        "caller:rates.hpp#cost",
        &[
            (
                "rates.hpp",
                "namespace shop { inline int cost(int x) { return x * 2; } }\n",
            ),
            (
                "cart.hpp",
                r#"#ifndef CART_HPP
#define CART_HPP
#include "rates.hpp"
namespace other {
namespace shop { int cost(int); }
inline int unrelated() { return shop::cost(909); }
}
namespace util {}
using namespace util;
using namespace shop;
int helper(int cost);
inline int total() {
    auto local = [](int (*cost)(int)) { return cost(909); };
    return cost(101);
}
#endif
"#,
            ),
        ],
        "cost(101)",
    );
}
#[test]
fn go_language_keeps_module_metadata_and_respects_ignores() {
    let dir = project(&[
        ("go.mod", "module example.org/shop\n\ngo 1.22\n"),
        ("rates/r.go", "package rates\nfunc Cost(x int) int { return x }\n"),
        ("cart.go", "package cart\nimport \"example.org/shop/rates\"\nfunc total() int { return rates.Cost(101) }\n"),
    ]);
    let q = "caller:rates/r.go#Cost";
    let text = search(&dir, q, &["--language", "go"]);
    assert!(text.contains("rates.Cost(101)"), "{text}");
    assert!(!run(&dir, q, &["--language", "go", "--ignore", "go.mod"])
        .status
        .success());
    for query in [
        "lang:go caller:missing.go#Cost",
        "dir:rates caller:rates/r.go#Cost",
    ] {
        let output = run(&dir, query, &[]);
        assert!(
            !output.status.success() && !output.stderr.is_empty(),
            "{query}: {output:?}"
        );
    }
}

#[test]
fn inline_rust_tests_require_opt_in_even_in_plain_output() {
    let dir = project(&[(
        "src/lib.rs",
        r#"pub fn cost(x: i32) -> i32 { x }
pub fn total() -> i32 { cost(101) }
#[test] fn check() { cost(909); }
#[cfg(test)]
mod tests {
    #[test]
    fn other() { crate::cost(910); }
}
"#,
    )]);
    let q = "caller:src/lib.rs#cost";
    let text = search(&dir, q, &["--format", "plain"]);
    assert!(
        text.contains("cost(101)") && !text.contains("cost(909)") && !text.contains("cost(910)"),
        "{text}"
    );
    let all = search(&dir, q, &["--format", "plain", "--allow-tests"]);
    assert!(
        all.contains("cost(909)") && all.contains("cost(910)"),
        "{all}"
    );
}

#[test]
fn default_esm_import_needs_no_mention_of_declared_name() {
    check(
        "caller:rates.js#cost",
        &[
            ("rates.js", "export default function cost(x) { return x }\n"),
            (
                "use.js",
                "import pay from './rates.js'\nconst fee = pay(101)\n",
            ),
        ],
        "pay(101)",
    );
}

#[test]
fn outline_pages_keep_adjacent_calls_separate() {
    let dir = project(&[
        ("rates.py", "def cost(x): return x\n"),
        ("cart.py", "from rates import cost\ndef total(other):\n    a = cost(101)\n    b = other.cost(909)\n    return a + b + cost(102)\n"),
    ]);
    let page = || {
        search(
            &dir,
            "caller:rates.py#cost",
            &["--session", "adjacent", "--max-results", "1"],
        )
    };
    let first = page();
    let second = page();
    for (page, other) in [(&first, &second), (&second, &first)] {
        assert!(!page.contains("cost(909)"), "{page}");
        let hit = page.contains("cost(101)");
        assert_ne!(hit, page.contains("cost(102)"), "{page}");
        assert_ne!(hit, other.contains("cost(101)"));
    }
}

#[test]
fn go_call_with_explicit_type_arguments() {
    check("caller:rates/r.go#Cost", &[
        ("go.mod", "module example.org/shop\n\ngo 1.22\n"),
        ("rates/r.go", "package rates\nfunc Cost[T any](x T) T { return x }\n"),
        ("cart.go", "package cart\nimport \"example.org/shop/rates\"\nfunc total() int { return rates.Cost[int](101) }\n"),
    ], "rates.Cost[int](101)");
}
#[test]
fn python_exception_strings_are_not_assignments() {
    check(
        "caller:rates.py#cost",
        &[
            ("rates.py", "def cost(n): return n\n"),
            (
                "cart.py",
                r#"import rates
def work():
    try:
        return rates.cost(101)
    except ValueError:
        print("rates")
def shadow():
    try:
        pass
    except ValueError as rates:
        return rates.cost(909)
def other(items):
    return [rates.cost(909) for rates in items]
"#,
            ),
        ],
        "rates.cost(101)",
    );
}

#[test]
fn repeated_module_identity_and_parenthesized_directives_are_rejected() {
    let d = project(&[
        ("a/go.mod", "module shop\n"),
        ("b/go.mod", "module shop\n"),
        ("a/rates/c.go", "package rates\nfunc Cost(){}\n"),
        ("b/rates/c.go", "package rates\nfunc Cost(){}\n"),
        (
            "client.go",
            "package client\nimport \"shop/rates\"\nfunc f(){ rates.Cost() }\n",
        ),
    ]);
    for query in [
        "caller:a/rates/c.go#Cost",
        "(caller:missing.go#Cost) OR rates",
    ] {
        assert!(!run(&d, query, &[]).status.success(), "{query}");
    }
}

#[test]
fn no_layout_fit_still_enforces_source_limits() {
    let dir = project(&[
        ("rates.py", "def cost(n): return n\n"),
        (
            "bill.py",
            "from rates import cost\ndef f():\n    a = cost(101)\n    return a + cost(102)\n",
        ),
    ]);
    let result = search(&dir, "caller:rates.py#cost", &["--max-tokens", "1"]);
    assert!(
        result.contains("No source fit the token budget.") && !result.contains("cost(10"),
        "{result}"
    );
}

#[test]
fn python_projects_follow_declared_distributions_across_source_roots() {
    let dir = project(&[
        ("libs/render/pyproject.toml", "[project]\nname = 'Page-Render'\n"),
        ("libs/render/src/web/markup/__init__.py", "def escape(value): return value\n"),
        ("site/pyproject.toml", "[project]\nname='site'\ndependencies = ['page_render[html] >= 2.1']\n"),
        ("site/src/views/page.py", "from web.markup import escape as encode\ndef build(): return encode(101)\ndef local(encode): return encode(909)\n"),
        ("site/src/layout.py", "from web import markup as html\nhtml.escape(102)\n"),
        ("site/src/main.py", "import web.markup as fmt\nfmt.escape(103)\n"),
        ("site/src/nested.py", "from .web.markup import escape\nescape(909)\n"),
        ("other/pyproject.toml", "[project]\nname='other'\ndependencies=['page-renderer']\n"),
        ("other/src/page.py", "from web.markup import escape\nescape(909)\n"),
    ]);
    let query = "caller:libs/render/src/web/markup/__init__.py#escape";
    for flags in [&[][..], &["--language", "python"][..]] {
        let out = search(&dir, query, flags);
        for call in ["encode(101)", "html.escape(102)", "fmt.escape(103)"] {
            assert!(out.contains(call), "{call} missing from {out}");
        }
        assert!(!out.contains("(909)"), "{out}");
    }
    let out = search(&dir, query, &["--ignore", "**/pyproject.toml"]);
    assert!(!out.contains("encode(101)"), "{out}");
}

#[test]
fn python_workspace_does_not_guess_about_competing_modules() {
    let query = "caller:lib/src/widgets/text.py#wrap";
    for shadow in [
        "alt/src/widgets/text/__init__.py",
        "site/src/widgets/text.py",
    ] {
        let dir = project(&[
            ("lib/pyproject.toml", "[project]\nname = 'widgets-text'\n"),
            ("lib/src/widgets/text.py", "def wrap(n): return n\n"),
            (
                "site/pyproject.toml",
                "[project]\nname = 'main'\ndependencies=['widgets-text']\n",
            ),
            (
                "site/src/code.py",
                "from widgets.text import wrap\nwrap(909)\n",
            ),
            ("alt/pyproject.toml", "[project]\nname='alt'\n"),
            (shadow, "def wrap(n): return n+1\n"),
        ]);
        let out = search(&dir, query, &[]);
        assert!(!out.contains("(909)"), "{shadow}: {out}");
    }
}

#[test]
fn python_fallback_rejects_shadowed_imports_and_duplicate_providers() {
    let query = "caller:lib/src/widgets/text.py#wrap";
    let cases = [
        ("alias/pyproject.toml", "[project]\nname = 'Widgets.Text'\n"),
        ("site/src/widgets/__init__.py", ""),
        ("site/src/widgets.py", ""),
        (
            "site/src/views/widgets/text/__init__.py",
            "from .other import wrap\n",
        ),
        ("site/src/views/widgets/text.py", "def wrap(n): return 0\n"),
    ];
    for &(file, code) in &cases {
        let dir = project(&[
            ("lib/pyproject.toml", "[project]\nname='widgets-text'\n"),
            ("lib/src/widgets/text.py", "def wrap(n): return n\n"),
            (
                "site/pyproject.toml",
                "[project]\nname='host'\ndependencies=['Widgets_TEXT']\n",
            ),
            (
                "site/src/views/page.py",
                "import widgets.text as w\nw.wrap(909)\n",
            ),
            (file, code),
        ]);
        if file.ends_with("/text.py") {
            std::fs::create_dir_all(dir.path().join("site/src/views/widgets/text")).unwrap();
            std::fs::write(
                dir.path().join("site/src/views/widgets/text/__init__.py"),
                "",
            )
            .unwrap();
        }
        let out = search(&dir, query, &[]);
        assert!(!out.contains("(909)"), "{file}: {out}");
    }
}

#[test]
fn python_module_attribute_replacement_is_not_a_call_to_the_import() {
    check("caller:pricing.py#price", &[
        ("pricing.py","def price(n): return n\n"),
        ("wrong.py","import pricing as p\np.price = compute\np.price(909)\n"),
        ("shadow.py","import pricing as p\nclass p:\n    @staticmethod\n    def price(n): return n\np.price(909)\n"),
        ("right.py","import pricing as p\np.other = compute\np.price(101)\n"),
    ], "p.price(101)");
}

#[test]
fn python_replaced_provider_and_deleted_import_are_not_verified() {
    let query = "caller:lib/src/tools/markup.py#escape";
    let dir = project(&[
        ("lib/pyproject.toml", "[project]\nname='markup-core'\n"),
        ("lib/src/tools/markup.py", "def escape(n): return n\n"),
        (
            "site/pyproject.toml",
            "[project]\nname='web'\ndependencies=['markup-core']\n",
        ),
        (
            "site/src/views.py",
            "from tools.markup import escape\ndel escape\ndef render(): return escape(909)\n",
        ),
        (
            "site/src/layout.py",
            "from tools.markup import escape as emit\ndef render(): return emit(101)\n",
        ),
    ]);
    let out = search(&dir, query, &[]);
    assert!(
        out.contains("emit(101)") && !out.contains("escape(909)"),
        "{out}"
    );
    for changed in ["escape = abs", "del escape", "if debug:\n    escape = str"] {
        std::fs::write(
            dir.path().join("lib/src/tools/markup.py"),
            format!("def escape(n): return n\n{changed}\n"),
        )
        .unwrap();
        let out = run(&dir, query, &[]);
        assert!(
            !out.status.success() && String::from_utf8_lossy(&out.stderr).contains("binding"),
            "{changed}: {out:?}"
        );
    }
}

#[test]
fn dense_caller_pages_do_not_lose_the_middle_or_consume_deferred_lines() {
    use std::collections::BTreeSet;
    let mut text = String::from("def send(x): return x\n");
    for n in 0..2400 {
        text.push_str(&format!("send({n})\n"));
    }
    let dir = project(&[("queue.py", &text)]);
    let query = "caller:queue.py#send";
    let flags = ["--max-tokens", "10000", "--session", "dense"];
    let first = search(&dir, query, &flags);
    let second = search(&dir, query, &flags);
    let numbers = |output: &str| {
        output
            .lines()
            .filter(|row| row.contains(" send("))
            .map(|row| {
                row.split_whitespace()
                    .next()
                    .unwrap()
                    .parse::<usize>()
                    .unwrap()
            })
            .collect::<BTreeSet<_>>()
    };
    // The full 2,400-call answer also fits when line numbers are compact.
    let whole = search(&dir, query, &["--max-tokens", "15000"]);
    assert_eq!(numbers(&whole).len(), 2400);
    let shown = numbers(&first);
    assert!(shown.len() > 1000 && shown.len() < 2400, "{}", shown.len());
    let next = numbers(&second);
    assert!(shown.is_disjoint(&next));
    let suffix = first
        .lines()
        .find_map(|row| row.strip_prefix("More calls: "))
        .unwrap();
    assert_eq!(suffix, format!("{}-2401", shown.len() + 2));
    assert!(!second.contains("More calls: "));
    assert_eq!(
        shown.union(&next).copied().collect::<BTreeSet<_>>(),
        (2..=2401).collect()
    );
    let limited = search(
        &dir,
        query,
        &["--max-results", "7", "--max-tokens", "10000"],
    );
    assert_eq!(numbers(&limited).len(), 7);
    assert!(!limited.contains("More calls: "));
}

#[test]
fn dense_tabs_do_not_lose_calls_at_render_time() {
    let mut text = String::from("def send(x): return x\n");
    for n in 0..100 {
        text.push_str(&format!("send('{}{n}')\n", "\t".repeat(64)));
    }
    let dir = project(&[("queue.py", &text)]);
    let first = search(&dir, "caller:queue.py#send", &["--max-tokens", "5000"]);
    assert!(!first.contains("omitted at line"));
    let shown = first.lines().filter(|row| row.contains(" send(")).count();
    assert!(shown > 0 && shown < 100);
    assert!(first.contains(&format!("More calls: {}-101", shown + 2)));
}

// Caller previews price locations instead of hidden source. A numbered
// source receipt never follows from a preview, even with the same ID.
#[test]
fn caller_preview_groups_invocation_lines_without_consuming_source() {
    let dir = project(&[(
        "app.py",
        "def send(n): return n\nsend(2)\nsend(3)\nsend(4)\n# send(5)\nsend(\n    6\n)\n",
    )]);
    let query = "caller:app.py#send";
    let flags = [
        "--dry-run",
        "--session",
        "locations",
        "--max-tokens",
        "5000",
    ];
    let first = search(&dir, query, &flags);
    assert!(first.lines().any(|row| row == "app.py:2-4,6"), "{first}");
    assert!(first.contains("Found 4 search results"));
    assert!(!first.contains("send("));
    assert!(!first.contains("Total tokens returned: 0"));
    let again = search(&dir, query, &flags);
    assert!(!again.contains("app.py:2"), "{again}");
    let full = search(
        &dir,
        query,
        &["--session", "locations", "--max-tokens", "5000"],
    );
    assert!(
        full.contains("send(2)") && full.contains("send(4)") && full.contains("send("),
        "{full}"
    );
    let json = search(&dir, query, &["--dry-run", "--format", "json"]);
    let parsed: Value = serde_json::from_str(&json).unwrap();
    let results = parsed["results"].as_array().unwrap();
    assert_eq!(results.len(), 4);
    assert!(results.iter().all(|r| r["code"] == ""));
}

#[test]
fn caller_preview_fits_its_own_limits_and_resumes_only_printed_addresses() {
    let mut code = "def emit(v): return v\n".to_string();
    for i in 0..1200 {
        code.push_str(&format!("emit({i})\n"));
    }
    let dir = project(&[("events.py", &code)]);
    let query = "caller:events.py#emit";
    let dense = search(&dir, query, &["--dry-run", "--max-tokens", "500"]);
    assert!(
        dense.contains("events.py:2-1201") && dense.contains("Found 1200 search results"),
        "{dense}"
    );
    let flags = ["--dry-run", "--max-results", "600", "--session", "half"];
    let first = search(&dir, query, &flags);
    assert!(
        first.contains("events.py:2-601") && first.contains("600 more"),
        "{first}"
    );
    let next = search(&dir, query, &flags);
    assert!(
        next.contains("events.py:602-1201") && !next.contains("600 more"),
        "{next}"
    );
    for flag in ["--max-tokens", "--max-bytes", "--max-results"] {
        let empty = search(&dir, query, &["--dry-run", flag, "0"]);
        assert!(
            empty.contains("No locations fit") && !empty.contains("events.py:2"),
            "{flag} {empty}"
        );
    }
}

#[test]
fn caller_preview_skips_a_path_that_cannot_fit_and_can_resume_it() {
    let dir = project(&[
        ("a_very_long_path.py", "def send(n): return n\nsend(1)\n"),
        ("z.py", "from a_very_long_path import send\nsend(2)\n"),
    ]);
    let query = "caller:a_very_long_path.py#send";
    let flags = ["--dry-run", "--session", "short", "--max-bytes", "8"];
    let first = search(&dir, query, &flags);
    assert!(
        first.contains("z.py:2") && first.contains("1 more"),
        "{first}"
    );
    let next = search(&dir, query, &["--dry-run", "--session", "short"]);
    assert!(
        next.contains("a_very_long_path.py:2") && !next.contains("z.py:2"),
        "{next}"
    );
}

#[test]
fn default_caller_outline_preserves_the_same_locations_as_explicit_default() {
    let mut code = "def publish(n): return n\n".to_owned();
    for i in 0..1800 {
        code.push_str(&format!("publish(dict(topic='pending', value={i}))\n"));
    }
    let dir = project(&[("events.py", &code)]);
    let query = "caller:events.py#publish";
    let first = search(&dir, query, &["--session", "implicit"]);
    let explicit = search(&dir, query, &["--max-tokens", "20000"]);
    let more = explicit
        .lines()
        .find(|s| s.starts_with("More calls: "))
        .unwrap();
    assert!(
        first.lines().any(|s| s == more) && more.ends_with("-1801"),
        "{more}"
    );
    assert!(first.contains("1800 call lines across 1 file in this scan"));
    let next = search(&dir, query, &["--session", "implicit"]);
    assert!(!next.contains("value=0)") && next.contains("value=1799)"));
}
