//! Exercise the optional declarations with a full graph row allowance and
//! room left in the token budget. Both named implementations fit first.
use probe_code::search::context_graph::related;

fn graph(name: &str, source: &str, cap: usize) -> String {
    let project = tempfile::tempdir().unwrap();
    std::fs::write(project.path().join(name), source).unwrap();
    let reply = related("choose preserve", project.path(), cap, &[], false).unwrap();
    assert!(reply.contains("File: "), "{reply}");
    reply
}

fn python(declarations: &str, parameters: &str, body: &str) -> String {
    let padding = "    pass\n".repeat(174);
    let source = format!(
        "{declarations}\ndef choose({parameters}):\n{padding}    {body}\ndef preserve(x):\n{padding}    return x\n"
    );
    let reply = graph("matcher.py", &source, 5000);
    assert!(body.lines().all(|line| reply.contains(line)), "{reply}");
    assert!(reply.contains("return x"), "{reply}");
    reply
}

#[test]
fn include_a_complete_pattern_once_for_repeated_reads() {
    let source = "import re\nTOKEN = re.compile(\n    r'[a-z]+',\n    re.I)\nNOISE = 700";
    let reply = python(
        source,
        "x",
        "return TOKEN.search(x) or TOKEN.search('fallback')",
    );
    assert_eq!(
        reply
            .matches("2 TOKEN = re.compile(\n3     r'[a-z]+',\n4     re.I)\n")
            .count(),
        1,
        "{reply}"
    );
    assert!(!reply.contains("NOISE"), "{reply}");
}

#[test]
fn do_not_link_parameters_rebindings_other_receivers_or_unrelated_rows() {
    for (decl, parameters, body) in [
        ("RATE = 37", "x, RATE", "return x * RATE"),
        (
            "RATE = 37\nif enabled:\n    RATE = load()",
            "x",
            "return x * RATE",
        ),
        ("RATE = 37\nfrom options import *", "x", "return x * RATE"),
        ("RATE = 37", "x", "return x.RATE"),
        ("RATE = 37", "x", "return 'RATE'"),
        ("RATE = 37; unknown()", "x", "return x * RATE"),
    ] {
        let reply = python(decl, parameters, body);
        assert!(!reply.contains("RATE = 37"), "{reply}");
    }
}

#[test]
fn only_explicit_constants_supply_a_multiplier() {
    let padding = "    x++\n".repeat(174);
    for (file, decl, function, args) in [
        ("scale.js", "export const", "function", "(x)"),
        ("scale.go", "package scale\nconst", "func", "(x int) int"),
    ] {
        let source = format!(
            "{decl} RATE = 37\n{function} choose{args} {{\n{padding}    return x * RATE\n}}\n\
             {function} preserve{args} {{\n{padding}    return x\n}}\n"
        );
        let reply = graph(file, &source, 5000);
        assert!(reply.contains("const RATE = 37"), "{reply}");
        assert!(reply.contains("return x * RATE"), "{reply}");
        let mutable = source.replace("const RATE", "var RATE");
        let reply = graph(file, &mutable, 5000);
        assert!(!reply.contains("var RATE"), "{reply}");
    }
}

#[test]
fn match_results_keep_unconditional_values_without_displacing_primary_rows() {
    let padding = "    ();\n".repeat(173);
    let source = format!(
        r#"const BASE: u32 = 10;
const DOUBLE: u32 = BASE * 2;
#[cfg(feature = "custom")]
const OTHER: u32 = 45;
fn choose(x: u32) -> u32 {{
{padding}    match x {{
        0 => BASE,
        1 => DOUBLE,
        _ => OTHER,
    }}
}}
fn preserve(x: u32) -> u32 {{
{padding}    x
}}
"#
    );
    let reply = graph("rates.rs", &source, 5000);
    assert!(
        reply.contains("1 const BASE: u32 = 10;\n2 const DOUBLE: u32 = BASE * 2;"),
        "{reply}"
    );
    assert!(reply.contains("_ => OTHER,"), "{reply}");
    assert!(!reply.contains("const OTHER"), "{reply}");
    let short = graph("rates.rs", &source, 256);
    assert!(
        short.contains("fn choose(") && short.contains("fn preserve("),
        "{short}"
    );
    assert!(short.ends_with("... (token limit)\n"), "{short}");
    assert!(!short.contains("const BASE"), "{short}");
}

#[test]
fn conditional_reads_do_not_invalidate_a_constant() {
    let reply = python("RATE = 37", "x", "if RATE:\n        return x * RATE");
    assert!(reply.contains("RATE = 37"), "{reply}");
}
