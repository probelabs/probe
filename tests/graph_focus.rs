//! The first explicit graph page has no prior reply. Exercise the complete
//! shortlist, rank, row selection and token-limiting path.
use probe_code::search::context_graph::related;

fn search(query: &str, sources: &[(&str, &str)], cap: usize) -> String {
    let tree = tempfile::tempdir().unwrap();
    for (path, text) in sources {
        std::fs::write(tree.path().join(path), text).unwrap();
    }
    related(query, tree.path(), cap, &[], false).unwrap()
}

#[test]
fn decorated_stubs_do_not_hide_either_runtime_method() {
    let mut src = String::from("from typing import overload, Literal\n");
    for ty in ["Broker", "Listener"] {
        src.push_str(&format!("class {ty}:\n"));
        for i in 0..36 {
            src.push_str(&format!(
                "    @overload\n    def send(self, x: Literal[{i}]) -> int: ...\n"
            ));
        }
        src.push_str(&format!(
            "    def send(self, x):\n        return emit_{ty}(x)\n"
        ));
    }
    let reply = search("Broker send Listener", &[("relay.py", &src)], 400);
    for ty in ["Broker", "Listener"] {
        assert!(reply.contains(&format!("return emit_{ty}(x)")), "{reply}");
        assert!(reply.contains(&format!("class {ty}:")), "{reply}");
    }
    for (i, line) in reply.lines().enumerate() {
        if line.ends_with("@overload") {
            assert!(
                reply
                    .lines()
                    .nth(i + 1)
                    .is_some_and(|n| n.contains("def send") || n.contains("token limit")),
                "{reply}"
            );
        }
    }
}

#[test]
fn a_caller_keeps_its_owner_state_and_dependencies() {
    let api = "def begin():\n    return 1\ndef finish(x):\n    return x+1\n";
    let caller = r#"class Client:
    def __init__(self):
        self.prefix = 'dialog'
    def unused(self):
        return 'irrelevant'
    def click(self):
        return self.show(finish(begin()))
    def show(self, n):
        return self.prefix + str(n)
"#;
    let result = search(
        "begin finish",
        &[
            ("api.py", api),
            ("ui.py", caller),
            ("binding.py", "def register(menu):\n    menu.bind(begin)\n"),
        ],
        2000,
    );
    for phrase in [
        "class Client:",
        "self.prefix = 'dialog'",
        "finish(begin())",
        "def show(",
        "menu.bind(begin)",
    ] {
        assert!(result.contains(phrase), "{result}");
    }
    assert!(!result.contains("irrelevant"), "{result}");
}

#[test]
fn abstract_methods_do_not_rank_as_implementations() {
    let mut src = String::new();
    for i in 0..30 {
        src.push_str(&format!(
            "interface Adapter{i} {{\n    void attach();\n    void detach();\n}}\n"
        ));
    }
    src.push_str("class SocketAdapter {\n    void attach() { openSocket(); }\n    void detach() { closeSocket(); }\n}\n");
    let result = search("attach detach", &[("Adapters.java", &src)], 300);
    for phrase in ["openSocket();", "closeSocket();"] {
        assert!(result.contains(phrase), "{result}");
    }
}

#[test]
fn a_reference_inside_one_operation_does_not_hide_the_other_declaration() {
    let src=format!("def begin():\n    result = finish()\n{}    return result\n\ndef finish():\n    value = 1\n{}    return value\n",
      "    result = adjust(result, scale=3)\n".repeat(36), "    value += 1\n".repeat(52));
    let result = search("begin finish", &[("ops.py", &src)], 256);
    assert!(
        result.contains("def begin()") && result.contains("def finish()"),
        "{result}"
    );
    assert!(result.ends_with("... (token limit)\n"));
    assert!(
        tiktoken_rs::cl100k_base()
            .unwrap()
            .encode_ordinary(&result)
            .len()
            <= 256
    );
}

#[test]
fn detached_decorators_do_not_fill_the_page_or_hide_a_requested_annotation() {
    let mut src = String::from(
        "class Worker:\n    @audit\n    def start(self):\n        self.stop()\n    def stop(self):\n        return 0\n",
    );
    for i in 0..100 {
        src.push_str(&format!(
            "    @unrelated_{i}\n    def extra_{i}(self):\n        return {i}\n"
        ));
    }
    let reply = search("Worker start stop", &[("workers.py", &src)], 2000);
    assert!(
        reply.contains("@audit") && reply.contains("def start"),
        "{reply}"
    );
    for i in 0..100 {
        if reply
            .lines()
            .any(|l| l.ends_with(&format!("@unrelated_{i}")))
        {
            assert!(reply.contains(&format!("def extra_{i}(")), "{reply}");
        }
    }
}
