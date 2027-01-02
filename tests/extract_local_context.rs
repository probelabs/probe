//! Agent reads at a local statement should include the callable that owns it.
use serde_json::{json, Value};
use std::{fs, process::Command};
use tempfile::TempDir;

fn extract(dir: &TempDir, target: &str, flags: &[&str]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["extract", "--format", "json"])
        .args(flags)
        .arg(target)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{target} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut page: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        page["results"].as_array().unwrap().len(),
        1,
        "{target} {page}"
    );
    page["results"][0].take()
}

#[test]
fn python_local_statements_include_decorators_and_guards() {
    let dir = tempfile::tempdir().unwrap();
    let source = r#"LIMIT = 12
class Queue:
    capacity = LIMIT
    @classmethod
    def reserve(cls, used):
        remaining = cls.capacity - used
        if remaining > 0:
            remaining -= 1
            record(remaining)
        return remaining

    def clear(self):
        self.items = []
"#;
    fs::write(dir.path().join("queue.py"), source).unwrap();
    for line in [6, 8, 9, 10] {
        let hit = extract(&dir, &format!("queue.py:{line}"), &[]);
        assert_eq!(hit["lines"], json!([4, 10]), "{hit}");
        assert_eq!(
            hit["code"],
            source
                .lines()
                .skip(3)
                .take(7)
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
    for line in [1, 3] {
        let hit = extract(&dir, &format!("queue.py:{line}"), &[]);
        assert_eq!(hit["lines"], json!([line, line]), "{hit}");
    }
    for mode in ["--exact-lines", "--bounded-lines"] {
        let literal = extract(&dir, "queue.py:8-8", &[mode]);
        assert_eq!(literal["lines"], json!([8, 8]));
        assert_eq!(literal["code"], "            remaining -= 1");
    }
}

#[test]
fn python_uses_the_innermost_function_and_respects_nested_classes() {
    let dir = tempfile::tempdir().unwrap();
    let src = r#"def make_converter():
    class Settings:
        scale = 3
    def convert(value):
        scaled = value * Settings.scale
        return scaled
    return convert
"#;
    fs::write(dir.path().join("convert.py"), src).unwrap();
    for (line, span) in [(3, [3, 3]), (5, [4, 6]), (7, [1, 7])] {
        let hit = extract(&dir, &format!("convert.py:{line}"), &[]);
        assert_eq!(hit["lines"], json!(span), "{hit}");
    }
}

#[test]
fn c_and_cpp_local_declarations_include_the_function_but_globals_stay_small() {
    let dir = tempfile::tempdir().unwrap();
    let src = r#"static const int limit = 100;
static int clamp(int value) {
    int bounded = value < limit ? value : limit;
    return bounded < 0 ? 0 : bounded;
}
"#;
    for ext in ["c", "h", "cpp", "cc", "cxx", "hpp", "hxx"] {
        let file = format!("clamp.{ext}");
        fs::write(dir.path().join(&file), src).unwrap();
        let hit = extract(&dir, &format!("{file}:3"), &[]);
        assert_eq!(hit["lines"], json!([2, 5]), "{file} {hit}");
        let global = extract(&dir, &format!("{file}:1"), &[]);
        assert_eq!(global["lines"], json!([1, 1]), "{file} {global}");
    }
}

#[test]
fn cpp_header_uses_the_nearest_lambda_or_method() {
    let dir = tempfile::tempdir().unwrap();
    let src = r#"namespace math {
struct Converter {
    int convert(int x) {
        auto square = [](int n) {
            int result = n * n;
            return result;
        };
        int converted = square(x);
        return converted;
    }
};
}
"#;
    fs::write(dir.path().join("convert.h"), src).unwrap();
    let inner = extract(&dir, "convert.h:5", &[]);
    assert_eq!(inner["lines"], json!([4, 7]), "{inner}");
    let outer = extract(&dir, "convert.h:8", &[]);
    assert_eq!(outer["lines"], json!([3, 10]), "{outer}");
}

#[test]
fn python_import_locations_do_not_expand_to_unrelated_declarations() {
    let dir = tempfile::tempdir().unwrap();
    let source = "from __future__ import annotations\nimport os as system\nfrom calendar import (\n    month_name,\n    month_abbr,\n)\n\ndef load():\n    import math\n    return math.pi\n";
    fs::write(dir.path().join("loader.py"), source).unwrap();

    for (line, span) in [
        (1, [1, 1]),
        (2, [2, 2]),
        (4, [3, 6]),
        (5, [3, 6]),
        (9, [8, 10]),
    ] {
        let hit = extract(&dir, &format!("loader.py:{line}"), &[]);
        assert_eq!(hit["lines"], json!(span), "{hit}");
    }
    let group = extract(&dir, "loader.py:4", &[]);
    assert_eq!(
        group["code"],
        "from calendar import (\n    month_name,\n    month_abbr,\n)"
    );
    let exact = extract(&dir, "loader.py:4-4", &["--exact-lines"]);
    assert_eq!(exact["lines"], json!([4, 4]));
    let range = extract(&dir, "loader.py:4-10", &[]);
    assert!(range["code"].as_str().unwrap().contains("return math.pi"));
    let all = extract(&dir, "loader.py", &[]);
    assert_eq!(all["lines"], json!([1, 10]));
}

#[test]
fn leading_whitespace_does_not_hide_a_top_level_import() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("mod.py"),
        "\nfrom . import (\n    func,\n    var,\n)\n\ndef untouched():\n    return 1\n",
    )
    .unwrap();
    let hit = extract(&dir, "mod.py:3", &[]);
    assert_eq!(hit["lines"], json!([2, 5]), "{hit}");
}
