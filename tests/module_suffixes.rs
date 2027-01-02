//! End-to-end coverage for files which share a parser but differ at runtime.
use std::{fs, process::Command};
use tempfile::TempDir;

fn repo(files: &[(&str, &str)]) -> TempDir {
    let root = tempfile::tempdir().unwrap();
    for (name, text) in files {
        fs::write(root.path().join(name), text).unwrap();
    }
    root
}

fn run(root: &TempDir, args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root.path())
        .env("HOME", root.path())
        .env_remove("PROBE_SESSION_ID")
        .env("NO_COLOR", "1")
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

const TS: &str =
    "export class Codec {\n  read() { return 592; }\n}\nfunction unrelated() { return 674; }\n";
const PY: &str =
    "class Codec:\n    def read(self):\n        return 592\ndef unrelated(): return 674\n";
const DECL: &str = "export declare class Codec {\n  read(): Packet;\n}\n";
const STUB: &str = "class Codec:\n    def read(self) -> Packet: ...\n";

#[test]
fn module_syntax_flows_through_the_cli() {
    for (ext, language, src) in [
        ("mts", "typescript", TS),
        ("cts", "typescript", TS),
        ("pyw", "python", PY),
        ("cjs", "javascript", TS),
    ] {
        let path = format!("parser.{ext}");
        let root = repo(&[(&path, src)]);
        for args in [
            vec!["search", "Codec.read", "."],
            vec![
                "search",
                "Codec read",
                ".",
                "--graph",
                "--max-tokens",
                "5000",
            ],
            vec!["search", "592", ".", "--language", language],
            vec!["query", "592", ".", "--language", language],
            vec!["query", "592", "."],
            vec!["query", "592", ".", "--strict"],
        ] {
            let out = run(&root, &args);
            assert!(
                out.contains(&path)
                    && out
                        .lines()
                        .any(|l| !l.starts_with("Pattern:") && l.contains("592")),
                "{ext}, {args:?}\n{out}"
            );
        }
        for prefix in ["lang", "type"] {
            let out = run(&root, &["search", &format!("592 {prefix}:{language}"), "."]);
            assert!(out.contains(&path), "{out}");
        }
        for target in ["#Codec.read", ":2"] {
            let out = run(&root, &["extract", &format!("{path}{target}")]);
            assert!(out.contains("592") && !out.contains("674"), "{out}");
        }
    }
}

#[test]
fn type_declarations_never_establish_a_runtime_implementation() {
    for (name, stub, path, body) in [
        ("codec.d.ts", DECL, "codec.ts", TS),
        ("codec.d.mts", DECL, "codec.mts", TS),
        ("codec.d.cts", DECL, "codec.cts", TS),
        ("codec.pyi", STUB, "codec.py", PY),
    ] {
        let root = repo(&[(name, stub)]);
        for format in ["outline-xml", "plain", "json"] {
            let out = run(&root, &["search", "Codec.read", ".", "--format", format]);
            assert!(
                out.contains("Packet") && !out.contains("Implementation"),
                "{out}"
            );
            if format == "json" {
                let page: serde_json::Value = serde_json::from_str(&out).unwrap();
                assert_eq!(page["results"][0]["context_role"], "candidate");
            } else {
                assert!(out.contains("Type declaration"), "{out}");
            }
        }
        for flags in [
            &["--exact"][..],
            &["--max-tokens", "2"],
            &["--max-bytes", "8"],
            &["--language", "go"],
        ] {
            let mut args = vec!["search", "Codec.read", "."];
            args.extend_from_slice(flags);
            let out = run(&root, &args);
            assert!(!out.contains("Packet"), "{out}");
        }
        fs::write(root.path().join(path), body).unwrap();
        let out = run(&root, &["search", "Codec.read", "."]);
        assert!(
            out.contains("Implementation") && out.contains("592") && !out.contains("Packet"),
            "{out}"
        );
    }
    let root = repo(&[("bindings.pyi", "def merge_streams() -> Packet: ...\n")]);
    let out = run(&root, &["search", "merge_streams", "."]);
    assert!(
        out.contains("Packet") && !out.contains("Implementation"),
        "{out}"
    );
}

#[test]
fn adjacent_signatures_share_a_single_result_and_do_not_repeat() {
    for (ext,stub) in [("pyi","class Codec:\n    @overload\n    def read(self, x: int) -> Integer: ...\n    @overload\n    def read(self, x: str) -> Text: ...\n"),
        ("d.cts","interface Codec {\n  read(x: string): Text;\n  read(x: number): Integer;\n}\n")] {
        let root=repo(&[(&format!("bindings.{ext}"),stub)]);
        let args=["search","Codec.read",".","--max-results","1","--session","signatures"];
        let out=run(&root,&args);
        assert!(out.contains("Integer") && out.contains("Text"),"{out}");
        assert_eq!(out.matches("Type declaration").count(),1);
        let next=run(&root,&args);
        assert!(!next.contains("Integer") && !next.contains("Text"),"{next}");
    }
}

#[test]
fn unrelated_stubs_and_tests_do_not_hide_a_declaration() {
    let root = repo(&[
        ("z.d.mts", DECL),
        (
            "parser.spec.d.mts",
            "export declare class Codec {read(): TestOnly;}",
        ),
    ]);
    for i in 0..6 {
        fs::write(
            root.path().join(format!("a{i}.d.mts")),
            "interface Other {read(codec: Codec): Unrelated;}",
        )
        .unwrap();
    }
    let out = run(&root, &["search", "Codec.read", "."]);
    assert!(
        out.contains("Packet") && !out.contains("TestOnly") && !out.contains("Unrelated"),
        "{out}"
    );
    let out = run(&root, &["search", "Codec.read", ".", "--allow-tests"]);
    assert!(out.contains("Packet") && out.contains("TestOnly"), "{out}");
}

#[test]
fn emitted_module_fallback_requires_the_named_file_to_be_absent() {
    for (ext, output) in [("mts", "mjs"), ("cts", "cjs"), ("ts", "js")] {
        let emitted = format!("store.{output}");
        let root=repo(&[
            (&format!("store.{ext}"),TS),
            (&format!("api.{ext}"),&format!("import {{ Codec }} from './{emitted}';\nexport class Decoder extends Codec {{}}\n")),
        ]);
        let args = ["search", "Decoder.read", "."];
        let out = run(&root, &args);
        assert!(
            out.contains("Inherited via") && out.contains("592"),
            "{out}"
        );
        fs::write(root.path().join(&emitted), TS.replace("592", "461")).unwrap();
        let out = run(&root, &args);
        assert!(out.contains("461") && !out.contains("592"), "{out}");
        for filter in [["--language", "typescript"], ["--ignore", &emitted]] {
            let out = run(
                &root,
                &["search", "Decoder.read", ".", filter[0], filter[1]],
            );
            assert!(
                !out.contains("Inherited via")
                    && !out.contains("Implementation")
                    && !out.contains("461"),
                "{out}"
            );
        }
    }
}

#[test]
fn bare_filename_keeps_the_exact_file_and_references() {
    for ext in ["mts", "cts", "pyi", "ts"] {
        let file = format!("workflow.{ext}");
        let root = repo(&[
            (&file, "source = 842\n"),
            ("loader.js", &format!("readFile('{file}');")),
            ("workflow.js", "irrelevant = 732"),
        ]);
        let out = run(&root, &["search", &file, "."]);
        assert!(
            out.contains("842") && out.contains("readFile") && !out.contains("732"),
            "{out}"
        );
        for flag in ["--exact", "--exclude-filenames"] {
            let out = run(&root, &["search", &file, ".", flag]);
            assert!(
                out.contains("readFile") && !out.contains("842"),
                "{flag} {out}"
            );
        }
    }
}

#[test]
fn unrelated_methods_do_not_hide_type_declarations() {
    for (file, stub) in [
        ("store.pyi", "class Cart:\n    def total(self) -> int: ..."),
        (
            "store.d.ts",
            "export declare class Cart {\n total(): number;\n}",
        ),
    ] {
        let root = repo(&[
            (file, stub),
            ("other.ts", "export class Other { total() { return 542; } }"),
        ]);
        for format in ["plain", "outline-xml", "json"] {
            let out = run(&root, &["search", "Cart.total", ".", "--format", format]);
            assert!(
                out.contains(file) && out.contains("total(") && !out.contains("542"),
                "{format} {out}"
            );
            if format == "json" {
                let value: serde_json::Value = serde_json::from_str(&out).unwrap();
                let result = &value["results"][0];
                assert_eq!(result["context_role"], "candidate");
                assert_eq!(result["declaration_only"], true);
            } else {
                assert!(
                    out.contains("Type declaration (runtime unverified)"),
                    "{out}"
                );
            }
        }
    }
}

#[test]
fn capitalized_filename_is_eligible_after_a_member_miss() {
    let root = repo(&[
        (
            "Tracker.cs",
            "class Beacon { public int Value() { return 417; } }",
        ),
        ("Tracker.py", "def decoy(): return 831"),
        ("catalog.py", "def entry(): return 'Tracker.cs'"),
    ]);
    let args = ["search", "Tracker.cs", "."];
    let out = run(&root, &args);
    assert!(
        out.contains("417") && out.contains("entry") && !out.contains("831"),
        "{out}"
    );
    fs::write(
        root.path().join("real.py"),
        "class Tracker:\n    def cs(self): return 672\n",
    )
    .unwrap();
    let out = run(&root, &args);
    assert!(out.contains("672") && !out.contains("417"), "{out}");
}

#[test]
fn csharp_test_projects_obey_allow_tests_in_search_and_query() {
    let root = tempfile::tempdir().unwrap();
    let tests = [
        "WorkerTests.cs",
        "Lib.UnitTests/Support.cs",
        "Lib.Tests/Inner/Fake.cs",
        "Lib.IntegrationTests/Example.cs",
        "IntegrationTests/Mock.cs",
    ];
    let production = ["Contest.cs", "Testability.cs", "Lib.Tests.Core/Store.cs"];
    for name in tests.into_iter().chain(production) {
        let path = root.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "class Codec { int Read() => 6269; }\n").unwrap();
    }
    fs::write(root.path().join("Lib.UnitTests/Tool.js"), "const n = 6269;").unwrap();
    for mut args in [
        vec!["search", "6269", ".", "--language", "csharp"],
        vec!["search", "6269", ".", "--exact", "--files-only"],
        vec!["query", "6269", "."],
    ] {
        let normal = run(&root, &args).replace('\\', "/");
        args.push("--allow-tests");
        let all = run(&root, &args).replace('\\', "/");
        for name in tests {
            assert!(!normal.contains(name), "{args:?} {normal}");
            assert!(all.contains(name), "{args:?} {all}");
        }
        for name in production {
            assert!(
                normal.contains(name) && all.contains(name),
                "{args:?} {normal} {all}"
            );
        }
        assert_eq!(
            normal.contains("Tool.js"),
            !args.contains(&"--language"),
            "{normal}"
        );
    }
}

#[test]
fn csharp_test_project_filter_normalizes_the_walk_root() {
    let root = tempfile::tempdir().unwrap();
    for folder in ["Tools.Tests", "Main", "Tests/prod"] {
        fs::create_dir_all(root.path().join(folder)).unwrap();
        fs::write(
            root.path().join(folder).join("Codec.cs"),
            "class Codec { int Read() => 7138; }\n",
        )
        .unwrap();
    }
    for cmd in ["query", "search"] {
        for scope in ["Tools.Tests/../Main", "Tests/prod"] {
            let nested = run(&root, &[cmd, "7138", scope]);
            assert!(nested.contains("Codec.cs"), "{cmd} {scope} {nested}");
        }
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root.path().join("Tools.Tests"))
        .env("HOME", root.path())
        .args(["query", "7138", "."])
        .output()
        .unwrap();
    assert!(
        output.status.success() && !String::from_utf8_lossy(&output.stdout).contains("Codec.cs"),
        "{output:?}"
    );
}
