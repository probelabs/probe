//! Standalone explicit graph queries have no previous page to disambiguate
//! the terms. Exercise discovery, ranking and rendering together.
use probe_code::search::context_graph::related;
use std::fs;

fn graph(query: &str, files: &[(&str, &str)], cap: usize) -> String {
    let root = tempfile::tempdir().unwrap();
    for (name, body) in files {
        let path = root.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    related(query, root.path(), cap, &[], false).unwrap()
}

#[test]
fn module_hints_prioritize_operation_rows_not_bare_namesakes() {
    for path in ["storage.py", "storage/jobs.py"] {
        let text = graph(
            "storage send flush",
            &[
                (
                    path,
                    "def persist(pipe):\n    pipe.send(42)\n    pipe.flush()\n",
                ),
                (
                    "box.py",
                    "def size():\n    storage = []\n    return len(storage)\n",
                ),
                (
                    "docs.py",
                    "def format(send):\n    return 'irrelevant label'\n",
                ),
            ],
            2000,
        );
        assert_eq!(
            text.lines().nth(2),
            Some(format!("File: {path}").as_str()),
            "{text}"
        );
        assert!(text.contains("pipe.send(42)\n3     pipe.flush()"), "{text}");
        assert!(!text.contains("irrelevant label"), "{text}");
    }
}

#[test]
fn matching_stem_still_has_an_implementation_and_dependencies() {
    let text = graph("cache load save", &[
        ("cache.py", "def cache():\n    return allocate()\ndef allocate():\n    return {}\ndef load():\n    return 1\ndef save():\n    return 2\n"),
        ("hooks.py", "def boot():\n    return cache()\n"),
    ], 2000);
    for required in ["def allocate()", "def cache()", "def boot()"] {
        assert!(text.contains(required), "{text}");
    }
}

#[test]
fn a_single_operation_in_another_file_can_explain_a_call() {
    let text = graph(
        "events open_queue put",
        &[
            (
                "events.py",
                "def run():\n    q = open_queue()\n    q.put(22)\n",
            ),
            ("adapter.py", "def open_queue():\n    return shared\n"),
            (
                "queue_impl.py",
                "class Sink:\n    def put(self, item):\n        self.buf.append(item)\n",
            ),
        ],
        2000,
    );
    for required in ["q.put(22)", "return shared", "self.buf.append(item)"] {
        assert!(text.contains(required), "{text}");
    }
}

#[test]
fn a_path_does_not_satisfy_a_missing_source_term() {
    let text = graph(
        "cache load save",
        &[("cache.js", "export function run() { save(load()); }\n")],
        2000,
    );
    assert!(
        text.contains("save(load())") && text.contains("Not shown: cache."),
        "{text}"
    );
}

#[test]
fn comments_with_a_matching_parent_do_not_displace_exact_source() {
    let root = tempfile::tempdir().unwrap();
    let d = root.path().join("cache");
    fs::create_dir(&d).unwrap();
    for i in 0..30 {
        fs::write(d.join(format!("generated{i}.py")), "# load save\n").unwrap();
    }
    fs::write(
        root.path().join("app.py"),
        "def cache():\n    return save(load())\n",
    )
    .unwrap();
    let text = related("cache load save", root.path(), 2000, &[], false).unwrap();
    assert!(text.contains("return save(load())"), "{text}");
}

#[test]
fn ranked_excerpts_read_in_source_order_and_keep_real_gaps() {
    let text = graph("pump write read", &[
        ("pump.py", "def run(stream):\n    item = stream.read()\n    stream.write(item)\n\ndef unrelated():\n    return 666\n\ndef finish(stream):\n    stream.write(0)\n"),
        ("store.py", "def write(x):\n    return str(x)\n"),
    ], 2000);
    assert_eq!(text.matches("File: pump.py").count(), 1, "{text}");
    assert!(
        text.contains("stream.write(item)\n...\n8 def finish"),
        "{text}"
    );
}

#[test]
fn a_shared_directory_can_also_name_a_parameter() {
    // Several files use the same operations under the directory "sink".
    // They should not collectively crowd out the actual method.
    let busy = (0..48)
        .map(|i| format!("def push_{i}(sink):\n    sink.write({i})\n    sink.flush()\n"))
        .collect::<String>();
    let result = graph("sink write flush", &[
        ("sink/local.py", &busy),
        ("sink/remote.py", &busy),
        ("stream.py", "class Stream:\n    def write(self, sink, flush):\n        return sink.store(flush)\n"),
    ], 2000);
    assert!(result.contains("return sink.store(flush)"), "{result}");
}
