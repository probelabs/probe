//! A visible free call may depend on a module-level import failure.
use std::{fs, process::Command};

fn outline(source: &str, flags: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("labels.py"), source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .args([
            "search",
            "How does format address label choose a fallback for missing native support?",
            ".",
            "--format",
            "outline",
        ])
        .args(flags)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

const POLICY: &str = "try:
    from native import render as show
except ImportError:
    show = portable

def format_address_label(address):
    return show(address)
";

#[test]
fn show_the_import_choice_for_the_visible_call() {
    for alternative in ["show = portable", "from slow import display as show"] {
        let code = POLICY.replace("show = portable", alternative);
        let out = outline(&code, &[]);
        for line in [
            "return show(address)",
            "from native import render as show",
            "except ImportError:",
            alternative,
        ] {
            assert!(out.contains(line), "{out}");
        }
        assert!(!out.contains("called from"), "{out}");
    }
    let limited = outline(POLICY, &["--max-results", "1"]);
    assert!(
        limited.contains("return show(address)") && !limited.contains("show = portable"),
        "{limited}"
    );
}

#[test]
fn a_small_page_keeps_the_visible_calls_resolved_helper() {
    let mut code = POLICY.replace("return show(address)", "return show(normalize(address))");
    code.push_str("\ndef normalize(value):\n    return value.strip()\n");
    for (limit, extra) in [("2", false), ("3", true)] {
        let out = outline(&code, &["--max-results", limit]);
        assert!(out.contains("return value.strip()"), "{out}");
        assert_eq!(out.contains("show = portable"), extra, "{out}");
    }
}

#[test]
fn avoid_guessing_a_fallback_for_a_different_binding() {
    for code in [
        POLICY.replace("label(address)", "label(address, show)"),
        POLICY.replace("return show", "show = custom\n    return show"),
        POLICY.replace("return show", "return client.show"),
        POLICY.replace("show = portable", "other = portable"),
        POLICY.replace("show = portable", "show = portable\n    configure()"),
        format!("{POLICY}\nshow = custom\n"),
        format!("{POLICY}\ndef show(value):\n    return value\n"),
    ] {
        let out = outline(&code, &[]);
        assert!(
            out.contains("def format_address_label(") && !out.contains("except ImportError:"),
            "{out}"
        );
    }
}
