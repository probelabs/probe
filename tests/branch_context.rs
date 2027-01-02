use std::process::Command;

fn search(file: &str, code: &str, query: &str, format: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(file);
    std::fs::write(&path, code).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .args(["search", query])
        .arg(&path)
        .args(["--format", format])
        .env("NO_COLOR", "1")
        .env("RAYON_NUM_THREADS", "2")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

const GO: &str = r#"package queue

func (q *Queue) dispatchPacket(frame Packet) int {
    switch {
    case frame.Empty:
        return 12
    case frame.Active && q.opts.AllowRetry:
        if frame.Waiting {
            return 731
        } else {
            return 732
        }
    case frame.Delayed && q.opts.AllowRetry:
        if frame.Waiting {
            return 733
        } else {
            return 734
        }
    case frame.Ready:
        return 2
    }
    return 99
}
"#;

const QUERY: &str = r#""dispatchPacket" "AllowRetry""#;

#[test]
fn named_method_and_case_field_restore_one_hidden_decision() {
    for format in ["outline", "outline-xml"] {
        let out = search("queue.go", GO, QUERY, format);
        assert_eq!(out.matches("return 731").count(), 1, "{out}");
        assert!(out.contains("return 732"), "{out}");
        assert!(out.contains("case frame.Delayed"), "{out}");
        assert!(!out.contains("return 733"), "{out}");
    }
}

#[test]
fn unrelated_owner_single_symbol_and_receiver_are_insufficient() {
    for query in [
        r#""otherPacket" "AllowRetry""#,
        r#""AllowRetry""#,
        r#""dispatchPacket" "opts""#,
    ] {
        let out = search("queue.go", GO, query, "outline");
        assert!(out.contains("case frame.Active"), "{out}");
        assert!(!out.contains("return 731"), "{out}");
    }
}

#[test]
fn only_the_matching_variant_can_restore_its_nested_condition() {
    let padding = (0..36)
        .map(|i| format!("        Mode::Other{i} => {i},\n"))
        .collect::<String>();
    let code = format!(
        r#"fn persist(mode: Mode, value: u32) -> u32 {{
    match mode {{
{padding}        Mode::Delayed => {{
            let cost = if value > 10 {{
                741
            }} else {{
                742
            }};
            return cost;
        }}
        Mode::Rollback => {{
            if value > 4 {{
                return 743;
            }}
            return value;
        }}
    }}
}}
"#
    );
    let out = search("store.rs", &code, r#""save_packet" Delayed"#, "outline");
    assert!(out.contains("741") && out.contains("742"), "{out}");
    assert!(!out.contains("743"), "{out}");

    let large = code.replace(
        "let cost",
        &format!("{}let cost", "let _ = value;\n".repeat(21)),
    );
    let out = search("store.rs", &large, r#""save_packet" Delayed"#, "outline");
    assert!(out.contains("Mode::Delayed"), "{out}");
    assert!(!out.contains("741"), "{out}");
}
