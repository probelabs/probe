//! Optional reads must be safe when copied into an exact-lines batch.
use std::{fs, process::Command};

fn search(inner: &str, trailing: &str, allow_tests: bool, format: &str) -> String {
    let src = format!(
        r#"struct Batch;
struct Other;
impl Batch {{
    pub fn flush_batch(&self, entries: &Other, offset: usize) -> usize {{
        if offset == 0 {{
            return 0;
        }}
        self.write_index(offset) + entries.write_index(offset)
    }}

    fn write_index(&self, offset: usize) -> usize {{
        offset + 10
    }}
}}

impl Other {{
    fn write_index(&self, offset: usize) -> usize {{
        {inner}
        offset + 20
    }} // {trailing}
}}
"#
    );
    let page = run(
        "batch.rs",
        &src,
        "flush_batch entries offset",
        allow_tests,
        format,
    );
    assert!(page.contains("offset + 10"), "{page}");
    page
}

fn run(file: &str, src: &str, query: &str, allow_tests: bool, format: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(file), src).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_probe"));
    cmd.current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .args([
            "search",
            query,
            ".",
            "--session",
            "reads",
            "--format",
            format,
        ]);
    if allow_tests {
        cmd.arg("--allow-tests");
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn oversized_trailing_bytes_outside_the_ast_do_not_break_a_batch() {
    for format in ["outline", "outline-xml"] {
        assert!(search("", "ok", false, format).contains("Other.write_index"));
        assert!(!search("", &"x".repeat(275_000), false, format).contains("Other.write_index"));
    }
}

#[test]
fn optional_ranges_respect_test_exclusions_inside_production_functions() {
    let nested = "#[cfg(test)]\n        fn hidden() {}";
    for format in ["outline", "outline-xml"] {
        assert!(!search(nested, "", false, format).contains("Other.write_index"));
        assert!(search(nested, "", true, format).contains("Other.write_index"));
        assert!(search(
            "#[cfg(not(test))]\n        fn visible() {}",
            "",
            false,
            format
        )
        .contains("Other.write_index"));
    }
}

#[test]
fn a_pair_loses_both_targets_when_its_second_body_contains_a_test() {
    let source = r#"def rebuild_queue(payload, fallback):
    if not payload and is_valid(payload):
        return fallback
    return payload + payload

def replay(payload):
    return process_payload(payload)

def process_payload(payload):
    if not payload and is_valid(payload):
        return {}
    return payload.copy()
"#;
    let query = "rebuild_queue replay is_valid";
    let normal = run("apple.py", source, query, false, "outline");
    assert!(
        normal.contains("apple.py:6-7") && normal.contains("apple.py:9-12"),
        "{normal}"
    );
    let nested = source.replace(
        "def process_payload(payload):",
        "def process_payload(payload):\n    def test_probe(): pass",
    );
    let page = run("apple.py", &nested, query, false, "outline");
    assert!(page.contains("return payload + payload"), "{page}");
    assert!(
        !page.contains("apple.py:6-") && !page.contains("apple.py:9-"),
        "{page}"
    );
}

#[test]
fn a_full_menu_skips_large_visible_branches_without_splitting_short_ones() {
    for (calls, target) in [
        (10, "worker.py:3-13 worker.py:26-55"),
        (2, "worker.py:3-47"),
    ] {
        let mut source = String::new();
        for name in [
            "rebuild_queue",
            "repair_queue",
            "report_queue",
            "rewrite_queue",
        ] {
            source.push_str(&format!("def {name}(payload, fallback):\n"));
            for i in 0..42 {
                if i == 12 {
                    source.push_str("    if not payload:\n");
                    source.push_str(&"        process(payload)\n".repeat(calls));
                    source.push_str("        return fallback\n");
                }
                source.push_str(&format!("    result{i} = {i}\n"));
            }
            source.push_str("    return rebuild_queue(payload, fallback)\n\n");
        }
        let search = |format| {
            run(
                "worker.py",
                &source,
                "rebuild_queue payload fallback",
                false,
                format,
            )
        };
        let page = search("outline");
        let rows: Vec<_> = page.lines().filter(|line| line.starts_with("- ")).collect();
        assert_eq!(rows.len(), 4, "{page}");
        assert!(
            rows[0].starts_with(&format!("- {target}  rebuild_queue ·")),
            "{page}"
        );
        assert!(rows.join(" ").matches("worker.py:").count() <= 8);

        let xml = search("outline-xml");
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let options: Vec<_> = doc
            .descendants()
            .filter(|n| n.has_tag_name("read_option"))
            .collect();
        assert_eq!(options.len(), 4, "{xml}");
        assert_eq!(options[0].attribute("target"), Some(target));
        assert_eq!(options[0].attribute("exact_lines"), Some("true"));
    }
}
