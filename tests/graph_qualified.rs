//! Standalone graph shorthand should return exactly the manually split page.
use probe_code::search::context_graph::{file_view, related};
use std::{fs, process::Command};

#[test]
fn graph_uses_the_same_context_across_spellings_and_file_choices() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("reader.py"),"class Reader:\n    def open(self):\n        return self.decode()\n    def decode(self):\n        return 42\n").unwrap();
    fs::write(
        root.join("writer.py"),
        "class Writer:\n    def open(self):\n        return Reader().open()\n",
    )
    .unwrap();
    for (short, long) in [
        ("Reader.open Writer.open", "Reader open Writer"),
        ("Reader::open Reader::decode", "Reader open decode"),
        ("Reader.open decode", "Reader open decode"),
        ("Reader.open open", "Reader open"),
        ("Ⅳ.open\u{2003}Reader.open", "Ⅳ open Reader"),
    ] {
        for budget in [256, 600, 2000, 5000] {
            let page = related(short, root, budget, &[], false).unwrap();
            assert!(page.starts_with(&format!("Pattern: {long}\n")), "{page}");
            assert!(page.contains("reader.py"), "{page}");
            assert_eq!(page, related(long, root, budget, &[], false).unwrap());
            for paths in [vec![], vec!["reader.py".to_owned()]] {
                assert_eq!(
                    file_view(short, &page, budget, &paths).unwrap(),
                    file_view(long, &page, budget, &paths).unwrap()
                );
            }
            assert!(related(short, root, budget, &[page], false).is_err());
        }
    }
}

#[test]
fn validate_whole_operands_before_deduplicating_components() {
    let dir = tempfile::tempdir().unwrap();
    for short in [
        "Foo.bar",
        "Foo.bar Foo::bar",
        "Foo.bar Foo.bar",
        "Foo.bar load load",
        ".load clear",
        "Foo:::load clear",
        "Foo.bar.baz clear",
        "Foo.load() clear",
        "Foo.bar file:store.py",
        "Foo.bar NOT",
        "Foo.AND clear",
        "Foo.1 clear",
        "Foo.load\nclear",
        "Foo.load\u{2028}clear",
        "Foo.load\u{feff}clear",
        "Foo.load\tclear",
        "A.a B.b C.c D.d E.e F.f G.g",
        "A.a A.b A.c A.d A.e A.f A.g A.h A.i A.j A.k a b",
        &format!("{}.open close", "名".repeat(700)),
    ] {
        assert!(
            related(short, dir.path(), 2000, &[], false).is_err(),
            "{short:?}"
        );
    }
}

#[test]
fn both_cli_spellings_expand_identifiers_only_in_graph_mode() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("service.py"), "class Café:\n    def lire(self):\n        return écrire()\ndef écrire():\n    return 123\n").unwrap();
    let run = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_probe"))
            .args(args)
            .arg(dir.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let split = run(&["related", "Café lire écrire"]);
    assert!(split.contains("return 123"), "{split}");
    assert_eq!(split, run(&["related", "Café::lire écrire"]));
    assert_eq!(split, run(&["search", "--graph", "Café.lire écrire"]));
    let ordinary = run(&["search", "Café.lire écrire"]);
    assert!(
        !ordinary.starts_with("Pattern: Café lire écrire\n"),
        "{ordinary}"
    );
}

#[test]
fn graph_accepts_literal_files_and_offers_working_retries() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("one.py"),
        "def load():\n    return retry(123)\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("other.py"),
        "def retry(x):\n    return x + 456\n",
    )
    .unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap()
    };
    for args in [
        &["search", "load retry", "one.py", "--graph"][..],
        &["related", "load retry", "one.py"][..],
    ] {
        let out = run(args);
        let source = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && source.contains("retry(123)") && !source.contains("other.py"),
            "{out:?}"
        );
    }
    for (args, tip) in [
        (&["search", "load", ".", "--graph"][..], "probe search NAME"),
        (&["related", "load", "."][..], "probe search NAME"),
    ] {
        let out = run(args);
        assert!(!out.status.success() && out.stdout.is_empty(), "{out:?}");
        let message = String::from_utf8(out.stderr).unwrap();
        assert!(
            message.contains(tip) && !message.contains("one.py"),
            "{message}"
        );
    }
    let help = run(&["search", "--help"]);
    assert!(help.status.success());
    let text = String::from_utf8(help.stdout).unwrap();
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(normalized.contains("across files from likely identifiers"));
    assert!(normalized.contains("file: only for a known root-relative file"));
    assert!(normalized.contains("Use filename: for a basename or dir: for a directory"));
    let mixed = run(&["search", "load retry batch-size", ".", "--graph"]);
    assert!(!mixed.status.success() && mixed.stdout.is_empty());
    let hint = String::from_utf8(mixed.stderr).unwrap();
    assert!(hint.contains("probe search batch-size --exact"), "{hint}");
    let option = run(&["search", "load clear --batch-size", ".", "--graph"]);
    assert!(!option.status.success() && option.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&option.stderr).contains("probe search --exact -- --batch-size")
    );
    fs::write(dir.path().join("option.py"), "name = '--batch-size'\n").unwrap();
    let literal = run(&["search", "batch-size", "--exact"]);
    assert!(literal.status.success());
    assert!(String::from_utf8_lossy(&literal.stdout).contains("name = '--batch-size'"));
    let literal = run(&["search", "--exact", "--", "--batch-size"]);
    assert!(literal.status.success());
    assert!(String::from_utf8_lossy(&literal.stdout).contains("name = '--batch-size'"));
    assert!(
        normalized
            .contains("Omit --graph for a single name or a Boolean query like 'load OR clear'"),
        "{text}"
    );
    let rejected = run(&["search", "load OR retry", "one.py", "--graph"]);
    assert!(!rejected.status.success() && rejected.stdout.is_empty());
    let message = String::from_utf8(rejected.stderr).unwrap();
    assert!(
        message.contains("probe search 'load clear' --graph")
            && message.contains("omit --graph")
            && message.contains("probe search 'load OR clear'")
            && !message.contains("one.py"),
        "{message}"
    );
    let one = run(&["search", "load retry", "one.py"]);
    let stdout = String::from_utf8(one.stdout).unwrap();
    assert!(
        one.status.success() && stdout.contains("one.py") && !stdout.contains("other.py"),
        "{stdout}"
    );
    for args in [
        &["search", "load retry", ".", "--graph"][..],
        &["search", "load OR retry"][..],
        &["search", "load"][..],
    ] {
        let out = run(args);
        assert!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains("one.py"),
            "{out:?}"
        );
    }
    let help = run(&["search", "--help"]);
    assert!(String::from_utf8_lossy(&help.stdout).contains("counts as one term"));
}
