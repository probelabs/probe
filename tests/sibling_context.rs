//! Real searches for related decisions that do not require a language server.
use std::{fs, process::Command};

fn search(name: &str, code: &str, query: &str, args: &[&str]) -> String {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join(name), code).unwrap();
    let run = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(tmp.path())
        .env("HOME", tmp.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .args(["search", query, ".", "--format", "outline"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    String::from_utf8(run.stdout).unwrap()
}

const QUEUE: &str = r#"class ParcelQueue {
    enqueue(parcel: Parcel) {
        if (this.pending.length >= this.capacity) {
            throw new Error('full queue');
        }
        this.pending.push(parcel);
    }
    dequeue() {
        if (this.pending.length === 0) {
            throw new Error('empty queue');
        }
        return this.pending.shift();
    }
    capacityNote() {
        // An empty queue may accept a parcel.
        return "off-topic";
    }
}
class EventQueue {
    dequeue() {
        if (!this.events.length) return "other queue";
        return this.events.shift();
    }
}
"#;

#[test]
fn related_methods_expose_both_requested_outcomes() {
    let q = "How does the parcel queue handle a full enqueue and an empty dequeue?";
    let full = search("queue.ts", QUEUE, q, &[]);
    assert!(
        full.contains("'full queue'") && full.contains("'empty queue'"),
        "{full}"
    );
    assert!(
        !full.contains("off-topic") && !full.contains("other queue"),
        "{full}"
    );
    for args in [["--max-results", "1"], ["--max-bytes", "180"]] {
        let limited = search("queue.ts", QUEUE, q, &args);
        assert!(
            !(limited.contains("'full queue'") && limited.contains("'empty queue'")),
            "{limited}"
        );
    }
}

#[test]
fn identifier_lookup_does_not_expand_neighboring_operations() {
    let one = search("queue.ts", QUEUE, "enqueue", &[]);
    assert!(
        one.contains("'full queue'") && !one.contains("'empty queue'"),
        "{one}"
    );
}

#[test]
fn second_hop_keeps_tiny_branch_and_skips_other_utilities() {
    let code = r#"def restock_inventory(item, quantity):
    available = count_inventory(item)
    if available < quantity:
        return quantity - available
    return 0

def count_inventory(item):
    total = 0
    for stock in item.stock:
        if stock.damaged:
            continue
        total += available_inventory(stock)
    return total

def available_inventory(stock):
    return stock.count if stock.accepted else 0

def print_inventory(item):
    print("irrelevant", item)
"#;
    let result = search(
        "orders.py",
        code,
        "How does restock inventory compare available quantity and ignore damaged stock?",
        &[],
    );
    assert!(
        result.contains("stock.accepted") && result.contains("stock.damaged"),
        "{result}"
    );
    assert!(!result.contains("irrelevant"), "{result}");
}

#[test]
fn paired_short_wrappers_keep_only_their_documented_delegates() {
    let code = r#"def convert_distance(miles):
    return to_units(miles)

def inverse_convert_distance(miles):
    return from_units(miles)

def to_units(value):
    """default conversion factor"""
    return value * 17

def from_units(value):
    """default conversion factor"""
    return value / 17

def export_distance(value):
    return value + 100
"#;
    let result = search(
        "travel.py",
        code,
        "How is distance converted back from miles with the default conversion factor?",
        &[],
    );
    assert!(
        result.contains("value * 17") && result.contains("value / 17"),
        "{result}"
    );
    assert!(!result.contains("value + 100"), "{result}");
}

#[test]
fn tiny_predicate_examines_the_same_written_field() {
    let code = r#"package garage
type Garage struct { Limit int; Used int; Open bool }

func (g *Garage) FillGarage(count int) {
    g.Used += count
    if g.Used >= g.Limit { g.Open = false }
}

func (g *Garage) ResetGarage(limit int) {
    if g == nil { return }
    g.Used = 0
    g.Limit = limit
}

func (g *Garage) IsFull() bool {
    return g.Used >= g.Limit
}

func (g *Garage) IsClosed() bool {
    return g.Open == false
}
"#;
    let result = search(
        "garage.go",
        code,
        "How does filling a garage affect capacity and what happens when the limit is reset?",
        &[],
    );
    assert!(
        result.contains("g.Used += count")
            && result.contains("g.Limit = limit")
            && result.contains("return g.Used >= g.Limit"),
        "{result}"
    );
    assert!(!result.contains("return g.Open == false"), "{result}");
}
