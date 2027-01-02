use super::{related, source, tokenizer, trim_detached, Names};
use std::{fs, path::Path};

fn search(files: &[(&str, &str)], cap: usize) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (path, code) in files {
        fs::write(dir.path().join(path), code).unwrap();
    }
    let reply = related("prepare publish", dir.path(), cap, &[], false).unwrap();
    assert!(reply.contains("File: main."), "{reply}");
    assert!(
        reply.contains("prepare(") && reply.contains("publish("),
        "{reply}"
    );
    reply
}

const GO: &str = "package store
func prepare(x int) int {
    return normalize(x)
}
func publish(y int) int {
    return normalize(y)
}
";
const HELPER: &str = "package store
func normalize(x int) int {
    return x + 7
}
func unrelated() {}
";

#[test]
fn shared_go_call_requires_one_same_package_target() {
    let files = [("main.go", GO), ("helper.go", HELPER)];
    let reply = search(&files, 5000);
    assert_eq!(reply.matches("File: helper.go").count(), 1, "{reply}");
    assert!(reply.contains("3     return x + 7"), "{reply}");
    assert!(!reply.contains("unrelated"));
    for reply in [
        search(&[files[0], files[1], ("copy.go", HELPER)], 5000),
        search(
            &[files[0], ("helper.go", &HELPER.replace("store", "other"))],
            5000,
        ),
        search(&[files[0], ("helper_test.go", HELPER)], 5000),
        search(
            &[("main.go", &GO.replace("normalize(y)", "y")), files[1]],
            5000,
        ),
    ] {
        assert!(!reply.contains("func normalize"), "{reply}");
    }
}

#[test]
fn optional_helper_fits_whole_or_leaves_the_primary_reply_unchanged() {
    let large = HELPER.replace(
        "return x + 7",
        &format!("{}return x", "x += 12345\n    ".repeat(28)),
    );
    let files = [("main.go", GO), ("helper.go", &large)];
    let full = search(&files, 5000);
    assert!(full.contains("File: helper.go"), "{full}");
    let cap = tokenizer().unwrap().encode_ordinary(&full).len() - 1;
    assert!(cap >= 256);
    assert_eq!(search(&files, cap), search(&files[..1], cap));
}

#[test]
fn imported_javascript_helper_needs_two_unshadowed_calls() {
    let code = "import { normalize } from './helper.js';
function prepare(x) {
    return normalize(x);
}
function publish(y) {
    return normalize(y);
}
";
    let helper = (
        "helper.js",
        "export function normalize(v) { return v.trim(); }\n",
    );
    let reply = search(&[("main.js", code), helper], 5000);
    assert!(reply.contains("return v.trim()"), "{reply}");
    for changed in [
        code.replace("publish(y)", "publish(y, normalize)"),
        code.replace("normalize(y)", "obj.normalize(y)"),
        code.replace("normalize(y)", "other(normalize(y))"),
        code.replace("normalize(y)", "obj.other(normalize(y))"),
        code.replace("./helper.js", "./absent.js"),
    ] {
        let reply = search(&[("main.js", &changed), helper], 5000);
        assert!(!reply.contains("File: helper.js"), "{reply}");
    }
}

#[test]
fn trim_checks_source_neighbors_across_rank_order_and_preserves_hits() {
    let src = "#[inline(always)]
fn prepare() {
    compute();
}
#[inline]
fn publish() {
    if ready() {
        work();
    }
}
";
    let file = source::analyze(
        Path::new("store.rs"),
        "store.rs".into(),
        src,
        &Names::from(["always".into()]),
        None,
    )
    .unwrap();
    // The brace at row 3 belongs to the selected statement at row 2.
    // The final brace pair and the second inline attribute stand alone.
    let mut selected = vec![(0, 3), (0, 8), (0, 0), (0, 9), (0, 2)];
    trim_detached(&mut selected, std::slice::from_ref(&file));
    assert_eq!(selected, [(0, 3), (0, 0), (0, 2)]);
    let mut attrs = vec![(0, 0), (0, 4)];
    trim_detached(&mut attrs, &[file]);
    assert_eq!(attrs, [(0, 0)]);
}

#[test]
fn paired_operations_need_matching_arguments_or_shared_parameters() {
    let code = "import { attach, detach, scale } from './helper.js';
function prepare(x, y, z) {
    attach(x, y);
    detach(x, y);
}
function publish(z) { return z; }
";
    let helper = (
        "helper.js",
        "export function attach(x,y) { return x.add(y); }
export function detach(x,y) { return x.delete(y); }
export function scale(x,y) { return x*y; }
",
    );
    let parallel = code
        .replace("attach(x, y);", "scale(x, z);")
        .replace("detach(x, y);", "scale(y, z);");
    let reply = search(&[("main.js", code), helper], 5000);
    assert!(
        reply.contains("x.add(y)") && reply.contains("x.delete(y)"),
        "{reply}"
    );
    assert!(!reply.contains("x*y"));
    let reply = search(&[("main.js", &parallel), helper], 5000);
    assert_eq!(reply.matches("x*y").count(), 1, "{reply}");
    for changed in [
        code.replace("detach(x, y)", "detach(y, x)"),
        parallel.replace("scale(y, z)", "scale(y, x)"),
        parallel.replace("scale(y, z)", "scale(x, z)"),
    ] {
        let reply = search(&[("main.js", &changed), helper], 5000);
        assert!(!reply.contains("File: helper.js"), "{reply}");
    }
}

#[test]
fn parallel_calls_compare_arguments_and_filter_helper_comments() {
    let helper = "package store
func scale(v, n int) int {
    // skip this note
    return v * n
}
";
    let code = "package store
func prepare(x, y, n int) int {
    a := scale(x, n)
    b := scale(y,n)
    return a + b
}
func publish(v int) int { return v }
";
    let reply = search(&[("main.go", code), ("scale.go", helper)], 5000);
    assert!(reply.contains("4     return v * n"), "{reply}");
    assert!(!reply.contains("skip this note"));
    assert!(reply.contains("...\n4     return v * n"));
    for args in ["scale( x, n)", "scale(y, y)"] {
        let changed = code.replace("scale(y,n)", args);
        let reply = search(&[("main.go", &changed), ("scale.go", helper)], 5000);
        assert!(!reply.contains("File: scale.go"), "{reply}");
    }
}

#[test]
fn const_function_bindings_can_share_an_imported_helper() {
    let code = "import { normalize } from './helper.js';
export const prepare = x => normalize(x);
export const publish = function(y) { return normalize(y); };
";
    let helper = (
        "helper.js",
        "export function normalize(v) { return v.trim(); }\n",
    );
    for file in ["main.js", "main.ts"] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(file), code).unwrap();
        fs::write(dir.path().join(helper.0), helper.1).unwrap();
        let reply = related("prepare publish", dir.path(), 5000, &[], false).unwrap();
        assert!(reply.contains("return v.trim()"), "{reply}");
        fs::write(
            dir.path().join(file),
            code.replace("const prepare", "let prepare"),
        )
        .unwrap();
        let reply = related("prepare publish", dir.path(), 5000, &[], false).unwrap();
        assert!(!reply.contains("return v.trim()"), "{reply}");
    }
}

#[test]
fn shared_import_requires_a_single_immutable_function_binding() {
    let caller = "import { convert } from './helper.js';
function prepare(x) { return convert(x); }
function publish(y) { return convert(y); }
";
    for (declaration, expected) in [
        ("export const convert = x => x.trim();", true),
        (
            "export const convert = function(x) { return x.trim(); };",
            true,
        ),
        ("export let convert = x => x.trim();", false),
        ("export const convert = 42;", false),
        ("export const convert = x => x.trim(), other = 42;", false),
    ] {
        let reply = search(&[("main.js", caller), ("helper.js", declaration)], 5000);
        assert_eq!(reply.contains("File: helper.js"), expected, "{reply}");
    }
}

#[test]
fn both_operations_can_be_mentioned_by_the_first_declaration() {
    let source = GO
        .replace("prepare(x int)", "prepare(publish int)")
        .replace("normalize(x)", "normalize(publish)");
    let reply = search(&[("main.go", &source), ("helper.go", HELPER)], 5000);
    assert!(reply.contains("File: helper.go"), "{reply}");
}
