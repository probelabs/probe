//! A qualified file lookup can show declarations without resolving dispatch.
use std::process::Command;
use tempfile::TempDir;

fn fixture(file: &str, source: &str) -> TempDir {
    let root = TempDir::new().unwrap();
    std::fs::write(root.path().join(file), source).unwrap();
    root
}

fn search(root: &TempDir, path: &str, term: &str, flags: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root.path())
        .env("HOME", root.path())
        .env_remove("PROBE_SESSION_ID")
        .args(["search", term, path, "--format", "outline"])
        .args(flags)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn candidates(page: &str, count: usize) {
    assert_eq!(page.matches("owner unverified").count(), count, "{page}");
    assert!(!page.contains("Implementation"), "{page}");
}

const GAUGE: &str = "class Gauge {
    public static int scale(int value) { return value * 3; }
    public static int scale(int value, int offset) { return offset + value * 3; }
}
class Dial {
    public static int scale(int value) { return value * 12; }
}
";

#[test]
fn consumers_cannot_crowd_out_overloads_or_hide_another_owner() {
    for ext in ["java", "cs"] {
        let root = fixture(&format!("Gauge.{ext}"), GAUGE);
        for i in 0..36 {
            std::fs::write(
                root.path().join(format!("Reader{i}.{ext}")),
                format!("class Reader{i} {{\n    int sample(Gauge meter) {{ return meter.scale(27); }}\n}}\n"),
            ).unwrap();
        }
        std::fs::write(
            root.path().join("notes.md"),
            "See Gauge.scale for values.\n",
        )
        .unwrap();
        let page = search(&root, ".", "Gauge.scale", &["--session", "reading"]);
        candidates(&page, 2);
        assert!(
            page.contains("return value * 3;")
                && page.contains("return offset +")
                && page.contains("See Gauge.scale"),
            "{page}"
        );
        let next = search(&root, ".", "Gauge.scale", &["--session", "reading"]);
        assert!(
            !next.contains("return offset +") && !next.contains("return value * 3;"),
            "{next}"
        );
        for flags in [
            &["--max-results", "2"][..],
            &["--max-tokens", "32"],
            &["--exact"],
        ] {
            let limited = search(&root, ".", "Gauge.scale", flags);
            assert!(
                limited.contains("See Gauge.scale")
                    && !limited.contains("return offset +")
                    && !limited.contains("return value * 3;"),
                "{limited}"
            );
        }
        for decl in [
            "class Gauge",
            "class/* note */ Gauge",
            "class // note\n Gauge",
        ] {
            let other = GAUGE.replace("class Gauge", decl);
            std::fs::write(root.path().join(format!("ZOther.{ext}")), other).unwrap();
            let ambiguous = search(&root, ".", "Gauge.scale", &[]);
            assert!(
                !ambiguous.contains("return value * 3;") && !ambiguous.contains("return offset +"),
                "{decl} {ambiguous}"
            );
        }
    }
}

#[test]
fn only_the_requested_class_contributes_overloads_in_one_file() {
    for file in ["Gauge.java", "Gauge.cs"] {
        let root = fixture(file, GAUGE);
        let page = search(&root, file, "Gauge.scale", &[]);
        candidates(&page, 2);
        assert!(
            page.contains("return value * 3;") && page.contains("return offset +"),
            "{page}"
        );
        assert!(!page.contains("value * 12"), "{page}");
        candidates(&search(&root, ".", "Gauge.scale", &[]), 2);
        std::fs::write(root.path().join(format!("Other{file}")), GAUGE).unwrap();
        candidates(&search(&root, ".", "Gauge.scale", &[]), 0);
        candidates(&search(&root, file, "Gauge.scale", &[]), 2);
        candidates(&search(&root, file, "Meter.scale", &[]), 0);
    }
}

#[test]
fn oversized_literal_uses_get_an_actionable_hint_instead_of_an_empty_page() {
    let body: String = (1..=140).map(|i| format!("    v += {i};\n")).collect();
    let root = fixture(
        "Meter.java",
        &format!(
            "class Meter {{
 int read(int n) {{ return n; }}
 int read(double n) {{ return (int)n; }}
 int other() {{
    int v = 0;
{body}    return Meter.read(v);
  }}
}}
"
        ),
    );
    let page = search(
        &root,
        "Meter.java",
        "Meter.read",
        &["--max-tokens", "250", "--session", "example"],
    );
    candidates(&page, 2);
    assert!(page.contains("exact=true"), "{page}");
    assert!(!page.contains("--session <ID>"), "{page}");
}

#[test]
fn a_cpp_definition_carries_its_owner_in_the_declarator() {
    let root = fixture(
        "units.cpp",
        "#include \"units.h\"
int Gauge::scale(int value) { return value * 3; }
int Dial::scale(int value) { return value * 12; }
",
    );
    let page = search(&root, "units.cpp", "Gauge.scale", &[]);
    candidates(&page, 1);
    assert!(
        page.contains("Gauge::scale") && !page.contains("Dial::scale"),
        "{page}"
    );
    let exact = search(&root, "units.cpp", "Gauge.scale", &["--exact"]);
    assert!(!exact.contains("Gauge::scale"), "{exact}");
}

#[test]
fn insufficient_room_never_selects_a_prefix() {
    let root = fixture("Gauge.java", GAUGE);
    for flags in [
        ["--max-results", "1"],
        ["--max-bytes", "100"],
        ["--max-tokens", "24"],
    ] {
        let page = search(&root, "Gauge.java", "Gauge.scale", &flags);
        candidates(&page, 0);
        assert!(
            !page.contains("return value") && !page.contains("return offset"),
            "{flags:?} {page}"
        );
    }
}

#[test]
fn literal_uses_come_first_and_exact_stays_literal() {
    let source =
        format!("{GAUGE}class Display {{\n    int read() {{ return Gauge.scale(8); }}\n}}\n");
    let root = fixture("Gauge.java", &source);
    let page = search(&root, "Gauge.java", "Gauge.scale", &[]);
    candidates(&page, 2);
    assert!(
        page.find("return Gauge.scale(8)").unwrap() < page.find("owner unverified").unwrap(),
        "{page}"
    );
    for flags in [&["--exact"][..], &["--max-results", "2"]] {
        let page = search(&root, "Gauge.java", "Gauge.scale", flags);
        candidates(&page, 0);
        assert!(
            page.contains("return Gauge.scale(8)") && !page.contains("return offset"),
            "{page}"
        );
    }
}

#[test]
fn reject_test_files_shared_lines_distinct_owners_and_redefinitions() {
    let overlap = GAUGE.replace("}\n    public", "} public");
    let namespaces = format!("namespace East {{\n{GAUGE}}}\nnamespace West {{\n{GAUGE}}}\n");
    let js = "class Gauge {\n    scale(n) { return n; }\n    scale(n) { return n + 1; }\n}\n";
    for (file, source) in [
        ("GaugeTest.java", GAUGE),
        ("Gauge.java", &overlap),
        ("Units.cs", &namespaces),
        ("gauge.js", js),
    ] {
        let root = fixture(file, source);
        candidates(&search(&root, file, "Gauge.scale", &["--allow-tests"]), 0);
    }
}

#[test]
fn multiple_operations_keep_both_write_overloads() {
    let root = fixture(
        "Record.java",
        "class Record {
    StringBuilder buffer = new StringBuilder();
    void begin() { buffer.setLength(0); }
    void key(String name) { buffer.append(name).append(':'); }
    void write(int value) { buffer.append(value); }
    void write(String text) { buffer.append(text.trim()); }
    String close() { return buffer.toString(); }
}
",
    );
    let term = "Record.begin Record.key Record.write Record.close";
    let page = search(&root, "Record.java", term, &["--max-tokens", "2000"]);
    candidates(&page, 5);
    for body in [
        "setLength(0)",
        "append(name)",
        "append(value)",
        "append(text.trim())",
        "return buffer.toString()",
    ] {
        assert!(page.contains(body), "{page}");
    }
    let limited = search(&root, "Record.java", term, &["--max-results", "4"]);
    assert!(limited.contains("Unresolved: Record.write"), "{limited}");
    assert!(
        limited.contains("setLength(0)") && !limited.contains("void write("),
        "{limited}"
    );
}

#[test]
fn compact_a_large_member_without_losing_its_sibling() {
    let source = GAUGE.replace(
        "return value * 3;",
        &format!(
            "\n{}        return value;\n    ",
            "        value += 2;\n".repeat(90)
        ),
    );
    let root = fixture("Gauge.java", &source);
    let page = search(&root, "Gauge.java", "Gauge.scale", &[]);
    candidates(&page, 2);
    assert!(
        page.contains("Candidate (outline") && page.contains("return offset +"),
        "{page}"
    );
    assert!(page.matches("value += 2;").count() < 90, "{page}");
}

#[test]
fn cpp_spacing_does_not_hide_an_overload_or_combine_namespaces() {
    let root = fixture(
        "clock.cpp",
        "int Clock::tick(int x) { return x; }
int Clock:: /* overload */ tick(double x) { return (int)x; }
",
    );
    candidates(&search(&root, "clock.cpp", "Clock.tick", &[]), 2);
    let distinct = fixture(
        "two.cpp",
        "int east::Clock::tick(int x) { return x; }
int west::Clock::tick(double x) { return (int)x; }
",
    );
    candidates(&search(&distinct, "two.cpp", "Clock.tick", &[]), 0);
}

#[test]
fn multiple_visible_names_do_not_imply_a_common_owner() {
    let root = fixture(
        "two.cs",
        "namespace One {
class Frame {
    int height() { return 1; }
    int width() { return 2; }
}
}
namespace Two {
class Frame {
    int depth() { return 3; }
    int area() { return 4; }
}
}
",
    );
    candidates(
        &search(
            &root,
            "two.cs",
            "Frame.height Frame.width Frame.depth Frame.area",
            &[],
        ),
        0,
    );
}

#[test]
fn a_literal_pair_on_another_receiver_stays_visible() {
    let source=format!("{GAUGE}
class Reader {{
    int read(Other Gauge) {{ return Gauge.scale(10) + Gauge.scale(9, 1); }}
}}").replace("class Gauge {","class Gauge {\n    int offset(int n) { return n; }\n    int offset(double n) { return (int)n; }").replace("Gauge.scale(9, 1)", "Gauge.offset(9)");
    let root = fixture("Gauge.java", &source);
    let page = search(&root, "Gauge.java", "Gauge.scale Gauge.offset", &[]);
    assert!(page.contains("Gauge.scale(10) + Gauge.offset(9)"), "{page}");
}

#[test]
fn multi_root_search_does_not_take_the_first_files_local_group() {
    let src=GAUGE.replace("class Gauge {", "class Gauge {\n    int offset(int n) { return n; }\n    int offset(double n) { return (int)n; }");
    let root = fixture("Gauge.java", &src);
    std::fs::write(root.path().join("Other.java"), "class Other {}").unwrap();
    let page = search(
        &root,
        "Gauge.java",
        "Gauge.scale Gauge.offset",
        &["Other.java"],
    );
    assert!(!page.contains("owner unverified"), "{page}");
}

#[test]
fn a_directory_query_must_not_verify_just_the_inline_cpp_overload() {
    let root = fixture(
        "Meter.cpp",
        "class Meter {
public:
    int read(int x) { return x; }
    int read(double x);
    int write(int x) { return x; }
    int scale(int x) { return x; }
    int offset(int x) { return x; }
};
int Meter::read(double x) { return (int)x; }
",
    );
    let term = "Meter.read Meter.write Meter.scale Meter.offset";
    for path in [".", "Meter.cpp"] {
        let page = search(&root, path, term, &[]);
        assert!(page.contains("Meter::read(double"), "{page}");
        assert!(!page.contains("Implementation"), "{page}");
    }
}

#[test]
fn cpp_reference_returns_count_in_the_same_declaration_set() {
    let root = fixture(
        "Meter.cpp",
        "int& Meter::value() { return y; }
int Meter::value() const { return y; }
",
    );
    let page = search(&root, ".", "Meter.value", &[]);
    candidates(&page, 2);
    assert!(page.contains("int& Meter::value"), "{page}");
    let extract = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root.path())
        .args(["extract", "Meter.cpp#Meter.value"])
        .output()
        .unwrap();
    let body = String::from_utf8(extract.stdout).unwrap();
    assert!(
        body.contains("int& Meter::value") && body.contains("int Meter::value() const"),
        "{body}"
    );
    std::fs::write(
        root.path().join("Meter.cpp"),
        "int& Meter::value() { return y; }\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("Other.cpp"),
        "int Meter::value() const { return y; }\n",
    )
    .unwrap();
    candidates(&search(&root, ".", "Meter.value", &[]), 0);
}

#[test]
fn mixed_verification_cannot_hide_a_literal_receiver() {
    let root = fixture(
        "Filter.java",
        "class Filter {
    int size() { return 0; }
    int width() { return 1; }
    int height() { return 2; }
    int depth(int n) { return n; }
    int depth() { return 3; }
}
class Caller {
    int run(Other Filter) {
        return Filter.size() + Filter.width() + Filter.height() + Filter.depth();
    }
}
",
    );
    for path in [".", "Filter.java"] {
        let page = search(
            &root,
            path,
            "Filter.size Filter.width Filter.height Filter.depth",
            &[],
        );
        assert!(page.contains("Filter.height() + Filter.depth()"), "{page}");
    }
}

#[test]
fn bare_compound_names_keep_implementations_across_owners_and_forms() {
    let source = "class East {
public:
    int decodeSize(int x) { return x * 2; }
};
int& East:: /* legacy */ decodeSize(int& x) { return x; }
int West::decodeSize(int x) { return x * 3; }
int West::decodeSize(double x) { return (int)x; }
int call() { return West::decodeSize(42); }
";
    let root = fixture("units.cpp", source);
    for (path, query) in [
        ("units.cpp", "decodeSize"),
        (".", "decodeSize file:units.cpp"),
    ] {
        let page = search(&root, path, query, &[]);
        candidates(&page, 4);
        for fragment in [
            "return x * 2;",
            "return x;",
            "return x * 3;",
            "return (int)x;",
        ] {
            assert!(page.contains(fragment), "{page}");
        }
        assert!(!page.contains("return West::decodeSize(42)"), "{page}");
    }
    let literal = search(&root, "units.cpp", "decodeSize", &["--exact"]);
    candidates(&literal, 0);
    assert!(literal.contains("return West::decodeSize(42)"), "{literal}");
}

#[test]
fn bare_lookup_keeps_short_delegates_and_honors_the_limit() {
    let source = GAUGE.replace("scale", "scaleValue");
    for file in ["Gauge.java", "Gauge.cs"] {
        let root = fixture(file, &source);
        let page = search(&root, file, "scaleValue", &[]);
        candidates(&page, 3);
        for fragment in ["return value * 3;", "return offset +", "return value * 12;"] {
            assert!(page.contains(fragment), "{page}");
        }
        for flags in [
            ["--max-results", "2"],
            ["--max-bytes", "100"],
            ["--max-tokens", "12"],
        ] {
            let limited = search(&root, file, "scaleValue", &flags);
            assert!(!limited.contains("owner unverified"), "{limited}");
            let label = match flags[0] {
                "--max-results" => "Found ",
                "--max-bytes" => "Total bytes returned: ",
                _ => "Total tokens returned: ",
            };
            if let Some(value) = limited.lines().find_map(|s| s.strip_prefix(label)) {
                let n = value
                    .split_whitespace()
                    .next()
                    .unwrap()
                    .parse::<usize>()
                    .unwrap();
                assert!(n <= flags[1].parse::<usize>().unwrap(), "{limited}");
            } else {
                assert!(!limited.contains("return "), "{limited}");
            }
        }
    }
}

#[test]
fn bare_external_names_do_not_hide_other_declarations() {
    let root = fixture(
        "Units.cpp",
        "int Account::LookupTotal(int x) { return x; }\n",
    );
    std::fs::write(
        root.path().join("LookupTotal.java"),
        "public class LookupTotal { }\n",
    )
    .unwrap();
    let page = search(&root, ".", "LookupTotal", &[]);
    assert!(
        page.contains("public class LookupTotal") && page.contains("Account::LookupTotal"),
        "{page}"
    );
    for (source, expected) in [
        ("struct Account {\n template<class T> int LookupTotal(T x);\n};\ntemplate<class T> int Account::LookupTotal(T x) { return 1; }\ntemplate<> int Account::LookupTotal<int>(int x) { return 777; }\n", "return 777;"),
        ("struct Account {\n int LookupTotal(int x);\n int LookupTotal(double x);\n};\nint Account::LookupTotal(int x) { return 1; }\n","LookupTotal(double x)") ] {
        let root = fixture("Units.cpp",source);
        let page = search(&root,"Units.cpp","LookupTotal",&[]);
        assert!(page.contains(expected) && page.contains("return 1;"),"{page}");
    }
    let root=fixture("Names.cpp","int Account::CountLookupTotal(int n) { return 100; }\nint Account::LookupTotal(int n) { return 55; }\n");
    let page = search(&root, "Names.cpp", "LookupTotal", &[]);
    candidates(&page, 1);
    assert!(
        page.contains("return 55;") && !page.contains("return 100;"),
        "{page}"
    );
}

#[test]
fn bare_overloads_preserve_loop_carried_writes_without_repeating_the_whole_loop() {
    for (file, head, tail) in [
        ("Units.cs", "foreach (var part in parts)", "total += part;"),
        (
            "Units.java",
            "for (int part : parts)",
            "total = total +\n                part;",
        ),
    ] {
        let source = format!(
            "class Units {{
    int sumParts() {{ return 0; }}
    int sumParts(int[] parts) {{
        int total = 0;
        {head} {{
{}            {tail}
        }}
        return total;
    }}
}}
",
            "            check(part);\n".repeat(90)
        );
        let root = fixture(file, &source);
        let page = search(&root, file, "sumParts", &[]);
        candidates(&page, 2);
        assert!(
            page.contains("total +=") || page.contains("total = total +"),
            "{page}"
        );
        assert!(
            page.contains("part;") && page.contains("return total;"),
            "{page}"
        );
        assert!(page.matches("check(part);").count() < 90, "{page}");
    }
}

#[test]
fn bare_outline_pairs_switch_labels_with_return_values() {
    let root = fixture(
        "Units.cs",
        &format!(
            "class Units {{
    int convertSize() {{ return -1; }}
    int convertSize(int value) {{
        switch (value) {{
            case 25:
                var result = Convert(value);
                Remember(result);
                return result;
            default:
                throw Invalid(value);
        }}
{}    }}
}}
",
            "        // comment\n".repeat(65)
        ),
    );
    let page = search(&root, "Units.cs", "convertSize", &[]);
    candidates(&page, 2);
    assert!(
        page.contains("case 25:")
            && page.contains("Convert(value);")
            && page.contains("Remember(result);")
            && page.contains("return result;"),
        "{page}"
    );
    assert!(
        page.contains("default:") && page.contains("throw Invalid(value);"),
        "{page}"
    );
}

#[test]
fn repeated_bare_search_does_not_repeat_an_overload_group() {
    let source = GAUGE.replace("scale", "scaleValue");
    let root = fixture("Gauge.java", &source);
    let page = || search(&root, "Gauge.java", "scaleValue", &["--session", "group"]);
    candidates(&page(), 3);
    let next = page();
    assert!(
        !next.contains("owner unverified")
            && !next.contains("return offset +")
            && !next.contains("return value *"),
        "{next}"
    );
}

#[test]
fn a_short_operation_on_a_guarded_object_stays_visible_in_a_long_loop() {
    let code = format!(
        "int Batch::computeCost(Iterator& rows) {{
    while (rows.next()) {{
        if (rows.empty())
            return 0;
        rows.reset();
{}    }}
    return 1;
}}
",
        "        check();\n".repeat(85)
    );
    let root = fixture("Batch.cpp", &code);
    let page = search(&root, "Batch.cpp", "computeCost", &[]);
    candidates(&page, 1);
    assert!(
        page.contains("rows.empty()") && page.contains("rows.reset();"),
        "{page}"
    );
    assert!(page.matches("check();").count() < 85, "{page}");
}

#[test]
fn a_cpp_prototype_must_match_the_namespace_qualifiers_and_template() {
    for source in [
        "struct Thing {\n    int getValue() const;\n    int getValue();\n};\nint Thing::getValue() { return 123; }\n",
        "namespace East { struct Thing {\n    int getValue();\n}; }\nnamespace West { struct Thing {\n    int getValue();\n};\nint Thing::getValue() { return 123; }\n}\n",
        "struct Thing {\n    template<class T> int getValue();\n    int getValue();\n};\nint Thing::getValue() { return 123; }\n",
    ] {
        let root = fixture("Values.cpp", source);
        let page = search(&root, ".", "getValue", &[]);
        assert!(page.contains("return 123;") && page.matches("getValue()").count() >= 3, "{page}");
        assert!(!page.contains("owner unverified"), "{page}");
    }
    let root = fixture("Values.cpp", "struct Thing {\n    int getValue() const;\n};\nint Thing::getValue() const { return 123; }\n");
    candidates(&search(&root, ".", "getValue", &[]), 1);
}

#[test]
fn mixed_scope_preserves_interface_declarations_and_named_fields() {
    for (file, source) in [
        ("Other.java", "interface Other {\n    int getValue();\n}\n"),
        ("Other.hpp", "struct Other {\n    int getValue;\n};\n"),
        ("Other.hpp", "struct Other {\n    int *getValue;\n};\n"),
        ("Other.hpp", "struct Other {\n    int getValue[4];\n};\n"),
        ("Other.hpp", "typedef int *getValue;\n"),
    ] {
        let root = fixture("Values.cpp", "int Thing::getValue() { return 123; }\n");
        std::fs::write(root.path().join(file), source).unwrap();
        let page = search(&root, ".", "getValue", &[]);
        assert!(
            page.contains(file) && page.contains("return 123;"),
            "{page}"
        );
        assert!(!page.contains("owner unverified"), "{page}");
    }
}

#[test]
fn a_test_helper_does_not_veto_production_overloads() {
    let root = fixture("Gauge.java", &GAUGE.replace("scale", "scaleValue"));
    let tests = root.path().join("tests");
    std::fs::create_dir(&tests).unwrap();
    std::fs::write(
        tests.join("GaugeTest.java"),
        "class GaugeTest {\n    int scaleValue() { return 789; }\n}\n",
    )
    .unwrap();
    let page = search(&root, ".", "scaleValue", &["--allow-tests"]);
    candidates(&page, 3);
    assert!(!page.contains("789"), "{page}");
    let test = search(
        &root,
        "tests/GaugeTest.java",
        "scaleValue",
        &["--allow-tests"],
    );
    assert!(test.contains("789"), "{test}");
    let exact = search(&root, ".", "scaleValue", &["--exact", "--allow-tests"]);
    assert!(exact.contains("789"), "{exact}");
}

#[test]
fn longer_identifiers_do_not_exhaust_an_overload_inventory() {
    let root = fixture("Gauge.cs", &GAUGE.replace("scale", "ScaleValue"));
    for i in 0..26 {
        std::fs::write(
            root.path().join(format!("Noise{i}.cs")),
            format!("class Noise{i} {{\n    int ScaleValueAsync(int n) {{ return n; }}\n}}\n"),
        )
        .unwrap();
    }
    let page = search(&root, ".", "ScaleValue", &[]);
    candidates(&page, 3);
    assert!(page.contains("return offset +"), "{page}");
    // A same-spelling declaration beyond the initial batch cannot be
    // silently omitted from a set of overload candidates.
    for i in 0..23 {
        std::fs::write(
            root.path().join(format!("Other{i}.cs")),
            format!("class Other{i} {{\n    int ScaleValue(int n) {{ return n + {i}; }}\n}}\n"),
        )
        .unwrap();
    }
    let broad = search(&root, ".", "ScaleValue", &[]);
    assert!(!broad.contains("owner unverified"), "{broad}");
    assert!(broad.contains("ScaleValue("), "{broad}");
}

#[test]
fn whole_name_markers_keep_case_insensitive_ranking_ahead_of_test_doubles() {
    let root = fixture(
        "Store.java",
        "class Store {\n    boolean LoadState(int id) { return reader(id); }\n}\n",
    );
    let tests = root.path().join("tests");
    std::fs::create_dir(&tests).unwrap();
    std::fs::write(
        tests.join("MockTest.java"),
        "class MockTest {\n    boolean loadState(int id) { return false; }\n}\n",
    )
    .unwrap();
    for i in 0..19 {
        std::fs::write(
            tests.join(format!("Inbox{i}Test.java")),
            format!("class Inbox{i}Test {{\n    boolean sync() {{ return loadState(id); }}\n}}\n"),
        )
        .unwrap();
    }
    let page = search(
        &root,
        ".",
        "loadState",
        &["--allow-tests", "--max-results", "3"],
    );
    assert!(page.contains("return reader(id)"), "{page}");
}

#[test]
fn ordinary_word_overloads_precede_stemmed_hits_even_with_a_result_limit() {
    let root = fixture(
        "ZArchive.java",
        "class ZArchive {\n    boolean process(int id) { return id > 10; }\n}\n",
    );
    std::fs::write(
        root.path().join("ZStore.java"),
        "class ZStore {\n    boolean process(int id) { return id < 5; }\n}\n",
    )
    .unwrap();
    for i in 0..30 {
        std::fs::write(root.path().join(format!("Inbox{i}.java")),
            format!("class Inbox{i} {{\n    void processRecord() {{ processAsync(); processAsync(); processAsync(); }}\n}}\n")).unwrap();
    }
    let page = search(&root, ".", "process", &["--max-results", "2"]);
    assert!(
        page.contains("return id < 5") && page.contains("return id > 10"),
        "{page}"
    );
    assert!(!page.contains("owner unverified"), "{page}");
    let all = search(&root, ".", "process", &[]);
    assert!(all.contains("processAsync()"), "{all}");
}

#[test]
fn a_test_only_cpp_owner_does_not_override_inline_production_helpers() {
    let root = fixture("ZArchive.hpp", "class ZArchive {\n    bool read(int id) { return id > 0; }\npublic:\n    bool loadState(int id) { return read(id); }\n};\n");
    std::fs::write(
        root.path().join("ZStore.hpp"),
        "class ZStore {\npublic:\n    bool loadState(int id) { return id < 10; }\n};\n",
    )
    .unwrap();
    let tests = root.path().join("tests");
    std::fs::create_dir(&tests).unwrap();
    std::fs::write(
        tests.join("Mock.cpp"),
        "bool Mock::loadState(int id) {\n    return false;\n}\n",
    )
    .unwrap();
    let page = search(
        &root,
        ".",
        "loadState",
        &["--allow-tests", "--max-results", "4"],
    );
    assert!(
        page.contains("return id > 0;") && page.contains("loadState("),
        "{page}"
    );
}

#[test]
fn overloaded_methods_can_share_one_short_guard() {
    let root = fixture(
        "Limits.java",
        "class Limits {
    Limits setLimits(String label) {
        if (label != null) {
            throw new IllegalArgumentException(label);
        }
        return this;
    }
    Limits setLimits(int width) {
        this.width = verified(width);
        return this;
    }
    Limits setLimits(int width, int height) {
        this.width = verified(width);
        this.height = verified(height);
        return this;
    }
    private static int verified(int value) {
        if (value < 0) {
            throw new IllegalArgumentException();
        }
        return value;
    }
}
",
    );
    let page = search(&root, ".", "setLimits", &[]);
    assert_eq!(page.matches("if (value < 0)").count(), 1, "{page}");
    assert!(page.contains("called from line"), "{page}");
    let limited = search(&root, ".", "setLimits", &["--max-results", "3"]);
    assert!(!limited.contains("if (value < 0)"), "{limited}");
}

#[test]
fn compact_success_path_keeps_the_call_before_a_status_return() {
    let code = format!(
        "int Worker::runBatch(int count) {{
    if (count < 0) return -1;
{}    if (!ready()) return -2;
    process();
    return status;
}}
",
        "    observe();\n".repeat(80)
    );
    let root = fixture("Worker.cpp", &code);
    let page = search(&root, ".", "runBatch", &["--max-tokens", "1500"]);
    assert!(
        page.contains("process();") && page.contains("return status;"),
        "{page}"
    );
    assert!(page.matches("observe();").count() < 80);
}

#[test]
fn an_unrelated_method_cannot_outrank_a_same_named_alias() {
    let root = fixture("LoadRecord.hpp", "using LoadRecord = int;\n");
    std::fs::write(root.path().join("widget.cpp"), "int Widget::LoadRecord(int index) {\n    requireOpen();\n    const auto record = lookup(index);\n    return record.value();\n}\n").unwrap();
    let page = search(&root, ".", "LoadRecord", &["--max-results", "1"]);
    assert!(page.contains("using LoadRecord = int;"), "{page}");
}

#[test]
fn a_compact_preview_must_not_promote_a_raw_block_that_starves_the_page() {
    let mut source = String::from("class A {\n");
    for ty in ["int", "double"] {
        source.push_str(&format!("    public int resolve({ty} index) {{\n"));
        for n in 0..70 {
            source.push_str(&format!("        context.process(index, {n});\n"));
        }
        source.push_str("        return (int) index;\n    }\n");
    }
    source.push_str("}\n");
    let root = fixture("A.java", &source);
    std::fs::write(
        root.path().join("B.java"),
        "class B {\n    public int calc(A a){ return a.resolve(5); }\n}\n",
    )
    .unwrap();
    for flags in [["--max-tokens", "500"], ["--max-bytes", "2000"]] {
        let page = search(&root, ".", "resolve", &flags);
        assert!(page.contains("a.resolve(5)"), "{page}");
    }
}

#[test]
fn preview_context_reserves_the_other_files_call_site() {
    let mut source=String::from("class A extends ReallyLongDetailedBaseNameWithSomeMoreDetails implements ResourceAware, ThreadSafe, EffectiveIdentifierProvider {\n");
    for ty in ["int", "double"] {
        source.push_str(&format!(
            "  public int resolve({ty} v) {{\n    int x = 0;\n"
        ));
        for i in 0..22 {
            source.push_str(&format!("    x += {i};\n"));
        }
        source.push_str("    log(x);\n    return x;\n  }\n");
    }
    source.push_str("}\n");
    let root = fixture("A.java", &source);
    std::fs::write(
        root.path().join("B.java"),
        "class B {\n    public int calc(A a){ return a.resolve(5); }\n}\n",
    )
    .unwrap();
    let page = search(&root, ".", "resolve", &["--max-bytes", "800"]);
    assert!(
        page.contains("a.resolve(5)")
            && page.contains("public int resolve(int v)")
            && page.contains("public int resolve(double v)"),
        "{page}"
    );
}
