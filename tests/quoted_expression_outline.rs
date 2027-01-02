//! Quoted text can be a substring of a line in a much larger function.
use std::{fs, path::Path, process::Command};

fn search(root: &Path, query: &str, cap: &str, format: &str, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root)
        .env("HOME", root)
        .env("XDG_CACHE_HOME", root)
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .args([
            "search",
            query,
            ".",
            "--max-tokens",
            cap,
            "--format",
            format,
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{query} {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn dense(n: usize) -> String {
    let mut body = String::from("void submit(Request req) {\n");
    for i in 0..360 {
        body.push_str(&format!("  req.audit.push(\"intermediate value {i}\");\n"));
        if i == 174 {
            body.push_str(&format!(
                "  req.limits.threshold = resolve({n}, \"pending order\");\n"
            ));
        }
    }
    body.push_str("}\n");
    body
}

#[test]
fn quoted_substrings_can_fit_as_outlines() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("orders.cpp"), dense(3712)).unwrap();
    for q in [
        r#""limits.threshold""#,
        r#""limits.thre""#,
        r#""pending order""#,
        r#""threshold = resolve(""#,
    ] {
        for format in ["outline", "outline-xml"] {
            let out = search(root.path(), q, "1000", format, &[]);
            assert!(out.contains("resolve(3712,"), "{q} {format} {out}");
            assert!(!out.contains("intermediate value 99"), "{out}");
            if format == "outline" {
                let count = out
                    .lines()
                    .find_map(|l| l.strip_prefix("Total tokens returned: "))
                    .unwrap()
                    .parse::<usize>()
                    .unwrap();
                assert!((1..=1000).contains(&count));
            }
        }
    }
}

#[test]
fn compact_retry_preserves_scope_and_session() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("orders.cpp"), dense(3712)).unwrap();
    fs::write(root.path().join("ignored.cpp"), dense(5438)).unwrap();
    let page = |cap| {
        search(
            root.path(),
            r#""limits.threshold""#,
            cap,
            "outline",
            &["--session", "stable", "--ignore", "ignored.cpp"],
        )
    };
    let first = page("3");
    assert!(first.contains("No source fit the token budget"), "{first}");
    let second = page("1000");
    assert!(
        second.contains("resolve(3712,") && !second.contains("5438"),
        "{second}"
    );
    let third = page("20000");
    assert!(
        !third.contains("resolve(3712,") && !third.contains("5438"),
        "{third}"
    );
}

#[test]
fn quoted_expression_respects_raw_limits_and_operators() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("orders.cpp"), dense(3712)).unwrap();
    let q = r#""limits.threshold""#;
    for format in ["json", "plain", "xml"] {
        let out = search(root.path(), q, "1000", format, &[]);
        assert!(!out.contains("resolve(3712,"), "{format} {out}");
    }
    for args in [
        &["--max-results", "0"][..],
        &["--max-bytes", "40"],
        &["--exact"],
        &["--reranker", "lexical"],
    ] {
        let out = search(root.path(), q, "1000", "outline", args);
        assert!(!out.contains("resolve(3712,"), "{args:?} {out}");
    }
    for query in [
        r#""limits.threshold" AND "no.such.field""#,
        r#""limits.threshold" AND NOT "pending order""#,
    ] {
        let out = search(root.path(), query, "1000", "outline", &[]);
        assert!(!out.contains("resolve(3712,"), "{query} {out}");
    }
}

#[test]
fn two_large_hits_admit_only_advertised_pages() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("alpha.cpp"), dense(3712)).unwrap();
    fs::write(root.path().join("beta.cpp"), dense(4793)).unwrap();
    let next = || {
        search(
            root.path(),
            r#""limits.threshold""#,
            "1000",
            "outline",
            &["--session", "parts", "--max-results", "1"],
        )
    };
    let a = next();
    let b = next();
    let c = next();
    for marker in ["resolve(3712,", "resolve(4793,"] {
        assert!(a.contains(marker) ^ b.contains(marker), "{a}\n{b}");
        assert!(!c.contains(marker), "{c}");
    }
    assert!(
        a.contains("Remaining files not shown") && a.contains("1 terms, 1 blocks"),
        "{a}"
    );
}
