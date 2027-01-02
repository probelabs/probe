use std::{fs, io, path::Path, process::Command};

fn fixture() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("router.py"),
        "class Router:\n    def route(self):\n        return self.accept()\n\n    def accept(self):\n        return 1\n",
    )
    .unwrap();
    root
}

fn command(root: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_probe"));
    cmd.current_dir(root)
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(args);
    cmd
}

fn closed_stdout(root: &Path, args: &[&str]) {
    // Close the reader before spawning so even a single write fails reliably.
    let (reader, writer) = io::pipe().unwrap();
    drop(reader);
    let out = command(root, args).stdout(writer).output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?} {:?} {stderr}", out.status);
    assert!(!stderr.contains("panicked"), "{args:?} {stderr}");
    assert!(
        !stderr.contains("Error writing stdout"),
        "{args:?} {stderr}"
    );
}

#[test]
fn early_reader_exit_is_quiet_for_cli_output() {
    let root = fixture();
    for args in [
        &["search", "Router", "."][..],
        &["search", "Router route", "router.py", "--graph"],
        &["symbols", "router.py", "-o", "json"],
        &["extract", "router.py:1-3", "--bounded-lines", "-o", "json"],
        &["query", "self.accept()", ".", "-l", "python", "-o", "json"],
    ] {
        closed_stdout(root.path(), args);
    }
}

#[test]
fn interrupted_outline_is_available_on_retry() {
    let root = fixture();
    // This format has no CLI header. The write must fail in the renderer.
    let args = [
        "search",
        "Router",
        ".",
        "--session",
        "interrupted",
        "--format",
        "outline-xml",
    ];
    closed_stdout(root.path(), &args);
    let retry = command(root.path(), &args).output().unwrap();
    assert!(retry.status.success(), "{retry:?}");
    let body = String::from_utf8(retry.stdout).unwrap();
    assert!(body.contains("class Router"), "{body}");
    let next = command(root.path(), &args).output().unwrap();
    assert!(next.status.success(), "{next:?}");
    let body = String::from_utf8(next.stdout).unwrap();
    assert!(!body.contains("class Router"), "{body}");
}

#[cfg(target_os = "linux")]
#[test]
fn other_stdout_errors_still_fail() {
    let root = fixture();
    let full = fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();
    let out = command(root.path(), &["search", "Router", "."])
        .stdout(full)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Error writing stdout"), "{stderr}");
}
