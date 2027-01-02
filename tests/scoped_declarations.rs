//! Exercise ordinary search when a partial name outranks the exact declarations.
use std::{fs, process::Command};

fn search(files: &[(&str, &str)], query: &str, flags: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for &(file, src) in files {
        let path = dir.path().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, src).unwrap();
    }
    let reply = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", query, "."])
        .args(flags)
        .output()
        .unwrap();
    assert!(reply.status.success(), "{reply:?}");
    String::from_utf8(reply.stdout).unwrap()
}

const HELPER: &str = "export function isDispatchTargetPayload(target) {
    return !!target.dispatch && target.payload !== undefined;
}
";
const CLIENT: &str = "class Client {
    dispatch(id, target, payload) {
        return deliver(731, id, target, payload);
    }
}
";

#[test]
fn a_unique_signature_requires_real_formal_parameters() {
    let query = "dispatch target payload";
    let page = |src: &str| search(&[("dispatch.js", HELPER), ("client.js", src)], query, &[]);
    let text = search(
        &[("dispatch.js", HELPER), ("client.js", CLIENT)],
        query,
        &["--max-results", "2"],
    );
    assert!(text.contains("return !!target.dispatch"), "{text}");
    assert_eq!(text.matches("return deliver(731").count(), 1, "{text}");
    for params in [
        "target /* payload */",
        "target, mode = \"payload\"",
        "target, payloadSize",
    ] {
        let text = page(&CLIENT.replacen("target, payload", params, 1));
        assert!(!text.contains("return deliver("), "{text}");
    }
    for params in [
        "target, payload",
        "target, payload = null",
        "target, payload, ...rest",
        "target, payload, { enabled }",
    ] {
        let backup = format!("class Backup {{ dispatch({params}) {{ return 42; }} }}");
        let text = search(
            &[
                ("dispatch.js", HELPER),
                ("client.js", CLIENT),
                ("backup.js", &backup),
            ],
            query,
            &[],
        );
        assert!(!text.contains("return deliver("), "{text}");
    }
}

#[test]
fn a_getter_and_setter_can_share_a_type_and_parameter_name() {
    let frame = "pub struct Frame { tone: Tone }
impl Frame {
    pub fn tone(&self) -> Tone {
        self.tone.clone()
    }
    pub fn set_tone(&mut self, tone: Tone) {
        self.tone = tone;
    }
}
";
    let store = frame
        .replace("Frame", "Store")
        .replace("fn tone(", "fn current(");
    let text = search(
        &[("frame.rs", frame), ("store.rs", &store)],
        "tone set_tone Tone",
        &[],
    );
    assert_eq!(text.matches("self.tone.clone()").count(), 1, "{text}");
    assert_eq!(text.matches("self.tone = tone;").count(), 1, "{text}");

    let generic = frame
        .replace("fn set_tone(", "fn set_tone<Tone>(")
        .replace("self.tone = tone;", "emit(tone);");
    let text = search(&[("frame.rs", &generic)], "tone set_tone Tone", &[]);
    assert!(
        !text.contains("emit(tone);") || !text.contains("self.tone.clone()"),
        "{text}"
    );
}

#[test]
fn constructors_need_the_same_declared_type_and_room_for_both_bodies() {
    let src = "pub fn blue() -> Pigment {
    Pigment::Solid(19)
}
pub fn green() -> Pigment {
    Pigment::Solid(23)
}
pub fn blue_green_pigment() -> Pigment {
    Pigment::Blend(42)
}
";
    let page = |source: &str, flags: &[&str]| {
        search(&[("colors.rs", source)], "blue green Pigment", flags)
    };
    let text = page(src, &[]);
    for expected in [
        "Pigment::Solid(19)",
        "Pigment::Solid(23)",
        "Pigment::Blend(42)",
    ] {
        assert_eq!(text.matches(expected).count(), 1, "{text}");
    }
    for text in [
        page(
            &src.replace("green() -> Pigment", "green() -> PigmentVariant"),
            &[],
        ),
        page(src, &["--max-results", "2"]),
        page(src, &["--max-tokens", "32"]),
    ] {
        assert!(text.contains("Pigment::Blend(42)"), "{text}");
        assert!(!text.contains("Pigment::Solid("), "{text}");
    }
}

#[test]
fn only_a_unique_literal_module_can_supply_the_missing_operation() {
    let src = "def encode_payload(data):
    return data * 719

def decode_payload(data):
    return data // 719
";
    let other = src.replace("719", "23");
    let page = |file: &str| {
        search(
            &[("codec.py", src), (file, &other)],
            "codec encode_payload decode_payload",
            &[],
        )
    };
    // Ranking can omit the second declaration or show only its signature.
    for file in ["_codec.py", "other/_codec.py"] {
        let text = page(file);
        assert_eq!(text.matches("return data * 719").count(), 1, "{text}");
        assert_eq!(text.matches("return data // 719").count(), 1, "{text}");
        assert!(!text.contains("return data // 23"), "{text}");
        if file.starts_with("other/") {
            assert_eq!(text.matches("def decode_payload(").count(), 1, "{text}");
        }
    }
    let text = page("other/codec.py");
    assert!(!text.contains("return data //"), "{text}");
}

#[test]
fn a_partial_shortlist_cannot_resolve_competing_signatures() {
    let distractors:Vec<_>=(0..18).map(|i|(format!("dispatch_target_payload{i}.js"),format!("export function dispatchTargetPayload{i}(target,payload) {{ return target.dispatch(payload); }}\n"))).collect();
    let mut files = vec![
        ("dispatch.js", HELPER),
        ("client.js", CLIENT),
        (
            "zz_copy.js",
            "class Remote { dispatch(target,payload) { return different(137); } }",
        ),
    ];
    files.extend(distractors.iter().map(|(f, s)| (f.as_str(), s.as_str())));
    let text = search(&files, "dispatch target payload", &[]);
    assert!(!text.contains("return deliver("), "{text}");
}
