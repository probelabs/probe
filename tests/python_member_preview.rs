//! Typing signatures can share a declaration preview without proving dispatch.
use std::process::Command;
use tempfile::TempDir;

const SOURCE: &str = r#"import typing as t

class Reader:
    @t.overload
    def decode(self, value: bytes) -> str: ...

    # Text is already decoded.
    @t.overload
    def decode(self, value: str) -> str: pass

    def decode(self, value):
        return value.strip()
"#;

fn query(source: &str, other: &str, flags: &[&str]) -> String {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("reader.py"), source).unwrap();
    if !other.is_empty() {
        std::fs::write(dir.path().join("other.py"), other).unwrap();
    }
    let p = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("PROBE_SESSION_ID")
        .args(["search", "Reader.decode", "."])
        .args(flags)
        .output()
        .unwrap();
    assert!(p.status.success(), "{}", String::from_utf8_lossy(&p.stderr));
    String::from_utf8(p.stdout).unwrap()
}

#[test]
fn only_the_concrete_declaration_is_previewed() {
    let direct = SOURCE
        .replace("import typing as t", "from typing import overload")
        .replace("@t.overload", "@overload");
    for src in [SOURCE, &direct] {
        let out = query(src, "", &[]);
        assert_eq!(out.matches("owner unverified").count(), 1, "{out}");
        assert!(out.contains("return value.strip()"), "{out}");
        assert!(
            !out.contains("overload") && !out.contains("value:"),
            "{out}"
        );
        assert!(!out.contains("Implementation"), "{out}");
    }
}

#[test]
fn literal_uses_take_priority_over_the_preview() {
    let caller = "def unpack(obj, raw):\n    return Reader.decode(obj, raw)\n";
    let out = query(SOURCE, caller, &[]);
    assert!(
        out.find("return Reader.decode").unwrap() < out.find("owner unverified").unwrap(),
        "{out}"
    );
    let out = query(SOURCE, caller, &["--max-results", "1"]);
    assert!(
        out.contains("return Reader.decode") && !out.contains("owner unverified"),
        "{out}"
    );
}

#[test]
fn reject_lookalikes_rebindings_and_competing_bodies() {
    for src in [
        SOURCE.replace("import typing", "import custom"),
        SOURCE.replace("class Reader:", "class Reader:\n    t = other"),
        SOURCE.replace("str: ...", "str: return 'stub'"),
        SOURCE.replace("return value.strip()", "raise NotImplementedError"),
        SOURCE.replace("class Reader:", "@register\nclass Reader:"),
        SOURCE.replace(
            "class Reader:",
            "class Reader:\n    def decode(self, v): return v",
        ),
        format!("{SOURCE}    def decode(self, v): return v\n"),
        format!("{SOURCE}    def reset(self): self.decode = other\n"),
        format!("{SOURCE}    if flag:\n        from other import decode\n"),
        format!("{SOURCE}setattr(Reader, 'decode', other)\n"),
        format!("{SOURCE}A = Reader\nB = A\ndel B.decode\n"),
        format!("{SOURCE}A = B = Reader\nA.decode = other\n"),
        format!("{SOURCE}A = (Reader)\nB = A\ndel other.x, (B).decode\n"),
        format!("{SOURCE}Reader = other\n"),
    ] {
        let out = query(&src, "", &[]);
        assert!(
            !out.contains("owner unverified") && !out.contains("Implementation"),
            "{src}\n{out}"
        );
    }
    let out = query(
        SOURCE,
        "class Reader:\n    def decode(self, raw): return raw\n",
        &[],
    );
    assert!(
        !out.contains("owner unverified") && !out.contains("Implementation"),
        "{out}"
    );
}
