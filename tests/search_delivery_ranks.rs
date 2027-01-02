//! Side-band rank hints never enter the text.
use std::{fs, process::Command};

#[test]
fn sdk_rank_hints_are_opt_in_and_do_not_change_stdout() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let source: String = (1..=10)
        .map(|i| format!("def run{i}():\n    return 'classic marker pattern'\n\n\n\n\n\n"))
        .collect();
    fs::write(root.join("sample.py"), &source).unwrap();
    let search = |on: bool, format: &str| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_probe"));
        cmd.args([
            "search",
            "classic marker pattern",
            ".",
            "--max-tokens",
            "20000",
            "--format",
            format,
        ])
        .current_dir(&root)
        .env("HOME", &root)
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_SEARCH_RANKS");
        if on {
            cmd.env("PROBE_SEARCH_RANKS", "1");
        }
        let output = cmd.output().unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        let err = String::from_utf8(output.stderr).unwrap();
        let ranks: Vec<serde_json::Value> = err
            .lines()
            .filter_map(|s| s.strip_prefix("PROBE_SEARCH_RANKS "))
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        (output.stdout, ranks)
    };
    let (without, absent) = search(false, "outline");
    let (with, present) = search(true, "outline");
    assert!(absent.is_empty());
    assert_eq!(without, with);
    assert_eq!(present.len(), 1);
    assert_eq!(present[0][0], root.join("sample.py").to_str().unwrap());
    let spans = present[0][1].as_array().unwrap();
    assert_eq!(spans.len(), 2);
    assert_ne!(spans[0], spans[1]);
    for span in spans {
        let n = span[0].as_u64().unwrap() as usize;
        assert!(
            n > 0
                && source
                    .lines()
                    .nth(n - 1)
                    .unwrap()
                    .contains("classic marker pattern")
        );
    }
    assert!(search(true, "outline-xml").1.is_empty());
}
