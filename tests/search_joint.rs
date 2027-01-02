//! A requested operation and the decision it invokes can share a first page.
use std::{fs, process::Command};

fn outline(file: &str, source: &str, query: &str, extra: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(file), source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args([
            "search",
            query,
            ".",
            "--session",
            "first",
            "--format",
            "outline",
        ])
        .args(extra)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

const JOBS: &str = r#"package jobs

import "sort"

type Job struct { Deadline, Weight int }
type queue []Job

func SortJobs(jobs []Job) {
    sort.Sort(queue(jobs))
}

func (q queue) Len() int { return len(q) }
func (q queue) Swap(i, j int) { q[i], q[j] = q[j], q[i] }
func (q queue) Less(i, j int) bool {
    return q.isLess(i, j)
}

func (q queue) isLess(i, j int) bool {
    if q[i].Deadline == q[j].Deadline {
        return q[i].Weight > q[j].Weight
    }
    return q[i].Deadline < q[j].Deadline
}
"#;

#[test]
fn requested_comparator_and_tie_breaker_arrive_together() {
    let search = |flags: &[&str]| outline("jobs.go", JOBS, "SortJobs Less jobs", flags);
    let call = "return q.isLess(i, j)";
    let decision = "return q[i].Weight > q[j].Weight";
    let page = search(&[]);
    assert!(page.contains("sort.Sort(queue(jobs))"), "{page}");
    assert_eq!(page.matches(call).count(), 1, "{page}");
    assert_eq!(page.matches(decision).count(), 1, "{page}");
    assert!(!page.contains("queue.Less"), "{page}");

    // The primary and its two types leave one slot after reserving four reads.
    let limited = search(&["--max-results", "8"]);
    assert!(limited.contains("sort.Sort(queue(jobs))"), "{limited}");
    assert!(limited.contains("queue.Less"), "{limited}");
    assert!(
        !limited.contains(call) && !limited.contains(decision),
        "{limited}"
    );
}

const QUOTE: &str = r#"def quote_delivery(weight, depot):
    if weight <= 0:
        return 0
    if depot < 0:
        return -1
    base = quote_rate_raw(depot)
    units = (weight + 9) // 10
    quote_total = units * base
    return quote_total

def quote_rate_raw(zone):
    if zone == 0:
        return 0
    if zone < 10:
        return 110
    if zone < 18:
        return 130
    if zone == 19:
        return 155
    if zone < 26:
        return 170
    if zone < 32:
        return 205
    if zone < 40:
        return 225
    if zone < 50:
        return 260
    return 500
"#;

fn quote(source: &str) -> String {
    outline("fees.py", source, "quote_delivery weight quote_total", &[])
}

#[test]
fn visible_call_promotes_the_rate_decision_without_a_duplicate_read() {
    let page = quote(QUOTE);
    assert!(page.contains("base = quote_rate_raw(depot)"), "{page}");
    assert_eq!(page.matches("return 205").count(), 1, "{page}");
    assert!(!page.contains("  quote_rate_raw ·"), "{page}");
}

#[test]
fn separate_cost_keyword_identifies_a_helper_without_naming_it() {
    let source = QUOTE.replace("quote_rate_raw", "band_cost");
    let page = outline("fees.py", &source, "quote_delivery weight cost", &[]);
    assert!(page.contains("base = band_cost(depot)"), "{page}");
    assert_eq!(page.matches("return 205").count(), 1, "{page}");
    assert!(!page.contains("  band_cost ·"), "{page}");

    // Repeating part of the caller's name supplies no independent evidence.
    let repeated = outline("fees.py", QUOTE, "quote_delivery weight quote", &[]);
    assert!(
        repeated.contains("base = quote_rate_raw(depot)"),
        "{repeated}"
    );
    assert!(!repeated.contains("return 205"), "{repeated}");
}

#[test]
fn a_delivered_helper_must_not_remain_an_exact_follow_up() {
    let (caller, body) = QUOTE.split_once("def quote_rate_raw").unwrap();
    let mut source = caller.replace(
        "base = quote_rate_raw(depot)",
        "base = fee(depot)\n    base -= rebate(depot)\n    base -= discount(depot)",
    );
    let mut helpers = Vec::new();
    for name in ["fee", "rebate", "discount"] {
        let start = source.lines().count() + 1;
        source.push_str(&format!("def {name}{body}"));
        let end = source.lines().count();
        helpers.push((
            format!("def {name}(zone)"),
            format!("fees.py:{start}-{end}"),
        ));
        source.push('\n');
    }
    let page = outline(
        "fees.py",
        &source,
        "quote_delivery fee rebate discount",
        &[],
    );
    assert!(page.contains("base -= discount(depot)"), "{page}");
    for (signature, range) in helpers {
        assert_ne!(page.contains(&signature), page.contains(&range), "{page}");
    }
}

#[test]
fn a_shadowed_or_qualified_call_cannot_promote_the_module_function() {
    let capture = r#"    match tariffs(depot):
        case (quote_rate_raw, _):
            pass
        case _:
            return -1
    base ="#;
    for source in [
        QUOTE.replace("    base =", capture),
        QUOTE.replace("base = quote_rate_raw", "base = service.quote_rate_raw"),
        format!("{QUOTE}\nfrom plugin import *\n"),
    ] {
        let page = quote(&source);
        assert!(page.contains("quote_rate_raw(depot)"), "{page}");
        assert!(!page.contains("def quote_rate_raw("), "{page}");
        assert!(!page.contains("return 205"), "{page}");
    }
}
