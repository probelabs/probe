//! Package-only JS releases can have a generated directory as their only implementation.
use std::{fs, path::Path, process::Command};

fn run(root: &Path, args: &[&str], expect_ok: bool) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root)
        .args(args)
        .env("HOME", root)
        .env("NO_COLOR", "1")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_NO_GITIGNORE")
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(
        out.status.success(),
        expect_ok,
        "{args:?} {stdout} {stderr}"
    );
    stdout
}
fn put(root: &Path, name: &str, code: &str) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, code).unwrap();
}

const SOURCE: &str = "export function askTheWidget(value) {\n  return value + 134217;\n}\n";
fn search(root: &Path) -> String {
    run(
        root,
        &["search", "askTheWidget", ".", "--session", "fresh"],
        true,
    )
}

#[test]
fn published_entry_allows_search_and_both_extract_modes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for dir in ["build", "dist"] {
        put(
            root,
            "package.json",
            &format!(r#"{{"main":"./{dir}/sub/main.cjs"}}"#),
        );
        put(
            root,
            &format!("{dir}/sub/main.cjs"),
            "module.exports = require('./widget.mjs')",
        );
        let target = format!("{dir}/sub/widget.mjs");
        put(root, &target, SOURCE);
        let page = search(root);
        assert!(
            page.contains("widget.mjs") && page.contains("function askTheWidget"),
            "{page}"
        );
        let exact = run(
            root,
            &[
                "extract",
                &format!("{target}:2-2"),
                "--exact-lines",
                "-o",
                "json",
            ],
            true,
        );
        let whole = run(
            root,
            &["extract", &format!("{target}:2"), "-o", "json"],
            true,
        );
        assert!(
            exact.contains("134217") && whole.contains("134217"),
            "{exact} {whole}"
        );
        assert!(!exact.contains("function askTheWidget"));
        fs::remove_dir_all(root.join(dir)).unwrap();
    }
}

#[test]
fn package_main_cannot_enable_ignored_or_nested_trees() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    put(root, "package.json", r#"{"main":"dist/index.js"}"#);
    put(root, "dist/index.js", "export {};");
    for other in [
        "build/unrelated.js",
        "browser/dist/index.js",
        "dist/dist/index.js",
        "dist/data.txt",
        "dist/node_modules/x/index.js",
        "dist/a.test.js",
        "dist/sub/internal.js",
    ] {
        put(root, other, SOURCE);
    }
    put(root, "dist/.gitignore", "sub/\n");
    assert!(!search(root).contains("function askTheWidget"));
    put(root, "dist/helper.js", SOURCE);
    put(root, ".gitignore", "dist/\n");
    assert!(!search(root).contains("function askTheWidget"));
    run(
        root,
        &["extract", "dist/helper.js:2-2", "--exact-lines"],
        false,
    );
    fs::remove_file(root.join(".gitignore")).unwrap();
    assert!(!run(
        root,
        &["search", "askTheWidget", ".", "--ignore", "dist"],
        true
    )
    .contains("function askTheWidget"));
    put(root, "src/lib.ts", "export {};");
    assert!(!search(root).contains("function askTheWidget"));
    run(
        root,
        &["extract", "dist/helper.js:2-2", "--exact-lines"],
        false,
    );
}
#[test]
fn non_runtime_and_missing_entries_do_not_enable_build() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    put(root, "build/widget.js", SOURCE);
    for entry in [
        "build/missing.js",
        "build/../build/widget.js",
        "index.js",
        "build/widget.json",
    ] {
        put(root, "package.json", &format!(r#"{{"main":"{entry}"}}"#));
        assert!(!search(root).contains("134217"), "{entry}");
    }
}
#[cfg(unix)]
#[test]
fn reject_linked_package_source() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let elsewhere = tempfile::tempdir().unwrap();
    put(elsewhere.path(), "widget.js", SOURCE);
    put(root, "package.json", r#"{"main":"dist/index.js"}"#);
    put(root, "dist/index.js", "export {};");
    symlink(elsewhere.path(), root.join("dist/other")).unwrap();
    assert!(!search(root).contains("function askTheWidget"));
    run(
        root,
        &["extract", "dist/other/widget.js:2-2", "--exact-lines"],
        false,
    );
}

#[test]
fn gitignore_override_is_consistent_for_package_reads() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    put(root, "package.json", r#"{"main":"dist/index.js"}"#);
    put(root, "dist/index.js", SOURCE);
    put(root, ".gitignore", "dist/\n");
    assert!(run(
        root,
        &["search", "askTheWidget", ".", "--no-gitignore"],
        true
    )
    .contains("function askTheWidget"));
    for target in ["dist/index.js:2", "dist/index.js#askTheWidget"] {
        assert!(!run(root, &["extract", target], true).contains("134217"));
        assert!(run(root, &["extract", target, "--no-gitignore"], true).contains("134217"));
        assert!(!run(
            root,
            &["extract", target, "--no-gitignore", "--ignore", "dist"],
            true
        )
        .contains("134217"));
    }
    for mode in ["--exact-lines", "--bounded-lines"] {
        run(root, &["extract", "dist/index.js:2-2", mode], false);
        assert!(run(
            root,
            &["extract", "dist/index.js:2-2", mode, "--no-gitignore"],
            true
        )
        .contains("134217"));
        run(
            root,
            &[
                "extract",
                "dist/index.js:2-2",
                mode,
                "--no-gitignore",
                "--ignore",
                "dist",
            ],
            false,
        );
    }
    run(
        root.parent().unwrap(),
        &[
            "extract",
            &format!("{}:2-2", root.join("dist/index.js").display()),
            "--exact-lines",
            "--no-gitignore",
            "--ignore",
            "dist/*.js",
        ],
        false,
    );
    put(root, "dist/.ignore", "index.js\n");
    assert!(!run(
        root,
        &["search", "askTheWidget", ".", "--no-gitignore"],
        true
    )
    .contains("function askTheWidget"));
    run(
        root,
        &[
            "extract",
            "dist/index.js:2-2",
            "--exact-lines",
            "--no-gitignore",
        ],
        false,
    );
}

#[test]
fn module_test_files_require_allow_tests() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    put(root, "package.json", r#"{"main":"build/index.js"}"#);
    put(root, "build/index.js", "export {};");
    for filename in [
        "widget.test.mjs",
        "widget.test.cjs",
        "widget.spec.mjs",
        "widget.spec.cjs",
    ] {
        put(root, &format!("build/{filename}"), SOURCE);
        let target = format!("build/{filename}:2-2");
        run(root, &["extract", &target, "--exact-lines"], false);
        assert!(run(
            root,
            &["extract", &target, "--exact-lines", "--allow-tests"],
            true
        )
        .contains("134217"));
    }
    assert!(!search(root).contains("function askTheWidget"));
    assert!(run(
        root,
        &["search", "askTheWidget", ".", "--allow-tests"],
        true
    )
    .contains("function askTheWidget"));
}

#[cfg(unix)]
#[test]
fn unsearchable_entry_does_not_enable_runtime() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let elsewhere = tempfile::tempdir().unwrap();
    put(elsewhere.path(), "entry.js", "export {};");
    put(root, "dist/helper.js", SOURCE);
    put(root, "dist/build/index.js", "export {};");
    symlink(
        elsewhere.path().join("entry.js"),
        root.join("dist/entry.js"),
    )
    .unwrap();
    symlink(elsewhere.path(), root.join("dist/sub")).unwrap();
    for entry in ["dist/entry.js", "dist/sub/entry.js", "dist/build/index.js"] {
        put(root, "package.json", &format!(r#"{{"main":"{entry}"}}"#));
        assert!(!search(root).contains("function askTheWidget"));
        run(
            root,
            &[
                "extract",
                "dist/helper.js:2-2",
                "--exact-lines",
                "--no-gitignore",
            ],
            false,
        );
    }
}

#[test]
fn symbol_lookup_uses_the_same_package_rules_for_relative_and_absolute_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    put(root, "dist/widget.js", SOURCE);
    let absolute = format!("{}#askTheWidget", root.join("dist/widget.js").display());
    for path in ["dist/widget.js#askTheWidget", absolute.as_str()] {
        assert!(!run(root, &["extract", path], true).contains("134217"));
    }
    put(root, "package.json", r#"{"main":"dist/widget.js"}"#);
    for path in ["dist/widget.js#askTheWidget", absolute.as_str()] {
        assert!(run(root, &["extract", path], true).contains("134217"));
        assert!(!run(root, &["extract", path, "--ignore", "dist"], true).contains("134217"));
    }
}

#[test]
fn build_in_an_ancestor_does_not_hide_a_published_package() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("build/repo");
    put(&root, "package.json", r#"{"main":"dist/index.js"}"#);
    put(&root, "dist/index.js", SOURCE);
    assert!(search(&root).contains("askTheWidget(value)"));
    let exact = run(
        &root,
        &["extract", "dist/index.js:2-2", "--exact-lines"],
        true,
    );
    assert!(exact.contains("134217"), "{exact}");
    let from_parent = run(
        tmp.path(),
        &["extract", "build/repo/dist/index.js:2-2", "--exact-lines"],
        true,
    );
    assert!(from_parent.contains("134217"), "{from_parent}");
}

#[test]
fn nested_calls_keep_the_enclosing_javascript_function_in_module_files() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for name in ["example.mjs", "example.cjs", "example.js"] {
        for function in ["function", "function*"] {
            put(
                root,
                name,
                &format!("{function} readEntry() {{\n  if (ready) {{\n    compute();\n  }}\n}}\n"),
            );
            let code = run(root, &["extract", &format!("{name}:3")], true);
            assert!(
                code.contains("readEntry()")
                    && code.contains("if (ready)")
                    && code.contains("compute();"),
                "{name}: {code}"
            );
        }
    }
}

#[test]
fn conditional_package_export_is_shared_by_search_and_extract() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    put(
        root,
        "package.json",
        r#"{
        "main":"build/cjs/index.js",
        "exports":{".":{"import":{"types":"./build/types/index.d.ts","default":"./build/esm/index.js"}}}
    }"#,
    );
    put(root, "build/esm/index.js", "export * from './widget.js';");
    put(root, "build/esm/widget.js", SOURCE);
    assert!(search(root).contains("134217"));
    let extract = ["extract", "build/esm/widget.js:2-2", "--exact-lines"];
    assert!(run(root, &extract, true).contains("134217"));
    put(root, ".gitignore", "build/\n");
    assert!(!search(root).contains("134217"));
    run(root, &extract, false);
    fs::remove_file(root.join(".gitignore")).unwrap();
    put(root, "src/widget.ts", "export {};");
    assert!(!search(root).contains("134217"));
    run(root, &extract, false);
}

#[cfg(unix)]
#[test]
fn exported_entry_must_not_follow_a_directory_symlink() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let external = tempfile::tempdir().unwrap();
    put(external.path(), "index.js", "export {};");
    put(
        root,
        "package.json",
        r#"{"exports":"./dist/linked/index.js"}"#,
    );
    put(root, "dist/widget.js", SOURCE);
    std::os::unix::fs::symlink(external.path(), root.join("dist/linked")).unwrap();
    assert!(!search(root).contains("134217"));
    run(
        root,
        &["extract", "dist/widget.js:2-2", "--exact-lines"],
        false,
    );
}

#[cfg(unix)]
#[test]
fn exported_entry_cannot_be_a_symlink() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    put(root, "package.json", r#"{"exports":"./dist/index.js"}"#);
    put(root, "dist/widget.js", SOURCE);
    std::os::unix::fs::symlink("widget.js", root.join("dist/index.js")).unwrap();
    assert!(!search(root).contains("134217"));
    run(
        root,
        &["extract", "dist/widget.js:2-2", "--exact-lines"],
        false,
    );
}
