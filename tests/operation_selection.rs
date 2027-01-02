//! Guard against unrelated bodies added by operation selection.
use std::{fs, process::Command};

fn search(query: &str, files: &[(&str, &str)]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (name, src) in files {
        fs::write(dir.path().join(name), src).unwrap();
    }
    let result = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", query, ".", "--session", "fresh"])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn recursive_method_does_not_request_an_unrelated_python_class() {
    let archive = r#"class Archive:
    def decode_tree(self, depth):
        if depth <= 0:
            return 0
        return self.decode_tree(depth - 1)
"#;
    let directory = r#"class Directory:
    def decode_tree(self, users):
        return len(users)
"#;
    let page = search(
        "How does decode_tree handle zero depth?",
        &[
            ("archive.py", archive),
            ("directory.py", directory),
            (
                "walk.py",
                "def decode_tree_depth_walk(depth):\n    return depth\n",
            ),
        ],
    );
    assert!(page.contains("return 0"), "{page}");
    assert!(!page.contains("len(users)"), "{page}");
}

#[test]
fn recursive_method_does_not_request_an_unrelated_rust_impl() {
    let archive = r#"pub struct Archive;
impl Archive {
    pub fn decode_tree(&self, depth: i32) -> i32 {
        if depth <= 0 { return 0; }
        self.decode_tree(depth - 1)
    }
}
"#;
    let directory = r#"pub struct Directory;
impl Directory {
    pub fn decode_tree(&self, users: i32) -> i32 {
        users + 1
    }
}
"#;
    let page = search(
        "How does decode_tree handle zero depth?",
        &[
            ("archive.rs", archive),
            ("directory.rs", directory),
            (
                "walk.rs",
                "pub fn decode_tree_depth_walk(depth: i32) -> i32 {\n    depth\n}\n",
            ),
        ],
    );
    assert!(page.contains("return 0"), "{page}");
    assert!(!page.contains("users + 1"), "{page}");
}

#[test]
fn prose_about_a_return_value_does_not_request_the_return_value_function() {
    let archive = r#"class Archive:
    def decode_tree(self, depth):
        if depth <= 0:
            return 0
        return depth - 1
"#;
    let directory = r#"def return_value(directory):
    return len(directory)
"#;
    let helpers = r#"def decode_tree_depth_walk(depth):
    return depth

def decode_tree_depth_safe(depth):
    return depth

def decode_tree_depth_value(depth):
    return depth

def decode_tree_depth_string(depth):
    return depth
"#;
    for operation in ["decode_tree", "decode tree", "decoding"] {
        let page = search(
            &format!("How should I interpret the return value of {operation} for zero depth?"),
            &[
                ("archive.py", archive),
                ("directory.py", directory),
                ("helpers.py", helpers),
            ],
        );
        assert!(page.contains("return 0"), "{page}");
        assert!(!page.contains("len(directory)"), "{page}");
    }
}

// The method can invoke either an injected callback or the package function.
// Other high-ranking definitions make recovering the exact operation necessary.
fn go_callback_case(receiver: &str) -> String {
    let archive = r#"package catalog
type Archive struct { RewriteDepth func(int) int }

func (a Archive) DecodeTree(depth int) int {
    if depth <= 0 { return 0 }
    return RECEIVERRewriteDepth(depth - 1)
}

func RewriteDepth(level int) int {
    return level * 2
}
"#
    .replace("RECEIVER", receiver);
    let helpers = r#"package catalog

func DecodeTreeDepthWalk(depth int) int {
    return depth
}
func DecodeTreeDepthSafe(depth int) int {
    return depth
}
func DecodeTreeDepthValue(depth int) int {
    return depth
}
func DecodeTreeDepthString(depth int) int {
    return depth
}
func DecodeTreeDepthCheck(depth int) int {
    return depth
}
"#;
    search(
        "How should I interpret the return value of DecodeTree for zero and positive depth?",
        &[("archive.go", &archive), ("helpers.go", helpers)],
    )
}

#[test]
fn go_injected_callback_does_not_request_a_package_function() {
    let page = go_callback_case("a.");
    assert!(page.contains("return 0"), "{page}");
    assert!(page.contains("return a.RewriteDepth(depth - 1)"), "{page}");
    assert!(!page.contains("level * 2"), "{page}");
}

#[test]
fn go_direct_call_retains_the_package_function() {
    let page = go_callback_case("");
    assert!(page.contains("return 0"), "{page}");
    assert!(page.contains("return RewriteDepth(depth - 1)"), "{page}");
    assert!(page.contains("level * 2"), "{page}");
}

#[test]
fn a_member_call_needs_more_than_a_shared_name() {
    let archive = r#"package catalog
type Codec interface { DecodeTree(int) int }
type Archive struct { codec Codec }
func (a Archive) DecodeTree(depth int) int {
    if depth <= 0 { return 170013 }
    return a.codec.DecodeTree(depth - 1)
}
"#;
    let directory = r#"package catalog
type Directory struct {}
func (d Directory) DecodeTree(users string) int {
    return 991027 + len(users)
}
"#;
    for (prelude, param) in [
        ("", "users"),
        ("users := \"anonymous\"; println(users)", "users"),
        ("", "depth"),
    ] {
        let archive = archive.replace("if depth", &format!("{prelude}\n    if depth"));
        let directory = directory.replace("users", param);
        let result = search(
        "How does DecodeTree handle zero depth?",
        &[
            ("archive.go", &archive),
            ("directory.go", &directory),
            (
                "DecodeTreeDepthWalk.go",
                "package catalog\nfunc DecodeTreeDepthWalk(depth int) int {\n    return depth\n}\n",
            ),
        ],
    );
        assert!(result.contains("return 170013"), "{result}");
        assert!(!result.contains("991027"), "{result}");
    }
}

const CONSTRUCTOR_QUERY: &str = "load_record invalid record bytes RecordFailure";
const LOADER: &str = "from errors import RecordFailure\n\ndef load_record(data):\n    if len(data) < 8:\n        raise RecordFailure('invalid record bytes')\n    return data[8:]\n";
const FAILURE: &str = "class RecordFailure(ValueError):\n    def __init__(self, detail):\n        self.description = detail\n        self.offset = 4\n        super().__init__(detail)\n";

#[test]
fn named_import_explains_the_visible_constructor_only() {
    let files = [("loader.py", LOADER), ("errors.py", FAILURE)];
    let page = search(CONSTRUCTOR_QUERY, &files);
    assert!(
        page.contains("raise RecordFailure") && page.contains("self.offset = 4"),
        "{page}"
    );
    for (loader, target) in [
        (
            LOADER.replace("(data):", "(data, RecordFailure):"),
            FAILURE.to_owned(),
        ),
        (
            LOADER.replace("raise RecordFailure", "return None  # RecordFailure"),
            FAILURE.to_owned(),
        ),
        (
            LOADER.replace(
                "if len(data)",
                "if data:\n        RecordFailure = KeyError\n    if len(data)",
            ),
            FAILURE.to_owned(),
        ),
        (
            LOADER.to_owned(),
            format!("{FAILURE}\nRecordFailure = RuntimeError\n"),
        ),
        (LOADER.to_owned(), format!("{FAILURE}\ndel RecordFailure\n")),
        (
            LOADER.to_owned(),
            format!("{FAILURE}\nfrom other import *\n"),
        ),
        (
            LOADER.to_owned(),
            format!("{FAILURE}\nfrom other import Error as RecordFailure\n"),
        ),
        (
            LOADER.to_owned(),
            format!("{FAILURE}\n{}", "    extra = 5\n".repeat(60)),
        ),
    ] {
        let page = search(
            CONSTRUCTOR_QUERY,
            &[("loader.py", &loader), ("errors.py", &target)],
        );
        assert!(!page.contains("self.offset = 4"), "{page}");
    }
    for query in [
        "load_record invalid record bytes",
        "load_record invalid record bytes -RecordFailure",
        "load_record invalid record bytes NOT RecordFailure",
    ] {
        let page = search(query, &files);
        assert!(!page.contains("self.offset = 4"), "{page}");
    }
}

#[test]
fn named_import_requires_the_exported_class_and_new_expression() {
    let loader = "import { RecordFailure } from './errors';\nexport function load_record(data) {\n  if (data.length < 8) throw new RecordFailure('invalid record bytes');\n  return data.slice(8);\n}\n";
    let class = "export class RecordFailure extends Error {\n  constructor(detail) {\n    super(detail);\n    this.offset = 4;\n  }\n}\n";
    for ext in ["js", "ts", "tsx"] {
        let main = format!("loader.{ext}");
        let errors = format!("errors.{ext}");
        let page = search(CONSTRUCTOR_QUERY, &[(&main, loader), (&errors, class)]);
        assert!(
            page.contains("new RecordFailure") && page.contains("this.offset = 4"),
            "{page}"
        );
        for (call, target) in [
            (
                loader.replace("new RecordFailure", "RecordFailure"),
                class.to_owned(),
            ),
            (
                loader.replace("(data) {", "(data, RecordFailure) {"),
                class.to_owned(),
            ),
            (
                loader.replace(
                    "if (data.length",
                    r"const \u0052ecordFailure = TypeError; if (data.length",
                ),
                class.to_owned(),
            ),
            (loader.to_owned(), class.replace("export class", "class")),
            (
                loader.to_owned(),
                format!(
                    "{}export * from './public';\n",
                    class.replace("export class", "export /* api */ default class")
                ),
            ),
        ] {
            let page = search(CONSTRUCTOR_QUERY, &[(&main, &call), (&errors, &target)]);
            assert!(!page.contains("this.offset = 4"), "{page}");
        }
    }
}

#[test]
fn retry_examples_on_empty_questions_preserves_explicit_constraints() {
    let files = [(
        "amount.py",
        "def calculate_balance(ledger, value):\n    if value < 0:\n        return ledger.total - abs(value)\n    return ledger.total + value\n",
    )];
    let page = search(
        "How does calculate_balance handle a ledger.total amount and a negative input of -1?",
        &files,
    );
    assert!(page.contains("abs(value)"), "{page}");
    for query in [
        "How does calculate_balance handle a ledger.total amount AND a missingZZ symbol?",
        "How does calculate_balance handle a ledger.total amount and a -ledger flag?",
        "How does calculate_balance handle a ledger.total amount in file:irrelevant.rs?",
    ] {
        let page = search(query, &files);
        assert!(!page.contains("abs(value)"), "{page}");
    }
}

#[test]
fn last_return_after_a_guard_survives_compaction() {
    let code = format!(
        "package thing\nfunc Allowed(n int) bool {{\n{}    if n == MaxSlots {{\n        log(n)\n        grant(n)\n        authorize(n)\n        return true\n    }}\n    return false\n}}\n",
        "    ping()\n".repeat(42)
    );
    let page = search("MaxSlots", &[("main.go", &code)]);
    assert!(
        page.contains("return true") && page.contains("return false"),
        "{page}"
    );
    assert!(page.matches("ping()").count() < 42);
}

#[test]
fn an_imported_instance_can_show_selected_methods_of_a_large_class() {
    let archive = format!(
        "class Archive:\n    def __init__(self, path):\n        self.prefix = path + '.new'\n\n    def write_items(self, entries):\n        self.entries = sorted(entries)\n\n{}",
        "    extra = 5\n".repeat(60)
    );
    for call in [
        "with Archive(path) as store:\n        store.write_items(entries)",
        "store = Archive(path)\n    store.write_items(entries)",
        "if (store := Archive(path)):\n        store.write_items(entries)",
        "store = Archive(\n        path\n    )\n    store.write_items(entries)",
    ] {
        let loader =
            format!("from archive import Archive\n\ndef save_batch(path, entries):\n    {call}\n");
        let page = search(
            "save_batch entries Archive",
            &[("save.py", &loader), ("archive.py", &archive)],
        );
        assert!(
            page.contains("self.prefix =") && page.contains("sorted(entries)"),
            "{page}"
        );
        assert!(!page.contains("extra = 5"), "{page}");
        let shadowed = loader.replace("path, entries", "path, entries, Archive");
        let page = search(
            "save_batch entries Archive",
            &[("save.py", &shadowed), ("archive.py", &archive)],
        );
        assert!(!page.contains("self.prefix ="), "{page}");
    }
    for call in [
        "_ = Archive(path)",
        "self.x = Archive(path)",
        "store = Archive(path)\n    store = other\n    store.write_items(entries)",
        "store = Archive(path)\n    print(f'{(store := other)}')\n    store.write_items(entries)",
        "def inner():\n        store = Archive(path)\n    store.write_items(entries)",
        "if entries:\n        store = Archive(path)\n    else:\n        store.write_items(entries)",
        "store = Archive(path)\n    store.entries = entries",
    ] {
        let loader =
            format!("from archive import Archive\n\ndef save_batch(path, entries):\n    {call}\n");
        let page = search(
            "save_batch entries Archive",
            &[("save.py", &loader), ("archive.py", &archive)],
        );
        assert!(!page.contains("self.prefix ="), "{call}\n{page}");
    }
}

#[test]
fn only_a_visible_local_receiver_justifies_members_of_a_large_esm_class() {
    let archive = format!(
        "export class Archive {{\n  constructor(path) {{ this.prefix = path + '.new'; }}\n  write_items(entries) {{ this.entries = entries.sort(); }}\n{}}}\n",
        "  extra = 5;\n".repeat(60)
    );
    for ext in ["js", "ts"] {
        for (call, visible) in [
            (
                "const store = new Archive(path); store.write_items(entries);",
                true,
            ),
            (
                "let store; store = new Archive(path); store.write_items(entries);",
                true,
            ),
            ("const store = new Archive(path);", false),
            (
                "let store = new Archive(path); ({store} = entries); store.write_items(entries);",
                false,
            ),
            (
                "let store = new Archive(path); store.entries = entries;",
                false,
            ),
        ] {
            let loader = format!("import {{ Archive }} from './archive';\nexport function save_batch(path, entries) {{\n  {call}\n}}\n");
            let page = search(
                "save_batch entries Archive",
                &[
                    (&format!("save.{ext}"), &loader),
                    (&format!("archive.{ext}"), &archive),
                ],
            );
            assert_eq!(
                page.contains("this.prefix ="),
                visible,
                "{ext} {call}\n{page}"
            );
            assert_eq!(
                page.contains("entries.sort()"),
                visible,
                "{ext} {call}\n{page}"
            );
        }
    }
}
