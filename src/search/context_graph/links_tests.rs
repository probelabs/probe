use super::{links, source, visible::Shown, File};
use std::path::Path;

fn file(path: &str, text: &str) -> File {
    let keys = ["relay", "publish"].map(String::from).into_iter().collect();
    source::analyze(
        Path::new(path),
        path.into(),
        text,
        &keys,
        Some(&Shown::default()),
    )
    .unwrap()
}

fn supplement(files: &[File], line: usize) -> String {
    let mut result = String::new();
    links::append(files, &[(0, line)], &mut result, 2000).unwrap();
    result
}

#[test]
fn alias_requires_a_direct_call_to_another_requested_operation() {
    let bind = "export const relay = deliver;\n";
    let body = "async function deliver(v) { return publish(v); }";
    let single = file("entry.ts", &format!("{bind}{body}"));
    assert_eq!(
        supplement(&[single], 0),
        format!("File: entry.ts\n2 {body}\n")
    );
    for other in [
        "function deliver(publish) { return publish(); }",
        "function deliver() { return client.publish(); }",
        "function deliver() { return publish; }",
        "function deliver() { return publish(); }\ndeliver = wrong;",
        "function deliver() { return publish(); }\nfunction deliver() {}",
    ] {
        assert_eq!(
            supplement(&[file("entry.js", &format!("{bind}{other}"))], 0),
            "",
            "{other}"
        );
    }
    for mode in ["var", "let"] {
        assert_eq!(
            supplement(
                &[file(
                    "entry.js",
                    &format!("{mode} relay = deliver;\n{body}")
                )],
                0
            ),
            ""
        );
    }
    let py = "def deliver(v):\n    return publish(v)\nrelay = deliver\n";
    assert!(supplement(&[file("entry.py", py)], 2).contains("return publish(v)"));
    assert!(supplement(&[file("entry.py", &format!("{py}relay = wrong\n"))], 2).is_empty());
}

#[test]
fn visible_relative_call_can_supply_one_small_sibling() {
    let caller = "from . import relay\ndef route(v):\n    return relay.publish(v)\n";
    let body = "def publish(v):\n    # hidden\n    return [v]\n";
    let pair = [file("lib/entry.py", caller), file("lib/relay.py", body)];
    let expected="File: lib/entry.py\n1 from . import relay\nFile: lib/relay.py\n1 def publish(v):\n...\n3     return [v]\n";
    assert_eq!(supplement(&pair, 2), expected);
    assert!(supplement(&pair, 1).is_empty());
    let mut result = String::from("Existing reply\n");
    let full = format!("{result}{expected}");
    let cost = super::tokenizer().unwrap().encode_ordinary(&full).len();
    links::append(&pair, &[(0, 2)], &mut result, cost - 1).unwrap();
    assert_eq!(result, "Existing reply\n");
    links::append(&pair, &[(0, 2)], &mut result, cost).unwrap();
    assert_eq!(result, full);
    for (path, src) in [
        ("other/relay.py", body),
        ("lib/relay.py", "def publish(x): ..."),
        ("lib/relay.py", "def publish(v): return v\nif )"),
    ] {
        assert!(supplement(&[file("lib/entry.py", caller), file(path, src)], 2).is_empty());
    }
}

#[test]
fn ignore_self_imports_shadowed_modules_and_local_exports() {
    let body = "def publish(v): return v\n";
    let same = format!("{body}from . import relay\ndef run(v): return relay.publish(v)");
    assert!(supplement(&[file("relay.py", &same)], 2).is_empty());
    for scope in [
        "def run(relay):",
        "def run():\n    import alt as relay",
        "def run():\n    relay = alt",
    ] {
        let src = format!("from . import relay\n{scope}\n    return relay.publish(x)\n");
        assert!(
            supplement(
                &[file("entry.py", &src), file("relay.py", body)],
                src.lines().count() - 1
            )
            .is_empty(),
            "{scope}"
        );
    }
    let namespace = "import * as relay from './relay';\n";
    let call = format!("{namespace}function route(v) {{return relay.publish(v);}}");
    let function = "function publish(v) { return v; }";
    let module = format!("export {function}");
    assert!(
        supplement(&[file("entry.ts", &call), file("relay.ts", &module)], 1).contains(function)
    );
    for prefix in ["", "export default "] {
        assert!(supplement(
            &[
                file("entry.ts", &call),
                file("relay.ts", &format!("{prefix}{function}"))
            ],
            1
        )
        .is_empty());
    }
    let shadow = format!("{namespace}const f = relay => relay.publish(0);");
    assert!(supplement(&[file("entry.ts", &shadow), file("relay.ts", &module)], 1).is_empty());
}

#[test]
fn skip_partial_duplicates_and_long_bodies() {
    let bind = "export const relay = deliver;\n";
    let body = "function deliver(v) {\n  return publish(v);\n}";
    let pair = [file("entry.ts", &format!("{bind}{body}"))];
    let mut text = String::new();
    links::append(&pair, &[(0, 0), (0, 2)], &mut text, 2000).unwrap();
    assert!(text.is_empty());
    let long = format!(
        "{bind}function deliver() {{\n{}return publish();\n}}",
        "log(x);\n".repeat(50)
    );
    assert!(supplement(&[file("entry.ts", &long)], 0).is_empty());
}

#[test]
fn when_endpoints_are_present_only_the_import_is_missing() {
    let files=[
        file("ui.py","from . import relay\ndef dispatch(x): return relay.publish(x)"),
        file("relay.py","class Backend:\n    def publish(self,v): return v\ndef publish(v):\n    return Backend().publish(v)"),
    ];
    let mut out = String::new();
    links::append(&files, &[(0, 1), (1, 2)], &mut out, 2000).unwrap();
    assert_eq!(out, "File: ui.py\n1 from . import relay\n");
    out.clear();
    links::append(&files, &[(0, 0), (0, 1), (1, 2)], &mut out, 2000).unwrap();
    assert!(out.is_empty());
}
