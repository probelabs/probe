//! Only count implementation rows. An alternative signature or read hint cannot satisfy these checks.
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
fn nested_constant_follows_memoized_method_only_for_an_invocation() {
    let prices = r#"module Workshop
  module Pricing
    def self.current_rate
      @rate ||= effective_rate
    end

    def self.effective_rate
      ENV.fetch("CHARGE_RATE", 137).to_i
    end
  end
end
"#;
    let run = |body: &str| {
        let caller = format!("module Workshop\n  def self.estimate_charge(invoice)\n    rate = {body}\n    invoice.units * rate + 73\n  end\nend\n");
        let text = search(
            &[("prices.rb", prices), ("billing.rb", &caller)],
            "estimate_charge Pricing current_rate",
        );
        assert!(text.contains("invoice.units * rate + 73"), "{text}");
        text
    };
    let page = run("Pricing.current_rate");
    assert!(
        page.contains("@rate ||= effective_rate") && page.contains("137).to_i"),
        "{page}"
    );
    assert!(!run("defined?(Pricing.current_rate) ? 2 : 1").contains("137).to_i"));
}

#[test]
fn forwarded_arguments_must_fit_the_parent_method() {
    let run = |arguments: &str| {
        let caller = "module Workshop
  class Exporter < Batch
    def price_rows(items)
      rows = super(items)
      rows.reject(&:zero?)
    end
  end
end
";
        let parent=format!("module Workshop\n  class Batch\n    def price_rows({arguments})\n      items.map {{ |item| item.cost * 37 }}\n    end\n  end\nend\n");
        let page = search(
            &[("exporter.rb", caller), ("batch.rb", &parent)],
            "Exporter price_rows items",
        );
        assert!(page.contains("rows.reject"), "{page}");
        page.contains("item.cost * 37")
    };
    assert!(run("items"));
    assert!(!run("items, tax"));
}

#[test]
fn consecutive_operations_share_the_returned_value_and_receiver() {
    let rules = "class Rates:
    def normalize_amount(self, amount):
        return max(amount, 0)

    def apply_tax(self, amount):
        return amount * 1.07
";
    let run = |body: &str| {
        let entry = format!("def bill_customer(rates, amount):\n{body}\n");
        let page = search(
            &[("billing.py", &entry), ("rates.py", rules)],
            "What happens to the amount after bill_customer normalizes it?",
        );
        assert!(page.contains("max(amount, 0)"), "{page}");
        page.contains("amount * 1.07")
    };
    assert!(run(
        "    amount = rates.normalize_amount(amount)\n    return rates.apply_tax(amount)"
    ));
    for body in [
        "    amount = rates.normalize_amount(amount)\n    rates = Alternate()\n    return rates.apply_tax(amount)",
        "    amount = rates.normalize_amount(amount)\n    amount = 0\n    return rates.apply_tax(amount)",
        "    if amount > 0:\n        return rates.normalize_amount(amount)\n    return rates.apply_tax(amount)",
        "    rates = Alternate()\n    amount = rates.normalize_amount(amount)\n    return rates.apply_tax(amount)",
    ] {
        assert!(!run(body), "{body}");
    }
}

#[test]
fn keyword_decision_keeps_literal_defaults_and_skips_logging() {
    let output = search(
        &[
            (
                "jobs.py",
                "def submit(item, n, config):\n    if n >= config.max_attempts:\n        return False\n    pause = config.wait_step * n\n    schedule(item, pause)\n    return True\n",
            ),
            ("options.py", "class Options:\n    max_attempts = 7\n    wait_step = 23\n"),
            ("trace.py", "def audit(config):\n    print('schedule', config.max_attempts, config.wait_step)\n"),
        ],
        "max_attempts wait_step schedule",
    );
    for row in [
        "return False",
        "schedule(item, pause)",
        "max_attempts = 7",
        "wait_step = 23",
    ] {
        assert!(output.contains(row), "{output}");
    }
    assert!(!output.contains("print('schedule'"), "{output}");
}

#[test]
fn exact_closure_name_preserves_module_state_and_returned_body() {
    let output = search(
        &[(
            "library.ts",
            r#"export const allocateSlot = (() => {
  const active = new Set<string>();
  return (name: string) => {
    if (active.has(name)) return false;
    active.add(name);
    return true;
  };
})();"#,
        )],
        "allocateSlot",
    );
    for row in ["new Set<string>()", "active.has(name)", "active.add(name)"] {
        assert!(output.contains(row), "{output}");
    }
}

#[test]
fn exported_pipeline_follows_only_the_actual_commonjs_bindings() {
    let caller = r#"const { readPayload, parseEnvelope } = require("./codec.js");
exports.dispatchPacket = input => {
  if (!input) {
    return null;
  }
  const payload = readPayload(input);
  const packet = parseEnvelope(payload);
  if (packet === null) {
    return null;
  }
  return packet.body;
};
"#;
    let helpers = r#"exports.readPayload = input => {
  return input.trim();
};
exports.parseEnvelope = payload => {
  if (!payload.startsWith("v1:")) {
    return null;
  }
  return { body: payload.slice(3) };
};
"#;
    let run = |defs: &str| {
        search(
            &[("dispatch.js", caller), ("codec.js", defs)],
            "dispatchPacket invalid packet",
        )
    };
    let result = run(helpers);
    assert!(
        result.contains("return input.trim()") && result.contains("body: payload.slice(3)"),
        "{result}"
    );
    let replaced = run(&format!("{helpers}module.exports = replacement;\n"));
    assert!(
        !replaced.contains("return input.trim()") && !replaced.contains("body: payload.slice(3)"),
        "{replaced}"
    );
}

#[test]
fn compact_guard_keeps_successful_writes_to_the_guarded_buffer() {
    let fields = (0..48)
        .map(|i| format!("        Field{i}: in.Field{i},\n"))
        .collect::<String>();
    let code = r#"package spool
func stagePacket(buf *Buffer, in Input, stats *Stats) error {
    if in.Empty() {
        return ErrInvalid
    }
    if in.Account == "" || in.Channel == "" {
        return ErrInvalid
    }
    packet := Packet{
FIELDS    }
    raw, err := packet.Encode()
    if err != nil {
        return err
    }
    if len(buf.pending) == 0 {
        buf.header = packet.Header()
    }
    if buf.used + len(raw) > buf.byteLimit {
        if len(buf.pending) == 0 {
            buf.header = nil
        }
        return ErrOverflow
    }

    buf.used += len(raw)
    buf.pending = append(buf.pending, raw)

    return nil
}
"#
    .replace("FIELDS", &fields);
    let result = search(&[("spool.go", &code)], "stagePacket byteLimit ErrOverflow");
    assert!(
        result.contains("return ErrOverflow")
            && result.contains("buf.used += len(raw)")
            && result.contains("buf.pending = append"),
        "{result}"
    );
    assert!(!result.contains("Field24:"), "{result}");
}
