//! Same-file support can cross an impl boundary or include a free item.
use std::{fs, process::Command};

const SOURCE: &str = r#"impl Pool {
    pub fn wait(&self) {
        self.token.inner.wait(None);
    }
    pub fn wait_timeout(&self, timeout: i32) -> bool {
        self.token.inner.wait(Some(timeout))
    }
    pub fn token(&self) -> Token {
        self.token.clone()
    }
}
pub struct Token {
    inner: Arc<Inner>,
}
impl Token {
    pub fn matches_pool(&self, pool: &Pool) -> bool {
        Arc::ptr_eq(&self.inner, &pool.token.inner)
    }
    pub fn same_pool(&self, other: &Token) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}
"#;

fn outline(source: &str, format: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("sample.rs"), source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args([
            "search",
            "How do the two token identity checks compare the inner field with a Pool versus another Token?",
            ".",
            "--max-tokens",
            "2000",
            "--session",
            "new",
            "--allow-tests",
            "--format",
            format,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn grouped_support_changes_owner_once_at_each_boundary() {
    for format in ["outline", "outline-xml"] {
        let page = outline(SOURCE, format);
        let (_, support) = page.split_once("Supporting context\n").expect(&page);
        assert_eq!(support.matches("In Pool\n").count(), 1, "{page}");
        let (pool, token) = support.split_once("In Token\n").expect(&page);
        assert!(
            pool.contains("fn wait(") && pool.contains("fn wait_timeout("),
            "{page}"
        );
        assert!(token.contains("fn same_pool("), "{page}");
    }
}

#[test]
fn an_unowned_item_ends_the_previous_owner() {
    let source = SOURCE.replace(
        "impl Token",
        "pub fn token_pool(token: &Token) -> bool {\n    token.inner.ready\n}\nimpl Token",
    );
    for format in ["outline", "outline-xml"] {
        let page = outline(&source, format);
        let (before, after) = page.split_once("pub struct Token").expect(&page);
        assert!(
            before.rfind("Supporting context").unwrap() > before.rfind("In Pool").unwrap(),
            "{page}"
        );
        assert!(after.contains("In Token\n"), "{page}");
    }
}
