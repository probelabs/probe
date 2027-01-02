//! A word that disappears during prose analysis can still be the entire query.
use std::fs;
use std::process::Command;

fn search(ext: &str, source: &str, query: &str, flags: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(format!("account.{ext}")), source).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_probe"))
        .args(["search", query, "."])
        .args(flags)
        .env("NO_COLOR", "1")
        .env("DO_NOT_TRACK", "1")
        .env("RAYON_NUM_THREADS", "2")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{ext}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

fn visible(page: &str, line: &str) -> bool {
    page.lines().any(|row| {
        row.trim_start()
            .split_once(' ')
            .is_some_and(|(n, text)| n.parse::<usize>().is_ok() && text.trim() == line.trim())
    })
}

#[test]
fn standalone_language_keywords_reach_source_without_quotes() {
    for (ext, query, line) in [
        ("py", "async", "async def lookup():"),
        ("rs", "async", "pub async fn lookup() -> usize { 1 }"),
        (
            "ts",
            "interface",
            "export interface Marker { key: string; }",
        ),
        (
            "swift",
            "async",
            r#"func lookup() async -> String { return "hello" }"#,
        ),
        ("js", "function", "export function lookup() { return 42; }"),
        ("go", "struct", "type Basket struct { Size int }"),
        ("java", "class", "public class Marker {}"),
        (
            "php",
            "function",
            "function checkout($amount) { return $amount; }",
        ),
        ("cs", "enum", "public enum State { Open, Closed }"),
        ("cpp", "class", "class Basket { int count; };"),
        ("c", "void", "void update(int n) {}"),
        ("rb", "class", "class Basket"),
    ] {
        let source = match ext {
            "py" => format!("{line}\n    return 1\n"),
            "php" => format!("<?php\n{line}\n"),
            "go" => format!("package orders\n{line}\n"),
            "rb" => format!("{line}\nend\n"),
            _ => format!("{line}\n"),
        };
        let page = search(ext, &source, query, &[]);
        assert!(visible(&page, line), "{ext} {query}: {page}");
    }
}

#[test]
fn changed_stems_keep_both_the_original_and_inflected_spelling() {
    for (ext, query, line) in [
        ("html", "gallery", r#"<div class="gallery">Hey</div>"#),
        ("js", "memory", "let memory = 100;"),
        ("ts", "query", "export function query() { return 0; }"),
        ("rs", "gallery", "pub fn galleries() -> bool { true }"),
    ] {
        let page = search(ext, line, query, &[]);
        assert!(visible(&page, line), "{ext} {query}: {page}");
    }
    let plural = "pub fn galleries() -> bool { true }";
    for (query, flags) in [("\"gallery\"", &[][..]), ("gallery", &["--exact"][..])] {
        assert!(!visible(&search("rs", plural, query, flags), plural));
    }
}

#[test]
fn standalone_recovery_does_not_leak_into_filters_or_expressions() {
    use probe_code::search::elastic_query::{parse_query, Expr};
    fn terms(q: &str) -> Vec<String> {
        fn visit(e: Expr, v: &mut Vec<String>) {
            match e {
                Expr::Term { keywords, .. } => v.extend(keywords),
                Expr::And(a, b) | Expr::Or(a, b) => {
                    visit(*a, v);
                    visit(*b, v);
                }
            }
        }
        let mut v = vec![];
        visit(parse_query(q, false).unwrap(), &mut v);
        v
    }
    assert_eq!(terms(" async "), ["async"]);
    assert!(terms("the").is_empty());
    assert!(terms("async?").is_empty());
    assert!(!terms("async AND client").iter().any(|s| s == "async"));
    assert!(!terms("gallery OR client").iter().any(|s| s == "gallery"));
    assert!(!terms("gallery language:rust")
        .iter()
        .any(|s| s == "gallery"));
    assert!(matches!(
        parse_query("async", false),
        Ok(Expr::Term { exact: true, .. })
    ));
    assert_eq!(terms("gallery"), ["gallery", "galleri"]);
}

#[test]
fn recovered_keywords_are_whole_words_even_in_a_file_with_other_hits() {
    for (word, noise) in [
        ("if", "gift"),
        ("class", "classify"),
        ("async", "asynchronous"),
        ("go", "goat"),
        ("fn", "fn_handler"),
        ("if", "éif"),
    ] {
        let line = format!("def {noise}():");
        let source = format!("{line}\n    return 1\n");
        let page = search("py", &source, word, &[]);
        assert!(!visible(&page, &line), "{word} matched a substring: {page}");
        assert!(visible(&search("py", &source, word, &["--exact"]), &line));
        assert!(visible(
            &search("py", &source, &format!("\"{word}\""), &[]),
            &line
        ));
    }
    let source =
        "def gift():\n    return 2\n\ndef handle(input):\n    if input:\n        return 1\n";
    let page = search("py", source, "if", &[]);
    assert!(visible(&page, "if input:"), "{page}");
    assert!(!visible(&page, "def gift():"), "{page}");
}
