//! Keep the evidence requested by the caller when considering related definitions.
use std::{fs, process::Command};

fn search(query: &str, files: &[(&str, &str)]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (name, src) in files {
        let path = dir.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, src).unwrap();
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
fn discarded_initializer_keeps_the_requested_validation_body() {
    let src = r#"package storage

type Data struct { limit int }
func BuildStorage(capacity int) int {
    _ = Data{limit: capacity}
    return validateLimit(capacity)
}

func validateLimit(capacity int) int {
    if capacity > 9999 {
        return 9999
    }
    return capacity
}
func (d Data) maxStorage() int {
    return d.limit
}
func (d Data) readStorage() int {
    return d.limit + d.maxStorage()
}
func (d Data) editStorage() int {
    return d.limit - d.maxStorage()
}
"#;
    let page = search(
        "BuildStorage validateLimit capacity",
        &[("storage.go", src)],
    );
    assert!(page.contains("return 9999"), "{page}");
    assert!(!page.contains("func (d Data) readStorage"), "{page}");
}

#[test]
fn returning_factory_is_never_its_own_related_result() {
    let src = r#"package storage
type Data struct { limit int }
func (d Data) BuildStorage(capacity int) Data {
    return Data{limit: d.limit + d.maxStorage() + capacity}
}
func (d Data) maxStorage() int {
    return d.limit
}
func (d Data) readStorage() int {
    return d.limit + d.maxStorage()
}
"#;
    let page = search("BuildStorage capacity maximum", &[("storage.go", src)]);
    assert_eq!(
        page.matches("func (d Data) BuildStorage(").count(),
        1,
        "{page}"
    );
}

#[test]
fn same_named_methods_in_a_matching_file_preserve_the_requested_condition() {
    let cache = r#"package storage

type Cache struct { nums []int }
func (q *Cache) First() int {
    return q.storageStart()
}
func (q *Cache) Last() int {
    return q.storageEnd()
}

func (q *Cache) storageStart() int {
    return q.nums[0]
}
func (q *Cache) storageEnd() int {
    return q.nums[len(q.nums)-1]
}
"#;
    let strict = r#"package storage

type Strict struct { items []int; empty int }
// First returns the first item, or the empty marker after removing the last item.
func (q *Strict) First() int {
    if len(q.items)==0 { return q.empty }
    return q.items[0]
}
// Last returns the last item, or the empty marker before the first insertion.
func (q *Strict) Last() int {
    if len(q.items)==0 { return q.empty }
    return q.items[len(q.items)-1]
}
"#;
    let page = search(
        "First Last storage empty",
        &[("storage.go", cache), ("options.go", strict)],
    );
    assert!(page.contains("return q.empty"), "{page}");
}

#[test]
fn type_name_prefix_does_not_bind_another_packages_method() {
    let view = r#"package view
type TimeSeriesView struct { rows []int }
func OpenTimeSeries(t TimeSeriesView) TimeSeriesView {
    return t
}
"#;
    let other = r#"package other
type TimeSeries struct { values []int }
func (s TimeSeries) Read() int {
    return s.values[0]
}
"#;
    let page = search(
        "OpenTimeSeries Read rows",
        &[("view/io.go", view), ("other/schema.go", other)],
    );
    assert!(page.contains("func OpenTimeSeries("), "{page}");
    assert!(!page.contains("return s.values[0]"), "{page}");
}
