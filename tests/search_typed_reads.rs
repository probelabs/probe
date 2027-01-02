//! A deferred method needs a qualified call or a constructor that connects
//! it to the other requested declarations. Names alone can be ambiguous.
use std::{fs, process::Command};

fn search(files: &[(&str, &str)], query: &str, flags: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (path, source) in files {
        fs::write(dir.path().join(path), source).unwrap();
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
            "--format",
            "outline",
            "--session",
            "types",
        ])
        .args(flags)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

const QUERY: &str = "rate_table Parcel quote";
const RATES: &str = "pub struct Parcel { amount: i32 }

impl Parcel {
    pub fn quote(n: i32) -> i32 {
        if n < 0 {
            return -1;
        }
        n * 12
    }
}
";

const CALLER: &str = "mod rates;

pub fn rate_table(n: i32) -> i32 {
    rates::Parcel::quote(n)
}
";

#[test]
fn a_qualified_call_shows_the_method_instead_of_repeating_its_read() {
    let direct = CALLER
        .replace("mod rates;", "mod rates;\nuse rates::Parcel;")
        .replace("rates::Parcel::quote", "Parcel::quote");
    for caller in [CALLER, &direct] {
        let page = search(&[("lib.rs", caller), ("rates.rs", RATES)], QUERY, &[]);
        for expected in ["Parcel::quote(n)", "if n < 0", "n * 12"] {
            assert!(page.contains(expected), "missing {expected} in {page}");
        }
        assert!(!page.contains("Parcel.quote ·"), "{page}");
    }
}

#[test]
fn a_type_annotation_and_a_callback_on_the_same_line_are_independent() {
    let caller = "mod rates;
use rates::Parcel;

pub fn rate_table(n: i32, quote: fn(i32) -> i32) -> i32 {
    let _x: Option<Parcel> = None; quote(n)
}
";
    let page = search(&[("lib.rs", caller), ("rates.rs", RATES)], QUERY, &[]);
    assert!(page.contains("Option<Parcel> = None; quote(n)"), "{page}");
    assert!(!page.contains("n * 12"), "{page}");
}

#[test]
fn competing_rust_implementations_stay_available_as_reads() {
    let caller = CALLER
        .replace("mod rates;", "mod rates;\nmod other;\nuse rates::Parcel;")
        .replace("rates::Parcel::quote", "Parcel::quote");
    let other = RATES.replace("n * 12", "n * 99");
    let page = search(
        &[
            ("lib.rs", &caller),
            ("rates.rs", RATES),
            ("other.rs", &other),
        ],
        QUERY,
        &[],
    );
    assert!(page.contains("Parcel::quote(n)"), "{page}");
    assert!(!page.contains("n * 12"), "{page}");
    assert!(!page.contains("n * 99"), "{page}");
    assert!(page.contains("Parcel.quote ·"), "{page}");
}

#[test]
fn a_qualified_call_cannot_bypass_the_page_limits() {
    for flags in [
        ["--max-results", "1"],
        ["--max-bytes", "105"],
        ["--max-tokens", "32"],
    ] {
        let page = search(&[("lib.rs", CALLER), ("rates.rs", RATES)], QUERY, &flags);
        assert!(page.contains("rates::Parcel::quote(n)"), "{page}");
        assert!(!page.contains("n * 12"), "{page}");
    }
}

#[test]
fn a_rust_factory_can_wrap_the_requested_type_in_an_option() {
    let method = RATES.replace("fn quote", "fn compute_quote");
    let source = format!(
        "{method}
pub fn build(n: i32) -> Option<Parcel> {{
    Some(Parcel {{ amount: n }})
}}
"
    );
    let page = search(&[("rates.rs", &source)], "compute_quote Parcel build", &[]);
    assert!(page.contains("n * 12"), "{page}");
    assert!(page.contains("Some(Parcel { amount: n })"), "{page}");
}

const GO_RATES: &str = "package rates

type Parcel struct { amount int }

func (p Parcel) ComputeQuote() int {
    if p.amount < 0 {
        return -1
    }
    return p.amount * 12
}

func Build(n int) Parcel {
    return Parcel{amount: n}
}
";

const GO_DECOY: &str = "package rates

type Builder struct{}
func (b Builder) Build(n int) int {
    return 99
}
";

#[test]
fn a_go_composite_literal_distinguishes_the_factory_from_an_unrelated_build() {
    let query = "ComputeQuote Parcel Build";
    // A declared Parcel result independently links the requested factory.
    // Use an erased result here to isolate the composite literal signal.
    let rates = GO_RATES.replace("Build(n int) Parcel", "Build(n int) any");
    let page = search(&[("rates.go", &rates), ("decoy.go", GO_DECOY)], query, &[]);
    assert!(page.contains("return p.amount * 12"), "{page}");
    assert!(page.contains("return Parcel{amount: n}"), "{page}");
    assert!(!page.contains("return 99"), "{page}");

    let declaration = rates.replace("return Parcel{amount: n}", "var p Parcel\n    return p");
    let page = search(
        &[("rates.go", &declaration), ("decoy.go", GO_DECOY)],
        query,
        &[],
    );
    assert!(page.contains("return p.amount * 12"), "{page}");
    assert!(!page.contains("var p Parcel"), "{page}");
    let typed = declaration.replace("Build(n int) any", "Build(n int) Parcel");
    let page = search(&[("rates.go", &typed), ("decoy.go", GO_DECOY)], query, &[]);
    assert!(
        page.contains("var p Parcel") && !page.contains("return 99"),
        "{page}"
    );
}

const API: &str = "import parcel

def rate_table(rate):
    return parcel.Parcel(rate)
";

const PARCEL: &str = r#"class Parcel:
    def __init__(self, amount):
        self.amount = amount

    def quote(self):
        if self.amount < 0:
            raise ValueError("bad amount")
        return self.amount * 12
"#;

#[test]
fn a_python_property_does_not_identify_the_requested_class() {
    let unrelated = "class FlatRate:
    def quote(self):
        return self.Parcel
";
    let page = search(
        &[
            ("api.py", API),
            ("parcel.py", PARCEL),
            ("flat.py", unrelated),
        ],
        QUERY,
        &[],
    );
    assert!(page.contains("return parcel.Parcel(rate)"), "{page}");
    assert!(!page.contains("return self.Parcel"), "{page}");
}

#[test]
fn a_python_namesake_cannot_supply_the_imported_types_method() {
    let other = PARCEL.replace("amount * 12", "amount * 88");
    let page = search(
        &[("api.py", API), ("parcel.py", PARCEL), ("other.py", &other)],
        QUERY,
        &[],
    );
    assert!(page.contains("return parcel.Parcel(rate)"), "{page}");
    assert!(!page.contains("self.amount * 88"), "{page}");
}

#[test]
fn an_external_module_or_alias_does_not_target_a_local_namesake() {
    for (import, call) in [
        ("use external::shipping;", "shipping::Parcel::quote"),
        ("use external::Other as Parcel;", "Parcel::quote"),
    ] {
        let caller = CALLER
            .replace("mod rates;", &format!("mod rates;\n{import}"))
            .replace("rates::Parcel::quote", call);
        let page = search(&[("lib.rs", &caller), ("rates.rs", RATES)], QUERY, &[]);
        assert!(page.contains(call), "{page}");
        assert!(!page.contains("n * 12"), "{page}");
    }
}

#[test]
fn a_local_type_declaration_hides_the_receiver_type() {
    let code = GO_RATES.replace(
        "Build(n int) Parcel {\n    return Parcel{amount: n}",
        "Build(n int) int {\n    type Parcel struct { amount int }\n    return Parcel{amount: n+123}.amount",
    );
    let page = search(
        &[("rates.go", &code), ("decoy.go", GO_DECOY)],
        "ComputeQuote Parcel Build",
        &[],
    );
    assert!(page.contains("p.amount * 12"), "{page}");
    assert!(!page.contains("n+123"), "{page}");
}

#[test]
fn explicit_crate_qualification_cannot_bypass_a_module_alias() {
    let caller = CALLER
        .replace("mod rates;", "use external::shipping as rates;")
        .replace("rates::Parcel::quote", "crate::rates::Parcel::quote");
    let page = search(&[("lib.rs", &caller), ("rates.rs", RATES)], QUERY, &[]);
    assert!(page.contains("crate::rates::Parcel::quote"), "{page}");
    assert!(!page.contains("n * 12"), "{page}");
}
