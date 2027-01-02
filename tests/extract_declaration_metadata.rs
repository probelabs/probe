//! Verify source boundaries through the same API agents replay from search.
use serde_json::{json, Value};
use std::{fs, process::Command};
use tempfile::TempDir;

fn read(dir: &TempDir, target: &str, flags: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["extract", "-o", "json"])
        .args(flags)
        .arg(target)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{target} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut page: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        page["results"].as_array().unwrap().len(),
        1,
        "{target} {page}"
    );
    page["results"][0].take()
}

#[test]
fn attached_metadata_belongs_to_its_own_declaration() {
    let dir = tempfile::tempdir().unwrap();
    for (file, name, src, start, header, end, next) in [
        ("ops.py", "A.run", "class A:\r\n    @first\r\n    @second(\r\n        'λ')\r\n    async def run(self):\r\n        return 8\r\n    def next(self): pass\r\n",2,5,6,7),
        ("ops.rs", "run", "impl A {\n    #[must_use]\n    // why\n    #[inline]\n    fn run(&self) -> u32 {\n        5\n    }\n    fn next(&self) {}\n}\n",2,5,7,8),
        ("ops.ts", "A.run", "@Thing()\nexport class A {\n    @Get()\n    @Form()\n    run(): number {\n        return 12;\n    }\n    next() {}\n}\n",3,5,7,8),
    ] {
        fs::write(dir.path().join(file),src).unwrap();
        let target = format!("{file}#{name}");
        let result = read(&dir,&target,&[]);
        let lines:Vec<_>= src.lines().collect();
        let expected = lines[start-1..end].join("\n");
        assert_eq!(result["lines"],json!([start,end]),"{target} {result}");
        assert_eq!(result["code"].as_str().unwrap().replace("\r\n","\n"),expected.trim_start());
        let preview=read(&dir,&target,&["--dry-run"]);
        assert_eq!(preview["lines"], result["lines"]);
        assert_eq!(preview["symbol_signature"], result["symbol_signature"]);
        for line in [start,header-1,header] {
            let hit = read(&dir,&format!("{file}:{line}"), &[]);
            assert_eq!(hit["lines"],json!([start,end]),"{file}:{line} {hit}");
            assert_eq!(hit["code"].as_str().unwrap().replace("\r\n","\n"),expected);
        }
        let other = read(&dir,&format!("{file}#next"),&[]);
        assert_eq!(other["lines"],json!([next,next]),"{file} {other}");
        for mode in ["--exact-lines","--bounded-lines"] {
            let literal = read(&dir,&format!("{file}:{header}-{header}"),&[mode]);
            assert_eq!(literal["lines"],json!([header,header]));
            assert_eq!(literal["code"],lines[header-1]);
        }
    }
    assert_eq!(read(&dir, "ops.ts#A", &[])["lines"], json!([1, 9]));
}
