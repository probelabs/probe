use std::process::Command;

fn search(field: &str, flags: &[&str]) -> String {
    let root = tempfile::tempdir().unwrap();
    let driver = format!(
        r#"package queue
type channel struct {{
    {field}
    live bool
}}

func (q *channel) Enqueue(item int) bool {{
    if q.isPaused() {{
        return false
    }}
    return q.live
}}

func (q *channel) Dequeue() bool {{
    if q.isPaused() {{
        return false
    }}
    return q.live
}}
"#
    );
    std::fs::write(root.path().join("queue.go"), driver).unwrap();
    for (name, value) in [("gate", 781), ("peer", 782)] {
        let src = format!(
            r#"package queue
type {name} struct {{ count int }}

func (g *{name}) isPaused() bool {{
    return g.count > {value}
}}
"#
        );
        std::fs::write(root.path().join(format!("{name}.go")), src).unwrap();
    }
    run(&root, "channel isPaused Enqueue Dequeue", flags)
}

fn run(root: &tempfile::TempDir, query: &str, flags: &[&str]) -> String {
    let result = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root.path())
        .args(["search", query, ".", "--format", "outline"])
        .args(flags)
        .env("HOME", root.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn only_the_embedded_receiver_is_related() {
    let out = search("*gate", &[]);
    assert!(out.contains("if q.isPaused()"), "{out}");
    assert!(
        out.lines()
            .any(|line| line.split_whitespace().next() == Some("5")
                && line.ends_with("return g.count > 781")),
        "{out}"
    );
    assert!(!out.contains("return g.count > 782"), "{out}");
}

#[test]
fn named_fields_do_not_promote_methods() {
    let out = search("hidden *gate", &[]);
    assert!(out.contains("if q.isPaused()"), "{out}");
    assert!(!out.contains("return g.count"), "{out}");
}

#[test]
fn a_full_page_keeps_the_requested_caller() {
    let out = search("*gate", &["--max-results", "1"]);
    assert!(out.contains("if q.isPaused()"), "{out}");
    assert!(!out.contains("return g.count"), "{out}");
}

#[test]
fn a_visible_factory_and_an_actual_method_use_are_both_required() {
    for (use_site, expected) in [
        ("entry.resolve(env)", true),
        (r#""entry.resolve(env)""#, false),
    ] {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("main.py"),
            format!(
                r#"from tokens import parse_tokens
def resolve_tokens(values, env):
    for entry in parse_tokens(values):
        return {use_site}
"#
            ),
        )
        .unwrap();
        std::fs::write(
            root.path().join("tokens.py"),
            r#"class Token:
    def resolve(self, env):
        return env.get(self.key, "missing")

def parse_tokens(values):
    for v in values:
        if v:
            yield Token(v)
"#,
        )
        .unwrap();
        let out = run(&root, "resolve_tokens parse_tokens resolve", &[]);
        assert!(out.contains("yield Token(v)"), "{out}");
        assert_eq!(out.contains("return env.get(self.key"), expected, "{out}");
        if expected {
            assert!(out.contains("Related definition"), "{out}");
        }
    }
}

#[test]
fn repeated_imported_calls_require_a_local_export_path() {
    for (module, expected) in [
        ("./exports", true),
        ("external", false),
        ("./unrelated", false),
        ("./shadowed", false),
    ] {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("policy.ts"),
            format!(
                r#"import {{ writePacket }} from "{module}"
export function sendPackets(items: string[]) {{
    for (const item of items) {{
        writePacket(item)
    }}
    writePacket("done")
}}
"#
            ),
        )
        .unwrap();
        std::fs::write(
            root.path().join("wire.ts"),
            r#"export function writePacket(key: string) {
    console.log("unique_wire", key)
}
"#,
        )
        .unwrap();
        std::fs::write(root.path().join("exports.ts"), "export * from './wire'\n").unwrap();
        std::fs::write(
            root.path().join("unrelated.ts"),
            "export * from './other'\n",
        )
        .unwrap();
        std::fs::write(
            root.path().join("shadowed.ts"),
            "export * from './wire'\nexport { replacement as writePacket } from './other'\n",
        )
        .unwrap();
        let out = run(&root, "sendPackets writePacket items", &[]);
        assert!(out.contains("writePacket(item)"), "{out}");
        assert_eq!(out.contains("unique_wire"), expected, "{out}");
    }
}
