//! A case-insensitive full name can match lexically even when splitting the
//! query into words leaves the matching block with no BM25 score.
use serde_json::Value;
use std::{fs, path::Path, process::Command};
use tempfile::TempDir;

const QUERY: &str = "BetaCloverTruck";
const PAIR: &[(&str, &str)] = &[
    ("north.py", "def north():\n    return BetaCloverTruck()\n"),
    ("south.py", "def south():\n    return BETACLOVERTRUCK()\n"),
];

fn project(files: &[(&str, &str)]) -> TempDir {
    let root = tempfile::tempdir().unwrap();
    for (name, source) in files {
        fs::write(root.path().join(name), source).unwrap();
    }
    root
}

fn search(root: &TempDir, query: &str, session: &str, args: &[&str]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root.path())
        .env("HOME", root.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", query, ".", "-o", "json", "--session", session])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

fn assert_files(page: &Value, expected: &[&str]) {
    let mut files: Vec<_> = page["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|hit| {
            Path::new(hit["file"].as_str().unwrap())
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
        })
        .collect();
    files.sort_unstable();
    assert_eq!(files, expected, "{page}");
    assert_eq!(page["summary"]["count"], expected.len());
}

#[test]
fn unlimited_search_exhausts_both_spellings_in_one_page() {
    let root = project(PAIR);
    for query in [
        QUERY,
        "betaclovertruck",
        "AlphaSnowWidget OR BetaCloverTruck",
    ] {
        let first = search(&root, query, "new", &[]);
        assert_files(&first, &["north.py", "south.py"]);
        let session = first["session"].as_str().unwrap();
        assert_files(&search(&root, query, session, &[]), &[]);
    }
}

#[test]
fn result_limit_keeps_the_scored_hit_first_and_defers_the_other_once() {
    let root = project(PAIR);
    let args = &["--max-results", "1"];
    let first = search(&root, QUERY, "new", args);
    assert_files(&first, &["north.py"]);
    let session = first["session"].as_str().unwrap();
    assert_files(&search(&root, QUERY, session, args), &["south.py"]);
    assert_files(&search(&root, QUERY, session, args), &[]);
}

#[test]
fn either_branch_can_supply_a_full_name_but_fragments_and_longer_names_cannot() {
    let root = project(&[
        ("north.py", "def north():\n    return AlphaSnowWidget()\n"),
        (
            "south.js",
            "function south() { return BETACLOVERTRUCK(); }\n",
        ),
        (
            "west.rs",
            "fn west() { let café = \"星\"; alphasnowwidget(); }\n",
        ),
        (
            "prefix.py",
            "def prefix():\n    return ÉBETACLOVERTRUCK()\n",
        ),
        (
            "suffix.py",
            "def suffix():\n    return BETACLOVERTRUCKER()\n",
        ),
        ("digit.py", "def digit():\n    return BETACLOVERTRUCK1()\n"),
        (
            "under.py",
            "def under():\n    return BETACLOVERTRUCK_HD()\n",
        ),
        ("partial.py", "def partial():\n    return BETACLOVER()\n"),
        ("other.py", "def other():\n    return BETASNOWWIDGET()\n"),
        (
            "dollar.js",
            "function left() { return $BETACLOVERTRUCK(); }\n",
        ),
        (
            "end.js",
            "function right() { return BETACLOVERTRUCK$foo(); }\n",
        ),
        (
            "mark.py",
            "def marked():\n    return BETACLOVERTRUCK\u{301}x()\n",
        ),
    ]);
    let page = search(&root, "AlphaSnowWidget OR BetaCloverTruck", "new", &[]);
    assert_files(&page, &["north.py", "south.js", "west.rs"]);
}

#[test]
fn ignored_operand_cannot_recover_a_partial_match() {
    let root = project(&[
        PAIR[0],
        PAIR[1],
        (
            "other.py",
            "def other():\n    return the + BETACLOVERTRUCK_HD()\n",
        ),
    ]);
    let page = search(&root, "BetaCloverTruck OR the", "new", &[]);
    assert_files(&page, &["north.py", "south.py"]);
}

#[test]
fn accented_identifiers_match_in_upper_and_lower_case() {
    let root = project(&[
        ("near.py", "def near():\n    return BétaCloverTruck()\n"),
        ("far.js", "function far() { return BÉTACLOVERTRUCK(); }\n"),
        (
            "lower.go",
            "package road\nfunc lower() { bétaclovertruck() }\n",
        ),
    ]);
    let page = search(&root, "BétaCloverTruck", "new", &[]);
    assert_files(&page, &["far.js", "lower.go", "near.py"]);
}

#[test]
fn all_unscored_matches_still_use_the_lexical_fallback() {
    let root = project(&[
        ("high.py", "def high():\n    return BETACLOVERTRUCK()\n"),
        ("low.py", "def low():\n    return betaclovertruck()\n"),
    ]);
    let page = search(&root, QUERY, "new", &[]);
    assert_files(&page, &["high.py", "low.py"]);
}

#[test]
fn php_variables_keep_their_leading_sigil() {
    let root = project(&[
        (
            "mixed.php",
            "<?php function camel($BetaCloverTruck) { return $BetaCloverTruck; }\n",
        ),
        (
            "upper.php",
            "<?php function other($BETACLOVERTRUCK) { return $BETACLOVERTRUCK; }\n",
        ),
    ]);
    assert_files(
        &search(&root, QUERY, "new", &[]),
        &["mixed.php", "upper.php"],
    );
}

#[test]
fn mixed_phrase_and_word_share_the_same_ranking_and_coverage_evidence() {
    let root = project(&[
        ("one.py", "def first(): return 'copper' + 'pea'\n"),
        ("two.py", "def second(): return 'beta theta' + 'queen'\n"),
        ("three.py", "def third(): return 'beta theta' + 'copper'\n"),
    ]);
    for query in [r#"copper OR "beta theta""#, r#""beta theta" OR copper"#] {
        let all = search(&root, query, "new", &[]);
        assert_files(&all, &["one.py", "three.py", "two.py"]);
        for (index, hit) in all["results"].as_array().unwrap().iter().enumerate() {
            let terms = if index == 0 { 2 } else { 1 };
            for key in [
                "block_unique_terms",
                "block_total_matches",
                "file_unique_terms",
                "file_total_matches",
            ] {
                assert_eq!(hit[key], terms, "{all}");
            }
        }
        let first = search(&root, query, "new", &["--max-results", "1"]);
        assert_files(&first, &["three.py"]);
    }
    let both = search(&root, r#"copper AND "beta theta""#, "new", &[]);
    assert_files(&both, &["three.py"]);
    assert_eq!(both["results"][0]["block_unique_terms"], 2);
    let excluded = search(&root, r#"copper AND -"beta theta""#, "new", &[]);
    assert_files(&excluded, &["one.py"]);
    assert_eq!(excluded["results"][0]["block_unique_terms"], 1);
}

#[test]
fn a_stem_cannot_claim_a_quoted_keyword_or_inflate_coverage() {
    let root = project(&[
        ("first.py", "def first(): return 'copper empty'\n"),
        ("second.py", "def second(): return 'copper empti'\n"),
    ]);
    let all = search(&root, r#"copper OR "empti""#, "new", &[]);
    assert_files(&all, &["first.py", "second.py"]);
    let hits = all["results"].as_array().unwrap();
    assert_eq!(
        hits[0]["matched_keywords"],
        serde_json::json!(["copper", "empti"])
    );
    assert_eq!(hits[1]["matched_keywords"], serde_json::json!(["copper"]));
    for key in [
        "block_unique_terms",
        "block_total_matches",
        "file_unique_terms",
        "file_total_matches",
    ] {
        assert_eq!(hits[0][key], 2, "{all}");
        assert_eq!(hits[1][key], 1, "{all}");
    }
}
