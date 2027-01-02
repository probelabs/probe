//! Initializer evidence should be readable even after dropping intervening fields.
use std::{fs, process::Command};

fn outline(file: &str, source: &str, query: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(file), source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", query, ".", "--format", "outline"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn python_signature_ends_before_first_unrelated_statement() {
    let source = r#"class RangeCodec:
    def __init__(
        self,
        settings,
        base=16,
    ):
        self.tag = settings.secret
        self.byte_width = int(settings.byte_width, base)

    def encode_value(self, number):
        return hex(number)
"#;
    let result = outline("codec.py", source, "RangeCodec encode_value byte_width");
    for expected in [
        "def __init__(",
        "base=16,",
        "):",
        "int(settings.byte_width, base)",
    ] {
        assert!(result.contains(expected), "{result}");
    }
    assert!(!result.contains("settings.secret"), "{result}");
}

const SOURCE: &str = r#"class RangeCodec<T> {
    constructor(
        settings: any,
        base: number = 16
    )
    {
        this.tag = settings.secret;
        this.byteWidth = parseInt(settings.byteWidth, base);
    }
    encodeValue(number: number) {
        return number.toString(16);
    }
}
"#;

#[test]
fn generic_class_keeps_multiline_constructor_with_brace_on_separate_line() {
    let result = outline("codec.ts", SOURCE, "RangeCodec encodeValue byteWidth");
    assert!(
        result
            .lines()
            .any(|line| line.split_whitespace().eq(["6", "{"])),
        "{result}"
    );
    for expected in [
        "constructor(",
        "base: number = 16",
        "parseInt(settings.byteWidth, base)",
    ] {
        assert!(result.contains(expected), "{result}");
    }
    assert!(!result.contains("settings.secret"), "{result}");
}

#[test]
fn ordinary_method_does_not_get_constructor_evidence() {
    for name in ["initialize", "static constructor"] {
        let source = SOURCE.replace("constructor(", &format!("{name}("));
        let result = outline("codec.ts", &source, "RangeCodec encodeValue byteWidth");
        assert!(result.contains("encodeValue("), "{result}");
        assert!(!result.contains("Related definition"), "{result}");
    }
}

#[test]
fn oversized_header_is_not_partially_expanded() {
    let args = (0..20)
        .map(|i| format!("        value{i}: number,\n"))
        .collect::<String>();
    let source = SOURCE.replace("        base:", &format!("{args}        base:"));
    let result = outline("codec.ts", &source, "RangeCodec encodeValue byteWidth");
    assert!(result.contains("encodeValue("), "{result}");
    assert!(!result.contains("parseInt(settings.byteWidth"), "{result}");
}
