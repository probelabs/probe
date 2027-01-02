//! If documentation wins on word frequency, a unique method calling the
//! other requested method on the current receiver can still focus the page.
use std::{fs, process::Command};

const PACKET: &str = r#"import typing as annotations

class Packet:
    def neighbours(self):
        """Map chunks, map chunks, map chunks."""
        return 91

    def chunks(self):
        return [self.header, self.payload]

    def preview(self):
        return self.header

    @annotations.overload
    def to_map(self, brief: annotations.Literal[True]) -> str: ...
    @annotations.overload
    def to_map(self, brief: annotations.Literal[False]) -> list: ...
    def to_map(self, brief=False):
        if brief:
            return self.preview()
        return self.chunks()
"#;

fn search(file: &str, code: &str, query: &str, flags: &[&str], route: &str) -> String {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join(file), code).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root.path())
        .env("HOME", root.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .env("PROBE_TRACE_RETRIEVAL", "1")
        .args([
            "search",
            query,
            ".",
            "--format",
            "outline",
            "--session",
            "pair",
        ])
        .args(flags)
        .output()
        .unwrap();
    let log = String::from_utf8(output.stderr).unwrap();
    let page = String::from_utf8(output.stdout).unwrap();
    assert!(output.status.success(), "{log}");
    assert!(
        log.contains(&format!(r#"["route",["{route}","#)),
        "{log}\n{page}"
    );
    page
}

#[test]
fn direct_pair_recovers_implementation_and_sibling_calls() {
    for query in ["to_map chunks", "chunks to_map"] {
        let page = search("packet.py", PACKET, query, &[], "definitions");
        let primary = page.split("Supporting context").next().unwrap();
        assert!(primary.contains("return self.chunks()"), "{page}");
        assert!(
            page.contains("return [self.header, self.payload]"),
            "{page}"
        );
        assert!(page.contains("return self.header"), "{page}");
    }
}

#[test]
fn go_receiver_methods_are_ranked_before_keyword_mentions() {
    let source = r#"package packet
type Packet struct{}

// ToMap Chunks.
func (p Packet) neighbours(chunks int) int { return 91 }

func (p Packet) Chunks() int { return 17 }

func (p Packet) ToMap() int { return p.Chunks() }
"#;
    let page = search("packet.go", source, "ToMap Chunks", &[], "definitions");
    assert!(
        page.contains("return p.Chunks()") && page.contains("return 17"),
        "{page}"
    );
}

#[test]
fn unverified_pair_keeps_lexical_fallback() {
    for source in [
        PACKET.replace("return self.chunks()", "return other.chunks()"),
        PACKET.replace("return self.chunks()", "return lambda: self.chunks()"),
        PACKET.replace("import typing", "import unrelated"),
        PACKET.replace("class Packet:", "class Packet:\n    annotations = replaced"),
        PACKET.replace(
            "class Packet:",
            "class Packet:\n    import local as annotations",
        ),
        PACKET.replace("class Packet:", "def annotations(): pass\nclass Packet:"),
        PACKET.replace(
            "class Packet:",
            "class Packet:\n    def annotations(self): pass",
        ),
        format!("{PACKET}\n    def chunks(self):\n        return 32\n"),
        format!("{PACKET}\n{}", PACKET.replace("Packet", "Other")),
    ] {
        search("packet.py", &source, "to_map chunks", &[], "lexical");
    }
}

#[test]
fn single_result_limit_does_not_override_keyword_search() {
    search(
        "packet.py",
        PACKET,
        "to_map chunks",
        &["--max-results", "1"],
        "lexical",
    );
}

#[test]
fn local_typing_symbols_do_not_shadow_the_module_alias() {
    let source = PACKET.replace("class Packet:", "class Packet:\n    from typing import Any");
    let page = search("packet.py", &source, "to_map chunks", &[], "definitions");
    assert!(
        page.contains("class Packet:") && page.contains("self.chunks()"),
        "{page}"
    );
}

const PLANNER: &str = r#"package planner
type PlanOptions struct { SoftCeiling int }
type BatchPlanner struct { options PlanOptions }
func NewBatchPlanner(options PlanOptions) *BatchPlanner {
    return &BatchPlanner{options: options}
}

func (p *BatchPlanner) admits(size int) bool {
    return size <= p.options.SoftCeiling
}

func (p *BatchPlanner) reserve(size int) bool {
    return p.admits(size)
}

func (p *BatchPlanner) schedule(size int) bool {
    return p.reserve(size)
}
"#;

#[test]
fn type_and_field_surface_the_decision_and_local_caller_within_the_count() {
    let src = PLANNER;
    for query in ["BatchPlanner SoftCeiling", "SoftCeiling BatchPlanner"] {
        let page = search(
            "planner.go",
            src,
            query,
            &["--max-results", "4", "--max-tokens", "2000"],
            "definitions",
        );
        assert!(
            page.contains("return size <= p.options.SoftCeiling"),
            "{page}"
        );
        assert!(page.contains("return p.admits(size)"), "{page}");
        assert!(page.contains("return p.reserve(size)"), "{page}");
    }
}

#[test]
fn member_promotion_respects_the_entire_visible_budget() {
    // The primary and field use fit in isolation. The full three-result
    // page cannot also keep the options declaration after that promotion.
    let page = search(
        "planner.go",
        PLANNER,
        "BatchPlanner SoftCeiling",
        &["--max-results", "3", "--max-bytes", "210"],
        "definitions",
    );
    assert!(page.contains("func NewBatchPlanner"), "{page}");
    assert!(page.contains("type PlanOptions struct"), "{page}");
    assert!(
        !page.contains("return size <= p.options.SoftCeiling"),
        "{page}"
    );
}

#[test]
fn invisible_support_does_not_block_a_member_caller() {
    // A long, referenced parameter type is ranked after the visible
    // declarations. The caller fits with those declarations, not the tail.
    let mut src = PLANNER.replace(
        "options PlanOptions)",
        "options PlanOptions, aux OtherStruct)",
    );
    src.push_str("type OtherStruct struct { ");
    for i in 0..12 {
        src.push_str(&format!("Field{i} int; "));
    }
    src.push_str("}\n");
    for limit in [["--max-bytes", "400"], ["--max-tokens", "130"]] {
        for cap in ["4", "5", ""] {
            let mut flags = limit.to_vec();
            if !cap.is_empty() {
                flags.extend(["--max-results", cap]);
            }
            let page = search(
                "planner.go",
                &src,
                "BatchPlanner SoftCeiling",
                &flags,
                "definitions",
            );
            assert!(
                page.contains("return size <= p.options.SoftCeiling"),
                "{page}"
            );
            assert!(page.contains("return p.admits(size)"), "{page}");
            if cap.is_empty() {
                assert!(page.contains("type PlanOptions struct"), "{page}");
                assert!(page.contains("type BatchPlanner struct"), "{page}");
            }
        }
    }
}

#[test]
fn displaced_declarations_stay_available_on_the_next_page() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("planner.go"), PLANNER).unwrap();
    let page = || {
        let out = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(root.path())
            .env("HOME", root.path())
            .env("XDG_CACHE_HOME", root.path())
            .env_remove("PROBE_SESSION_ID")
            .env_remove("PROBE_DEBUG")
            .env_remove("DEBUG")
            .args([
                "search",
                "BatchPlanner SoftCeiling",
                ".",
                "--session",
                "page",
                "--format",
                "outline",
                "--max-results",
                "2",
                "--max-tokens",
                "3700",
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let first = page();
    assert!(
        first.contains("Found 2 search results")
            && first.contains("return size <= p.options.SoftCeiling"),
        "{first}"
    );
    assert!(!first.contains("type PlanOptions struct"), "{first}");
    let next = page();
    assert!(
        next.contains("type PlanOptions struct")
            && !next.contains("return size <= p.options.SoftCeiling"),
        "{next}"
    );
}
