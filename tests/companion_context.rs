use std::{fs, process::Command};

fn search(files: &[(&str, &str)], query: &str, args: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (path, code) in files {
        fs::write(dir.path().join(path), code).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", query, ".", "--format", "outline"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn visible_method_and_called_predicate_can_explain_an_owner_setting() {
    let code = r#"package output
type Renderer struct { quiet *bool }
var DefaultQuiet bool
func (r *Renderer) Print(text string) string {
    return r.render(text)
}
func (r *Renderer) render(s string) string {
    if r.useQuiet() {
        return ""
    }
    return r.mark(s)
}
func (r *Renderer) useQuiet() bool {
    if r.quiet != nil {
        return *r.quiet
    }
    return DefaultQuiet
}
"#;
    let files = [("render.go", code)];
    let query = "Renderer Print DefaultQuiet override";
    let out = search(&files, query, &[]);
    assert_eq!(out.matches("return DefaultQuiet").count(), 1, "{out}");
    let capped = search(&files, query, &["--max-results", "1"]);
    assert!(!capped.contains("return DefaultQuiet"), "{capped}");
}

fn long_delegate(body: &str, caller: &str, opts: &[&str]) -> String {
    let noise = (0..120)
        .map(|i| format!("        self.record_unrelated_detail_long({i});\n"))
        .collect::<String>();
    let source = format!(
        r#"struct Buffer;
impl Buffer {{
    pub fn occupied(&self) -> usize {{
        self.size
    }}
    pub fn free_space(&self) -> usize {{
        self.max - self.occupied()
    }}
    pub fn try_insert(&mut self, size: usize) -> bool {{
        let current = self.occupied();
        let available = self.free_space();
        if size == 0 || size < available {{
            self.mark();
            self.bump();
            self.remainder = current;

            return true;
        }}
        {caller}
    }}
    fn insert_inner(&mut self, size: usize, grow: bool) -> bool {{
        let occupied = self.len();
        if occupied > 0 {{
            {body}
        }}
{noise}
        true
    }}
}}"#
    );
    search(
        &[("store.rs", &source)],
        "Buffer try_insert free_space shrink",
        opts,
    )
}

#[test]
fn large_related_body_keeps_the_branch_and_its_effect() {
    let code="if self.free_space() >= size {\n                self.move_prefix();\n            } else if !grow {\n                return false;\n            }";
    let out = long_delegate(code, "self.insert_inner(size, false)", &[]);
    assert!(
        out.contains("self.move_prefix();") && out.contains("return false;"),
        "{out}"
    );
    assert!(
        !out.contains("self.record_unrelated_detail_long(88)") && out.contains("omitted"),
        "{out}"
    );
    let small = long_delegate(
        code,
        "self.insert_inner(size, false)",
        &["--max-results", "1"],
    );
    assert!(!small.contains("self.move_prefix();"), "{small}");
}

#[test]
fn do_not_follow_a_hidden_decision_or_a_different_receiver() {
    for (body, caller) in [
        (
            "// if self.free_space() > size\n            self.unrelated();",
            "self.insert_inner(size, false)",
        ),
        (
            "if self.free_space() > size { self.unrelated(); }",
            "other.insert_inner(size, false)",
        ),
        (
            "let cb = || { if self.free_space() > size { self.unrelated(); } };",
            "self.insert_inner(size, false)",
        ),
    ] {
        let out = long_delegate(body, caller, &[]);
        assert!(!out.contains("self.unrelated();"), "{out}");
    }
}

#[test]
fn requested_sibling_consumer_requires_the_visible_nested_field_path() {
    let src = r#"struct Options { max_rows: usize }
pub struct Builder { config: Options }
struct Cursor { config: Options, offset: usize }
struct Other { history: Options, offset: usize }
impl Builder {
    pub fn max_rows(mut self, rows: usize) -> Self {
        self.config.max_rows = rows;
        self
    }
}
impl Iterator for Cursor {
    type Item = usize;
    fn next(&mut self) -> Option<usize> {
        if self.offset > self.config.max_rows {
            self.close_limit();
            return None;
        }
        Some(self.offset)
    }
}
impl Iterator for Other {
    type Item = usize;
    fn next(&mut self) -> Option<usize> {
        if self.offset > self.history.max_rows {
            self.close_history();
            return None;
        }
        Some(self.offset)
    }
}"#;
    let out = search(&[("scan.rs", src)], "Builder max_rows next", &[]);
    assert!(out.contains("self.close_limit()"), "{out}");
    assert!(!out.contains("self.close_history()"), "{out}");
    let unrelated = src.replace(
        "Cursor { config: Options",
        "Cursor { config: DifferentOptions",
    );
    let out = search(&[("scan.rs", &unrelated)], "Builder max_rows next", &[]);
    assert!(!out.contains("self.close_limit()"), "{out}");
}

#[test]
fn named_methods_recover_a_signature_only_alternative() {
    let src = r#"struct Accumulator { value: usize }
impl Accumulator {
    pub fn update_value(&mut self, item: usize) {
        self.value += item;
    }
    pub fn combine_value(&mut self, other: &Self) {
        self.value += other.value;
    }
    pub fn reset(&mut self) {
        self.value = 0;
    }
}"#;
    let files = [("model.rs", src)];
    let query = "Accumulator update_value combine_value reset";
    let out = search(&files, query, &[]);
    assert_eq!(
        out.matches("self.value += other.value;").count(),
        1,
        "{out}"
    );
    assert_eq!(out.matches("self.value = 0;").count(), 1, "{out}");
    let limited = search(&files, query, &["--max-results", "1"]);
    assert!(!limited.contains("self.value += other.value;"), "{limited}");
}

#[test]
fn class_fields_keep_their_private_names() {
    let src = r#"class StreamReader {
    #scheduleRetry = () => {
        if (this.readyState) return;
        this.timer = schedule(this.#retryNow);
    }
    #retryNow = () => {
        this.readyState = false;
        this.restartConnection();
    }
}"#;
    for file in ["stream.ts", "stream.js"] {
        let out = search(
            &[(file, src)],
            "StreamReader scheduleRetry retryNow readyState",
            &[],
        );
        assert!(out.contains("#scheduleRetry = () => {"), "{file} {out}");
        assert!(out.contains("#retryNow = () => {"), "{file} {out}");
        assert_eq!(
            out.matches("this.restartConnection();").count(),
            1,
            "{file} {out}"
        );
    }
}
