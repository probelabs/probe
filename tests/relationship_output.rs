//! Labels are evidence from displayed AST calls, never name-based guesses.
use std::process::Command;

fn search(files: &[(&str, &str)], question: &str, format: &str, args: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (file, text) in files {
        std::fs::write(dir.path().join(file), text).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .env("HOME", dir.path())
        .current_dir(dir.path())
        .args(["search", question, ".", "--format", format])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

const CALLER: &str = "from prices import discount as reduce_cost

def calculate_discounted_price(order):
    # reduce_cost(order)
    cost = lookup(order)
    return reduce_cost(cost)

def lookup(order):
    return order.price
";
const Q: &str = "How do we calculate the discounted price of an order?";

#[test]
fn labels_point_to_actual_local_and_imported_calls_only() {
    let files = [
        ("app.py", CALLER),
        ("prices.py", "def discount(cost):\n    return cost * 0.95\n"),
    ];
    let out = search(&files, Q, "outline", &[]);
    assert!(
        out.contains("called from line 5") && out.contains("called from app.py:6"),
        "{out}"
    );
    assert_eq!(out.matches("called from").count(), 2, "{out}");
    assert!(!out.contains("Follow-up:"), "{out}");
    for format in ["outline-xml", "json", "xml"] {
        let machine = search(&files, Q, format, &[]);
        assert!(
            !machine.contains("called from") && !machine.contains("call_site"),
            "{machine}"
        );
    }
    let clipped = search(&files, Q, "outline", &["--max-results", "1"]);
    assert!(!clipped.contains("called from"), "{clipped}");
}

#[test]
fn shadowed_calls_and_callbacks_do_not_claim_a_direct_invocation() {
    for (file, code) in [
        ("app.py", "def calculate_discounted_price(order):\n    from vendor import lookup\n    return lookup(order)\n\ndef lookup(order):\n    return order.price\n"),
        ("app.py", "def calculate_discounted_price(order):\n    def lookup(item): return 0\n    return lookup(order)\n\ndef lookup(order):\n    return order.price\n"),
        ("app.js", "function calculateDiscountedPrice({lookup, order}) { return lookup(order); }\nfunction lookup(order) { return order.price; }"),
        ("app.js", "function calculateDiscountedPrice(order) { const {fn:lookup}=order; return lookup(order); }\nfunction lookup(order) { return order.price; }"),
        ("app.py", "def calculate_discounted_price(order, lookup):\n    return lookup(order)\n\ndef lookup(order):\n    return order.price\n"),
        ("app.js", "function calculateDiscountedPrice(order) { return order.items.map(lookup); }\nfunction lookup(item) { return item.price; }\n"),
        ("app.js", "function calculateDiscountedPrice(order) { return order.items.map(item => lookup(item)); }\nfunction lookup(item) { return item.price; }\n"),
    ] {
        let out = search(&[(file, code)], Q, "outline", &[]);
        assert!(out.contains("lookup") && !out.contains("called from"), "{out}");
    }
}

#[test]
fn ambiguous_receivers_reassignments_and_captured_bindings_are_not_local_calls() {
    for (file, code) in [
        ("app.py", "class Pricing:\n    @staticmethod\n    def calculate_discounted_price(self, order):\n        return self.lookup(order)\n    def lookup(self, item): return 999\n"),
        ("app.py", "class Pricing:\n    def calculate_discounted_price(self, order):\n        self.lookup = external\n        return self.lookup(order)\n    def lookup(self, item): return 999\n"),
        ("app.py", "def calculate_discounted_price(order):\n    return lookup(order)\ndef lookup(item): return 999\nfrom prices import lookup\n"),
        ("app.py", "def calculate_discounted_price(order):\n    return lookup(order)\ndef lookup(item):\n    return 999\ndef lookup(item):\n    return -1\n"),
        ("app.py", "def factory(lookup):\n    def calculate_discounted_price(order):\n        return lookup(order)\n    return calculate_discounted_price\ndef lookup(item):\n    return 999\n"),
        ("app.py", "class Pricing:\n    def calculate_discounted_price(self, order):\n        self = order.account\n        return self.lookup(order)\n    def lookup(self, item):\n        return 999\n"),
        ("app.py", "def calculate_discounted_price(order):\n    for lookup in order.lookups:\n        return lookup(order)\ndef lookup(item):\n    return 999\n"),
        ("app.py", "def calculate_discounted_price(order):\n    try:\n        return order.price\n    except KeyError as lookup:\n        return lookup(order)\ndef lookup(item):\n    return 999\n"),
        ("app.py", "def lookup(item):\n    return 999\nlookup = external\ndef calculate_discounted_price(order):\n    return lookup(order)\n"),
        ("app.js", "class Pricing {\n   calculateDiscountedPrice(order,self) {\n       return self.lookup(order);\n   }\n   lookup(item) {return 999;}\n}\n"),
        ("app.go", "package pricing\nfunc calculateDiscountedPrice(order Order) int {\n    var lookup = order.callback\n    return lookup(order)\n}\nfunc lookup(order Order) int {return 999}\n"),
        ("app.go", "package pricing\nfunc calculateDiscountedPrice(order Order) int {\n    for _, lookup := range order.callbacks {\n        return lookup(order)\n    }\n    return 0\n}\nfunc lookup(order Order) int {return 999}\n"),
        ("app.go", "package pricing\nfunc (p Price) calculateDiscountedPrice(order Order, self Service) int {\n    return self.lookup(order)\n}\nfunc (p Price) lookup(order Order) int {return 999}\n"),
        ("app.rs", "fn calculate_discounted_price(order: Order) -> u32 {\n   let (lookup, _) = config();\n   lookup(order)\n}\nfn lookup(order: Order) -> u32 { 999 }\n"),
        ("app.c", "int calculate_discounted_price(int order, int (*lookup)(int)) {\n    return lookup(order);\n}\nint lookup(int n) { return 999; }\n"),
        ("app.java", "class Pricing {\n    int calculateDiscountedPrice(int order, Service self) {return self.lookup(order);}\n    int lookup(int n) {return 999;}\n}\n"),
    ] {
        let out = search(&[(file, code)], Q, "outline", &[]);
        assert!(out.contains("lookup") && !out.contains("called from"), "{out}");
    }
}

#[test]
fn sibling_promotion_respects_module_rebinding() {
    let code = "def calculate_discounted_price(order):\n    return discount(order)\n\ndef discount(item):\n    return 999 if item.failed else 0\n";
    let linked = search(&[("app.py", code)], Q, "outline", &[]);
    assert!(linked.contains("called from line 2"), "{linked}");
    for shadow in ["discount = other", "from prices import discount"] {
        let source = format!("{code}{shadow}\n");
        let out = search(&[("app.py", &source)], Q, "outline", &[]);
        assert!(
            !out.contains("called from") && out.contains("discount(order)"),
            "{out}"
        );
    }
}

#[test]
fn compacted_away_calls_never_create_visible_edges() {
    let mut body = String::from("def calculate_discounted_price(order):\n");
    for i in 0..50 {
        body.push_str(&format!("    if order == {i}:\n        return {i}\n"));
    }
    body.push_str("    if order.other:\n        return lookup(order)\n    return order.price * 0.95\n\ndef lookup(item):\n    return 999\n");
    let out = search(&[("app.py", &body)], Q, "outline", &["--max-tokens", "105"]);
    assert!(
        out.contains("lines omitted") && !out.contains("lookup") && !out.contains("called from"),
        "{out}"
    );
}

#[test]
fn compact_delegate_exposes_an_exact_omitted_decision() {
    let mut body = String::from("def discount(cost):\n");
    for i in 100..132 {
        body.push_str(&format!("    if cost == {i}:\n        return {i}\n"));
    }
    body.push_str("    if cost == 132:\n        return loyalty_bonus(cost)\n    if cost == 133:\n        return defer_charge(cost)\n    return cost * 0.95\n");
    let out = search(
        &[("app.py", CALLER), ("prices.py", &body)],
        "How do we calculate discounted order price with a loyalty bonus and defer charge?",
        "outline",
        &["--max-tokens", "105"],
    );
    assert!(
        out.contains("called from app.py:6") && out.contains("lines omitted"),
        "{out}"
    );
    let hints: Vec<serde_json::Value> = out
        .lines()
        .filter_map(|l| l.strip_prefix("Follow-up: "))
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(hints.len(), 1, "{out}");
    assert_eq!(hints[0]["tool"], "extract");
    let args = &hints[0]["arguments"];
    assert_eq!(args["exact_lines"], true);
    let (path, range) = args["targets"].as_str().unwrap().rsplit_once(':').unwrap();
    assert!(path.ends_with("prices.py"));
    let (start, end) = range.split_once('-').unwrap();
    let (start, end) = (
        start.parse::<usize>().unwrap(),
        end.parse::<usize>().unwrap(),
    );
    assert!(end - start <= 10);
    let lines: Vec<_> = body.lines().collect();
    assert!(
        lines[start - 1..end].iter().any(|line| {
            (line.contains("defer_charge(") || line.contains("loyalty_bonus("))
                && !out.contains(line.trim())
        }),
        "{out}"
    );
}

#[test]
fn nested_parameters_do_not_hide_the_callers_receiver_or_free_calls() {
    let code = "class Pricing:
    def calculate_discounted_price(self, order):
        def helper(self, validate):
            return validate(self)
        return self.check(validate(order))
    def check(self, item):
        return item.price

def validate(item):
    return item
";
    let out = search(&[("app.py", code)], Q, "outline", &[]);
    assert_eq!(out.matches("called from line 5").count(), 2, "{out}");
    assert!(!out.contains("called from line 4"), "{out}");
}

#[test]
fn javascript_module_aliases_block_unrelated_locals_but_preserve_arrow_calls() {
    let caller = "function calculateDiscountedPrice(order) { return discount(order); }";
    let delegate = "function discount(item) { return item.valid ? item.price : 999; }";
    for (file, binding) in [
        ("app.js", "import {rate as discount} from './rates';"),
        ("app.ts", "import {rate as discount} from './rates';"),
        ("app.js", "import discount from './rates';"),
        ("app.ts", "import * as discount from './rates';"),
        ("app.js", "var discount = external;"),
        ("app.ts", "const {rate: discount} = external;"),
        ("app.ts", "let first, discount = external;"),
    ] {
        let code = format!("{binding}\n{caller}\n{delegate}\n");
        let out = search(&[(file, &code)], Q, "outline", &[]);
        assert!(
            out.contains("discount(order)") && !out.contains("called from"),
            "{out}"
        );
    }
    let code = format!("{caller}\nconst discount = item => item.price;\n");
    let out = search(&[("app.js", &code)], Q, "outline", &[]);
    assert!(out.contains("called from line 1"), "{out}");
}

#[test]
fn inline_callback_dependencies_are_support_without_a_direct_call_label() {
    let js = "class Price {
    calculateDiscountedPrice(order) {
        return order.items.map(item => this.net(item));
    }
    net(item) {
        return item.cost * 0.8;
    }
}";
    let go = "package pricing
func calculateDiscountedPrice(order Order) int {
    return apply(order, func(amount int) int { return net(amount) })
}
func net(amount int) int { return amount * 8 / 10 }";
    for (file, code, body) in [
        ("cost.ts", js, "return item.cost * 0.8"),
        ("cost.go", go, "return amount * 8 / 10"),
    ] {
        let out = search(&[(file, code)], Q, "outline", &[]);
        assert!(out.contains(body) && !out.contains("called from"), "{out}");
    }
    let shadow = js.replace("item => this.net(item)", "net => net(order)");
    let out = search(&[("cost.ts", &shadow)], Q, "outline", &[]);
    assert!(
        !out.contains("item.cost * 0.8") && !out.contains("called from"),
        "{out}"
    );
}

#[test]
fn omitted_delegate_hint_follows_a_visible_call_and_replays_exactly() {
    let body = "def calculate_discounted_price(order):
    price = order.price
    return apply_discount(price, order)

def apply_discount(price, order):
    if order.loyalty:
        return price * 0.75
    return price
";
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("billing.py"), body).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("PROBE_SESSION_ID")
        .args(["search", Q, ".", "-o", "outline", "--max-results", "1"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(!text.contains("order.loyalty"), "{text}");
    let hints: Vec<serde_json::Value> = text
        .lines()
        .filter_map(|l| l.strip_prefix("Follow-up: "))
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(hints.len(), 1, "{text}");
    let hint = &hints[0];
    assert_eq!(hint["tool"], "extract");
    assert!(hint["reason"].as_str().unwrap().contains("line 3"));
    assert_eq!(hint["arguments"]["exact_lines"], true);
    let target = hint["arguments"]["targets"].as_str().unwrap();
    assert!(target.ends_with("billing.py:5-8"));
    let read = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .args(["extract", target, "--exact-lines", "-o", "json"])
        .output()
        .unwrap();
    assert!(
        read.status.success(),
        "{}",
        String::from_utf8_lossy(&read.stderr)
    );
    let page: serde_json::Value = serde_json::from_slice(&read.stdout).unwrap();
    assert_eq!(
        page["results"][0]["code"].as_str().unwrap().trim(),
        body.split_once("\n\n").unwrap().1.trim()
    );

    let files = [("billing.py", body)];
    let xml = search(&files, Q, "outline-xml", &["--max-results", "1"]);
    let document = roxmltree::Document::parse(&xml).unwrap();
    let follow = document
        .descendants()
        .find(|n| n.has_tag_name("follow_up"))
        .unwrap();
    let item: serde_json::Value = serde_json::from_str(follow.text().unwrap()).unwrap();
    assert_eq!(item["reason"], hint["reason"]);
    assert!(!search(&files, Q, "outline", &[]).contains("Follow-up:"));
    for source in [
        body.replace("price(order)", "price(order, apply_discount)"),
        body.replace("return apply_discount(", "return client.apply_discount("),
        format!("{body}\napply_discount = custom\n"),
        format!("{body}\ndef apply_discount(value):\n    return 0\n"),
    ] {
        let out = search(
            &[("billing.py", &source)],
            Q,
            "outline",
            &["--max-results", "1"],
        );
        assert!(!out.contains("Follow-up:"), "{out}");
    }
}

#[test]
fn short_supporting_constant_keeps_its_inline_units_for_citation() {
    let code = "const BASE_RATE = 0.75; // fraction, before taxes
function calculateDiscountedPrice(order) {
    return order.price * BASE_RATE;
}";
    let out = search(
        &[("app.js", code)],
        "calculateDiscountedPrice",
        "outline",
        &[],
    );
    assert!(out.contains(code.lines().next().unwrap()), "{out}");
    for other in [
        "configure(); // not a comment on the rate".to_owned(),
        format!("// {}", "filler".repeat(100)),
        "/* first\nlast */".to_owned(),
    ] {
        let source = code.replace("// fraction, before taxes", &other);
        let out = search(
            &[("app.js", &source)],
            "calculateDiscountedPrice",
            "outline",
            &[],
        );
        assert!(out.contains("const BASE_RATE = 0.75;"), "{out}");
        assert!(!out.contains(&other), "{out}");
    }
}

#[test]
fn hidden_first_call_does_not_mask_a_later_visible_call_to_the_same_target() {
    let mut body = String::from("def calculate_discounted_price(order):\n");
    for i in 0..50 {
        body.push_str(&format!("    if order == {i}:\n        return {i}\n"));
    }
    body.push_str("    if order.other:\n        lookup(0, dummy)\n    return lookup(order.price, order)\n\ndef lookup(price, order):\n    if order.loyalty_discount:\n        return price * 0.75\n    return price\n");
    let out = search(
        &[("billing.py", &body)],
        "How do we calculate the discounted price of an order with a loyalty bonus?",
        "outline",
        &["--max-results", "1"],
    );
    assert!(!out.contains("lookup(0, dummy)"), "{out}");
    assert!(
        out.contains("return lookup(order.price, order)")
            && out.contains("lookup invoked at line 104"),
        "{out}"
    );
    assert_eq!(out.matches("Follow-up:").count(), 1);
}
