//! Check the rendered CLI page rather than search-result membership alone.
use std::{fs, path::Path, process::Command};

fn page(dir: &Path, query: &str, session: &str, extra: &[&str]) -> String {
    let home = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir)
        .env("NO_COLOR", "1")
        .env("HOME", home.path())
        .env_remove("PROBE_SESSION_ID")
        .args([
            "search",
            query,
            ".",
            "--format",
            "outline",
            "--session",
            session,
            "--max-results",
            "20",
            "--max-tokens",
            "20000",
        ])
        .args(extra)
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
fn explicit_module_pair_survives_an_incidental_third_stem() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    fs::create_dir(&src).unwrap();
    fs::write(
        src.join("bronze.rs"),
        r#"/// Bronze archive retention policy. Calculate the release day when an archive
/// is cleared for removal. A legal hold can postpone the scheduled day.
pub fn release_day(created: u32, hold: Option<u32>) -> u32 {
    let limit = horizon(created);
    hold.map_or(limit, |end| limit.max(end))
}

fn horizon(start: u32) -> u32 {
    start.saturating_add(30)
}
"#,
    )
    .unwrap();
    fs::write(
        src.join("silver.rs"),
        r#"pub fn release_day(created: u32, hold: Option<u32>) -> u32 {
    let limit = horizon(created);
    let mut scheduled = limit;
    if let Some(end) = hold {
        if end > limit {
            scheduled = end;
        }
    }
    if scheduled == u32::MAX {
        return scheduled;
    }
    scheduled + 1
}

fn horizon(start: u32) -> u32 {
    let mut days = 90;
    if start < 365 {
        days += 30;
    }
    start.saturating_add(days)
}

pub fn expired(created: u32, hold: Option<u32>, today: u32) -> bool {
    release_day(created, hold) <= today
}
"#,
    )
    .unwrap();
    let mut modules = "pub mod bronze;\npub mod silver;\n".to_owned();
    for (i, name) in [
        "trial",
        "priority",
        "air",
        "surface",
        "overnight",
        "frequent",
        "registered",
        "insured",
        "scheduled",
        "suspended",
        "promotion",
        "credit",
        "express",
    ]
    .iter()
    .enumerate()
    {
        modules.push_str(&format!("pub mod {name};\n"));
        fs::write(
            src.join(format!("{name}.rs")),
            format!(
                "/// The {name} archive retention policy sets a hard release day.
pub fn release_day(created: u32, hold: Option<u32>) -> u32 {{
    if let Some(end) = hold {{
        return end.max(horizon(created));
    }}
    horizon(created)
}}

fn horizon(start: u32) -> u32 {{
    start.saturating_add({i})
}}
"
            ),
        )
        .unwrap();
    }
    fs::write(src.join("lib.rs"), modules).unwrap();
    let pair = page(
        tmp.path(),
        "How do bronze and silver archive retention policies calculate the release day if a legal hold ends later than the scheduled day? What changes without a hold?",
        "both",
        &[],
    );
    for text in [
        "start.saturating_add(30)",
        "scheduled + 1",
        "let mut days = 90;",
    ] {
        assert!(pair.contains(text), "{pair}");
    }
    let one = page(
        tmp.path(),
        "How does the bronze archive retention policy calculate the release day if a legal hold ends later than the scheduled day? What changes without a hold?",
        "one",
        &[],
    );
    assert!(!one.contains("scheduled + 1"), "{one}");
}

#[test]
fn compare_sibling_directories_without_confusing_identical_file_names() {
    let dir = tempfile::tempdir().unwrap();
    let schedule = |module: &str, code: &str| {
        let root = dir.path().join(module);
        fs::create_dir(&root).unwrap();
        fs::write(
            root.join("schedule.go"),
            format!("package {module}\n\n{code}"),
        )
        .unwrap();
    };
    schedule(
        "ocean",
        r#"// EstimateArrival estimates arrival for ocean freight. We reserve a day for inspection.
func EstimateArrival(departure, hours int) int {
    days := transit(hours)
    return departure + days + 1
}

func transit(hours int) int {
    return (hours + 23) / 24
}
"#,
    );
    schedule(
        "inland",
        r#"func EstimateArrival(departure, hours int) int {
    if hours < 0 {
        return -1
    }
    days := transit(hours)
    if days > 10 {
        days += 2
    }
    if departure < 0 {
        departure = 0
    }
    return departure + days
}

func transit(hours int) int {
    if hours == 0 {
        return 1
    }
    return 2 * ((hours + 47) / 48)
}
"#,
    );
    for (index, name) in [
        "priority",
        "air",
        "surface",
        "overnight",
        "frequent",
        "registered",
        "insured",
        "scheduled",
        "suspended",
        "promotion",
        "credit",
        "express",
    ]
    .iter()
    .enumerate()
    {
        schedule(
            name,
            &format!(
                "// EstimateArrival computes arrival for {name} freight services.
func EstimateArrival(departure, hours int) int {{
    if hours < 0 {{
        return -1
    }}
    return departure + transit(hours) + {index}
}}

func transit(hours int) int {{
    return (hours + {}) / {}
}}
",
                index + 11,
                index + 12
            ),
        );
    }
    let pair = page(
        dir.path(),
        "How do ocean and inland freight services estimate arrival for a journey lasting fifty hours? Which includes a day for inspection and how are incomplete days counted?",
        "both",
        &[],
    );
    for text in [
        "return departure + days + 1",
        "days += 2",
        "return 2 * ((hours + 47) / 48)",
    ] {
        assert!(pair.contains(text), "{pair}");
    }
    let single = page(
        dir.path(),
        "How does ocean freight estimate arrival for a journey lasting fifty hours? Does that include a day for inspection and how are incomplete days counted?",
        "one",
        &[],
    );
    assert!(!single.contains("days += 2"), "{single}");
}
