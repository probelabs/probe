use probe_code::extract::{process_file_for_extraction, symbol_finder::find_all_symbols_in_file};
use probe_code::models::SearchResult;
use std::{fs, path::Path};

fn symbols(source: &str, selector: &str) -> Vec<SearchResult> {
    find_all_symbols_in_file(Path::new("api.d.ts"), selector, source, false, 0).unwrap()
}

#[test]
fn declaration_overloads_keep_namespaces_and_replay_without_neighbors() {
    let source = r#"// lookup is documented here.
declare namespace Client {
  interface Store {
    lookup<T>(
      id: string,
      init?: T
    ): T;
    lookup(id: number): string;
  }
  abstract class Reader {
    abstract lookup(id: string): boolean;
  }
}
declare namespace Server {
  type Store = {
    lookup?(id: string): Date;
  };
}
"#;
    let hits = symbols(source, "lookup");
    let expected = [
        ("Client.Store.lookup", (4, 7)),
        ("Client.Store.lookup", (8, 8)),
        ("Client.Reader.lookup", (11, 11)),
        ("Server.Store.lookup", (16, 16)),
    ];
    assert_eq!(hits.len(), expected.len());
    for (hit, (name, span)) in hits.iter().zip(expected) {
        assert_eq!(hit.symbol_signature.as_deref(), Some(name));
        assert_eq!(hit.lines, span);
        let text = source
            .lines()
            .skip(span.0 - 1)
            .take(span.1 - span.0 + 1)
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(hit.code, text.trim_start());
        let replay = symbols(source, name);
        assert!(replay
            .iter()
            .all(|r| r.symbol_signature.as_deref() == Some(name)));
        assert!(replay.iter().any(|r| r.lines == span && r.code == hit.code));
    }
    assert_eq!(symbols(source, "Reader.lookup").len(), 1);
    assert!(symbols(source, "Server.Reader.lookup").is_empty());
}

#[test]
fn named_exports_preserve_the_declaration_and_skip_export_references() {
    let source =
        "export declare function pack<T>(\n  data: T[],\n): string;\nexport default pack;\n";
    let hits = symbols(source, "pack");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].node_type, "function_signature");
    assert_eq!(hits[0].lines, (1, 3));
    assert_eq!(
        hits[0].code,
        source.split("\nexport default").next().unwrap()
    );
    let class = "declare class Engine {\n  constructor(count: number);\n  start(): void;\n}";
    let constructor = symbols(class, "Engine.constructor");
    assert_eq!(constructor[0].code, "constructor(count: number);");
    let namespace = "declare namespace Codec {\n  export function pack(x: number): string;\n}";
    assert_eq!(
        symbols(namespace, "Codec.pack")[0].code,
        "export function pack(x: number): string;"
    );
}

#[test]
fn selecting_any_signature_line_extracts_just_that_contract() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("types.d.ts");
    let source = "interface Decoder {\n  unrelated(): void;\n  decode(\n    input: string,\n  ): Uint8Array;\n  close(): void;\n}\n";
    fs::write(&path, source).unwrap();
    for line in [3, 5, 4, 3] {
        let hit = process_file_for_extraction(
            &path,
            Some(line),
            None,
            None,
            false,
            0,
            None,
            false,
            false,
        )
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
        assert_eq!(hit.lines, (3, 5), "requested line {line}");
        assert!(hit.code.contains("input: string"));
        assert!(hit.code.contains("): Uint8Array;"));
    }
}

#[test]
fn function_keyword_inside_namespace_selects_the_multiline_signature() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.d.ts");
    let source = "declare namespace Codec {\n  function encode(\n    data: Uint8Array,\n  ): string;\n  function next(): void;\n}";
    fs::write(&path, source).unwrap();
    let hit = process_file_for_extraction(&path, Some(2), None, None, false, 0, None, false, false)
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    assert_eq!(hit.lines, (2, 4));
    assert_eq!(
        hit.code.trim_start(),
        symbols(source, "Codec.encode")[0].code
    );
}

#[test]
fn typescript_and_tsx_keep_implementations_alongside_signatures() {
    let source = "function shape(v: string): string;\nfunction shape(v: number): number;\nfunction shape(v: unknown) { return v; }\n";
    for path in ["shapes.ts", "shapes.tsx"] {
        let hits = find_all_symbols_in_file(Path::new(path), "shape", source, false, 0).unwrap();
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].node_type, "function_signature");
        assert_eq!(hits[1].node_type, "function_signature");
        assert_eq!(hits[2].node_type, "function_declaration");
    }
}
