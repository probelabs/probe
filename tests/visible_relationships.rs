//! Integration tests for syntax-supported additions to the default outline.
use std::process::Command;

fn search(query: &str, files: &[(&str, &str)], flags: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (name, code) in files {
        std::fs::write(dir.path().join(name), code).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env("HOME", dir.path())
        .args(["search", query, "."])
        .args(flags)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn local_constructor_may_suggest_a_method_but_an_injected_constructor_must_not() {
    let gap = "\n".repeat(32);
    for (query,file,src,param) in [
        ("Document resource_path","a.py",format!("class Storage:\n    def get(self, obj):\n        path = obj\n        return 'OWNER_EVIDENCE'\n{gap}class Document:\n    def resource_path(selfPARAM):\n        backend = Storage()\n        return backend.get(self)\n"),", Storage"),
        ("Document resourcePath","a.js",format!("class Storage {{\n    get(x) {{\n        const path = x;\n        return 'OWNER_EVIDENCE'\n    }}\n}}\n{gap}class Document {{\n    resourcePath(PARAM) {{\n        const backend = new Storage();\n        return backend.get(this)\n    }}\n}}\n"),"Storage")
    ]{
        let local=src.replace("PARAM","");
        let out=search(query,&[(file,&local)],&[]);
        assert!(out.contains("OWNER_EVIDENCE") && out.contains("Related definition") && !out.contains("called from"),"{out}");
        let injected=search(query,&[(file,&src.replace("PARAM",param))],&[]);
        assert!(!injected.contains("OWNER_EVIDENCE"),"{injected}");
        let limited=search(query,&[(file,&local)],&["--max-results","1"]);
        assert!(!limited.contains("OWNER_EVIDENCE"),"{limited}");
    }
}

#[test]
fn interface_assertion_requires_matching_parameters_and_result() {
    let caller="package p\nfunc DecodeFrame(blob any, piece []byte) int {\n if r, ok := blob.(interface {\n   ReadPacket(piece []byte) int\n }); ok {\n   return r.ReadPacket(piece)\n }\n return -1\n}\n";
    for (method, want) in [
        (
            "ReadPacket(piece []byte) int {\n    return len(piece)\n}",
            true,
        ),
        (
            "ReadPacket(piece int, x string) int {\n    return piece\n}",
            false,
        ),
        (
            "ReadPacket(piece []byte) string {\n    return string(piece)\n}",
            false,
        ),
    ] {
        let other = format!("package p\ntype Other struct {{}}\nfunc (o *Other) {method}\n");
        let out = search(
            "DecodeFrame piece",
            &[("caller.go", caller), ("other.go", &other)],
            &[],
        );
        assert_eq!(out.contains("func (o *Other)"), want, "{out}");
    }
}

#[test]
fn visible_data_arguments_keep_line_boundaries_and_shadowing() {
    for (tail, param, want) in [
        ("", "", true),
        ("; unrelated = 'NOISE'", "", false),
        ("", ", colors", false),
    ] {
        let source=format!("colors = {{'red': 391}}{tail}{}def paint_item(item{param}):\n    return invoke(item, colors)\n","\n".repeat(35));
        let out = search("paint_item item", &[("a.py", &source)], &[]);
        assert_eq!(out.contains("391"), want, "{out}");
        assert!(!out.contains("NOISE"), "{out}");
    }
}

#[test]
fn returned_type_can_expose_its_mutating_operation() {
    for (mutability, want) in [("mut ", true), ("", false)] {
        let code=format!("struct WorkItem {{ data:u64 }}\nfn load_item(value:u64)->WorkItem {{\n    WorkItem {{ data:value }}\n}}\n{}impl Process for WorkItem {{\n{}    fn apply(&{mutability}self)->u64 {{\n        let item=self.data;\n        item + 5999\n    }}\n}}\n","\n".repeat(45),"\n".repeat(32));
        let out = search("load_item WorkItem", &[("items.rs", &code)], &[]);
        assert_eq!(out.contains("5999"), want, "{out}");
    }
}

#[test]
fn a_naming_clause_or_followup_instruction_does_not_hide_the_question() {
    let files = [
        ("cache.py", "def fetch_rows(data):\n    return data[:12]\n\ndef first_row(rows):\n    return rows[0] if rows else 83017\n"),
        ("other.py", "def preamble(x):\n    return fetch_rows(x) or 99137\n"),
    ];
    for query in [
        "I have an item called blue. What happens when fetch_rows and first_row see an empty page?",
        "I call fetch_rows and first_row. What happens with an empty page? Explain the order.",
    ] {
        let page = search(query, &files, &[]);
        assert!(
            page.contains("Implementation") && page.contains("83017"),
            "{page}"
        );
        assert!(!page.contains("99137"), "{page}");
    }
    for query in [
        "Is a method called before fetch_rows?",
        "Is the fetch_rows called twice?",
        "Where is fetch_rows called from?",
    ] {
        let page = search(query, &files, &[]);
        assert!(page.contains("99137"), "{page}");
    }
}

#[test]
fn restore_a_missing_property_only_if_unique_and_not_replaced() {
    let gap = "\n".repeat(30);
    let query = "I start with an item from a text file. The item has a new file and a new note. Can I pass asText to readNote and keep the file note?";
    let source = format!(
        "exports.readItemFileNote = function(item, file, text) {{
  return item.file + text + file;
}}
exports.asItemFileText = function(item, file, note) {{
  return file + item.note + note;
}}
{gap}exports.readNote = function(x) {{
  return 38450 + x;
}}
{gap}Item.prototype.asText = function(x) {{
  return 82346 + x;
}}
"
    );
    for extra in [
        "",
        "Item.prototype.asText = another;",
        "Item.prototype['asText'] = other;",
        "Item.prototype.asText = function() { return 123; };",
    ] {
        let src = format!("{source}{extra}\n");
        let page = search(query, &[("a.js", &src)], &[]);
        assert_eq!(page.matches("38450").count(), 1, "{page}");
        assert_eq!(
            page.matches("82346").count(),
            usize::from(extra.is_empty()),
            "{page}"
        );
    }
}

#[test]
fn only_an_unshadowed_pattern_can_support_a_visible_test() {
    for (declaration, local, expected) in [
        ("var regex = /base/;", "", true),
        (
            "var regex = /base/;\nif (cfg) {var regex = /override/;}",
            "",
            false,
        ),
        (
            "var regex = /base/;\nfunction other(regex) {regex=0;}",
            "",
            true,
        ),
        ("const regex = /base/; // note", "", true),
        (
            "var regex = /base/;",
            "class regex { static test(v) {return true} }",
            false,
        ),
        ("var regex = /base/;", "const regex = other;", false),
        (
            "var regex = /base/;\nif (cfg) { regex = override; }",
            "",
            false,
        ),
        (
            "var regex = /base/;\nif (cfg) { ({regex} = override); }",
            "",
            false,
        ),
        ("var regex = /base/, extra = 1;", "", false),
        ("var regex = '/base/';", "", false),
    ] {
        let src=format!("{declaration}\n{}function readHeader(str) {{\n return checkFormat(str);\n}}\nfunction checkFormat(arg) {{\n {local}\n if (regex.test(arg)) return true;\n return false;\n}}\n","\n".repeat(36));
        let query = "How does readHeader check the format?";
        let files = &[("header.js", src.as_str())];
        let out = search(query, files, &["--format", "outline"]);
        assert!(out.contains("regex.test"), "{out}");
        assert_eq!(
            out.contains("/base/"),
            expected,
            "{declaration} {local} {out}"
        );
        if expected {
            let limited = search(query, files, &["--max-results", "1", "--format", "outline"]);
            assert!(!limited.contains("/base/"), "{limited}");
        }
    }
}
