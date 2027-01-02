//! Drive the CLI over an isolated daemon socket, without a language server.
#![cfg(unix)]

use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    os::unix::{
        fs::symlink,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    process::{Command, Output},
    time::{Duration, Instant},
};

const SOURCE: &str = "src/pay.py";
const TARGET: &str = "src/sales ledger.py";
const CALL: &str = "src/pay.py:2";
const CALLER: &str = "def pay(account, ledger):
    note = (\"🧾\", account.credit(3))
    return account.credit(4) + ledger.credit(5)
";
const CODE: &str = "def credit(amount):\n    return amount * 917";

fn project() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap().join("project");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir(root.join(".git")).unwrap();
    fs::write(root.join(SOURCE), CALLER).unwrap();
    fs::write(root.join(TARGET), format!("TAX = 2\n\n{CODE}\n")).unwrap();
    (temp, root)
}

fn extract(root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_probe"));
    cmd.current_dir(root)
        .env("HOME", root)
        .env("PROBE_LSP_SOCKET_PATH", root.join("ipc"))
        .env_remove("PROBE_DEBUG")
        .env_remove("PROBE_SESSION_ID")
        .args(["extract", "--format", "json"]);
    cmd
}

fn definition(root: &Path, at: &str, limit: &str) -> Command {
    let mut cmd = extract(root);
    cmd.args(["--definition", "credit", at, "--max-tokens", limit]);
    cmd
}

fn location(file: &Path, line: u32, column: u32) -> Value {
    json!({
        "uri": url::Url::from_file_path(file).unwrap().as_str(),
        "range": {
            "start": {"line": line, "character": column},
            "end": {"line": line, "character": column + 6},
        }
    })
}

fn receive(stream: &mut UnixStream) -> Value {
    let mut length = [0; 4];
    stream.read_exact(&mut length).unwrap();
    let mut bytes = vec![0; u32::from_be_bytes(length) as usize];
    stream.read_exact(&mut bytes).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn send(stream: &mut UnixStream, message: Value) {
    let bytes = serde_json::to_vec(&message).unwrap();
    stream
        .write_all(&(bytes.len() as u32).to_be_bytes())
        .unwrap();
    stream.write_all(&bytes).unwrap();
}

fn lookup(
    root: &Path,
    cmd: Command,
    locations: Value,
    during_request: impl FnOnce(),
) -> (Value, Output) {
    lookup_with_warnings(
        root,
        cmd,
        locations,
        Value::Null,
        Duration::ZERO,
        during_request,
    )
}

fn lookup_with_warnings(
    root: &Path,
    mut cmd: Command,
    locations: Value,
    warnings: Value,
    delay: Duration,
    during_request: impl FnOnce(),
) -> (Value, Output) {
    let socket = UnixListener::bind(root.join("ipc")).unwrap();
    socket.set_nonblocking(true).unwrap();
    let result = std::thread::scope(|scope| {
        let cli = scope.spawn(move || cmd.output().unwrap());
        let until = Instant::now() + Duration::from_secs(5);
        let mut stream = loop {
            if let Ok((stream, _)) = socket.accept() {
                break stream;
            }
            if cli.is_finished() {
                panic!("CLI exited before lookup: {:?}", cli.join().unwrap());
            }
            assert!(Instant::now() < until, "Timed out waiting for IPC");
            std::thread::sleep(Duration::from_millis(2));
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let hello = receive(&mut stream);
        assert_eq!(hello["type"], "Connect");
        std::thread::sleep(delay);
        send(
            &mut stream,
            json!({"type":"Connected", "daemon_version":"mock", "request_id":hello["client_id"]}),
        );
        let req = receive(&mut stream);
        assert_eq!(req["type"], "LiveDefinition");
        assert_eq!(req["file_path"], root.join(SOURCE).to_str().unwrap());
        during_request();
        send(
            &mut stream,
            json!({"type":"Definition", "locations":locations,"warnings":warnings, "request_id":req["request_id"]}),
        );
        (req, cli.join().unwrap())
    });
    fs::remove_file(root.join("ipc")).unwrap();
    result
}

fn failed(output: Output) {
    assert!(!output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(!String::from_utf8_lossy(&output.stderr).contains("amount * 917"));
}

#[test]
fn utf16_and_explicit_columns_select_the_right_use_site() {
    let (_temp, root) = project();
    let target = location(&root.join(TARGET), 2, 4);
    // The receipt occupies two UTF-16 units. Row three has two calls to credit.
    for (at, line, column) in [(CALL, 2, 27), ("src/pay.py:3:39", 3, 39)] {
        let cmd = definition(&root, at, "256");
        let (req, output) = lookup(&root, cmd, json!([target]), || {});
        assert_eq!(req["line"], line - 1);
        assert_eq!(req["column"], column - 1);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            json!({
                "schema":"probe.definition.v1", "file":SOURCE, "line":line,
                "column":column, "name":"credit",
                "target":{
                    "file":TARGET, "line":3, "column":5, "start":3, "end":4,
                    "code":CODE, "truncated":false
                }
            })
        );
    }
}

#[test]
fn overload_context_keeps_the_exact_position_and_falls_back_within_budget() {
    let (_temp, root) = project();
    let path = root.join("ledger.ts");
    let single = "  credit(value: null): null;";
    let other = format!("  credit(value: [{}]): number;", "number, ".repeat(50));
    fs::write(
        &path,
        format!("interface Ledger {{\n{single}\n{other}\n  debit(): void;\n}}"),
    )
    .unwrap();
    for (limit, end, text) in [
        ("512", 3, format!("{single}\n{other}")),
        ("32", 2, single.to_owned()),
    ] {
        let cmd = definition(&root, CALL, limit);
        let (_, output) = lookup(&root, cmd, json!([location(&path, 1, 2)]), || {});
        assert!(output.status.success(), "{output:?}");
        let json: Value = serde_json::from_slice(&output.stdout).unwrap();
        let target = &json["target"];
        assert_eq!(target["line"], 2);
        assert_eq!(target["start"], 2);
        assert_eq!(target["end"], end);
        assert_eq!(target["code"], text);
        assert_eq!(target["truncated"], false);
    }
}

#[test]
fn ambiguous_or_invalid_sites_fail_before_connecting() {
    let (_temp, root) = project();
    let socket = UnixListener::bind(root.join("ipc")).unwrap();
    socket.set_nonblocking(true).unwrap();
    for at in [
        "src/pay.py:3",
        "src/pay.py:2:0",
        "src/pay.py:2:2",
        "src/pay.py:99",
    ] {
        failed(definition(&root, at, "256").output().unwrap());
        assert!(socket.accept().is_err(), "{at} contacted daemon");
    }
}

#[test]
fn changed_source_and_unusable_or_ambiguous_results_never_return_code() {
    let (_temp, root) = project();
    let path = root.join(TARGET);
    let good = location(&path, 2, 4);
    let other = root.join("other.py");
    fs::copy(&path, &other).unwrap();
    for locations in [
        json!([]),
        json!([location(&path, 99, 4)]),
        json!([location(&path, 2, 1)]),
        json!([good, location(&other, 2, 4)]),
    ] {
        let cmd = definition(&root, CALL, "256");
        failed(lookup(&root, cmd, locations, || {}).1);
    }
    let tiny = definition(&root, CALL, "1");
    failed(lookup(&root, tiny, json!([good]), || {}).1);
    let cmd = definition(&root, CALL, "256");
    let (_, output) = lookup(&root, cmd, json!([good]), || {
        // Preserve the file length, position and spelling of the method.
        fs::write(root.join(SOURCE), CALLER.replace("account", "another")).unwrap();
    });
    failed(output);
}

#[test]
fn daemon_cannot_authorize_external_ignored_or_symlinked_source() {
    let (_temp, root) = project();
    let outside = root.parent().unwrap().join("external.py");
    let ignored = root.join("ignored.py");
    let link = root.join("link.py");
    fs::write(root.join(".gitignore"), "/ignored.py\n").unwrap();
    fs::copy(root.join(TARGET), &outside).unwrap();
    fs::copy(root.join(TARGET), &ignored).unwrap();
    symlink(&outside, &link).unwrap();
    for path in [outside, ignored, link] {
        let cmd = definition(&root, CALL, "256");
        failed(lookup(&root, cmd, json!([location(&path, 2, 4)]), || {}).1);
    }
}

#[test]
fn test_target_requires_explicit_opt_in() {
    let (_temp, root) = project();
    let test = root.join("tests/ledger.py");
    fs::create_dir(root.join("tests")).unwrap();
    fs::copy(root.join(TARGET), &test).unwrap();
    let reply = json!([location(&test, 2, 4)]);
    let cmd = definition(&root, CALL, "256");
    failed(lookup(&root, cmd, reply.clone(), || {}).1);
    let mut allowed = definition(&root, CALL, "256");
    allowed.arg("--allow-tests");
    let (_, output) = lookup(&root, allowed, reply, || {});
    assert!(output.status.success(), "{output:?}");
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["target"]["file"], "tests/ledger.py");
    assert_eq!(result["target"]["code"], CODE);
}

#[test]
fn missing_daemon_leaves_ordinary_extraction_available() {
    let (_temp, root) = project();
    failed(definition(&root, CALL, "256").output().unwrap());
    assert!(!root.join("ipc").exists());
    let output = extract(&root).arg(CALL).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(result["results"][0]["code"]
        .as_str()
        .unwrap()
        .contains("def pay("));
}

#[test]
fn use_the_fitting_declaration_or_a_marked_preview() {
    let (_temp, root) = project();
    let file = root.join(TARGET);
    for (n, limit, end, truncated) in [
        (98, "5000", 100, false),
        (398, "5000", 400, false),
        (399, "5000", 80, true),
        (398, "900", 80, true),
    ] {
        fs::write(
            &file,
            format!("def credit(x):\n{}    return x\n", "    x += 1\n".repeat(n)),
        )
        .unwrap();
        let cmd = definition(&root, CALL, limit);
        let out = lookup(&root, cmd, json!([location(&file, 0, 4)]), || {}).1;
        assert!(out.status.success(), "{out:?}");
        let data: Value = serde_json::from_slice(&out.stdout).unwrap();
        let target = &data["target"];
        assert_eq!(target["truncated"], truncated);
        assert_eq!(target["end"], end);
        assert_eq!(
            target["code"].as_str().unwrap().ends_with("return x"),
            !truncated
        );
    }
}

#[test]
fn test_bindings_on_the_same_line_or_inside_an_excerpt_are_excluded() {
    let (_temp, root) = project();
    for (ext, source) in [
        ("ts", "function credit() {}\nconst test_load = () => 1;"),
        (
            "ts",
            "function credit() {\n    const test_load = () => 1;\n}",
        ),
        ("js", "function credit() {} const test_load = () => 1;"),
        (
            "js",
            "function credit() {\n class Account { test_load() {} }\n}",
        ),
    ] {
        let file = root.join(format!("ledger.{ext}"));
        fs::write(&file, source).unwrap();
        let reply = json!([location(&file, 0, 9)]);
        let cmd = definition(&root, CALL, "256");
        let out = lookup(&root, cmd, reply.clone(), || {}).1;
        if source.contains("}\nconst") {
            assert!(out.status.success(), "{out:?}");
        } else {
            failed(out);
        }
        let mut cmd = definition(&root, CALL, "256");
        cmd.arg("--allow-tests");
        let out = lookup(&root, cmd, reply, || {}).1;
        assert!(out.status.success(), "{out:?}");
    }
}

#[test]
fn unchecked_workspace_returns_fixed_guidance_without_relaying_server_text() {
    let (_temp, root) = project();
    let target = location(&root.join(TARGET), 2, 4);
    let warning = json!(["arbitrary server message"]);
    for format in ["json", "plain"] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_probe"));
        cmd.current_dir(&root)
            .env("HOME", &root)
            .env("PROBE_LSP_SOCKET_PATH", root.join("ipc"))
            .env_remove("PROBE_DEBUG")
            .env_remove("PROBE_SESSION_ID")
            .args([
                "extract",
                "--definition",
                "credit",
                CALL,
                "--format",
                format,
            ]);
        let (_, out) = lookup_with_warnings(
            &root,
            cmd,
            json!([target]),
            warning.clone(),
            Duration::ZERO,
            || {},
        );
        let text = String::from_utf8_lossy(&out.stderr);
        assert!(!text.contains("arbitrary server message"));
        assert!(
            text.contains("workspace changes could not be checked"),
            "{out:?}"
        );
        failed(out);
    }
}

#[test]
fn an_explicit_lookup_allows_a_busy_daemon_to_finish_its_handshake() {
    let (_temp, root) = project();
    let target = location(&root.join(TARGET), 2, 4);
    let (_, out) = lookup_with_warnings(
        &root,
        definition(&root, CALL, "256"),
        json!([target]),
        Value::Null,
        Duration::from_millis(200),
        || {},
    );
    assert!(out.status.success(), "{out:?}");
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(reply["target"]["code"], CODE);
}
