//! A qualified lookup must never invent one winner from two modules.
use std::process::Command;
use tempfile::TempDir;

fn project(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (path, text) in files {
        std::fs::write(dir.path().join(path), text).unwrap();
    }
    dir
}

fn query(dir: &TempDir, term: &str, flags: &[&str]) -> String {
    let p = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("PROBE_SESSION_ID")
        .args(["search", term, "."])
        .args(flags)
        .output()
        .unwrap();
    assert!(p.status.success(), "{}", String::from_utf8_lossy(&p.stderr));
    String::from_utf8(p.stdout).unwrap()
}

const A: &str = "class Cart:\n    def total(self):\n        return 1245\n";
const B: &str = "class Cart:\n    def total(self):\n        return 5656\n";

#[test]
fn direct_candidates_require_a_complete_unambiguous_local_set() {
    let dir = project(&[
        ("basket.py", A),
        ("store.py", B),
        (
            "other.py",
            "class Box:\n    def total(self):\n        return 7777\n",
        ),
        (
            "test_cart.py",
            "class Cart:\n    def total(self):\n        return 8888\n",
        ),
    ]);
    for word in ["Cart.total", "Cart.total()", "Cart::total"] {
        let text = query(&dir, word, &[]);
        assert!(text.contains("1245") && text.contains("5656"), "{text}");
        assert!(
            !text.contains("7777") && !text.contains("8888") && !text.contains("Implementation"),
            "{text}"
        );
        assert_eq!(text.matches("owner unverified").count(), 2, "{text}");
    }
    for flags in [
        &["--max-results", "1"][..],
        &["--max-bytes", "35"],
        &["--max-tokens", "4"],
        &["--exact"],
        &["--files-only"],
        &["--language", "go"],
    ] {
        let text = query(&dir, "Cart.total", flags);
        assert!(
            !text.contains("1245") && !text.contains("5656") && !text.contains("owner unverified"),
            "{flags:?}: {text}"
        );
    }
    let first = query(&dir, "Cart.total", &["--session", "pair"]);
    assert!(first.contains("1245") && first.contains("5656"), "{first}");
    let next = query(&dir, "Cart.total", &["--session", "pair"]);
    assert!(!next.contains("1245") && !next.contains("5656"), "{next}");
}

#[test]
fn literal_use_takes_precedence_even_after_paging() {
    let dir = project(&[
        ("a.py", A),
        ("b.py", B),
        ("calls.py", "def submit(x):\n    return Cart.total(x)\n"),
    ]);
    for i in 0..2 {
        let text = query(&dir, "Cart.total", &["--session", "calls"]);
        assert_eq!(text.contains("return Cart.total(x)"), i == 0, "{text}");
        if i == 0 {
            assert!(
                text.find("return Cart.total(x)").unwrap() < text.find("owner unverified").unwrap(),
                "{text}"
            );
        }
        assert_eq!(
            text.contains("1245") && text.contains("5656"),
            i == 0,
            "{text}"
        );
    }
    let limited = query(&dir, "Cart.total", &["--max-results", "2"]);
    assert!(
        limited.contains("return Cart.total(x)") && !limited.contains("owner unverified"),
        "{limited}"
    );
    let text = query(&dir, "Cart.total", &["--max-tokens", "2"]);
    assert!(!text.contains("owner unverified"), "{text}");
}

#[test]
fn never_guess_a_replacement_or_select_an_arbitrary_prefix() {
    let stale = format!("{B}Cart = Other\n");
    let twice = format!("{A}{B}");
    for files in [
        vec![("a.py", A), ("b.py", stale.as_str())],
        vec![("both.py", twice.as_str())],
        vec![
            ("a.py", A),
            ("b.py", B),
            ("c.py", A),
            ("d.py", B),
            ("e.py", A),
        ],
    ] {
        let text = query(&project(&files), "Cart.total", &[]);
        assert!(
            !text.contains("owner unverified") && !text.contains("Implementation"),
            "{text}"
        );
    }
}

#[test]
fn different_packages_do_not_require_a_dot_in_the_implementation() {
    let dir = project(&[
        (
            "internal.go",
            "package inner\ntype Cache struct{}\nfunc (c Cache) Size() int { return 34 }\n",
        ),
        (
            "public.go",
            "package outer\ntype Cache struct{}\nfunc (c *Cache) Size() int { return 89 }\n",
        ),
    ]);
    let text = query(&dir, "Cache.Size", &[]);
    assert!(
        text.contains("return 34")
            && text.contains("return 89")
            && !text.contains("Implementation"),
        "{text}"
    );
}

#[test]
fn large_candidates_still_use_the_compaction_path() {
    let long = format!(
        "class Session {{\n  change() {{\n{}\n    return this.version;\n  }}\n}}\n",
        (0..85)
            .map(|i| format!("    this.version += {i};"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let dir = project(&[
        ("old.ts", &long),
        (
            "new.ts",
            "class Session {\n  change() { return true; }\n}\n",
        ),
    ]);
    let text = query(&dir, "Session.change", &[]);
    assert!(
        text.contains("owner unverified")
            && text.contains("return true;")
            && text.contains("outline"),
        "{text}"
    );
    assert!(text.matches("this.version +=").count() < 85, "{text}");
}

#[test]
fn symbol_keys_are_distinct_from_string_methods_only_for_previews() {
    let code = |expr: &str| {
        format!("const key = {expr};\nclass Cart {{\n  total() {{ return 12; }}\n  [key]() {{ return 15; }}\n}}\n")
    };
    let known = code("Symbol.for('tag')");
    for expr in [
        "Symbol()",
        "Symbol.iterator || Symbol.for('tag')",
        "'total'",
        "readKey()",
    ] {
        let dir = project(&[("cart.js", &known), ("alt.js", &code(expr))]);
        let text = query(&dir, "Cart.total", &[]);
        assert_eq!(
            text.matches("owner unverified").count(),
            if expr.starts_with("Symbol") { 2 } else { 0 },
            "{expr} {text}"
        );
        assert!(!text.contains("Implementation"), "{text}");
    }
    let shadow = format!("const Symbol = fake;\n{known}");
    let dir = project(&[("cart.js", &shadow), ("alt.js", &known)]);
    assert!(!query(&dir, "Cart.total", &[]).contains("owner unverified"));
}

#[test]
fn check_remaining_rendered_space_and_never_promote_a_partial_choice() {
    let dir = project(&[
        ("a.java", "package alpha;\nclass Cart {\n    public static int total() { return 1245; }\n}\n"),
        ("b.java", "package beta;\nclass Cart {\n    public static int total() { return 5656; }\n}\n"),
        ("calls.java", "package alpha;\nclass PaymentTransactionProcessingService {\n    public int submit() { return Cart.total(); }\n}\n")
    ]);
    for format in ["outline", "outline-xml"] {
        let text = query(
            &dir,
            "Cart.total",
            &[
                "--max-bytes",
                "135",
                "--session",
                format,
                "--format",
                format,
            ],
        );
        assert!(
            text.contains("return Cart.total()") && !text.contains("owner unverified"),
            "{text}"
        );
        let more = query(
            &dir,
            "Cart.total",
            &["--session", format, "--format", format],
        );
        assert!(
            !more.contains("Implementation") && !more.contains("owner unverified"),
            "{more}"
        );
        let full = query(&dir, "Cart.total", &["--format", format]);
        assert!(full.contains("1245") && full.contains("5656"), "{full}");
    }
}

#[test]
fn deny_shadowed_and_competing_class_fields() {
    let method = "class Cart {\n  total() { return 12; }\n}\n";
    for other in ["Cart = Other;", ""] {
        let dir = project(&[("a.cjs", method), ("b.cjs", &format!("{method}{other}"))]);
        assert_eq!(
            query(&dir, "Cart.total", &[]).contains("owner unverified"),
            other.is_empty()
        );
    }
    for setup in [
        "const unused = 1, Symbol = () => 'total';",
        "Symbol.for = () => 'total';",
    ] {
        let code = format!("{setup}\nconst k = Symbol.for('tag');\nclass Cart {{\n total() {{return 23;}}\n [k]() {{return 25;}}\n}}");
        let dir = project(&[("a.js", method), ("b.js", &code)]);
        let text = query(&dir, "Cart.total", &[]);
        assert!(!text.contains("owner unverified"), "{text}");
    }
    let dir = project(&[
        ("a.js", method),
        ("b.js", method),
        ("c.js", "class Cart {\n total = () => 99;\n}"),
    ]);
    let text = query(&dir, "Cart.total", &[]);
    assert!(
        !text.contains("owner unverified") || text.contains("99"),
        "{text}"
    );
}

#[test]
fn a_late_single_owner_survives_both_lexical_batches() {
    // Call sites contain both query terms more densely than the method.
    // The only declaration is parsed early for the qualified lookup.
    for (ext, declaration, usage, comment) in [
        ("py", A, "def total(cart):\n    return cart.total()\n", "#"),
        (
            "ts",
            "export class Cart {\n  total() { return 1245; }\n}\n",
            "export function total(cart: any) { return cart.total(); }\n",
            "//",
        ),
    ] {
        let name = format!("catalog.{ext}");
        let owner = format!("{declaration}{comment} {}\n", "padding ".repeat(225));
        let dir = project(&[(&name, &owner)]);
        for i in 0..45 {
            std::fs::write(dir.path().join(format!("caller{i}.{ext}")), usage).unwrap();
        }
        let flags = ["--session", "direct", "--max-results", "1"];
        let page = query(&dir, "Cart.total", &flags);
        assert!(page.contains("1245") && page.contains(&name), "{page}");
        assert!(
            page.contains("Implementation") && !page.contains("owner unverified"),
            "{page}"
        );
        let next = query(&dir, "Cart.total", &flags);
        assert!(!next.contains("1245"), "{next}");
        // A declaration is not proof when another assignment can replace it.
        let assignment = if ext == "py" {
            "Cart.total = replacement"
        } else {
            "Cart.prototype.total = replacement;"
        };
        let hidden = format!("{owner}{assignment}\n");
        std::fs::write(dir.path().join(name), hidden).unwrap();
        let page = query(&dir, "Cart.total", &[]);
        assert!(!page.contains("1245"), "{page}");
    }
}

#[test]
fn late_inline_overload_does_not_hide_an_out_of_class_definition() {
    let padding = format!("// {}\n", "padding ".repeat(225));
    let inline =
        format!("struct Cart {{\n int total() {{ return 912; }}\n int total(int);\n}};\n{padding}");
    let other = format!("int Cart::total(int n) {{ return 771 + n; }}\n{padding}");
    let dir = project(&[("cart.cpp", &inline), ("extra.cpp", &other)]);
    for i in 0..45 {
        std::fs::write(
            dir.path().join(format!("caller{i}.cpp")),
            "int total(Row& cart) { return cart.total(); }\n",
        )
        .unwrap();
    }
    let page = query(&dir, "Cart::total", &[]);
    assert!(
        page.contains("771") && !page.contains("Implementation"),
        "{page}"
    );
}

#[test]
fn module_variants_do_not_bypass_shadowing_checks() {
    let source = "class Cart {\n  total() { return 912; }\n}\n";
    for ext in ["cjs", "mjs"] {
        let name = format!("cart.{ext}");
        let dir = project(&[
            (&name, source),
            (
                "pricing.js",
                "class Pricing {\n tax() { return 913; }\n fee() { return 914; }\n}\n",
            ),
        ]);
        let page = query(&dir, "Cart.total", &[]);
        assert!(
            page.contains("912") && page.contains("Implementation"),
            "{page}"
        );
        let terms = "Cart.total Pricing.tax Pricing.fee";
        let list = query(&dir, terms, &[]);
        assert!(
            list.contains("912") && list.contains("913") && list.contains("914"),
            "{list}"
        );
        for suffix in ["Cart.prototype.total = replacement;", "Cart = Other;"] {
            std::fs::write(dir.path().join(&name), format!("{source}{suffix}\n")).unwrap();
            let list = query(&dir, terms, &[]);
            assert!(
                !list.contains("912") && list.contains("913") && list.contains("914"),
                "{list}"
            );
            let page = query(&dir, "Cart.total", &[]);
            assert!(
                !page.contains("912") && !page.contains("Implementation"),
                "{page}"
            );
        }
    }
}

#[test]
fn generated_type_declarations_do_not_compete_with_runtime_owners() {
    let dir = project(&[
        ("store.ts", "export class Cart {\n  total() { return 912; }\n}\nexport class Bag extends Cart {}\n"),
        ("store.d.ts", "export declare class Cart {\n  total(): number;\n}\nexport declare class Bag extends Cart {}\n"),
    ]);
    for term in ["Cart.total", "Bag.total"] {
        let page = query(&dir, term, &[]);
        assert!(
            page.contains("912") && page.contains("Implementation"),
            "{page}"
        );
    }
}

#[test]
fn exact_calls_in_other_classes_do_not_exhaust_the_owner_scan() {
    for (ext, target, caller, rival) in [
        (
            "py",
            A,
            "class Shelf:\n    def show(self): return Cart.total(self)\n",
            "class Cart:\n    pass\n",
        ),
        (
            "ts",
            "export class Cart { static total() { return 1245; } }\n",
            "class /* shelf */ Shelf { show() { return Cart.total(); } }\n",
            "export class Cart {}\n",
        ),
    ] {
        let dir = project(&[(&format!("store.{ext}"), target)]);
        for n in 0..220 {
            std::fs::write(dir.path().join(format!("use{n}.{ext}")), caller).unwrap();
        }
        let question = query(&dir, "How does Cart.total() work?", &[]);
        assert!(question.contains("1245"), "{question}");
        let flags = ["--session", "calls", "--max-results", "1"];
        let first = query(&dir, "Cart.total", &flags);
        assert!(
            first.contains("Implementation") && first.contains("1245"),
            "{first}"
        );
        let second = query(&dir, "Cart.total", &flags);
        assert!(
            second.contains("Cart.total(") && !second.contains("1245"),
            "{second}"
        );
        let exact = query(&dir, "Cart.total", &["--exact", "--max-results", "1"]);
        assert!(
            exact.contains("Cart.total(") && !exact.contains("1245"),
            "{exact}"
        );
        std::fs::write(dir.path().join(format!("other.{ext}")), rival).unwrap();
        let ambiguous = query(&dir, "Cart.total", &[]);
        assert!(!ambiguous.contains("Implementation"), "{ambiguous}");
    }
}

#[test]
fn uncertain_class_headers_are_not_evidence_of_a_unique_owner() {
    for (name, code) in [
        ("other.py", "class \\\n  Cart:\n    pass\n"),
        ("other.ts", "class /* comment */ Cart {}\n"),
        ("other.ts", "class\u{feff}Cart {}\n"),
        (
            "other.js",
            "class // header\u{2028}Cart {}\nconst next = 1;\n",
        ),
        (
            "other.js",
            "class // header\u{2029}Cart {}\nconst next = 1;\n",
        ),
        ("other.js", "class C\\u0061rt {}\n// Cart\n"),
    ] {
        let dir = project(&[("store.py", A), (name, code)]);
        let page = query(&dir, "Cart.total", &[]);
        assert!(!page.contains("Implementation"), "{name} {page}");
    }
}

#[test]
fn an_owner_outside_the_lexical_matches_can_veto_but_never_add_a_hit() {
    let dir = project(&[
        (
            "direct.ts",
            "export class Registry { static bind(n: number) { return n + 42; } }\n",
        ),
        (
            "rival.ts",
            "import { Table as Parent } from './base';\nexport class Registry extends Parent {}\n",
        ),
        (
            "base.ts",
            "export class Table { static bind(n: number) { return n + 35; } }\n",
        ),
    ]);
    for n in 0..220 {
        std::fs::write(
            dir.path().join(format!("job{n}.ts")),
            "export function apply(Registry: any) { return Registry.bind(1); }\n",
        )
        .unwrap();
    }
    let ask = "What does Registry.bind() return?";
    let page = query(&dir, ask, &[]);
    assert!(
        page.contains("n + 42") && !page.contains("Implementation"),
        "{page}"
    );
    std::fs::remove_file(dir.path().join("rival.ts")).unwrap();
    let page = query(&dir, ask, &[]);
    assert!(
        page.contains("Implementation") && page.contains("n + 42"),
        "{page}"
    );
}

#[test]
fn empty_inferred_filename_explains_how_to_keep_literal_scope() {
    let dir = project(&[("caller.ts", "const info = Notice.post(value);\n")]);
    let miss = query(&dir, r#""Notice.post""#, &[]);
    assert!(
        miss.contains("filename") && miss.contains("prefix"),
        "{miss}"
    );
    let retry = query(&dir, r#"+"Notice.post""#, &[]);
    assert!(retry.contains("Notice.post(value)"), "{retry}");
    let file = query(&dir, "filename:Notice.post", &[]);
    assert!(!file.contains("prefix"), "{file}");
}

#[test]
fn unrelated_comment_or_escaped_name_does_not_hide_a_method() {
    let dir = project(&[
        ("basket.py", A),
        (
            "other.js",
            "class F\\u0061lling {}\n// helper class\n// calls\nCart.total();\n",
        ),
    ]);
    let page = query(&dir, "Cart.total", &[]);
    assert!(
        page.contains("Implementation") && page.contains("1245"),
        "{page}"
    );
}

#[test]
fn competing_class_expressions_block_verification_but_comment_text_does_not() {
    let dir = project(&[(
        "cart.ts",
        "export class Cart { static total(x: number) { return x + 1245; } }\n",
    )]);
    for other in [
        "export const Cart: T = class { total() { return 71; } }",
        "export const Cart: { new(): any; } = class extends Base {};",
        "export const Cart = /* alt */ (class Named {});",
        "export const Cart = class Alias {}",
        "export const Cart = (class {});",
        "export const Cart = class extends(Base) {}",
        "export class C\\u0061rt {}",
        "export class Cart {", // Incomplete evidence.
    ] {
        std::fs::write(dir.path().join("other.ts"), other).unwrap();
        let page = query(&dir, "Cart.total", &[]);
        assert!(!page.contains("Implementation"), "{other} {page}");
    }
    for other in [
        "/* uses class Cart for storage */",
        "export class \\u0046oo {}",
        "const example = 'class Cart {}';",
        "export const Other = class { run() { return Cart.total(2); } };",
    ] {
        std::fs::write(dir.path().join("other.ts"), other).unwrap();
        let page = query(&dir, "Cart.total", &[]);
        assert!(
            page.contains("Implementation") && page.contains("1245"),
            "{other} {page}"
        );
    }
}

#[test]
fn unrelated_class_expressions_do_not_exhaust_the_rival_budget() {
    let dir = project(&[(
        "cart.js",
        "export class Cart { static total() { return 1245; } }\n",
    )]);
    for n in 0..30 {
        let sibling = format!("// helper class\n// more\n// text\nconst Service{n}=class{{cost(){{return Cart.total();}}}};\nclass /* first */ /* second */ Helper{n} {{}}\n");
        std::fs::write(dir.path().join(format!("bundle{n}.js")), sibling).unwrap();
    }
    let page = query(&dir, "Cart.total", &[]);
    assert!(
        page.contains("Implementation") && page.contains("1245"),
        "{page}"
    );
}

#[test]
fn class_keyword_requires_a_right_boundary_in_an_assignment() {
    let dir = project(&[(
        "cart.js",
        "export class Cart { static total() { return 1245; } }\n",
    )]);
    for n in 0..6 {
        std::fs::write(
            dir.path().join(format!("job{n}.js")),
            "const Cart = classFactory(); Cart.total();\n",
        )
        .unwrap();
    }
    let page = query(&dir, "Cart.total", &[]);
    assert!(
        page.contains("Implementation") && page.contains("1245"),
        "{page}"
    );
}

#[test]
fn unrelated_types_and_doc_comments_do_not_nominate_an_assignment() {
    let dir = project(&[(
        "cart.ts",
        "export class Cart { static total() { return 1245; } }\n",
    )]);
    for n in 0..6 {
        std::fs::write(
            dir.path().join(format!("job{n}.ts")),
            r#"
function apply(Cart: any) { const Helper = class {}; return Cart.total(); }
function wrap(Cart = d) { /** note */ class Helper {} Cart.total(); }
const obj = { Cart: 1 }
const Helper = class {};
"#,
        )
        .unwrap();
    }
    let page = query(&dir, "Cart.total", &[]);
    assert!(
        page.contains("Implementation") && page.contains("1245"),
        "{page}"
    );
}

#[test]
fn the_lexical_shortlist_is_not_an_exhaustive_list_of_owners() {
    let dir = project(&[
        ("a.py", &format!("{A}# Cart total()\n")),
        ("b.py", &format!("{B}# Cart total()\n")),
    ]);
    for i in 0..3 {
        std::fs::write(dir.path().join(format!("z{i}.py")), A).unwrap();
    }
    for i in 0..30 {
        std::fs::write(
            dir.path().join(format!("d{i}.py")),
            "def total(cart):\n    return cart\n",
        )
        .unwrap();
    }
    let text = query(&dir, "Cart.total", &[]);
    assert!(
        !text.contains("owner unverified") && !text.contains("Implementation"),
        "{text}"
    );
}

#[test]
fn preserve_implicit_budget_and_follow_ups() {
    let call = format!("def submit(x):\n{}", "    x = Cart.total(x)\n".repeat(3200));
    let dir = project(&[("a.py", A), ("b.py", B), ("calls.py", &call)]);
    let text = query(&dir, "Cart.total", &[]);
    assert!(text.contains("Default outline ceiling") && !text.contains("owner unverified"));
    let long = format!(
        "class Cart:\n    def total(self):\n{}        return self.count\n",
        "        self.count += 1\n".repeat(90)
    );
    let dir = project(&[
        ("a.py", &long),
        ("b.py", B),
        ("calls.py", "def submit(x):\n    return Cart.total(x)\n"),
    ]);
    let text = query(&dir, "Cart.total", &[]);
    assert!(
        text.contains("Candidate (outline")
            && text.contains("Follow-up:")
            && text.contains("extract"),
        "{text}"
    );
}

#[test]
fn class_shadowing_the_symbol_constructor_is_not_safe() {
    let code="const tag = Symbol.for('x');\nexport class Cart {\n total() { return 12; }\n [tag]() { return 99; }\n}";
    let source =
        format!("class Symbol {{ static for(key: string) {{ return 'total'; }} }}\n{code}");
    let dir = project(&[("first.ts", code), ("second.ts", &source)]);
    assert!(!query(&dir, "Cart.total", &[]).contains("owner unverified"));
}

#[test]
fn include_literal_test_uses_without_crowding_out_the_owners() {
    let dir = project(&[
        ("a.py", A),
        ("b.py", B),
        (
            "test_calls.py",
            "def test_checkout(x):\n    return Cart.total(x)\n",
        ),
    ]);
    for i in 0..22 {
        std::fs::write(
            dir.path().join(format!("test_total{i}.py")),
            "def total(cart):\n    return cart.total()\n",
        )
        .unwrap();
    }
    let text = query(&dir, "Cart.total", &["--allow-tests", "--session", "sdk"]);
    assert!(
        text.contains("return Cart.total(x)")
            && text.contains("1245")
            && text.contains("5656")
            && !text.contains("Implementation"),
        "{text}"
    );
}

#[test]
fn ordinary_calls_cannot_hide_competing_declarations_in_a_large_scope() {
    let dir = project(&[
        (
            "left.go",
            "package left\ntype Ledger struct{}\nfunc (x Ledger) Amount() int { return 91 }\n",
        ),
        (
            "right.go",
            "package right\ntype Ledger struct{}\nfunc (x *Ledger) Amount() int { return 46 }\n",
        ),
    ]);
    // These contain both exact words. They only call the method on a value.
    for i in 0..230 {
        std::fs::write(
            dir.path().join(format!("client{i}.go")),
            "package client\nfunc cost(x Ledger) int { return x.Amount() }\n",
        )
        .unwrap();
    }
    let text = query(&dir, "Ledger.Amount", &[]);
    assert_eq!(text.matches("owner unverified").count(), 2, "{text}");
    assert!(
        text.contains("return 91") && text.contains("return 46"),
        "{text}"
    );
    assert!(!text.contains("Implementation"), "{text}");
    for i in 0..3 {
        std::fs::write(
            dir.path().join(format!("more{i}.go")),
            "package next\ntype Ledger struct{}\nfunc (x Ledger) Amount /*units*/ () int { return 28 }\n",
        ).unwrap();
    }
    let text = query(&dir, "Ledger.Amount", &[]);
    assert!(
        !text.contains("owner unverified") && !text.contains("Implementation"),
        "{text}"
    );
}

#[test]
fn do_not_drop_a_declaration_on_a_long_line_during_ranking() {
    let a = format!(
        "class Client:\n    def fetch(self):\n        return 1\n{}",
        "# Client fetch\n".repeat(8)
    );
    let z = format!(
        "class Client:\n    def fetch(self): return 34983 # {}\n\n# fetch\n{}",
        "z".repeat(2100),
        "# skip\n".repeat(100)
    );
    let dir = project(&[("a.py", &a), ("b.py", &a), ("z.py", &z)]);
    for i in 0..45 {
        std::fs::write(
            dir.path().join(format!("d{i}.py")),
            "def again():\n    return client, fetch\n".repeat(3),
        )
        .unwrap();
    }
    let text = query(&dir, "Client.fetch", &[]);
    assert!(
        !text.contains("owner unverified") && !text.contains("Implementation"),
        "{text}"
    );
}

#[test]
fn allow_the_parser_to_examine_unfinished_rust_signatures() {
    let dir = project(&[
        (
            "a.rs",
            "impl Client { pub fn fetch(&self) -> i32 { 10 } }\n",
        ),
        (
            "b.rs",
            "impl Client { pub fn fetch(&self) -> i32 { 20 } }\n",
        ),
        (
            "z.rs",
            "impl Client { pub fn fetch [T] () -> i32 { 30 } }\n",
        ),
    ]);
    for i in 0..40 {
        std::fs::write(
            dir.path().join(format!("d{i}.rs")),
            "fn read(c: Client) { c.fetch(); }\n",
        )
        .unwrap();
    }
    let text = query(&dir, "Client.fetch", &[]);
    assert!(
        !text.contains("owner unverified") && !text.contains("Implementation"),
        "{text}"
    );
}

#[test]
fn a_damaged_signature_is_not_an_ordinary_call() {
    for (extension, definition, damaged, caller) in [
        (
            "rs",
            "impl Client { pub fn fetch(&self) -> i32 { 10 } }",
            "impl Client { pub fn x.fetch(&self) -> i32 { 30 } }",
            "fn pay(x: Client) { x.fetch(); }",
        ),
        (
            "go",
            "package c\nfunc (x Client) fetch() int { return 10 }",
            "package c\nfunc (x Client).fetch() int { return 30 }",
            "package c\nfunc pay(x Client) { x.fetch() }",
        ),
    ] {
        let dir = project(&[
            (&format!("a.{extension}"), definition),
            (&format!("b.{extension}"), definition),
            (&format!("z.{extension}"), damaged),
        ]);
        for i in 0..30 {
            std::fs::write(dir.path().join(format!("client{i}.{extension}")), caller).unwrap();
        }
        let text = query(&dir, "Client.fetch", &[]);
        assert!(
            !text.contains("owner unverified") && !text.contains("Implementation"),
            "{extension}: {text}"
        );
    }
}

#[test]
fn preview_direct_symbol_keys_only_when_unshadowed() {
    let method = |prefix: &str, key: &str| {
        format!(
        "{prefix}\nexport class Stream {{\n  consume() {{ return 26; }}\n  [{key}]() {{ return this; }}\n}}\n"
    )
    };
    let first = method("", "Symbol.iterator");
    for (prefix, key, count) in [
        ("", "Symbol.asyncIterator", 2),
        (
            "function get(self, tag) { return self[tag](); }",
            "Symbol.iterator",
            2,
        ),
        ("globalThis[getKey()] = other;", "Symbol.iterator", 0),
        ("", "Symbol.iterator", 2),
        ("", "Symbol.custom", 0),
        ("", "'consume'", 0),
        (
            "const Symbol = {iterator: 'consume'};",
            "Symbol.iterator",
            0,
        ),
        ("Symbol.iterator = 'consume';", "Symbol.iterator", 0),
        ("import { Symbol } from './keys';", "Symbol.iterator", 0),
        (
            "if (true) { var {Symbol = {iterator: 'consume'}} = {}; }",
            "Symbol.iterator",
            0,
        ),
        (
            "({Symbol} = {Symbol: {iterator: 'consume'}});",
            "Symbol.iterator",
            0,
        ),
        (
            "globalThis['Symbol'] = {iterator: 'consume'};",
            "Symbol.iterator",
            0,
        ),
        (
            r"const \u0053ymbol = {iterator: 'consume'};",
            "Symbol.iterator",
            0,
        ),
    ] {
        let dir = project(&[("first.ts", &first), ("other.ts", &method(prefix, key))]);
        let text = query(&dir, "Stream.consume", &[]);
        assert_eq!(
            text.matches("owner unverified").count(),
            count,
            "{prefix} {key}: {text}"
        );
        assert!(!text.contains("Implementation"), "{text}");
    }
}

#[test]
fn preview_unrelated_deletions_without_ignoring_dynamic_keys() {
    let source = "class Catalog {\n  list() { return 32; }\n  remove() { return 19; }\n}\n";
    for (change, count) in [
        ("delete Catalog.prototype.remove;", 2),
        ("delete Catalog.prototype.list;", 0),
        ("delete Catalog.prototype[key];", 0),
        ("delete Catalog.prototype.l\\u0069st;", 0),
        ("Catalog.prototype = other;", 0),
        ("Catalog.prototype.list = other;", 0),
    ] {
        let dir = project(&[("a.js", source), ("b.js", &format!("{source}{change}"))]);
        let text = query(&dir, "Catalog.list", &[]);
        assert_eq!(
            text.matches("owner unverified").count(),
            count,
            "{change}: {text}"
        );
        assert!(!text.contains("Implementation"), "{text}");
    }
}

#[test]
fn keep_checking_plausible_owners_after_excluding_callers_from_the_tail() {
    let first = "package first\ntype Ledger struct{}\nfunc (x Ledger) Amount() int { return 4 }\n";
    let second =
        "package second\ntype Ledger struct{}\nfunc (x Ledger) Amount() int { return 8 }\n";
    let dir = project(&[("a.go", first), ("b.go", second)]);
    // Enough possible files to trigger standard ranking, plus enough
    // ordinary calls to overwhelm a second pass based only on substrings.
    for i in 0..24 {
        std::fs::write(
            dir.path().join(format!("d{i}.go")),
            "package d\n// Ledger Amount\nfunc Calculate() int { return 7 }\n",
        )
        .unwrap();
    }
    for i in 0..220 {
        std::fs::write(
            dir.path().join(format!("e{i}.go")),
            "package e\nfunc Balance(x Ledger) int { return x.Amount() }\n",
        )
        .unwrap();
    }
    let text = query(&dir, "Ledger.Amount", &[]);
    assert_eq!(text.matches("owner unverified").count(), 2, "{text}");
    for i in 0..3 {
        std::fs::write(
            dir.path().join(format!("z{i}.go")),
            format!("{second}{}", "// extra\n".repeat(200)),
        )
        .unwrap();
    }
    let text = query(&dir, "Ledger.Amount", &[]);
    assert!(
        !text.contains("owner unverified") && !text.contains("Implementation"),
        "{text}"
    );
}

#[test]
fn paired_declarations_share_a_class_without_claiming_dispatch() {
    let dir = project(&[
        ("current.py","@register\nclass Account:\n    def deposit(self):\n        return 42501\n    if not TYPE_CHECKING:\n        def balance(self):\n            return 42502\n"),
        ("old.py","class Account:\n    def balance(self):\n        return 77777\n"),
    ]);
    for q in [
        "Account.deposit Account.balance",
        "Compare Account.balance and Account.deposit.",
    ] {
        for format in ["outline", "outline-xml", "plain", "xml", "color", "json"] {
            let text = query(&dir, q, &["-o", format]);
            assert!(
                text.contains("42501") && text.contains("42502") && !text.contains("77777"),
                "{format}: {text}"
            );
            if format == "json" {
                let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
                assert!(
                    parsed["results"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|r| r["context_role"] == "candidate"),
                    "{text}"
                );
            } else {
                assert_eq!(
                    text.matches("owner unverified").count(),
                    2,
                    "{format}: {text}"
                );
            }
        }
    }
    let q = "Account.deposit Account.balance";
    let flags = ["-o", "outline", "--session", "paired", "--max-results", "1"];
    let a = query(&dir, q, &flags);
    let b = query(&dir, q, &flags);
    assert!(
        a.contains("42501") && !a.contains("42502") && b.contains("42502") && !b.contains("42501"),
        "{a}\n{b}"
    );
    let c = query(&dir, q, &flags);
    assert!(
        c.contains("All results retrieved") && !c.contains("77777"),
        "{c}"
    );
}

#[test]
fn paired_declarations_keep_verified_hits_first_and_reject_overrides() {
    let ref_file = "class Fixed:\n    def total(self):\n        return 4100\n";
    for tail in [
        "",
        "\nimport Cart.helpers\n",
        "\nCart.total = changed\n",
        "    from elsewhere import total\n",
        "    def total(self): return 9999\n",
        "\nif __name__ == '__main__':\n    from elsewhere import Cart\n",
    ] {
        let owner = format!("@decorate\n{A}{tail}");
        let dir = project(&[("ref.py", ref_file), ("source.py", &owner)]);
        let q = "Cart.total Fixed.total";
        let out = query(&dir, q, &["-o", "outline"]);
        assert!(out.contains("4100"), "{tail}: {out}");
        assert_eq!(out.contains("1245"), tail.is_empty(), "{tail}: {out}");
        assert_eq!(
            out.contains("owner unverified"),
            tail.is_empty(),
            "{tail}: {out}"
        );
        assert_eq!(
            out.contains("Unresolved: Cart.total"),
            !tail.is_empty(),
            "{tail}: {out}"
        );
        let first = query(&dir, q, &["-o", "outline", "--max-results", "1"]);
        assert!(first.contains("4100") && !first.contains("1245"), "{first}");
    }
}

#[test]
fn lowercase_owner_requires_one_complete_declaration_pair() {
    let first = "class archive {\n open_item() {return 2040}\n close_item() {return 2050}\n}\n";
    let q = "archive.open_item archive.close_item";
    let dir = project(&[("main.js", first)]);
    let text = query(&dir, q, &["-o", "outline"]);
    assert!(
        text.contains("2040")
            && text.contains("2050")
            && text.matches("owner unverified").count() == 2,
        "{text}"
    );
    std::fs::write(dir.path().join("other.js"), first.replace("2040", "9999")).unwrap();
    let ambiguous = query(&dir, q, &["-o", "outline"]);
    assert!(
        !ambiguous.contains("owner unverified") && !ambiguous.contains("Implementation"),
        "{ambiguous}"
    );
    for source in [
        "class archive { open_item() {return 2040} close_item() {return 2050} }",
        "class archive {\n open_item() {return 2040}\n }\nclass other {\n close_item() {return 2050}\n}",
        "function access(archive) {return [archive.open_item, archive.close_item]}",
    ] {
        let dir=project(&[("data.js",source)]);
        let out=query(&dir,q,&["-o","outline"]);
        assert!(!out.contains("owner unverified"),"{out}");
    }
}

#[test]
fn prose_and_unverified_pairs_preserve_their_distinct_fallbacks() {
    let dir=project(&[("fans.py","class air_vent:\n    def drain(self):\n        return 3321\nclass spare_vent:\n    def drain(self):\n        return 4321\n")]);
    let out = query(
        &dir,
        "Compare air_vent.drain and gas_vent.drain.",
        &["-o", "outline"],
    );
    assert!(
        out.contains("3321") && out.contains("Unresolved: gas_vent.drain") && !out.contains("4321"),
        "{out}"
    );
}

#[test]
fn paired_compaction_keeps_logic_when_only_documentation_makes_a_method_large() {
    let source=format!("class Counter:\n    def advance(self):\n        \"\"\"An extended explanation.\n{}        \"\"\"\n        value = self.value\n        if value > 0:\n            value = value - 7744\n        return value\n    def reset(self):\n        self.value = 1022\n","        documentation line\n".repeat(60));
    let dir = project(&[("counter.py", &source)]);
    let out = query(
        &dir,
        "Counter.advance Counter.reset",
        &["-o", "outline", "--max-tokens", "900"],
    );
    assert!(
        out.contains("7744")
            && out.contains("1022")
            && out.contains("lines omitted")
            && !out.contains("documentation line"),
        "{out}"
    );
}

#[test]
fn a_literal_pair_of_properties_cannot_be_hidden_by_a_namesake_class() {
    let dir = project(&[
        (
            "main.py",
            "class archive:\n    def rotate(self): return 4100\n    def flush(self): return 4200\n",
        ),
        (
            "use.py",
            "def read(archive):\n    return [archive.rotate, archive.flush]\n",
        ),
    ]);
    let out = query(&dir, "archive.rotate archive.flush", &["-o", "outline"]);
    assert!(
        out.contains("return [archive.rotate, archive.flush]") && !out.contains("owner unverified"),
        "{out}"
    );
}

#[test]
fn one_source_line_does_not_prove_two_methods_were_delivered() {
    let dir = project(&[(
        "single.js",
        "class Archive { rotate() {return 7410} flush() {return 7520} }",
    )]);
    let out = query(&dir, "Archive.rotate Archive.flush", &["-o", "outline"]);
    assert!(
        out.contains("7410") && (out.contains("7520") || out.contains("Unresolved: Archive.flush")),
        "{out}"
    );
}

#[test]
fn compacting_comments_keeps_lookalikes_and_interior_executable_lines() {
    let source=format!("class Pipeline {{\n run() {{\n  const raw = `\n// part of string\n`;\n{}  const size = raw.length; // units\n{}  if (size > 100) return 144;\n  return 233;\n }}\n reset() {{return 377}}\n}}\n", "  // first block\n".repeat(30), "  // second block\n".repeat(25));
    let dir = project(&[("pipeline.js", &source)]);
    let out = query(
        &dir,
        "Pipeline.run Pipeline.reset",
        &["-o", "outline", "--max-tokens", "850"],
    );
    for line in [
        "// part of string",
        "const size = raw.length; // units",
        "return 144",
        "return 233",
        "377",
        "lines omitted",
    ] {
        assert!(out.contains(line), "{line} {out}");
    }
    assert!(
        !out.contains("first block") && !out.contains("second block"),
        "{out}"
    );
}

#[test]
fn a_preview_in_the_same_file_stays_behind_a_verified_result() {
    let dir = project(&[("rates.py","@decorate\nclass Cart:\n    def fee(self):\n        return 5210\nclass Fixed:\n    def fee(self):\n        return 4420\n")]);
    for format in ["outline", "outline-xml"] {
        let out = query(
            &dir,
            "Cart.fee Fixed.fee",
            &["-o", format, "--max-tokens", "2000"],
        );
        assert!(
            out.find("4420").unwrap() < out.find("5210").unwrap(),
            "{out}"
        );
    }
}

#[test]
fn check_the_order_and_scope_of_class_body_bindings() {
    let dir=project(&[("fees.py","class Cart:\n    from util import total\n    def total(self): return 1280\n    class Child:\n        from nested import total\n    def tax(self): return 1640\n")]);
    let q = "Cart.total Cart.tax";
    let out = query(&dir, q, &["-o", "outline"]);
    assert!(
        out.contains("1280") && out.contains("1640") && !out.contains("Unresolved"),
        "{out}"
    );
    for late in [
        "class total: pass",
        "for total in range(3): pass",
        "if (total := 42): pass",
        "with context() as total: pass",
        "try: pass\n    except Exception as total: pass",
        "match value:\n        case total: pass",
    ] {
        let src=format!("class Cart:\n    def total(self): return 1280\n    {late}\n    def tax(self): return 1640\n");
        let dir = project(&[("fees.py", &src)]);
        let out = query(&dir, q, &["-o", "outline"]);
        assert!(
            out.contains("Unresolved: Cart.total") && !out.contains("1280") && out.contains("1640"),
            "{late}: {out}"
        );
    }
}

#[test]
fn dense_documented_code_cannot_use_the_other_method_budget() {
    let assignments = (0..30).map(|n| format!("        self.row{n} = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19]\n")).collect::<String>();
    let source=format!("class Cart:\n    def total(self):\n        \"\"\"Notes.\n{}        \"\"\"\n{assignments}        return 1245\n    def tax(self):\n        return 4100\n","        notes\n".repeat(52));
    let dir = project(&[("cart.py", &source)]);
    let out = query(
        &dir,
        "Cart.total Cart.tax",
        &["-o", "outline", "--max-tokens", "2000"],
    );
    assert!(
        out.contains("4100") && out.contains("1245") && out.matches("self.row").count() < 30,
        "{out}"
    );
}

#[test]
fn unverified_class_declarations_do_not_replace_a_file_using_both_names() {
    let dir = project(&[
        ("different.py","@register\nclass Cart:\n    def total(self): return 9000\n    def tax(self): return 9100\n"),
        ("checkout.py","from external import Cart\ndef render():\n    return [Cart.total(), Cart.tax()]\n"),
    ]);
    for q in ["Cart.total Cart.tax", "Cart.tax() Cart.total()"] {
        let out = query(&dir, q, &["-o", "outline"]);
        assert!(
            out.contains("return [Cart.total(), Cart.tax()]") && !out.contains("owner unverified"),
            "{out}"
        );
    }
}

#[test]
fn single_preview_keeps_literal_precedence_and_checks_every_symbol() {
    let owner = "class Stream {\n  readonly [Symbol.toStringTag] = 'Stream';\n  consume() { return 9761; }\n  [Symbol.iterator]() { return this; }\n}\n";
    let dir = project(&[("stream.ts", owner)]);
    let term = "Stream.consume";
    let flags = ["--session", "once"];
    let page = query(&dir, term, &flags);
    assert!(
        page.contains("owner unverified") && page.contains("9761"),
        "{page}"
    );
    assert!(!page.contains("Implementation"), "{page}");
    let next = query(&dir, term, &flags);
    assert!(!next.contains("9761"), "{next}");
    for extra in ["Symbol.unknown", "other", "'consume'"] {
        let bad = owner.replace("Symbol.toStringTag", extra);
        let dir = project(&[("stream.ts", &bad)]);
        let page = query(&dir, term, &[]);
        assert!(!page.contains("9761"), "{page}");
    }
    for prefix in [
        "const Symbol = other;",
        "globalThis[key] = replacement;",
        "Symbol.iterator = 'consume';",
        "Object.defineProperty(globalThis, 'Symbol', { value: fake });",
        "Reflect.defineProperty(window, 'Symbol', { value: fake });",
        "const g = globalThis; g['Symbol'] = {toStringTag:'consume'};",
        "const g = (window); const h = g; Object.defineProperty(h, 'Symbol', {value:fake});",
    ] {
        let source = format!("{prefix}\n{owner}");
        let dir = project(&[("stream.ts", &source)]);
        let page = query(&dir, term, &[]);
        assert!(!page.contains("9761"), "{page}");
    }
    std::fs::write(
        dir.path().join("user.ts"),
        "function start() { return Stream.consume(3456); }",
    )
    .unwrap();
    let page = query(&dir, term, &["--max-results", "1"]);
    assert!(page.contains("3456") && !page.contains("9761"), "{page}");
}

#[test]
fn a_rebound_method_is_excluded_even_via_an_alias_chain() {
    let source = "class Session:\n    def token(self):\n        return 6198\nOther = Session\nAlias = Other\nOther = Alias\nAlias.token = replacement\n";
    let dir = project(&[("session.py", source)]);
    let page = query(&dir, "Session.token", &[]);
    assert!(!page.contains("6198"), "{page}");
}

#[test]
fn inherited_methods_distinguish_module_and_local_aliases() {
    let src = "class Root:\n    def token(self): return 3219\nclass Session(Root): pass\nclass Other: pass\n";
    let local = "def store():\n    cls = Root\n    return cls\ndef elsewhere():\n    cls = Other\n    obj = cls\n    obj.token = 777\n";
    for body in [local, "class One:\n    cls = Root\nclass Two:\n    cls = Other\n    obj = cls\n    obj.token = 777\n"] {
        let dir = project(&[("session.py", &format!("{src}{body}"))]);
        let page = query(&dir, "Session.token", &[]);
        assert!(page.contains("3219"), "{page}");
    }
    let dir = project(&[(
        "session.py",
        &format!("{src}A = Root\nB = A\ndel B.token\n"),
    )]);
    let page = query(&dir, "Session.token", &[]);
    assert!(!page.contains("3219"), "{page}");
}

#[test]
fn javascript_function_locals_do_not_extend_a_module_alias() {
    let source = "class Root {\n token() { return 3219; }\n}\nclass Session extends Root {}\nclass Other {}\n";
    for body in [
        "function elsewhere() { const cls = Other; const obj = cls; obj.prototype.token = 777; }",
        "const elsewhere = function* () { const obj = cls; obj.prototype.token = 777; };",
    ] {
        let other =
            format!("{source}function store() {{ const cls = Root; return cls; }}\n{body}\n");
        let dir = project(&[("session.js", &other)]);
        let page = query(&dir, "Session.token", &[]);
        assert!(page.contains("3219"), "{page}");
    }
    for bind in ["let B; const A = B = Root;", "let A,B; A = (B = Root);"] {
        let patched = format!("{source}{bind}\nA.prototype.token = 777;\n");
        let dir = project(&[("session.js", &patched)]);
        let page = query(&dir, "Session.token", &[]);
        assert!(!page.contains("3219"), "{page}");
    }
}
