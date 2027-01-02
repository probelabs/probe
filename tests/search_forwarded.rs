//! Same-directory pair forwarding should reveal only the verified receiver's dependency.
use std::process::Command;

const WRAPPER: &str = r#"package spool

type Archive struct {
    pending *Buffer
    ready *Buffer
}

func (a *Archive) Enqueue(size int) {
    a.pending.Enqueue(size)
    a.ready.Enqueue(size)
}

func (a *Archive) Occupancy() int {
    x, y := a.pending.Occupancy(), a.ready.Occupancy()
    return x + y
}
"#;

const BUFFER: &str = r#"package spool

type Buffer struct {
    used int
    full bool
}

func (b *Buffer) updateStatus() {
    if b.used >= 4096 {
        b.full = true
    }
}

func (b *Buffer) Enqueue(size int) {
    b.used += size
    b.updateStatus()
}

func (b *Buffer) Occupancy() int {
    return b.used
}
"#;

fn search(wrapper: &str, buffer: &str, options: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("archive.go"), wrapper).unwrap();
    std::fs::write(dir.path().join("buffer.go"), buffer).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .args(["search", "Enqueue Occupancy", "."])
        .args(options)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn both_operations_forward_to_the_displayed_buffer() {
    let first = search(WRAPPER, BUFFER, &[]);
    let (outline, dependencies) = first
        .split_once("Supporting context · local dependencies")
        .unwrap_or_else(|| panic!("{first}"));
    for shown in [
        "a.pending.Enqueue(size)",
        "a.ready.Occupancy()",
        "func (b *Buffer) Enqueue",
        "func (b *Buffer) Occupancy",
    ] {
        assert!(outline.contains(shown), "{first}");
    }
    assert!(dependencies.contains("b.used >= 4096"), "{first}");
    assert_eq!(first.matches("b.used >= 4096").count(), 1);
    for opts in [["--max-results", "1"], ["--max-tokens", "500"]] {
        let page = search(WRAPPER, BUFFER, &opts);
        assert!(
            !page.contains("Supporting context · local dependencies"),
            "{page}"
        );
    }
}

#[test]
fn identical_method_names_do_not_establish_the_field_type() {
    for wrapper in [
        WRAPPER.replace("*Buffer", "*Other"),
        WRAPPER.replace("ready *Buffer", "ready *Mirror"),
        WRAPPER.replace(
            "a.pending.Occupancy(), a.ready.Occupancy()",
            "0, 0 // a.ready.Occupancy()",
        ),
    ] {
        let page = search(&wrapper, BUFFER, &[]);
        assert!(
            page.contains("func (a *Archive) Enqueue")
                && page.contains("func (b *Buffer) Occupancy"),
            "{page}"
        );
        assert!(
            !page
                .split_once("Supporting context · local dependencies")
                .is_some_and(|(_, body)| body.contains("b.used >= 4096")),
            "{page}"
        );
    }
}
