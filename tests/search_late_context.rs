//! Check the delivered outline after adding context to an existing selection.
use std::{fs, process::Command};

fn search(files: &[(&str, &str)], query: &str, budget: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (file, source) in files {
        fs::write(dir.path().join(file), source).unwrap();
    }
    let reply = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("XDG_CACHE_HOME", dir.path())
        .env("NO_COLOR", "1")
        .env("DO_NOT_TRACK", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args([
            "search",
            query,
            ".",
            "--format",
            "outline",
            "--max-tokens",
            budget,
            "--session",
            "context",
        ])
        .output()
        .unwrap();
    assert!(reply.status.success(), "{reply:?}");
    String::from_utf8(reply.stdout).unwrap()
}

#[test]
fn a_compacted_operation_leaves_room_for_requested_siblings() {
    // The complete function exceeds the exact-read limit of 120 lines.
    let plan = format!(
        "def process_batch(n):\n{}    return n\n",
        "    n += 1\n".repeat(125)
    );
    let methods = "class Batch:
    def open_batch(self, n):
        return n * 31

    def close_batch(self, n):
        return n * 32
";
    let page = |src: &str| {
        search(
            &[("plan.py", src), ("extra.py", methods)],
            "process_batch open_batch close_batch",
            "2000",
        )
    };
    let text = page(&plan);
    assert_eq!(text.matches("def process_batch(").count(), 1, "{text}");
    assert!((1..125).contains(&text.matches("n += 1").count()), "{text}");
    assert!(text.contains("return n\n"), "{text}");
    for body in ["return n * 31", "return n * 32"] {
        assert_eq!(text.matches(body).count(), 1, "{text}");
    }
    assert!(!text.contains("extra.py:"), "{text}");

    let shadowed = page(&plan.replace("process_batch(n)", "process_batch(open_batch, n)"));
    assert!(shadowed.contains("def process_batch("), "{shadowed}");
    assert!(!shadowed.contains("return n * 31"), "{shadowed}");
}

#[test]
fn unimported_python_modules_cannot_supply_a_peer() {
    let caller = "def process_batch(n):
    return encode_record(n)

def sort_items(n):
    return process_batch(n)
";
    let encoder = "def encode_record(n):\n    return n * 719\n";

    let text = search(
        &[
            ("main.py", caller),
            ("first.py", encoder),
            ("second.py", encoder),
        ],
        "sort_items process_batch encode_record",
        "2000",
    );
    assert!(text.contains("return encode_record(n)"), "{text}");
    assert!(!text.contains("def encode_record("), "{text}");
}

const CALLER: &str = "package record

func ProcessBatch(n int) int {
    return EncodeRecord(n)
}

func SortItems(n int) int {
    return ProcessBatch(n)
}
";
const ENCODER: &str = "package record

func EncodeRecord(n int) int {
    return n * 719
}
";

fn peers(caller: &str, second: &str, budget: &str) -> String {
    search(
        &[
            ("main.go", caller),
            ("record_linux.go", ENCODER),
            ("record_darwin.go", second),
        ],
        "SortItems ProcessBatch EncodeRecord",
        budget,
    )
}

#[test]
fn equivalent_peers_supply_one_body_without_claiming_dispatch() {
    let text = peers(CALLER, ENCODER, "2000");
    assert!(text.contains("return EncodeRecord(n)"), "{text}");
    assert_eq!(text.matches("return n * 719").count(), 1, "{text}");
    assert!(text.contains("Related definition\n"), "{text}");
    assert!(!text.contains("called from line 4"), "{text}");
    assert_eq!(text.matches("EncodeRecord ·").count(), 1, "{text}");

    let small = peers(CALLER, ENCODER, "900");
    assert!(small.contains("return EncodeRecord(n)"), "{small}");
    assert_eq!(small.matches("return n * 719").count(), 1, "{small}");
    let tight = peers(CALLER, ENCODER, "40");
    assert!(!tight.contains("return n * 719"), "{tight}");
}

#[test]
fn conflicting_peers_and_indirect_calls_do_not_select_a_body() {
    let conflict = peers(CALLER, &ENCODER.replace("719", "533"), "2000");
    assert!(conflict.contains("return EncodeRecord(n)"), "{conflict}");
    assert!(!conflict.contains("func EncodeRecord("), "{conflict}");

    for source in [
        CALLER.replace("return EncodeRecord(n)", "return other.EncodeRecord(n)"),
        CALLER.replace("return EncodeRecord(n)", "return n // EncodeRecord(n)"),
        CALLER.replace(
            "return EncodeRecord(n)",
            "EncodeRecord := callback\n    return EncodeRecord(n)",
        ),
    ] {
        let text = peers(&source, ENCODER, "2000");
        assert!(text.contains("func ProcessBatch("), "{text}");
        assert!(!text.contains("func EncodeRecord("), "{text}");
    }
}

#[test]
fn a_free_call_outside_the_visible_excerpt_cannot_supply_a_peer() {
    let body = format!(
        "{}    n = EncodeRecord(n)\n    return n",
        "    n = other.EncodeRecord(n)\n".repeat(100)
    );
    let caller = CALLER.replace("    return EncodeRecord(n)", &body);
    let text = peers(&caller, ENCODER, "2000");
    assert!(text.contains("n = other.EncodeRecord(n)"), "{text}");
    assert!(!text.contains("n = EncodeRecord(n)"), "{text}");
    assert!(!text.contains("func EncodeRecord("), "{text}");
}

const PALETTE: &str = "class Palette:
    def __init__(self, n):
        self.shade = n

    def apply(self) -> 'Palette':
        return self.brighten()

    def brighten(self) -> 'Palette':
        self.tone = 823
        return self

    def darken(self) -> 'Palette':
        self.tone = 900
        return self

def build_palette(n):
    result = Palette(n)
    return Palette.apply(result)
";

fn palette(source: &str) -> String {
    search(&[("color.py", source)], "build_palette Palette", "2000")
}

#[test]
fn construction_and_a_qualified_reference_reveal_the_same_owner_chain() {
    let text = palette(PALETTE);
    for line in [
        "result = Palette(n)",
        "return Palette.apply(result)",
        "self.shade = n",
        "return self.brighten()",
        "self.tone = 823",
    ] {
        assert_eq!(
            text.matches(line).count(),
            1,
            "missing or repeated {line} in {text}"
        );
    }
    assert!(!text.contains("self.tone = 900"), "{text}");
}

#[test]
fn qualified_references_alone_and_shadowed_constructors_cannot_supply_methods() {
    for source in [
        PALETTE.replace("result = Palette(n)", "result = n"),
        PALETTE.replace("build_palette(n)", "build_palette(n, Palette)"),
        PALETTE.replace("result =", "Palette = n.type\n    result ="),
    ] {
        let text = palette(&source);
        assert!(text.contains("return Palette.apply(result)"), "{text}");
        assert!(!text.contains("self.shade = n"), "{text}");
        assert!(!text.contains("self.tone = 823"), "{text}");
    }
}

#[test]
fn assigning_a_replacement_does_not_request_the_overwritten_method() {
    let source = PALETTE.replace(
        "return Palette.apply(result)",
        "Palette.apply = decoy\n    return result",
    );
    let text = palette(&source);
    assert!(text.contains("Palette.apply = decoy"), "{text}");
    assert!(!text.contains("return self.brighten()"), "{text}");
    assert!(!text.contains("self.tone = 823"), "{text}");
}

#[test]
fn a_second_method_needs_the_same_receiver_and_return_type() {
    for source in [
        PALETTE.replace(
            "def brighten(self) -> 'Palette'",
            "def brighten(self) -> str",
        ),
        PALETTE.replace("self.brighten()", "other.brighten()"),
        PALETTE.replace("self.brighten()", "brighten()"),
    ] {
        let text = palette(&source);
        assert!(text.contains("def apply("), "{text}");
        assert!(!text.contains("self.tone = 823"), "{text}");
    }
}

#[test]
fn a_callback_return_annotation_can_support_a_chain_until_rebinding() {
    let src = PALETTE.replace(
        "return self.brighten()",
        "paint: Optional[Callable[[], 'Palette']] = factory\n        return paint().brighten().darken()",
    ).replace("return Palette.apply(result)", "apply_color = Palette.apply\n    return apply_color(result)");
    let text = palette(&src);
    for line in ["def apply(", "self.tone = 823", "self.tone = 900"] {
        assert_eq!(text.matches(line).count(), 1, "{text}");
    }
    for other in [
        src.replace("[], 'Palette'", "[], 'Other'"),
        src.replace("return paint()", "paint = decoy\n        return paint()"),
        src.replace("paint().brighten()", "other.paint().brighten()"),
        src.replace("paint().brighten()", "paint().unknown()"),
    ] {
        let text = palette(&other);
        assert!(text.contains("def apply("), "{text}");
        assert!(!text.contains("self.tone = 823"), "{text}");
        assert!(!text.contains("self.tone = 900"), "{text}");
    }
}

#[test]
fn foreign_symbols_do_not_hide_equivalent_local_bodies() {
    let text = search(
        &[
            ("main.go", CALLER),
            ("record_linux.go", ENCODER),
            ("record_darwin.go", ENCODER),
            ("elsewhere.py", "def EncodeRecord(n):\n    return n * 519\n"),
        ],
        "SortItems ProcessBatch EncodeRecord",
        "2000",
    );
    assert_eq!(text.matches("return n * 719").count(), 1, "{text}");
    assert!(!text.contains("return n * 519"), "{text}");
}

#[test]
fn foreign_member_names_and_rebound_receivers_never_establish_an_edge() {
    for decoy in ["other.darken()", "darken = 100"] {
        let text = palette(&PALETTE.replace(
            "return Palette.apply",
            &format!("{decoy}\n    return Palette.apply"),
        ));
        assert!(text.contains("self.tone = 823"), "{text}");
        assert!(!text.contains("self.tone = 900"), "{text}");
    }
    for replacement in [
        "self, rest = other\n        return self.brighten()",
        "for self in other:\n            return self.brighten()",
        "fn: Callable[[], 'Palette'] = factory\n        for fn in other:\n            return fn().brighten()",
    ] {
        let text = palette(&PALETTE.replace("return self.brighten()",replacement));
        assert!(text.contains("def apply("), "{text}");
        assert!(!text.contains("self.tone = 823"), "{text}");
    }
}
