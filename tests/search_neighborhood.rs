//! Independent operations need their own support without implying a call.
use std::{fs, path::Path, process::Command};

fn search(root: &Path, query: &str) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root)
        .env("HOME", root)
        .env("NO_COLOR", "1")
        .env_remove("PROBE_DEBUG")
        .env_remove("PROBE_SESSION_ID")
        .args([
            "search",
            query,
            ".",
            "--format",
            "outline",
            "--session",
            "bundle",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

const QUERY: &str = "compute_rate cost adjust_rate";

fn project(remote: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("client.py"),
        "def compute_rate(cost, scale):
    if scale == 0:
        return cost
    return cost / scale
",
    )
    .unwrap();
    fs::write(dir.path().join("remote.py"), remote).unwrap();
    dir
}

#[test]
fn an_independent_definition_includes_the_constants_it_needs() {
    let dir = project(
        "LIMIT = 500
DISCOUNT = 0.25

def adjust_rate(amount):
    if amount > LIMIT:
        return DISCOUNT
    return 1
",
    );
    let page = search(dir.path(), QUERY);
    for line in [
        "return cost / scale",
        "def adjust_rate(amount):",
        "LIMIT = 500",
        "DISCOUNT = 0.25",
    ] {
        assert_eq!(page.matches(line).count(), 1, "{page}");
    }
    assert!(!page.contains("remote.py:4-"), "{page}");
}

#[test]
fn a_promoted_operation_and_its_helper_survive_as_a_pair() {
    for guard in ["", "    if amount <= 0:\n        return 0\n"] {
        let dir = project(&format!(
            "def adjust_rate(amount):
{guard}    return _factor(amount)

def _factor(value):
    if value > 500:
        return 0.25
    return 1
"
        ));
        let page = search(dir.path(), QUERY);
        let next = search(dir.path(), QUERY);
        let both = format!("{page}\n{next}");
        assert!(both.contains("def adjust_rate(amount):"), "{both}");
        assert_eq!(both.matches("return 0.25").count(), 1, "{both}");
        if page.contains("def adjust_rate(amount):") {
            assert!(page.contains("return 0.25"), "{page}");
        }
    }
}

#[test]
fn local_data_is_not_an_independent_function_request() {
    for (file, source, other, query) in [
        (
            "client.go",
            "package main
func ComputeRate(cost, scaleFactor int) int {
    if scaleFactor == 0 { return cost }
    return cost / scaleFactor
}
",
            "package main
func scaleFactor(image int) int {
    if image > 500 { return 25 }
    return 1
}
",
            "ComputeRate cost scaleFactor",
        ),
        (
            "client.py",
            "def compute_rate(cost, settings):
    scale_factor = settings.rate
    if scale_factor == 0:
        return cost
    return cost / scale_factor
",
            "def scale_factor(image):
    if image.width > 500:
        return 25
    return 1
",
            "compute_rate settings scale_factor",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(file), source).unwrap();
        fs::write(dir.path().join(file.replace("client", "remote")), other).unwrap();
        let page = search(dir.path(), query);
        assert!(page.contains("return cost /"), "{page}");
        assert!(!page.contains("return 25"), "{page}");
    }
}

const PACKET_QUERY: &str = "decode_packet raw check_header";

fn packet_project(signature: &str, preamble: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let source = format!(
        "LIMIT = 15

class PacketStream:
    def decode_packet(self, raw{signature}):
        {preamble}
        if self.codec is None:
            return raw
        return self.codec.decode(raw)

    def check_header(self, data):
        if not data:
            return False
        return data[0] <= LIMIT
"
    );
    fs::write(dir.path().join("wire.py"), source).unwrap();
    dir
}

#[test]
fn a_comment_does_not_make_a_requested_method_unreachable() {
    let dir = packet_project("", "# A caller should run check_header first.");
    let first = search(dir.path(), PACKET_QUERY);
    let next = search(dir.path(), PACKET_QUERY);
    let both = format!("{first}\n{next}");
    // A mention in a comment cannot substitute for the implementation.
    // If the method is deferred, the caller must know how to retrieve it.
    let included = first.contains("return data[0] <= LIMIT");
    assert_ne!(
        included,
        first.contains("PacketStream.check_header ·"),
        "{first}"
    );
    for evidence in [
        "return self.codec.decode(raw)",
        "def check_header(self, data):",
        "return data[0] <= LIMIT",
        "LIMIT = 15",
    ] {
        assert_eq!(both.matches(evidence).count(), 1, "{both}");
    }
}

#[test]
fn a_parameter_shadowing_a_sibling_method_does_not_expand_the_method() {
    let dir = packet_project(
        ", check_header",
        "if not check_header:\n            return raw",
    );
    let first = search(dir.path(), PACKET_QUERY);
    assert!(first.contains("if not check_header:"), "{first}");
    assert!(!first.contains("return data[0] <= LIMIT"), "{first}");
    assert!(!first.contains("LIMIT = 15"), "{first}");
}

#[test]
fn explicitly_selected_owner_keeps_unrelated_overloads_compact() {
    let dir = tempfile::tempdir().unwrap();
    let source = "class PacketStream:
    def check_header(self, data):
        if not data:
            return False
        return data[0] <= 15

    def parse_payload(self, raw):
        if raw.startswith(b'Z'):
            return raw[1:]
        return raw
";
    let other = source
        .replace("PacketStream", "ImageCodec")
        .replace("15", "88")
        .replace("b'Z'", "b'X'");
    fs::write(dir.path().join("wire.py"), format!("{source}\n{other}")).unwrap();
    let first = search(dir.path(), "PacketStream check_header parse_payload");
    assert!(first.contains("return data[0] <= 15"), "{first}");
    assert!(first.contains("raw.startswith(b'Z')"), "{first}");
    // A signature or a follow-up is fine. Neither alternative body belongs
    // to the type the caller requested.
    assert!(!first.contains("return data[0] <= 88"), "{first}");
    assert!(!first.contains("raw.startswith(b'X')"), "{first}");
}
