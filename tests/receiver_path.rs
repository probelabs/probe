//! The called method can be absent even when its receiver and factory
//! are both visible in the selected source.
use std::process::Command;

fn search(source: &str, extra: &[&str]) -> String {
    query(source, "RenderPage createDrawer", extra)
}

fn query(source: &str, pattern: &str, extra: &[&str]) -> String {
    run(source, pattern, extra, None)
}

fn run(source: &str, pattern: &str, extra: &[&str], sibling: Option<&str>) -> String {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("render.go"), source).unwrap();
    if let Some(code) = sibling {
        std::fs::write(dir.path().join("another.go"), code).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env("HOME", dir.path())
        .args(["search", pattern, "."])
        .args(extra)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn source() -> String {
    format!(
        r#"package p
type Drawer struct{{}}
type OtherDrawer struct{{}}
func createDrawer() *Drawer {{
    return &Drawer{{}}
}}
func RenderPage(page string) int {{
    box := createDrawer()
    return box.Flush(page)
}}
{}
func (d *Drawer) Flush(page string) int {{
    if page == "" {{
        return 7191
    }}
    return len(page)
}}
func (d *OtherDrawer) Flush(page string) int {{
    return 2263
}}
"#,
        "\n".repeat(40)
    )
}

#[test]
fn the_factory_result_selects_one_owner_without_claiming_a_call_edge() {
    let page = search(&source(), &[]);
    assert!(
        page.contains("Related definition") && page.contains("7191"),
        "{page}"
    );
    assert!(!page.contains("2263"), "{page}");
    let limited = search(&source(), &["--max-results", "1"]);
    assert!(!limited.contains("7191"), "{limited}");
}

#[test]
fn a_chained_factory_must_be_an_unshadowed_bare_call() {
    let chained = source().replace(
        "box := createDrawer()\n    return box.Flush(page)",
        "return createDrawer().Flush(page)",
    );
    let page = search(&chained, &[]);
    assert!(page.contains("7191") && !page.contains("2263"), "{page}");
    for code in [
        chained.replace(
            "RenderPage(page string)",
            "RenderPage(page string, createDrawer func() *OtherDrawer)",
        ),
        chained.replace(
            "return createDrawer().Flush(page)",
            "return len(page) // createDrawer().Flush(page)",
        ),
        chained.replace(
            "return createDrawer().Flush(page)",
            "return len(\"createDrawer().Flush(page)\")",
        ),
        chained.replace(
            "return createDrawer().Flush(page)",
            "return provider.createDrawer().Flush(page)",
        ),
    ] {
        let page = search(&code, &[]);
        assert!(!page.contains("7191") && !page.contains("2263"), "{page}");
    }
}

#[test]
fn shadowing_rebinding_or_ambiguity_blocks_the_path() {
    for code in [
        source().replace(
            "box := createDrawer()",
            "type createDrawer = *OtherDrawer\n    box := createDrawer(nil)",
        ),
        source().replace(
            "createDrawer() *Drawer",
            "createDrawer() interface{ Flush(string) int }",
        ),
        source().replace(
            "RenderPage(page string)",
            "RenderPage(page string, createDrawer func() *OtherDrawer)",
        ),
        source().replace(
            "RenderPage(page string)",
            "RenderPage(page string, alt, createDrawer func() *OtherDrawer)",
        ),
        source().replace("box := createDrawer()", "var other, createDrawer = func() *OtherDrawer {return nil}, func() *OtherDrawer {return nil}\n    _ = other\n    box := createDrawer()"),
        source().replace("return box.Flush", "box = nil\n    return box.Flush"),
        source().replace("*OtherDrawer) Flush", "*Drawer) Flush"),
        source().replace(
            "return box.Flush(page)",
            "return len(page) // box.Flush(page)",
        ),
    ] {
        let page = search(&code, &[]);
        assert!(!page.contains("7191") && !page.contains("2263"), "{page}");
    }
}

#[test]
fn a_second_factory_in_the_same_package_blocks_the_path() {
    let page = run(
        &source(),
        "RenderPage createDrawer",
        &[],
        Some("package p\nfunc createDrawer() *OtherDrawer { return &OtherDrawer{} }\n"),
    );
    assert!(!page.contains("7191") && !page.contains("2263"), "{page}");
}

#[test]
fn a_standalone_outline_header_is_completed_only_once() {
    let code = source()
        .replace("createDrawer", "createPageDrawer")
        .replace("Flush(page string)", "Flush(raw string)")
        .replace("if page", "if raw")
        .replace(
            "return len(page)",
            &format!(
                "count := len(raw)\n{}    return count",
                "    count += 1\n".repeat(10)
            ),
        );
    let page = query(&code, "RenderPage Flush", &[]);
    assert!(page.contains("7191"), "{page}");
    assert_eq!(page.matches("func (d *Drawer) Flush").count(), 1, "{page}");
}

#[test]
fn visible_self_calls_only_extend_the_path_one_step() {
    let code = source().replace("return len(page)", "return d.width(page) + d.height(page)");
    let code = format!(
        "{code}
func (d *Drawer) width(page string) int {{
    return 4527 + d.adjust()
}}
func (d *Drawer) height(page string) int {{
    return 3178
}}
func (d *Drawer) adjust() int {{
    return 2751
}}
func (d *OtherDrawer) width(page string) int {{
    return 1783
}}
"
    );
    let page = search(&code, &[]);
    assert!(page.contains("4527") && page.contains("3178"), "{page}");
    assert!(!page.contains("2751") && !page.contains("1783"), "{page}");
    let shadowed = code.replace(
        "return d.width(page) + d.height(page)",
        "{\n        d := &OtherDrawer{}\n        return d.width(page)\n    }",
    );
    let page = search(&shadowed, &[]);
    assert!(!page.contains("4527") && !page.contains("3178"), "{page}");
}

#[test]
fn a_complete_switch_adds_its_branches_together_or_not_at_all() {
    let code = source().replace("return len(page)", "return d.layout(page)");
    let code = format!(
        "{code}
func (d *Drawer) layout(page string) int {{
    switch page {{
    case \"left\":
        return d.width(page)
    case \"right\":
        return d.height()
    default:
        return d.depth()
    }}
}}
func (d *Drawer) width(page string) int {{
    return 9751
}}
func (d *Drawer) height() int {{
    return 9713
}}
func (d *Drawer) depth() int {{
    return 9717
}}
"
    );
    let page = search(&code, &[]);
    for arm in ["9751", "9713", "9717"] {
        assert_eq!(page.matches(arm).count(), 1, "{page}");
    }
    let commented = code
        .replace("switch page {", "// Pick a layout.\n    switch page {")
        .replace(
            "case \"left\":",
            "case \"left\", \"start\": // shared width",
        )
        .replace("d.width(page)", "d.width(page + \"!\")");
    let page = search(&commented, &[]);
    for arm in ["9751", "9713", "9717"] {
        assert_eq!(page.matches(arm).count(), 1, "{page}");
    }
    for (src, flags) in [
        (code.clone(), vec!["--max-results", "8"]),
        (code.clone(), vec!["--max-tokens", "190"]),
        (code.replace("return d.depth()", "return 0"), vec![]),
        (
            code.replace("return d.depth()", "return other.depth()"),
            vec![],
        ),
        (
            code.replace(
                "return 9717",
                &format!("{}return 9717", "_ = 1\n".repeat(26)),
            ),
            vec![],
        ),
    ] {
        let page = search(&src, &flags);
        assert!(page.contains("switch page"), "{page}");
        for arm in ["9751", "9713", "9717"] {
            assert!(!page.contains(arm), "{page}");
        }
    }
}

#[test]
fn a_same_package_method_collision_blocks_the_path() {
    let page = run(
        &source(), "RenderPage createDrawer", &[],
        Some("package p\nfunc (d *Drawer) Flush(s string) int {return 5907} // RenderPage createDrawer\n"),
    );
    assert!(!page.contains("7191"), "{page}");
}

#[test]
fn a_visible_factory_can_reach_non_matching_package_methods() {
    let entry = "package p\nfunc Checkout(n int) int {\n    return newCart().Price(n)\n}\n";
    let peer = "package p\ntype cart struct { fee int }\nfunc newCart() *cart {\n    return &cart{fee: 12}\n}\nfunc (c *cart) Price(n int) int {\n    return c.total(n)\n}\nfunc (c *cart) total(n int) int {\n    return n + c.fee\n}\n";
    // A one-word entry can take the lexical path. The explicit pair
    // exercises the factory lookup with a visible declaration.
    let first = run(
        entry,
        "How does Checkout compute the final amount?",
        &[],
        Some(peer),
    );
    assert!(first.contains("return newCart().Price(n)"), "{first}");
    let pair = run(entry, "Checkout newCart", &[], Some(peer));
    assert!(pair.contains("return n + c.fee"), "{pair}");

    // Keep the sibling out of the lexical matches. Changing its package
    // should then remove both the factory and the related definitions.
    let renamed = entry.replace("Checkout", "ProcessOrder");
    let entry = renamed.as_str();
    let query = "How does ProcessOrder compute the final amount?";
    let page = run(entry, query, &[], Some(peer));
    assert!(
        page.contains("return n + c.fee")
            && page.contains("return c.total(n)")
            && page.contains("Related definition"),
        "{page}"
    );
    let different = run(
        entry,
        query,
        &[],
        Some(&peer.replace("package p", "package q")),
    );
    assert!(!different.contains("return n + c.fee"), "{different}");
    let limited = run(entry, query, &["--max-results", "1"], Some(peer));
    assert!(!limited.contains("return n + c.fee"), "{limited}");
}

#[test]
fn comparing_a_factory_result_does_not_rebind_the_receiver() {
    for check in ["box == nil", "nil == box", "box != nil && page == \"\""] {
        let guarded = source().replace(
            "return box.Flush(page)",
            &format!("if {check} {{ return 0 }}\n    return box.Flush(page)"),
        );
        let page = search(&guarded, &[]);
        assert!(page.contains("7191") && !page.contains("2263"), "{page}");
        let rebound = guarded.replace("return 0", "box = nil");
        let page = search(&rebound, &[]);
        assert!(!page.contains("7191") && !page.contains("2263"), "{page}");
    }
}

#[test]
fn repeated_name_fragments_share_a_read_slot_but_literal_identifiers_do_not() {
    let mut code = String::from(
        r#"package render
type Store struct { cacheList map[string]int }
func (s *Store) fetchInvoiceCode() int {
    return s.cacheList["invoice"]
}
"#,
    );
    for name in ["Order", "Price", "Item", "Value", "Article"] {
        code.push_str(&format!(
            "func (s *Store) fetch{name}() int {{
    return s.cacheList[\"{name}\"]
}}
"
        ));
    }
    let request = "fetchInvoiceCode cache digits invoice prefix";
    let exact = code.replace("cacheList", "cache");
    for (body, pattern, expected) in [
        (&code, request, 1),
        (&exact, request, 4),
        (
            &code,
            "fetchInvoiceCode Fetch Cache digits invoice prefix",
            4,
        ),
    ] {
        let output = query(
            body,
            pattern,
            &["--session", "trial", "--format", "outline", "--allow-tests"],
        );
        assert_eq!(
            output.matches("matching identifiers").count(),
            expected,
            "{output}"
        );
    }
}

#[test]
fn a_named_factory_can_share_the_visible_receivers_scope() {
    for (extension, operations, factory) in [
        (
            "go",
            "package cfg\ntype DiskPort int\nfunc (d *DiskPort) Flush() error {\n    *d = 739\n    return nil\n}\n",
            "func Empty() DiskPort {\n    return factory(999)\n}\n",
        ),
        (
            "rs",
            "struct DiskPort(u32);\nimpl DiskPort {\n    fn Flush(&mut self) {\n        self.0 = 739;\n    }\n}\n",
            "fn Empty() -> DiskPort {\n    factory(999)\n}\n",
        ),
        (
            "ts",
            "class DiskPort {\n    val = 0\n    Flush() {\n        this.val = 739\n    }\n}\n",
            "function Empty(): /* default */ DiskPort {\n    return factory(999)\n}\n",
        ),
        (
            "py",
            "class DiskPort:\n    def Flush(self):\n        self.val = 739\n        return None\n",
            "def Empty() -> DiskPort:\n    return factory(999)\n",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let prefix = if extension == "go" { "package cfg\n" } else { "" };
        std::fs::write(
            dir.path().join(format!("variant.{extension}")),
            format!("{prefix}{}", factory.replace("999", "444")),
        )
        .unwrap();
        let mut cases = vec![(factory.to_owned(), true), (factory.replacen("DiskPort", "OtherPort", 1), false)];
        let shadow = match extension {
            "go" => Some("Empty[DiskPort any]()"),
            "ts" | "rs" => Some("Empty<DiskPort>()"),
            _ => None,
        };
        if let Some(decl) = shadow {
            cases.push((factory.replace("Empty()", decl), false));
        }
        for (i, (definition, expected)) in cases.into_iter().enumerate() {
            std::fs::write(dir.path().join(format!("module.{extension}")), format!("{operations}\n{definition}")).unwrap();
            let output = Command::new(env!("CARGO_BIN_EXE_probe"))
                .current_dir(dir.path())
                .env_remove("PROBE_SESSION_ID")
                .env("HOME",dir.path())
                .args(["search", "DiskPort Flush Empty", ".", "--format", "outline", "--session", &format!("search-{i}"), "--allow-tests", "--max-tokens", "5000"])
                .output().unwrap();
            assert!(output.status.success(), "{output:?}");
            let page=String::from_utf8(output.stdout).unwrap();
            assert!(page.contains("739"), "{extension}: {page}");
            assert_eq!(page.contains("999"), expected, "{extension}: {page}");
            if expected {
                assert!(!page.contains("444"), "{extension}: {page}");
            }
        }
    }
}
