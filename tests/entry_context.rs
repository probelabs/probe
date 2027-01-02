//! The implementation can outrank the requested caller. Include enough
//! context to see how it is selected, without claiming exact dispatch.
use std::{fs, process::Command};

fn search(files: &[(&str, &str)], query: &str, flags: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (name, body) in files {
        fs::write(dir.path().join(name), body).unwrap();
    }
    let result = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args(["search", query, ".", "--format", "outline"])
        .args(flags)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn conditional_require_and_entry_point_are_recovered_together() {
    let router = "const normalize = require('./normalize.js')
const reserveCustomerQuota = offline ? require('./fallback.js') : require('./reserveCustomerQuota.js')

function buildPlan(input) {
  const batch = normalize(input)
  return reserveCustomerQuota(batch)
}

module.exports = buildPlan

function buildPlanPreview(input) { return normalize(input); }
function buildPlanEstimate(input) { return normalize(input).length; }
function buildPlanDraft(input) { return normalize(input).slice(); }
function buildPlanCacheKey(input) { return normalize(input).join(','); }
function buildPlanSummary(input) { return normalize(input).map(String); }
";
    let quota = "const checkQuota = require('./check.js')
const recordEvent = require('./record.js')
function reserveCustomerQuota(input) {
  if (!checkQuota(input)) return false
  return recordEvent(input)
}
module.exports = reserveCustomerQuota
";
    let lookup = |source: &str, query: &str, flags: &[&str]| {
        search(
            &[
                ("choose.js", source),
                ("reserveCustomerQuota.js", quota),
                ("fallback.js", "module.exports = item => item\n"),
                ("check.js", "module.exports = input => input.length < 10\n"),
                (
                    "record.js",
                    "module.exports = input => events.push(input)\n",
                ),
                (
                    "normalize.js",
                    "module.exports = payload => [].concat(payload)\n",
                ),
            ],
            query,
            flags,
        )
    };
    let run = |source: &str, flags: &[&str]| {
        lookup(
            source,
            "buildPlan reserveCustomerQuota normalize checkQuota recordEvent",
            flags,
        )
    };
    let assert_both = |out: String| {
        let (primary, related) = out.split_once("Related definition").expect(&out);
        assert!(
            primary.contains("if (!checkQuota(input)) return false"),
            "{out}"
        );
        assert!(
            out.contains(
                "offline ? require('./fallback.js') : require('./reserveCustomerQuota.js')"
            ),
            "{out}"
        );
        assert!(
            related.contains("function buildPlan(input)")
                && related.contains("return reserveCustomerQuota(batch)"),
            "{out}"
        );
        assert!(
            !out.contains("called from") && !out.contains("buildPlanPreview"),
            "{out}"
        );
    };
    assert_both(run(router, &[]));
    for omitted in [
        run(router, &["--max-results", "4"]),
        run(router, &["--max-tokens", "90"]),
        run(&router.replace("./fallback.js", "./missing.js"), &[]),
        run(
            &router.replace("./fallback.js", "./reserveCustomerQuota.js"),
            &[],
        ),
        run(
            &router.replace("buildPlan(input)", "buildPlan(input, reserveCustomerQuota)"),
            &[],
        ),
        run(
            &router.replace("./reserveCustomerQuota.js", "./normalize.js"),
            &[],
        ),
        run(
            &router.replace(
                "reserveCustomerQuota(batch)",
                "'reserveCustomerQuota(batch)'",
            ),
            &[],
        ),
    ] {
        assert!(
            omitted.contains("if (!checkQuota(input)) return false"),
            "{omitted}"
        );
        assert!(
            !omitted.contains("function buildPlan(input)") && !omitted.contains("offline ?"),
            "{omitted}"
        );
    }
    assert_both(lookup(
        router,
        "buildPlan reserveCustomerQuota normalize checkQuota",
        &[],
    ));
}

#[test]
fn loader_entry_requires_a_real_import_and_member_invocation() {
    let loader = "class TableLoader:
    def load(self, name):
        source = read_source(name)
        if name in self.bytecode_cache:
            return self.bytecode_cache[name]
        table = compile_table(source)
        self.bytecode_cache[name] = table
        return table
";
    let manager = "from .loaders import TableLoader
class Manager:
    def __init__(self, loader: TableLoader):
        self.backend = loader
        self.memo = {}

    def _load_template(self, name):
        if name not in self.memo:
            self.memo[name] = self.backend.load(name)
        return self.memo[name]

    def _load_template_text(self, name):
        return self.memo[name].text

    def _load_template_path(self, name):
        return self.memo[name].path

    def _load_template_keys(self):
        return list(self.memo)
";
    let run = |source: &str| {
        search(
            &[("loaders.py", loader), ("manager.py", source)],
            "_load_template TableLoader load bytecode_cache compile_table read_source",
            &[],
        )
    };
    let typed = manager.replace(
        "from .loaders",
        "from __future__ import annotations\nfrom typing import TYPE_CHECKING\nif TYPE_CHECKING:\n    from .loaders",
    );
    for out in [run(manager), run(&typed)] {
        let (primary, related) = out.split_once("Related definition").expect(&out);
        assert!(
            primary.contains("self.bytecode_cache[name] = table"),
            "{out}"
        );
        assert!(
            related.contains("if name not in self.memo:")
                && related.contains("self.backend.load(name)"),
            "{out}"
        );
        assert!(
            !out.contains("called from") && !out.contains("_load_template_keys"),
            "{out}"
        );
    }
    for other in [
        manager.replace("from .loaders", "from .other"),
        manager.replace("from .loaders", "# from .loaders"),
        manager.replace("self.backend.load(name)", "self.backend.load"),
    ] {
        let out = run(&other);
        assert!(
            out.contains("self.bytecode_cache[name] = table")
                && !out.contains("def _load_template("),
            "{out}"
        );
    }
}

#[test]
fn ruby_singleton_and_instance_pair_must_share_the_same_class() {
    let queue = "class PackageQueue
  def self.remove_all(key)
    open(key) { |session| session.remove_all }
  end
  def remove_all
    messages.each { |m| m.remove unless m.removed? }
  end
  def reset
    items.each { |item| item.removed = false }
  end
end
";
    let run = |source: &str, flags: &[&str]| {
        search(
            &[("ops.rb", source)],
            "PackageQueue remove_all open session",
            flags,
        )
    };
    let out = run(queue, &[]);
    let (primary, related) = out.split_once("Related definition").expect(&out);
    assert!(
        primary.contains("session.remove_all") && related.contains("m.remove unless m.removed?"),
        "{out}"
    );
    assert!(
        !out.contains("Follow-up:") && !out.contains("called from"),
        "{out}"
    );
    for omitted in [
        run(queue, &["--max-results", "1"]),
        run(
            &queue.replace(
                "  def remove_all",
                "end\n\nclass OtherQueue\n  def remove_all",
            ),
            &[],
        ),
        run(
            &queue.replace(
                "  def reset",
                "  def remove_all\n    raise IOError\n  end\n  def reset",
            ),
            &[],
        ),
    ] {
        assert!(
            omitted.contains("session.remove_all")
                && !omitted.contains("m.remove unless m.removed?"),
            "{omitted}"
        );
    }
}
