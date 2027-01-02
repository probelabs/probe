//! Bare receiver.member lookups in the default CLI outline.
use std::{fs, process::Command};
use tempfile::TempDir;

fn project(files: &[(&str, &str)]) -> TempDir {
    let root = tempfile::tempdir().unwrap();
    for (file, body) in files {
        fs::write(root.path().join(file), body).unwrap();
    }
    root
}

fn search(root: &TempDir, query: &str, flags: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root.path())
        .env("HOME", root.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", query, "."])
        .args(flags)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn whole_member_access_excludes_substrings_and_independent_words() {
    let root = project(&[
        (
            "checkout.py",
            "def finish():\n    return cartDrawer.take_item()\n",
        ),
        (
            "prefix.py",
            "def undo():\n    return old_cartDrawer.take_item()\n",
        ),
        (
            "suffix.py",
            "def batch():\n    return cartDrawer.take_items()\n",
        ),
        (
            "split.py",
            "def take_item(cartDrawer):\n    return cartDrawer.contents\n",
        ),
        ("other.py", "def inspect():\n    return shelf.take_item()\n"),
        (
            "class.js",
            "function create() { return CartDrawer.take_item(); }\n",
        ),
        (
            "observable.js",
            "function stream() { return cartDrawer.take_item$(); }\n",
        ),
        (
            "element.js",
            "function element() { return $cartDrawer.take_item(); }\n",
        ),
    ]);
    let page = search(&root, "cartDrawer.take_item", &[]);
    assert!(page.contains("return cartDrawer.take_item()"), "{page}");
    // A skipped-file preview does not count as a returned result.
    assert_eq!(
        page.lines()
            .filter(|line| line.starts_with("File: "))
            .count(),
        1,
        "{page}"
    );
}

#[test]
fn missing_member_access_falls_back_to_separate_identifiers() {
    let root = project(&[(
        "supplies.py",
        "def restock(trolley):\n    return trolley.capacity\n",
    )]);
    let page = search(&root, "trolley.restock", &[]);
    assert!(page.contains("def restock(trolley)"), "{page}");
}

#[test]
fn an_inline_test_is_not_a_production_hit() {
    let root = project(&[(
        "panel.rs",
        r#"
fn active_slot(tray: &Tray) -> usize {
    tray.current
}
#[cfg(test)]
mod tests {
    #[test]
    fn archived() { assert_eq!(tray.active_slot, 9); }
}
"#,
    )]);
    let page = search(&root, "tray.active_slot", &[]);
    assert!(page.contains("fn active_slot(tray:"), "{page}");
    assert!(!page.contains("assert_eq!"), "{page}");
}

#[test]
fn exhausted_session_never_refills_with_split_terms_or_longer_names() {
    let root = project(&[
        ("state.js", "function reset() { return savedQueue.clearAll(); }\n\nfunction start() { return queue.clear(); }\n\nfunction retry() { return queue.clear(); }\n\nfunction all() { return queue.clearAll(); }\n"),
        ("helpers.js", "function clear(queue) { return queue.length; }\n"),
    ]);
    let page = || {
        search(
            &root,
            "queue.clear",
            &["--session", "queue", "--max-results", "1"],
        )
    };
    let first = page();
    let second = page();
    for result in [&first, &second] {
        assert!(result.contains("return queue.clear()"), "{result}");
        assert!(!result.contains("clearAll"), "{result}");
    }
    assert_ne!(
        first.contains("function start"),
        second.contains("function start")
    );
    let exhausted = page();
    assert!(!exhausted.contains("File: "), "{exhausted}");
}

#[test]
fn ignored_access_cannot_suppress_fallback_or_leak_into_a_session() {
    let root = project(&[
        (
            "archive.py",
            "def old():\n    return _tray.activeSlot + 99\n",
        ),
        (
            "storage.py",
            "def activeSlot(_tray):\n    return _tray.position\n",
        ),
        (
            "test_storage.py",
            "def test_slot():\n    assert _tray.activeSlot == 7\n",
        ),
    ]);
    let query = "_tray.activeSlot";
    let fallback = search(&root, query, &["--ignore", "archive.py"]);
    assert!(fallback.contains("def activeSlot(_tray)"), "{fallback}");
    assert!(!fallback.contains("_tray.activeSlot + 99"), "{fallback}");

    let page = search(
        &root,
        query,
        &[
            "--ignore",
            "archive.py",
            "--session",
            "slots",
            "--allow-tests",
            "--max-results",
            "1",
        ],
    );
    assert!(page.contains("assert _tray.activeSlot == 7"), "{page}");
    assert!(!page.contains("_tray.activeSlot + 99"), "{page}");
}
