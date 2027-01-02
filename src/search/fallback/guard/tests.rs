use super::*;

const SOURCE: &str = "class BufferPool {
  drain() {
    if (!this.buffers.length) {
      return;
    }
    publish(this.buffers);
  }
  enqueue(item) {
    defer(() => {
      this.buffers.push(item);
      this.drain();
    });
  }
}
";

fn fixture(file: &Path, source: &str, end: usize) -> SearchResult {
    fixture_at(file, source, 2, end)
}

fn fixture_at(file: &Path, source: &str, start: usize, end: usize) -> SearchResult {
    std::fs::write(file, source).unwrap();
    SearchResult {
        file: file.to_string_lossy().into_owned(),
        lines: (start, end),
        code: source
            .lines()
            .take(end)
            .skip(start - 1)
            .collect::<Vec<_>>()
            .join("\n"),
        matched_lines: Some(vec![1]),
        ..Default::default()
    }
}

fn options(path: &Path) -> SearchOptions<'_> {
    SearchOptions {
        path,
        queries: &[],
        files_only: false,
        custom_ignores: &[],
        exclude_filenames: false,
        reranker: "bm25",
        frequency_search: false,
        exact: false,
        language: None,
        max_results: Some(5),
        max_bytes: None,
        max_tokens: None,
        allow_tests: false,
        no_merge: false,
        merge_threshold: None,
        dry_run: false,
        session: None,
        timeout: 30,
        question: None,
        no_gitignore: false,
        lsp: false,
    }
}

#[test]
fn includes_only_the_short_caller_that_changes_the_checked_state() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("pool.ts");
    let mut page = vec![fixture(&file, SOURCE, 7)];
    let scope = HashSet::from([file.clone()]);
    guard_caller(&mut page, &options(&file), &scope);
    assert_eq!(page.len(), 2);
    assert_eq!(page[1].lines, (8, 13));
    assert_eq!(page[1].context_role, Some(ContextRole::Support));
    assert!(page[1].code.contains("this.buffers.push(item);"));
    guard_caller(&mut page, &options(&file), &scope);
    assert_eq!(page.len(), 2);
}

const CHANNEL: &str = "class Channel:
    def transmit(self):
        if not self.ready:
            return
        notify()
    def enable(self):
        self.ready = True
        self.transmit()
";

#[test]
fn accepts_direct_assignment_on_a_bound_receiver() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("channel.py");

    let mut page = vec![fixture(&file, CHANNEL, 5)];
    guard_caller(&mut page, &options(&file), &HashSet::from([file.clone()]));
    assert_eq!(page.len(), 2);
    assert_eq!(page[1].lines, (6, 8));
}

#[test]
fn rejects_ambiguous_or_unconnected_writes() {
    let dir = tempfile::tempdir().unwrap();
    for (i, source) in [
        SOURCE.replace("this.buffers.push", "this.pending.push"),
        SOURCE.replace("this.buffers.push", "this.peer.buffers.push"),
        SOURCE.replace("this.drain()", "other.drain()"),
        SOURCE.replace("this.drain()", "this.drain"),
        SOURCE.replace("this.drain()", "this.reset(); this.drain()"),
        SOURCE.replace("defer(() =>", "defer(function()"),
        SOURCE.replace("enqueue(item)", "static enqueue(item)"),
        SOURCE.replace(
            "enqueue(item)",
            "clear = () => { this.buffers.clear(); this.drain(); };\n  enqueue(item)",
        ),
        SOURCE.replace("enqueue(item)", "drain() {}\n  enqueue(item)"),
        SOURCE.replace(
            "enqueue(item)",
            "clear() { this.buffers.clear(); this.drain(); }\n  enqueue(item)",
        ),
        SOURCE.replace(
            "enqueue(item)",
            "reset() { this.drain = swap; }\n  enqueue(item)",
        ),
    ]
    .iter()
    .enumerate()
    {
        let file = dir.path().join(format!("pool{i}.ts"));
        let mut page = vec![fixture(&file, source, 7)];
        guard_caller(&mut page, &options(&file), &HashSet::from([file.clone()]));
        assert_eq!(page.len(), 1, "{source}");
    }
}

#[test]
fn respects_scope_tests_and_remaining_limits() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("pool.ts");
    let mut page = vec![fixture(&file, SOURCE, 7)];
    let scope = HashSet::from([file.clone()]);
    guard_caller(&mut page, &options(&file), &HashSet::new());
    for limits in [
        SearchOptions {
            files_only: true,
            ..options(&file)
        },
        SearchOptions {
            dry_run: true,
            ..options(&file)
        },
        SearchOptions {
            max_tokens: Some(1),
            ..options(&file)
        },
        SearchOptions {
            max_bytes: Some(page[0].code.len()),
            ..options(&file)
        },
        SearchOptions {
            max_results: Some(1),
            ..options(&file)
        },
    ] {
        guard_caller(&mut page, &limits, &scope);
    }
    assert_eq!(page.len(), 1);
    let file = dir.path().join("pool.test.ts");
    let mut tests = vec![fixture(&file, SOURCE, 7)];
    guard_caller(&mut tests, &options(&file), &HashSet::from([file.clone()]));
    assert_eq!(tests.len(), 1);
}

#[test]
fn decorated_python_methods_compete_by_name_and_behavior() {
    let dir = tempfile::tempdir().unwrap();
    for (i, suffix) in [
        "    @overload\n    def transmit(self): ...\n",
        "    @property\n    def enable(self): return self.ready\n",
        "    @synchronized\n    def reset(self):\n        self.ready = False\n        self.transmit()\n",
    ].iter().enumerate() {
        let file = dir.path().join(format!("channel{i}.py"));
        let mut page = vec![fixture(&file, &format!("{CHANNEL}{suffix}"), 5)];
        guard_caller(&mut page, &options(&file), &HashSet::from([file.clone()]));
        assert_eq!(page.len(), 1, "{suffix}");
    }
}

#[test]
fn rejects_test_ancestors_and_split_rust_impls() {
    let dir = tempfile::tempdir().unwrap();
    let source = "impl Stream {
    fn flush(&self) {
        if !self.ready {
            return;
        }
        notify();
    }
    fn enable(&mut self) {
        self.ready = true;
        self.flush();
    }
}
";
    for (i, (prefix, suffix, expected)) in [
        ("", "", 2),
        ("#[cfg(test)]\nmod helpers {\n", "}\n", 1),
        (
            "",
            "impl Stream { fn resume(&mut self) { self.ready = true; self.flush(); } }\n",
            1,
        ),
    ]
    .iter()
    .enumerate()
    {
        let file = dir.path().join(format!("stream{i}.rs"));
        let start = 2 + prefix.lines().count();
        let mut page = vec![fixture_at(
            &file,
            &format!("{prefix}{source}{suffix}"),
            start,
            start + 5,
        )];
        guard_caller(&mut page, &options(&file), &HashSet::from([file.clone()]));
        assert_eq!(page.len(), *expected, "case {i}");
    }
}
