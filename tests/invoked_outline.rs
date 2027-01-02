use std::process::Command;

fn search(name: &str, code: &str, format: &str, limits: &[&str]) -> String {
    search_files(&[(name, code)], format, limits)
}

fn search_files(files: &[(&str, &str)], format: &str, limits: &[&str]) -> String {
    search_query(files, "epoch batch frames packet", format, limits)
}

fn search_query(files: &[(&str, &str)], query: &str, format: &str, limits: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (name, code) in files {
        std::fs::write(dir.path().join(name), code).unwrap();
    }
    let result = Command::new(env!("CARGO_BIN_EXE_probe"))
        .args(["search", query])
        .arg(dir.path())
        .args(["--format", format])
        .args(limits)
        .env("NO_COLOR", "1")
        .env("HOME", dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env("RAYON_NUM_THREADS", "2")
        .output()
        .unwrap();
    assert!(result.status.success(), "{:?}", result);
    String::from_utf8(result.stdout).unwrap()
}

// Large enough that the ordinary lexical outline keeps the signature and
// outer guards but compacts away the individual branches.
fn python(caller: &str, branches: usize) -> String {
    let mut code =
        "def unpack_packet(value):\n    if value == 0:\n        return None\n".to_owned();
    for i in 1..=branches {
        code.push_str(&format!(
            "    elif value == {i}:\n        return {}\n",
            730 + i
        ));
    }
    format!("{code}    return value\n\ndef unused():\n    return 900\n\n{caller}\n")
}

const CALL: &str =
    "def next_item(value):\n    # synchronize epoch\n    return unpack_packet(value)";

#[test]
fn visible_direct_call_completes_only_the_selected_small_decision() {
    let code = python(CALL, 11);
    for format in ["outline", "outline-xml"] {
        let out = search("parser.py", &code, format, &[]);
        assert!(out.contains("return unpack_packet(value)"), "{out}");
        assert!(out.contains("elif value == 1:"), "{out}");
        assert_eq!(out.matches("return 731").count(), 1, "{out}");
        assert!(!out.contains("return 900"), "{out}");
    }
    let large = search("parser.py", &python(CALL, 40), "outline", &[]);
    assert!(large.contains("return unpack_packet(value)"), "{large}");
    assert!(!large.contains("return 731"), "{large}");
}

#[test]
fn shadowing_and_non_calls_leave_the_body_compact() {
    for caller in [
        CALL.replace("next_item(value)", "next_item(value, unpack_packet)"),
        CALL.replace("return unpack_packet", "return other.unpack_packet"),
        CALL.replace("return unpack_packet(value)", "return unpack_packet"),
        CALL.replace(
            "return unpack_packet(value)",
            "return unpack_packet(\n        value\n    )",
        ),
        format!("{CALL}\n\ndef unpack_packet(value):\n    return value"),
        CALL.replace(
            "return unpack_packet(value)",
            "# unpack_packet(value)\n    return value",
        ),
    ] {
        let out = search("parser.py", &python(&caller, 11), "outline", &[]);
        assert!(out.contains("def unpack_packet(value)"), "{out}");
        assert!(!out.contains("return 731"), "{out}");
    }
}

#[test]
fn extra_body_never_displaces_context_in_a_later_file() {
    let code = python(&CALL.replace("epoch", "epoch batch"), 11);
    // The second hit is one return statement. Its enclosing signature is
    // added by the outline renderer and must still fit after the first file.
    let other = format!(
        "class Data:\n    def first(self):\n        return 1\n    def second(self):\n        return 2\n    def synchronize(self, value, opt=\"{}\"):\n        return \"epoch-available\"\n",
        "abcdefghijklmnopqrstuvwxyz".repeat(6)
    );
    let files = [("parser.py", code.as_str()), ("other.py", other.as_str())];
    for (limits, expect_body) in [
        (["--max-bytes", "700"], false),
        (["--max-tokens", "220"], false),
        (["--max-bytes", "950"], true),
    ] {
        let out = search_files(&files, "outline", &limits);
        assert!(out.contains("return unpack_packet(value)"), "{out}");
        assert!(out.contains("def synchronize("), "{out}");
        assert!(out.contains("epoch-available"), "{out}");
        assert!(!out.contains("outline budget"), "{out}");
        assert_eq!(out.contains("return 731"), expect_body, "{out}");
    }
}

const RUST: &str = r#"
pub struct Feed<'a> {
    items: &'a [u32],
    offset: usize,
}

impl<'a> Feed<'a> {
    fn unpack_packet(&self, value: u32) -> Option<u32> {
        let mut temp = value;
        loop {
            match temp {
                0 => return None,
                1 => return Some(self.offset as u32),
                2 => {
                    if self.offset > 9 {
                        return Some(731);
                    }
                    temp -= 1;
                }
                3 => {
                    temp = 4;
                }
                4 => return Some(11),
                5 => return Some(17),
                6 => return Some(21),
                _ => break,
            }
        }
        if temp > 10 {
            return Some(80);
        }
        Some(temp)
    }

    fn advance(&mut self) {
        // synchronize epoch
        self.offset += 1;
    }
}

fn unused() -> u32 {
    77
}

impl Iterator for Feed<'_> {
    type Item = u32;
    fn next(&mut self) -> Option<Self::Item> {
        if self.offset >= self.items.len() {
            return None;
        }
        let value = self.items[self.offset];
        self.advance();
        self.unpack_packet(value)
    }
}
"#;

#[test]
fn receiver_must_match_across_implementation_blocks() {
    let out = search("parser.rs", RUST, "outline", &[]);
    assert!(out.contains("self.unpack_packet(value)"), "{out}");
    assert!(out.contains("if self.offset > 9"), "{out}");
    assert!(out.contains("return Some(731)"), "{out}");
    let other = RUST.replace("Iterator for Feed", "Iterator for Other");
    let out = search("parser.rs", &other, "outline", &[]);
    assert!(out.contains("self.unpack_packet(value)"), "{out}");
    assert!(!out.contains("return Some(731)"), "{out}");
}

#[test]
fn rust_duplicates_only_conflict_on_the_same_receiver() {
    for (owner, expected) in [("Other", true), ("Feed<'_>", false)] {
        let code = format!("{RUST}\nimpl {owner} {{\n    fn unpack_packet(&self, v: u32) -> Option<u32> {{ Some(v) }}\n}}\n");
        let out = search("parser.rs", &code, "outline", &[]);
        assert!(out.contains("self.unpack_packet(value)"), "{out}");
        assert_eq!(out.contains("return Some(731)"), expected, "{out}");
    }
}

#[test]
fn named_export_functions_respect_module_scope_and_shadowing() {
    let mut code = String::from("export function unpackPacket(value) {\n");
    for i in 1..=8 {
        code.push_str(&format!(
            "    if (value == {i}) {{\n        return {};\n    }}\n",
            730 + i
        ));
    }
    code.push_str("    return value;\n}\n\nexport function next(value) {\n    // synchronize epoch\n    return unpackPacket(value);\n}\n");
    for name in ["parser.js", "parser.ts"] {
        let out = search(name, &code, "outline", &[]);
        assert!(out.contains("return unpackPacket(value)"), "{out}");
        assert!(out.contains("return 731"), "{out}");
        let shadowed = code.replace("next(value)", "next(value, unpackPacket)");
        let out = search(name, &shadowed, "outline", &[]);
        assert!(!out.contains("return 731"), "{out}");
    }
}

#[test]
fn a_single_compound_identifier_does_not_open_a_partial_name_match() {
    let code = python(CALL, 11);
    for format in ["outline", "outline-xml"] {
        let out = search_query(&[("parser.py", &code)], "epoch_packet", format, &[]);
        assert!(
            out.contains("def unpack_packet") && out.contains("return unpack_packet(value)"),
            "{out}"
        );
        assert!(!out.contains("return 731"), "{out}");
    }
}

#[test]
fn two_quoted_names_reveal_selected_short_bodies_without_displacing_later_files() {
    let files = [
        ("emit.js", "export function emitValue(reader) {\n  const result = reader.read()\n  if (result > 1) {\n    return result + 56789\n  }\n  return result\n}\n"),
        ("prepare.js", "const prepareValue = (reader) => {\n  const result = reader.peek()\n  if (result > 1) {\n    return result - 56789\n  }\n  return result\n}\nmodule.exports = { prepareValue }\n")
    ];
    let query = r#""emitValue" "prepareValue""#;
    for format in ["outline", "outline-xml"] {
        let out = search_query(&files, query, format, &[]);
        assert_eq!(out.matches("56789").count(), 2, "{out}");
        assert!(!out.contains("called from"), "{out}");
    }
    let both = format!("{}\n{}", files[0].1, files[1].1);
    let together = search_query(&[("both.js", &both)], query, "outline", &[]);
    assert_eq!(together.matches("56789").count(), 2, "{together}");
    // The two complete bodies cost 76 tokens and 255 source bytes. Exercise
    // both sides of the token boundary without losing the second file.
    for (flag, cap, metric, bodies) in [
        ("--max-tokens", 75, "Total tokens returned: ", 1),
        ("--max-tokens", 80, "Total tokens returned: ", 2),
        ("--max-bytes", 280, "Total bytes returned: ", 2),
    ] {
        let out = search_query(&files, query, "outline", &[flag, &cap.to_string()]);
        assert!(
            out.contains("emit.js") && out.contains("prepare.js"),
            "{out}"
        );
        assert_eq!(out.matches("56789").count(), bodies, "{out}");
        let cost: usize = out
            .lines()
            .find_map(|line| line.strip_prefix(metric))
            .unwrap()
            .parse()
            .unwrap();
        assert!(cost <= cap, "{out}");
    }
    let solo = search_query(&files, r#""emitValue""#, "outline", &[]);
    assert!(
        solo.contains("Implementation") && solo.contains("+ 56789"),
        "{solo}"
    );
    assert!(!solo.contains("prepare.js"), "{solo}");
}

#[test]
fn show_the_named_assignment_and_leave_later_callers_visible() {
    let src = "module.exports = function normalize(value) {
  let current = value;
  if (value > 7) {
    current = 17;
  } else {
    current = 31;
  }
  return current;
};";
    let caller = "const normalize = require('./math');\nfunction use(value) { return normalize(value + 1); }";
    let question = [
        "--question",
        "How does normalize handle values above seven?",
    ];
    let long = src.replace("current = 17;", &"current = 17;\n".repeat(40));
    let files = [("math.js", src), ("use.js", caller)];
    for format in ["outline", "outline-xml"] {
        for extra in [&[][..], &question[..]] {
            for limits in [&[][..], &["--max-tokens", "2000"][..]] {
                let out = search_query(&files, "normalize", format, &[limits, extra].concat());
                assert_eq!(out.matches("current = 17;").count(), 1, "{out}");
                assert_eq!(out.matches("current = 31;").count(), 1, "{out}");
                assert!(out.contains("normalize(value + 1)"), "{out}");
            }
            let tight = search_query(
                &files,
                "normalize",
                format,
                &[&["--max-tokens", "1999"][..], extra].concat(),
            );
            assert!(tight.contains("normalize(value + 1)"), "{tight}");
            assert!(!tight.contains("current = 17;"), "{tight}");

            let out = search_query(&[("math.js", &long)], "normalize", format, extra);
            assert!(out.contains("function normalize("), "{out}");
            assert!(out.matches("current = 17;").count() < 40, "{out}");
        }
    }
}
