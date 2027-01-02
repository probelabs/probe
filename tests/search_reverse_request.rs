//! The scoring leaders describe aggregation, but the requested entry's
//! postprocessing is also needed. Other top-level aggregators compete.
use std::{fs, process::Command};

const SESSION: &str = "package reports

type Session struct {
    data []int
}

func (s *Session) Export() int {
    sink := Collector{}
    n := sink.CalculateTotal(s.data)
    return n + 917
}
";

fn search(session: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("session.go"), session).unwrap();
    let mut math = String::from(
        "package reports

type Collector struct {}

func (c *Collector) CalculateTotal(values []int) int {
    total := 0
    for _, value := range values {
        if value < 0 {
            continue
        }
        total += value
    }
    return total
}
",
    );
    for name in [
        "PositiveTotal",
        "NegativeTotal",
        "TotalValues",
        "PositiveValues",
    ] {
        math.push_str(&format!(
            "func Calculate{name}(values []int) int {{
    var c Collector
    return c.CalculateTotal(values)
}}

"
        ));
    }
    fs::write(dir.path().join("math.go"), math).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("XDG_CACHE_HOME")
        .env_remove("PROBE_SESSION_ID")
        .args([
            "search",
            "When the collector calculates a total over several values how are negative values handled in Export?",
            ".",
            "--format",
            "outline",
            "--session",
            "probe-reverse",
            "--max-tokens",
            "2500",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let reply = String::from_utf8(output.stdout).unwrap();
    assert!(reply.contains("total += value"), "{reply}");
    reply
}

#[test]
fn requested_caller_includes_the_operation_after_a_bound_call() {
    let reply = search(SESSION);
    assert!(
        reply.contains("n := sink.CalculateTotal(s.data)"),
        "{reply}"
    );
    assert!(reply.contains("return n + 917"), "{reply}");
}

#[test]
fn similarly_named_methods_and_inactive_mentions_do_not_choose_a_caller() {
    let other_receiver = SESSION.replace("Collector{}", "Storage{}").replace(
        "type Session",
        "type Storage struct{}\nfunc (s *Storage) CalculateTotal(values []int) int { return 0 }\ntype Session",
    );
    let comment = SESSION
        .replace("sink := Collector{}", "// sink := Collector{}")
        .replace(
            "n := sink.CalculateTotal(s.data)",
            "n := 3 // sink.CalculateTotal(s.data)",
        );
    let closure = SESSION.replace(
        "n := sink.CalculateTotal(s.data)",
        "n := 0\n    _ = func() { n = sink.CalculateTotal(s.data) }",
    );
    let duplicate = format!(
        "{SESSION}\ntype Request struct{{}}\nfunc (r *Request) Export() int {{ return 25 }}\n"
    );
    for session in [other_receiver, comment, closure, duplicate] {
        let reply = search(&session);
        assert!(!reply.contains("return n + 917"), "{reply}");
    }
}
