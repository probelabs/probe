//! Ordinary lexical matches can bypass definition ranking. Exercise the
//! shared outline collector on declarations too large to display in full.
use std::process::Command;

fn outline(ext: &str, body: &str, query: &str, format: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("policy.{ext}"));
    let padding = "    ping();\n".repeat(70);
    std::fs::write(path, body.replace("PAD\n", &padding)).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .env_remove("PROBE_SESSION_ID")
        .env("HOME", dir.path())
        .current_dir(dir.path())
        .args([
            "search",
            query,
            ".",
            "--exact",
            "-o",
            format,
            "--max-tokens",
            "1200",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.matches("ping()").count() < 4, "{text}");
    text
}

#[test]
fn a_matched_condition_keeps_both_short_outcomes_and_the_tested_local() {
    for (ext, body, query, input, left, right) in [
        ("py", "def grade(item):\nPAD\n    delta = item.high - item.low\n    if delta > item.margin:\n        gain = 2\n    else:\n        gain = 0\nPAD\n    return gain", "margin", "delta = item.high - item.low", "gain = 2", "gain = 0"),
        ("c", "int grade(int n) {\nPAD\n    if (n > CUTOFF)\n        return 1;\n    else\n        return 7;\nPAD\n}", "CUTOFF", "grade(int n)", "return 1;", "return 7;"),
        ("go", "package lib\nfunc grade(item Item) int {\nPAD\n    if item.Blocked {\n        return 0\n    } else {\n        return 3\n    }\nPAD\n}", "Blocked", "grade(item Item)", "return 0", "return 3"),
    ] {
        for format in ["outline", "outline-xml"] {
            let text = outline(ext, body, query, format);
            for value in [input, left, right] {
                assert!(text.contains(value), "{ext} missing {value}: {text}");
            }
        }
    }
}

#[test]
fn a_return_must_actually_read_the_matched_binding() {
    let body = "function grade(item: Item) {\nPAD\n    if (item.active) {\n        const rate = getMultiplier(item);\n        return rate + 2;\n    }\nPAD\n    return 0;\n}";
    let text = outline("ts", body, "getMultiplier", "outline");
    assert!(text.contains("return rate + 2;"), "{text}");
    let other = body.replace("rate + 2", "item.rate");
    let text = outline("ts", &other, "getMultiplier", "outline");
    assert!(!text.contains("return item.rate;"), "{text}");
}

#[test]
fn avoid_pulling_in_arbitrary_calls_or_a_whole_branch_chain() {
    let body = "def grade(item):\nPAD\n    if item.special:\n        audit(item)\n        return 4\n    elif item.ready:\n        return 6\n    else:\n        return 9\nPAD\n    return 1";
    let text = outline("py", body, "special", "outline");
    for unwanted in ["audit(item)", "return 6", "return 9"] {
        assert!(!text.contains(unwanted), "{text}");
    }
}

fn lexical_rows(source: &str, matches: &[usize], rank: usize) -> Vec<usize> {
    use probe_code::models::SearchResult;
    use probe_code::search::search_output::collect_outline_lines;
    use std::{collections::HashMap, path::PathBuf, sync::Arc};
    let file = "ranked.ts";
    let hit = SearchResult {
        file: file.into(),
        code: source.into(),
        lines: (1, source.lines().count()),
        matched_lines: Some(matches.iter().map(|n| n - 1).collect()),
        rank: Some(rank),
        ..Default::default()
    };
    let cache = HashMap::from([(PathBuf::from(file), Arc::new(source.to_owned()))]);
    collect_outline_lines(&hit, file, &cache)
        .0
        .into_iter()
        .map(|(n, _)| n)
        .collect()
}

#[test]
fn ranked_small_callable_and_nearly_visible_fallback_get_a_bounded_completion() {
    let code = "function openStream(raw: string) {
    const bytes = decode(raw)
    if (!bytes) {
        return null
    }
    flush()
    return read(bytes)
}";
    assert_eq!(lexical_rows(code, &[1], 1).len(), 8);
    assert!(!lexical_rows(code, &[1], 11).contains(&6));
    let code = "function pick(x: number) {
    if (x === 1) {
        return 4
    }
    if (x === 2) {
        return 5
    }
    return null
}";
    assert!(lexical_rows(code, &[2, 5], 1).contains(&8));
    let code = code.replace("return null", "pending--");
    assert!(lexical_rows(&code, &[2, 5], 1).contains(&8));
    assert!(!lexical_rows(&code, &[2, 5], 11).contains(&8));
}

#[test]
fn block_constants_feed_visible_tests_without_matching_qualified_paths() {
    for format in ["outline", "outline-xml"] {
        for keyword in ["const", "static"] {
            let body = format!("fn check(r: Record) -> bool {{\nPAD\n    {keyword} LIMIT: usize = 37;\n    if r.measured > LIMIT {{ return false; }}\nPAD\n    true\n}}");
            let text = outline("rs", &body, "measured", format);
            assert!(text.contains("LIMIT: usize = 37;"), "{text}");
            for expr in ["config::LIMIT", "r.LIMIT", "r.other /* LIMIT */"] {
                let other = body.replace("> LIMIT", &format!("> {expr}"));
                let text = outline("rs", &other, "measured", format);
                assert!(!text.contains("LIMIT: usize = 37;"), "{text}");
            }
        }
    }
}

#[test]
fn inner_constant_hides_outer_constant() {
    let body = "fn check(r: Record) -> bool {\nPAD\n    const LIMIT: usize = 100;\n    if r.ready {\n        const LIMIT: usize = 3;\n        if r.measured > LIMIT { return false; }\n    }\nPAD\n    true\n}";
    let text = outline("rs", body, "measured", "outline");
    assert!(text.contains("LIMIT: usize = 3;"), "{text}");
    assert!(!text.contains("LIMIT: usize = 100;"), "{text}");
}

#[test]
fn validated_returns_keep_short_exception_checks_on_the_same_local() {
    for (ext,body) in [
        ("py","def check(item):\nPAD\n    value = compute_offset(item)\n    if value.end < 4:\n        raise InvalidOffset()\n    return value\nPAD\n"),
        ("ts","function check(item: Item) {\nPAD\n    const value = compute_offset(item);\n    if (value.end < 4) {\n        throw new InvalidOffset();\n    }\n    return value;\nPAD\n}"),
    ] {
        for format in ["outline","outline-xml"] {
            let text = outline(ext,body,"compute_offset",format);
            for part in ["InvalidOffset()", "value.end", "return value"] {
                assert!(text.contains(part), "{ext} missing {part}: {text}");
            }
            for other in [body.replace("value.end","item.value"),body.replace("return value","return item"),body.replace("value.end", &format!("value.end {}"," ".repeat(550)))] {
                let text=outline(ext,&other,"compute_offset",format);
                assert!(!text.contains("InvalidOffset()"),"{text}");
            }
        }
    }
}

#[test]
fn a_qualified_return_is_not_a_local_read() {
    let body = "fn check() -> i32 {\nPAD\n    let value = compute_offset();\n    return config::value;\nPAD\n}";
    let text = outline("rs", body, "compute_offset", "outline");
    assert!(!text.contains("return config::value"), "{text}");
}

#[test]
fn passing_a_keyword_does_not_test_a_local() {
    let body = "def check(item):\nPAD\n    value = compute_offset(item)\n    if invalid(value=4):\n        raise InvalidOffset()\n    return value\nPAD\n";
    let text = outline("py", body, "compute_offset", "outline");
    assert!(!text.contains("InvalidOffset"), "{text}");
    let text = outline(
        "py",
        &body.replace("value=4", "offset=value"),
        "compute_offset",
        "outline",
    );
    assert!(text.contains("InvalidOffset"), "{text}");
}

#[test]
fn an_exception_check_must_read_the_local_and_have_no_alternative() {
    let cpp = "int check(Item item) {\nPAD\n    auto value = compute_offset(item);\n    if (config::value < 4) { throw InvalidOffset(); }\n    return value;\nPAD\n}";
    let text = outline("cpp", cpp, "compute_offset", "outline");
    assert!(!text.contains("InvalidOffset"), "{text}");
    let py = "def check(item):\nPAD\n    value = compute_offset(item)\n    if value.end < 4:\n        raise InvalidOffset()\n    return value\nPAD\n";
    for other in [
        py.replace(
            "    return value",
            "    else:\n        item.save()\n    return value",
        ),
        py.replace("value =", "a, value ="),
        py.replace(
            "if value.end < 4:",
            "if (\n        value.end\n        < 4\n    ):",
        ),
    ] {
        let text = outline("py", &other, "compute_offset", "outline");
        assert!(!text.contains("InvalidOffset"), "{text}");
    }
}

#[test]
fn comments_can_share_a_bounded_validation_span() {
    let body = "def check(item):\nPAD\n    value = compute_offset(item)\n    # Reject an empty field\n    if value.empty:\n        raise Empty()\n    # Validated\n    return value\nPAD\n";
    let text = outline("py", body, "compute_offset", "outline");
    assert!(text.contains("raise Empty()"), "{text}");
    let other = body.replace("    # Validated", "    report(item)");
    let text = outline("py", &other, "compute_offset", "outline");
    assert!(!text.contains("raise Empty()"), "{text}");
}
