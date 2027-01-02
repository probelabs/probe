//! Keep useful ranked results when another operand occurs only in a very
//! large block. The added source must obey the same cursor and output limits.
use std::{path::Path, process::Command};

fn search(root: &Path, q: &str, cap: &str, format: &str, extra: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root)
        .env("HOME", root)
        .env("XDG_CACHE_HOME", root)
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .args(["search", q, ".", "--max-tokens", cap, "-o", format])
        .args(extra)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn fixture(first: &str, next: &str) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("a.js"),
        format!("function smallRoute(){{ return {first}(); }}\n"),
    )
    .unwrap();
    let mut body = String::from("function run(){\n");
    for i in 0..1600 {
        body.push_str(&format!("  const k{i} = fixedValue({i});\n"));
    }
    body.push_str(&format!(
        "  const picked = {next}();\n  return picked;\n}}\n"
    ));
    std::fs::write(tmp.path().join("b.js"), body).unwrap();
    tmp
}

#[test]
fn populated_page_supplies_the_other_operand_and_commits_both() {
    let dir = fixture("pilotHandler", "anchorOrder");
    for (i, q) in [
        r#""pilotHandler" OR "anchorOrder""#,
        "pilotHandler OR anchorOrder",
        r#"pilotHandler OR "anchorOrder""#,
        r#""pilotHandler" OR anchorOrder"#,
    ]
    .iter()
    .enumerate()
    {
        for (j, fmt) in ["outline", "outline-xml"].iter().enumerate() {
            let id = format!("pair{i}-{j}");
            let page = |cap| search(dir.path(), q, cap, fmt, &["--session", &id]);
            let first = page("5000");
            let original = first.find("return pilotHandler();").unwrap();
            let added = first.find("const picked = anchorOrder();").unwrap();
            assert!(original < added);
            assert!(!first.contains("fixedValue(400)"));
            assert!(
                !first.contains("Skipped files") && !first.contains("<skipped_files"),
                "{first}"
            );
            assert!(first.lines().count() < 60, "{first}");
            if j == 1 {
                assert_eq!(first.matches("<file path=").count(), 2);
                assert!(first.contains("<max_tokens>5000</max_tokens>"));
                assert_eq!(first.matches("<limits>").count(), 1);
            }
            let second = page("20000");
            assert!(
                !second.contains("anchorOrder();") && !second.contains("pilotHandler();"),
                "{second}"
            );
            if j == 0 {
                assert!(second.contains("All results retrieved"), "{second}");
            }
        }
    }
}

#[test]
fn a_split_word_cannot_hide_the_requested_identifier() {
    let dir = fixture("autoDispatchAvailable", "autoDispatch");
    for q in ["autoDispatch", r#""autoDispatch""#] {
        let first = search(dir.path(), q, "5000", "outline", &[]);
        assert!(first.contains("autoDispatchAvailable();"));
        assert!(first.contains("const picked = autoDispatch();"), "{first}");
    }
}

#[test]
fn filters_raw_output_and_explicit_controls_remain_in_force() {
    let dir = fixture("pilotHandler", "anchorOrder");
    let q = "pilotHandler OR anchorOrder";
    for extra in [
        &["--max-results", "1"][..],
        &["--max-bytes", "200"],
        &["--no-merge"],
        &["--reranker", "lexical"],
        &["--dry-run"],
    ] {
        let reply = search(dir.path(), q, "5000", "outline", extra);
        assert!(!reply.contains("picked ="), "{extra:?}: {reply}");
    }
    for raw in ["json", "xml"] {
        assert!(!search(dir.path(), q, "5000", raw, &[]).contains("picked ="));
    }
    assert!(!search(
        dir.path(),
        "pilotHandler NOT anchorOrder",
        "5000",
        "outline",
        &[]
    )
    .contains("picked ="));
    assert!(!search(
        dir.path(),
        "pilotHandler AND anchorOrder",
        "5000",
        "outline",
        &[]
    )
    .contains("picked ="));
    assert!(!search(dir.path(), q, "511", "outline", &[]).contains("picked ="));
}
