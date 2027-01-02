use std::{fs, path::Path, process::Command};

#[test]
fn query_honors_ignore_patterns_within_the_requested_root() {
    let tmp = tempfile::tempdir().unwrap();
    let names = [
        "i.ts",
        "routes/[id].ts",
        "routes/i.ts",
        "project/sub/keep.ts",
        "project/sub/[a-b].ts",
        "sub/[a-b].ts",
        "project/sub/[a-b].ts.extra.ts",
        "dirs/[uv].ts",
        "dirs/u.ts/content.ts",
        "dirs/v.ts/content.ts",
        "fallback/[tag].ts",
        "fallback/[tag].ts.extra.ts",
        "nested/sub/[ba].ts",
        "sub/a.ts",
        "sub/b.ts",
        "sub/deep/keep.ts",
        "submarine/sibling.ts",
        "-dash/item.ts",
        "two words/item.ts",
    ];
    for name in names {
        let p = tmp.path().join("project").join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, "const pollen = 1;\n").unwrap();
    }

    let run = |root: &str, patterns: &[&str], omit: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_probe"));
        command.current_dir(tmp.path()).args([
            "query",
            "--language",
            "typescript",
            "--format",
            "json",
        ]);
        for pattern in patterns {
            command.arg(format!("--ignore={pattern}"));
        }
        let out = command.args(["--", "pollen", root]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let mut actual: Vec<_> = value["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                let file = Path::new(r["file"].as_str().unwrap());
                file.strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        let mut expected: Vec<_> = names
            .iter()
            .copied()
            .filter(|n| !omit.contains(n))
            .collect();
        actual.sort();
        expected.sort();
        assert_eq!(actual, expected, "{patterns:?}");
    };
    let query = |patterns: &[&str], omitted: &[&str]| run("project", patterns, omitted);
    run("./project", &["./routes/[id].ts"], &["routes/[id].ts"]);
    run("./project/", &["./sub/[ba].ts"], &["sub/a.ts", "sub/b.ts"]);
    query(&[], &[]);
    for root in ["project", "./project", "./project/"] {
        for pattern in [
            "./project/fallback/[tag].ts",
            "./project/fallback//[tag].ts",
        ] {
            run(root, &[pattern], &["fallback/[tag].ts"]);
        }
        for pattern in ["./project/sub/[a-b].ts", "././project//sub/[a-b].ts"] {
            run(root, &[pattern], &["project/sub/[a-b].ts"]);
        }
        run(
            root,
            &["./project/sub/[a-b].ts", "submarine"],
            &["project/sub/[a-b].ts", "submarine/sibling.ts"],
        );
    }
    query(
        &["./dirs/[uv].ts/"],
        &["dirs/u.ts/content.ts", "dirs/v.ts/content.ts"],
    );
    query(&["[id].ts"], &["routes/[id].ts"]);
    query(&["routes/[id].ts"], &["routes/[id].ts"]);
    query(&["./routes/[id].ts"], &["routes/[id].ts"]);
    query(&["sub/[ab].ts"], &["sub/a.ts", "sub/b.ts"]);
    query(&["./sub/[ba].ts"], &["sub/a.ts", "sub/b.ts"]);
    query(&["project/sub/[ba].ts"], &["sub/a.ts", "sub/b.ts"]);
    query(&["project/*.ts"], &["i.ts"]);
    query(&["sub/*/"], &["sub/deep/keep.ts"]);
    query(&["sub/*.ts"], &["sub/a.ts", "sub/b.ts", "sub/[a-b].ts"]);
    query(
        &["./sub/**"],
        &["sub/a.ts", "sub/b.ts", "sub/[a-b].ts", "sub/deep/keep.ts"],
    );
    query(&["project/sub/?.ts"], &["sub/a.ts", "sub/b.ts"]);
    query(
        &["two words", "-dash"],
        &["two words/item.ts", "-dash/item.ts"],
    );
    query(&["submarine"], &["submarine/sibling.ts"]);
}
