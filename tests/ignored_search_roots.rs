//! Explicit search scopes must respect ignored directory names before and
//! after resolution, even for a file argument or the working directory.
use std::{fs, path::Path, process::Command};

fn search(cwd: &Path, paths: &[&str], flags: &[&str]) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_probe"));
    let pattern = if flags.contains(&"--graph") {
        "orbit_signal_receipt planet_signal_center"
    } else {
        "orbit_signal_receipt"
    };
    let out = cmd
        .current_dir(cwd)
        .env_remove("PROBE_SESSION_ID")
        .args(["search", pattern])
        .args(paths)
        .args(flags)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn source(dir: &Path, value: u8) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("main.rs"), format!(
        "fn orbit_signal_receipt() -> u8 {{ planet_signal_center() }}\nfn planet_signal_center() -> u8 {{ {value} }}\n"
    )).unwrap();
}

#[test]
fn ignored_explicit_scopes_never_expand_to_the_working_directory() {
    let tree = tempfile::tempdir().unwrap();
    let root = tree.path();
    source(&root.join("active"), 7);
    source(&root.join(".visor"), 8);
    for flags in [&[][..], &["--regex"][..], &["--graph"][..]] {
        let visible = search(root, &["active"], flags);
        assert!(visible.contains("fn orbit_signal_receipt"), "{visible}");
        for (cwd, name) in [
            (root.to_owned(), ".visor"),
            (root.to_owned(), ".visor/main.rs"),
            (root.join(".visor"), "."),
        ] {
            let out = search(&cwd, &[name], flags);
            assert!(
                out.contains("ignored directory") && !out.contains("fn orbit_signal_receipt"),
                "{out}"
            );
        }
    }
    for flags in [&["--no-gitignore"][..], &["--regex"][..]] {
        let out = search(root, &[".visor", "active"], flags);
        assert!(
            out.contains("active")
                && !out.contains(".visor")
                && out.contains("fn orbit_signal_receipt"),
            "{out}"
        );
    }
    let json = search(root, &[".visor"], &["--format", "json"]);
    let page: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(page["results"], serde_json::json!([]));
    assert_eq!(page["summary"]["count"], 0);
    assert!(search(root, &[".visor"], &["--files-only"]).is_empty());
}

#[cfg(unix)]
#[test]
fn links_cannot_hide_either_an_ignored_name_or_destination() {
    let tree = tempfile::tempdir().unwrap();
    let root = tree.path();
    source(&root.join("active"), 7);
    source(&root.join("node_modules/lib"), 8);
    std::os::unix::fs::symlink("active", root.join(".visor")).unwrap();
    std::os::unix::fs::symlink("node_modules/lib", root.join("alias")).unwrap();
    for name in [".visor", "alias", "alias/main.rs"] {
        for flags in [&[][..], &["--regex"][..], &["--graph"][..]] {
            let out = search(root, &[name], flags);
            assert!(
                out.contains("ignored directory") && !out.contains("fn orbit_signal_receipt"),
                "{out}"
            );
        }
    }
}

#[test]
fn empty_xml_and_invalid_queries_keep_their_contract_on_ignored_paths() {
    let dir = tempfile::tempdir().unwrap();
    source(&dir.path().join(".visor"), 8);
    for format in ["xml", "outline-xml"] {
        let xml = search(dir.path(), &[".visor"], &["--format", format]);
        let doc = roxmltree::Document::parse(&xml).unwrap();
        assert_eq!(
            doc.root_element().tag_name().name(),
            if format == "xml" {
                "probe_results"
            } else {
                "matches"
            }
        );
    }
    for (pattern, flag) in [("(", "--regex"), ("one", "--graph")] {
        let out = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(dir.path())
            .args(["search", pattern, ".visor", flag])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
    }
}

#[cfg(unix)]
#[test]
fn ignored_directories_cannot_reenter_a_parent_walk_by_alias() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    source(&root.join("node_modules/lib"), 8);
    fs::create_dir(root.join("active")).unwrap();
    fs::write(root.join("active/lib.rs"), "fn normal_control() {}\n").unwrap();
    std::os::unix::fs::symlink("node_modules/lib", root.join("ordinary")).unwrap();
    for flags in [
        &[][..],
        &["--allow-tests", "--no-gitignore"][..],
        &["--files-only"][..],
    ] {
        let text = search(root, &["."], flags);
        assert!(
            !text.contains("fn orbit_signal_receipt") && !text.contains("main.rs"),
            "{text}"
        );
    }
}

#[test]
fn dependency_expressions_report_an_excluded_package() {
    let dir = tempfile::tempdir().unwrap();
    let library = dir.path().join("node_modules/demo-scope");
    fs::create_dir_all(&library).unwrap();
    fs::write(
        dir.path().join("package.json"),
        r#"{"dependencies":{"demo-scope":"1.0.0"}}"#,
    )
    .unwrap();
    fs::write(
        library.join("package.json"),
        r#"{"name":"demo-scope","main":"index.js"}"#,
    )
    .unwrap();
    fs::write(library.join("index.js"), "function targetMarker() {}").unwrap();
    for name in ["js:demo-scope", "/dep/js/demo-scope"] {
        let out = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(dir.path())
            .args(["search", "targetMarker", name])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{out:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("ignored directory") && err.contains("checkout"),
            "{err}"
        );
    }
}
