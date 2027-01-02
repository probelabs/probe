use super::opening;
use std::path::Path;

fn extra(file: &str, src: &str, lines: &[usize]) -> Vec<usize> {
    let seen = lines.iter().copied().collect();
    opening(
        Path::new(file),
        src,
        &["collect".into(), "publish".into()],
        &seen,
        &seen,
    )
    .extra
    .into_iter()
    .flatten()
    .collect()
}

#[test]
fn repeated_update_requires_a_visible_assignment_to_its_input() {
    let src = "def fold(value):
    return value.strip()
def collect(item):
    item = fold(item)
    return fold(item)
def publish(item):
    return item";
    assert_eq!(extra("notes.py", src, &[3, 4, 5, 6]), [1, 2]);
    for lines in [&[3, 5, 6][..], &[3, 6], &[1, 3, 4, 5, 6]] {
        assert!(extra("notes.py", src, lines).is_empty(), "{lines:?}");
    }
    for changed in [
        src.replace("collect(item)", "collect(item, fold)"),
        src.replace("item = fold", "other = fold"),
        src.replace("return fold(item)", "return item"),
        src.replace("fold(item)", "other.fold(item)"),
    ] {
        assert!(
            extra("notes.py", &changed, &[3, 4, 5, 6]).is_empty(),
            "{changed}"
        );
    }
}

#[test]
fn indirect_update_needs_the_direct_call_to_be_visible() {
    let src = "function trim(x) {
    return x.slice(1);
}
function collect(x) {
    return prepare(x);
}
function prepare(x) {
    x = trim(x);
    return trim(x);
}
function publish() {}";
    assert_eq!(extra("edits.js", src, &[4, 5, 7, 8, 9, 11]), [1, 2, 3]);
    assert!(extra("edits.js", src, &[4, 7, 8, 9, 11]).is_empty());
    let unrelated = src.replace("return prepare(x)", "return x");
    assert!(extra("edits.js", &unrelated, &[4, 5, 7, 8, 9, 11]).is_empty());
}

#[test]
fn a_consumer_of_two_results_differs_from_logging_the_same_result_twice() {
    let src = "def record(item):
    print(item)
def collect():
    return 'a'
def publish():
    return 'b'
def run():
    first = collect()
    second = publish()
    record(first)
    record(second)";
    let visible = [3, 5, 7, 8, 9, 10, 11];
    assert_eq!(extra("events.py", src, &visible), [1, 2]);
    assert!(extra("events.py", src, &[3, 5, 7, 8, 9]).is_empty());
    for changed in [
        src.replace("def run()", "def run(collect, publish)"),
        src.replace("first = collect()", "first = collect(); first = other"),
        src.replace("record(second)", "record(first)"),
        src.replace("second = publish()", "second = publish(); first = None"),
        src.replace("record(first)", "record('begin')")
            .replace("record(second)", "record('end')"),
    ] {
        assert!(
            extra("events.py", &changed, &visible).is_empty(),
            "{changed}"
        );
    }
}

#[test]
fn module_initializers_require_two_visible_assignments_and_a_requested_binding() {
    let src = "function build(n) {
    return {size: n};
}
const collect = build(3);
const defaults = build(8);
function publish() {}";
    assert_eq!(extra("sizes.js", src, &[4, 5, 6]), [1, 2, 3]);
    assert!(extra("sizes.js", src, &[4, 6]).is_empty());
    for changed in [
        src.replace("const defaults = ", ""),
        src.replace("const collect", "const unused"),
    ] {
        assert!(
            extra("sizes.js", &changed, &[4, 5, 6]).is_empty(),
            "{changed}"
        );
    }
}

#[test]
fn a_test_only_helper_must_stay_out_of_the_opening() {
    let src = "fn bump(x: i32) -> i32 {
    x + 1
}
fn collect(mut x: i32) -> i32 {
    x = bump(x);
    bump(x)
}
fn publish() {}";
    assert_eq!(extra("amount.rs", src, &[4, 5, 6, 8]), [1, 2, 3]);
    let conditional = format!("#[cfg(test)]\n{src}");
    assert!(extra("amount.rs", &conditional, &[5, 6, 7, 9]).is_empty());
}

#[test]
fn named_nested_operations_need_an_unambiguous_visible_sibling() {
    let src = "function collect(x) {
  function publish(y) {
    return y+1;
  }
  function convert(y) {
    let z = publish(y);
    return z+1;
  }
  return convert(x);
}";
    let visible = [1, 2, 5, 6];
    let rows = extra("widgets.js", src, &visible);
    assert!(rows.contains(&3) && rows.contains(&7), "{rows:?}");
    let shadow = src.replace("function convert(y)", "function convert(y, publish)");
    assert!(!extra("widgets.js", &shadow, &visible).contains(&7));
    let reassigned = src.replace("return convert(x);", "publish = replacement;");
    assert!(extra("widgets.js", &reassigned, &visible).is_empty());
}
