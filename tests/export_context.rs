//! Follow only corroborated, local CommonJS exports. The same query should
//! leave competing callbacks and shadowed imports alone.
use std::{fs, process::Command};

fn outline(entry: &str, module: &str, query: &str, args: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("entry.js"), entry).unwrap();
    fs::write(dir.path().join("tally.js"), module).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", query, "."])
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

const CALLER: &str = r#"const tallyWeight = require('./tally');
class Report {
  renderTotals(rows) {
    const summary = this.computeWeights(rows);
    return summary.sum;
  }
  computeWeights(rows) {
    const sum = tallyWeight(rows, rows.length);
    return { sum };
  }
}
module.exports = Report;
"#;
const CALLABLE: &str = r#"module.exports = function tallyWeight(values, count) {
  if (!count) return -99;
  return values.reduce((n, v) => n + v, 0) / count;
};
"#;

#[test]
fn visible_direct_call_can_recover_a_module_assignment() {
    let run = |entry: &str, args: &[&str]| {
        outline(
            entry,
            CALLABLE,
            "renderTotals computeWeights tallyWeight rows",
            args,
        )
    };
    let out = run(CALLER, &[]);
    assert!(
        out.contains("const sum = tallyWeight(")
            && out.contains("module.exports = function tallyWeight("),
        "{out}"
    );
    assert_eq!(out.matches("return -99").count(), 1, "{out}");
    for entry in [
        CALLER.replace("const sum = tallyWeight", "const sum = other.tallyWeight"),
        CALLER.replace(
            "  computeWeights(rows)",
            "  computeWeights(rows, tallyWeight)",
        ),
    ] {
        let out = run(&entry, &[]);
        assert!(!out.contains("return -99"), "{out}");
    }
    let out = run(CALLER, &["--max-results", "1"]);
    assert!(
        out.contains("renderTotals(rows)") && !out.contains("return -99"),
        "{out}"
    );
}

const CONSUMER: &str = r#"function renderRecord(task, value, mode) {
  const current = mode || task.defaultMode;
  if (!task.guard(value)) return null;
  return task.render(value, current);
}
function previewRecord(task, value){
  return renderRecord(task, value);
}
module.exports = { renderRecord, previewRecord };
"#;
const REGISTRATION: &str = r#"function acceptsRecord(value) {
  return value.ready === 1;
}
module.exports = new Task('shipping:record', {
  guard: acceptsRecord,
  defaultMode: 'suspend'
});
"#;

#[test]
fn an_exported_registration_needs_the_actual_local_callback() {
    let run = |module: &str| {
        outline(
            CONSUMER,
            module,
            "renderRecord previewRecord acceptsRecord defaultMode",
            &[],
        )
    };
    let out = run(REGISTRATION);
    assert_eq!(out.matches("function acceptsRecord(").count(), 1, "{out}");
    assert_eq!(out.matches("guard: acceptsRecord").count(), 1, "{out}");
    assert!(!out.contains("module.exports = { renderRecord"), "{out}");
    assert!(
        out.contains("guard: acceptsRecord") && out.contains("defaultMode: 'suspend'"),
        "{out}"
    );
    for module in [
        REGISTRATION.replace("guard: acceptsRecord", "guard: acceptsOther"),
        REGISTRATION.replace("module.exports", "acceptsRecord = other;\nmodule.exports"),
        REGISTRATION.replace("guard: acceptsRecord", "guard: acceptsRecord, guard: other"),
    ] {
        let out = run(&module);
        assert!(!out.contains("defaultMode: 'suspend'"), "{out}");
    }
}

#[test]
fn a_visible_discriminant_distinguishes_sibling_registrations() {
    let run = |entry: &str| {
        outline(
            entry,
            REGISTRATION,
            "renderRecord previewRecord acceptsRecord task",
            &[],
        )
    };
    let entry = CONSUMER.replace(
        "if (!task.guard(value))",
        "if (task.tag === 'shipping:record' && !task.guard(value))",
    );
    let out = run(&entry);
    assert!(out.contains("defaultMode: 'suspend'"), "{out}");
    let wrong = run(&entry.replace("shipping:record", "shipping:notice"));
    assert!(!wrong.contains("defaultMode: 'suspend'"), "{wrong}");
}

#[test]
fn generic_values_and_keys_do_not_link_unrelated_registrations() {
    let check = |condition: &str, module: &str, query: &str| {
        let entry = CONSUMER.replace("!task.guard(value)", condition);
        let out = outline(&entry, module, query, &[]);
        assert!(
            out.contains("renderRecord(") && !out.contains("'suspend'"),
            "{out}"
        );
    };
    let query = "renderRecord previewRecord acceptsRecord task";
    check(
        "typeof task === 'undefined'",
        &REGISTRATION.replace("shipping:record", "undefined"),
        query,
    );
    check(
        "task.state === 'unavailable'",
        &REGISTRATION.replace("shipping:record", "unavailable"),
        query,
    );
    check("typeof task === 'shipping:record'", REGISTRATION, query);
    check(
        "!task.guard(value) && task.error",
        &REGISTRATION.replace("defaultMode", "error"),
        "renderRecord previewRecord acceptsRecord error",
    );
}

#[test]
fn hoisted_callback_and_different_quote_styles_preserve_export_source_order() {
    let (decl, export) = REGISTRATION.split_once("module.exports").unwrap();
    let module = format!("module.exports{export}{decl}");
    let entry = CONSUMER.replace(
        "!task.guard(value)",
        r#"task.tag === "shipping:record" && !task.guard(value)"#,
    );
    let out = outline(
        &entry,
        &module,
        "renderRecord previewRecord acceptsRecord task",
        &[],
    );
    let assignment = out.find("module.exports = new Task(");
    let function = out.find("function acceptsRecord(");
    assert!(assignment.is_some() && assignment < function, "{out}");
}

#[test]
fn aliases_cannot_displace_a_requested_factory_configuration() {
    let entry = CONSUMER.replace(
        "renderRecord, previewRecord",
        "renderRecord, previewRecord, alias: renderRecord",
    );
    let shorthand = REGISTRATION
        .replace("guard: acceptsRecord", "acceptsRecord")
        .replace("defaultMode: 'suspend'", "defaultMode");
    for module in [REGISTRATION, shorthand.as_str()] {
        let out = outline(
            &entry,
            module,
            "renderRecord previewRecord acceptsRecord defaultMode",
            &["--max-results", "3"],
        );
        assert!(out.contains("module.exports = new Task("), "{out}");
        assert_eq!(out.matches("function acceptsRecord(").count(), 1, "{out}");
        assert!(!out.contains("alias: renderRecord"), "{out}");
    }
}
