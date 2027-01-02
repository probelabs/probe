//! A trailing number is part of the requested name, even among frequent uses of its stem.
use std::{fs, process::Command};

fn search(files: &[(&str, &str)], query: &str, extra: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for &(file, source) in files {
        fs::write(dir.path().join(file), source).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env("DO_NOT_TRACK", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", query, "."])
        .args(extra)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn assert_source(page: &str, file: &str, lines: &[&str]) {
    assert!(
        page.split("File: ").skip(1).any(|block| {
            let Some((path, source)) = block.split_once('\n') else {
                return false;
            };
            std::path::Path::new(path.trim()).ends_with(file)
                && lines.iter().all(|line| source.contains(*line))
        }),
        "missing {lines:?} in {file}\n{page}"
    );
}

#[test]
fn numbered_javascript_functions_keep_the_requested_branch_among_stem_matches() {
    let callers = (0..60)
        .map(|i| format!("function layer{i}() {{ return draw(draw23(2)) + draw67(6); }}\n"))
        .collect::<String>();
    let files = [
        ("layers.js", callers.as_str()),
        (
            "pencil.js",
            "export function draw2(n) {\n  if (n < 1) return -27;\n  return n * 2;\n}\n",
        ),
        (
            "brush.js",
            "export function draw6(n) {\n  if (n > 80) return -63;\n  return n * 6;\n}\n",
        ),
        (
            "guide.md",
            "Use draw2(n) for pencil strokes and draw6(n) for brush strokes.\n",
        ),
        (
            "layers.test.js",
            "function draw2(n) { return mockStroke(n); }\n",
        ),
    ];
    for (name, file, branch) in [
        ("draw2", "pencil.js", "if (n < 1) return -27;"),
        ("draw6", "brush.js", "if (n > 80) return -63;"),
    ] {
        let page = search(&files, name, &["--max-tokens", "400"]);
        assert_source(&page, file, &[&format!("function {name}(n)"), branch]);
        assert!(!page.contains("mockStroke"), "{page}");
    }
    let tests = search(&files, "mockStroke", &["--allow-tests"]);
    assert_source(&tests, "layers.test.js", &["return mockStroke(n)"]);
}

#[test]
fn rust_lookup_preserves_the_full_suffix() {
    let callers = (0..60)
        .map(|i| format!("fn pass_{i}() -> i32 {{ blend(blend1(12)) + blend128(12) }}\n"))
        .collect::<String>();
    let source = "pub fn blend12(alpha: i32) -> i32 {
    if alpha < 0 {
        return -91;
    }
    alpha / 12
}
";
    let page = search(
        &[("passes.rs", &callers), ("ink.rs", source)],
        "blend12",
        &["--max-tokens", "400"],
    );
    assert_source(
        &page,
        "ink.rs",
        &["fn blend12(", "if alpha < 0", "return -91;"],
    );
}

#[test]
fn a_header_with_namespace_macros_keeps_the_numbered_body() {
    let header = r#"#define OPEN_VERSION(v) inline namespace v {
#define CLOSE_VERSION }
namespace pigment {
OPEN_VERSION(stable)
inline int tint(int n) { return n; }
inline int tint4(int n) {
    if (n > 255) return -41;
    return n / 4;
}
CLOSE_VERSION
}
"#;
    let page = search(&[("colors.h", header)], "tint4", &[]);
    assert_source(
        &page,
        "colors.h",
        &["int tint4(int n)", "if (n > 255) return -41;"],
    );
}

#[test]
fn same_named_methods_do_not_resolve_an_unknown_receiver() {
    let source = r#"class Canvas:
    def draw2(self, pen, n):
        if n <= 0:
            return -17
        return pen.finish(n)

class Pencil:
    def finish(self, n):
        return n + 7

class Brush:
    def finish(self, n):
        return n + 11
"#;
    let page = search(&[("paint.py", source)], "draw2", &[]);
    assert_source(
        &page,
        "paint.py",
        &["def draw2(", "return -17", "return pen.finish(n)"],
    );
    for invented in [
        "called from",
        "Canvas.finish",
        "Pencil.draw2",
        "Brush.draw2",
    ] {
        assert!(!page.contains(invented), "{page}");
    }
}

#[test]
fn explicit_search_syntax_keeps_literal_and_filter_semantics() {
    let files = [
        ("labels.js", "const caption = 'draw2 canvas';\n"),
        ("other.js", "const alternate = 'draw3 canvas';\n"),
        ("paint.py", "def draw2(n):\n    return n + 53\n"),
    ];
    for (query, flags) in [
        (r#""draw2" ext:js"#, &[][..]),
        ("draw2 AND canvas", &[][..]),
        ("draw2 canvas", &["--exact"][..]),
    ] {
        let page = search(&files, query, flags);
        assert_source(&page, "labels.js", &["const caption = 'draw2 canvas'"]);
        assert!(!page.contains("return n + 53"), "{query}\n{page}");
        // An unquoted AND still allows stem matches for its left operand.
        if query != "draw2 AND canvas" {
            assert!(!page.contains("draw3 canvas"), "{query}\n{page}");
        }
    }
}

#[test]
fn a_numbered_field_without_a_callable_keeps_literal_references() {
    let page = search(
        &[(
            "values.cpp",
            include_str!("fixtures/position_tests/cpp_positions.cpp"),
        )],
        "field2",
        &["--max-tokens", "130", "--allow-tests"],
    );
    assert_source(
        &page,
        "values.cpp",
        &["std::string field2;", "field2(\"\")"],
    );
}
