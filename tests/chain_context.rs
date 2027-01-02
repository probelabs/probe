//! Navigation must not claim that arbitrary indexed calls denote generic functions.
use std::{fs, process::Command};

const API: &str = r#"package records
func DecodePoint(raw any) int {
    result, _ := DecodePointChecked(raw)
    return result
}
func DecodePointChecked(raw any) (int, error) {
    return decodeAs[int](raw)
}
"#;
const HELPERS: &str = r#"package records
func decodeAs[T any](raw any) (T, error) {
    p, ok, err := decodeValue[T](raw)
    if err != nil {
        return p, err
    }
    if !ok {
        return p, failure
    }
    return p, nil
}
func decodeValue[T any](raw any) (T, bool, error) {
    value, ok := raw.(T)
    if !ok {
        return value, false, nil
    }
    return value, true, nil
}
var failure error
"#;

fn run(api: &str, helpers: &str, args: &[&str]) -> String {
    search(
        &[("public.go", api), ("worker.go", helpers)],
        "DecodePoint invalid element",
        args,
    )
}

fn search(files: &[(&str, &str)], query: &str, args: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (name, code) in files {
        fs::write(dir.path().join(name), code).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", query, ".", "--session", "chain"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn assert_reads(out: &str, file: &str, spans: [&str; 2]) {
    let expected = spans.map(|s| format!("{file}:{s}"));
    for raw in out
        .lines()
        .filter_map(|line| line.strip_prefix("Follow-up: "))
    {
        let hint: serde_json::Value = serde_json::from_str(raw).unwrap();
        if hint["tool"] == "extract" && hint["arguments"]["exact_lines"] == true {
            let targets = hint["arguments"]["targets"].as_str().unwrap();
            if expected.iter().all(|e| targets.contains(e.as_str())) {
                return;
            }
        }
    }
    for target in expected {
        assert!(
            out.lines()
                .any(|l| l.starts_with("- ") && l.contains(target.as_str())),
            "{out}"
        );
    }
}

#[test]
fn offers_a_bounded_pair_for_nested_generic_delegation() {
    let out = run(API, HELPERS, &[]);
    assert!(out.contains("return decodeAs[int](raw)"), "{out}");
    assert_reads(&out, "worker.go", ["2-11", "12-18"]);
    assert!(!out.contains("value, ok := raw.(T)"), "{out}");
    let limited = run(API, HELPERS, &["--max-results", "3"]);
    assert!(!limited.contains("worker.go:"), "{limited}");
}

#[test]
fn requires_a_unique_package_binding_and_a_returned_result() {
    for (api, helpers) in [
        (
            API.to_string(),
            HELPERS.replace("package records", "package other"),
        ),
        (
            API.replace(
                "DecodePointChecked(raw any)",
                "DecodePointChecked(raw any, decodeAs []func(any) (int, error))",
            )
            .replace("[int]", "[0]")
            .replace("DecodePointChecked(raw)", "DecodePointChecked(raw, nil)"),
            HELPERS.to_string(),
        ),
        (
            API.to_string(),
            HELPERS.replace("return p, nil", "return *new(T), nil"),
        ),
    ] {
        let out = run(&api, &helpers, &[]);
        assert!(out.contains("return decodeAs["), "{out}");
        assert!(!out.contains("worker.go:"), "{out}");
    }
}

#[test]
fn the_same_continuation_works_with_bare_and_typed_calls() {
    let names = [
        "decode_point",
        "decode_as",
        "decode_kind",
        "decode_size",
        "decode_unit",
    ];
    for (file, definition, call) in [
        ("a.py", "def NAME(raw):\n    return VALUE\n", "NEXT(raw)"),
        (
            "a.ts",
            "function NAME<T>(raw: T): T {\n    return VALUE;\n}\n",
            "NEXT<T>(raw)",
        ),
        (
            "a.rs",
            "fn NAME<T>(raw: T) -> T {\n    VALUE\n}\n",
            "NEXT::<T>(raw)",
        ),
    ] {
        let code = names
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let value = names
                    .get(i + 1)
                    .map_or_else(|| "raw".to_string(), |next| call.replace("NEXT", next));
                definition.replace("NAME", name).replace("VALUE", &value)
            })
            .collect::<Vec<_>>()
            .join("\n");
        let out = search(&[(file, &code)], "decode point invalid element", &[]);
        let spans = if file.ends_with(".py") {
            ["10-11", "13-14"]
        } else {
            ["13-15", "17-19"]
        };
        assert_reads(&out, file, spans);
    }
}

#[test]
fn intervening_writes_and_indirect_returns_are_not_continuations() {
    for change in [
        "p = fallback[T]()\n    return p, nil",
        "if p = fallback[T](); !ok { return p, err }\n    return p, nil",
        "return wrap(p), nil",
    ] {
        let out = run(API, &HELPERS.replace("return p, nil", change), &[]);
        assert!(out.contains("return decodeAs[int]"), "{out}");
        assert!(!out.contains("worker.go:"), "{out}");
    }
}

#[test]
fn an_unranked_package_declaration_also_conflicts() {
    let out = search(
        &[
            ("public.go", API),
            ("worker.go", HELPERS),
            (
                "platform.go",
                "package records\nfunc decodeValue[T any](v T) T\n",
            ),
        ],
        "DecodePoint invalid element",
        &[],
    );
    assert!(out.contains("return decodeAs[int]"), "{out}");
    assert!(!out.contains("worker.go:"), "{out}");
}

#[test]
fn a_python_guard_can_overwrite_the_bound_value() {
    let source = r#"def decode_point(raw):
    return decode_as(raw)

def decode_as(raw):
    return decode_kind(raw)

def decode_kind(raw):
    return decode_size(raw)

def decode_size(raw):
    v = decode_unit(raw)
    if (v := fallback()) is None:
        return None
    return v

def decode_unit(raw):
    return raw
"#;
    let out = search(&[("a.py", source)], "decode point invalid element", &[]);
    assert!(out.contains("return decode_size(raw)"), "{out}");
    assert!(!out.contains("a.py:16-17"), "{out}");
}
