use super::opening;
use std::{collections::HashSet, path::Path};

fn read(source: &str, lines: &[usize]) -> (bool, Vec<usize>) {
    let shown = lines.iter().copied().collect::<HashSet<_>>();
    let result = opening(
        Path::new("widgets.js"),
        source,
        &["collect".into(), "publish".into()],
        &shown,
        &shown,
    );
    (
        result.both,
        result
            .runs
            .into_iter()
            .flat_map(|r| r.rows)
            .chain(result.extra.into_iter().flatten())
            .collect(),
    )
}

#[test]
fn exports_forward_names_but_function_values_supply_implementations() {
    for mapping in [
        "module.exports = {\ncollect: require('./queue'),\npublish: require('./send')\n};",
        "const collect = require('./queue');\nconst publish = require('./send');",
        "exports.collect = queue.collect;\nexports.publish = queue.publish;",
    ] {
        assert!(!read(mapping, &[1, 2, 3]).0, "{mapping}");
    }
    for concrete in [
        "module.exports = {\ncollect: () => 1,\npublish: () => 2\n};",
        "exports.collect = function () { return 1 };\nexports.publish = function () { return 2 };",
        "const collect = () => 1;\nconst publish = () => 2;",
    ] {
        assert!(read(concrete, &[1, 2, 3]).0, "{concrete}");
    }
}

#[test]
fn same_name_property_does_not_shadow_an_already_displayed_lexical_function() {
    let src =
        "api.collect = collect;\nfunction collect() {\n  return 13;\n}\nfunction publish() {}";
    assert!(read(src, &[1, 2, 5]).1.contains(&3));
    assert!(!read(
        &src.replace("api.collect = collect", "collect = other"),
        &[1, 2, 5]
    )
    .1
    .contains(&3));
    assert!(!read(src, &[1, 5]).1.contains(&3));
}

#[test]
fn named_function_expression_keeps_the_requested_behavior() {
    let src="module.exports = value => {\n  const publish = true;\n  return (function collect(item) {\n    return publish && item;\n  })(value);\n};";
    assert!(read(src, &[2, 3]).1.contains(&4));
}

#[test]
fn factory_must_return_the_same_object_and_getter_must_capture_a_local() {
    let src="const create = () => {\n  const api = {};\n  let amount = 0;\n  api.push = x => amount += x;\n  api.collect = () => amount;\n  return api;\n};";
    assert!(read(src, &[5, 6]).1.contains(&3));
    for unlinked in [
        src.replace("return api", "return replacement"),
        src.replace("() => amount", "(amount) => amount"),
        src.replace("const api", "let api"),
        src.replace("=> amount;", "=> other;"),
        src.replace("return api;\n};", "return api;\n}, sibling = 15;"),
        src.replace(
            "  let amount",
            &format!("{}  let amount", "  prep();\n".repeat(80)),
        ),
    ] {
        assert!(!read(&unlinked, &[5, 6]).1.contains(&3), "{unlinked}");
    }
}

fn chain_rows<'a>(file: &str, source: &'a str, visible: &[usize]) -> Vec<&'a str> {
    let names = ["activate".to_owned(), "finish".to_owned()]
        .into_iter()
        .collect();
    let f = super::source::analyze(Path::new(file), file.to_owned(), source, &names, None).unwrap();
    let shown = super::visible::Shown::snapshot(&f, visible.iter().copied());
    let lines: Vec<_> = source.lines().collect();
    f.paths
        .additions(&f, &shown, Default::default(), Some(&Default::default()))
        .into_iter()
        .flatten()
        .map(|n| lines[n])
        .collect()
}

#[test]
fn receiver_chains_follow_visible_calls_only_within_the_same_owner() {
    for (file,code) in [
        ("queue.py","class Queue:\n    def activate(self): return self.route()\n    def finish(self): pass\n    def route(self): return self.choose()\n    def choose(self): return 717\n"),
        ("queue.js","class Queue {\n activate(){return this.route()}\n finish(){}\n route(){return this.choose()}\n choose(){return 717}\n}\n"),
        ("Queue.java","class Queue {\n int activate(){return this.route();}\n void finish(){}\n int route(){return this.choose();}\n int choose(){return 717;}\n}\n"),
        ("queue.rs","impl Queue {\n fn activate(&self)->usize {self.route()}\n fn finish(&self) {}\n fn route(&self)->usize {self.choose()}\n fn choose(&self)->usize {717}\n}\n"),
    ]{
        let dual=format!("{}{}",code,code.replace("Queue","Other").replace("717","444"));
        let rows=chain_rows(file,&dual,&[1,2]);
        assert_eq!(rows.len(),2,"{file} {rows:?}");
        assert!(rows[1].contains("717"),"{file} {rows:?}");
        assert!(chain_rows(file,&dual,&[2]).is_empty());
        assert!(chain_rows(file,&dual,&[1,2,3,4]).is_empty());
    }
}

#[test]
fn ambiguous_or_shadowed_method_and_hidden_receiver_supply_no_chain() {
    let code="class Queue {\n activate(){return this.route()}\n finish(){}\n route(){return this.choose()}\n choose(){return 717}\n}\n";
    for invalid in [
        code.replace("this.route()", "other.route()"),
        code.replace("this.route()", "this\n   .route()"),
        code.replace("this.route()", "this.child.route()"),
        code.replace("this.route()", "() => this.route()"),
        code.replace("route(){", "get route(){"),
        code.replace("finish(){}", "finish(){}\n ['route'](){return 0}"),
        code.replace("finish(){}", "finish(){}\n 'route'(){return 0}"),
        code.replace("finish(){}", "finish(){this.route = another}"),
        code.replace("finish(){}", "finish(){}\n route(){}"),
        code.replace("choose(){", "hidden(){} choose(){"),
        code.replace("717}", "717} unrelated(){}"),
        code.replace("717}", &format!("717\n{} }}", "\n".repeat(40))),
    ] {
        assert!(
            chain_rows("queue.js", &invalid, &[1, 2]).is_empty(),
            "{invalid}"
        );
    }
    let py="class Queue:\n    def activate(self): return self.route()\n    def finish(self): pass\n    def route(self): return self.choose()\n    def choose(self): return 717\n";
    for invalid in [
        py.replace("    def route", "    @property\n    def route"),
        format!("{py}    @staticmethod\n    def route(): pass\n"),
        format!("{py}    def route(other): pass\n"),
        py.replace(
            "self): return self.route()",
            "self, cb=self.route()): return cb",
        ),
        py.replace("return self.route()", "self = other; return self.route()"),
    ] {
        assert!(
            chain_rows("queue.py", &invalid, &[1, 2]).is_empty(),
            "{invalid}"
        );
    }
}

#[test]
fn owner_headers_identify_namesakes_and_ignore_partial_pairs() {
    let code="class First:\n    def activate(self): pass\n    def finish(self): pass\nclass Second:\n    def activate(self): pass\n    def finish(self): pass\n";
    assert_eq!(
        chain_rows("owners.py", code, &[1, 2, 4, 5]),
        vec!["class First:", "class Second:"]
    );
    assert_eq!(
        chain_rows("owners.py", code, &[0, 1, 2, 4, 5]),
        vec!["class Second:"]
    );
    assert!(chain_rows("owners.py", code, &[1, 2, 4]).is_empty());
    let module =
        "mod front {\n impl Worker {\n fn activate(&self) {}\n fn finish(&self) {}\n }\n}\n";
    let code = format!("{module}{}", module.replace("front", "back"));
    assert_eq!(
        chain_rows("owners.rs", &code, &[2, 3, 8, 9]),
        vec![
            "mod front {",
            " impl Worker {",
            "mod back {",
            " impl Worker {"
        ]
    );
}

#[test]
fn already_visible_intermediary_needs_independent_support_from_the_other_operation() {
    let code="class Stage:\n    def activate(self): return self.route()\n    def finish(self): return self.activate()\n    def route(self): return self.wrap()\n    def wrap(self): return 918\n";
    assert_eq!(
        chain_rows("stage.py", code, &[1, 2, 3]),
        vec!["    def wrap(self): return 918"]
    );
    assert!(chain_rows("stage.py", code, &[1, 3]).is_empty());
    assert!(chain_rows(
        "stage.py",
        &code.replace("self.activate()", "peer.activate()"),
        &[1, 2, 3]
    )
    .is_empty());
}

#[test]
fn overlapping_candidates_keep_their_own_intermediate_until_accepted() {
    let code="class Stage:\n    def activate(self): return self.bracket()\n    def finish(self): return self.route()\n    def bracket(self): return self.route()\n    def route(self): return self.wrap()\n    def wrap(self): return 918\n";
    let rows = chain_rows("stage.py", code, &[1, 2]);
    assert_eq!(rows.iter().filter(|s| s.contains("def route(")).count(), 2);
    assert!(rows.last().unwrap().contains("918"));
}

#[test]
fn single_operation_requires_an_unambiguous_visible_block() {
    let methods = |file: &str, src: &str, row| {
        let shown = HashSet::from([row]);
        let names = super::Names::from(["Runner".into(), "dispatch".into()]);
        let f = super::source::analyze(Path::new(file), file.into(), src, &names, None).unwrap();
        super::members::single_methods(src, &f, &names, &shown, &shown)
    };
    let py = "class Runner:\n    def run(self):\n        return self.value\n";
    assert_eq!(methods("run.py", py, 1), [vec![2, 3]]);
    assert!(methods("run.py", py, 2).is_empty());
    for extra in ["    def reset(self): pass\n", "class Runner:\n    pass\n"] {
        assert!(methods("run.py", &format!("{py}{extra}"), 1).is_empty());
    }
    let rs = "impl Execute for Runner {\n    fn execute(&self) { work(); }\n}\n";
    assert_eq!(methods("run.rs", rs, 1), [vec![2]]);
    assert!(methods("run.rs", &format!("#[cfg(feature = \"extra\")]\n{rs}"), 2).is_empty());
    assert!(methods(
        "run.rs",
        &rs.replace("    fn", "    #[cfg(feature = \"extra\")]\n    fn"),
        1
    )
    .is_empty());
    let js = "class Runner {\n  run() {\n    return 2;\n  }\n}\n";
    assert_eq!(methods("run.js", js, 1), [vec![2, 3, 4]]);
    assert!(methods(
        "run.js",
        &js.replace("    return 2;", &"    step();\n".repeat(20)),
        1
    )
    .is_empty());
}

fn member_rows(file: &str, src: &str, shown: &[usize], selected: &[usize]) -> Vec<usize> {
    let pair = ["active".to_string(), "other".to_string()];
    let seen = shown.iter().copied().collect();
    opening(Path::new(file), src, &pair, &seen, &seen)
        .source
        .unwrap()
        .members(src, &pair, &seen, &seen, selected)
        .into_iter()
        .flatten()
        .collect()
}

#[test]
fn follow_only_visible_property_reads_through_a_proven_instance_call() {
    let src="class Widget:\n    def active(self):\n        return self.check()\n    def check(self):\n        return self.enabled\n    @property\n    def enabled(self):\n        return True\n";
    let rows = |s: &str| member_rows("widget.py", s, &[2, 3], &[4, 5]);
    assert_eq!(rows(src), [6, 7, 8]);
    assert!(member_rows("widget.py", src, &[2, 3], &[4]).is_empty());
    for changed in [
        src.replace("self.check()", "other.check()"),
        src.replace("self.check()", "this.check()"),
        src.replace("self.enabled", "other.enabled"),
        src.replace("return self.check()", "self = other; return self.check()"),
        src.replace("@property", "@enabled.setter"),
        format!("{src}    enabled = False\n"),
        format!("{src}    def enabled(self): return False\n"),
    ] {
        assert!(rows(&changed).is_empty(), "{changed}");
    }
}

#[test]
fn predicates_require_a_visible_logical_expression_and_the_same_receiver() {
    let src="class Widget\n  def active?\n    open? && allowed?\n  end\n  def open?\n    ready? || enabled?\n  end\n  def ready?\n    true\n  end\nend\n";
    let rows = |s: &str| member_rows("widget.rb", s, &[2, 3, 4], &[5, 6, 7]);
    assert_eq!(rows(src), [8, 9, 10]);
    assert!(member_rows("widget.rb", src, &[2, 3, 4], &[5, 7]).is_empty());
    for changed in [
        src.replace("ready? ||", "other.ready? ||"),
        src.replace("def open?", "def open"),
        src.replace("def ready?", "def self.ready?"),
        src.replace("ready? || enabled?", "ready? || enabled?; false"),
    ] {
        assert!(rows(&changed).is_empty(), "{changed}");
    }
}

#[test]
fn fitting_anchors_charges_a_repeated_path_once_when_grouped() {
    let keys = ["alpha", "beta", "gamma"]
        .map(String::from)
        .into_iter()
        .collect();
    let file = |name: &str, text: &str| {
        super::source::analyze(
            Path::new(name),
            name.into(),
            text,
            &keys,
            Some(&super::visible::Shown::default()),
        )
        .unwrap()
    };
    let path = format!("{}a.py", "deep/".repeat(75));
    let files = [
        file(&path, "alpha\ngamma\n"),
        file("b.py", &format!("beta\n{}\n", "word ".repeat(400))),
    ];
    let selected = [(0, 0), (1, 0), (0, 1), (1, 1)];
    let text = super::render(
        "alpha beta gamma",
        &files,
        &selected,
        &selected[..3],
        256,
        super::Fit::Clip,
        super::GRAPH_HEADING,
    )
    .unwrap();
    assert!(
        text.contains("1 alpha\n2 gamma\nFile: b.py\n1 beta\n"),
        "{text}"
    );
    assert!(text.ends_with("... (token limit)\n"));
    assert!(super::tokenizer().unwrap().encode_ordinary(&text).len() <= 256);
}

#[test]
fn optional_owner_must_fit_in_source_order_with_all_appended_links() {
    let keys = ["read", "write"].map(String::from).into_iter().collect();
    let file = super::source::analyze(
        Path::new("store.py"),
        "store.py".into(),
        "class Store:\n    def read(self): return self.value\n    def write(self, value): self.value = value\n",
        &keys,
        Some(&super::visible::Shown::default()),
    ).unwrap();
    let files = [file];
    let mut selected = vec![(0, 2), (0, 1)];
    let anchors = selected.clone();
    selected.extend(super::completion::owners(&files, &selected));
    let suffix = "File: other.py\n1 import store\n";
    let grouped = |suffix| {
        super::render(
            "read write",
            &files,
            &selected,
            &anchors,
            256,
            super::Fit::Grouped(suffix),
            super::GRAPH_HEADING,
        )
    };
    let text = grouped(suffix).unwrap();
    assert!(text.contains("1 class Store:\n2     def read"), "{text}");
    assert!(text.ends_with(suffix));
    assert!(grouped(&suffix.repeat(100)).is_err());
}

#[test]
fn function_declarators_preserve_names_and_qualification() {
    let cases: &[(&str, &str, &[(&str, bool)])] = &[
        (
            "layout.c",
            r#"
float paint(int width) { return width; }
const char *label(int index) { return "test"; }
int (*choose(int mode))(int value) { return 0; }
int (draw)(double x) { return 0; }
"#,
            &[
                ("paint", true),
                ("label", true),
                ("choose", true),
                ("draw", true),
            ],
        ),
        (
            "layout.cpp",
            r#"
int (__cdecl plot)(double width) { return 0; }
auto resize(int n) -> Count { return n; }
struct Form { int run(void) { return 1; } };
void ns::Box<int>::render() {}
Box* Frame::clone(const Box &x) { return nullptr; }
const Box& Frame::current() const { return *box; }
Box::Box(float width) {}
Box::~Box() {}
int Box::operator()(int x) { return x; }
template<> int pick<double>(double x) { return 1; }
"#,
            &[
                ("plot", true),
                ("resize", true),
                ("run", false),
                ("render", false),
                ("clone", false),
                ("current", false),
                ("Box", false),
                ("", false),
                ("", false),
                ("pick", false),
            ],
        ),
        (
            "layout.py",
            "def paint(width: int) -> float:\n    return width\n",
            &[("paint", true)],
        ),
    ];
    let shown = super::visible::Shown::default();
    for &(path, source, expected) in cases {
        let names = expected.iter().map(|(name, _)| name.to_string()).collect();
        for prior in [None, Some(&shown)] {
            let file = super::source::analyze(Path::new(path), path.into(), source, &names, prior)
                .unwrap();
            let found: Vec<_> = file
                .declarations
                .iter()
                .filter(|d| d.function)
                .map(|d| (d.name.as_str(), d.top_level))
                .collect();
            assert_eq!(found, expected, "{path}");
        }
    }
}

#[test]
fn cpp_names_alone_do_not_bind_a_call() {
    for (target, caller) in [
        (
            "struct A { static int paint(); };\nint A::paint()",
            "int launch() { return paint(); }",
        ),
        (
            "int paint()",
            "int launch(int (*paint)()) { return paint(); }",
        ),
        ("int paint()", "int launch(UI &ui) { return ui.paint(); }"),
        (
            "namespace A { int paint() { return 412; } }\nint other()",
            "int launch() { return paint(); }",
        ),
    ] {
        let code = format!("int paint();\n{target} {{\n return 412;\n}}\n{caller}\n");
        let shown = HashSet::from([code.lines().count()]);
        let result = opening(
            Path::new("ui.cpp"),
            &code,
            &["launch".into(), "paint".into()],
            &shown,
            &shown,
        );
        let extra: Vec<_> = result
            .runs
            .into_iter()
            .flat_map(|r| r.rows)
            .chain(result.extra.into_iter().flatten())
            .collect();
        assert!(extra.is_empty(), "{extra:?} {code}");
    }
}

#[test]
fn named_declarators_keep_connected_helpers_without_unrelated_neighbors() {
    let source = "int unrelated() { return 0; }\nint helper() { return 42; }\nint paint() { return helper(); }\nint draw() { return paint(); }\nint other() { return 1; }\n";
    let keys = super::Names::from(["paint".into(), "draw".into()]);
    let shown = super::visible::Shown::default();
    let idf = keys.iter().map(|k| (k.clone(), 1.)).collect();
    for path in ["layout.c", "layout.cpp"] {
        let file =
            super::source::analyze(Path::new(path), path.into(), source, &keys, Some(&shown))
                .unwrap();
        let ranking = super::rank::order(&[file], &keys, &idf, &shown, super::rank::Mode::Graph);
        let rows = ranking
            .selected
            .into_iter()
            .map(|(_, row)| row)
            .collect::<HashSet<_>>();
        assert_eq!(rows, HashSet::from([1, 2, 3]), "{path}");
    }
}

#[test]
fn callback_parameter_does_not_select_a_global_value() {
    let src = "const int paint = 412;\nint launch(int (*paint)()) { return paint(); }\n";
    let seen = HashSet::from([2]);
    let result = opening(
        Path::new("frame.cpp"),
        src,
        &["launch".into(), "paint".into()],
        &seen,
        &seen,
    );
    assert!(result.runs.is_empty() && result.extra.is_empty());
}

#[test]
fn cpp_declaration_without_body_is_not_an_implementation() {
    let src = "struct Panel {\n virtual int paint() = 0;\n int reset() = delete;\n int launch() { return 1; }\n};\n";
    let keys = ["paint", "reset", "launch"]
        .map(String::from)
        .into_iter()
        .collect();
    let file = super::source::analyze(
        Path::new("frame.cpp"),
        "frame.cpp".into(),
        src,
        &keys,
        Some(&super::visible::Shown::default()),
    )
    .unwrap();
    let names: Vec<_> = file
        .declarations
        .iter()
        .filter(|d| d.implementation)
        .map(|d| d.name.as_str())
        .collect();
    assert_eq!(names, ["launch"]);
}
