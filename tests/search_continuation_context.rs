//! Folding repeated context must preserve the owner and every distinct hit.
use std::{collections::HashSet, fs, path::Path, process::Command};

fn project(signature: &str, files: &[&str]) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("src");
    fs::create_dir(&src).unwrap();
    let mut code = format!("{signature}\n");
    // Separate each call enough to give it an independent outline block.
    for i in 0..3 {
        code.push_str(&"    scan_queue()\n".repeat(6));
        code.push_str(&format!("    routeParcel({i})\n"));
    }
    if signature.ends_with('{') {
        code.push_str("}\n");
    }
    for file in files {
        fs::write(src.join(file), &code).unwrap();
    }
    root
}

fn parameters(sep: &str) -> String {
    (0..24)
        .map(|i| format!("shipment_zone_{i:02}"))
        .collect::<Vec<_>>()
        .join(sep)
}

fn page(root: &Path, no_fold: bool) -> (String, usize) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_probe"));
    cmd.current_dir(root.join("src"))
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("PROBE_CACHE_DIR", root.join("cache"))
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_SEARCH_NO_FOLD")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", "routeParcel", ".", "--format", "outline"])
        .args(["--max-tokens", "5000", "--max-results", "1"])
        .args(["--session", "continuation-context"]);
    if no_fold {
        cmd.env("PROBE_SEARCH_NO_FOLD", "1");
    }
    let output = cmd.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(text.matches("routeParcel(").count(), 1, "{text}");
    let hit = (0..3)
        .find(|i| text.contains(&format!("routeParcel({i})")))
        .unwrap_or_else(|| panic!("{text}"));
    (text, hit)
}

#[test]
fn short_scope_stays_on_every_page() {
    let signature = "function sendShipment(batch) {";
    let root = project(signature, &["north.js"]);
    let mut seen = HashSet::new();
    for _ in 0..3 {
        let (text, hit) = page(root.path(), false);
        // A trailing scope comment on the closing brace isn't the declaration.
        assert!(
            text.lines().any(|line| {
                line.trim_start()
                    .strip_prefix('1')
                    .is_some_and(|s| s.trim() == signature)
            }),
            "{text}"
        );
        assert!(seen.insert(hit), "{text}");
    }
}

#[test]
fn identical_multiline_headers_in_other_files_are_new_context() {
    let signature = format!("def sendShipment(\n    {}\n):", parameters(",\n    "));
    let files = ["north.py", "south.py"];
    let root = project(&signature, &files);
    let mut visited = HashSet::new();
    let mut seen = HashSet::new();
    for _ in 0..6 {
        let (text, hit) = page(root.path(), false);
        let file = text
            .lines()
            .find_map(|line| line.strip_prefix("File: "))
            .unwrap();
        let file = files
            .into_iter()
            .find(|name| Path::new(file).ends_with(*name))
            .unwrap();
        if visited.insert(file) {
            assert!(text.contains("shipment_zone_11"), "{text}");
        } else {
            assert!(!text.contains("shipment_zone_11"), "{text}");
            assert!(text.contains("repeated context"), "{text}");
        }
        assert!(text.contains("def sendShipment("), "{text}");
        assert!(text.lines().any(|line| line.ends_with("):")), "{text}");
        assert!(seen.insert((file, hit)), "{text}");
    }
}

#[test]
fn unrecorded_then_edited_signature_is_never_folded() {
    let signature = format!(
        "function sendShipment(\n    {}\n) {{",
        parameters(",\n    ")
    );
    let root = project(&signature, &["north.js"]);
    // An SDK request can consume a block without recording its visible rows.
    let (_, first) = page(root.path(), true);
    let (text, second) = page(root.path(), false);
    assert_ne!(first, second);
    assert!(text.contains("shipment_zone_11"), "{text}");

    // Keep byte length and every line number unchanged.
    let file = root.path().join("src/north.js");
    let source = fs::read_to_string(&file).unwrap();
    fs::write(file, source.replace("shipment_zone_11", "shipment_zone_A1")).unwrap();
    let (text, after_edit) = page(root.path(), false);
    assert_eq!(first, after_edit, "{text}");
    assert!(text.contains("shipment_zone_A1"), "{text}");
    assert!(!text.contains("shipment_zone_11"), "{text}");
}
