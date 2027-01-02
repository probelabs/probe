//! A short name can suggest several declarations without identifying an owner.
use std::{fs, process::Command};
use tempfile::TempDir;

fn project(files: &[(&str, &str)]) -> TempDir {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("src");
    fs::create_dir(&src).unwrap();
    for (name, contents) in files {
        fs::write(src.join(name), contents).unwrap();
    }
    root
}

fn search(root: &TempDir, query: &str, tokens: &str, flags: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root.path().join("src"))
        .env("HOME", root.path())
        .env("USERPROFILE", root.path())
        .env("XDG_CACHE_HOME", root.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", query, ".", "--max-tokens", tokens])
        .args(flags)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn mixed(name: &str) -> TempDir {
    // The matching comments make the lexical spans wider than the declarations.
    // Enough strings resemble calls to fill the page before the real invocation.
    let go = "package work
// send a request.
func send(x int) int {
    return x + 74
}
";
    let rust = "// send another request.
pub fn send(x: i32) -> i32 {
    x - 31
}
";
    let mut notes = String::new();
    for i in 0..20 {
        notes.push_str(&format!(
            "def label_{i}():\n    return 'send send(x) send batch {i:02}'\n\n"
        ));
    }
    notes.push_str("def publish(payload):\n    return send(encode(payload))\n");
    project(&[
        ("queue.go", &go.replace("send", name)),
        ("site.rs", &rust.replace("send", name)),
        ("notes.py", &notes.replace("send", name)),
    ])
}

#[test]
fn a_declaration_already_in_the_tail_can_lead_with_its_body() {
    let root = project(&[
        (
            "Depot.java",
            r#"class Depot {
    int load(int id) {
        verify(id);
        dispatch(id);
        log(id);
        return id * 341;
    }
    int load() { return this.id; }
    int load(long id) { return (int)id; }
    int load(String id) { return id.length(); }
    int load(boolean flag) { return 1; }
    int load(Object value) { return 126; }
    int load(char key) { return 33; }
    int load(double cost) { return (int)cost; }
}
"#,
        ),
        (
            "Route.java",
            "class Route {\n  int call() { return depot.load(33); }\n}\n",
        ),
    ]);
    let text = search(&root, "load", "500", &[]);
    assert!(
        text.contains("return id * 341") && text.contains("depot.load(33)"),
        "{text}"
    );
    assert!(!text.contains("Implementation"), "{text}");
}

#[test]
fn mixed_sections_keep_comments_without_repeating_indented_signatures() {
    let root = project(&[(
        "Fuel.java",
        r#"class Fuel {
    // load feeds the primary instance
    int load(int id) {
        verify(id);
        dispatch(id);
        log(id);
        return id * 341;
    }
    int load(long id) { return 778; }
}
"#,
    )]);
    for format in ["outline", "outline-xml"] {
        let text = search(&root, "load", "500", &["--format", format]);
        for line in [
            "load feeds the primary instance",
            "int load(int id)",
            "return id * 341",
            "return 778",
        ] {
            assert_eq!(text.matches(line).count(), 1, "{text}");
        }
    }
}

#[test]
fn a_late_declarations_undelivered_comment_is_still_pageable() {
    for name in ["load", "put", "transform"] {
        for format in ["outline", "outline-xml"] {
            for count in [20, 21, 30] {
                let root = project(&[(
                    "Shelf.java",
                    &r#"class Shelf {
    // transform KEEP_NOTE
    int transform() {
        check();
        return 124;
    }
    int transform(long n) {
        return 234;
    }
}
"#
                    .replace("transform", name),
                )]);
                for i in 0..count {
                    fs::write(
                        root.path().join(format!("src/Class{i}.java")),
                        format!("class Class{i} {{ int use{i}() {{ return shelf.{name}(); }} }}\n"),
                    )
                    .unwrap();
                }
                let mut pages = String::new();
                for _ in 0..6 {
                    let text = search(
                        &root,
                        name,
                        "500",
                        &["--format", format, "--session", "late"],
                    );
                    if !text.contains("File: ") && !text.contains("<file path=") {
                        break;
                    }
                    pages.push_str(&text);
                }
                for line in ["KEEP_NOTE", "return 124;", "return 234;"] {
                    assert_eq!(
                        pages.matches(line).count(),
                        1,
                        "{name} {format} {count}\n{pages}"
                    );
                }
                assert_eq!(
                    pages.matches(&format!("return shelf.{name}();")).count(),
                    count,
                    "{pages}"
                );
            }
        }
    }
}

#[test]
fn a_compact_first_page_explains_how_to_request_more_uses() {
    let root = mixed("load");
    let first = search(&root, "load", "20000", &[]);
    assert!(first.contains("explicit --max-results"), "{first}");
    let expanded = search(&root, "load", "20000", &["--max-results", "100"]);
    assert!(!expanded.contains("explicit --max-results"), "{expanded}");
    assert!(
        expanded.matches("batch ").count() > first.matches("batch ").count(),
        "{first}\n{expanded}"
    );
}

#[test]
fn mixed_page_keeps_the_caller_and_advances_the_same_session() {
    for (name, format) in [("put", "outline"), ("fetch", "outline-xml")] {
        let root = mixed(name);
        let args = ["--session", "paging", "--format", format];
        let first = search(&root, name, "200", &args);
        let next = search(&root, name, "200", &args);

        assert_eq!(
            first.matches("Candidate (owner unverified)").count(),
            2,
            "{first}"
        );
        assert!(!next.contains("Candidate ("), "{next}");
        for marker in [
            format!("func {name}("),
            format!("fn {name}("),
            "x + 74".into(),
            "x - 31".into(),
            format!("return {name}(encode(payload))"),
        ] {
            assert_eq!(
                first.matches(marker.as_str()).count(),
                1,
                "{marker}\n{first}"
            );
            assert!(!next.contains(&marker), "{marker}\n{next}");
        }
        assert!(
            first.contains("batch ") && next.contains("batch "),
            "{first}\n{next}"
        );
        for i in 0..20 {
            let label = format!("batch {i:02}");
            assert!(
                !(first.contains(&label) && next.contains(&label)),
                "{label}\n{first}\n{next}"
            );
        }
    }
}

#[test]
fn explicit_search_modes_and_limits_keep_their_own_selection() {
    let root = mixed("send");
    for (query, flags) in [
        ("send", &["--exact"][..]),
        ("\"send\"", &[]),
        ("send", &["--reranker", "lexical"]),
        ("send", &["--no-merge"]),
        ("send", &["--max-bytes", "10000"]),
    ] {
        let page = search(&root, query, "2000", flags);
        assert!(
            !page.contains("Candidate (")
                && page.contains("func send(")
                && page.contains("return send(encode(payload))"),
            "{query} {flags:?}\n{page}"
        );
    }
    let forced = search(&root, "send", "2000", &["--reranker", "definitions"]);
    assert!(
        forced.contains("Implementation") && !forced.contains("Candidate ("),
        "{forced}"
    );
    let one = search(&root, "send", "2000", &["--max-results", "1"]);
    assert!(
        !one.contains("Candidate (") && one.matches("File: ").count() == 1,
        "{one}"
    );
}

#[test]
fn receiver_groups_keep_contracts_and_visible_replacements() {
    for (path, source, context) in [
        (
            "reader.ts",
            "interface Reader { readValue(): number; }
class First implements Reader {
    readValue(): number { return 351; }
}
class Second implements Reader {
    readValue(): number { return 421; }
}
",
            "interface Reader",
        ),
        (
            "reader.go",
            "package store
type Reader interface {
    readValue() int
}
type First struct{}
func (a First) readValue() int {
    return 351
}
type Second struct{}
func (b Second) readValue() int {
    return 421
}
",
            "readValue() int",
        ),
        (
            "reader.js",
            "class First {
    readValue() { return 351; }
}
class Second {
    readValue() { return 421; }
}
First.prototype.readValue = Second.prototype.readValue
",
            "First.prototype.readValue = Second.prototype.readValue",
        ),
    ] {
        for fmt in ["outline", "outline-xml"] {
            let root = project(&[(path, source)]);
            let flags = ["--format", fmt, "--session", "bodies"];
            let first = search(&root, "readValue", "2000", &flags);
            let second = search(&root, "readValue", "2000", &flags);
            assert!(
                !first.contains("Implementation") && first.contains(context),
                "{path} {first}"
            );
            if path.ends_with(".go") {
                assert!(first.contains("type Reader interface"), "{first}");
            }
            for body in ["return 351", "return 421"] {
                assert_eq!(first.matches(body).count(), 1, "{path} {first}");
                assert!(!second.contains(body), "{path} {second}");
            }
        }
    }
}

#[test]
fn typescript_return_types_and_qualified_calls_do_not_consume_the_ast_shortlist() {
    for (ext, candidate, noise) in [
        ("ts", "class Depot {\n  load(x: number): number | null {\n    validate(x);\n    return x + 912;\n  }\n}\n", "interface Input {\n  load(x: number): number;\n}\n"),
        ("cpp", "int Depot::load(int x) {\n    validate(x);\n    return x + 912;\n}\n", "int run() {\n  Depot::load(54);\n  return Depot::load(31);\n}\n"),
        ("ts", "class Depot {\n  load(x: number): number\n  {\n    validate(x);\n    return x + 912;\n  }\n}\n", "interface Input {\n  load(x: number): number\n}\n"),
        ("cpp", "int Depot::load(int x)\n{\n    validate(x);\n    return x + 912;\n}\n", "int run() {\n  return Depot::load(31); // forward\n}\n"),
    ] {
        let root = project(&[(&format!("ZDepot.{ext}"),candidate)]);
        for i in 0..26 {
            fs::write(root.path().join(format!("src/First{i}.{ext}")),noise).unwrap();
        }
        let page=search(&root,"load","1000",&[]);
        assert!(page.contains("x + 912") && page.contains("owner unverified"),"{ext} {page}");
    }
}

#[test]
fn filters_keep_out_of_scope_declarations_off_the_page() {
    let root = mixed("send");
    let scoped = search(&root, "send ext:go", "2000", &[]);
    assert!(
        !scoped.contains("Candidate (") && scoped.contains("x + 74") && !scoped.contains("x - 31"),
        "{scoped}"
    );
    let rust = search(&root, "send", "2000", &["--language", "rust"]);
    assert!(
        rust.contains("x - 31") && !rust.contains("x + 74") && !rust.contains("batch "),
        "{rust}"
    );
}

#[test]
fn test_declarations_are_never_candidates_even_when_searchable() {
    let root = project(&[
        ("worker_test.go", "package work\n// send a request.\nfunc send(x int) int { return x + 701 }\n"),
        ("site.rs", "#[cfg(test)]\nmod hidden {\n    // send a request.\n    pub fn send(x: i32) -> i32 { x - 930 }\n}\n"),
        ("client.py", "def publish(x):\n    return send(x)\n"),
    ]);
    let page = search(&root, "send", "1000", &[]);
    assert!(
        page.contains("return send(x)") && !page.contains("x + 701") && !page.contains("x - 930"),
        "{page}"
    );
    let allowed = search(&root, "send", "1000", &["--allow-tests"]);
    assert!(
        allowed.contains("x + 701")
            && allowed.contains("x - 930")
            && !allowed.contains("Candidate ("),
        "{allowed}"
    );
}

#[test]
fn a_shared_row_keeps_the_neighboring_call_intact() {
    let row = "pub fn send(x: i32) -> i32 { x - 31 } fn peer() -> i32 { send(123) }";
    let root = project(&[("site.rs", &format!("// send a request.\n{row}\n"))]);
    let page = search(&root, "send", "1000", &[]);
    assert!(
        !page.contains("Candidate (") && page.contains(row),
        "{page}"
    );
}

#[test]
fn named_setter_groups_keep_the_field_consumer() {
    let root = project(&[(
        "config.rs",
        r#"struct Config { item_limit: usize }
impl Config {
    pub fn item_limit(&mut self, max: usize) {
        self.item_limit = max;
    }
}
struct Builder { config: Config }
impl Builder {
    pub fn item_limit(&mut self, max: usize) {
        self.config.item_limit(max);
    }
}
fn within_budget(c: &Config, used: usize) -> bool {
    used <= c.item_limit
}
"#,
    )]);
    let page = search(&root, "item_limit", "2000", &[]);
    assert!(
        page.contains("used <= c.item_limit") && page.contains("self.config.item_limit(max)"),
        "{page}"
    );
}

#[test]
fn competing_setters_leave_room_for_the_decision() {
    let root = project(&[(
        "config.rs",
        r#"struct Config { item_limit: usize }
impl Config {
    pub fn item_limit(&mut self, max: usize) {
        self.item_limit = max;
    }
}
struct Builder { item_limit: usize }
impl Builder {
    pub fn item_limit(&mut self, max: usize) {
        self.item_limit = max;
    }
}
fn within_budget(c: &Config, used: usize) -> bool {
    if used <= c.item_limit {
        return true;
    }
    false
}
"#,
    )]);
    let page = search(&root, "item_limit", "2000", &[]);
    assert!(
        page.contains("self.item_limit = max")
            && page.contains("if used <= c.item_limit")
            && page.contains("return true;"),
        "{page}"
    );
}

#[test]
fn receiver_outlines_keep_matching_rows_across_the_session() {
    // Exercise a compact group and a method too large for a group.
    for gap in [4, 9] {
        let mut src = String::from(
            "package app\ntype A struct{}\ntype B struct{}\nfunc (a A) readValue(x int) int {\n",
        );
        for i in 0..16 {
            src.push_str(&"    x += 1\n".repeat(gap));
            src.push_str(&format!("    log(\"readValue item {i:02}\")\n"));
        }
        src.push_str("    return x\n}\nfunc (b B) readValue() int { return 512 }\n");
        let root = project(&[("large.go", &src)]);
        let args = ["--session", "receivers"];
        let first = search(&root, "readValue", "5000", &args);
        let second = search(&root, "readValue", "5000", &args);
        let expected = if gap == 4 {
            "Candidate (outline, owner unverified)"
        } else {
            "Implementation (outline)"
        };
        assert!(first.contains(expected), "{expected}\n{first}");
        // The two renderers use different gap markers.
        assert!(first.matches("x += 1").count() < 16 * gap, "{first}");
        for i in 0..16 {
            let key = format!("readValue item {i:02}");
            assert_eq!(
                first.matches(&key).count() + second.matches(&key).count(),
                1,
                "{key}\n{first}\n{second}"
            );
        }
    }
}

#[test]
fn compacted_candidate_keeps_distant_matches_inside_the_body() {
    let padding = "    x += 1\n".repeat(30);
    let source = format!(
        "package app
// send an envelope.
func send(x int) int {{
{padding}    log(\"send before\")
{padding}    log(\"send after\")
{padding}    return x + 74
}}
"
    );
    let root = project(&[("large.go", &source)]);
    let page = search(&root, "send", "2000", &[]);
    assert!(
        page.contains("Candidate (outline, owner unverified)") && page.contains("lines omitted"),
        "{page}"
    );
    for marker in ["send an envelope", "send before", "send after"] {
        assert_eq!(page.matches(marker).count(), 1, "{marker}\n{page}");
    }
}

const PREMIUM_QUERY: &str = r#""calculatePremium" OR "minimumCharge" OR "roundInvoice""#;

// Rank callers ahead of the declaration so it actually needs a body expansion.
fn premium_project(ext: &str, declaration: &str) -> TempDir {
    let root = project(&[(&format!("Premium.{ext}"), declaration)]);
    let call = "roundInvoice(minimumCharge(calculatePremium(x)))";
    for i in 0..5 {
        let caller = match ext {
            "go" => format!("package billing\nfunc charge{i}(x int) int {{ return {call} }}\n"),
            "java" | "cs" => {
                format!("class Region{i} {{ int charge(int x) {{ return {call}; }} }}\n")
            }
            "js" | "ts" => format!("function charge{i}(x) {{ return {call}; }}\n"),
            _ => format!("int charge{i}(int x) {{ return {call}; }}\n"),
        };
        fs::write(root.path().join(format!("src/Region{i}.{ext}")), caller).unwrap();
    }
    root
}

#[test]
fn an_expensive_body_does_not_block_a_smaller_one_in_the_same_file() {
    let large = format!(
        "func calculatePremium(x int) int {{\n{}    return x\n}}\n",
        "    x += (x * 45 + 9999) / 10000\n".repeat(22)
    );
    let small = "func minimumCharge(x int) int {
    base := x + 10
    fee := base / 5
    total := base + fee
    total += 40
    total -= 5
    total += 9
    total *= 2
    total /= 3
    return total
}
";
    for bodies in [format!("{large}\n{small}"), format!("{small}\n{large}")] {
        let root = premium_project("go", &format!("package billing\n\n{bodies}"));
        fs::write(
            root.path().join("src/round.go"),
            "package billing\nfunc roundInvoice(x int) int { return (x + 4) / 5 * 5 }\n",
        )
        .unwrap();
        for cap in ["600", "900"] {
            let page = search(&root, PREMIUM_QUERY, cap, &[]);
            for line in [
                "func calculatePremium(",
                "func minimumCharge(",
                "fee := base / 5",
                "return total",
                "func roundInvoice(",
            ] {
                assert!(page.contains(line), "{cap} {line}\n{page}");
            }
            assert_eq!(page.contains("x * 45"), cap == "900", "{page}");
        }
    }
}

#[test]
fn named_bodies_follow_the_identifier_across_headers_and_bindings() {
    let body = "    x += 10;\n    x *= 3;\n    x -= x / 5;\n    x += 9;\n    x *= 2;\n    x -= 4;\n    x += 1;\n    x *= 5;\n    return x / 2;";
    for (ext, header, end) in [
        (
            "java",
            "class Premium {\n@Deprecated\npublic int calculatePremium(int x) {",
            "}\n}",
        ),
        (
            "cs",
            "class Premium {\n[System.Obsolete]\npublic int calculatePremium(int x) {",
            "}\n}",
        ),
        ("c", "static inline int\ncalculatePremium(int x) {", "}"),
        ("cpp", "static inline int\ncalculatePremium(int x) {", "}"),
        (
            "ts",
            "class Premium {\n@Memoize()\ncalculatePremium(x: number) {",
            "}\n}",
        ),
        (
            "ts",
            "export const calculatePremium = (x: number) => {",
            "};",
        ),
        ("js", "export const calculatePremium = function(x) {", "};"),
        ("js", "export const calculatePremium = x => {", "};"),
        ("js", "const calculatePremium = x => {", "};"),
        ("ts", "const calculatePremium = function(x: number) {", "};"),
    ] {
        let root = premium_project(ext, &format!("{header}\n{body}\n{end}\n"));
        let page = search(&root, PREMIUM_QUERY, "20000", &[]);
        for line in body.lines() {
            assert!(page.contains(line.trim()), "{ext} {header}\n{page}");
        }
    }
}

#[test]
fn a_named_arrow_does_not_restore_its_sibling_variable() {
    let root = premium_project(
        "ts",
        "export const calculatePremium = (x: number) => {
    x += 10;
    x *= 3;
    x -= x / 5;
    x += 9;
    return x / 2;
}, sibling = (x: number) => {
    x += 877;
    x -= 3;
    x *= 5;
    x /= 3;
    return x;
};
",
    );
    let page = search(&root, PREMIUM_QUERY, "20000", &[]);
    assert!(page.contains("const calculatePremium ="), "{page}");
    assert!(!page.contains("x += 877"), "{page}");
}
