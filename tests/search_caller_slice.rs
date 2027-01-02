//! A large registration function should contribute only a verified use of
//! the two requested operations, with enough source to see when it runs.
use std::{fs, process::Command};

const SOURCE: &str = r#"export function decodePayload(raw) {
  return raw.trim()
}

export function acceptsPayload(payload) {
  return payload.length > 4
}

export function registerHooks(registry) {
  registry.add({
    receive(raw) {
      // FILLER
      if (
        registry.enabled &&
        raw != null
      ) {
        const payload = decodePayload(raw)
        const accepted = acceptsPayload(payload)
        if (!accepted) {
          return null
        }
        return payload
      }
    }
  })
}
"#;

fn outline(source: &str, flags: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    // Exceed the full-body threshold without introducing more search terms.
    fs::write(
        dir.path().join("main.js"),
        source.replace("FILLER", &"x".repeat(8500)),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args([
            "search",
            "How does decodePayload work with acceptsPayload?",
            ".",
            "--format",
            "outline",
            "--session",
            "first",
            "--max-tokens",
            "5000",
        ])
        .args(flags)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let page = String::from_utf8(output.stdout).unwrap();
    assert!(page.contains("return raw.trim()"), "{page}");
    assert!(page.contains("return payload.length > 4"), "{page}");
    assert!(!page.contains("xxxxxxxxxx"), "{page}");
    page
}

#[test]
fn caller_keeps_the_multiline_condition_and_early_exit() {
    let page = outline(SOURCE, &[]);
    for n in [9, 11].into_iter().chain(13..=21) {
        let expected = SOURCE.lines().nth(n - 1).unwrap().trim();
        let count = page
            .lines()
            .filter(|line| {
                line.trim_start()
                    .split_once(char::is_whitespace)
                    .is_some_and(|(number, code)| {
                        number.parse::<usize>() == Ok(n) && code.trim() == expected
                    })
            })
            .count();
        assert_eq!(count, 1, "expected line {n} once in {page}");
    }

    let limited = outline(SOURCE, &["--max-results", "2"]);
    assert!(!limited.contains("receive(raw)"), "{limited}");
}

fn assert_no_caller(source: &str) {
    let page = outline(source, &[]);
    assert!(!page.contains("receive(raw)"), "{source}\n{page}");
    assert!(!page.contains(" = decodePayload(raw)"), "{source}\n{page}");
}

#[test]
fn callback_must_not_capture_a_replacement_for_either_operation() {
    for local in [
        "const acceptsPayload = registry.allowAny",
        "const {decodePayload} = registry",
    ] {
        assert_no_caller(&SOURCE.replace("registry.add({", &format!("{local}\n  registry.add({{")));
    }
    for update in [
        "decodePayload = trustEverything",
        "if (debug) acceptsPayload = allowEverything",
        "function configure() { decodePayload = identity }",
    ] {
        assert_no_caller(&format!("{SOURCE}\n{update}\n"));
    }
}

#[test]
fn shared_inputs_overwrites_and_ambiguous_uses_do_not_prove_a_flow() {
    assert_no_caller(&SOURCE.replace("= acceptsPayload(payload)", "= acceptsPayload(raw)"));
    assert_no_caller(&SOURCE.replace("const payload =", "let payload =").replace(
        "= acceptsPayload(payload)",
        "= acceptsPayload((payload = raw), payload)",
    ));
    assert_no_caller(&SOURCE.replace(
        "return payload\n",
        "const other = decodePayload(raw)\n        return acceptsPayload(other)\n",
    ));
}

#[test]
fn nested_test_registration_does_not_supply_production_context() {
    assert_no_caller(&SOURCE.replace("registry.add({", "expect({"));
}
