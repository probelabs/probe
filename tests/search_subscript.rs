//! A shared cache field should never choose which Python subscription runs.
use std::process::Command;

const BODIES: [&str; 3] = ["key * 91234", "value + 12345", "pop(key, 67890)"];

fn search(load: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let source = format!(
        r#"class Store:
{load}
    def clear(self):
        self.cache = {{}}
    def __getitem__(self, key):
        return key * 91234
    def __setitem__(self, key, value):
        self.cache[key] = value + 12345
    def __delitem__(self, key):
        self.cache.pop(key, 67890)
"#
    );
    std::fs::write(dir.path().join("store.py"), source).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("XDG_CACHE_HOME")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", "load clear", ".", "--session", "items"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let page = String::from_utf8(out.stdout).unwrap();
    assert!(
        page.contains("def load") && page.contains("def clear"),
        "{page}"
    );
    page
}

#[test]
fn subscription_uses_the_operation_at_the_visible_site() {
    for (statement, expected) in [
        ("return self[key]", [1, 0, 0]),
        ("self[key] = 5", [0, 1, 0]),
        ("self[key] += 5", [1, 1, 0]),
        ("del self[key]", [0, 0, 1]),
        ("self[key][0] = 5", [1, 0, 0]),
        ("self[key]: int", [0, 0, 0]),
    ] {
        let page = search(&format!("    def load(self, key):\n        {statement}"));
        assert!(page.contains(statement), "{page}");
        assert_eq!(BODIES.map(|s| page.matches(s).count()), expected, "{page}");
    }
}

#[test]
fn only_an_unshadowed_instance_receiver_can_select_a_helper() {
    for load in [
        "    @staticmethod\n    def load(self, key):\n        return self[key]",
        "    @classmethod\n    def load(self, key):\n        return self[key]",
        "    def load(other, self, key):\n        return self[key]",
        "    def load(self, key):\n        self = key\n        return self[key]",
        "    def load(self, key):\n        for self in key:\n            return self[key]",
        "    def load(self, key):\n        return lambda self: self[key]",
        "    def load(self, key):\n        return [self[key] for self in key]",
        "    def load(self, key):\n        return key[self]",
    ] {
        let page = search(load);
        assert!(!BODIES.into_iter().any(|s| page.contains(s)), "{page}");
    }
}
