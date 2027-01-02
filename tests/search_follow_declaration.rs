//! Exercise the native handoff at the CLI boundary, after ordinary ranking.
use std::{fs, process::Command};

#[test]
fn a_prior_caller_must_not_replace_the_requested_implementation() {
    for (ext, caller, implementation) in [
        (
            "py",
            "def schedule(delay):\n    return enqueue(delay)\n\nenqueue(1)\n",
            "def enqueue(delay):\n    return max(delay, 17)\n",
        ),
        (
            "js",
            "function schedule(delay) {\n  return enqueue(delay); }\n\nenqueue(1);\n",
            "function enqueue(delay) {\n  return Math.max(delay, 17); }\n",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join(format!("entry.{ext}"));
        fs::write(&path, caller).unwrap();
        fs::write(root.join(format!("queue.{ext}")), implementation).unwrap();
        // The agent saw the call on line four. The previous ranking also
        // contained an unseen caller with the same identifier in its body.
        let plan = serde_json::json!([
            [[path, blake3::hash(caller.as_bytes()).to_hex().to_string()]],
            [[0, 1, 2, 1, caller.find("schedule").unwrap()]],
            [[0, 4, 4]]
        ]);
        let output = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(&root)
            .env("HOME", &root)
            .env("XDG_CACHE_HOME", &root)
            .env("DO_NOT_TRACK", "1")
            .env("NO_COLOR", "1")
            .env_remove("PROBE_SESSION_ID")
            .env("PROBE_FOLLOW_SPANS", plan.to_string())
            .args([
                "search",
                "enqueue",
                ".",
                "--format",
                "outline",
                "--max-tokens",
                "2000",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let page = String::from_utf8(output.stdout).unwrap();
        assert!(page.contains("max(delay, 17)"), "{page}");
    }
}
