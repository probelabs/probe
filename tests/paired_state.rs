//! Pair related state operations without implying a direct call.
use std::{fs, process::Command};

fn search(files: &[(&str, &str)], query: &str, flags: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (file, body) in files {
        fs::write(dir.path().join(file), body).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .env("HOME", dir.path())
        .args(["search", query, ".", "--format", "outline"])
        .args(flags)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

const SOURCE: &str = r#"module Dispatch
  def attach(key, hook)
    @handlers = {} unless defined? @handlers
    @handlers[key] = hook
  end

  def activate(value=true)
    @armed = value
  end

  def send_events(payload)
    if @armed
      if defined? @handlers
        @handlers.each do |_, handler|
          handler.call(payload)
        end
      end
      @armed = false
    end
  end
end
"#;
const QUERY: &str = "Dispatch activate send_events handler";

#[test]
fn reads_include_requested_writer_and_registered_callback() {
    let files = [("dispatch.rb", SOURCE)];
    let out = search(&files, QUERY, &[]);
    assert!(out.contains("handler.call(payload)"), "{out}");
    assert!(out.contains("@armed = value"), "{out}");
    assert!(out.contains("@handlers[key] = hook"), "{out}");
    let limited = search(&files, QUERY, &["--max-results", "1"]);
    assert!(!limited.contains("@handlers[key] = hook"), "{limited}");
}

#[test]
fn competing_writers_and_unrelated_receivers_stay_hidden() {
    for body in [
        SOURCE.replace(
            "  def activate",
            "  def replace(hooks)\n    @handlers = hooks\n  end\n  def activate",
        ),
        SOURCE.replace("@handlers[key] = hook", "remote.handlers[key] = hook"),
        SOURCE.replace(
            "  def activate",
            "  private def replace(hooks)\n    @handlers = hooks\n  end\n  def activate",
        ),
        SOURCE
            .replace("  def attach", "  class Nested\n  def attach")
            .replace("  def activate", "  end\n  def activate"),
    ] {
        let out = search(&[("dispatch.rb", &body)], QUERY, &[]);
        assert!(!out.contains("handlers[key] = hook"), "{out}");
    }
}

#[test]
fn a_reset_and_its_guarded_transition_use_the_same_two_fields() {
    let body = r#"class Worker
  def retry
    @running = false
    @failure = nil
  end

  def perform_job(job)
    if @running
      if @failure
        raise @failure
      end
      return
    end
    @running = true
    @failure = job.run
  end
end
"#;
    let out = search(&[("worker.rb", body)], "Worker perform retry failure", &[]);
    assert!(out.contains("@failure = nil"), "{out}");
    assert!(out.contains("raise @failure"), "{out}");
}

#[test]
fn reset_pairing_requires_same_receiver_and_lexical_scope() {
    let py = r#"class Worker:
    def retry(self):
        self.running = False
        self.failure = None
    def perform_job(self, job):
        if self.running:
            if self.failure:
                raise self.failure
            return
        self.running = True
        self.failure = job.run()
"#;
    let js = r#"class Worker {
    retry() {
        this.running = false
        this.failure = null
    }
    perform_job(job) {
        if (this.running) {
            if (this.failure) throw this.failure
            return
        }
        this.running = true
        this.failure = job.run()
    }
}
"#;
    let query = "Worker perform retry failure";
    for (file, src) in [("worker.py", py), ("worker.js", js)] {
        let out = search(&[(file, src)], query, &[]);
        assert!(out.contains("job.run()"), "{out}");
        assert!(out.contains("Related definition"), "{out}");
    }
    for (file, body) in [
        (
            "worker.py",
            py.replace("if self.running:", "self = job\n        if self.running:"),
        ),
        (
            "worker.js",
            js.replace("perform_job(job)", "static perform_job(job)"),
        ),
        (
            "worker.js",
            js.replace(
                "if (this.running)",
                "const defer = () => { if (this.running)",
            )
            .replace("job.run()", "job.run() }"),
        ),
        (
            "worker.js",
            js.replace("if (this.running)", "if (job.running)"),
        ),
    ] {
        let out = search(&[(file, &body)], query, &[]);
        assert!(!out.contains("job.run()"), "{out}");
    }
}

#[test]
fn competing_writes_include_patterns_and_indexed_updates_but_not_reads() {
    for (statement, expected) in [
        ("@handlers, @other = hooks", false),
        ("@other, @handlers = hooks", false),
        ("@handlers[k] ||= hooks", false),
        ("@other, @temp = @handlers, hooks", true),
    ] {
        let body = SOURCE.replace(
            "  def activate",
            &format!("  def replace(hooks)\n    {statement}\n  end\n  def activate"),
        );
        let out = search(&[("dispatch.rb", &body)], QUERY, &[]);
        assert_eq!(
            out.contains("@handlers[key] = hook"),
            expected,
            "{statement}: {out}"
        );
    }
}

#[test]
fn destructured_writes_do_not_look_like_a_unique_registration() {
    let py = r#"class Dispatch:
    def attach(self, key, hook):
        self.handlers[key] = hook
    def activate(self, value):
        self.armed = value
    def send_events(self, payload):
        if self.armed:
            if self.handlers:
                for handler in self.handlers.values():
                    handler(payload)
            self.armed = False
    def replace(self, hooks):
        STATEMENT
"#;
    let js = r#"class Dispatch {
    attach(key, hook) {
        this.handlers[key] = hook
    }
    activate(value) {
        this.armed = value
    }
    send_events(payload) {
        if (this.armed) {
            if (this.handlers) {
                for (const handler of this.handlers) handler(payload)
            }
            this.armed = false
        }
    }
    STATEMENT
}
"#;
    for (file, template, statement, expected) in [
        ("dispatch.py", py, "self.other = hooks", true),
        (
            "dispatch.py",
            py,
            "self.handlers, self.other = hooks",
            false,
        ),
        ("dispatch.py", py, "self.handlers[k] += hooks", false),
        (
            "dispatch.js",
            js,
            "replace(hooks) { this.other = hooks }",
            true,
        ),
        (
            "dispatch.js",
            js,
            "replace(hooks) { ({pair:this.handlers} = hooks) }",
            false,
        ),
        (
            "dispatch.js",
            js,
            "replace(hooks) { this.handlers[k]++ }",
            false,
        ),
        (
            "dispatch.js",
            js,
            "replace = (hooks) => { this.handlers = hooks }",
            false,
        ),
    ] {
        let body = template.replace("STATEMENT", statement);
        let out = search(
            &[(file, &body)],
            "Dispatch send_events activate handler",
            &[],
        );
        assert_eq!(
            out.contains("handlers[key] = hook"),
            expected,
            "{statement}: {out}"
        );
    }
}
