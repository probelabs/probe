//! Consecutive support excerpts may revisit the middle of a compacted function.
use std::{fs, process::Command};

#[test]
fn returning_to_an_earlier_support_range_breaks_the_numbered_run() {
    let dir = tempfile::tempdir().unwrap();
    let entry = r#"function Report() {
    this.records = [];
}
Report.prototype.buildReport = require('./build');
Report.buildReport = function (items) {
    return new Report().buildReport(items);
};
module.exports = Report;
"#;
    fs::write(dir.path().join("index.js"), entry).unwrap();

    let mut body = String::from(
        r#"module.exports = function (items) {
    var report = this;
    var count = items.length;
    if (count === 0) {
        return Promise.reject(new Error("Empty"));
    }
    return Promise.resolve(items)
        .then(function (values) {
"#,
    );
    for n in 0..40 {
        body.push_str(&format!("            report.count{n} = count + {n};\n"));
    }
    body.push_str(
        r#"            return values;
        }).then(function commitReport(values) {
            for (const item of values) {
                report.lastInvoiceCode = item.code;
            }
            return report;
        });
};
"#,
    );
    fs::write(dir.path().join("build.js"), &body).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("XDG_CACHE_HOME", dir.path())
        .env("DO_NOT_TRACK", "1")
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args([
            "search",
            "buildReport lastInvoiceCode",
            ".",
            "--session",
            "first",
            "--format",
            "outline",
            "--allow-tests",
            "--max-tokens",
            "20000",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let page = String::from_utf8(output.stdout).unwrap();
    assert!(page.contains("module.exports = function (items)"), "{page}");
    assert!(
        page.contains("report.lastInvoiceCode = item.code;"),
        "{page}"
    );
    assert!(
        page.contains(&format!("{} }};", body.lines().count())),
        "{page}"
    );
    assert!(!page.contains("report.count0 ="), "{page}");

    // The SDK rejects the entire reply for reuse if even one uninterrupted
    // run jumps. Check the invariant without pinning the exact slice length.
    let mut previous = None;
    for line in page.lines() {
        let current = line
            .split_whitespace()
            .next()
            .and_then(|s| s.parse::<usize>().ok());
        if let (Some(a), Some(b)) = (previous, current) {
            assert_eq!(a + 1, b, "unmarked source boundary after {a}\n{page}");
        }
        previous = current;
    }
}
