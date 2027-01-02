//! A partial body can leave disjoint gaps, including a single source line.
use serde_json::{json, Value};
use std::{fs, path::Path, process::Command};

fn cli(root: &Path, args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root)
        .env("HOME", root)
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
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

#[test]
fn one_optional_read_recovers_both_gaps_around_a_visible_branch() {
    let dir = tempfile::tempdir().unwrap();
    let mut source = String::from("def rebuild_queue(payload, fallback):\n");
    for i in 0..90 {
        source.push_str(&format!("    result{i} = {i}\n"));
        if i == 1 {
            source.push_str(
                "    if not payload:\n        retry(payload)\n        flush(payload)\n        return fallback\n",
            );
        }
    }
    source.push_str("    return result89\n");
    fs::write(dir.path().join("task & queue.py"), &source).unwrap();

    let search = |session: &str, format: &str| {
        cli(
            dir.path(),
            &[
                "search",
                "rebuild_queue payload fallback",
                ".",
                "--session",
                session,
                "--format",
                format,
            ],
        )
    };
    let targets = r#""task & queue.py:3-3" "task & queue.py:8-94""#;
    for session in ["first", "second"] {
        let page = search(session, "outline");
        let rows: Vec<_> = page.lines().filter(|s| s.starts_with("- ")).collect();
        assert_eq!(
            rows,
            [format!(
                "- {targets}  rebuild_queue · 88 lines · partial body"
            )],
            "{page}"
        );
        for line in source.lines().skip(3).take(4) {
            assert!(page.contains(line), "{page}");
        }
    }

    let xml = search("third", "outline-xml");
    let doc = roxmltree::Document::parse(&xml).unwrap();
    let mut options = doc
        .descendants()
        .filter(|node| node.has_tag_name("read_option"));
    let option = options.next().unwrap();
    assert!(options.next().is_none(), "{xml}");
    assert_eq!(option.attribute("exact_lines"), Some("true"));
    let batch = option.attribute("target").unwrap();
    assert_eq!(batch, targets);

    // Decode the two quoted paths without splitting on spaces in the filename.
    let paths = serde_json::Deserializer::from_str(batch)
        .into_iter::<String>()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let mut args = vec!["extract", "--exact-lines", "--format", "json", "--"];
    args.extend(paths.iter().map(String::as_str));
    let result: Value = serde_json::from_str(&cli(dir.path(), &args)).unwrap();
    let blocks = result["results"].as_array().unwrap();
    assert_eq!(blocks.len(), 2);
    let lines: Vec<_> = source.lines().collect();
    for (block, (lo, hi)) in blocks.iter().zip([(3, 3), (8, 94)]) {
        assert_eq!(block["lines"], json!([lo, hi]));
        assert_eq!(block["code"], lines[lo - 1..hi].join("\n"));
    }
}
