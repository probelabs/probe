//! Exercise the CLI renderer and its session cache together. Short exact
//! names can share a file with a long tail of stemmed partial matches.
use std::{fs, path::Path, process::Command};
use tempfile::TempDir;

fn workspace() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("api.js"),
        "function flushChunk(stream) {
  const count = stream.pendingBytes
  stream.append(count)
  stream.reset()
  return count
}
",
    )
    .unwrap();
    let mut body = String::from("const append = createStore()\n");
    for i in 0..140 {
        body.push_str(&format!(
            "const entry{i} = queue.pendingBytesForAdmin({i})\n"
        ));
    }
    body.push_str("append.reset()\n");
    fs::write(dir.path().join("entry.js"), body).unwrap();
    dir
}

fn page(root: &Path, opts: &[&str]) -> String {
    let result = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root)
        .env("HOME", root)
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args([
            "search",
            "flushChunk pendingBytes append reset",
            ".",
            "--session",
            "replay",
        ])
        .args(opts)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn compact_second_page_keeps_deferred_matches_reachable() {
    for opts in [&[][..], &["--format", "outline-xml"][..]] {
        let dir = workspace();
        let next = || page(dir.path(), opts);
        let first = next();
        assert!(first.contains("function flushChunk(stream)"), "{first}");
        assert!(!first.contains("entry70 ="), "{first}");
        let focused = next();
        assert!(focused.contains("append.reset()"), "{focused}");
        assert!(!focused.contains("entry70 ="), "{focused}");
        let notice = if opts.is_empty() {
            "Repeat the same query"
        } else {
            "<focused>true</focused>"
        };
        assert!(focused.contains(notice), "{focused}");

        let rest = next();
        assert!(rest.contains("entry70 ="), "{rest}");
        for n in 0..140 {
            let row = format!("const entry{n} = queue.pendingBytesForAdmin({n})");
            assert!(focused.contains(&row) || rest.contains(&row), "lost {row}");
        }
        assert!(!next().contains("pendingBytesForAdmin"));
    }
}

#[test]
fn second_definition_does_not_arm_another_focused_page() {
    // A second matching term promotes the helper into the first outline.
    // Exercise both placements and verify that paging never repeats it.
    for (field, promoted) in [("count", false), ("pendingBytes", true)] {
        let dir = workspace();
        fs::write(
            dir.path().join("extra.js"),
            format!("function append(data) {{\n  return data.{field}\n}}\n"),
        )
        .unwrap();
        let next = || page(dir.path(), &[]);
        let first = next();
        let second = next();
        let helper = "function append(data) {";
        assert!(first.contains("function flushChunk(stream)"));
        assert_eq!(first.contains(helper), promoted, "{first}");
        assert_eq!(second.contains(helper), !promoted, "{second}");
        let third = next();
        assert!(third.contains("entry70 ="), "{third}");
        assert!(!third.contains("Focused on exact names"));
        assert!(!third.contains(helper), "{third}");
    }
}

#[test]
fn explicit_budget_keeps_the_full_lexical_page_when_it_fits() {
    let dir = workspace();
    let next = || page(dir.path(), &["--max-tokens", "5000"]);
    assert!(next().contains("function flushChunk(stream)"));
    let second = next();
    assert!(second.contains("entry70 ="), "{second}");
    assert!(!second.contains("Focused on exact names"));
}
