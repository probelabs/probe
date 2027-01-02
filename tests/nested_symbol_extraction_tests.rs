use anyhow::Result;
use std::fs;
use std::path::PathBuf;

#[test]
fn test_nested_symbol_extraction() -> Result<()> {
    // Create a temporary test file with nested symbols
    let test_content = r#"
struct ProbeAgentServer {
    client: Client,
    config: Config,
}

impl ProbeAgentServer {
    pub fn new(client: Client, config: Config) -> Self {
        Self { client, config }
    }

    pub fn setupToolHandlers(&self) {
        // Setup tool handlers
        println!("Setting up tool handlers");

        // Register search handler
        self.register_handler("search", |params| {
            // Search implementation
        });
    }

    fn register_handler(&self, name: &str, handler: impl Fn(&str)) {
        // Register handler implementation
    }
}
"#;

    // Write the test content to a temporary file
    let temp_dir = tempfile::tempdir()?;
    let file_path = temp_dir.path().join("test_nested_symbols.rs");
    fs::write(&file_path, test_content)?;

    // Test extracting the nested symbol
    let result = extract_nested_symbol(&file_path, "ProbeAgentServer.setupToolHandlers")?;

    // Verify the result contains the setupToolHandlers method
    assert!(result.contains("pub fn setupToolHandlers"));
    assert!(result.contains("Setting up tool handlers"));

    // Clean up
    temp_dir.close()?;

    Ok(())
}

// Helper function to extract a nested symbol from a file
fn extract_nested_symbol(path: &PathBuf, symbol: &str) -> Result<String> {
    // Read the file content
    let content = fs::read_to_string(path)?;

    // Call the symbol finder function
    let result = probe_code::extract::symbol_finder::find_symbol_in_file(
        path, symbol, &content, true, // allow_tests
        0,    // context_lines
    )?;

    Ok(result.code)
}

#[test]
fn test_simple_symbol_extraction() -> Result<()> {
    // Create a temporary test file with a simple symbol
    let test_content = r#"
struct Config {
    pub path: String,
    pub timeout: u64,
}

impl Config {
    pub fn new(path: String, timeout: u64) -> Self {
        Self { path, timeout }
    }
}
"#;

    // Write the test content to a temporary file
    let temp_dir = tempfile::tempdir()?;
    let file_path = temp_dir.path().join("test_simple_symbol.rs");
    fs::write(&file_path, test_content)?;

    // Test extracting a simple symbol
    let result = extract_nested_symbol(&file_path, "Config")?;

    // Verify the result contains the Config struct
    assert!(result.contains("struct Config"));
    assert!(result.contains("pub path: String"));

    // Clean up
    temp_dir.close()?;

    Ok(())
}

#[test]
fn declarators_distinguish_names_from_types_and_preserve_local_definitions() -> Result<()> {
    let c = r#"struct Header { int version; } *encode(int value) {
    struct Local { int offset; };
    return 0;
}
int parse(void) {
    struct Local { int id; };
    return 1;
}
int (*choose(void))(void) { return parse; }
"#;
    let lookup = |name: &str| {
        probe_code::extract::symbol_finder::find_all_symbols_in_file(
            std::path::Path::new("document.c"),
            name,
            c,
            true,
            0,
        )
    };
    assert!(lookup("Header")?
        .iter()
        .any(|r| r.node_type == "struct_specifier"));
    assert!(lookup("encode")?[0].code.contains("return 0;"));
    assert!(lookup("choose")?[0].code.contains("return parse;"));
    assert_eq!(lookup("encode.Local")?[0].lines, (2, 2));
    assert_eq!(lookup("parse.Local")?[0].lines, (6, 6));
    Ok(())
}

#[test]
fn method_selectors_honor_lexical_owners_and_collect_overloads() -> Result<()> {
    let cpp = r#"// Do not mistake this mention of Table::get for its definition.
namespace store {
struct Table { int get(); int get(int); };
int Table::get() { return 1; }
int Table::get(int index) { return index; }
namespace detail {
    struct Table { int get() { return 2; } };
}
int local() {
    struct Table { int get() { return 3; } };
    return Table{}.get();
}
}
namespace io::v1 {
inline namespace current {
template<class T> struct Box { T *ptr(); };
template<class T> T *Box<T>::ptr() { return nullptr; }
}
}
"#;
    let definitions = |name: &str| -> Result<Vec<usize>> {
        let found = probe_code::extract::symbol_finder::find_all_symbols_in_file(
            std::path::Path::new("record.cpp"),
            name,
            cpp,
            true,
            0,
        )?;
        let mut rows: Vec<_> = found
            .iter()
            .filter(|r| r.node_type == "function_definition")
            .map(|r| r.lines.0)
            .collect();
        rows.sort_unstable();
        Ok(rows)
    };
    assert_eq!(definitions("get")?, [4, 5, 7, 10]);
    assert_eq!(definitions("store.Table.get")?, [4, 5]);
    assert_eq!(definitions("detail.Table.get")?, [7]);
    assert_eq!(definitions("store.local.Table.get")?, [10]);
    assert!(definitions("missing.Table.get")?.is_empty());
    assert_eq!(definitions("io.v1.Box.ptr")?, [17]);
    assert_eq!(definitions("io.v1.current.Box.ptr")?, [17]);
    Ok(())
}

#[test]
fn cpp_specializations_and_repeated_scope_names() -> Result<()> {
    let cpp = r#"namespace app {
namespace v1 { inline namespace v1 {
int get() { return 42; }
}}
}
namespace io::inline v1 {
namespace types { struct Tag {}; }
template<class T> struct Box;
template<> struct Box<types::Tag> { int read() { return 4; } };
}
struct Entry { Entry(); };
Entry::Entry() {
    struct Local { int value; };
}
"#;
    let lookup = |name: &str| {
        probe_code::extract::symbol_finder::find_all_symbols_in_file(
            std::path::Path::new("scopes.cpp"),
            name,
            cpp,
            true,
            0,
        )
    };
    for (name, line) in [
        ("app.v1.get", 3),
        ("app.v1.v1.get", 3),
        ("io.v1.Box.read", 9),
        ("io.Box.read", 9),
    ] {
        let found = lookup(name)?;
        assert_eq!(found.len(), 1, "{name}");
        assert_eq!(found[0].node_type, "function_definition");
        assert_eq!(found[0].lines.0, line);
    }
    assert!(lookup("app.get")?
        .iter()
        .all(|r| r.node_type != "function_definition"));
    assert_eq!(
        lookup("Entry.Entry.Local")?[0].node_type,
        "struct_specifier"
    );
    Ok(())
}

#[test]
fn extraction_hints_only_group_repeated_names_in_the_same_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("items.py"),
        "class First:\n    def read(self): return 1\nclass Second:\n    def read(self): return 2\ndef write(): pass\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("more.py"), "def read(): return 3\n").unwrap();

    let extract = |targets: &[&str], format: &str| {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(dir.path())
            .env("NO_COLOR", "1")
            .args(["extract", "--format", format])
            .args(targets)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let unique = ["items.py#First.read", "more.py#read", "items.py#write"];
    assert!(!extract(&unique, "markdown").contains("Note: Found"));
    let mixed = ["items.py#write", "items.py#read", "more.py#read"];
    for format in ["markdown", "plain"] {
        let text = extract(&mixed, format);
        assert_eq!(text.matches("Note: Found").count(), 1);
        assert!(text.contains("2 symbols named \"read\" in items.py"));
        assert!(text.contains("file:line"));
        let first = text
            .find("First.read (function_definition, line 2)")
            .unwrap();
        let second = text
            .find("Second.read (function_definition, line 4)")
            .unwrap();
        assert!(first < second);
    }
    let json: serde_json::Value = serde_json::from_str(&extract(&mixed, "json")).unwrap();
    assert_eq!(json["results"].as_array().unwrap().len(), 4);
}

#[test]
fn xml_extraction_preserves_cdata_terminators() -> Result<()> {
    let code = "fn marker() -> &'static str { \"]]> & ]]> 雪\" }";
    let results = probe_code::extract::symbol_finder::find_all_symbols_in_file(
        std::path::Path::new("edge & case.rs"),
        "marker",
        code,
        true,
        0,
    )?;
    let response = probe_code::extract::format_extraction_results(
        &results,
        "xml",
        Some(code),
        Some(code),
        Some(code),
        false,
    )?;
    let doc = roxmltree::Document::parse(&response)?;
    for tag in [
        "code",
        "original_input",
        "system_prompt",
        "user_instructions",
    ] {
        let element = doc.descendants().find(|n| n.has_tag_name(tag)).unwrap();
        let text: String = element.children().filter_map(|n| n.text()).collect();
        assert_eq!(text, code, "{tag}");
    }
    Ok(())
}

#[test]
fn markdown_extraction_keeps_nested_fences_inside_one_block() -> Result<()> {
    let code = "fn sample() { /*\n```rust\n```\n  ````  \n*/ }";
    let results = probe_code::extract::symbol_finder::find_all_symbols_in_file(
        std::path::Path::new("examples.rs"),
        "sample",
        code,
        true,
        0,
    )?;
    let text = probe_code::extract::format_extraction_results(
        &results, "markdown", None, None, None, false,
    )?;
    assert!(
        text.contains(&format!("`````rust\n{code}\n`````\n")),
        "{text}"
    );
    Ok(())
}
