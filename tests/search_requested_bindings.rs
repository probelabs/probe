//! Compare the actual body shown for a requested local receiver with the
//! same call under a different binding. An optional read is not body evidence.
use std::{fs, process::Command};

fn search(files: &[(&str, &str)], query: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (name, source) in files {
        fs::write(dir.path().join(name), source).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("DEBUG")
        .env_remove("PROBE_DEBUG")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("XDG_CACHE_HOME")
        .args([
            "search",
            query,
            ".",
            "--format",
            "outline",
            "--session",
            "targets",
            "--max-tokens",
            "2500",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "search exited with {}",
        output.status
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn go_distinguishes_a_local_allocation_from_a_shadowed_type_or_factory() {
    let spool = "package feed

type Spool struct{ depth int }

func (s *Spool) Rewind(turns int) int {
    return s.depth * turns / 13
}
";
    let caller = "package feed

func CalibrateMachine(turns int) int {
    coil := new(Spool)
    offset := coil.Rewind(turns)
    return offset + 28
}

type Reel struct{}
func (r Reel) Rewind(turns int) int { return turns + 3 }
";
    let shows_spool = |source: &str| {
        let page = search(
            &[("belt.go", source), ("spool.go", spool)],
            "CalibrateMachine Rewind offset",
        );
        assert!(page.contains("offset := coil.Rewind(turns)"));
        page.contains("return s.depth * turns / 13")
    };
    assert!(shows_spool(caller));
    assert!(shows_spool(&caller.replace("new(Spool)", "Spool{}")));
    let alias = caller.replace("coil :=", "type Spool = Reel\n    coil :=");
    assert!(!shows_spool(&alias));
    let factory = caller
        .replace("Machine(", "Machine(Spool func(int) Reel, ")
        .replace("new(Spool)", "Spool(turns)");
    assert!(!shows_spool(&factory));
}

#[test]
fn rust_requires_the_factory_result_and_local_binding_to_match_the_impl() {
    let spool = "pub struct Spool(u32);

impl Spool {
    pub fn blank() -> Self {
        Self(12)
    }

    pub fn rewind(&self, turns: u32) -> u32 {
        self.0 * turns / 13
    }
}
";
    let caller = "mod spool;
use spool::Spool;

fn calibrate_machine(turns: u32) -> u32 {
    let coil = Spool::blank();
    let offset = coil.rewind(turns);
    offset + 28
}

struct Reel;
impl Reel {
    fn rewind(&self, turns: u32) -> u32 { turns + 3 }
}
";
    let shows_spool = |source: &str, target: &str| {
        let page = search(
            &[("lib.rs", source), ("spool.rs", target)],
            "calibrate_machine rewind offset",
        );
        assert!(page.contains("let offset = coil.rewind(turns)"));
        page.contains("self.0 * turns / 13")
    };
    assert!(shows_spool(caller, spool));
    let different = spool
        .replace("-> Self", "-> super::Reel")
        .replace("Self(12)", "super::Reel");
    assert!(!shows_spool(caller, &different));
    let identity = spool
        .replace("blank() -> Self", "blank<Spool>(value: Spool) -> Spool")
        .replace("Self(12)", "value");
    assert!(!shows_spool(
        &caller.replace("blank()", "blank(Reel)"),
        &identity
    ));
    let asynchronous = spool.replace("pub fn blank", "pub async fn blank");
    assert!(!shows_spool(caller, &asynchronous));
    let rebound = caller.replace("let offset", "let coil = Reel;\n    let offset");
    assert!(!shows_spool(&rebound, spool));
    let generic = caller.replace("machine(", "machine<Spool: Factory>(")
        + "\ntrait Factory { fn blank() -> Reel; }\n";
    assert!(!shows_spool(&generic, spool));
}

#[test]
fn java_rejects_an_imported_namesake_and_an_anonymous_override() {
    let spool = "package feed;

class Spool {
    int depth;
    int rewind(int turns) {
        return depth * turns / 13;
    }
}
";
    let caller = "package feed;

class Belt {
    int calibrateMachine(int turns) {
        Spool coil = new Spool();
        int offset = coil.rewind(turns);
        return offset + 28;
    }
}
";
    let shows_spool = |source: &str| {
        let page = search(
            &[("Belt.java", source), ("Spool.java", spool)],
            "calibrateMachine rewind offset",
        );
        assert!(page.contains("int offset = coil.rewind(turns)"));
        page.contains("return depth * turns / 13")
    };
    assert!(shows_spool(caller));
    assert!(!shows_spool(
        &caller.replace("feed;", "feed;\nimport world.Spool;")
    ));
    let overridden = caller.replace(
        "new Spool()",
        "new Spool() { int rewind(int x) { return 7; } }",
    );
    assert!(!shows_spool(&overridden));
    let nested = caller
        .replace("int turns)", "int turns, Other other)")
        .replace("Spool coil = new Spool()", "var coil = other.new Spool()");
    assert!(!shows_spool(&nested));
}
