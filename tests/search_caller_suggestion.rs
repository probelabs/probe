//! A second search for call sites has its own scope and page cursor.
use std::{fs, path::Path, process::Command};

fn search(root: &Path, name: &str, flags: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root)
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .args(["search", name, ".", "--max-tokens", "5000"])
        .args(flags)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

const NAME: &str = "accept_order";
const HINT: &str = "For call sites, search `caller:accept_order`";

fn project() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("rules.py"),
        "def accept_order(quantity):\n    return quantity > 0\n",
    )
    .unwrap();
    fs::write(root.path().join("checkout.py"), "from rules import accept_order\ndef pay(cart):\n    if accept_order(cart.count):\n        return charge(cart)\n    return None\n").unwrap();
    root
}

#[test]
fn callers_are_discoverable_without_a_hint_on_every_lookup() {
    let help = Command::new(env!("CARGO_BIN_EXE_probe"))
        .args(["search", "--help"])
        .output()
        .unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8(help.stdout)
        .unwrap()
        .contains("caller:NAME"));

    let d = project();
    let first = search(d.path(), NAME, &["--session", "lookup"]);
    assert!(first.contains("return quantity > 0"), "{first}");
    assert!(!first.contains(HINT), "{first}");
    assert!(!first.contains("cart.count"), "{first}");
    let calls = search(d.path(), "caller:accept_order", &["--session", "lookup"]);
    assert!(calls.contains("accept_order(cart.count)"), "{calls}");
    assert!(!calls.contains(HINT), "{calls}");

    let scoped = search(
        d.path(),
        "caller:accept_order",
        &["--ignore", "checkout.py"],
    );
    assert!(!scoped.contains("cart.count"), "{scoped}");
}
