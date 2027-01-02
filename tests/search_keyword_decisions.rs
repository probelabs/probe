//! Decision bodies and examples should carry independent code evidence.
use std::process::Command;

fn search(files: &[(&str, &str)], query: &str, flags: &[&str]) -> String {
    let home = tempfile::tempdir().unwrap();
    for (file, source) in files {
        std::fs::write(home.path().join(file), source).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .args(["search", query, "."])
        .args(flags)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

const LISTENER: &str = r#"def subscribe(handlers):
    if not isinstance(handlers, dict):
        raise ValueError("supply handlers")
    pairs = []
    for key, fn in handlers.items():
        if not callable(fn):
            raise ValueError("bad callback")
        pairs.append((key,fn))
    return _Listener(pairs)

class _Listener:
    def __init__(self,pairs):
        self._handlers = pairs
    def process(self,event):
        if event:
            result = self.handle_event(event)
            if not result:
                raise RuntimeError("unmatched")
        return None
    def handle_event(self,event):
        if not isinstance(event, EventBatch):
            event = EventBatch([event])
        for kind, handler in self._handlers:
            if kind == event.kind:
                return handler(event)
        return False
"#;

#[test]
fn a_constructed_owner_can_connect_a_hidden_decision_and_its_caller() {
    let query = "subscribe EventBatch handlers";
    let files = [("listener.py", LISTENER)];
    let full = search(&files, query, &[]);
    for code in [
        "return _Listener(pairs)",
        "result = self.handle_event(event)",
        "return handler(event)",
    ] {
        assert!(full.contains(code), "{full}");
    }
    for flags in [
        ["--max-results", "2"],
        ["--max-tokens", "100"],
        ["--max-bytes", "400"],
    ] {
        let small = search(&files, query, &flags);
        assert!(small.contains("subscribe(handlers)"), "{small}");
        assert!(
            !small.contains("result = self.handle_event(")
                && !small.contains("return handler(event)"),
            "{small}"
        );
    }
}

#[test]
fn a_matching_pair_needs_a_real_receiver_and_an_eligible_body() {
    for source in [
        LISTENER.replace("self.handle_event(event)", "other.handle_event(event)"),
        LISTENER.replace("return _Listener(pairs)", "return Other(pairs)"),
        LISTENER.replace(
            "        return False",
            "        def test_nested(): return False\n        return False",
        ),
    ] {
        let out = search(
            &[("listener.py", &source)],
            "subscribe EventBatch handlers",
            &[],
        );
        assert!(out.contains("subscribe(handlers)"), "{out}");
        assert!(
            !out.contains("return handler(event)") && !out.contains("test_nested"),
            "{out}"
        );
    }
}

#[test]
fn a_single_call_cannot_cover_two_declared_names_with_the_same_stem() {
    let files = [
        (
            "events.go",
            r#"package events
func ReadItems(n int) int {
 return ReadItem(n)
}
func ReadItem(n int) int {
 return n+42
}
"#,
        ),
        (
            "events_test.go",
            r#"package events
import "testing"
func TestReadItem(t *testing.T) {
 if ReadItem(5) != 1001 { t.Fatal("only first") }
}
func TestReadItems(t *testing.T) {
 if ReadItems(5) != 1002 { t.Fatal("only second") }
}
func TestTogether(t *testing.T) {
 if ReadItems(5001) != ReadItem(5002) { t.Fatal("both") }
}
"#,
        ),
    ];
    for query in ["ReadItem ReadItems", "ReadItems ReadItem"] {
        let out = search(&files, query, &["--allow-tests"]);
        assert!(
            out.contains("ReadItems(5001)") && out.contains("ReadItem(5002)"),
            "{out}"
        );
        assert!(!out.contains("1001") && !out.contains("1002"), "{out}");
        assert!(!search(&files, query, &[]).contains("events_test.go"));
    }
}

#[test]
fn check_the_whole_example_including_assertions_and_decorators() {
    let js=search(&[("api.js","function parseItem(value) {\n return value + 1;\n}\nfunction parseItems(values) {\n return values.map(parseItem);\n}\n"),("api.test.js",r#"describe("parser", () => {
 test("single", () => {
   const one = parseItems([5]);
 });
 it.only("together", () => {
   const group = parseItems([1]);
   expect(group[0]).toEqual(parseItem(1));
 });
});
"#)],"parseItem parseItems",&["--allow-tests"]);
    assert!(
        js.contains("expect(group[0])") && !js.contains("const one"),
        "{js}"
    );
    let py=search(&[("api.py","def parse_item(value):\n    return value + 1\n\ndef parse_items(data):\n    return [parse_item(n) for n in data]\n"),("test_api.py",r#"from api import parse_item, parse_items
import pytest

@pytest.mark.parametrize("fn", [parse_item])
def test_same(fn):
    assert [fn(1)] == parse_items([1])

def test_interpolation():
    assert f"{parse_item(1)}" == str(parse_items([1])[0])
"#)],"parse_item parse_items",&["--allow-tests"]);
    assert!(
        py.contains("assert [fn(1)]") && py.contains("assert f\""),
        "{py}"
    );
}

#[test]
fn unused_objects_and_nested_guards_do_not_link_an_unrelated_method() {
    let files = [
        LISTENER.replace(
            "return _Listener(pairs)",
            "temporary = _Listener(pairs)\n    return len(pairs)",
        ),
        LISTENER.replace(
            r#"        if event:
            result = self.handle_event(event)
            if not result:
                raise RuntimeError("unmatched")
        return None"#,
            r#"        def unused():
            if event:
                return False
        return self.handle_event(event)"#,
        ),
    ];
    for code in files {
        let out = search(
            &[("listener.py", &code)],
            "subscribe EventBatch handlers",
            &["--max-results", "3"],
        );
        assert!(out.contains("subscribe(handlers)"), "{out}");
        assert!(!out.contains("return handler(event)"), "{out}");
    }
}
