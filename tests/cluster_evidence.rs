//! First-page source should distinguish requested operations from incidental
//! names. Alternate definitions can still be offered as optional reads.
use std::{fs, process::Command};

fn search(file: &str, source: &str, query: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(file), source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", query, ".", "--session", "cluster"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

const DEPOTS: &str = r#"class FileDepot:
    def read_packet(self, packet_cache, entry_limit):
        return packet_cache[0:entry_limit]

class RemoteDepot:
    def read_packet(self, packet_cache, entry_limit):
        return packet_cache.fetch_remote(entry_limit)

def service_queue(depot: FileDepot, packet_cache, entry_limit):
    if entry_limit == 0:
        return None
    item = depot.read_packet(packet_cache, entry_limit)
    return item
"#;

#[test]
fn matching_argument_names_do_not_override_a_typed_receiver() {
    for query in [
        "FileDepot service_queue read_packet packet_cache entry_limit",
        "service_queue read_packet packet_cache entry_limit",
    ] {
        let out = search("service.py", DEPOTS, query);
        assert!(
            out.contains("depot.read_packet(packet_cache, entry_limit)"),
            "{out}"
        );
        assert!(out.contains("return packet_cache[0:entry_limit]"), "{out}");
        assert!(!out.contains("packet_cache.fetch_remote("), "{out}");
    }
}

#[test]
fn both_explicitly_requested_owners_can_contribute() {
    let out = search(
        "service.py",
        DEPOTS,
        "FileDepot RemoteDepot service_queue read_packet packet_cache entry_limit",
    );
    assert!(out.contains("return packet_cache[0:entry_limit]"), "{out}");
    assert!(
        out.contains("packet_cache.fetch_remote(entry_limit)"),
        "{out}"
    );
}

#[test]
fn matching_slice_inputs_do_not_override_a_go_receiver() {
    let out = search(
        "service.go",
        r#"package service
type FileDepot struct{}
type RemoteDepot struct{}
func (d FileDepot) ReadPacket(packetCache []byte, entryLimit int) []byte {
    return packetCache[:entryLimit]
}
func (d RemoteDepot) ReadPacket(packetCache []byte, entryLimit int) []byte {
    return packetCache[entryLimit:]
}
func ServiceQueue(depot FileDepot, packetCache []byte, entryLimit int) []byte {
    if entryLimit == 0 { return nil }
    item := depot.ReadPacket(packetCache, entryLimit)
    return item
}
"#,
        "FileDepot ServiceQueue ReadPacket packetCache entryLimit",
    );
    assert!(
        out.contains("depot.ReadPacket(packetCache, entryLimit)"),
        "{out}"
    );
    assert!(out.contains("return packetCache[:entryLimit]"), "{out}");
    assert!(!out.contains("return packetCache[entryLimit:]"), "{out}");
}

const SERVICE: &str = r#"class FileDepot:
    def prune_packet_logs(self):
        self.archive.clear()

    def read_packet(self, key):
        return key * 23

def service_queue(depot: FileDepot, packet_cache, capacity):
    if capacity == 0:
        return 0
    item = depot.read_packet(packet_cache)
    return item % capacity

def capacity(packet_cache):
    return packet_cache.max_size
"#;

#[test]
fn adjacent_methods_need_evidence_beyond_an_owner_and_partial_name() {
    let out = search(
        "service.py",
        SERVICE,
        "FileDepot service_queue read_packet packet_cache",
    );
    assert!(out.contains("return key * 23"), "{out}");
    assert!(!out.contains("self.archive.clear()"), "{out}");
}

#[test]
fn a_parameter_is_not_a_link_to_a_same_named_function() {
    let out = search(
        "service.py",
        SERVICE,
        "service_queue read_packet packet_cache",
    );
    assert!(out.contains("return item % capacity"), "{out}");
    assert!(!out.contains("return packet_cache.max_size"), "{out}");
}

#[test]
fn an_explicitly_requested_extra_operation_can_still_be_shown() {
    let out = search(
        "service.py",
        SERVICE,
        "FileDepot read_packet service_queue capacity",
    );
    assert!(out.contains("return item % capacity"), "{out}");
    assert!(out.contains("return packet_cache.max_size"), "{out}");
}
