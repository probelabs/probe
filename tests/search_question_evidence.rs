//! Test question interpretation and supporting evidence through the shipped CLI.
use std::{fs, process::Command};

fn outline(files: &[(&str, &str)], query: &str, flags: &[&str]) -> String {
    let root = tempfile::tempdir().unwrap();
    for (name, code) in files {
        fs::write(root.path().join(name), code).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root.path())
        .env("HOME", root.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args([
            "search",
            query,
            ".",
            "--max-tokens",
            "2000",
            "--session",
            "new",
            "--allow-tests",
            "--format",
            "outline",
        ])
        .args(flags)
        .output()
        .unwrap();
    assert!(output.status.success(), "{query} {:?}", output.stderr);
    String::from_utf8(output.stdout).unwrap()
}

const QUESTION: &str = "When does formatRegionConfig use readRegionHeader?";
const MAIN: &str = "function formatRegionConfig(value, reader) {\n  if (!value) return null;\n  return reader.readRegionHeader(value);\n}\n";

#[test]
fn overlapping_words_alone_do_not_establish_a_second_operation() {
    let page = outline(
        &[
            ("engine.js", MAIN),
            (
                "other.js",
                "function readConfig(value) {\n  return value.read_header().format_region();\n}\n",
            ),
        ],
        QUESTION,
        &[],
    );
    assert!(
        page.contains("if (!value)") && page.contains("return reader."),
        "{page}"
    );
    assert!(!page.contains("other.js"), "{page}");
}

#[test]
fn cross_file_callee_survives_a_tight_result_limit() {
    let page = outline(&[
        ("engine.js", "import { readRegionHeader } from './headers.js';\nfunction formatRegionConfig(value) {\n  if (!value) return null;\n  return readRegionHeader(value);\n}\n"),
        ("headers.js", "export function readRegionHeader(value) {\n  return value.region;\n}\n"),
    ], QUESTION, &["--max-results","2"]);
    assert!(
        page.contains("return readRegionHeader") && page.contains("return value.region"),
        "{page}"
    );
}

#[test]
fn short_question_subjects_keep_their_spelling_and_body() {
    for name in ["await_", "do_it", "anyOf", "before_and_after"] {
        let code = format!("def {name}(v):\n    if v:\n        return v + 23\n    return None\n");
        let page = outline(
            &[
                ("ops.py", &code),
                ("elsewhere.py", "def work():\n    return 0\n"),
            ],
            &format!("How does {name} work?"),
            &[],
        );
        assert!(
            page.contains(&format!("def {name}(")) && page.contains("return v + 23"),
            "{page}"
        );
    }
}

#[test]
fn a_later_argument_does_not_replace_the_requested_function() {
    let page = outline(&[
       ("ops.py", "def scheduleTask(v):\n    if v.ready:\n        return await_(v)\n    return None\n"),
       ("library.py", "def await_(v):\n    return v.result()\n"),
    ], "When does scheduleTask use await_?", &["--max-results","1"]);
    assert!(page.contains("if v.ready:"), "{page}");
}

#[test]
fn a_condition_must_survive_compaction_even_for_a_filtered_name() {
    let mut code = String::from("def __new__(cls, value):\n");
    for i in 0..120 {
        if i == 60 {
            code.push_str("    if value is None:\n        raise TypeError('missing payload')\n");
        } else {
            code.push_str(&format!("    if value == {i}:\n        return {i}\n"));
        }
    }
    code.push_str("    return value\n");
    let page = outline(
        &[("main.py", &code)],
        "Why does __new__ raise TypeError?",
        &[],
    );
    assert!(page.contains("raise TypeError("), "{page}");
}

#[test]
fn owner_names_still_disambiguate_filtered_names() {
    let code = "class Alpha:\n    def __new__(cls, data):\n        return data\n\nclass Widget:\n    def __new__(cls, data):\n        if not data:\n            raise TypeError('missing payload')\n        return deserializePayload(data)\n\ndef deserializePayload(token):\n    return str(token)\n";
    let page = outline(
        &[("thing.py", code)],
        "How does __new__ handle missing payload in Widget?",
        &["--max-results", "1"],
    );
    assert!(page.contains("raise TypeError("), "{page}");
}

#[test]
fn a_second_filtered_name_disambiguates_the_caller() {
    let code = "class Alpha:\n    def anyOf(self, x):\n        return x + 1\n\nclass Beta:\n    def anyOf(self, x):\n        return self.is_float(x)\n\n    def is_float(self, x):\n        return isinstance(x, float)\n";
    let page = outline(
        &[("types.py", code)],
        "When does anyOf call is_float?",
        &["--max-results", "1"],
    );
    assert!(page.contains("return self.is_float(x)"), "{page}");
}

#[test]
fn a_helper_alone_is_not_evidence_for_a_missing_caller() {
    let helper = ("helper.py", "def is_float(x):\n    return x + 23\n");
    let q = "When does anyOf use is_float?";
    let absent = outline(&[helper], q, &[]);
    assert!(!absent.contains("return x + 23"), "{absent}");
    let present = outline(
        &[
            helper,
            (
                "main.py",
                "from helper import is_float\n\ndef anyOf(x):\n    return is_float(x)\n",
            ),
        ],
        q,
        &[],
    );
    assert!(
        present.contains("return is_float(x)") && present.contains("return x + 23"),
        "{present}"
    );
}

#[test]
fn inline_code_keeps_the_enclosing_class_in_the_question() {
    let code = "class Alpha:\n    def __new__(cls, data):\n        return data\n\nclass Widget:\n    def __new__(cls, data):\n        if not data:\n            raise TypeError('missing payload')\n        return deserializePayload(data)\n";
    let page = outline(
        &[("example.py", code)],
        "How does `__new__` handle missing payload in Widget?",
        &["--max-results", "1"],
    );
    assert!(page.contains("raise TypeError("), "{page}");
}

#[test]
fn spelling_recovery_does_not_require_one_specific_verb() {
    let files = [(
        "jobs.go",
        "package jobs\nfunc TryGo(x int) int {\n    return x + 17\n}\n",
    )];
    for question in [
        "How does TryGo behave?",
        "How would TryGo handle empty input?",
        "What is TryGo?",
    ] {
        let page = outline(&files, question, &[]);
        assert!(page.contains("return x + 17"), "{question} {page}");
    }
}

#[test]
fn dotted_questions_require_a_member_access_to_focus_the_result() {
    for (file, code) in [
        (
            "gate.py",
            "def allowed(config):\n    if config.enabled:\n        return True\n    return False\n",
        ),
        (
            "gate.js",
            "function allowed(config) {\n    return config.enabled;\n}\n",
        ),
        (
            "gate.rs",
            "fn allowed(config: Config) -> bool {\n    config.enabled\n}\n",
        ),
        (
            "gate.go",
            "package gate\nfunc allowed(config Config) bool {\n    return config.enabled\n}\n",
        ),
    ] {
        let page = outline(
            &[(file, code)],
            "How does config.enabled affect access?",
            &["--max-results", "1"],
        );
        let body = page
            .split_once("Implementation")
            .unwrap_or_else(|| panic!("{page}"))
            .1;
        assert!(body.contains("config.enabled"), "{file} {page}");
    }
}

#[test]
fn mention_in_a_decoy_does_not_displace_the_actual_access() {
    for decoy in [
        "# config.enabled is obsolete",
        "print('config.enabled')",
        "other.config.enabled",
        "myconfig.enabled",
    ] {
        let distractor = format!("def is_config_enabled(config):\n    {decoy}\n    if config.allow_features:\n        return config.ready\n    return False\n");
        let page = outline(&[
            ("gate.py","def allowed(config):\n    if config.enabled:\n        return True\n    return False\n"),
            ("options.py",&distractor)
        ], "How does config.enabled affect access?", &[]);
        assert!(page.contains("if config.enabled:"), "{page}");
    }
}

#[test]
fn repeated_member_sites_retain_lexical_coverage() {
    let page = outline(&[("gate.py", "def allowed(config):\n    return config.enabled\n\ndef forbidden(config):\n    return not config.enabled\n")], "How does config.enabled affect access?", &[]);
    assert!(
        page.contains("return config.enabled") && page.contains("return not config.enabled"),
        "{page}"
    );
    assert!(!page.contains("Implementation"), "{page}");
}

#[test]
fn two_backends_with_the_same_access_keep_both_implementations() {
    let page = outline(
        &[
            (
                "local.py",
                "def allowed(config):\n    return config.enabled and local_access()\n",
            ),
            (
                "remote.py",
                "def allowed(config):\n    return config.enabled and remote_access()\n",
            ),
        ],
        "How does config.enabled affect access?",
        &[],
    );
    assert!(
        page.contains("local_access()") && page.contains("remote_access()"),
        "{page}"
    );
    assert!(!page.contains("Implementation"), "{page}");
}

#[test]
fn only_the_plain_question_routes_to_member_evidence() {
    let code =
        "def allowed(config):\n    if config.enabled:\n        return True\n    return False\n";
    let page = outline(
        &[("gate.py", code)],
        "How does allowed check config.enabled?",
        &["--max-results", "1"],
    );
    assert!(
        page.contains("Implementation") && page.contains("if config.enabled:"),
        "{page}"
    );
    for (q, flags) in [
        ("How does config.enabled affect access?", &["--exact"][..]),
        ("How does config.enabled affect access? file:gate.py", &[]),
        ("Where is config.enabled used?", &[]),
    ] {
        let page = outline(&[("gate.py", code)], q, flags);
        assert!(!page.contains("Implementation"), "{page}");
    }
}

#[test]
fn a_long_introduction_and_follow_up_do_not_hide_the_question() {
    let files = [
        ("users.py", "def enforceQuota(member, limit):\n    if member.count >= limit:\n        return False\n    return True\n"),
        ("guide.py", "def review_project_behavior(implementation):\n    return implementation.get_details()\n\ndef include_current_source(code):\n    return code.strip()\n"),
    ];
    for intro in [
        "I am reviewing the current implementation before changing the behavior of our project.",
        "I am reviewing the current implementation before changing the behavior of version 3.2 of our project.",
        "I am reviewing the current implementation before changing the behavior of our project.\n",
    ] {
        let query = format!("{intro} How does enforceQuota treat a member at capacity? Please include enough source detail so another engineer can check your explanation.");
        let page = outline(&files, &query, &["--max-results", "1"]);
        assert!(page.contains("member.count >= limit"), "{page}");
        assert!(!page.contains("review_project_behavior"), "{page}");
    }
}
