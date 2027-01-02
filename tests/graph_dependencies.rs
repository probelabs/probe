//! Regression controls for graph compaction. Following named calls alone
//! loses values passed through registries, delegates and callbacks.
use probe_code::search::context_graph::related;

fn preserves(name: &str, code: &str, query: &str, evidence: &[&str]) {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join(name), code).unwrap();
    let text = related(query, root.path(), 2000, &[], false).unwrap();
    for needle in evidence {
        assert!(text.contains(needle), "missing {needle:?} in {text}");
    }
}

#[test]
fn member_alias_preserves_the_underlying_implementation() {
    let code = "class Store:
    def normalize(self, val):
        return val.strip().lower()
    transform = normalize
    def insert(self, val):
        self.rows.append(self.transform(val))
    def clear(self):
        self.rows = []
";
    preserves(
        "store.py",
        code,
        "Store insert clear",
        &[
            "val.strip().lower()",
            "transform = normalize",
            "self.transform(val)",
            "self.rows = []",
        ],
    );
}

#[test]
fn implicit_dispatch_and_deep_helpers_remain_visible() {
    let code = "class Store:
    def insert(self, key, value):
        self[key] = value
    def clear(self):
        self.rows = {}
    def __setitem__(self, key, value):
        self.rows[key] = self.f(value)
    def f(self, value):
        return self.adjust(value)
    def adjust(self, value):
        return self.convert(value)
    def convert(self, value):
        return self.adjust(value - 1) if value > 5 else value * 2
";
    preserves(
        "store.py",
        code,
        "Store insert clear",
        &[
            "self[key] = value",
            "def __setitem__",
            "def f(",
            "def adjust(",
            "def convert(",
            "else value * 2",
        ],
    );
}

#[test]
fn member_reference_passed_as_callback_is_not_a_sibling_to_discard() {
    let code = "class Store {
  insert(values) {
    this.rows.push(...values.map(Store.normalize));
  }
  clear() {
    this.rows = [];
  }
  static normalize(val) {
    return val.trim().toUpperCase();
  }
}";
    preserves(
        "store.js",
        code,
        "Store insert clear",
        &[
            "values.map(Store.normalize)",
            "static normalize(",
            "val.trim().toUpperCase()",
        ],
    );
}

#[test]
fn qualified_callback_can_share_its_callers_name() {
    let code = "struct Bucket(Vec<Item>);
struct Item(u32);
impl Bucket {
    fn decode(text: &str) -> Self {
        Bucket(text.split(',').map(Item::decode).collect())
    }
    fn total(&self) -> u32 {
        self.0.iter().map(|x|x.0).sum()
    }
}
impl Item {
    fn decode(text: &str) -> Self {
        Item(text.parse().unwrap_or(0))
    }
}
";
    preserves(
        "src.rs",
        code,
        "Bucket decode total",
        &[
            "map(Item::decode)",
            "impl Item {",
            "Item(text.parse()",
            "fn total(",
        ],
    );
}

#[test]
fn constructor_of_a_stored_value_explains_the_transformation() {
    let code = "class Entry:
    def __init__(self, val):
        self.val = val.strip().lower()
class Store:
    def insert(self, val):
        self.rows.append(Entry(val))
    def clear(self):
        self.rows = []
";
    preserves(
        "store.py",
        code,
        "Store insert clear",
        &[
            "self.val = val.strip().lower()",
            "self.rows.append(Entry(val))",
        ],
    );
}
