//! A word that disappears during prose analysis can still be the entire query.
use std::fs;
use std::process::Command;

fn search(files: &[(&str, &str)], query: &str, flags: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (file, text) in files {
        fs::write(dir.path().join(file), text).unwrap();
    }
    let result = Command::new(env!("CARGO_BIN_EXE_probe"))
        .args(["search", query, "."])
        .args(flags)
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env("HOME", dir.path())
        .env("DO_NOT_TRACK", "1")
        .env("RAYON_NUM_THREADS", "2")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{query}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn verified_code_excludes_strings_comments_and_substrings_even_in_files_only() {
    let files = [
        ("call.py", "def run(q): return q.where(3)\n"),
        ("comments.py", "# x.where(218)\n"),
        ("message.py", "msg = 'where(305)'\n"),
        ("other.py", "def elsewhere(): return 121\n"),
        ("notes.md", "Use where(4) to filter the result\n"),
        ("query.py", "def where(q): return q + 1\n"),
    ];
    for flags in [&[][..], &["--files-only"], &["--format", "json"]] {
        let page = search(&files, "where", flags);
        for path in ["query.py", "call.py"] {
            assert!(page.contains(path), "{flags:?} {page}");
        }
        for path in ["comments.py", "message.py", "other.py", "notes.md"] {
            assert!(!page.contains(path), "{flags:?} {page}");
        }
    }
    let page = search(&files, "where", &["--max-results", "1"]);
    assert!(
        page.contains("def where(q)") && !page.contains("def run"),
        "{page}"
    );
}

#[test]
fn hiding_a_test_keeps_production_byte_columns_on_the_same_line() {
    let files = [(
        "both.rs",
        "#[cfg(test)] fn hidden() { has(\"résumé\"); } pub fn has(value: i32) -> i32 { value }\n",
    )];
    for query in ["has", "Has"] {
        for flags in [&[][..], &["--format", "json"], &["--files-only"]] {
            let page = search(&files, query, flags);
            assert!(page.contains("both.rs"), "{page}");
            assert!(!page.contains("hidden()"), "{page}");
            if flags != ["--files-only"] {
                assert!(page.contains("pub fn has("), "{page}");
            }
        }
    }
}

#[test]
fn code_miss_offers_an_explicit_escape_for_text() {
    let prose = [("notes.py", "# where(query) happens here\n")];
    let page = search(&prose, "where", &[]);
    assert!(
        page.contains("No results found.") && page.contains("--exact"),
        "{page}"
    );
    assert!(!page.contains("happens here"), "{page}");
    for (query, flags) in [("where", &["--exact"][..]), ("\"where\"", &[])] {
        let page = search(&prose, query, flags);
        assert!(page.contains("happens here"), "{page}");
    }
    for query in ["the and of", "where otherthing", "where?", "where ext:go"] {
        let page = search(&prose, query, &[]);
        assert!(!page.contains("Retry with --exact"), "{page}");
    }
}

#[test]
fn preserve_declarations_and_unicode_offsets_across_grammars() {
    for (file, query, text, hit) in [
        (
            "q.rs",
            "has",
            "pub fn has(item: i32) -> i32 { item }\n",
            "fn has(",
        ),
        (
            "q.php",
            "where",
            "<?php class Q { public function where($x) { return $x; } }\n",
            "function where(",
        ),
        (
            "q.js",
            "where",
            "export function where(x) { return x; }\n",
            "function where(",
        ),
        (
            "q.go",
            "once",
            "package q\ntype Once struct { Name string }\n",
            "type Once",
        ),
        (
            "Q.java",
            "where",
            "class Q { static int where(int n) { return n; } }\n",
            "int where(",
        ),
        (
            "q.py",
            "where",
            "def select(π): return π.where(3)\n",
            "π.where(3)",
        ),
        (
            "q.scala",
            "after",
            "object Q { def after[T](value: T): T = value }\n",
            "def after[T]",
        ),
        (
            "q.ts",
            "where",
            "export class Where { key = 1 }\n",
            "class Where",
        ),
    ] {
        let page = search(&[(file, text)], query, &["--max-tokens", "5000"]);
        assert!(page.contains(hit), "{file} {page}");
    }
}

#[test]
fn c_declarators_outrank_calls_and_macro_text_is_unverified() {
    let files = [
        ("a.c", "int run(void) { return where(3); }\n"),
        ("p.rs", "fn query() { sql!(WHERE (id=1)); }\n"),
        ("z.c", "int where(int x) { return x; }\n"),
    ];
    let page = search(&files, "where", &["--max-results", "1"]);
    assert!(
        page.contains("int where(int x)") && !page.contains("a.c"),
        "{page}"
    );
    let page = search(&files, "where", &["--files-only"]);
    assert!(
        page.contains("a.c") && page.contains("z.c") && !page.contains("p.rs"),
        "{page}"
    );
}

#[test]
fn the_selected_method_is_not_blocked_by_an_oversized_container() {
    let class = format!("<?php\nclass Sql {{\n    public $from;\n{}    public function from($item) {{ return $item; }}\n}}\n", "    // unrelated field documentation\n".repeat(2000));
    let page = search(
        &[
            ("z.php", &class),
            ("a.php", "<?php\nfunction run($q) { return $q->from; }\n"),
        ],
        "from",
        &["--max-tokens", "5000", "--max-results", "1"],
    );
    assert!(
        page.contains("public function from($item)") && !page.contains("function run"),
        "{page}"
    );
}
