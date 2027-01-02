//! Bare calls rank declarations by parameter order without claiming dispatch.
use std::{fs, process::Command};

fn search(files: &[(&str, &str)], query: &str, flags: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (path, text) in files {
        fs::write(dir.path().join(path), text).unwrap();
    }
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("NO_COLOR", "1")
        .env("DO_NOT_TRACK", "1")
        .args(["search", query, "."])
        .args(flags)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn calls_keep_competing_declarations_and_hide_unrelated_argument_hits() {
    let files=[
        ("a.py","def decode_item(opts, source):\n    return 8\n"),
        ("b.py","def run(source, opts):\n    return decode_item(source, opts)\n"),
        ("extra.py","def unrelated(source, opts):\n    return source\n"),
        ("z.py","def decode_item(source, opts):\n    value = source.read()\n    return opts.apply(value)\n"),
    ];
    let q = "decode_item(source, opts)";
    let page = search(&files, q, &[]);
    assert!(
        page.contains("Candidate") && !page.contains("Implementation"),
        "{page}"
    );
    for text in ["a.py", "b.py", "z.py", "value = source.read()"] {
        assert!(page.contains(text), "{page}");
    }
    assert!(!page.contains("extra.py"), "{page}");
    let one = search(&files, q, &["--max-results", "1"]);
    assert!(
        one.contains("value = source.read()") && !one.contains("return 8"),
        "{one}"
    );
    let other = search(&files, "decode_item(opts,source)", &["--max-results", "1"]);
    assert!(
        other.contains("return 8") && !other.contains("value = source.read()"),
        "{other}"
    );
}

#[test]
fn signature_is_no_proof_of_a_binding() {
    let source="def decode_item(source, opts):\n    return 0\n\ndef decode_item(raw, options):\n    return 1\n\ndecode_item(source, opts)\n";
    let page = search(&[("run.py", source)], "decode_item(source, opts)", &[]);
    assert!(
        page.contains("decode_item(raw, options)") && !page.contains("Implementation"),
        "{page}"
    );
    for query in [
        "decode_item(opts, source)",
        "decode_item(source, unknown)",
        "decode_item(source, opts) AND marker",
        "\"decode_item(source, opts)\"",
    ] {
        let out = search(&[("run.py", source)], query, &[]);
        assert!(!out.contains("Candidate"), "{out}");
    }
    let kw = search(
        &[(
            "other.py",
            "def decode_item(source, *, opts):\n    return 0\n",
        )],
        "decode_item(source, opts)",
        &[],
    );
    assert!(!kw.contains("Candidate"), "{kw}");
}

#[test]
fn small_declarations_use_the_existing_parameter_parser() {
    for (file,text) in [
        ("util.js","function readValue(raw, key) {\n  let checked = raw.trim();\n  return checked[key];\n}"),
        ("util.rs","fn read_value(raw: String, key: usize) -> usize {\n    let checked = raw.len();\n    checked + key\n}"),
        ("util.go","package demo\nfunc readValue(raw, key int) int {\n    checked := raw + 1\n    return checked + key\n}"),
    ]{
        let q=if file.ends_with(".rs"){"read_value(raw, key)"}else{"readValue(raw, key)"};
        let out=search(&[(file,text)],q,&[]);
        assert!(out.contains("Candidate") && out.contains("checked"),"{file}: {out}");
        let exact=search(&[(file,text)],q,&["--exact"]);
        assert!(!exact.contains("Candidate"),"{exact}");
    }
}

#[test]
fn a_binding_on_page_two_is_discoverable_from_page_one() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("src");
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("a.py"),
        "def decode_item(source, opts):\n    return 'first'\n",
    )
    .unwrap();
    fs::write(
        dir.join("b.py"),
        "def decode_item(raw, flags):\n    return 'second'\n",
    )
    .unwrap();
    let page = || {
        let out = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(root.path())
            .env("HOME", root.path())
            .env("TMPDIR", root.path())
            .env("XDG_CACHE_HOME", root.path())
            .env("NO_COLOR", "1")
            .env("DO_NOT_TRACK", "1")
            .args([
                "search",
                "decode_item(source, opts)",
                "src",
                "--session",
                "call-test",
                "--max-results",
                "1",
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let first = page();
    assert!(
        first.contains("'first'")
            && first.contains("--session <ID>")
            && !first.contains("'second'"),
        "{first}"
    );
    let second = page();
    assert!(
        second.contains("'second'") && !second.contains("'first'"),
        "{second}"
    );
}

#[test]
fn a_partial_window_may_be_replaced_by_its_short_ast_declaration() {
    let js = r#"const preamble = 1;

const combine_values = (first, second) => {
    const left = first;
    const right = second;
    const total = left + right;
    if (total > 50) {
        return 50;
    }
    return total;
};

module.exports = { combine_values };
"#;
    let out = search(&[("lib.js", js)], "combine_values(first, second)", &[]);
    assert!(
        out.contains("Candidate") && out.contains("return total;"),
        "{out}"
    );
}

#[test]
fn large_matches_still_use_the_outline() {
    let mut body = String::from("def apply_values(first, second):\n");
    for _ in 0..150 {
        body.push_str("    first += 1\n");
    }
    body.push_str("    return first + second\n");
    let out = search(&[("source.py", &body)], "apply_values(first, second)", &[]);
    assert!(
        out.contains("def apply_values") && out.matches("first += 1").count() < 100,
        "{out}"
    );
}
