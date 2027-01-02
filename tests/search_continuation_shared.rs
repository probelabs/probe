use std::{fs, process::Command};

#[test]
fn two_visible_definitions_resume_their_shared_dependency_once() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("planner.go"),
        r#"package planner
type PlanOptions struct { SoftCeiling int }
type BatchPlanner struct { options PlanOptions }
func NewBatchPlanner(options PlanOptions) *BatchPlanner {
    return &BatchPlanner{options: options}
}

func (p *BatchPlanner) admits(size int) bool {
    return size <= p.options.SoftCeiling
}
"#,
    )
    .unwrap();
    let page = || {
        let out = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(root.path())
            .env("HOME", root.path())
            .env("XDG_CACHE_HOME", root.path())
            .env_remove("PROBE_SESSION_ID")
            .env_remove("PROBE_DEBUG")
            .env_remove("DEBUG")
            .args([
                "search",
                "BatchPlanner SoftCeiling",
                ".",
                "--session",
                "shared",
                "--format",
                "outline",
                "--max-results",
                "3",
                "--max-tokens",
                "3700",
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let first = page();
    assert!(
        first.contains("func NewBatchPlanner")
            && first.contains("return size <= p.options.SoftCeiling"),
        "{first}"
    );
    assert!(!first.contains("type BatchPlanner struct"), "{first}");
    let second = page();
    assert_eq!(
        second.matches("type BatchPlanner struct").count(),
        1,
        "{second}"
    );
    assert!(!second.contains("type PlanOptions struct"), "{second}");
}
