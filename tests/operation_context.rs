//! Recover bounded operation context without changing the search scope.
use std::process::Command;

fn search(files: &[(&str, &str)], query: &str, args: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (name, source) in files {
        std::fs::write(dir.path().join(name), source).unwrap();
    }
    let result = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env("HOME", dir.path())
        .args(["search", query, "."])
        .args(args)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn a_test_can_supply_the_missing_argument() {
    let files = [
        ("core.py", "def connect_reader(buffer):\n    return buffer\n"),
        ("test_core.py", "def test_handles_zero_capacity():\n    zero_capacity = []\n    assert connect_reader(zero_capacity) == []\n"),
    ];
    let query = "connect_reader zero_capacity";
    let allowed = search(&files, query, &["--allow-tests"]);
    assert!(
        allowed.contains("assert connect_reader(zero_capacity)"),
        "{allowed}"
    );
    assert!(!search(&files, query, &[]).contains("test_core.py"));
}

#[test]
fn never_open_a_nested_test_during_completion() {
    let body = (0..43)
        .map(|i| format!("    offset += {i};\n"))
        .collect::<Vec<_>>();
    let src = format!("pub fn connect_reader(mut offset: u32) -> u32 {{\n{}    #[cfg(test)]\n    mod tests {{\n        #[test]\n        fn test_only() {{ assert_eq!(18742, 18742); }}\n    }}\n{}    offset\n}}\n",body[..24].concat().replace("offset += 0;", "if offset == 0 { return 1; }"),body[24..].concat());
    for q in [
        "connect_reader offset",
        "what does connect_reader do with offset?",
    ] {
        let page = search(&[("input.rs", &src)], q, &[]);
        assert!(
            page.contains("fn connect_reader") && !page.contains("18742"),
            "{page}"
        );
    }
}

#[test]
fn bare_operation_with_an_argument_keeps_the_guard_and_write() {
    let src = format!("package x\ntype Bucket struct{{ data []int }}\nfunc (b *Bucket) Put(key int) error {{\n    if key < 0 {{\n        return invalid\n    }}\n{}    if key > 100 {{\n        return reject\n    }}\n    b.data = append(b.data, key)\n    return b.expand()\n}}\nfunc (b *Bucket) expand() error {{\n    return nil\n}}\n", "    key += 1\n".repeat(42));
    let files = [("store.go", src.as_str())];
    for format in ["outline", "outline-xml"] {
        let page = search(&files, "Put expand", &["--format", format]);
        assert!(
            page.contains("return invalid") && page.contains("b.data = append(b.data, key)"),
            "{page}"
        );
    }
    let limited = search(&files, "Put expand", &["--max-tokens", "30"]);
    assert!(!limited.contains("b.data = append"), "{limited}");
}

fn reader(branch: &str, total: usize) -> String {
    let checks = |nums: std::ops::Range<usize>| {
        nums.map(|i| format!("    verify(buffer, {i})\n"))
            .collect::<String>()
    };
    format!(
        "def connect_reader(buffer):\n{}{branch}{}    return buffer\n",
        checks(0..24),
        checks(24..total)
    )
}

#[test]
fn open_only_a_missing_decision_and_respect_compaction() {
    let q = "What does connect_reader do with buffer?";
    let retry = "    if should_retry():\n        transport.set_retry_limit(3)\n    transport.register(restore_state)\n";
    let small = reader(retry, 43);
    let page = search(&[("reader.py", &small)], q, &[]);
    assert!(page.contains("set_retry_limit(3)"), "{page}");
    let large = reader(retry, 100);
    let page = search(&[("reader.py", &large)], q, &[]);
    assert!(!page.contains("verify(buffer, 37)"), "{page}");
    let visible = reader(
        "    if buffer.is_closed():\n        raise IOError(\"closed channel\")\n",
        43,
    );
    let page = search(&[("reader.py", &visible)], q, &[]);
    assert!(
        page.contains("closed channel") && !page.contains("verify(buffer, 37)"),
        "{page}"
    );
}

#[test]
fn a_literal_omission_marker_cannot_move_source_coordinates() {
    for marker in [
        "... 16 lines omitted ...",
        "... 1 line omitted ...",
        "... 5 docstring lines folded ...",
    ] {
        let code = reader(&format!("    if should_retry():\n        message = \"\"\"BODY\n{marker}\nEND\"\"\"\n        transport.set_retry_limit(3)\n    transport.register(restore_state)\n"),43);
        let page = search(
            &[("reader.py", &code)],
            "What does connect_reader do with buffer?",
            &[],
        );
        let lines: Vec<_> = code.lines().collect();
        let mut checked = 0;
        for line in page.lines() {
            if let Some((n, body)) = line.trim_start().split_once(' ') {
                if let Ok(n) = n.parse::<usize>() {
                    assert_eq!(
                        lines.get(n - 1).map(|s| s.trim()),
                        Some(body.trim()),
                        "{page}"
                    );
                    checked += 1;
                }
            }
        }
        assert!(checked > 0, "{page}");
    }
}
