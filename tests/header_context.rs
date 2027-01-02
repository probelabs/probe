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
fn cpp_headers_keep_the_named_method_and_called_method() {
    let source = r#"namespace testlib {
template<class T>
class StashImpl {
public:
  void shrink(unsigned n) {
    free_unused(n);
    size_ = n;
  }
  void remove_back_n(unsigned n) {
    shrink(size_ - n);
  }
};
}
"#;
    let unrelated = r#"template<class T>
class StashProxy {
public:
  /// Remove back item from this stash.
  void remove_back() {
    drop_last();
  }
};
"#;
    let files = [("Stash.h", source), ("proxy.h", unrelated)];
    let out = search(&files, "Stash remove_back_n shrink", &[]);
    assert!(out.contains("shrink(size_ - n);"), "{out}");
    assert!(out.contains("free_unused(n);"), "{out}");
    assert!(out.contains("size_ = n;"), "{out}");
}

#[test]
fn cpp_header_inference_requires_real_declarations() {
    let path = "cpp_header_inference.h";
    let check = |src: &str, cpp: bool| {
        let tree = probe_code::language::get_or_parse_tree_pooled(path, src, "h").unwrap();
        let grammar: tree_sitter::Language = if cpp {
            tree_sitter_cpp::LANGUAGE.into()
        } else {
            tree_sitter_c::LANGUAGE.into()
        };
        assert_eq!(&*tree.language(), &grammar, "{src}");
    };
    let template = "template<typename T> struct Holder { T value; };";
    check(template, true);
    check("int& Queue::poll(int id) { return slots[id]; }", true);
    check("int* Queue::poll(int id) { return &slots[id]; }", true);
    check("int class; // int Queue::poll() { return 1; }", false);
    check(
        "const char* note = \"int Queue::poll() { return 1; }\";",
        false,
    );
    check(
        "#if 0\nint Queue::poll() { return 1; }\n#endif\nint class;",
        false,
    );
    check("namespace api { int take(); }", false);
    check("namespace api { int take() { return 1; } }", true);
    check("int class; // template<>", false);
    check(
        &format!("/* Example only\n{template}\n*/\nint class;"),
        false,
    );
    check(&format!("#if 0\n{template}\n#endif\nint class;"), false);
    check(
        &format!("#if 0\nint class;\n#else\n{template}\n#endif\n"),
        true,
    );
    check("const char* note = \"namespace fake {\";", false);
    check("int class;", false);
}

#[test]
fn out_of_class_templates_use_the_defining_method() {
    let source = r#"namespace api {
template <typename T> struct Blocks {
    void MoveRange(int first, int count);
};
template <typename T>
void Blocks<T>::MoveRange(int first, int count) {
    for (int i = first; i < count; ++i) {
        slots[i] = slots[i + 1];
    }
    Resize(count - 1);
}
}"#;
    let out = search(&[("blocks.h", source)], "Blocks MoveRange Resize", &[]);
    assert!(out.contains("Implementation"), "{out}");
    assert!(out.contains("slots[i] = slots[i + 1];"), "{out}");
    assert!(out.contains("Resize(count - 1);"), "{out}");
}

fn extract(file: &str, source: &str, target: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(file), source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("PROBE_SESSION_ID")
        .args(["extract", &format!("{file}{target}"), "--format", "plain"])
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
fn line_and_symbol_jumps_find_qualified_method_after_prototype() {
    let src = r#"namespace api {
template <class T>
struct Packet {
    void trim(int n);
    int size() { return count; }
};
template <class T>
void Packet<T>::trim(int n) {
    if (n > 0) {
        count -= n;
        shrink(count);
    }
}
}
"#;
    for ext in ["packet.h", "packet.cpp"] {
        for target in [":10", "#trim", "#Packet.trim"] {
            let text = extract(ext, src, target);
            assert!(
                text.contains("void Packet<T>::trim"),
                "{ext}{target} {text}"
            );
            assert!(text.contains("shrink(count);"), "{ext}{target} {text}");
            assert!(!text.contains("return count;"), "{ext}{target} {text}");
        }
        let text = extract(ext, src, "#Packet.size");
        assert!(text.contains("return count;"), "{text}");
    }
}

#[test]
fn macro_header_signature_and_body_find_the_same_qualified_method() {
    let src = r#"API_BEGIN
API_INLINE void Queue::clear() { reset(); }

// Add an item to each channel.
API_INLINE void Queue::push(std::unique_ptr<Item> value) {
    for (auto it = channels.begin(); it != channels.end(); ++it) {
        it->send(value.get());
    }
    notify();
}

API_INLINE void Queue::close() { finish(); }
API_END
"#;
    for target in [":5", ":6"] {
        let text = extract("queue.h", src, target);
        assert!(text.contains("Queue::push"), "{text}");
        assert!(text.contains("it->send(value.get());"), "{text}");
        assert!(text.contains("notify();\n}"), "{text}");
        assert!(!text.contains("Queue::clear"), "{text}");
        assert!(!text.contains("Queue::close"), "{text}");
    }
}

#[test]
fn c_declaration_with_cpp_punctuation_keeps_its_own_bounds() {
    let src = "const char *message = \":: {\";\nint next_value;\n";
    let text = extract("entry.h", src, ":1");
    assert!(text.contains("const char *message"), "{text}");
    assert!(!text.contains("next_value"), "{text}");
}

#[test]
fn c_header_keeps_c_names_and_calls() {
    let src = "// namespace api {\nint process(int class) {\n    int sum = class + 1;\n    return sum;\n}";
    // A C declaration is itself an extractable unit. A return statement
    // resolves to its enclosing function instead.
    let local = extract("entry.h", src, ":3");
    assert!(local.contains("int sum = class + 1;"), "{local}");
    for target in [":4", "#process"] {
        let text = extract("entry.h", src, target);
        assert!(text.contains("int process(int class)"), "{text}");
        assert!(text.contains("return sum;"), "{text}");
    }
}

#[test]
fn symbol_lookup_prefers_implementation_but_keeps_the_declaration() {
    use probe_code::extract::symbol_finder::find_all_symbols_in_file;
    let src = "namespace api {\nvoid save(int);\nvoid save(int value) { write(value); }\n}";
    for name in ["entry.cpp", "entry.h"] {
        let results =
            find_all_symbols_in_file(std::path::Path::new(name), "save", src, false, 0).unwrap();
        assert_eq!(results.len(), 2, "{name}");
        assert!(results[0].code.contains("write(value)"));
        assert!(results[1].code.contains("void save(int);"));
    }
}
