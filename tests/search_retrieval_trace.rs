//! Trace the route that produced the response, including definition abstentions.
use serde_json::Value;
use std::process::Command;

const BUFFER: &str = "class Buffer:
    def push_record(self, item):
        if len(self.items) >= self.capacity:
            return False
        self.items.append(item)
        return True
    def reset_index(self):
        self.index = 0
        self.items.clear()
        return True
";

fn events(query: &str) -> Vec<Value> {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("buffer.py"), BUFFER).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_probe"));
    cmd.current_dir(root.path())
        .env("HOME", root.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_DEBUG")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_TRACE_RETRIEVAL")
        .args(["search", query, ".", "--format", "outline"]);
    let control = cmd.output().unwrap();
    assert!(control.status.success(), "{control:?}");
    assert!(!String::from_utf8_lossy(&control.stderr).contains("probe-retrieval "));
    let traced = cmd.env("PROBE_TRACE_RETRIEVAL", "1").output().unwrap();
    assert!(traced.status.success(), "{traced:?}");
    assert_eq!(control.stdout, traced.stdout);
    let stderr = String::from_utf8(traced.stderr).unwrap();
    assert!(!stderr.contains("self.items.append(item)"));
    stderr
        .lines()
        .filter_map(|s| s.strip_prefix("probe-retrieval "))
        .map(|s| serde_json::from_str(s).unwrap())
        .collect()
}

#[test]
fn definition_and_lexical_traces_leave_output_intact() {
    for (query, route, stage) in [
        ("push_record reset_index capacity", "definitions", "ranked"),
        ("items", "lexical", "blocks"),
        ("how does the buffer change capacity?", "lexical", "blocks"),
    ] {
        let log = events(query);
        let pos = |name: &str| {
            log.iter()
                .position(|e| e[0] == name)
                .unwrap_or_else(|| panic!("missing {name} for {query}: {log:?}"))
        };
        assert!(pos("begin") < pos("early"));
        assert!(pos("early") < pos(stage));
        assert!(pos(stage) < pos("route"));
        assert_eq!(log[pos("route")][1][0], route);
        assert!(pos("route") < pos("before_limits"));
        assert!(pos("before_limits") < pos("prepared"));
        if query.ends_with('?') {
            assert!(pos("ranked") < pos("blocks"));
        }
    }
}
