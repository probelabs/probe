//! Explicitly requested operations competing for the next exact read.
use std::{fs, process::Command};

fn outline(file: &str, source: &str, query: &str, extra: &[&str]) -> String {
    outline_files(&[(file, source)], query, extra)
}

fn outline_files(files: &[(&str, &str)], query: &str, extra: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for &(file, source) in files {
        fs::write(dir.path().join(file), source).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args([
            "search",
            query,
            ".",
            "--session",
            "first",
            "--format",
            "outline",
        ])
        .args(extra)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

const QUEUE_QUERY: &str = "enqueue_package ship_package reset";
const QUEUE: &str = r#"class ShippingQueue:
    def enqueue_package(self, parcel, weight):
        if weight > 30:
            raise ValueError("oversize parcel")
        self.pending[parcel] = weight
        return len(self.pending)

    def ship_package(self, parcel):
        if parcel not in self.pending:
            return False
        self.shipped.append(self.pending.pop(parcel))
        return True

    def reset(self):
        self.pending.clear()
        self.shipped.clear()
"#;

#[test]
fn requested_sibling_replaces_its_read_without_implying_a_call() {
    let page = outline("queue.py", QUEUE, QUEUE_QUERY, &[]);
    assert!(page.contains("self.pending[parcel] = weight"), "{page}");
    assert!(page.contains("Related definition"), "{page}");
    assert_eq!(page.matches("self.shipped.append").count(), 1, "{page}");
    assert_eq!(page.matches("self.shipped.clear()").count(), 1, "{page}");
    assert!(!page.contains("Optional reads"), "{page}");
    assert!(!page.contains("called from"), "{page}");
}

#[test]
fn sole_requested_read_stays_optional_when_result_count_is_limited() {
    let page = outline("queue.py", QUEUE, QUEUE_QUERY, &["--max-results", "2"]);
    assert!(!page.contains("self.shipped.append"), "{page}");
    assert!(
        page.contains("queue.py:8-12  ShippingQueue.ship_package"),
        "{page}"
    );
    assert_eq!(
        page.lines().filter(|s| s.starts_with("- ")).count(),
        1,
        "{page}"
    );
}

#[test]
fn another_receiver_with_the_same_method_keeps_both_reads_optional() {
    let source = format!(
        "{QUEUE}
class Crate:
    def ship_package(self, parcel):
        self.loaded = parcel
        return True
"
    );
    let page = outline("queue.py", &source, QUEUE_QUERY, &[]);
    let (source, reads) = page.split_once("Optional reads").expect(&page);
    assert!(!source.contains("def ship_package"), "{page}");
    assert!(reads.contains("ShippingQueue.ship_package"), "{page}");
    assert!(reads.contains("Crate.ship_package"), "{page}");
}

#[test]
fn requested_go_method_is_included_only_while_its_body_is_short() {
    let bill = r#"package billing

type Bill struct {
    total int
    paid bool
}

func (b *Bill) AddCharge(cents int) {
    if cents > 0 {
        b.total += cents
    }
}

func (b *Bill) RefundCharge(cents int) {
    if cents > b.total {
        cents = b.total
    }
    b.total -= cents
}

func (b *Bill) close() {
    b.paid = true
}
"#;
    let search = |src| outline("bill.go", src, "AddCharge RefundCharge close", &[]);
    let page = search(bill);
    assert!(page.contains("b.total += cents"), "{page}");
    assert!(page.contains("b.total -= cents"), "{page}");
    assert!(!page.contains("Bill.RefundCharge"), "{page}");
    assert_eq!(page.matches("b.paid = true").count(), 1, "{page}");
    assert!(!page.contains("called from"), "{page}");
    assert!(!page.contains("Bill.close"), "{page}");

    // A 46-line body exceeds the complete-body allowance even if the bytes fit.
    let long = bill.replace(
        "    b.total -= cents",
        &("    cents = max(cents, 0)\n".repeat(40) + "    b.total -= cents"),
    );
    let page = search(&long);
    assert!(!page.contains("b.total -= cents"), "{page}");
    assert!(page.contains("bill.go:14-59  Bill.RefundCharge"), "{page}");
    assert!(page.contains("Bill.close"), "{page}");
}

#[test]
fn a_related_spelling_cannot_promote_another_unrelated_method() {
    let mut code = String::from(
        "class Store:\n    def create_order(self, customer_id, payment_method, charge_card):\n        order = Order(customer_id, payment_method, charge_card)\n        return order\n\n\nclass LegacyImporter:\n",
    );
    for name in ["customer_id", "payment_method", "charge_card"] {
        code.push_str(&format!("    def {name}(self, row):\n"));
        code.push_str(
            r#"        if row is None:
            return None
        if not self.enabled:
            raise RuntimeError("Legacy migration disabled")
        columns = [
"#,
        );
        for version in 0..26 {
            code.push_str(&format!("            \"v{version}_legacy_{name}\",\n"));
        }
        code.push_str("        ]\n        for key in columns:\n            if key in row:\n                return row[key].strip()\n        return None\n\n");
    }
    let page = outline(
        "store.py",
        &code,
        "Store create_order customer_id payment_method charge_card",
        &[],
    );
    let (source, reads) = page.split_once("Optional reads").expect(&page);
    assert!(source.contains("def create_order"), "{page}");
    assert!(!source.contains("def payment_method"), "{page}");
    assert!(reads.contains("LegacyImporter.payment_method"), "{page}");
}

#[test]
fn promoting_one_typed_alternative_keeps_the_other_exact_read_in_the_batch() {
    let primary = r#"impl Frame {
    fn encode_packet_for_header(&self, other: &Frame, count: usize) -> usize {
        let size = other.header();
        if count == 0 {
            return size;
        }
        self.encode_packet(count) + size
    }
}
"#;
    let packet = r#"impl Frame {
    fn encode_packet(&self, count: usize) -> usize {
        let bytes = self.stride * count;
        if bytes > self.limit {
            return self.limit;
        }
        bytes
    }
}
"#;
    let header = r#"impl Frame {
    fn header(&self) -> usize {
        let mut size = 8;
        if self.prefixed {
            size += 4;
        }
        if self.signed {
            size += 32;
        }
        if self.extended {
            size += 8;
        }
        size
    }
}
"#;
    let both = |src: &str| format!("{src}{}", src.replace("Frame", "Container"));
    let page = outline_files(
        &[
            ("encode_packet_header.rs", primary),
            ("packet.rs", &both(packet)),
            ("header.rs", &both(header)),
        ],
        "header encode_packet Frame",
        &[],
    );
    let (source, reads) = page.split_once("Optional reads").expect(&page);
    assert!(source.contains("let size = other.header();"), "{page}");
    assert!(
        source.contains("let bytes = self.stride * count;"),
        "{page}"
    );
    // A generic extract on the signature alone hides the batchable range.
    assert!(reads.contains("header.rs:2-14  Frame.header"), "{page}");
    assert!(!reads.contains("Container."), "{page}");
    assert!(!reads.contains("Frame.encode_packet"), "{page}");
    assert!(!reads.contains("Follow-up:"), "{page}");
}

#[test]
fn primary_parameters_do_not_justify_displaying_sibling_bodies() {
    let mut source = String::from(
        "class Store:\n    def create_order(self, customer_id, payment_method):\n        order = Order(customer_id, payment_method)\n        return order\n\n"
    );
    for name in ["customer_id", "payment_method", "charge_card"] {
        source.push_str(&format!("    def {name}(self, order):\n        if order.expired:\n            raise ValueError(\"invalid order\")\n"));
        for n in 0..32 {
            source.push_str(&format!("        log_event(order, \"{n}\")\n"));
        }
        source.push_str("        return order.id\n\n");
    }
    let page = outline(
        "store.py",
        &source,
        "create_order customer_id payment_method charge_card",
        &[],
    );
    let (shown, reads) = page.split_once("Optional reads").expect(&page);
    assert!(shown.contains("def create_order("), "{page}");
    for name in ["customer_id", "payment_method"] {
        assert!(!shown.contains(&format!("def {name}(")), "{page}");
        assert!(reads.contains(&format!("Store.{name}")), "{page}");
    }
}
