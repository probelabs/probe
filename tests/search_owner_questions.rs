//! Test question interpretation and supporting evidence through the shipped CLI.
use std::{fs, process::Command};

fn outline(files: &[(&str, &str)], query: &str, flags: &[&str]) -> String {
    let root = tempfile::tempdir().unwrap();
    for (name, code) in files {
        fs::write(root.path().join(name), code).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root.path())
        .env("HOME", root.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args([
            "search",
            query,
            ".",
            "--max-tokens",
            "2000",
            "--session",
            "new",
            "--allow-tests",
            "--format",
            "outline",
        ])
        .args(flags)
        .output()
        .unwrap();
    assert!(output.status.success(), "{query} {:?}", output.stderr);
    String::from_utf8(output.stdout).unwrap()
}

const GO: &str = r#"package registry

type Envelope struct{ Count int }
type Stream struct{}

// Decode adds a record to an Envelope.
func (e *Envelope) Decode(count int) *Envelope {
    e.Count += count
    return e
}

func (s *Stream) Decode(item *Envelope) int {
    return item.Count + 7
}
"#;

fn first(code: &str, query: &str) -> String {
    outline(&[("registry.go", code)], query, &["--max-results", "1"])
}

#[test]
fn an_explicit_input_type_distinguishes_the_consumer_from_the_receiver() {
    for query in [
        "Which Decode method accepts an Envelope argument?",
        "Which Decode has a parameter of type Envelope?",
    ] {
        let page = first(GO, query);
        assert!(page.contains("return item.Count + 7"), "{page}");
        assert!(!page.contains("e.Count += count"), "{page}");
    }
}

#[test]
fn mentioning_a_receiver_or_return_type_does_not_promote_a_consumer() {
    for query in [
        "How does Envelope Decode a record?",
        "Which Decode returns an Envelope?",
    ] {
        let page = first(GO, query);
        assert!(page.contains("e.Count += count"), "{page}");
    }
}

#[test]
fn two_matching_consumers_preserve_the_original_ranking() {
    let code = format!("{GO}\ntype Queue struct{{}}\nfunc (q *Queue) Decode(data *Envelope) int {{\n    return data.Count - 1\n}}\n");
    let page = first(&code, "Which Decode method accepts an Envelope argument?");
    assert!(page.contains("e.Count += count"), "{page}");
}

#[test]
fn a_borrowed_parameter_is_distinct_from_a_rust_receiver() {
    let files = [(
        "registry.rs",
        r#"struct Parcel(u32);
struct Worker;

impl Parcel {
    /// Unpack a Parcel at a given slot.
    fn unpack(&self, slot: usize) -> usize {
        slot + 88
    }
}
impl Worker {
    fn unpack(&self, data: &Parcel) -> u32 {
        data.0 + 17
    }
}
"#,
    )];
    let flags = ["--max-results", "1"];
    let page = outline(
        &files,
        "Which unpack method takes a Parcel argument?",
        &flags,
    );
    assert!(page.contains("data.0 + 17"), "{page}");
    for query in [
        "What argument does unpack take on Parcel?",
        "How does Parcel unpack a slot without a Parcel argument?",
    ] {
        let page = outline(&files, query, &flags);
        assert!(page.contains("slot + 88"), "{page}");
    }
}

#[test]
fn an_unsupported_reference_does_not_make_the_other_consumer_unique() {
    let files = [(
        "parcel.rs",
        r#"struct Parcel(u32);
struct Worker;
impl Parcel {
    /// Unpack a Parcel at a given slot.
    fn unpack(&self, slot: &mut Parcel) -> usize {
        slot.0 as usize + 88
    }
}
impl Worker {
    fn unpack(&self, data: &Parcel) -> u32 {
        data.0 + 17
    }
}
"#,
    )];
    let page = outline(
        &files,
        "Which unpack method takes a Parcel argument?",
        &["--max-results", "1"],
    );
    assert!(page.contains("slot.0 as usize + 88"), "{page}");
}

const CALLABLE: &str = r#"class WindowScale:
    """Calculate totals for a batch of readings."""

    def __init__(self, factor):
        self.factor = factor

    def __call__(self, samples):
        amount = sum(samples)
        return scale_total(amount, self.factor)

def scale_total(amount, factor):
    return amount * factor

def unrelated_sample(samples):
    return len(samples)
"#;
const APPLY: &str = "I set up WindowScale(4) with a factor before processing my readings. What total should I expect on the next batch of samples and why?";

#[test]
fn callable_example_shows_the_binding_and_direct_helper_on_the_first_page() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("scaling.py"), CALLABLE).unwrap();
    let page = || {
        let output = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(root.path())
            .env("HOME", root.path())
            .env("XDG_CACHE_HOME", root.path())
            .env_remove("PROBE_SESSION_ID")
            .env_remove("PROBE_DEBUG")
            .env_remove("DEBUG")
            .args([
                "search",
                APPLY,
                ".",
                "--max-tokens",
                "2000",
                "--session",
                "example-owner",
                "--format",
                "outline",
                "--allow-tests",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        String::from_utf8(output.stdout).unwrap()
    };
    let first = page();
    let next = page();
    for text in [
        "class WindowScale:",
        "self.factor = factor",
        "amount = sum(samples)",
        "return scale_total(amount, self.factor)",
        "return amount * factor",
    ] {
        assert!(first.contains(text), "{text} missing from {first}");
        assert!(!next.contains(text), "{text} repeated in {next}");
    }
    assert!(first.contains("called from line 9"), "{first}");
    assert!(!first.contains("unrelated_sample"), "{first}");
}

#[test]
fn callable_shortcut_declines_conflicting_bindings() {
    let replacement = format!("{CALLABLE}\nWindowScale.__call__ = scale_total\n");
    let decorated = CALLABLE.replace("    def __call__", "    @replace\n    def __call__");
    let other =
        "class WindowScale:\n    def set_factor(self, factor):\n        self.factor = factor\n";
    for files in [
        vec![("scaling.py", replacement.as_str())],
        vec![("scaling.py", decorated.as_str())],
        vec![("scaling.py", CALLABLE), ("alt.py", other)],
    ] {
        let response = outline(&files, APPLY, &[]);
        assert!(!response.contains("1 class WindowScale:"), "{response}");
    }
}

#[test]
fn construction_does_not_apply_a_callable() {
    let files = [("scaling.py", CALLABLE)];
    let first=outline(&files,"I create WindowScale(4) for later. What value is stored for the factor immediately after construction?", &[]);
    assert!(first.contains("self.factor = factor"), "{first}");
    assert!(
        !first.contains("def __call__") && !first.contains("scale_total("),
        "{first}"
    );
    let both=outline(&files,"I give the constructor WindowScale(4) a factor. What total is produced when I call it on my samples?", &[]);
    assert!(
        both.contains("self.factor = factor") && both.contains("amount = sum(samples)"),
        "{both}"
    );
}
