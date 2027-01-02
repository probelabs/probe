//! Isolated CLI checks. A tiny IPC peer replaces the daemon, never launching
//! an editor, language server or a user's existing Probe daemon.
#![cfg(unix)]
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

const SRC: &str = r#"def settle_cash_balance(invoice, account):
    if invoice.void:
        return 0
    return ("🧾", account.credit(invoice.amount))[1]

class Receivables:
    @audited
    def credit(self, amount):
        return amount * 0.95

class Other:
    def credit(self, amount):
        return amount * 23
"#;

fn search(dir: &Path, lsp: bool) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_probe"));
    cmd.current_dir(dir)
        .env_remove("PROBE_DEBUG")
        .env_remove("PROBE_SESSION_ID")
        .env("HOME", dir)
        .env("PROBE_LSP_SOCKET_PATH", dir.join("isolated"))
        .args([
            "search",
            "How does settle cash balance credit an invoice amount?",
            ".",
            "--format",
            "outline",
        ]);
    if lsp {
        cmd.arg("--lsp");
    }
    let result = cmd.output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

fn receive(stream: &mut UnixStream) -> Value {
    let mut length = [0; 4];
    stream.read_exact(&mut length).unwrap();
    let mut bytes = vec![0; u32::from_be_bytes(length) as usize];
    stream.read_exact(&mut bytes).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn respond(stream: &mut UnixStream, message: Value) {
    let bytes = serde_json::to_vec(&message).unwrap();
    stream
        .write_all(&(bytes.len() as u32).to_be_bytes())
        .unwrap();
    stream.write_all(&bytes).unwrap();
}

#[test]
fn absent_daemon_keeps_normal_definition_ranking() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("portfolio.py"), SRC).unwrap();
    let plain = search(tmp.path(), false);
    assert!(
        plain.contains("Implementation") && !plain.contains("amount *"),
        "{plain}"
    );
    assert_eq!(search(tmp.path(), true), plain);
    assert!(!tmp.path().join("isolated").exists());
}

fn resolve(
    socket: &UnixListener,
    file: &Path,
    line: usize,
    column: usize,
    locations: Option<Vec<Value>>,
    during_request: impl FnOnce(),
) -> String {
    resolve_with_notice(
        socket,
        file,
        line,
        column,
        locations,
        Value::Null,
        during_request,
    )
}

fn resolve_with_notice(
    socket: &UnixListener,
    file: &Path,
    line: usize,
    column: usize,
    locations: Option<Vec<Value>>,
    warnings: Value,
    during_request: impl FnOnce(),
) -> String {
    std::thread::scope(|scope| {
        let cli = scope.spawn(|| search(file.parent().unwrap(), true));
        let until = Instant::now() + Duration::from_secs(5);
        let mut stream = loop {
            if let Ok((s, _)) = socket.accept() {
                break s;
            }
            assert!(
                Instant::now() < until && !cli.is_finished(),
                "No IPC request"
            );
            std::thread::sleep(Duration::from_millis(2));
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let hello = receive(&mut stream);
        assert_eq!(hello["type"], "Connect");
        respond(
            &mut stream,
            json!({"type":"Connected","daemon_version":"mock","request_id":hello["client_id"]}),
        );
        let req = receive(&mut stream);
        assert_eq!(req["type"], "LiveDefinition");
        assert_eq!(req["file_path"], file.to_str().unwrap());
        assert_eq!(req["line"], line);
        assert_eq!(req["column"], column);

        during_request();
        let reply = match locations {
            Some(locations) => {
                json!({"type":"Definition","locations":locations,"warnings":warnings,"request_id":req["request_id"]})
            }
            None => {
                json!({"type":"Error","error":"Unsupported request","request_id":req["request_id"]})
            }
        };
        respond(&mut stream, reply);
        cli.join().unwrap()
    })
}

#[test]
fn explicit_lsp_resolves_one_visible_receiver_in_the_ranked_pool() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let file = dir.join("sales portfolio.py");
    fs::write(&file, SRC).unwrap();
    let socket = UnixListener::bind(dir.join("isolated")).unwrap();
    socket.set_nonblocking(true).unwrap();
    let plain = search(&dir, false);
    assert!(socket.accept().is_err(), "Default search contacted daemon");

    let uri = url::Url::from_file_path(&file).unwrap();
    let loc = |uri: &str, row: u32, start: u32, end: u32| {
        json!({
            "uri": uri,
            "range": {"start":{"line":row,"character":start},"end":{"line":row,"character":end}}
        })
    };
    let valid = loc(uri.as_str(), 7, 8, 8);
    // The receipt character occupies two UTF-16 units, four bytes.
    let text = resolve(&socket, &file, 3, 26, Some(vec![valid.clone()]), || {});
    assert!(
        text.contains("amount * 0.95") && !text.contains("amount * 23"),
        "{text}"
    );
    assert_eq!(
        resolve_with_notice(
            &socket,
            &file,
            3,
            26,
            Some(vec![valid.clone()]),
            json!(["incomplete workspace"]),
            || {}
        ),
        plain
    );
    assert_eq!(resolve(&socket, &file, 3, 26, None, || {}), plain);
    assert!(socket.accept().is_err(), "Unexpected compatibility retry");
    for locations in [
        vec![],
        vec![valid.clone(), valid],
        vec![loc("file:///outside/search/portfolio.py", 7, 8, 8)],
        vec![loc(uri.as_str(), 6, 8, 8)],
        vec![loc(uri.as_str(), 7, 7, 7)],
        vec![loc(uri.as_str(), 7, 8, 7)],
        vec![loc(&format!("{uri}?version=1"), 7, 8, 8)],
        vec![loc(&format!("{uri}#other"), 7, 8, 8)],
        vec![loc(
            &format!("https://example.org{}", file.display()),
            7,
            8,
            8,
        )],
        vec![loc(file.to_str().unwrap(), 7, 8, 8)],
    ] {
        let text = resolve(&socket, &file, 3, 26, Some(locations), || {});
        assert_eq!(text, plain);
    }
}

#[test]
fn target_columns_use_utf16_and_both_files_must_stay_current() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let caller = dir.join("billing.js");
    let target = dir.join("sales.js");
    let call = "function settle_cash_balance(invoice, account) {
    if (invoice.void) return 0;
    return account.credit(invoice.amount);
}
";
    // Both owners declare credit on the same row. Only the UTF-16 column
    // distinguishes their declarations in a definition reply.
    let methods = "class Receivables {
    /*🧾*/ credit(amount) { return amount * 0.95; } } class Other { credit(amount) { return amount * 23; }
}
";
    fs::write(&caller, call).unwrap();
    fs::write(&target, methods).unwrap();
    let socket = UnixListener::bind(dir.join("isolated")).unwrap();
    socket.set_nonblocking(true).unwrap();
    let plain = search(&dir, false);
    assert!(!plain.contains("amount *"), "{plain}");
    let reply = |col: u32| {
        Some(vec![json!({
            "uri": url::Url::from_file_path(&target).unwrap().as_str(),
            "range":{"start":{"line":1,"character":col},"end":{"line":1,"character":col+6}}
        })])
    };
    let text = resolve(&socket, &caller, 2, 19, reply(11), || {});
    assert!(
        text.contains("amount * 0.95") && !text.contains("amount * 23"),
        "{text}"
    );
    let second = resolve(&socket, &caller, 2, 19, reply(68), || {});
    assert!(
        second.contains("amount * 23") && !second.contains("amount * 0.95"),
        "{second}"
    );
    // Reject code point and byte offsets for the same declaration.
    for col in [10, 13] {
        assert_eq!(resolve(&socket, &caller, 2, 19, reply(col), || {}), plain);
    }
    for (file, changed) in [
        (&caller, call.replace("account", "another")),
        (&target, methods.replace("Receivables", "Inventories")),
    ] {
        let original = fs::read(file).unwrap();
        let text = resolve(&socket, &caller, 2, 19, reply(11), || {
            fs::write(file, changed).unwrap();
        });
        assert_eq!(text, plain);
        fs::write(file, original).unwrap();
    }
    // The original bytes are still readable, now through a different path.
    let moved = dir.join("moved.js");
    let text = resolve(&socket, &caller, 2, 19, reply(11), || {
        fs::rename(&target, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &target).unwrap();
    });
    assert_eq!(text, plain);
}
