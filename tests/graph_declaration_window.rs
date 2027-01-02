//! Repeated small callers must not crowd declarations out of graph mode.
use std::{fs, path::Path, process::Command};

fn graph(root: &Path) -> String {
    let run = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root)
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .args([
            "search",
            "acceptOrder buildTicket",
            ".",
            "--graph",
            "--max-tokens",
            "5000",
        ])
        .output()
        .unwrap();
    assert!(run.status.success(), "{run:?}");
    String::from_utf8(run.stdout).unwrap()
}

#[test]
fn recover_definitions_at_both_cutoffs() {
    for (ext, call, first, second) in [
        (
            "go",
            "package api\nfunc handleX(){ acceptOrder(buildTicket()) }\n",
            "package api\nfunc (p *Writer) acceptOrder(req int){storeTicket(req)}\n",
            "package api\nfunc buildTicket() int {return defaultTicket()}\n",
        ),
        (
            "py",
            "def handleX():\n    return acceptOrder(buildTicket())\n",
            "def acceptOrder(req):\n    return storeTicket(req)\n",
            "def buildTicket():\n    return defaultTicket()\n",
        ),
        (
            "ts",
            "export function handleX() { return acceptOrder(buildTicket()); }\n",
            "export function acceptOrder(req: number) { return storeTicket(req); }\n",
            "export function buildTicket() {return defaultTicket();}\n",
        ),
        (
            "rs",
            "fn handleX() { acceptOrder(buildTicket()); }\n",
            "pub fn acceptOrder(req:i32){ storeTicket(req); }\n",
            "pub fn buildTicket()->i32 {defaultTicket()}\n",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join(format!("writer.{ext}")), first).unwrap();
        fs::write(root.join(format!("factory.{ext}")), second).unwrap();
        for i in 0..36 {
            fs::write(
                root.join(format!("caller{i}.{ext}")),
                call.replace('X', &i.to_string()),
            )
            .unwrap();
            // With the two declarations, cover either side of the 12 and 24 file limits.
            if matches!(i, 9 | 10 | 11 | 21 | 22 | 23 | 35) {
                let reply = graph(root);
                assert!(
                    reply.contains("storeTicket")
                        && reply.contains("defaultTicket")
                        && reply.contains("handle"),
                    "{ext}, {i}: {reply}"
                );
                assert!(!reply.contains("(token limit)"));
            }
        }
    }
}

#[test]
fn a_wrapper_does_not_mask_the_receiver_implementation() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for i in 0..36 {
        fs::write(
            root.join(format!("call{i}.go")),
            format!("package api\nfunc call{i}() {{ acceptOrder(buildTicket()) }}\n"),
        )
        .unwrap();
    }
    fs::write(
        root.join("wrapper.go"),
        "package api\nfunc acceptOrder(req int) {writer.acceptOrder(buildTicket())}\n",
    )
    .unwrap();
    fs::write(
        root.join("method.go"),
        "package api\nfunc (p *Writer) acceptOrder(req int) {persistRequest(req)}\n",
    )
    .unwrap();
    fs::write(
        root.join("types.go"),
        "package api\nfunc buildTicket() int {return defaultTicket()}\n",
    )
    .unwrap();
    let reply = graph(root);
    assert!(
        reply.contains("persistRequest") && reply.contains("defaultTicket"),
        "{reply}"
    );
}
