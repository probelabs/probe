//! Differential checks against the filename overrides before the walker shortcut.
use super::{test_basename, walk_files, WalkMode};
use crate::language::extensions::{JAVASCRIPT, PYTHON, TYPESCRIPT};
use ignore::overrides::{Override, OverrideBuilder};
use std::{ffi::OsStr, fs, path::Path};

// Keep the reference independent of the optimized matcher. Directory globs
// are still applied by the walker and are covered by the package test below.
fn original_filename_rules() -> Override {
    let mut rules = OverrideBuilder::new("repo");
    for pattern in [
        "*_test.rs",
        "*_tests.rs",
        "test_*.rs",
        "tests.rs",
        "*_test.go",
        "test_*.c",
        "test_*.sh",
        "*_test.sh",
        "*.bats",
        "tst_*.qml",
        "*_spec.cr",
        "*_test.c",
        "*_test.cpp",
        "*_test.cc",
        "*_test.cxx",
        "*Test.java",
        "*_test.rb",
        "test_*.rb",
        "*_spec.rb",
        "*Test.php",
        "test_*.php",
    ] {
        rules.add(&format!("!{pattern}")).unwrap();
    }
    for ext in JAVASCRIPT.iter().chain(TYPESCRIPT) {
        rules.add(&format!("!*.spec.{ext}")).unwrap();
        rules.add(&format!("!*.test.{ext}")).unwrap();
    }
    for ext in TYPESCRIPT {
        rules.add(&format!("!*.spec.d.{ext}")).unwrap();
        rules.add(&format!("!*.test.d.{ext}")).unwrap();
    }
    for ext in PYTHON {
        rules.add(&format!("!test_*.{ext}")).unwrap();
        rules.add(&format!("!*_test.{ext}")).unwrap();
    }
    rules.build().unwrap()
}

fn compare(rules: &Override, name: &OsStr) {
    let actual = test_basename(name);
    for parent in ["repo", "repo/pkg/nested"] {
        let path = Path::new(parent).join(name);
        for directory in [false, true] {
            assert_eq!(
                actual,
                rules.matched(&path, directory).is_ignore(),
                "path={path:?}, directory={directory}"
            );
        }
    }
}

#[test]
fn aliases_and_odd_names_match_the_original_overrides() {
    let rules = original_filename_rules();
    let other = [
        "rs", "go", "c", "cpp", "cc", "cxx", "java", "rb", "php", "cs", "h", "hpp", "json", "txt",
        "sh", "bats", "qml", "cr", "TS", "RS", "Java", "py ", "test", "spec",
    ];
    for ext in other
        .iter()
        .chain(JAVASCRIPT)
        .chain(TYPESCRIPT)
        .chain(PYTHON)
    {
        for base in [
            "", "a", "_", "foo.bar", ".hidden", "test", "my tests", "α猫", "🙂", "a\nb", "\r\n",
            "[x]*?#",
        ] {
            for stem in [
                base.to_owned(),
                format!("test_{base}"),
                format!("tst_{base}"),
                format!("Test_{base}"),
                format!("{base}_test"),
                format!("{base}_tests"),
                format!("{base}_spec"),
                format!("{base}Test"),
                format!("{base}test"),
                format!("{base}.test"),
                format!("{base}.spec"),
                format!("{base}.test.d"),
                format!("{base}.spec.d"),
                format!("{base}.test.d.d"),
                format!("{base}.Test"),
                format!("{base}.spec.D"),
                format!("{base}.test.more"),
            ] {
                compare(&rules, OsStr::new(&format!("{stem}.{ext}")));
            }
        }
    }
    for name in [
        "tests.rs",
        "tests.rs.bak",
        "tests.rs.",
        "Test",
        "test_",
        "tests",
        "test.rs",
        "test.py",
        "spec.d.ts",
        "test.d.ts",
        "latest.js",
        "contest.go",
    ] {
        compare(&rules, OsStr::new(name));
    }
}

#[cfg(unix)]
#[test]
fn non_utf8_stems_and_extensions_match_the_original_overrides() {
    use std::os::unix::ffi::OsStrExt;
    let rules = original_filename_rules();
    for name in [
        &b"test_\xff.rs"[..],
        b"\xff_test.pyw",
        b"x\xfe.test.d.cts",
        b"\xffTest.java",
        b"\xe2\x82.spec.mjs",
        b"tests.\xffrs",
        b"a.test.\xfe",
        b"\xff_test.go\xff",
        b"\xff",
        b"foo\\test_bar.py",
        b"test_\\foo.py",
    ] {
        compare(&rules, OsStr::from_bytes(name));
    }
}

#[test]
fn test_filters_compose_with_package_rules_in_every_walk_mode() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("package.json"), r#"{"main":"dist/index.js"}"#).unwrap();
    let normal = ["dist/index.js", "dist/nested/contest.mjs", "pkg/latest.ts"];
    let tests = [
        "dist/nested/route.test.cjs",
        "dist/out.spec.js/inside.jsx",
        "pkg/ui.spec.d.mts",
        "pkg/handler_test.rs/inside.rs",
        "pkg/tests/a.rs",
        "pkg/test/b.rs",
        "pkg/__tests__/c.rs",
        "pkg/__test__/d.rs",
        "pkg/spec/e.rs",
        "pkg/specs/f.rs",
    ];
    let excluded = [
        "dist/nested/dist/hidden.js",
        "pkg/dist/hidden.js",
        "dist/hidden.ts",
        "dist/skip.js",
        "pkg/skip.js",
    ];
    for name in normal.iter().chain(&tests).chain(&excluded) {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "").unwrap();
    }
    for mode in [WalkMode::Restricted, WalkMode::FollowLinks, WalkMode::Graph] {
        for allow in [false, true] {
            let mut expected: Vec<_> = normal.iter().map(|p| root.join(p)).collect();
            expected.push(root.join("package.json"));
            if allow {
                expected.extend(tests.iter().map(|p| root.join(p)));
            }
            expected.sort();
            let listed = walk_files(root, allow, &["skip.js".into()], true, mode).unwrap();
            assert_eq!(listed.files, expected, "allow_tests={allow}");
        }
        // Explicit file lookup deliberately bypasses the test-name defaults.
        let explicit = root.join(tests[0]);
        assert_eq!(
            walk_files(&explicit, false, &[], true, mode).unwrap().files,
            [explicit]
        );
        // A directory used as the search root also bypasses the parent's
        // exclusions. Its children still use the normal filtering rules.
        let subtree = root.join("pkg/handler_test.rs");
        assert_eq!(
            walk_files(&subtree, false, &[], true, mode).unwrap().files,
            [subtree.join("inside.rs")]
        );
    }
}
