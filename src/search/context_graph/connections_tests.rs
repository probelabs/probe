use super::{source, File};
use std::{collections::HashSet, path::Path};

fn pair() -> [String; 2] {
    ["prepare".into(), "publish".into()]
}

fn analyze(name: &str, src: &str) -> File {
    source::analyze(
        Path::new(name),
        name.into(),
        src,
        &pair().into_iter().collect(),
        None,
    )
    .unwrap()
}

fn nested(name: &str, src: &str, shown: &[usize]) -> Option<Vec<usize>> {
    let seen = shown.iter().copied().collect();
    analyze(name, src).connection(src, &pair(), &seen, &seen, |_, _, _| false)
}

#[test]
fn ruby_keyword_argument_requires_the_complete_visible_expression() {
    let src = "module Store
  def prepare(x)
    persist(
      result: publish(x)
    )
  end
  def publish(x)
    x.strip
  end
  def persist(result:)
    write(result)
  end
end";
    let seen = [2, 3, 4, 5, 7];
    assert_eq!(nested("store.rb", src, &seen), Some(vec![10, 11, 12]));
    for omitted in seen {
        let partial: Vec<_> = seen.into_iter().filter(|&n| n != omitted).collect();
        assert_eq!(nested("store.rb", src, &partial), None, "{omitted}");
    }
    for changed in [
        src.replace("result: publish(x)", "result: other.publish(x)"),
        src.replace("result: publish(x)", "result: publish"),
        src.replace("result: publish(x)", "result: wrap(publish(x))"),
        src.replace("persist(\n", "self.persist(\n"),
    ] {
        assert_eq!(nested("store.rb", &changed, &seen), None, "{changed}");
    }
}

#[test]
fn javascript_rejects_shadowed_ambiguous_and_rebound_helpers() {
    let src = "function prepare(value) {
  return save(publish(value));
}
function publish(v) { return v + 1; }
function save(v) {
  return v * 2;
}";
    let seen = [1, 2, 4];
    assert_eq!(nested("store.js", src, &seen), Some(vec![5, 6, 7]));
    let file = analyze("store.js", src);
    let visible = HashSet::from(seen);
    assert_eq!(
        file.connection(src, &pair(), &visible, &HashSet::from([6]), |_, _, _| false),
        Some(vec![5, 7])
    );
    for changed in [
        src.replace("prepare(value)", "prepare(value, save)"),
        src.replace("prepare(value)", "prepare(value, publish)"),
        src.replace("return save(", "return remote.save("),
        src.replace("save(publish(value))", "save(() => publish(value))"),
        src.replace(
            "save(publish(value))",
            "save(publish(value)) + send(publish(value))",
        ) + "\nfunction send(v) { return v; }",
        format!("{src}\nfunction save(other) {{ return other; }}"),
        format!("{src}\nsave = remote;"),
        format!("{src}\npublish = remote;"),
    ] {
        assert_eq!(nested("store.js", &changed, &seen), None, "{changed}");
    }
}

#[test]
fn go_delegate_must_match_the_visible_endpoint_and_opposite_seed() {
    let caller = "package store
func publish(x int) int {
    return normalize(x)
}";
    let request = |src: &str, seen: &[usize]| {
        analyze("emit.go", src).requested_call(src, &pair(), &seen.iter().copied().collect(), 3)
    };
    let evidence = request(caller, &[2, 3]).unwrap();
    assert_eq!(evidence, (1, "normalize".into()));
    assert_eq!(request(caller, &[3]), None);
    for changed in [
        caller.replace("normalize(x)", "remote.normalize(x)"),
        caller.replace("normalize(x)", "sanitize(normalize(x))"),
        caller.replace("publish(x int)", "publish(x int, normalize func(int) int)"),
        caller.replace("publish", "unrelated"),
    ] {
        assert_eq!(request(&changed, &[2, 3]), None, "{changed}");
    }
    let src = "package store
func prepare(x int) int {
    return convert(x)
}
func convert(x int) int {
    return normalize(x + 1)
}
func normalize(x int) int {
    return x * 2
}";
    let follow = |src: &str, seen: &[usize], line: usize, index: usize| {
        let visible = seen.iter().copied().collect();
        analyze("input.go", src).connection(src, &pair(), &visible, &visible, |row, i, name| {
            row == line && i == index && name == evidence.1
        })
    };
    let shown = [2, 3, 8];
    assert_eq!(follow(src, &shown, 8, evidence.0), Some(vec![5, 6, 7]));
    assert_eq!(follow(src, &shown, 8, 0), None);
    assert_eq!(follow(src, &shown, 9, 1), None);
    assert_eq!(follow(src, &[2, 3], 8, 1), None);
    assert_eq!(follow(src, &[2, 8], 8, 1), None);
    for changed in [
        src.replace("normalize(x + 1)", "other.normalize(x + 1)"),
        src.replace("normalize(x + 1)", "x + 1"),
        src.replace("convert(x int)", "convert(x int, normalize func(int) int)"),
    ] {
        assert_eq!(follow(&changed, &shown, 8, 1), None, "{changed}");
    }
}

#[test]
fn statement_gaps_require_whole_isolated_statements_and_both_boundaries() {
    let src = "package store
func prepare(x int) int {
    y := x + 2
    y *= x
    return y
}";
    let gaps = |src: &str, seen: &[usize], selected: &[usize]| {
        let visible = seen.iter().copied().collect();
        analyze("store.go", src).statement_gaps(src, &pair(), &visible, &visible, selected)
    };
    assert_eq!(gaps(src, &[2, 3, 5, 6], &[]), vec![4]);
    assert_eq!(gaps(src, &[2, 3, 6], &[4]), vec![5]);
    assert!(gaps(src, &[2, 3, 5, 6], &[4]).is_empty());
    assert!(gaps(src, &[2, 3, 5], &[]).is_empty());
    assert!(gaps(src, &[3, 5, 6], &[]).is_empty());
    assert!(gaps(src, &[2, 6], &[]).is_empty());
    let partial = src.replace("y *= x", "y *= (x +\n        1)");
    assert!(gaps(&partial, &[2, 3, 4, 6, 7], &[]).is_empty());
    let joined = src.replace("y *= x", "y *= x; y++");
    assert!(gaps(&joined, &[2, 3, 5, 6], &[]).is_empty());
}

#[test]
fn qualified_cpp_caller_does_not_select_a_free_function_over_a_member() {
    let src = "struct Panel { static int prepare(); static int save(int); };
int publish() { return 1; }
int save(int x) { return 412; }
int Panel::prepare() { return save(publish()); }";
    assert_eq!(nested("store.cpp", src, &[2, 4]), None);
}
