//! Explicit prototype methods can be useful without proving any call edge.
use std::{fs, process::Command};

const PACKETS: &str = r#"function ParcelBuffer (capacity) {
  this.pendingPackets = []
  this.capacity = capacity
}

ParcelBuffer.prototype.push = function (item) {
  this.pendingPackets.push(item)
}

ParcelBuffer.prototype.flush = function () {
  return this.pendingPackets.splice(0)
}

ParcelBuffer.prototype.reset = function () {
  this.pendingPackets = []
}
"#;
const API: &str = r#"module.exports.submit = function submit (item) {
  const writer = makeBuffer()
  const first = writer.push(item)
  const second = writer.flush()
  return [first, second]
}
"#;
const BOTH: &str = "ParcelBuffer push pendingPackets flush submit";
const ONE: &str = "ParcelBuffer push pendingPackets";

fn search(query: &str, packets: &str, api: &str, options: &[&str]) -> String {
    let root = tempfile::tempdir().unwrap();
    let file = if packets.contains(": number") {
        "packets.ts"
    } else {
        "packets.js"
    };
    fs::write(root.path().join(file), packets).unwrap();
    fs::write(root.path().join("api.js"), api).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root.path())
        .env("HOME", root.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", query, "."])
        .args(options)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let out = String::from_utf8(output.stdout).unwrap();
    assert!(
        out.contains("Implementation\n   1 function ParcelBuffer"),
        "{out}"
    );
    assert!(!out.contains("ParcelBuffer.prototype.reset"), "{out}");
    out
}

fn related(out: &str, count: usize) {
    assert_eq!(out.matches("Related definition").count(), count, "{out}");
}

#[test]
fn preserves_coordinates_and_shows_only_requested_methods() {
    let out = search(BOTH, PACKETS, API, &[]);
    related(&out, 3);
    assert!(
        out.contains("6 ParcelBuffer.prototype.push = function"),
        "{out}"
    );
    assert!(
        out.contains("10 ParcelBuffer.prototype.flush = function"),
        "{out}"
    );
    assert!(out.contains("1 module.exports.submit = function"), "{out}");
    let typed = PACKETS.replace("(capacity)", "(capacity: number)");
    let out = search(ONE, &typed, API, &[]);
    related(&out, 1);
    assert!(
        out.contains("6 ParcelBuffer.prototype.push = function"),
        "{out}"
    );
}

#[test]
fn rejects_shadowed_or_mutated_bindings() {
    for extra in [
        "ParcelBuffer.prototype.push = function (x) {}",
        "function nested(ParcelBuffer) { ParcelBuffer.prototype.push = fn }",
        "if (enabled) { ParcelBuffer.prototype.push = fn }",
        "ParcelBuffer.prototype = {}",
        "delete ParcelBuffer.prototype.push",
        "Object.assign(ParcelBuffer.prototype, patch)",
        "ParcelBuffer = alternate",
        "ParcelBuffer.prototype[key] = replacement",
        "exports.Parcel = ParcelBuffer; exports.Parcel.prototype.push = alternate",
        "function setup() { this.impl = ParcelBuffer; this.impl.prototype.push = alternate }",
    ] {
        let rows = search(ONE, &format!("{PACKETS}\n{extra}\n"), API, &[]);
        related(&rows, 0);
    }
    for write in [
        "this.push = alternate",
        "const alias = this; alias.push = alternate",
        "Object.assign(this, { push: alternate })",
    ] {
        let override_method = PACKETS.replace("this.capacity = capacity", write);
        related(&search(ONE, &override_method, API, &[]), 0);
    }
}

#[test]
fn export_requires_both_calls_on_one_receiver() {
    for replacement in [
        "other.flush()",
        "(() => writer.flush())()",
        "'writer.flush()'",
        "false /* writer.flush() */",
    ] {
        let api = API.replace("writer.flush()", replacement);
        let rows = search(BOTH, PACKETS, &api, &[]);
        related(&rows, 2);
    }
}

#[test]
fn rejects_rebound_receiver_or_ambiguous_export() {
    for api in [
        API.replace("const writer", "let writer").replace(
            "  const second",
            "  if (flag) { writer = alternative() }\n  const second",
        ),
        API.replace("const writer", "var writer").replace(
            "  const second",
            "  var writer = alternative()\n  const second",
        ),
        format!("{API}exports.submit = alternative\n"),
        format!("{API}function local(module) {{ return module }}\n"),
    ] {
        related(&search(BOTH, PACKETS, &api, &[]), 2);
    }
}

#[test]
fn respects_remaining_caps_and_ignore_patterns() {
    for args in [
        ["--max-results", "1"],
        ["--max-tokens", "32"],
        ["--max-bytes", "100"],
    ] {
        let rows = search(BOTH, PACKETS, API, &args);
        related(&rows, 0);
    }
    let rows = search(BOTH, PACKETS, API, &["--ignore", "api.js"]);
    related(&rows, 2);
}
