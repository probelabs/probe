//! Distinguish requests for two APIs in a particular module from lookups
//! for their declarations. Exercise the default command including outlines.
use std::{fs, process::Command};

fn search(files: &[(&str, &str)], query: &str, args: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for &(name, src) in files {
        let path = dir.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, src).unwrap();
    }
    let result = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env("HOME", dir.path())
        .args(["search", query, "."])
        .args(args)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    String::from_utf8(result.stdout).unwrap()
}

const DEFS: &str =
    "def read_chunk(block):\n    return block\ndef write_chunk(data):\n    return data\n";
const USES: &str =
    "def fetch():\n    return read_chunk(17)\ndef commit():\n    return write_chunk(82)\n";
const QUERY: &str = "worker read_chunk write_chunk";

#[test]
fn select_the_callers_in_one_literal_scope() {
    for file in ["worker.py", "worker/tasks.py"] {
        let text = search(&[("impl.py", DEFS), (file, USES)], QUERY, &[]);
        assert!(
            text.contains("read_chunk(17)") && text.contains("write_chunk(82)"),
            "{text}"
        );
        assert!(!text.contains("impl.py"), "{text}");
    }
    let rust=search(&[
        ("impl.rs","pub fn read_chunk(block:i32)->i32 {block}\npub fn write_chunk(data:i32)->i32 {data}\n"),
        ("worker.rs","fn fetch() -> i32 { c.read_chunk(17) }\nfn commit() -> i32 { c.write_chunk(82) }\n")],QUERY,&[]);
    assert!(
        rust.contains("c.read_chunk(17)") && rust.contains("c.write_chunk(82)"),
        "{rust}"
    );
}

#[test]
fn lexical_hints_are_not_a_scope_filter() {
    let files = [("impl.py", DEFS), ("worker.py", USES)];
    for (q, options) in [
        ("read_chunk write_chunk", &[][..]),
        ("unrelated read_chunk write_chunk", &[]),
        (QUERY, &["--max-results", "1"]),
    ] {
        let text = search(&files, q, options);
        assert!(text.contains("impl.py"), "{text}");
    }
}

#[test]
fn ambiguous_or_incomplete_calls_preserve_the_definition() {
    for src in [
        "def fetch(): return read_chunk(17)\n# write_chunk(82)\n",
        "def fetch(): return read_chunk(17)\ndef commit(): return 'write_chunk(82)'\n",
        "def fetch(): return read_chunk(17)\ndef commit(): return write_chunk\n",
        "def fetch(): return read_chunk(17) + read_chunk(19)\ndef commit(): return write_chunk(82)\n",
    ]{
        let text=search(&[("impl.py",DEFS),("worker.py",src)],QUERY,&[]);
        assert!(text.contains("impl.py"),"{text}");
    }
    let text = search(
        &[
            ("impl.py", DEFS),
            ("local/worker.py", USES),
            ("remote/worker.py", USES),
        ],
        QUERY,
        &[],
    );
    assert!(text.contains("impl.py"), "{text}");
}

#[test]
fn a_module_can_contain_both_declarations_and_consumers() {
    let text = search(
        &[("worker/api.py", DEFS), ("worker/tasks.py", USES)],
        QUERY,
        &[],
    );
    assert!(
        text.contains("api.py") && text.contains("def read_chunk"),
        "{text}"
    );
    let text = search(&[("worker.py", &format!("{DEFS}{USES}"))], QUERY, &[]);
    assert!(text.contains("def read_chunk"), "{text}");
    let text = search(
        &[
            ("impl.py", DEFS),
            ("worker/a.py", USES),
            ("worker/b.py", USES),
        ],
        QUERY,
        &[],
    );
    assert!(text.contains("impl.py"), "{text}");
}

#[test]
fn directory_members_without_operation_names_do_not_create_ambiguity() {
    let text = search(
        &[
            ("impl.py", DEFS),
            ("worker/tasks.py", USES),
            ("worker/settings.py", "DEFAULT = 0\n"),
        ],
        QUERY,
        &[],
    );
    assert!(
        text.contains("read_chunk(17)") && text.contains("write_chunk(82)"),
        "{text}"
    );
}

const API: &str = "def encode(value):\n    return pack(value, 21)\ndef decode(data):\n    return unpack(data, 21)\n";
const FLOW: &str =
    "def process(value):\n    packet = other.encode(value)\n    return other.decode(packet)\n";
const REQUEST: &str = "codec encode decode";

#[test]
fn recover_a_short_branch_from_a_long_caller_and_keep_the_guard() {
    let src=format!("def store(item):\n{}    if locked(item):\n        return None\n    else:\n        data = remote.encode(item)\n        obj = remote.decode(data)\n        memo[item] = obj\n", "    warm_up()\n".repeat(40));
    for file in ["codec.py", "codec/store.py"] {
        let text = search(&[("api.py", API), (file, &src)], REQUEST, &[]);
        for row in [
            "def store(item):",
            "if locked(item):",
            "remote.encode(item)",
            "remote.decode(data)",
            "memo[item] = obj",
        ] {
            assert_eq!(text.matches(row).count(), 1, "{text}");
        }
        assert!(!text.contains("warm_up()"), "{text}");
    }
}

#[test]
fn an_explicit_declaration_in_the_same_scope_survives_an_unrelated_caller() {
    let same = format!("{API}{FLOW}def codec_encode_decode():\n    return 71\n");
    for files in [
        vec![("codec.py", same.as_str())],
        vec![("codec/api.py", API), ("codec/store.py", FLOW)],
    ] {
        let text = search(&files, REQUEST, &[]);
        assert!(
            text.contains("def encode(")
                || text.contains("def decode(")
                || text.contains("def codec_encode_decode("),
            "{text}"
        );
    }
}

#[test]
fn a_single_scoped_caller_requires_real_invocations_in_one_body() {
    for src in [
        "def process(value):\n    @other.encode(value)\n    def callback(): pass\n    return other.decode(value)\n",
        "def process(data=other.encode()):\n    return other.decode(data)\n",
        "def process(value):\n    f = lambda: other.encode(value)\n    return other.decode(f())\n",
        "def process(value):\n    packet = 'other.encode(value)'\n    return other.decode(packet)\n",
        "def process(value):\n    packet = other.decode(value)\n    return other.encode(packet)\n",
    ] {
        let text=search(&[("api.py",API),("codec.py",src)],REQUEST,&[]);
        assert!(text.contains("api.py"),"{text}");
    }
    let text = search(
        &[("api.py", API), ("codec/a.py", FLOW), ("codec/b.py", FLOW)],
        REQUEST,
        &[],
    );
    assert!(text.contains("api.py"), "{text}");
}

#[test]
fn two_callers_survive_even_if_only_one_is_short() {
    let src=format!("{FLOW}\ndef publish(value):\n{}    packet = broker.encode(value)\n    return broker.decode(packet)\n", "    warm_up()\n".repeat(80));
    let files = [("api.py", API), ("codec.py", src.as_str())];
    let text = search(&files, REQUEST, &[]);
    for row in [
        "other.encode(value)",
        "other.decode(packet)",
        "broker.encode(value)",
        "broker.decode(packet)",
    ] {
        assert_eq!(text.matches(row).count(), 1, "{text}");
    }
    assert!(!text.contains("warm_up()"), "{text}");
    let limited = search(&files, REQUEST, &["--max-results", "1"]);
    assert!(limited.contains("api.py"), "{limited}");
}

#[test]
fn the_input_to_the_loop_is_part_of_the_decision() {
    let src = format!("function process(value, ready) {{\n{}    let modes = [];\n    if (ready) {{\n        modes = [value];\n    }}\n    while (modes.length) {{\n        const data = current.encode(modes.pop());\n        send(current.decode(data));\n    }}\n}}\n", "    warmUp();\n".repeat(65));
    let text = search(
        &[
            ("codec.js", &src),
            (
                "helpers.js",
                "function encode(x) { return x; }\nfunction decode(x) { return x; }\n",
            ),
        ],
        REQUEST,
        &[],
    );
    assert!(
        text.contains("modes = [value]")
            && text.contains("current.encode(")
            && text.contains("current.decode("),
        "{text}"
    );
    assert!(!text.contains("warmUp();"), "{text}");
}

#[test]
fn local_bindings_missing_from_the_ranked_pool_are_not_hidden_by_a_caller() {
    for defs in [
        "def make():\n    def encode(v): return v * 71\n    def decode(v): return v // 71\n    return encode, decode\n",
        "encode = lambda v: v * 71\ndecode = lambda v: v // 71\n",
    ] {
        let text = search(&[("codec.py", &format!("{defs}{FLOW}"))], REQUEST, &[]);
        assert!(text.contains("71"),"{text}");
    }
}
