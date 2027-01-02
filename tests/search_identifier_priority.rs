//! The ordinary outline should still find intact names in a sea of stem hits.
use std::{fs, path::Path, process::Command};

fn search(root: &Path, query: &str, args: &[&str], workers: &str) -> String {
    let home = tempfile::tempdir().unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(root)
        .env("HOME", home.path())
        .env("TMPDIR", home.path())
        .env("RAYON_NUM_THREADS", workers)
        .env("NO_COLOR", "1")
        .env("PROBE_ENABLE_LSP", "0")
        .env("PROBE_LSP_SOCKET_PATH", home.path().join("absent.sock"))
        .args(["search", query, ".", "--max-tokens", "5000"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

fn fragments(root: &Path, count: usize) {
    for i in 0..count {
        fs::write(
            root.join(format!("partial{i}.py")),
            "def retry_window(limit):\n    return window(limit.retry)\n",
        )
        .unwrap();
    }
}

#[test]
fn intact_uses_survive_file_and_block_selection() {
    let root = tempfile::tempdir().unwrap();
    fragments(root.path(), 410);
    fs::write(root.path().join("publish.ts"), "export function publishEvent(request: any) {\n    return dispatch(request.RetryWindowLimit)\n}\n").unwrap();
    fs::write(
        root.path().join("config.py"),
        "def fetch(source):\n    return source['RetryWindowLimit']\n",
    )
    .unwrap();
    let page = search(root.path(), "RetryWindowLimit", &[], "1");
    assert!(page.contains("dispatch(request.RetryWindowLimit)"));
    assert!(page.contains("source['RetryWindowLimit']"));
    assert!(page.contains("return window(limit.retry)"));
    assert_eq!(page, search(root.path(), "RetryWindowLimit", &[], "4"));
    let first = search(
        root.path(),
        "RetryWindowLimit",
        &["--max-results", "1"],
        "2",
    );
    assert!(
        first.contains("RetryWindowLimit)") || first.contains("source['RetryWindowLimit']"),
        "{first}"
    );
    assert!(!first.contains("return window(limit.retry)"));
    assert!(first.contains("--session new:"));
}

#[test]
fn strings_do_not_hide_the_implementation_or_add_a_page_cap() {
    for name in ["update_user_balance", "updateUserBalanceInternal"] {
        let root = tempfile::tempdir().unwrap();
        for i in 0..30 {
            fs::write(
                root.path().join(format!("weak{i}.py")),
                "def update(user):\n    return user.balance\n",
            )
            .unwrap();
        }
        for i in 0..2 {
            fs::write(
                root.path().join(format!("api{i}.py")),
                "KEY = 'updateUserBalance'\n",
            )
            .unwrap();
        }
        fs::write(root.path().join("ledger.py"),format!("def {name}(account, amount):\n    account.balance += amount\n    return account.save()\n")).unwrap();
        let page = search(root.path(), "updateUserBalance", &[], "2");
        assert!(page.contains("return account.save()"), "{page}");
        assert!(
            !page.contains("Implementation matches shown first"),
            "{page}"
        );
    }
}

#[test]
fn partial_matches_remain_searchable_without_an_intact_name() {
    let root = tempfile::tempdir().unwrap();
    fragments(root.path(), 8);
    let page = search(root.path(), "RetryWindowLimit", &[], "2");
    assert!(page.contains("return window(limit.retry)"), "{page}");
    let exact = search(root.path(), "RetryWindowLimit", &["--exact"], "2");
    assert!(!exact.contains("return window(limit.retry)"), "{exact}");
}

#[test]
fn a_longer_name_can_also_change_case_and_separators() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("metadata0.py"), "API_NAME = 'updateUserBalance' # process incoming ledger state and resolve the next endpoint with this key before dispatching to account operations\n").unwrap();
    for name in [
        "UpdateUserBalanceInternal",
        "update_user_balance_internal",
        "updateUserBalanceInternal",
        "update_user_balance",
    ] {
        fs::write(root.path().join("account.py"), format!("def {name}(account, amount):\n    account.balance += amount\n    return account.save()\n")).unwrap();
        let page = search(
            root.path(),
            "updateUserBalance",
            &["--max-results", "1"],
            "2",
        );
        assert!(page.contains("return account.save()"), "{name}: {page}");
    }
}

#[test]
fn intact_method_survives_the_identifier_file_scan_limit() {
    let root = tempfile::tempdir().unwrap();
    // Fill the first 192 files with matching filenames and split spellings.
    for i in 0..200 {
        fs::write(
            root.path().join(format!("retry_window_limit_{i}.py")),
            "def retry_window_limit(record):\n    return record.limit\n",
        )
        .unwrap();
    }
    fs::write(
        root.path().join("zones.py"),
        "class Zone:\n    def RetryWindowLimit(self, record):\n        return self.policy(record)\n",
    )
    .unwrap();
    let args = ["--max-results", "1"];
    let first = search(root.path(), "RetryWindowLimit", &args, "1");
    assert!(
        first.contains("In Zone") && first.contains("return self.policy(record)"),
        "{first}"
    );
    assert_eq!(first, search(root.path(), "RetryWindowLimit", &args, "4"));
}

#[test]
fn ambiguous_methods_show_both_bodies_or_keep_the_alternative_read() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("ledger.py"),
        "class Wallet:
    def updateUserBalance(self, amount):
        adjusted = self.adjust(amount)
        self.total += adjusted
        return self.save()

class Ledger:
    def updateUserBalance(self, amount):
        change = self.convert(amount)
        self.balance += change
        return self.flush()
",
    )
    .unwrap();
    let page = search(root.path(), "updateUserBalance", &[], "2");
    let with_lsp = search(root.path(), "updateUserBalance", &["--lsp"], "2");
    for (owner, body) in [
        ("Wallet", "self.total += adjusted"),
        ("Ledger", "self.balance += change"),
    ] {
        assert!(
            page.contains(&format!("Candidate (owner unverified)\nIn {owner}")),
            "{page}"
        );
        assert!(page.contains(body), "{page}");
        assert!(with_lsp.contains(body), "{with_lsp}");
    }

    // One body and an alternative signature fit in 200 bytes. Both bodies need 260.
    let narrow = search(
        root.path(),
        "updateUserBalance",
        &["--max-bytes", "200"],
        "2",
    );
    assert_eq!(
        narrow.matches("def updateUserBalance").count(),
        2,
        "{narrow}"
    );
    assert_ne!(
        narrow.contains("return self.save()"),
        narrow.contains("return self.flush()"),
        "{narrow}"
    );
    assert!(
        narrow.contains("Alternative") && narrow.contains(r#""tool":"extract""#),
        "{narrow}"
    );
}

#[test]
fn same_receiver_call_keeps_arguments_and_rebinding_blocks_promotion() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("invoice.py");
    let code = "class Invoice:
    def register_fee(self, rule, mode):
        self.rules.append((rule, mode))

    def setup(self, amount):
        self.register_fee(
            lambda total: total + amount,
            mode='deferred',
        )
        self.active = True

class Battery:
    def record(self, invoice):
        invoice.register_fee(3, 'foreign')
";
    fs::write(&path, code).unwrap();
    let page = search(root.path(), "register_fee", &["--session", "new"], "1");
    assert!(
        page.contains("mode='deferred'") && page.contains("self.active = True"),
        "{page}"
    );
    assert!(
        !page.contains("'foreign'") && !page.contains("setup · 6 lines"),
        "{page}"
    );
    let narrow = search(root.path(), "register_fee", &["--max-results", "1"], "1");
    assert!(
        narrow.contains("self.rules.append") && !narrow.contains("'deferred'"),
        "{narrow}"
    );
    fs::write(&path,code.replace("class Invoice:", "class Invoice:\n    def __init__(self, other):\n        self.register_fee = other.handle")).unwrap();
    let rebound = search(root.path(), "register_fee", &[], "2");
    assert!(!rebound.contains("'deferred'"), "{rebound}");
}

#[test]
fn a_method_and_its_call_on_one_row_are_both_visible() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("ledger.js"),
    "class Wallet {
    updateUserBalance(amount) { return this.adjust(amount); } charge() { return this.updateUserBalance(42); }
}
class Ledger {
    updateUserBalance(amount) {
        return this.convert(amount);
    }
}
").unwrap();
    let page = search(root.path(), "updateUserBalance", &["--session", "new"], "1");
    assert!(
        page.contains("this.adjust(amount)")
            && page.contains("this.updateUserBalance(42)")
            && page.contains("this.convert(amount)"),
        "{page}"
    );
}

#[test]
fn a_static_this_is_not_an_instance_receiver() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("cash.js"),
        "class Invoice {
    buildSession(user) {
        return user.id;
    }
    static reconnect(user) {
        this.buildSession(user);
        audit(user);
    }
}
",
    )
    .unwrap();
    let page = search(root.path(), "buildSession", &[], "2");
    assert!(
        page.contains("return user.id") && !page.contains("audit(user)"),
        "{page}"
    );
}

#[test]
fn a_local_helper_may_fill_a_short_outline_but_a_large_body_stays_compact() {
    let root = tempfile::tempdir().unwrap();
    let source = |n: usize| {
        let updates = (0..n)
            .map(|i| format!("                    totals[name]['n{i}'] += value[{i}]\n"))
            .collect::<String>();
        format!(
            "def merge_counts(items):
    def accumulate(totals, delta):
        if delta is None:
            return
        totals['total'] += delta.get('total',0)
        for name, value in delta.items():
            if name != 'total':
                if name not in totals:
                    totals[name] = value.copy()
                else:
{updates}
    combined = {{'total': 0}}
    for item in items:
        if item.active:
            accumulate(combined, item.stats)
    return combined
"
        )
    };
    let path = root.path().join("rollup.py");
    fs::write(&path, source(32)).unwrap();
    let page = search(root.path(), "merge_counts", &[], "2");
    assert!(
        page.contains("value[23]") && page.contains("accumulate(combined, item.stats)"),
        "{page}"
    );
    let limited = search(root.path(), "merge_counts", &["--max-bytes", "950"], "2");
    assert!(
        limited.contains("def merge_counts") && !limited.contains("value[23]"),
        "{limited}"
    );
    fs::write(path, source(100)).unwrap();
    let large = search(root.path(), "merge_counts", &[], "2");
    assert!(
        large.contains("outline") && !large.contains("value[23]"),
        "{large}"
    );
}
