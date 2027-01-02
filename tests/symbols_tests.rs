use probe_code::extract::symbols::extract_symbols;
use probe_code::search::{perform_probe, SearchOptions};
use std::{fs, path::Path, process::Command};
use tempfile::tempdir;

fn cli_symbols(file: &Path) -> Vec<serde_json::Value> {
    let result = Command::new(env!("CARGO_BIN_EXE_probe"))
        .args(["symbols", "--format", "json"])
        .arg(file)
        .output()
        .expect("Run the symbols command");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let mut files: Vec<serde_json::Value> = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(files.len(), 1);
    files.remove(0)["symbols"].as_array().unwrap().to_owned()
}

#[test]
fn test_extract_symbols_with_rust_code() {
    let temp_dir = tempdir().expect("Failed to create temp dir");
    let test_file = temp_dir.path().join("test.rs");

    let rust_code = r#"
pub struct User {
    pub name: String,
    pub age: u32,
}

impl User {
    pub fn new(name: String, age: u32) -> Self {
        Self { name, age }
    }

    pub fn greet(&self) -> String {
        format!("Hello, I'm {}", self.name)
    }
}

pub fn main() {
    let user = User::new("Alice".to_string(), 30);
    println!("{}", user.greet());
}

pub const MAX_USERS: usize = 1000;
"#;

    fs::write(&test_file, rust_code).expect("Failed to write test file");

    let symbols = extract_symbols(&test_file, false).expect("Symbol extraction should succeed");
    let signatures: Vec<_> = symbols
        .symbols
        .iter()
        .map(|symbol| symbol.signature.as_str())
        .collect();

    assert!(
        signatures.iter().any(|sig| sig.contains("struct User")),
        "Should extract Rust struct signatures: {signatures:?}"
    );
    assert!(
        signatures.iter().any(|sig| sig.contains("impl User")),
        "Should extract Rust impl signatures: {signatures:?}"
    );
    assert!(
        signatures.iter().any(|sig| sig.contains("pub fn main()")),
        "Should extract Rust function signatures: {signatures:?}"
    );
    assert!(
        signatures.iter().any(|sig| sig.contains("MAX_USERS")),
        "Should extract Rust constant signatures: {signatures:?}"
    );

    // Search identifies the matched declaration and symbols lists the entire file.
    let options = SearchOptions {
        path: temp_dir.path(),
        queries: &["main".to_string()],
        files_only: false,
        custom_ignores: &[],
        exclude_filenames: false,
        reranker: "bm25",
        frequency_search: true,
        exact: false,
        language: None,
        max_results: Some(10),
        max_bytes: None,
        max_tokens: None,
        allow_tests: false,
        no_merge: false,
        merge_threshold: None,
        lsp: false,
        dry_run: false,
        session: None,
        timeout: 30,
        question: None,
        no_gitignore: true,
    };

    let results = perform_probe(&options).expect("Search should succeed");

    // Verify we got results
    assert!(!results.results.is_empty(), "Should find symbol matches");

    assert!(results
        .results
        .iter()
        .any(|r| r.symbol_signature.as_deref() == Some("pub fn main()")));

    let listing = cli_symbols(&test_file);
    assert!(listing
        .iter()
        .any(|s| s["name"] == "main" && s["signature"] == "pub fn main()"));
    assert!(listing
        .iter()
        .any(|s| s["name"] == "MAX_USERS" && s["signature"] == "pub const MAX_USERS: usize"));
}

#[test]
fn test_extract_symbols_with_python_code() {
    let temp_dir = tempdir().expect("Failed to create temp dir");
    let test_file = temp_dir.path().join("test.py");

    let python_code = r#"
class User:
    def __init__(self, name: str, age: int):
        self.name = name
        self.age = age

    def greet(self) -> str:
        return f"Hello, I'm {self.name}"

def create_user(name: str, age: int) -> User:
    return User(name, age)

async def async_function(data: list) -> dict:
    return {"length": len(data)}

MAX_USERS = 1000
add = lambda x, y: x + y
"#;

    fs::write(&test_file, python_code).expect("Failed to write test file");

    let symbols = extract_symbols(&test_file, false).expect("Symbol extraction should succeed");
    let signatures: Vec<_> = symbols
        .symbols
        .iter()
        .map(|symbol| symbol.signature.as_str())
        .collect();

    assert!(
        signatures.iter().any(|sig| sig.contains("class User")),
        "Should extract Python class signatures: {signatures:?}"
    );
    assert!(
        signatures
            .iter()
            .any(|sig| sig.contains("def create_user(")),
        "Should extract Python function signatures: {signatures:?}"
    );
    assert!(
        signatures
            .iter()
            .any(|sig| sig.contains("async def async_function(")),
        "Should extract Python async function signatures: {signatures:?}"
    );
    assert!(
        signatures.iter().any(|sig| sig.contains("MAX_USERS = ...")),
        "Should extract Python constant signatures: {signatures:?}"
    );
    assert!(
        !signatures.iter().any(|sig| sig.contains("lambda")),
        "Should not extract Python lambda assignments as symbols: {signatures:?}"
    );

    // Search identifies the matched declaration and symbols lists the entire file.
    let options = SearchOptions {
        path: temp_dir.path(),
        queries: &["create_user".to_string()],
        files_only: false,
        custom_ignores: &[],
        exclude_filenames: false,
        reranker: "bm25",
        frequency_search: true,
        exact: false,
        language: None,
        max_results: Some(10),
        max_bytes: None,
        max_tokens: None,
        allow_tests: false,
        no_merge: false,
        merge_threshold: None,
        lsp: false,
        dry_run: false,
        session: None,
        timeout: 30,
        question: None,
        no_gitignore: true,
    };

    let results = perform_probe(&options).expect("Search should succeed");

    // Verify we got results
    assert!(!results.results.is_empty(), "Should find symbol matches");

    assert!(results
        .results
        .iter()
        .any(|r| r.symbol_signature.as_deref()
            == Some("def create_user(name: str, age: int) -> User:")));

    let listing = cli_symbols(&test_file);
    assert!(listing.iter().any(|s| s["name"] == "create_user"
        && s["signature"] == "def create_user(name: str, age: int) -> User:"));
    assert!(listing.iter().any(|s| s["name"] == "async_function"
        && s["signature"] == "async def async_function(data: list) -> dict:"));
}
