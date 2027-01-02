//! Extraction issues belong to individual requests, even after their results merge.
use serde_json::{json, Value};
use std::{fs, process::Command};
use tempfile::TempDir;

fn fixture() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("jobs.py"),
        "class Local:
    def run(self):
        return 1

class Remote:
    def run(self):
        return 2

def start():
    return 'mentioned'
",
    )
    .unwrap();
    fs::write(dir.path().join("notes.txt"), "first\nlast\n").unwrap();
    dir
}

fn extract(dir: &TempDir, format: &str, args: &[&str], require_start: bool) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_probe"));
    cmd.current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("DEBUG")
        .env_remove("PROBE_DEBUG")
        .env_remove("PROBE_EXTRACT_REQUIRE_START")
        .args(["extract", "--format", format])
        .args(args);
    if require_start {
        cmd.env("PROBE_EXTRACT_REQUIRE_START", "1");
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{args:?} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn page(dir: &TempDir, args: &[&str]) -> Value {
    serde_json::from_str(&extract(dir, "json", args, false)).unwrap()
}

#[test]
fn missing_symbol_is_reported_alongside_a_match_in_the_same_file() {
    let dir = fixture();
    let args = ["--dry-run", "jobs.py#start", "jobs.py#absent"];
    for targets in [&args[..], &args[1..]] {
        let out = page(&dir, targets);
        assert_eq!(out["summary"]["count"], 1);
        assert_eq!(out["results"][0]["symbol_signature"], "start");
        let issues = out["target_issues"].as_array().unwrap();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0]["file"], "jobs.py");
        assert_eq!(issues[0]["symbol"], "absent");
        assert_eq!(issues[0]["kind"], "no_match");
    }
}

#[test]
fn fallback_results_identify_text_and_unsupported_languages_separately() {
    let dir = fixture();
    let out = page(&dir, &["jobs.py#mentioned", "notes.txt#missing"]);
    assert_eq!(out["results"][0]["code"], "    return 'mentioned'");
    assert_eq!(out["results"][1]["lines"], json!([1, 2]));
    let issues = out["target_issues"].as_array().unwrap();
    assert_eq!(issues.len(), 2);
    assert_eq!(issues[0]["symbol"], "mentioned");
    assert_eq!(issues[0]["kind"], "text_only");
    assert_eq!(issues[1]["file"], "notes.txt");
    assert_eq!(issues[1]["symbol"], "missing");
    assert_eq!(issues[1]["kind"], "whole_file");
}

#[test]
fn duplicate_and_nested_matches_are_clean_in_a_mixed_syntax_batch() {
    let dir = fixture();
    let out = page(
        &dir,
        &[
            "jobs.py:9",
            "jobs.py#Local.run",
            "jobs.py#Local",
            "jobs.py#Local.run",
        ],
    );
    assert_eq!(out["summary"]["count"], 2);
    assert_eq!(out["results"][0]["lines"], json!([9, 10]));
    assert_eq!(out["results"][1]["symbol_signature"], "Local");
    assert!(out.get("target_issues").is_none(), "{out}");
}

#[test]
fn bare_method_stays_ambiguous_when_an_owner_absorbs_one_match() {
    let dir = fixture();
    let out = page(&dir, &["jobs.py#Local", "jobs.py#run"]);
    assert_eq!(out["summary"]["count"], 2);
    assert_eq!(out["results"][0]["symbol_signature"], "Local");
    assert_eq!(out["results"][1]["symbol_signature"], "Remote.run");
    let issues = out["target_issues"].as_array().unwrap();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0]["symbol"], "run");
    assert_eq!(issues[0]["kind"], "multiple_definitions");
}

#[test]
fn read_error_preserves_the_bad_path_and_the_other_result() {
    let dir = fixture();
    let out = page(&dir, &["gone.py#start", "jobs.py#start"]);
    assert_eq!(out["summary"]["count"], 1);
    assert_eq!(out["results"][0]["file"], "jobs.py");
    let issues = out["target_issues"].as_array().unwrap();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0]["file"], "gone.py");
    assert_eq!(issues[0]["symbol"], "start");
    assert_eq!(issues[0]["kind"], "read_error");
}

#[test]
fn past_eof_starts_clamp_by_default_and_only_skip_stale_targets_when_required() {
    let dir = fixture();
    let args = ["notes.txt:8", "jobs.py#start", "notes.txt:10-12"];
    for (require_start, kind) in [(false, "clamped"), (true, "outside_file")] {
        let out: Value =
            serde_json::from_str(&extract(&dir, "json", &args, require_start)).unwrap();
        let issues = out["target_issues"].as_array().unwrap();
        assert_eq!(issues.len(), 2);
        for issue in issues {
            assert_eq!(issue["file"], "notes.txt");
            assert_eq!(issue["kind"], kind);
        }
        assert_eq!(issues[0]["start"], 8);
        assert!(issues[0].get("end").is_none());
        assert_eq!(issues[1]["start"], 10);
        assert_eq!(issues[1]["end"], 12);
        let rows = out["results"].as_array().unwrap();
        if require_start {
            assert_eq!(rows.len(), 1);
        } else {
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0]["lines"], json!([2, 2]));
            assert_eq!(rows[0]["code"], "last");
        }
        assert_eq!(rows.last().unwrap()["symbol_signature"], "start");
    }
}

#[test]
fn requiring_a_start_still_allows_the_end_to_extend_past_eof() {
    let dir = fixture();
    let args = ["jobs.py#Local", "jobs.py:9-20"];
    let out: Value = serde_json::from_str(&extract(&dir, "json", &args, true)).unwrap();
    assert_eq!(out["summary"]["count"], 2);
    assert_eq!(out["results"][1]["lines"], json!([9, 10]));
    let issues = out["target_issues"].as_array().unwrap();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0]["kind"], "clamped");
    assert_eq!(issues[0]["start"], 9);
    assert_eq!(issues[0]["end"], 20);
}

#[test]
fn human_formats_mark_only_problematic_request_rows() {
    let dir = fixture();
    let args = ["jobs.py#start", "jobs.py#absent", "notes.txt:8-9"];
    for format in ["plain", "color", "markdown"] {
        let out = extract(&dir, format, &args, false);
        let mut rows = out
            .lines()
            .map(str::trim)
            .filter(|s| s.starts_with("jobs.py (") || s.starts_with("notes.txt ("));
        assert_eq!(rows.next(), Some("jobs.py (symbol: start)"), "{out}");
        for prefix in [
            "jobs.py (symbol: absent) [No match",
            "notes.txt (lines 8-9) [Location adjusted",
        ] {
            let row = rows.next().unwrap();
            assert!(row.starts_with(prefix) && row.ends_with(']'), "{out}");
        }
    }
}

#[test]
fn xml_reports_failed_selectors_separately_from_results() {
    let dir = fixture();
    let args = ["jobs.py#start", "jobs.py#a&b", "notes.txt:8-9"];
    let xml = extract(&dir, "xml", &args, true);
    let doc = roxmltree::Document::parse(&xml).unwrap();
    let issues: Vec<_> = doc
        .descendants()
        .filter(|n| n.has_tag_name("target_issue"))
        .collect();
    assert_eq!(issues.len(), 2, "{xml}");
    let field = |i: usize, name: &str| {
        issues[i]
            .children()
            .find(|n| n.has_tag_name(name))
            .unwrap()
            .text()
            .unwrap()
    };
    assert_eq!(field(0, "kind"), "no_match");
    assert_eq!(field(1, "kind"), "outside_file");
    assert_eq!(field(0, "file"), "jobs.py");
    assert_eq!(field(0, "symbol"), "a&b");
    assert_eq!(field(1, "file"), "notes.txt");
    assert_eq!(field(1, "start"), "8");
    assert_eq!(field(1, "end"), "9");
    for i in 0..2 {
        assert!(!field(i, "message").trim().is_empty());
    }
}

#[test]
fn identical_same_line_declarations_never_look_like_one_edit_target() {
    let dir = fixture();
    fs::write(
        dir.path().join("api.ts"),
        "interface API { run(x:number):number; run(x:number):number; }\n",
    )
    .unwrap();
    let repeated = page(&dir, &["api.ts#API.run", "jobs.py#start", "api.ts#API.run"]);
    assert_eq!(repeated["summary"]["count"], 3);
    let out = page(&dir, &["api.ts#API.run"]);
    assert_eq!(out["summary"]["count"], 2);
    assert_eq!(out["target_issues"][0]["kind"], "multiple_definitions");
}

#[test]
fn generic_impl_selectors_preserve_specializations_and_reject_type_arguments() {
    let dir = fixture();
    fs::write(
        dir.path().join("stack.rs"),
        r#"
struct Stack<T>(T);
struct Frame;
impl Stack<Frame> { fn size(&self) -> u32 { 10 } }
impl Stack<String> { fn size(&self) -> u32 { 20 } }
impl<T> Stack<T> { fn into_inner(self) -> T { self.0 } }
"#,
    )
    .unwrap();
    let out = page(&dir, &["stack.rs#Stack.size"]);
    assert_eq!(out["summary"]["count"], 2, "{out}");
    assert_eq!(out["target_issues"][0]["kind"], "multiple_definitions");
    assert_eq!(out["results"][0]["symbol_signature"], "Stack<Frame>.size");
    assert_eq!(out["results"][1]["symbol_signature"], "Stack<String>.size");
    let single = page(&dir, &["stack.rs#Stack.into_inner"]);
    assert_eq!(
        single["results"][0]["symbol_signature"],
        "Stack<T>.into_inner"
    );
    let explicit = page(&dir, &["stack.rs#Stack<Frame>.size"]);
    assert_eq!(explicit["summary"]["count"], 1);
    assert_eq!(
        explicit["results"][0]["symbol_signature"],
        "Stack<Frame>.size"
    );
    let wrong = page(&dir, &["stack.rs#Frame.size"]);
    assert!(wrong["results"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["symbol_signature"].is_null()));
}
