//! A definition supplied as context can itself return a requested result.
//! Check provenance on the delivered outline, not just keyword presence.
use std::{fs, process::Command};

fn search(src: &str, query: &str, budget: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("cart.py"), src).unwrap();
    let reply = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("XDG_CACHE_HOME", dir.path())
        .env("NO_COLOR", "1")
        .env("DO_NOT_TRACK", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .args([
            "search",
            query,
            ".",
            "--format",
            "outline",
            "--max-tokens",
            budget,
            "--session",
            "shop",
        ])
        .output()
        .unwrap();
    assert!(reply.status.success(), "{reply:?}");
    String::from_utf8(reply.stdout).unwrap()
}

const CART: &str = "def start_order(n):
    return n + 1

def finish_order(n):
    return charge(n)

def charge(n):
    return n * 551
";
const QUERY: &str = "start_order finish_order";
const LINK: &str = "Related definition · called from line 5";

#[test]
fn selected_operation_links_to_its_returned_helper_once() {
    let text = search(CART, QUERY, "2000");
    assert!(text.contains(LINK), "{text}");
    assert_eq!(text.matches("return n * 551").count(), 1, "{text}");
    assert!(!search(CART, QUERY, "500").contains(LINK));
}

#[test]
fn avoid_shadowed_repeated_and_ambiguous_call_sites() {
    for source in [
        CART.replace("finish_order(n)", "finish_order(n, charge)"),
        CART.replace("return charge(n)", "return vendor.charge(charge(n))"),
        CART.replace("return charge(n)", "return vendor.charge(n)"),
        format!("{CART}\ndef charge(n):\n    return n + 37\n"),
    ] {
        let text = search(&source, QUERY, "2000");
        assert!(!text.contains(LINK), "{text}");
    }
}

#[test]
fn complete_primary_path_takes_precedence() {
    let text = search(
        "def start_order(n):
    return attach_order(n)

def attach_order(n):
    return process(n)

def process(n):
    return charge(n)

def charge(n):
    return n * 551
",
        "start_order attach_order",
        "2000",
    );
    assert!(text.contains("called from line 8"), "{text}");
    assert_eq!(text.matches("return n * 551").count(), 1, "{text}");
}
