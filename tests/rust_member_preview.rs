//! A same-file inherent method can be previewed without resolving a call.
use std::{fs, process::Command};

fn query(source: &str, other: &str, flags: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("ledger.rs"), source).unwrap();
    if !other.is_empty() {
        fs::write(dir.path().join("other.rs"), other).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("PROBE_SESSION_ID")
        .args(["search", "Ledger::record", "."])
        .args(flags)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

const LEDGER: &str = r#"
#[derive(Default)]
struct Ledger;
trait Journal { fn record(&mut self) -> usize; }
impl Journal for Ledger {
    fn record(&mut self) -> usize { 7219 }
}
impl Ledger {
    pub fn record(&mut self) -> usize { 3157 }
}
"#;

#[test]
fn preview_only_the_inherent_method_even_with_other_receiver_types() {
    let src = format!(
        "{LEDGER}
        struct Counter;
        impl Counter {{ fn record(&mut self) -> usize {{ 5014 }} }}
        trait Recorder {{ fn record(&mut self) -> usize; }}
        impl Recorder for Ledger {{
            fn record(&mut self) -> usize {{ 8912 }}
        }}"
    );
    for source in [LEDGER, &src] {
        let text = query(source, "", &["--max-results", "1"]);
        assert_eq!(text.matches("owner unverified").count(), 1, "{text}");
        assert!(text.contains("3157"), "{text}");
        for excluded in ["7219", "5014", "8912", "Implementation"] {
            assert!(!text.contains(excluded), "{text}");
        }
    }
    for flags in [&["--exact"][..], &["--max-tokens", "2"]] {
        let text = query(LEDGER, "", flags);
        assert!(
            !text.contains("owner unverified") && !text.contains("3157"),
            "{text}"
        );
    }
}

#[test]
fn hidden_or_competing_declarations_prevent_a_single_preview() {
    let duplicate = "impl Ledger { fn record(&mut self) -> usize { 3001 } }";
    for extra in [
        duplicate.to_owned(),
        format!("#[cfg(test)]\n{duplicate}"),
        format!("mod nested {{ use super::Ledger; {duplicate} }}"),
        duplicate.replace("Ledger", "other::Ledger"),
        duplicate.replace("Ledger", "Ledger<u32>"),
        duplicate.replace("record", "r#record"),
        "impl Ledger { const record: usize = 1; }".to_owned(),
        "impl Ledger { extra_methods!(); }".to_owned(),
        "type Alias = Ledger; impl Alias { fn record(&mut self) {} }".to_owned(),
        "impl Ledger { fn record(".to_owned(),
    ] {
        let text = query(&format!("{LEDGER}\n{extra}"), "", &[]);
        assert!(
            !text.contains("owner unverified") && !text.contains("Implementation"),
            "{extra}: {text}"
        );
    }
    let text = query(LEDGER, duplicate, &[]);
    assert!(
        !text.contains("owner unverified") && !text.contains("Implementation"),
        "{text}"
    );
}

#[test]
fn reject_conditional_or_incompatible_impls_and_traits_only() {
    for changed in [
        LEDGER.replace("struct Ledger;", "type Ledger = Other;"),
        LEDGER.replace("struct Ledger;", "#[r#cfg(unix)]\nstruct Ledger;"),
        LEDGER.replace("impl Ledger", "#[cfg(unix)]\nimpl Ledger"),
        LEDGER.replace("pub fn record", "#[cfg(unix)]\n#[inline]\npub fn record"),
        LEDGER.replace("impl Journal", "#[cfg(unix)]\nimpl Journal"),
        LEDGER.replace("impl Journal", "impl<Ledger> Journal"),
        LEDGER.replace("impl Journal", "impl other::Journal"),
        LEDGER.replace("impl Journal", "impl Journal<u32>"),
        LEDGER.replace("pub fn record(&mut self)", "pub fn record(&self)"),
        LEDGER.replace("impl Ledger", "impl Recorder for Ledger"),
    ] {
        let text = query(&changed, "", &[]);
        assert!(
            !text.contains("owner unverified") && !text.contains("Implementation"),
            "{changed}: {text}"
        );
    }
}
