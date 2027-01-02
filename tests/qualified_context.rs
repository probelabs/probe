//! Scope and operation names in follow-up searches should pick an
//! implementation, even when the wrapper mentions more query terms.
use std::{fs, process::Command};

fn search(files: &[(&str, &str)], query: &str, args: &[&str]) -> String {
    search_format(files, query, "outline", args)
}

fn search_format(files: &[(&str, &str)], query: &str, format: &str, args: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (path, code) in files {
        fs::write(dir.path().join(path), code).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", query, ".", "--format", format])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn exact_owner_beats_base_class_documentation() {
    let code = r#"class BaseReader:
    def read_record(self, stream):
        """Read a record and update checksum for this stream."""
        if stream.checksum:
            return stream.checksum
        raise ValueError("bad checksum")


class BinaryReader(BaseReader):
    def read_record(self, stream):
        packet = stream.read(8)
        return packet[::-1]
"#;
    let batch = r#"def read_other_records(reader, stream):
    results = []
    while True:
        record = reader.read_record(stream)
        if not record:
            break
        if record.valid:
            results.append(record)
        else:
            stream.skip()
    if not results:
        return None
    return results
"#;
    let files = [("readers.py", code), ("other.py", batch)];
    let output = search(&files, "BinaryReader read_record checksum", &[]);
    let primary = output.split("Alternative").next().unwrap();
    assert!(primary.contains("In BinaryReader"), "{output}");
    assert!(primary.contains("return packet[::-1]"), "{output}");
    assert!(output.contains("return stream.checksum"), "{output}");
    assert!(!output.contains("def read_other_records"), "{output}");

    let named = search(
        &files,
        "BinaryReader read_record checksum read_other_records",
        &[],
    );
    assert!(named.contains("return results"), "{named}");

    // Two distinct declarations with the same qualified name must leave
    // ordinary ranking intact.
    let duplicate = &code[code.find("class BinaryReader").unwrap()..];
    let ambiguous = search(
        &[("readers.py", code), ("other.py", duplicate)],
        "BinaryReader read_record checksum",
        &[],
    );
    let first = ambiguous.split("Alternative").next().unwrap();
    assert!(first.contains("In BaseReader"), "{ambiguous}");
}

#[test]
fn module_name_disambiguates_unless_filenames_are_disabled() {
    let files = [
        (
            "lib.rs",
            "pub fn decode_frame(frame: &[u8]) -> u8 {\n    let checksum = backend::decode_frame(frame);\n    checksum\n}\n",
        ),
        (
            "packed.rs",
            "pub fn decode_frame(frame: &[u8]) -> u8 {\n    frame[0] >> 4\n}\n",
        ),
        (
            "plain.rs",
            "pub fn decode_frame(frame: &[u8]) -> u8 {\n    frame[0]\n}\n",
        ),
    ];
    let query = "packed decode_frame checksum";
    let output = search(&files, query, &[]);
    assert!(
        output
            .split("Implementation")
            .next()
            .unwrap()
            .contains("packed.rs"),
        "{output}"
    );
    assert!(output.contains("frame[0] >> 4"), "{output}");

    let excluded = search(&files, query, &["--exclude-filenames"]);
    assert!(
        excluded
            .split("Implementation")
            .next()
            .unwrap()
            .contains("lib.rs"),
        "{excluded}"
    );
}

#[test]
fn a_clipped_method_name_still_beats_prose_in_a_sibling() {
    let query = "Our worker replaces entries when several network requests finish processing cached documents. Does Ledger.Store preserve the latest change when duplicate packets arrive during background synchronization across multiple remote clients?";
    let go = r#"package ledger
type Ledger struct{ value int }
func (l *Ledger) Store(v int) {
    if v > l.value { l.value = v }
}
func (l *Ledger) Fetch() int {
    // worker replaces entries when several network requests finish processing cached documents
    // preserve latest change when duplicate packets arrive during background synchronization across multiple remote clients
    return l.value
}
"#;
    let python = r#"class Ledger:
    def Store(self, v):
        if v > self.value:
            self.value = v

    def Fetch(self):
        # worker replaces entries when several network requests finish processing cached documents
        # preserve latest change when duplicate packets arrive during background synchronization across multiple remote clients
        return self.value
"#;
    for (file, code, body) in [
        ("ledger.go", go, "l.value = v"),
        ("ledger.py", python, "self.value = v"),
    ] {
        let output = search(&[(file, code)], query, &["--max-results", "1"]);
        assert!(
            output.contains("In Ledger") && output.contains(body),
            "{output}"
        );
        assert!(!output.contains("Fetch("), "{output}");
        let other = code.replace("Ledger", "Journal");
        let missing = search(&[(file, &other)], query, &["--max-results", "1"]);
        assert!(!missing.contains("Implementation\nIn Journal"), "{missing}");
        let exact = search(&[(file, code)], query, &["--exact"]);
        assert!(!exact.contains(body), "{exact}");
    }
    let duplicate = search(&[("ledger.go", go), ("other.go", go)], query, &[]);
    assert!(
        !duplicate.contains("Implementation\nIn Ledger"),
        "{duplicate}"
    );
}

#[test]
fn diagnose_only_impossible_positive_file_filters() {
    let files = [("worker.py", "def schedule():\n    return 12345\n")];
    for (query, field) in [
        (
            "What happens in schedule with type: \"placeholder\" as a string?",
            "`type:`",
        ),
        ("schedule lang:placeholder", "`lang:`"),
        ("schedule language:placeholder", "`language:`"),
    ] {
        let output = search(&files, query, &[]);
        let hint = output
            .lines()
            .find(|line| line.starts_with("No searchable files in this scope."))
            .unwrap_or_else(|| panic!("{output}"));
        assert!(
            hint.contains(field) && hint.contains("without the colon"),
            "{hint}"
        );
        assert!(
            !hint.contains("placeholder") && !output.contains("12345"),
            "{output}"
        );
        for format in ["json", "xml"] {
            let structured = search_format(&files, query, format, &[]);
            assert!(!structured.contains("without the colon"), "{structured}");
        }
    }
    for filter in [
        "type:rust",
        "type:placeholder,python",
        "-type:placeholder",
        "lang:python type:rust",
    ] {
        let output = search(&files, &format!("schedule {filter}"), &[]);
        assert!(!output.contains("without the colon"), "{output}");
    }
}
