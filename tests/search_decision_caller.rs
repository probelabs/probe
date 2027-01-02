//! A result guard justifies showing a caller. Its neighbors need their own evidence.
use std::{fs, process::Command};

const THEATRE: &str = r#"function parseTicket(pass) {
  const parts = pass.code.split(":");
  if (parts.length !== 2) {
    return { valid: false };
  }
  return { valid: parts[0] === "show", seat: parts[1] };
}

function checkIn(pass, station) {
  const issued = pass.issueDate();
  if (!issued) {
    return "missing date";
  }
  const ticket = parseTicket(pass);
  if (!ticket.valid) {
    return "invalid code";
  }
  if (pass.revoked) {
    return "cancelled";
  }
  // logs
  station.reserve(ticket.seat);
  return ticket.seat;
}
"#;

fn outline(source: &str) -> String {
    // Keep the caller above the threshold for whole-body completion.
    let source = source.replace("  // logs", &"  station.log();\n".repeat(60));
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("theatre.js"), source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args([
            "search",
            "How does parseTicket handle malformed input?",
            ".",
            "--max-tokens",
            "5000",
            "--format",
            "outline",
            "--session",
            "first",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let page = String::from_utf8(output.stdout).unwrap();
    assert!(page.contains("return { valid: false };"), "{page}");
    assert!(!page.contains("station.log();"), "{page}");
    page
}

fn caller(source: &str) -> String {
    let page = outline(source);
    for line in [
        "function checkIn(pass, station)",
        "const ticket = parseTicket(pass);",
        "return \"invalid code\";",
    ] {
        assert_eq!(page.matches(line).count(), 1, "{line} in {page}");
    }
    page
}

#[test]
fn include_alternatives_for_the_same_input_and_direct_projections() {
    for condition in ["if (!ticket.valid)", "const ok = ticket.valid;\n  if (!ok)"] {
        let page = caller(&THEATRE.replace("if (!ticket.valid)", condition));
        for line in condition.lines().map(str::trim).chain([
            "const issued = pass.issueDate();",
            "if (!issued)",
            "return \"missing date\";",
            "if (pass.revoked)",
            "return \"cancelled\";",
        ]) {
            assert!(page.contains(line), "{line} in {page}");
        }
    }
}

#[test]
fn unrelated_guards_and_matching_property_names_stay_out() {
    for (before, after) in [
        ("station.schedule()", "station.closed"),
        ("station.pass", "station.pass"),
    ] {
        let source = THEATRE
            .replace("pass.issueDate()", before)
            .replace("pass.revoked", after);
        let page = caller(&source);
        for unrelated in [before, after, "missing date", "cancelled"] {
            assert!(!page.contains(unrelated), "{unrelated} in {page}");
        }
    }
}

#[test]
fn include_an_input_guard_without_a_coincidental_prior_binding() {
    let source = THEATRE
        .replace("pass.issueDate()", "station.schedule()")
        .replace("if (!issued)", "if (!pass.issued)");
    let page = caller(&source);
    assert!(page.contains("if (!pass.issued)"), "{page}");
    assert!(!page.contains("station.schedule()"), "{page}");
}

#[test]
fn shadowed_or_rebound_helpers_do_not_supply_caller_evidence() {
    let callback = THEATRE
        .replace(
            "  const issued",
            "  station.authorize((parseTicket) => {\n  const issued",
        )
        .replace("  return ticket.seat;", "  return ticket.seat;\n  });");
    for source in [
        THEATRE.replace("pass, station)", "pass, station, parseTicket)"),
        THEATRE.replace(
            "  const issued",
            "  const { parseTicket } = station;\n  const issued",
        ),
        callback,
        THEATRE.replace(
            "function checkIn",
            "function override(parser) { parseTicket = parser; }\nfunction checkIn",
        ),
        THEATRE.replace("parseTicket(pass);", "station.parseTicket(pass);"),
    ] {
        let page = outline(&source);
        assert!(!page.contains("invalid code"), "{source}\n{page}");
    }
}

#[test]
fn a_different_or_overwritten_result_does_not_justify_the_caller() {
    for source in [
        THEATRE.replace("if (!ticket.valid)", "if (!station.ticket)"),
        THEATRE.replace("const ticket =", "let ticket =").replace(
            "  if (!ticket.valid)",
            "  ticket = station.last;\n  if (!ticket.valid)",
        ),
    ] {
        let page = outline(&source);
        assert!(!page.contains("invalid code"), "{source}\n{page}");
    }
}
