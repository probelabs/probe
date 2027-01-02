//! Optional reads must remain useful when copied into an exact extract.
use std::process::Command;
use tempfile::TempDir;

fn run(dir: &TempDir, args: &[&str]) -> String {
    run_at(dir, dir, args)
}

fn run_at(dir: &TempDir, home: &TempDir, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", home.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

const QUESTION: &str = "How does computeTax work?";
const JS: &str = "function computeTax(miles) {\n    return miles + 5;\n}\n";

fn project(file: &str, source: &str) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(file), source).unwrap();
    dir
}

fn query(dir: &TempDir, q: &str, label: &str, opts: &[&str]) -> String {
    let mut args = vec!["search", q, ".", "--session", label];
    args.extend(opts);
    run(dir, &args)
}

fn invoice_project() -> TempDir {
    let source = format!(
        "{JS}\nfunction invoice(miles) {{\n let amount = computeTax(miles);\n{}{} return amount;\n}}\n",
        " amount++;\n".repeat(12),
        " if (amount < 42) return 0;\n".repeat(70)
    );
    project("bill.js", &source)
}

#[test]
fn a_hidden_match_outranks_unrelated_branches_and_keeps_the_outline_small() {
    let dir = invoice_project();
    let page = query(&dir, QUESTION, "first", &[]);
    assert!(
        page.contains("Optional reads") && !page.contains("let amount"),
        "{page}"
    );
    let xml = query(&dir, QUESTION, "xml", &["--format", "outline-xml"]);
    let doc = roxmltree::Document::parse(&xml).unwrap();
    let rows: Vec<_> = doc
        .descendants()
        .filter(|n| n.has_tag_name("read_option"))
        .collect();
    assert_eq!(rows.len(), 1, "{xml}");
    assert_eq!(rows[0].attribute("symbol"), Some("invoice"));
    let target = rows[0].attribute("target").unwrap();
    assert!(page.contains(target), "{page}");
    let result: serde_json::Value = serde_json::from_str(&run(
        &dir,
        &["extract", target, "--exact-lines", "--format", "json"],
    ))
    .unwrap();
    let code = result["results"][0]["code"].as_str().unwrap();
    assert!(
        code.contains("let amount = computeTax(miles)") && code.lines().count() <= 45,
        "{code}"
    );
    let next = query(&dir, QUESTION, "first", &[]);
    assert!(!next.contains("Optional reads"), "{next}");
}

#[test]
fn a_test_on_the_same_physical_line_cannot_enter_a_suggested_read() {
    let source = format!("{JS}\nfunction invoice(miles) {{\n return computeTax(miles)+1;\n}}");
    let dir = project("bill.js", &source);
    let page = query(&dir, QUESTION, "normal", &[]);
    assert!(page.contains("invoice ·"), "{page}");
    std::fs::write(
        dir.path().join("bill.js"),
        format!("{source} test('sidecar',()=>expect(1));\n"),
    )
    .unwrap();
    let protected = query(&dir, QUESTION, "blocked", &[]);
    assert!(!protected.contains("invoice ·"), "{protected}");
}

#[test]
fn short_limits_explicit_syntax_and_non_session_searches_do_not_enroll() {
    let dir = project(
        "bill.js",
        &format!("{JS}\nfunction invoice(miles) {{\n return computeTax(miles)+1;\n}}"),
    );
    assert!(!run(&dir, &["search", QUESTION, "."]).contains("Optional reads"));
    for (i, args) in [
        vec!["--max-tokens", "1999"],
        vec!["--max-results", "1"],
        vec!["--max-bytes", "2000"],
        vec!["--exact"],
        vec!["--no-merge"],
        vec!["--dry-run"],
    ]
    .iter()
    .enumerate()
    {
        let output = query(&dir, QUESTION, &format!("limits{i}"), args);
        assert!(!output.contains("Optional reads"), "{output}");
    }
}

#[test]
fn a_qualified_query_does_not_offer_other_receivers_with_the_same_name() {
    let mut source = String::new();
    for name in [
        "Tram", "Car", "Bus", "Scooter", "Train", "Plane", "Ferry", "Bike",
    ] {
        source.push_str(&format!("class {name}:\n    def fare_amount(self, miles):\n        total = self.rate * miles\n        return total + 1\n\n"));
    }
    let dir = project("fare.py", &source);
    let page = query(&dir, "How does Tram.fare_amount work?", "scoped", &[]);
    assert!(
        page.contains("fare_amount")
            && !page
                .lines()
                .any(|l| l.starts_with("- ") && l.contains("  fare_amount ·")),
        "{page}"
    );
}

#[test]
fn first_page_and_continuation_belong_to_the_search_root() {
    let home = tempfile::tempdir().unwrap();
    let a = invoice_project();
    let b = invoice_project();
    let search = |project: &TempDir, path: &str| {
        run_at(
            project,
            &home,
            &[
                "search",
                QUESTION,
                path,
                "--session",
                "shared",
                "--format",
                "outline-xml",
            ],
        )
    };
    for project in [&a, &b] {
        let first = search(project, ".");
        assert!(first.contains("<session>shared</session>"), "{first}");
        assert!(first.contains("<read_option "), "{first}");
    }
    for project in [&a, &b] {
        let next = search(&home, project.path().to_str().unwrap());
        assert!(!next.contains("<read_option "), "{next}");
        assert!(next.contains("let amount"), "{next}");
    }
}

#[test]
fn automatic_dependencies_require_a_local_receiver_and_leave_paging_alone() {
    let dir = project(
        "lib.rs",
        r#"struct Shelf { entries: Vec<u8> }
impl Shelf {
    fn load(&self) -> usize {
        self.resolve() + self.entries.len()
    }
    fn clear(&mut self) {
        self.entries.clear();
    }
    fn len(&self) -> usize {
        123456789
    }
    fn resolve(&self) -> usize {
        87654321
    }
}
"#,
    );
    let title = "Supporting context · local dependencies";
    for opening in [
        run(&dir, &["search", "load clear", "."]),
        query(&dir, "load clear", "normal", &[]),
    ] {
        let (_, helper) = opening
            .split_once(title)
            .unwrap_or_else(|| panic!("{opening}"));
        assert!(
            helper.contains("87654321") && !helper.contains("123456789"),
            "{opening}"
        );
        assert_eq!(opening.matches("fn resolve").count(), 1);
    }
    for page in [
        query(&dir, "load clear", "normal", &[]),
        query(&dir, "load clear", "filtered", &["--max-results", "2"]),
        query(&dir, "load clear", "tiny", &["--max-tokens", "500"]),
        query(&dir, "load clear", "xml", &["--format", "outline-xml"]),
    ] {
        assert!(!page.contains(title), "{page}");
    }
}

#[test]
fn local_functions_keep_their_bindings_and_large_helpers_stay_compact() {
    let source = |body: &str| {
        format!(
            "function store(){{
    function load(key) {{
        var x = resolve(key);
        return x;
    }}
    function clear(){{
        this.table = {{}};
    }}
    function resolve(key) {{
{body}
        return this.table[key];
    }}
    return {{load, clear}};
}}
"
        )
    };
    let dir = project("store.js", &source(""));
    let opening = query(&dir, "load clear", "small", &[]);
    assert!(opening.contains("return this.table[key];"), "{opening}");
    let dir = project("store.js", &source(&"        key += 1;\n".repeat(100)));
    let opening = query(&dir, "load clear", "large", &[]);
    assert!(
        opening.contains("var x = resolve(key);") && !opening.contains("key += 1;"),
        "{opening}"
    );
}

#[test]
fn a_method_and_a_free_function_are_not_interchangeable() {
    for (call, other) in [
        ("self.resolve(key)", "def resolve(key):\n    return 12153"),
        (
            "resolve(key)",
            "    def resolve(self, key):\n        return 12153",
        ),
    ] {
        let src = format!("from utils import resolve\nclass Child(Parent):\n    def load(self, key):\n        return {call}\n    def clear(self):\n        self.items.clear()\n{other}\n");
        let dir = project("store.py", &src);
        let page = query(&dir, "load clear", "free", &[]);
        assert!(page.contains(call) && !page.contains("12153"), "{page}");
    }
}

#[test]
fn reading_a_counter_does_not_imply_calling_its_reset_method() {
    let directory = project(
        "tracker.py",
        r#"class Tracker:
    def advance(self):
        self.count += 1
        return self.current()
    def current(self):
        return self.count
    def reset(self):
        self.count = 0
"#,
    );
    let page = query(&directory, "advance current", "ordinary", &[]);
    assert!(
        page.contains("self.count += 1") && !page.contains("self.count = 0"),
        "{page}"
    );
}

#[test]
fn a_free_function_with_the_same_name_as_a_method_requires_a_verified_call() {
    let code = r#"class Box {
  read (key) {
    return read(this, key, true)
  }
  peek (key) {
    return read(this, key, false)
  }
}
const read = (self, key, consume) => {
  const item = self.map[key]
  if (item && consume) {
    delete self.map[key]
  }
  return item
}
"#;
    let dir = project("box.js", code);
    let page = query(&dir, "read peek", "free", &[]);
    assert_eq!(page.matches("delete self.map").count(), 1, "{page}");
    for other in [
        code.replace("(key) {", "(key, read) {"),
        format!("{code}\nread = other;\n"),
        format!("{code}\nfunction read(x) {{return x+1;}}\n"),
        code.replace("return read(this,", "return this.read("),
        code.replace("const read =", "let read ="),
        code.replace("(key) {", "(key, read) {")
            .replace("return read(this,", "this.read(); return read(this,"),
    ] {
        let dir = project("box.js", &other);
        let page = query(&dir, "read peek", "shadow", &[]);
        assert!(!page.contains("delete self.map"), "{page}");
    }
}

#[test]
fn local_macro_bodies_require_a_unique_preceding_definition() {
    let body = r#"macro_rules! measure {
    ($expr:expr) => {
        $expr + 2415
    };
}
"#;
    let code = r#"fn load(v: usize) -> usize {
    measure!(v)
}
fn clear() -> usize {
    17
}
"#;
    let dir = project("lib.rs", &format!("{body}{code}"));
    let page = query(&dir, "load clear", "macro", &[]);
    assert_eq!(page.matches("2415").count(), 1, "{page}");
    for other in [format!("{code}{body}"), format!("{body}{body}{code}")] {
        let dir = project("lib.rs", &other);
        let page = query(&dir, "load clear", "ambiguous", &[]);
        assert!(!page.contains("2415"), "{page}");
    }
}

#[test]
fn a_callback_parameter_shadows_even_a_unique_module_function() {
    for (path, code) in [
        ("store.py", "def load(key):\n    return resolve(key)\n\ndef clear():\n    return 13\n\ndef resolve(key):\n    return 91234\n"),
        ("store.js", "function load(key) {\n  return resolve(key);\n}\nfunction clear() {\n  return 13;\n}\nfunction resolve(key) {\n  return 91234;\n}\n"),
    ] {
        for shadow in [false,true] {
            let src = if shadow {code.replace("load(key)", "load(key, resolve)")} else {code.to_owned()};
            let dir = project(path,&src);
            let text = query(&dir,"load clear","callback",&["--max-tokens","5000"]);
            assert_eq!(text.contains("91234"),!shadow,"{path} {text}");
        }
    }
}

#[test]
fn python_variadic_parameters_do_not_suggest_module_functions() {
    for parameter in ["*resolve", "**resolve"] {
        let code = format!("def load(key, {parameter}):\n    return resolve(key)\n\ndef clear():\n    return 13\n\ndef resolve(key):\n    return 91234\n");
        let dir = project("store.py", &code);
        let text = query(&dir, "load clear", "variadic", &[]);
        assert!(!text.contains("91234"), "{text}");
    }
}
