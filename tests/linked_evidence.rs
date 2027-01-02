//! Real CLI checks for bounded, source-backed dependency retrieval.
use std::{fs, process::Command};

fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, code) in files {
        let path = dir.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, code).unwrap();
    }
    dir
}

fn search(files: &[(&str, &str)], question: &str, args: &[&str]) -> String {
    search_in(&project(files), question, args)
}

fn search_in(dir: &tempfile::TempDir, question: &str, args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .env("HOME", dir.path())
        .args(["search", question, ".", "--format", "outline"])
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

#[test]
fn second_page_pairs_a_promoted_calculation_with_its_importing_caller() {
    let dir = project(&[
        (
            "freight.py",
            r#"def calculate_freight(weight, zone):
    cost = weight * zone_rate(zone)
    return round(cost, 2)


def zone_rate(zone):
    return 4 if zone == "remote" else 2


def freight_surcharge(weight, zone):
    freight = calculate_freight(weight, zone)
    return freight + max(5, weight // 2)


def calculate_parcel_weight(items):
    return sum(item.weight for item in items)
"#,
        ),
        (
            "orders.py",
            r#"from freight import freight_surcharge

def dispatch(order):
    if order.expedited:
        return freight_surcharge(order.weight, order.zone)
    return order.subtotal
"#,
        ),
        (
            "zones.py",
            r#"def remote_zone(zipcode):
    return zipcode[:2] in {"82", "83"}


def is_expedited(order):
    return order.service == "priority"
"#,
        ),
    ]);
    let question =
        "How is freight calculated by weight for a remote zone and when is it expedited?";
    let page = || search_in(&dir, question, &["--session", "shipping"]);
    let first = page();
    assert!(
        first.contains("cost = weight * zone_rate(zone)")
            && !first.contains("return freight + max(")
            && !first.contains("if order.expedited:"),
        "{first}"
    );

    // Once the session consumes the promoted body, a later definition
    // search can no longer follow its incoming edge to the order guard.
    let second = page();
    assert!(
        second.contains("return freight + max(5, weight // 2)")
            && second.contains("if order.expedited:")
            && second.contains("return freight_surcharge(order.weight, order.zone)"),
        "{second}"
    );
}

#[test]
fn java_resolves_inherited_operation_and_respects_limits() {
    let files=[
        ("View.java","package ui;\npublic class View extends Widget {\n public void refreshLayout() {\n   refresh();\n   schedule(7);\n }\n}"),
        ("Widget.java","package ui;\npublic class Widget {\n protected void schedule(int n) {\n   enqueue(n * 130);\n }\n}"),
    ];
    let q = "When refreshing the layout how is the refresh scheduled?";
    let full = search(&files, q, &[]);
    assert!(
        full.contains("refreshLayout()") && full.contains("enqueue(n * 130)"),
        "{full}"
    );
    for flags in [["--max-results", "1"], ["--ignore", "Widget.java"]] {
        let clipped = search(&files, q, &flags);
        assert!(!clipped.contains("enqueue(n * 130)"), "{clipped}");
    }
}

#[test]
fn go_imported_index_exposes_just_the_lookup_table() {
    let files=[
        ("go.mod","module tools.local/ui\n"),
        ("cli/print.go","package cli\nimport \"tools.local/ui/styles\"\nfunc renderBanner(title string, font string) string {\n return format(title,styles.Fonts[font])\n}"),
        ("styles/data.go","package styles\nvar Fonts = map[string]string{\n \"fancy\": \"serif\",\n \"small\": \"sans\",\n}\nvar Colors = map[string]string{\"blue\": \"cyan\"}\n"),
    ];
    let q = "How is the banner title rendered with a chosen font?";
    let full = search(&files, q, &[]);
    assert!(
        full.contains("renderBanner") && full.contains("serif") && !full.contains("cyan"),
        "{full}"
    );
}

#[test]
fn cpp_static_guard_requires_a_shared_declaration() {
    let files=[
        ("stock.cpp","#include \"guard.h\"\nbool canShipOrder(int stock) {\n if (!Guard::checkStock(stock)) return false;\n return true;\n}\n"),
        ("guard.h","class Guard {\n public:\n static bool checkStock(int n);\n};\n"),
        ("guard.cpp","#include \"guard.h\"\nbool Guard::checkStock(int n) {\n return n > 120;\n}\n"),
    ];
    let q = "How does shipping an order check stock?";
    let full = search(&files, q, &[]);
    assert!(
        full.contains("canShipOrder") && full.contains("return n > 120"),
        "{full}"
    );
    let filtered = search(&files, q, &["--ignore", "guard.h"]);
    assert!(!filtered.contains("return n > 120"), "{filtered}");
}

#[test]
fn java_imports_and_overrides_block_inherited_peer_selection() {
    let question = "When refreshing the layout how is the refresh scheduled?";
    for (import, shadow) in [
        ("import other . Widget /* not ui.Widget */ ;", ""),
        ("import other . * ;", ""),
        ("", "protected void schedule(int n) { refresh(); }"),
    ] {
        let view = format!("package ui;\n{import}\npublic class View extends Widget {{\n public void refreshLayout() {{\n   refresh();\n   schedule(7);\n }}\n {shadow}\n}}");
        let files = [
            ("View.java", view.as_str()),
            ("Widget.java", "package ui;\npublic class Widget {\n protected void schedule(int n) {\n   enqueue(n * 130);\n }\n}"),
        ];
        let out = search(&files, question, &[]);
        assert!(
            out.contains("refreshLayout()") && !out.contains("enqueue(n * 130)"),
            "{out}"
        );
    }
}

#[test]
fn cpp_guard_rejects_different_namespace_and_incompatible_declarations() {
    for declaration in [
        "namespace other { class Guard { public: static bool checkStock(int n); }; }",
        "class Guard { public: static bool checkStock(bool n); };",
        "class Guard { public: bool checkStock(int n); };",
        "class Guard { public: static bool checkStock(int n); static bool checkStock(bool n); };",
    ] {
        let files = [
            ("stock.cpp", "#include \"guard.h\"\nbool canShipOrder(int stock) {\n if (!Guard::checkStock(stock)) return false;\n return true;\n}\n"),
            ("guard.h", declaration),
            ("guard.cpp", "#include \"guard.h\"\nbool Guard::checkStock(int n) {\n return n > 120;\n}\n"),
        ];
        let out = search(&files, "How does shipping an order check stock?", &[]);
        assert!(
            out.contains("canShipOrder") && !out.contains("return n > 120"),
            "{out}"
        );
    }
}

#[test]
fn cpp_guard_rejects_local_types_and_qualified_callers() {
    for (outer, caller, local) in [
        ("struct Other { static bool checkStock(int); };", "canShipOrder", "using Guard = Other;"),
        ("", "canShipOrder", "struct Guard { static bool checkStock(int n) { return n > 42; } };"),
        ("namespace Other { struct Guard { static bool checkStock(int); }; bool canShipOrder(int); }", "Other::canShipOrder", ""),
        ("namespace Other { struct Guard { static bool checkStock(int); }; }", "canShipOrder", "using Other::Guard;"),
    ] {
        let stock = format!("#include \"guard.h\"\n{outer}\nbool {caller}(int stock) {{\n {local}\n if (!Guard::checkStock(stock)) return false;\n return true;\n}}\n");
        let files = [
            ("stock.cpp", stock.as_str()),
            ("guard.h", "class Guard { public: static bool checkStock(int n); };"),
            ("guard.cpp", "#include \"guard.h\"\nbool Guard::checkStock(int n) {\n return n > 120;\n}\n"),
        ];
        let out = search(&files, "How does shipping an order check stock?", &[]);
        assert!(out.contains("canShipOrder") && !out.contains("return n > 120"), "{out}");
    }
}
