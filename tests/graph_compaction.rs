//! Standalone graph replies with enough room to show every source row.
use probe_code::search::context_graph::related;

const STORE: &str = r#"class Store:
    def __init__(self):
        self.rows = []

    def insert(self, row):
        self.rows.append(row)

    def clear(self):
        self.rows.clear()
"#;

fn columns() -> String {
    (0..20)
        .map(|i| format!("        writer.column(\"field_{i}\")\n"))
        .collect()
}

fn graph(query: &str, source: &str) -> String {
    let tree = tempfile::tempdir().unwrap();
    std::fs::write(tree.path().join("store.py"), source).unwrap();
    let reply = related(query, tree.path(), 2000, &[], false).unwrap();
    assert!(!reply.contains("(token limit)"), "{reply}");
    reply
}

fn assert_rows(reply: &str, rows: &[&str]) {
    for &row in rows {
        assert!(
            reply.lines().any(|line| line.ends_with(row)),
            "Missing {row}\n{reply}"
        );
    }
}

#[test]
fn only_the_three_name_query_drops_the_unrelated_export_method() {
    let source = format!(
        "{STORE}\n    def export(self, writer):\n{}        writer.write(self.rows)\n",
        columns()
    );
    let pair = graph("Store insert", &source);
    let triple = graph("Store insert clear", &source);
    for (reply, expected) in [(&pair, source.as_str()), (&triple, STORE)] {
        for (i, row) in expected.lines().enumerate() {
            if !row.is_empty() {
                assert!(reply.contains(&format!("{} {row}\n", i + 1)), "{reply}");
            }
        }
    }
    for omitted in ["def export", "writer.column", "writer.write"] {
        assert!(!triple.contains(omitted), "{triple}");
    }
}

#[test]
fn two_operations_share_a_callback_without_calling_it_directly() {
    let stats: String = (0..20)
        .map(|i| format!("        self.stats.record(event.field_{i})\n"))
        .collect();
    let source = format!(
        r#"class Store:
    def insert(self, row):
        self.enqueue(row)

    def enqueue(self, row):
        self.queue.push(row, done=self.notify)

    def notify(self, event):
{stats}        self.listener(event)

    def clear(self):
        self.enqueue(None)
"#
    );
    let reply = graph("Store insert clear", &source);
    assert_rows(
        &reply,
        &[
            "self.queue.push(row, done=self.notify)",
            "self.enqueue(row)",
            "self.enqueue(None)",
            "def notify(self, event):",
            "self.listener(event)",
        ],
    );
}

#[test]
fn a_unique_hit_keeps_its_guard_and_decorated_method() {
    let source = format!(
        r#"{STORE}
    @transaction
    @audit
    def export(self, writer):
{}        if writer.ready():
            writer.persist(self.rows)
        writer.flush()
        writer.close()
        self.rows.clear()
        self.exported = True
        return writer.count()
"#,
        columns()
    );
    let by_decorator = graph("Store insert transaction", &source);
    assert_rows(
        &by_decorator,
        &["@transaction", "@audit", "def export(self, writer):"],
    );
    let reply = graph("Store insert persist", &source);
    assert_rows(
        &reply,
        &[
            "@transaction",
            "@audit",
            "def export(self, writer):",
            "if writer.ready():",
            "writer.persist(self.rows)",
        ],
    );
}

#[test]
fn a_secondary_caller_keeps_a_distant_call_to_a_displayed_helper() {
    let source = format!(
        r#"{STORE}
    def export(self, writer):
        if writer.ready():
{}            self.insert(writer.header())
        self.finish(writer)
        writer.close()

    def finish(self, writer):
        writer.write(self.rows)
"#,
        columns().replace("        writer.", "            writer.")
    );
    let reply = graph("Store insert clear", &source);
    assert_rows(
        &reply,
        &[
            "def export(self, writer):",
            "if writer.ready():",
            "self.insert(writer.header())",
            "self.finish(writer)",
            "def finish(self, writer):",
            "writer.write(self.rows)",
        ],
    );
}

#[test]
fn long_type_keeps_referenced_fields_without_every_field_of_the_same_type() {
    let fields: String = (0..24).map(|i| format!("    Extra{i} int\n")).collect();
    let source = format!("package store\ntype Ledger struct {{\n{fields}    Balance int\n}}\n\nfunc (l *Ledger) Add(n int) {{ l.Balance += n }}\nfunc (l *Ledger) Read() int {{ return l.Balance }}\n");
    let tree = tempfile::tempdir().unwrap();
    std::fs::write(tree.path().join("store.go"), source).unwrap();
    let reply = related("Ledger Add Read", tree.path(), 2000, &[], false).unwrap();
    assert_rows(
        &reply,
        &[
            "type Ledger struct {",
            "Balance int",
            "l.Balance += n }",
            "return l.Balance }",
        ],
    );
    assert!(!reply.contains("Extra18 int"), "{reply}");

    let literal = format!("package store\ntype Ledger struct {{\n{fields}    Balance int\n}}\n\nfunc NewLedger(n int) Ledger {{ return Ledger{{Balance: n}} }}\nfunc (l *Ledger) Reset() {{ *l = Ledger{{Balance: 0}} }}\n");
    std::fs::write(tree.path().join("store.go"), literal).unwrap();
    let reply = related("Ledger NewLedger Reset", tree.path(), 2000, &[], false).unwrap();
    assert_rows(
        &reply,
        &[
            "Balance int",
            "return Ledger{Balance: n} }",
            "*l = Ledger{Balance: 0} }",
        ],
    );
    assert!(!reply.contains("Extra18 int"), "{reply}");
}

#[test]
fn a_module_body_is_executable_even_when_the_parser_calls_it_an_owner() {
    let source = format!(
        "def begin(): pass\ndef finish(): pass\ndef close(): pass\n{}if enabled:\n{}    begin()\n    finish()\n    close()\n",
        "prepare()\n".repeat(6), "    step()\n".repeat(12)
    );
    let reply = graph("begin finish close", &source);
    assert_rows(
        &reply,
        &["if enabled:", "    begin()", "    finish()", "    close()"],
    );
}

#[test]
fn a_struct_field_retains_its_compilation_condition() {
    let tree = tempfile::tempdir().unwrap();
    let fields: String = (0..20).map(|i| format!("    extra_{i}: i32,\n")).collect();
    let source = format!(
        r#"struct Ledger {{
{fields}    #[cfg(feature = "report")]
    balance: i32,
}}
impl Ledger {{
    fn add(&mut self, value: i32) {{ self.balance += value; }}
    fn read(&self) -> i32 {{ self.balance }}
}}
"#
    );
    std::fs::write(tree.path().join("ledger.rs"), source).unwrap();
    let reply = related("Ledger add read", tree.path(), 2000, &[], false).unwrap();
    assert_rows(
        &reply,
        &[
            "#[cfg(feature = \"report\")]",
            "balance: i32,",
            "self.balance += value; }",
            "self.balance }",
        ],
    );
    assert!(!reply.contains("extra_15:"), "{reply}");
}
