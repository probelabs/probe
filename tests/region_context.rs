//! A second decision can reuse vocabulary already present in the first.
use std::{fmt::Write, fs, process::Command};

const BOOKING: &str =
    "What happens to a reserved seat when an expired ticket is either booked or reinstated?";
const RESTORATION: &str =
    "When a ticket has expired, how do the initial reservation and later restoration affect a reserved seat?";

fn tickets(log_lines: usize) -> String {
    let mut src = String::from(
        r#"class BoxOffice:
    def reserve_ticket(self, ticket, seat):
        if seat.reserved or ticket.expired:
            return self.queue(ticket)
        seat.reserved = True
        return ticket

    def restore_ticket(self, ticket, seat):
        if ticket.expired:
            seat.release()
            return False
        if not seat.reserved:
            return False
"#,
    );
    // Keep the guard far from the final return so a tail excerpt cannot answer.
    for i in 0..log_lines {
        writeln!(src, "        self.log({i})").unwrap();
    }
    src.push_str("        return True\n");
    src
}

fn search(src: &str, question: &str, flags: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("tickets.py"), src).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .args(["search", question, ".", "--format", "outline"])
        .args(flags)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn same_file_decision_is_compact_and_can_replace_an_alternative_at_the_result_limit() {
    let src = tickets(55);
    for (question, flags) in [
        (BOOKING, &[][..]),
        (RESTORATION, &["--max-results", "2"][..]),
    ] {
        let out = search(&src, question, flags);
        let (primary, related) = out
            .split_once("Related definition")
            .unwrap_or_else(|| panic!("{out}"));
        assert!(primary.contains("self.queue(ticket)"), "{out}");
        assert!(
            related.contains("if ticket.expired:") && related.contains("seat.release()"),
            "{out}"
        );
        if question == RESTORATION {
            assert!(related.contains("return True"), "{out}");
        }
        assert_eq!(out.matches("def restore_ticket(").count(), 1, "{out}");
        assert!(
            !out.contains("self.log(27)") && !out.contains("called from"),
            "{out}"
        );
    }
}

#[test]
fn a_secondary_region_cannot_displace_the_primary_or_exceed_limits() {
    let src = tickets(55);
    for flags in [
        ["--max-results", "1"],
        ["--max-tokens", "55"],
        ["--max-bytes", "225"],
    ] {
        let out = search(&src, BOOKING, &flags);
        assert!(out.contains("self.queue(ticket)"), "{flags:?} {out}");
        assert!(!out.contains("seat.release()"), "{flags:?} {out}");
    }
}

#[test]
fn a_redefined_method_is_not_promoted_to_related_evidence() {
    let mut src = tickets(55);
    src.push_str("\n    def restore_ticket(self, ticket, seat):\n        return None\n");
    let out = search(&src, BOOKING, &[]);
    assert!(out.contains("self.queue(ticket)"), "{out}");
    assert!(!out.contains("seat.release()"), "{out}");
}

#[test]
fn folding_a_secondary_docstring_preserves_the_original_decision_lines() {
    let src = tickets(0).replace(
        "        if ticket.expired:",
        r#"        """Reconcile a previous hold.
        The batch is transient.
        Preserve existing audit history.
        See the handbook.
        """
        if ticket.expired:"#,
    );
    let out = search(&src, BOOKING, &[]);
    assert!(!out.contains("See the handbook"), "{out}");
    for statement in ["if ticket.expired:", "seat.release()"] {
        let index = src.lines().position(|l| l.trim() == statement).unwrap();
        let numbered = format!("{} {}", index + 1, src.lines().nth(index).unwrap());
        assert!(out.contains(&numbered), "{out}");
    }
}

#[test]
fn very_long_decisions_are_considered_after_slicing() {
    let out = search(&tickets(160), BOOKING, &[]);
    assert!(out.contains("seat.release()"), "{out}");
    assert!(!out.contains("self.log(79)"), "{out}");
}
