//! Plain-word queries should narrow the first outline only with evidence for both operations.
use std::{fs, process::Command};
use tempfile::TempDir;

fn fixture(files: &[(&str, &str)]) -> TempDir {
    let root = tempfile::tempdir().unwrap();
    for (path, source) in files {
        fs::write(root.path().join(path), source).unwrap();
    }
    root
}

fn search(root: &TempDir, query: &str, flags: &[&str], route: &str) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root.path())
        .env("HOME", root.path())
        .env_remove("PROBE_SESSION_ID")
        .env("PROBE_TRACE_RETRIEVAL", "1")
        .args(["search", query, ".", "--format", "outline"])
        .args(flags)
        .output()
        .unwrap();
    let log = String::from_utf8(output.stderr).unwrap();
    let page = String::from_utf8(output.stdout).unwrap();
    assert!(output.status.success(), "{log}");
    assert!(
        log.contains(&format!(r#"["route",["{route}","#)),
        "{log}\n{page}"
    );
    page
}

const CODEC: &str = "class Codec:
    def encode(self, value):
        return value + 31

    def decode(self, value):
        return value - 31
";
const CLIENT: &str = "def roundtrip(codec, value):
    return codec.decode(codec.encode(value))
";

#[test]
fn plain_names_show_both_sibling_bodies_in_either_order() {
    for (path, source, query) in [
        ("codec.py", CODEC, "encode decode"),
        (
            "codec.go",
            "package codec
type Codec struct{}
func (c Codec) Encode(v int) int { return v + 31 }
func (c *Codec) Decode(v int) int { return v - 31 }
",
            "Encode Decode",
        ),
        (
            "codec.rs",
            "struct Codec;
impl Codec {
    fn encode(&self, v: i32) -> i32 { v + 31 }
    fn decode(&self, v: i32) -> i32 { v - 31 }
}
",
            "encode decode",
        ),
        (
            "codec.js",
            "class Codec {
    encode(v) { return v + 31; }
    decode(v) { return v - 31; }
}
",
            "encode decode",
        ),
        (
            "codec.ts",
            "export function encode(v: number) { return v + 31; }
export function decode(v: number) { return encode(v) - 31; }
",
            "encode decode",
        ),
    ] {
        let root = fixture(&[(path, source), ("client.py", CLIENT)]);
        let (a, b) = query.split_once(' ').unwrap();
        for q in [query, &format!("{b} {a}")] {
            let page = search(&root, q, &[], "definitions");
            assert!(page.contains("+ 31") && page.contains("- 31"), "{page}");
            assert!(!page.contains("client.py"), "{page}");
        }
    }
}

#[test]
fn isolated_names_or_ambiguous_overloads_preserve_lexical_evidence() {
    for src in [
        "class Sender:
    def encode(self): return 1
class Receiver:
    def decode(self): return 2
",
        "def encode(): return decode()
def encode(): return 2
def decode(): return 3
",
        "class Codec:
    def encode(self): return 1
    def encode(self): return 2
    def decode(self): return 3
",
        "def encode(): return 'decode'
",
    ] {
        let root = fixture(&[("codec.py", src), ("client.py", CLIENT)]);
        let page = search(&root, "encode decode", &[], "lexical");
        assert!(page.contains("client.py"), "{page}");
    }
}

#[test]
fn test_only_pairs_do_not_displace_production_references() {
    let rust = "struct Codec;
#[cfg(test)]
impl Codec {
    fn encode(&self, v: i32) -> i32 { v + 31 }
    fn decode(&self, v: i32) -> i32 { v - 31 }
}
";
    for test in [("test_codec.py", CODEC), ("lib.rs", rust)] {
        let root = fixture(&[test, ("client.py", CLIENT)]);
        let page = search(&root, "encode decode", &[], "lexical");
        assert!(
            page.contains("client.py") && !page.contains("+ 31"),
            "{page}"
        );
    }
}

#[test]
fn lexical_override_and_single_result_limit_disable_pair_selection() {
    let root = fixture(&[("codec.py", CODEC), ("client.py", CLIENT)]);
    let page = search(
        &root,
        "encode decode",
        &["--reranker", "lexical"],
        "lexical",
    );
    assert!(page.contains("client.py"), "{page}");
    search(&root, "encode decode", &["--max-results", "1"], "lexical");
}

#[test]
fn the_following_page_can_recover_a_caller_without_repeating_siblings() {
    let root = fixture(&[("codec.py", CODEC), ("client.py", CLIENT)]);
    let flags = ["--session", "siblings"];
    let first = search(&root, "encode decode", &flags, "definitions");
    assert!(
        first.contains("codec.py") && !first.contains("client.py"),
        "{first}"
    );
    let next = search(&root, "encode decode", &flags, "lexical");
    assert!(
        next.contains("client.py") && !next.contains("codec.py"),
        "{next}"
    );
}

#[test]
fn large_first_body_is_compacted_to_leave_room_for_its_sibling() {
    let source = CODEC.replace(
        "        return value +",
        &format!(
            "{}        return value +",
            "        value += 1\n".repeat(180)
        ),
    );
    let root = fixture(&[("codec.py", &source)]);
    let page = search(
        &root,
        "encode decode",
        &["--max-tokens", "500"],
        "definitions",
    );
    assert!(
        page.contains("def encode") && page.contains("def decode"),
        "{page}"
    );
    assert!(
        page.contains("- 31")
            && page.contains("lines omitted")
            && page.matches("value += 1").count() < 90,
        "{page}"
    );
}

#[test]
fn two_compacted_declarations_still_advance_the_session() {
    let source = CODEC.replace(
        "        return value",
        &format!("{}        return value", "        value += 1\n".repeat(180)),
    );
    let root = fixture(&[("codec.py", &source), ("client.py", CLIENT)]);
    let flags = ["--session", "both", "--max-tokens", "500"];
    let first = search(&root, "encode decode", &flags, "definitions");
    assert!(
        first.contains("def encode")
            && first.contains("def decode")
            && first.matches("value += 1").count() < 90,
        "{first}"
    );
    let next = search(&root, "encode decode", &flags, "lexical");
    assert!(next.contains("client.py"), "{next}");
}

#[test]
fn independent_objects_and_unrelated_top_level_functions_do_not_form_pairs() {
    for src in [
        "const left = {\n encode(v) { return v; }\n};\nconst right = {\n decode(v) { return v; }\n};",
        "function encode(v) { return v; }\nfunction decode(v) { return v; }",
    ] {
        let root = fixture(&[("codec.js", src), ("client.py", CLIENT)]);
        search(&root, "encode decode", &[], "lexical");
    }
}

#[test]
fn parameterless_methods_with_whitespace_are_candidates() {
    let root = fixture(&[(
        "worker.rb",
        "class Worker
  def\topen
    @work.start
  end
  def close
    @work.stop
  end
end
",
    )]);
    let page = search(&root, "open close", &[], "definitions");
    assert!(
        page.contains("@work.start") && page.contains("@work.stop"),
        "{page}"
    );
}

#[test]
fn only_verified_unmodified_overloads_count_as_one_method() {
    for (guard, extra, route) in [
        ("from typing import TypeGuard", "", "definitions"),
        ("from other import typing as unrelated", "", "definitions"),
        ("import typing as unrelated", "", "definitions"),
        ("import typing.extra", "", "lexical"),
        ("import other as typing", "", "lexical"),
        ("from other import replacement as typing", "", "lexical"),
        ("from other import *", "", "lexical"),
        (
            "from typing import TypeGuard",
            "    encode = replacement",
            "lexical",
        ),
    ] {
        let src = format!(
            "import typing
if flag:
    {guard}
class Codec:
    @typing.overload
    def encode(self, v: int) -> int: ...
    @typing.overload
    def encode(self, v: str) -> str: ...
    def encode(self, v):
        return v + 31
    def decode(self, v):
        return v - 31
{extra}
"
        );
        let root = fixture(&[("codec.py", &src), ("client.py", CLIENT)]);
        let page = search(&root, "encode decode", &[], route);
        if route == "definitions" {
            assert!(page.contains("+ 31") && page.contains("- 31"), "{page}");
        }
    }
}

#[test]
fn dropped_keyword_can_name_a_verified_sibling_only() {
    let source = "class Feed
  def start
    @current = []
  end
  def each(&visitor)
    @current.each(&visitor)
  end
end\n";
    let root = fixture(&[("feed.rb", source)]);
    for query in ["start each", "each start"] {
        let page = search(&root, query, &[], "definitions");
        assert!(
            page.contains("@current = []") && page.contains("@current.each"),
            "{page}"
        );
    }
    let split = source.replace("  def each", "end\nclass Other\n  def each");
    let root = fixture(&[("feed.rb", &split)]);
    search(&root, "start each", &[], "lexical");
}

#[test]
fn both_requested_methods_and_the_state_change_are_visible() {
    let src = "package service
type Group struct { handler int }
func (q *Group) With() {
    if q.handler == 0 {
        q.setup()
    }
}
func (q *Group) Start() {
    q.With()
}
func (s *Group) setup() {
    s.handler = 33
}
";
    let root = fixture(&[("group.go", src)]);
    let page = search(&root, "With Start", &["--session", "first"], "definitions");
    assert!(
        page.contains("q.setup()") && page.contains("s.handler = 33"),
        "{page}"
    );
}

#[test]
fn an_omitted_common_method_can_be_recovered_in_an_admitted_sibling_file() {
    let root = fixture(&[
        ("lookup.py", "def build_index(stream):\n    return stream + 35\n"),
        ("table.py", "builder = 'build_index'\nclass Table:\n    def map(self, row):\n        return row + 701\n"),
    ]);
    for query in ["map build_index", "build_index map"] {
        let page = search(&root, query, &[], "definitions");
        assert!(
            page.contains("stream + 35") && page.contains("row + 701"),
            "{page}"
        );
        let one = search(&root, query, &["--max-results", "1"], "definitions");
        assert!(!one.contains("row + 701"), "{one}");
    }
    let page = search(
        &root,
        "map build_index",
        &["--session", "fresh"],
        "definitions",
    );
    assert!(page.contains("row + 701"), "{page}");
}

#[test]
fn an_ordinary_input_or_ambiguous_method_does_not_select_a_namesake() {
    for (code, path, extra) in [
        ("list(map(int, stream))", "table.py", ""),
        (
            "stream + 35",
            "table.py",
            "class Another:\n    def map(self, row): return 509\n",
        ),
        ("stream + 35", "table#note.py", ""),
    ] {
        let root = fixture(&[
            ("lookup.py", &format!("def build_index(stream):\n    return {code}\n")),
            (path, &format!("builder = 'build_index'\nclass Table:\n    def map(self, row):\n        return row + 701\n{extra}")),
        ]);
        let page = search(&root, "map build_index", &[], "definitions");
        assert!(!page.contains("701") && !page.contains("509"), "{page}");
    }
}

#[test]
fn a_stem_that_is_absent_from_the_name_can_hide_a_second_declaration() {
    let root = fixture(&[("batch.go", "package batch\nfunc Apply(x int) int {return x + 701}\nfunc OverApply(x int) int {return x + 35}\n")]);
    let page = search(&root, "Apply OverApply", &[], "definitions");
    assert!(
        page.contains("x + 701") && page.contains("x + 35"),
        "{page}"
    );
}
