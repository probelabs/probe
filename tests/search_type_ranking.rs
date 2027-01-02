//! Exact type nominations are first-page evidence, not runtime resolution.
use std::{fs, process::Command};
use tempfile::TempDir;

fn fixture(files: &[(&str, &str)]) -> TempDir {
    let tmp = tempfile::tempdir().unwrap();
    for (file, text) in files {
        fs::write(tmp.path().join(file), text).unwrap();
    }
    tmp
}

fn page(dir: &TempDir, name: &str, flags: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("USERPROFILE", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("DEBUG")
        .env_remove("PROBE_DEBUG")
        .args(["search", name, ".", "--session", "type-lookup"])
        .args(flags)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

const SOURCE: &str = r#"pub struct Meter<T> {
    value: T,
}
impl<T> Meter<T> {
    pub fn inspect(&self) -> &T {
        &self.value
    }
    #[deprecated]
    pub fn retired(&self) {
        obsolete();
    }
    fn private(&self) { hidden(); }
}
impl<T> Other<Meter<T>> {
    pub fn foreign(&self) { wrong(); }
}
#[cfg(test)]
impl<T> Meter<T> {
    pub fn gated(&self) { test_only(); }
}
"#;

#[test]
fn attach_only_methods_of_the_declared_type_and_keep_lexical_alternatives() {
    let tmp = fixture(&[
        ("owner.rs", SOURCE),
        (
            "factory.rs",
            "fn make_meter() -> Meter<bool> { Meter { value: true } }",
        ),
    ]);
    let text = page(&tmp, "Meter", &["--max-tokens", "2000"]);
    let (prefix, _) = text.split_once("Other matches").expect(&text);
    assert!(
        prefix.contains("pub struct Meter<T>") && prefix.contains("pub fn inspect"),
        "{text}"
    );
    for wrong in ["obsolete()", "hidden()", "wrong()", "test_only()"] {
        assert!(!prefix.contains(wrong), "{text}");
    }
    assert_eq!(text.matches("&self.value").count(), 1, "{text}");
    assert!(text.contains("make_meter()"), "{text}");
}

#[test]
fn a_small_page_leaves_the_lexical_matches_reachable() {
    let tmp = fixture(&[
        ("owner.rs", SOURCE),
        (
            "factory.rs",
            "fn make_meter() -> Meter<bool> { Meter { value: true } }",
        ),
    ]);
    let flags = ["--max-results", "1"];
    let first = page(&tmp, "Meter", &flags);
    assert!(
        first.contains("pub struct Meter<T>") && !first.contains("fn inspect"),
        "{first}"
    );
    // An unrelated impl can rank ahead of the factory on later pages.
    let mut found = false;
    for _ in 0..3 {
        let next = page(&tmp, "Meter", &flags);
        assert!(!next.contains("pub struct Meter<T>"), "{next}");
        if next.contains("make_meter()") {
            found = true;
            break;
        }
    }
    assert!(found, "factory unreachable after the type declaration");
}

#[test]
fn a_type_beats_a_different_case_callable_but_an_exact_name_still_wins() {
    let tmp = fixture(&[
        ("main.py", "def ticket():\n    return False\n"),
        ("model.py", "class Ticket:\n    flag = True\n"),
    ]);
    let result = page(&tmp, "Ticket", &["--max-results", "1"]);
    assert!(
        result.contains("class Ticket") && !result.contains("def ticket"),
        "{result}"
    );
    let exact = page(&tmp, "ticket", &["--max-results", "1"]);
    assert!(exact.contains("def ticket"), "{exact}");
}

#[test]
fn no_claim_for_ambiguous_or_nested_classes_and_explicit_modes() {
    for files in [
        vec![
            ("a.py", "class SampleType:\n    pass\n"),
            ("b.py", "class SampleType:\n    pass\n"),
        ],
        vec![(
            "a.py",
            "def create():\n    class SampleType:\n        pass\n    return SampleType\n",
        )],
    ] {
        let result = page(&fixture(&files), "SampleType", &[]);
        assert!(!result.contains("\nImplementation\n"), "{result}");
    }
    for mode in [
        vec!["--exact"],
        vec!["--max-bytes", "300"],
        vec!["--max-tokens", "1"],
    ] {
        let result = page(&fixture(&[("owner.rs", SOURCE)]), "Meter", &mode);
        assert!(!result.contains("\nImplementation\n"), "{result}");
    }
}

#[test]
fn recognizes_language_declarations_without_matching_comments() {
    for (file, decl) in [
        ("owner.go", "package m\ntype AmountDue struct { value int }"),
        ("owner.ts", "export interface AmountDue { value: number }"),
        (
            "owner.js",
            "export class AmountDue { value() { return 42; } }",
        ),
        ("owner.py", "class AmountDue:\n    pass\n"),
    ] {
        let tmp = fixture(&[
            (file, decl),
            ("mention.py", "# class AmountDue:\n#     pass\n"),
        ]);
        let result = page(&tmp, "AmountDue", &["--max-results", "1"]);
        assert!(
            result.contains("\nImplementation\n") && result.contains(file),
            "{result}"
        );
    }
}

#[test]
fn remote_component_matches_are_pageable_and_exact_uses_stay_together() {
    let root = fixture(&[
        ("definition.py", "class ArchiveReader:\n    pass\n"),
        (
            "factory.py",
            "from definition import ArchiveReader\ndef build():\n    return ArchiveReader()\n",
        ),
        (
            "other.py",
            "def archive(reader):\n    return reader.save()\n",
        ),
    ]);
    let flags = ["--max-tokens", "5000"];
    let first = page(&root, "ArchiveReader", &flags);
    assert!(
        first.contains("class ArchiveReader") && first.contains("return ArchiveReader()"),
        "{first}"
    );
    assert!(
        !first.contains("return reader.save()") && first.contains("--session <ID>"),
        "{first}"
    );
    let second = page(&root, "ArchiveReader", &flags);
    assert!(second.contains("return reader.save()"), "{second}");
}

#[test]
fn short_property_candidates_keep_their_owners_and_leave_references_pageable() {
    for (name, source, refs) in [
        ("main.py", "class Local:\n    @property\n    def payload(self):\n        return self.local\nclass Remote:\n    @property\n    def payload(self):\n        return self.remote\n", "def inspect(x):\n    return x.payload\n"),
        ("main.js", "class Local {\n    get payload() { return this.local }\n}\nclass Remote {\n    get payload() { return this.remote }\n}\n", "function inspect(x) { return x.payload }\n"),
    ] {
        let root = fixture(&[(name, source), (&format!("uses-{name}"), refs)]);
        let flags = ["--max-tokens", "5000"];
        let first = page(&root, "payload", &flags);
        assert!(first.contains("In Local") && first.contains("In Remote")
            && first.contains(".local") && first.contains(".remote"), "{first}");
        assert!(!first.contains("x.payload") && first.contains("--session <ID>"), "{first}");
        let second = page(&root, "payload", &flags);
        assert!(second.contains("x.payload"), "{second}");
    }
}

#[test]
fn mixed_methods_and_getters_leave_the_ordinary_search_intact() {
    let root = fixture(&[
        ("main.py", "class Local:\n    @property\n    def payload(self):\n        return self.local\nclass Remote:\n    def payload(self):\n        return self.remote\n"),
        ("refs.py", "def inspect(x):\n    return x.payload\n"),
    ]);
    let first = page(&root, "payload", &["--max-tokens", "5000"]);
    assert!(
        first.contains("x.payload") && !first.contains("Candidate (owner unverified)"),
        "{first}"
    );
}

#[test]
fn a_shadowed_getter_is_not_promoted_ahead_of_the_overriding_binding() {
    let root = fixture(&[("main.py", "class Local:\n    @property\n    def payload(self):\n        return self.local\n    payload = 42\nclass Remote:\n    @property\n    def payload(self):\n        return self.remote\n")]);
    let first = page(&root, "payload", &["--max-tokens", "5000"]);
    assert!(
        first.contains("payload = 42") && !first.contains("Candidate (owner unverified)"),
        "{first}"
    );
}

#[test]
fn scoped_type_lookup_keeps_the_exact_reference() {
    let root = fixture(&[
        (
            "definition.py",
            "@dataclass\nclass ArchiveReader:\n    pass\n",
        ),
        (
            "factory.py",
            "from definition import ArchiveReader\ndef build():\n    return ArchiveReader()\n",
        ),
        (
            "other.py",
            "def archive(reader):\n    return reader.save()\n",
        ),
    ]);
    let first = page(&root, "ArchiveReader ext:py", &["--max-tokens", "5000"]);
    assert!(
        first.contains("class ArchiveReader") && first.contains("return ArchiveReader()"),
        "{first}"
    );
}

#[test]
fn an_unwritable_session_does_not_recommend_an_unreachable_page() {
    let root = fixture(&[
        (".cache", "blocks session storage"),
        ("definition.py", "class ArchiveReader:\n    pass\n"),
        (
            "other.py",
            "def archive(reader):\n    return reader.save()\n",
        ),
    ]);
    let first = page(&root, "ArchiveReader", &["--max-tokens", "5000"]);
    assert!(!first.contains("--session <ID>"), "{first}");
    assert!(
        first.contains("Could not save this page") || first.contains("return reader.save()"),
        "{first}"
    );
}

#[test]
fn an_exact_type_keeps_its_small_body_before_incidental_name_matches() {
    let fields = (0..22)
        .map(|n| format!("    slot_{n} = {n}\n"))
        .collect::<String>();
    let source = format!(
        "class BatchWindow:\n{fields}    def ready(self, n):\n        return n > self.slot_7\n"
    );
    let dir = fixture(&[
        ("window.py", &source),
        ("calls.py", "def make():\n    return BatchWindow()\n"),
    ]);
    let first = page(
        &dir,
        "BatchWindow",
        &["--max-results", "1", "--max-tokens", "5000"],
    );
    assert!(
        first.contains("class BatchWindow:") && first.contains("return n > self.slot_7"),
        "{first}"
    );
    let next = page(
        &dir,
        "BatchWindow",
        &["--max-results", "1", "--max-tokens", "5000"],
    );
    assert!(next.contains("return BatchWindow()"), "{next}");
}

#[test]
fn exact_type_upgrade_obeys_source_and_token_limits() {
    let fields = (0..22)
        .map(|n| format!("    field{n}: number;\n"))
        .collect::<String>();
    let source = format!("export interface FrameLayout {{\n{fields}    lastField: boolean;\n}}\n");
    let lookup = |code: &str, cap: &str| {
        page(
            &fixture(&[("layout.ts", code)]),
            "FrameLayout",
            &["--max-results", "1", "--max-tokens", cap],
        )
    };
    let fitted = lookup(&source, "5000");
    assert!(fitted.contains("lastField: boolean;"), "{fitted}");
    let small = lookup(&source, "256");
    assert!(
        small.contains("interface FrameLayout") && !small.contains("lastField"),
        "{small}"
    );
    let too_many = (0..205)
        .map(|n| format!("    field{n}: number;\n"))
        .collect::<String>();
    let large = lookup(&source.replace(&fields, &too_many), "20000");
    assert!(
        large.contains("interface FrameLayout") && !large.contains("lastField"),
        "{large}"
    );
    let wide = lookup(
        &source.replace("field1:", &format!("{}field1:", "z".repeat(8600))),
        "20000",
    );
    assert!(
        wide.contains("interface FrameLayout") && !wide.contains("lastField"),
        "{wide}"
    );
}

#[test]
fn fitting_a_long_struct_keeps_existing_impl_methods() {
    let fields = (0..100)
        .map(|n| format!("    slot_{n}: usize,\n"))
        .collect::<String>();
    let src = format!("pub struct FrameCache {{\n{fields}}}\nimpl FrameCache {{\n    pub fn capacity(&self) -> usize {{\n        self.slot_42\n    }}\n}}\n");
    let out = page(
        &fixture(&[("cache.rs", &src)]),
        "FrameCache",
        &["--max-results", "2", "--max-tokens", "5000"],
    );
    assert!(
        out.contains("struct FrameCache") && out.contains("self.slot_42"),
        "{out}"
    );
}

#[test]
fn expanding_a_type_respects_nested_test_exclusions() {
    let fields = (0..22)
        .map(|n| format!("    slot_{n} = {n}\n"))
        .collect::<String>();
    let src = format!("class PacketReader:\n{fields}    def test_payload(self):\n        assert self.slot_5 == 5\n");
    let lookup = |flags: &[&str]| page(&fixture(&[("stream.py", &src)]), "PacketReader", flags);
    let normal = lookup(&["--max-results", "1", "--max-tokens", "5000"]);
    assert!(
        normal.contains("class PacketReader") && !normal.contains("assert self.slot_5"),
        "{normal}"
    );
    let tests = lookup(&[
        "--max-results",
        "1",
        "--max-tokens",
        "5000",
        "--allow-tests",
    ]);
    assert!(tests.contains("assert self.slot_5"), "{tests}");
}

#[test]
fn exact_type_header_can_enter_a_shortlist_full_of_lexical_uses() {
    let dir = fixture(&[(
        "zz_types.go",
        "package state\ntype Message struct { Ready bool }\n",
    )]);
    for i in 0..52 {
        fs::write(dir.path().join(format!("file_{i:02}.go")),format!("package state\n// type Message struct would be a false positive\nvar flag{i} Message\n")).unwrap();
    }
    let out = page(
        &dir,
        "Message",
        &["--max-results", "1", "--max-tokens", "5000"],
    );
    assert!(out.contains("type Message struct { Ready bool }"), "{out}");
}

#[test]
fn a_local_helper_can_import_an_unrelated_type_of_the_same_name() {
    let dir=fixture(&[
        ("helpers.py","def run():\n    def Profile(name):\n        from .model import Profile\n        return Profile(name)\n    return Profile('dev')\n"),
        ("model.py","class Profile:\n    mode = 3\n"),
    ]);
    let out = page(&dir, "Profile", &["--max-tokens", "5000"]);
    assert!(
        out.contains("def Profile(name)")
            && out.contains("mode = 3")
            && out.contains("Candidate (owner unverified)"),
        "{out}"
    );
}

#[test]
fn a_method_with_a_same_named_parameter_type_can_show_both() {
    let dir=fixture(&[
        ("api.go","package printer\ntype Sink struct{}\nfunc (s Sink) Record(r data.Record) int {\n    return r.Index\n}\n"),
        ("data.go","package data\ntype Record struct { Index int }\n"),
    ]);
    let out = page(&dir, "Record", &["--max-tokens", "5000"]);
    assert!(
        out.contains("return r.Index")
            && out.contains("type Record struct")
            && out.contains("Candidate (owner unverified)"),
        "{out}"
    );
}

#[test]
fn incidental_text_or_recursion_cannot_promote_a_same_named_type() {
    for body in [
        "# Profile\n        return name",
        "return 'Profile'",
        "return Profile(name[1:])",
    ] {
        let code = format!(
            "def run():\n    def Profile(name):\n        {body}\n    return Profile('dev')\n"
        );
        let dir = fixture(&[
            ("helpers.py", &code),
            ("model.py", "class Profile:\n    mode = 3\n"),
        ]);
        let out = page(&dir, "Profile", &["--max-tokens", "5000"]);
        assert!(
            out.contains("def Profile(name)") && !out.contains("Candidate (owner unverified)"),
            "{out}"
        );
    }
}

#[test]
fn stateless_type_lookup_retains_real_uses_and_discloses_deferred_matches() {
    let dir = fixture(&[
        ("model.py", "class ArchiveReader:\n    pass\n"),
        (
            "client.py",
            "def construct():\n    return ArchiveReader()\n",
        ),
        (
            "other.py",
            "def archive(reader):\n    return reader.save()\n",
        ),
    ]);
    for opts in [vec![], vec!["--max-tokens", "5000"]] {
        let out = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .env("USERPROFILE", dir.path())
            .env_remove("PROBE_SESSION_ID")
            .env("NO_COLOR", "1")
            .args(["search", "ArchiveReader", "."])
            .args(opts)
            .output()
            .unwrap();
        assert!(out.status.success());
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(
            text.contains("return ArchiveReader()")
                && !text.contains("reader.save()")
                && text.contains("deferred")
                && (text.contains("--session") || text.contains("--max-results")),
            "{text}"
        );
    }
}

#[test]
fn a_module_component_or_import_alias_does_not_connect_a_local_type() {
    for import in [
        "from elsewhere import Other as Profile",
        "from Profile import Other",
    ] {
        let src = format!("def open_file():\n    def Profile(name):\n        {import}\n        return name\n    return Profile('active')\n");
        let dir = fixture(&[
            ("opened.py", &src),
            ("model.py", "class Profile:\n    mode = 3\n"),
        ]);
        let out = page(&dir, "Profile", &["--max-tokens", "5000"]);
        assert!(
            out.contains("def Profile(name)") && !out.contains("Candidate (owner unverified)"),
            "{out}"
        );
    }
}

#[test]
fn an_expanded_import_must_not_send_a_reader_to_an_empty_page() {
    let dir=fixture(&[
        ("widget.py","class LargeWidget:\n    pass\n"),
        ("caller.py","from widget import LargeWidget as LocalWidget\n\ndef large_widget():\n    return LocalWidget()\n"),
    ]);
    let text = page(&dir, "LargeWidget", &["--max-tokens", "5000"]);
    assert!(
        text.contains("return LocalWidget()")
            && !text.contains("--session <ID>")
            && !text.contains("Files with omitted matches"),
        "{text}"
    );
}

#[test]
fn a_type_header_hint_does_not_override_a_duplicate_outside_the_first_batch() {
    let dir = fixture(&[
        ("a.py", "class PackageReader:\n    pass\n"),
        ("zz.py", "class PackageReader:\n    pass\n"),
    ]);
    for i in 0..55 {
        fs::write(
            dir.path().join(format!("item_{i:02}.py")),
            format!("# class PackageReader\nreader{i} = PackageReader\n"),
        )
        .unwrap();
    }
    let out = page(&dir, "PackageReader", &["--max-tokens", "5000"]);
    assert!(!out.contains("\nImplementation\n"), "{out}");
}

fn large_converters() -> TempDir {
    let body: String = (0..900)
        .map(|i| format!("    const unrelated{i} = constant({i});\n"))
        .collect();
    let make = |name: &str| {
        format!(
        "export function make{name}() {{\n{body}    const value = 1;\n    return new FrameEnvelope(value);\n}}\n"
    )
    };
    fixture(&[
        (
            "frame.ts",
            "export class FrameEnvelope {\n    constructor(public id: number) {}\n}\n",
        ),
        ("alpha.ts", &make("Alpha")),
        ("beta.ts", &make("Beta")),
    ])
}

#[test]
fn price_oversized_type_references_as_outlines_and_remember_delivered_uses() {
    for budget in ["5000", "10000", "20000"] {
        let dir = large_converters();
        let flags = ["--max-tokens", budget];
        let first = page(&dir, "FrameEnvelope", &flags);
        assert!(first.contains("class FrameEnvelope"), "{first}");
        assert_eq!(
            first.matches("new FrameEnvelope(value)").count(),
            2,
            "{first}"
        );
        assert!(
            first.contains("makeAlpha") && first.contains("makeBeta"),
            "{first}"
        );
        assert!(!first.contains("unrelated"), "{first}");
        assert!(!first.contains("Remaining files not shown"), "{first}");
        let second = page(&dir, "FrameEnvelope", &flags);
        assert!(!second.contains("new FrameEnvelope(value)"), "{second}");
    }
}

#[test]
fn explicit_result_limit_keeps_type_references_for_later_pages() {
    let dir = large_converters();
    let first = page(
        &dir,
        "FrameEnvelope",
        &["--max-tokens", "5000", "--max-results", "1"],
    );
    assert!(first.contains("class FrameEnvelope"), "{first}");
    assert!(!first.contains("new FrameEnvelope(value)"), "{first}");
}

const POOL: (&str, &str) = ("pool.js", "export class ClientPool {}\n");

fn pool_page(dir: &TempDir, format: &str, budget: &str) -> String {
    page(
        dir,
        "ClientPool",
        &["--format", format, "--max-tokens", budget],
    )
}

#[test]
fn comments_and_dense_references_cannot_displace_a_fitting_caller() {
    let dense: String = (0..300)
        .map(|i| format!("    const z{i} = new ClientPool();\n"))
        .collect();
    for (budget, noise) in [
        ("20", "// docs reference ClientPool\n".repeat(4)),
        ("2000", format!("export function dummy() {{\n{dense}}}\n")),
    ] {
        for format in ["outline", "outline-xml"] {
            let dir = fixture(&[
                POOL,
                (
                    "caller.js",
                    "export function getPool() {\n    return new ClientPool();\n}\n",
                ),
                ("spam.js", &noise),
            ]);
            let first = pool_page(&dir, format, budget);
            assert!(
                first.contains("class ClientPool")
                    && first.contains("getPool()")
                    && first.contains("return new ClientPool()"),
                "{first}"
            );
        }
    }
}

#[test]
fn a_literal_use_does_not_hide_a_lexical_match_in_the_same_block() {
    let gap: String = (0..80)
        .map(|i| format!("    let zz_{i}=compute({i});\n"))
        .collect();
    let caller = format!(
        "export function caller() {{\n    const client_pool = r();\n{gap}    return new ClientPool();\n}}\n"
    );
    for format in ["outline", "outline-xml"] {
        let dir = fixture(&[POOL, ("caller.js", &caller)]);
        let first = pool_page(&dir, format, "40");
        let next = pool_page(&dir, format, "1200");
        for hit in ["client_pool = r()", "return new ClientPool()"] {
            assert!(first.contains(hit) || next.contains(hit), "{first}\n{next}");
        }
    }
}

#[test]
fn short_callers_are_priced_with_their_expanded_bodies() {
    let body: String = (0..6)
        .map(|i| format!("    let zz_{i}=compute(0,1,2,3,4,5,6,7,8,9);\n"))
        .collect();
    let caller = |i| {
        format!("export function caller{i}() {{\n{body}    const seen = new ClientPool({i});\n    return 42;\n}}\n")
    };
    for format in ["outline", "outline-xml"] {
        let dir = fixture(&[POOL, ("caller0.js", &caller(0)), ("caller1.js", &caller(1))]);
        let first = pool_page(&dir, format, "55");
        assert!(
            first.contains("class ClientPool") && !first.contains("omitted at line"),
            "{first}"
        );
        let next = pool_page(&dir, format, "1200");
        let both = format!("{first}\n{next}");
        for hit in ["new ClientPool(0)", "new ClientPool(1)"] {
            assert_eq!(both.matches(hit).count(), 1, "{both}");
        }
        assert_eq!(both.matches("zz_5=compute").count(), 2, "{both}");
    }
}

#[test]
fn compound_type_suffix_keeps_its_methods_and_direct_uses_with_other_matches_pageable() {
    for (file, decl) in [
        (
            "local.ts",
            "export class LocalBatchLedger {\n    record() { return this.balance + 11; }\n}\n",
        ),
        (
            "local.py",
            "class LocalBatchLedger:\n    def record(self):\n        return self.balance + 11\n",
        ),
    ] {
        let tmp = fixture(&[
            (file, decl),
            (
                "use.py",
                "def open_local():\n    return LocalBatchLedger()\n",
            ),
            ("other.py", "def batch(items):\n    return ledger(items)\n"),
        ]);
        let flags = ["--max-tokens", "5000"];
        let first = page(&tmp, "BatchLedger", &flags);
        for needle in [
            "Candidate (owner unverified)",
            "return self.balance + 11",
            "return LocalBatchLedger()",
        ] {
            let expected = if file.ends_with(".ts") {
                needle.replace("self.", "this.")
            } else {
                needle.to_owned()
            };
            assert!(first.contains(&expected), "{first}");
        }
        assert!(!first.contains("return ledger(items)"), "{first}");
        let next = page(&tmp, "BatchLedger", &flags);
        assert!(next.contains("return ledger(items)"), "{next}");
        assert!(!next.contains("balance + 11"), "{next}");
    }
}

#[test]
fn competing_names_and_truncated_declarations_do_not_justify_suffix_focus() {
    for other in [
        "class RemoteBatchLedger:\n    pass\n".to_string(),
        "class RemoteBatchLEDGER:\n    pass\n".to_string(),
        "class BatchLedger:\n    pass\n".to_string(),
        "def batchLedger():\n    return 7\n".to_string(),
        "class LocalBatchLedger:\n    pass\n".to_string(),
        format!("class OtherBatchLedger:\n{}", "    item = 5\n".repeat(300)),
    ] {
        let tmp = fixture(&[
            (
                "a.py",
                "class LocalBatchLedger:\n    def record(self): return 303\n",
            ),
            ("b.py", &other),
        ]);
        let out = page(&tmp, "BatchLedger", &["--max-tokens", "5000"]);
        assert!(!out.contains("Candidate (owner unverified)"), "{out}");
    }
    let huge = format!("class LocalBatchLedger:\n{}", "    item = 5\n".repeat(300));
    let tmp = fixture(&[("huge.py", &huge)]);
    let out = page(&tmp, "BatchLedger", &["--max-tokens", "5000"]);
    assert!(!out.contains("Candidate (owner unverified)"), "{out}");
}

fn archive_reader_page(files: &[(&str, &str)]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (file, source) in files {
        let path = dir.path().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
    }
    page(&dir, "ArchiveReader", &["--max-tokens", "5000"])
}

#[test]
fn typescript_default_import_keeps_the_aliased_constructor_on_the_first_page() {
    let first = archive_reader_page(&[
        (
            "base/reader.ts",
            "export default class Reader {\n    readArchive() { return 9; }\n}\n",
        ),
        (
            "archive/reader.ts",
            "import Reader from '../base/reader';\nexport default class ArchiveReader extends Reader {\n    read() { return this.readArchive(); }\n}\n",
        ),
        (
            "app/dispatch.ts",
            "import Reader from '../archive/reader';\nexport function openArchive() {\n    return new Reader().read();\n}\n",
        ),
    ]);
    assert!(
        first.contains("class ArchiveReader extends Reader")
            && first.contains("import Reader from '../archive/reader'")
            && first.contains("return new Reader().read()"),
        "{first}"
    );
}

#[test]
fn go_embedded_type_keeps_its_promoted_method_from_another_package_on_the_first_page() {
    let first = archive_reader_page(&[
        ("go.mod", "module example.com/project\n"),
        (
            "archive/reader.go",
            "package archive\nimport \"example.com/project/storage\"\ntype ArchiveReader struct { storage.Reader }\n",
        ),
        (
            "storage/reader.go",
            "package storage\ntype Reader struct { buf []byte }\n",
        ),
        (
            "storage/operations.go",
            "package storage\nfunc (r *Reader) ReadArchive() []byte { return r.buf }\n",
        ),
    ]);
    assert!(
        first.contains("type ArchiveReader struct { storage.Reader }")
            && first.contains("func (r *Reader) ReadArchive()")
            && first.contains("return r.buf"),
        "{first}"
    );
}
