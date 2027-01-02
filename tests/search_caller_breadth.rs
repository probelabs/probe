//! Bare caller outlines prioritize calls while keeping other mentions pageable.
use std::{fs, process::Command};
use tempfile::TempDir;

fn outline(dir: &TempDir, name: &str, budget: usize, flags: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args([
            "search",
            &format!("caller:{name}"),
            ".",
            "--format",
            "outline",
            "--max-tokens",
        ])
        .arg(budget.to_string())
        .args(flags)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let page = String::from_utf8(output.stdout).unwrap();
    let tokens = page
        .lines()
        .find_map(|line| line.strip_prefix("Total tokens returned: "))
        .and_then(|n| n.parse::<usize>().ok());
    assert!(tokens.is_some_and(|n| n <= budget), "{page}");
    page
}

#[test]
fn call_beyond_many_commented_examples_precedes_the_examples() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..96 {
        fs::write(
            dir.path().join(format!("item{i}.js")),
            "function sample(data) {\n  // packFrame(commented)\n  return data;\n}\n",
        )
        .unwrap();
    }
    fs::write(
        dir.path().join("worker.js"),
        "function encode(payload) {\n  return packFrame(payload);\n}\n",
    )
    .unwrap();

    let page = || outline(&dir, "packFrame", 2000, &["--session", "examples"]);
    let first = page();
    assert!(first.contains("return packFrame(payload);"), "{first}");
    assert!(!first.contains("// packFrame(commented)"), "{first}");
    let second = page();
    assert!(second.contains("// packFrame(commented)"), "{second}");
    assert!(!second.contains("return packFrame(payload);"), "{second}");
}

#[test]
fn adjacent_calls_share_their_surrounding_lines_once() {
    let dir = tempfile::tempdir().unwrap();
    let gap = "    poll();\n".repeat(8);
    let mut body = String::from("fn encode_batch() {\n");
    for i in 0..24 {
        body.push_str(&format!(
            "{gap}    begin({i});\n    packFrame({});\n    packFrame({});\n    end({i});\n",
            2 * i,
            2 * i + 1
        ));
    }
    body.push_str("}\n");
    fs::write(dir.path().join("batch.rs"), &body).unwrap();

    let page = outline(&dir, "packFrame", 1024, &[]);
    for line in body
        .lines()
        .map(str::trim)
        .filter(|s| s.ends_with(");") && *s != "poll();")
    {
        assert_eq!(page.matches(line).count(), 1, "{line}\n{page}");
    }
}

#[test]
fn a_deferred_definition_does_not_limit_a_large_caller_to_one_site() {
    let dir = tempfile::tempdir().unwrap();
    let gap = "    poll();\n".repeat(40);
    let mut body = String::from("fn encode_batch() {\n");
    for i in 0..15 {
        body.push_str(&format!(
            "{gap}    begin({i});\n    packFrame({i});\n    end({i});\n"
        ));
    }
    body.push_str("}\n");
    fs::write(dir.path().join("batch.rs"), body).unwrap();
    fs::write(
        dir.path().join("codec.rs"),
        "pub fn packFrame(id: usize) -> usize { id }\n",
    )
    .unwrap();

    let page = outline(&dir, "packFrame", 1024, &[]);
    for i in 0..15 {
        let call = format!("packFrame({i});");
        assert_eq!(page.matches(&call).count(), 1, "{call}\n{page}");
    }
}

#[test]
fn compact_python_calls_keep_neighbors_across_statement_boundaries_once() {
    let dir = tempfile::tempdir().unwrap();
    let gap = "    poll()\n".repeat(37);
    let mut body = String::from("def transmit():\n");
    // Each pair shares a statement that consumes the first call's result.
    for i in 0..4 {
        body.push_str(&format!(
            "{gap}    head{i} = prepare({i})
    first{i} = seal_record(head{i})
    tail{i} = advance(first{i})
    second{i} = seal_record(tail{i})
    emit(second{i})
"
        ));
    }
    fs::write(dir.path().join("writer.py"), &body).unwrap();

    let page = outline(&dir, "seal_record", 512, &[]);
    for line in body
        .lines()
        .skip(1)
        .map(str::trim)
        .filter(|s| *s != "poll()")
    {
        assert_eq!(page.matches(line).count(), 1, "{line}\n{page}");
    }
}

#[test]
fn go_calls_with_explicit_and_inferred_type_arguments_share_a_page() {
    let dir = tempfile::tempdir().unwrap();
    for (file, source) in [
        (
            "encoder.go",
            "package queue\nfunc encodeValue[T any](v T) {}\n",
        ),
        (
            "sender.go",
            "package queue\n\nfunc send(value int) {\n    encodeValue(value)\n}\n",
        ),
        (
            "writer.go",
            "package queue\n\nfunc write(record string) {\n    encodeValue[string](record)\n}\n",
        ),
    ] {
        fs::write(dir.path().join(file), source).unwrap();
    }
    let page = outline(&dir, "encodeValue", 512, &[]);
    assert!(page.contains("encodeValue(value)"), "{page}");
    assert!(page.contains("encodeValue[string](record)"), "{page}");
}

#[test]
fn member_calls_with_optional_access_and_type_arguments_respect_test_exclusions() {
    let dir = tempfile::tempdir().unwrap();
    for (file, source) in [
        (
            "optional.ts",
            "function send(codec: Codec, payload: Packet) {
  return codec.packFrame?.(payload);
}
",
        ),
        (
            "conditional.cs",
            "class Worker {
  byte[] Run(Codec codec, Data msg) {
    return codec?.packFrame<Data>(msg);
  }
}
",
        ),
        (
            "forward.php",
            "<?php
function relay($codec, $input) {
    return $codec?->packFrame($input);
}
",
        ),
        (
            "call.rs",
            "fn forward(codec: Codec, data: Packet) {
    codec.packFrame::<Packet>(data);
}

#[test]
fn encode_sample() {
    packFrame(dummy);
}
",
        ),
        (
            "worker.test.js",
            "function unshipped() {\n  return packFrame(fake);\n}\n",
        ),
        (
            "example.js",
            "function help() {\n  return 'packFrame(text)';\n}\n",
        ),
    ] {
        fs::write(dir.path().join(file), source).unwrap();
    }

    let page = outline(&dir, "packFrame", 2000, &["--session", "production"]);
    let before_string = page.split("'packFrame(text)'").next().unwrap();
    for call in [
        "codec.packFrame?.(payload)",
        "codec?.packFrame<Data>(msg)",
        "$codec?->packFrame($input)",
        "codec.packFrame::<Packet>(data)",
    ] {
        assert!(before_string.contains(call), "{call}\n{page}");
    }
    let with_tests = outline(
        &dir,
        "packFrame",
        2000,
        &["--session", "all", "--allow-tests"],
    );
    for call in ["packFrame(dummy)", "packFrame(fake)"] {
        assert!(!page.contains(call), "{page}");
        assert!(with_tests.contains(call), "{with_tests}");
    }
}

#[test]
fn documentation_remains_searchable_when_there_are_no_calls() {
    let dir = tempfile::tempdir().unwrap();
    let line = "The packFrame(data) operation builds a frame.";
    fs::write(
        dir.path().join("guide.md"),
        format!("# Wire format\n\n{line}\n"),
    )
    .unwrap();
    let page = outline(&dir, "packFrame", 2000, &[]);
    assert!(page.contains(line), "{page}");
}
