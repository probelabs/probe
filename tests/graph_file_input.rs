//! An explicit graph file is one source snapshot. Never walk its siblings.
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

const PY: &str = "class Router:
    def route(self):
        return self.accept()

    def accept(self):
        return 1

    def unrelated(self):
        return 'unrelated'
";

fn run(root: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_probe"));
    if args.contains(&"--after-stdin") {
        let prior = root.join(".prior");
        fs::write(&prior, r#"["File: router.py\n1 class Router:\n"]"#).unwrap();
        cmd.stdin(fs::File::open(prior).unwrap());
    }
    cmd.current_dir(root)
        .env("HOME", root)
        .env_remove("PROBE_DEBUG")
        .env_remove("PROBE_SESSION_ID")
        .args(args)
        .output()
        .unwrap()
}

fn read(root: &Path, args: &[&str]) -> String {
    let out = run(root, args);
    assert!(
        out.status.success(),
        "{args:?} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn reject(root: &Path, args: &[&str]) {
    let out = run(root, args);
    assert!(
        !out.status.success() && out.stdout.is_empty(),
        "{args:?} {out:?}"
    );
}

#[test]
fn file_is_a_scope_and_graph_file_is_a_projection() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("my src")).unwrap();
    let path = "my src/router.py";
    fs::write(root.join(path), PY).unwrap();
    fs::write(
        root.join("other.py"),
        PY.replace("return 1", "return 'outside'"),
    )
    .unwrap();
    let args = ["search", "Router route", path, "--graph"];
    let text = read(root, &args);
    assert!(
        text.contains("File: my src/router.py\n1 class Router:"),
        "{text}"
    );
    assert!(
        text.contains("2     def route") && text.contains("6         return 1"),
        "{text}"
    );
    assert!(
        !text.contains("unrelated") && !text.contains("outside"),
        "{text}"
    );
    let graph = |opts: &[&str]| read(root, &[args.as_slice(), opts].concat());
    let menu = graph(&["--graph-files"]);
    assert!(menu.contains(r#""path":"my src/router.py""#) && !menu.contains("class Router"));
    assert_eq!(text, graph(&["--graph-file", path]));
    assert_eq!(text, read(root, &["related", "Router route", path]));
    let absolute = root.join(path).canonicalize().unwrap();
    assert_eq!(
        text,
        read(
            root,
            &[
                "search",
                "Router route",
                absolute.to_str().unwrap(),
                "--graph"
            ]
        )
    );
    reject(
        root,
        &[
            "search",
            "Router route",
            path,
            "--graph",
            "--graph-file",
            "other.py",
        ],
    );
    reject(root, &["related", "Router route", path, "--after-stdin"]);
    reject(
        root,
        &["search", "Router route", path, "other.py", "--graph"],
    );
    assert!(read(root, &["search", "missing absent", path, "--graph"]).contains("No matching"));
}

#[test]
fn standalone_graph_uses_each_language_parser() {
    let tmp = tempfile::tempdir().unwrap();
    for (path,text) in [
        ("main.go","package main\nfunc compute() int { return helper() }\nfunc helper() int { return 123 }\n"),
        ("lib.rs","fn compute() -> i32 { helper() }\nfn helper() -> i32 { 123 }\n"),
        ("main.ts","function compute() { return helper(); }\nfunction helper() { return 123; }\n"),
        ("Main.java","class Main {\n  int compute() { return helper(); }\n  int helper() { return 123; }\n}\n"),
    ]{
        fs::write(tmp.path().join(path),text).unwrap();
        let result=read(tmp.path(),&["search","compute helper",path,"--graph","--max-tokens=256"]);
        assert!(result.contains(&format!("File: {path}\n"))&&result.contains("compute()")&&result.contains("123"),"{result}");
    }
}

#[test]
fn reject_unsupported_large_or_binary_input() {
    let tmp = tempfile::tempdir().unwrap();
    for (path, body) in [
        ("router_test.py", PY.as_bytes().to_vec()),
        ("router.txt", PY.as_bytes().to_vec()),
        ("large.py", vec![b' '; 1024 * 1024 + 1]),
        ("binary.py", vec![0, 1]),
        ("invalid.py", vec![255]),
        ("many.py", vec![b'\n'; 25001]),
    ] {
        fs::write(tmp.path().join(path), body).unwrap();
        reject(tmp.path(), &["search", "Router route", path, "--graph"]);
    }
}

#[test]
fn external_path_round_trips_through_extract_even_with_a_local_decoy() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().join("app");
    fs::create_dir(&cwd).unwrap();
    fs::write(tmp.path().join("router.py"), PY).unwrap();
    fs::write(cwd.join("router.py"), PY.replace("return 1", "return 2")).unwrap();
    let args = ["search", "Router route", "../router.py", "--graph"];
    let graph = read(&cwd, &args);
    let name = graph
        .lines()
        .find_map(|s| s.strip_prefix("File: "))
        .unwrap();
    assert_eq!(
        Path::new(name),
        tmp.path().join("router.py").canonicalize().unwrap()
    );
    assert_eq!(
        graph,
        read(&cwd, &[args.as_slice(), &["--graph-file", name]].concat())
    );
    let body = read(
        &cwd,
        &["extract", "--bounded-lines", &format!("{name}:5-6")],
    );
    assert!(
        body.contains("return 1") && !body.contains("return 2"),
        "{body}"
    );
}

#[test]
fn keep_compact_dependencies_without_every_method_or_field() {
    let tmp = tempfile::tempdir().unwrap();
    let fields = (0..100)
        .map(|i| format!("    extra{i} int\n"))
        .collect::<String>();
    let go = format!(
        "package x
type Router struct {{
{fields}    base int
}}
func (r *Router) Route() int {{ return r.accept() + r.base }}
func (r *Router) accept() int {{ return 666 }}
func (r *Router) unrelated() int {{ return 888 }}
"
    );
    fs::write(tmp.path().join("routes.go"), &go).unwrap();
    let args = [
        "search",
        "Router Route",
        "routes.go",
        "--graph",
        "--max-tokens=256",
    ];
    let result = read(tmp.path(), &args);
    assert!(
        result.contains("666")
            && result.contains("base int")
            && !result.contains("888")
            && !result.contains("extra51"),
        "{result}"
    );
    let collision = go + "type Other struct {}\nfunc (r *Other) accept() int { return 333 }\n";
    fs::write(tmp.path().join("routes.go"), collision).unwrap();
    let result = read(tmp.path(), &args);
    assert!(
        result.contains("666") && !result.contains("333") && !result.contains("888"),
        "{result}"
    );
    fs::write(
        tmp.path().join("routes.c"),
        "static int sanitize(int val) { return val > 0 ? val : 0; }
int route(int n) { return accept(sanitize(n)); }
int accept(int n) { return n; }
int unrelated(void) { return 888; }
",
    )
    .unwrap();
    let result = read(
        tmp.path(),
        &["search", "route accept", "routes.c", "--graph"],
    );
    assert!(
        result.contains("static int sanitize") && !result.contains("888"),
        "{result}"
    );
}

#[test]
fn enum_retains_unnamed_alternatives() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("app.rs"),
        "pub enum Direction {\n    Stay,\n    Left,\n    Right,\n}\n",
    )
    .unwrap();
    let body = read(
        tmp.path(),
        &["search", "Direction Left Right", "app.rs", "--graph"],
    );
    assert!(body.contains("Stay,") && body.contains("Right,"), "{body}");
}

#[cfg(unix)]
#[test]
fn reject_symlinked_input_or_parent() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/router.py"), PY).unwrap();
    symlink("src/router.py", root.join("alias.py")).unwrap();
    symlink("src", root.join("linked")).unwrap();
    for path in ["alias.py", "linked/router.py"] {
        reject(root, &["search", "Router route", path, "--graph"]);
    }
}

#[test]
fn graph_read_hint_matches_the_bounded_extract_limit_and_keeps_sdk_v1() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("router.py"), PY).unwrap();
    for target in [".", "router.py"] {
        let args = ["search", "Router route", target, "--graph"];
        let page = read(root, &args);
        let heading = page.lines().nth(1).unwrap();
        let expected = if target == "." {
            "Ranked excerpts (root-relative). Use probe extract --bounded-lines file:start-end (256 KiB per target)."
        } else {
            "One file. Use probe extract --bounded-lines file:start-end (256 KiB per target)."
        };
        assert_eq!(heading, expected);
        let legacy = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(root)
            .env("HOME", root)
            .env_remove("PROBE_SESSION_ID")
            .env("PROBE_GRAPH_FORMAT", "alternatives-v1")
            .env("PROBE_GRAPH_CALLS", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(legacy.status.success());
        let wire = String::from_utf8(legacy.stdout).unwrap();
        // The CLI emits a single layout as text and multiple layouts as JSON.
        let layouts: Vec<String> = if wire.starts_with("Pattern: ") {
            vec![wire]
        } else {
            serde_json::from_str(&wire).unwrap()
        };
        for body in &layouts {
            let v1 = if target == "." {
                "Ranked excerpts, paths relative to the search root. Read gaps with probe extract --bounded-lines file:start-end."
            } else {
                "Ranked excerpts from one file. Read gaps with probe extract --bounded-lines file:start-end."
            };
            assert_eq!(body.lines().nth(1), Some(v1));
        }
        assert!(page
            .lines()
            .skip(2)
            .eq(layouts.last().unwrap().lines().skip(2)));
    }
    let excerpt = read(root, &["extract", "--bounded-lines", "router.py:1-901"]);
    assert!(excerpt.contains("class Router") && excerpt.contains("EOF"));
    reject(root, &["extract", "--bounded-lines", "router.py:901-902"]);
}
