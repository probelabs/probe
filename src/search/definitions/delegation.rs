//! Recover a short delegation where the wrapper and the operation have the
//! same name. Treat this as related source, never a resolved dispatch.
use super::*;
use support::{range, text};

fn member(n: Node<'_>) -> Option<Node<'_>> {
    ["object", "operand", "value"]
        .into_iter()
        .find_map(|f| n.child_by_field_name(f))
}

// A field's spelling alone is not a type. Use the getter result, field
// declaration or an unconditional constructor assignment in the caller.
fn nominal(d: &Candidate, body: Node, object: Node, src: &str) -> Option<String> {
    let decl = body.parent()?;
    let root = std::iter::successors(Some(decl), |n| n.parent()).last()?;
    if object.kind() == "call_expression" {
        let base = text(support::receiver_binding(decl, src)?, src);
        let f = object.child_by_field_name("function")?;
        if text(f.child_by_field_name("operand")?, src) != base
            || object.child_by_field_name("arguments")?.named_child_count() != 0
        {
            return None;
        }
        let getter = text(f.child_by_field_name("field")?, src);
        if !d.direct.iter().any(|&i| {
            let (name, method, offset) = &d.calls[i];
            *method && name == getter && d.lines.0 + offset == range(f).0
        }) {
            return None;
        }
        let mut cursor = root.walk();
        let mut matches = root.named_children(&mut cursor).filter(|n| {
            n.kind() == "method_declaration"
                && n.child_by_field_name("name").is_some_and(|id| {
                    text(id, src) == getter && evidence::owner(*n, src).0 == d.owner
                })
        });
        let method = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        return Some(
            text(method.child_by_field_name("result")?, src)
                .trim_start_matches('*')
                .to_owned(),
        );
    }
    let field = text(object, src);
    let key = field.strip_prefix("self.")?;
    if key.contains('.') {
        return None;
    }
    let class = std::iter::successors(decl.parent(), |n| n.parent())
        .find(|n| matches!(n.kind(), "class_definition" | "impl_item"))?;
    let mut types = HashSet::new();
    if class.kind() == "impl_item" {
        let mut cursor = root.walk();
        let scope = class.parent()?;
        if scope != root {
            return None;
        }
        for ty in scope.named_children(&mut cursor).filter(|n| {
            n.kind() == "struct_item"
                && n.child_by_field_name("name")
                    .is_some_and(|id| text(id, src) == qualified::owner(d))
        }) {
            let fields = ty.child_by_field_name("body")?;
            let mut cursor = fields.walk();
            let member = fields.named_children(&mut cursor).find(|n| {
                n.child_by_field_name("name")
                    .is_some_and(|id| text(id, src) == key)
            })?;
            let ty = member.child_by_field_name("type")?;
            let id = match ty.kind() {
                "generic_type" => ty.child_by_field_name("type")?,
                "type_identifier" => ty,
                _ => return None,
            };
            let name = text(id, src);
            if selector::connected::shadowed(ty, src, name)
                || selector::connected::shadowed(body, src, name)
            {
                return None;
            }
            types.insert(name);
        }
    } else {
        if text(support::receiver_binding(decl, src)?, src) != "self" {
            return None;
        }
        // Avoid walking an unbounded generated class for a single short call.
        if class.byte_range().len() > 256 * 1024 {
            return None;
        }
        let mut stack = vec![class];
        while let Some(n) = stack.pop() {
            if let Some(lhs) = n.child_by_field_name("left") {
                if support::assignment_targets(lhs)
                    .any(|t| text(t, src) == "self" || (t != lhs && text(t, src) == field))
                {
                    return None;
                }
            }
            if n.kind() == "call"
                && n.child_by_field_name("function")
                    .is_some_and(|f| matches!(text(f, src), "setattr" | "delattr"))
            {
                return None;
            }
            if n.child_by_field_name("left")
                .is_some_and(|lhs| text(lhs, src) == field)
            {
                let call = n.child_by_field_name("right")?;
                let init = n.parent()?.parent()?.parent()?;
                if call.kind() != "call"
                    || init.kind() != "function_definition"
                    || text(init.child_by_field_name("name")?, src) != "__init__"
                    || init.parent()?.parent() != Some(class)
                {
                    return None;
                }
                let ctor = call.child_by_field_name("function")?;
                let name = text(ctor, src);
                if ctor.kind() != "identifier"
                    || !types.is_empty()
                    || text(support::receiver_binding(init, src)?, src) != "self"
                    || !support::references(init, src, None).contains_key(&(name, false))
                {
                    return None;
                }
                types.insert(name);
            }
            let mut cursor = n.walk();
            stack.extend(n.named_children(&mut cursor));
        }
    }
    if types.len() != 1 {
        return None;
    }
    types.into_iter().next().map(str::to_owned)
}

// Repeated calls are useful when both branches delegate to the same
// operation. Decline if a second receiver would change the target.
fn delegate(d: &Candidate, shown: Option<&HashSet<usize>>) -> Option<(String, String)> {
    d.with_body(|body, src| {
        let mut stack = vec![body];
        let mut found = None;
        while let Some(n) = stack.pop() {
            if within::nested_function(n)
                || n.kind().contains("string")
                || n.kind().contains("comment")
            {
                continue;
            }
            if matches!(n.kind(), "call" | "call_expression") {
                let f = n.child_by_field_name("function")?;
                let id = ["field", "attribute", "property"]
                    .iter()
                    .find_map(|field| f.child_by_field_name(field))
                    .unwrap_or(f);
                let name = text(id, src);
                let (lo, hi) = range(n);
                if name.eq_ignore_ascii_case(&d.name)
                    && !n
                        .parent()
                        .is_some_and(|p| matches!(p.kind(), "argument_list" | "arguments"))
                    && shown.is_none_or(|s| (lo..=hi).all(|row| s.contains(&row)))
                {
                    let owner = if f == id {
                        if d.implicit_receiver()
                            || !d.direct.iter().any(|&k| {
                                let (key, m, offset) = &d.calls[k];
                                !*m && key == name && d.lines.0 + offset == lo
                            })
                        {
                            return None;
                        }
                        String::new()
                    } else {
                        nominal(d, body, member(f)?, src)?
                    };
                    let next = (name.to_owned(), owner);
                    if found.as_ref().is_some_and(|v| v != &next) {
                        return None;
                    }
                    found = Some(next);
                }
            }
            let mut cursor = n.walk();
            stack.extend(n.named_children(&mut cursor));
        }
        found
    })
}

// Keep import lookup inside the original search boundary. A Python
// package may expose its implementation through one __init__ module.
fn compatible_scope(d: &Candidate, b: &Candidate, allowed: &HashSet<PathBuf>) -> bool {
    if d.path.extension().is_some_and(|e| e == "go") {
        return selector::connected::local(d, b);
    }
    if d.path == b.path {
        return d.same_scope(b);
    }
    if b.owner.is_empty() || !related::direct_path(&d.path, &b.path) {
        return false;
    }
    let Some((src, tree)) = d.snapshot() else {
        return false;
    };
    let owner = qualified::owner(b);
    related::resolve(&d.path, allowed, tree.root_node(), src)
        .iter()
        .any(|entry| {
            entry.local == owner
                && entry.symbol == owner
                && (entry.file == *b.path
                    || entry.file.ends_with("__init__.py")
                        && allowed.contains(&entry.file)
                        && related::direct_path(&d.path, &entry.file)
                        && related::imports(&entry.file, allowed).iter().any(|inner| {
                            inner.file == *b.path && inner.local == owner && inner.symbol == owner
                        }))
        })
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
    allowed: &HashSet<PathBuf>,
) {
    let Some(words) = roots::request(options) else {
        return;
    };
    if options.max_bytes.is_some()
        || out.is_empty()
        || docs.len() > 2048
        || options.max_tokens.is_some_and(|n| n < 2000)
    {
        return;
    }
    let available = |d: &Candidate| {
        !d.test
            && !d.lexical_owner
            && !d.static_method
            && evidence::linkable(d)
            && allowed.contains(d.path.as_ref())
            && d.lines.1 - d.lines.0 < FULL_LINES
            && d.code.len() <= FULL_BYTES
            && d.lines.0 < d.lines.1
            && d.eligible
    };
    let overlaps = |d: &Candidate, h: &SearchResult| {
        Path::new(&h.file) == d.path.as_path() && h.lines.0 <= d.lines.1 && d.lines.0 <= h.lines.1
    };
    let covered = |d: &Candidate| {
        out.iter().position(|h| {
            h.context_role != Some(ContextRole::Alternative) && h.lines == d.lines && overlaps(d, h)
        })
    };
    for d in docs.iter().take(32) {
        let presented = covered(d);
        let named = words.contains(&d.name.as_str()) && compound(&d.name);
        if d.owner.is_empty()
            || !available(d)
            || presented != Some(0) && !named
            || presented.is_none() && d.lines.1 - d.lines.0 >= 12
        {
            continue;
        }
        // Avoid expanding a competing implementation of the primary.
        if presented != Some(0) && docs[0].name == d.name {
            continue;
        }
        let shown = presented.and_then(|k| within::visible(&out[k], d));
        if presented.is_some() && shown.is_none() {
            continue;
        }
        let Some((name, owner)) = delegate(d, shown.as_ref()) else {
            continue;
        };
        // A different implementation on a different receiver is evidence only
        // when the question already led us to that caller.
        if presented.is_none() && !owner.is_empty() {
            continue;
        }

        let mut matches = docs.iter().filter(|b| {
            b.name == name
                && qualified::owner(b) == owner
                && !b.test
                && b.path.extension() == d.path.extension()
                && (!owner.is_empty()
                    || d.path.extension().is_some_and(|ext| ext == "go")
                    || b.path == d.path)
        });
        let Some(b) = matches.next() else { continue };
        if matches.next().is_some()
            || !available(b)
            || !compatible_scope(d, b, allowed)
            || !owner.is_empty() && name != d.name
            || d.path == b.path && d.lines.0 <= b.lines.1 && b.lines.0 <= d.lines.1
        {
            continue;
        }
        let mut changes = Vec::new();
        let mut cost = 0;
        for a in [d, b] {
            if covered(a).is_some() {
                continue;
            }
            // Keep signature-only alternatives eligible on later pages.
            if explicit::pending(out, a)
                || out.iter().any(|h| overlaps(a, h))
                || !navigation::readable(a, a.lines, false)
            {
                changes.clear();
                break;
            }
            cost += count_block_tokens(&a.code);
            changes.push(a);
        }
        if changes.is_empty()
            || cost > 600
            || out.len() + changes.len() + out.iter().map(|h| h.deferred_reads.len()).sum::<usize>()
                > options.max_results.unwrap_or(usize::MAX)
        {
            continue;
        }
        if options.max_tokens.is_some_and(|limit| {
            cost + out
                .iter()
                .map(|h| count_block_tokens(&h.code))
                .sum::<usize>()
                > limit
        }) {
            continue;
        }
        out.extend(
            changes
                .into_iter()
                .map(|a| result(a, ContextRole::Related, intent)),
        );
        break;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn run(files: &[(&str, &str)], limit: usize) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let question = "How does send_batch handle the final empty chunk?";
        let options = SearchOptions {
            path: dir.path(),
            queries: &[question.into()],
            files_only: false,
            custom_ignores: &[],
            exclude_filenames: false,
            reranker: "bm25",
            frequency_search: true,
            exact: false,
            language: None,
            max_results: Some(limit),
            max_bytes: None,
            max_tokens: None,
            allow_tests: false,
            no_merge: false,
            merge_threshold: None,
            dry_run: false,
            session: Some("modes"),
            timeout: 30,
            question: None,
            no_gitignore: false,
            lsp: false,
        };
        let intent = Intent::detect(&options).unwrap();
        let mut docs = vec![];
        let mut allowed = HashSet::new();
        for (file, src) in files {
            let path = dir.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, src).unwrap();
            docs.extend(
                collect_definitions(&path, src, &intent, false, None)
                    .into_iter()
                    .filter(|d| d.name == "send_batch"),
            );
            allowed.insert(path);
        }
        docs.sort_by_key(|d| d.owner != "Client");
        let mut out = vec![result(&docs[0], ContextRole::Primary, &intent)];
        append(&mut out, &docs, &options, &intent, &allowed);
        out.into_iter()
            .skip(1)
            .map(|h| {
                assert_eq!(h.context_role, Some(ContextRole::Related));
                assert!(h.call_site.is_none());
                h.code
            })
            .collect()
    }
    const CLIENT: &str = "from delivery import Queue
class Client:
    def __init__(self):
        self.queue = Queue()
    def send_batch(self, data):
        return self.queue.send_batch(data)
";
    const QUEUE: &str = "class Queue:
    def send_batch(self, data):
        return data or empty()
";
    #[test]
    fn constructor_and_import_are_both_required() {
        let search = |src: &str, limit| run(&[("client.py", src), ("delivery.py", QUEUE)], limit);
        assert_eq!(search(CLIENT, 2).len(), 1);
        assert!(search(CLIENT, 1).is_empty());
        for change in [
            CLIENT.replace("Queue()", "Other()"),
            CLIENT.replace("__init__(self)", "__init__(self, Queue)"),
            CLIENT.replace(
                "return self.queue",
                "self.queue, x = data\n        return self.queue",
            ),
            CLIENT.replace("from delivery", "from archive"),
            CLIENT.replace(
                "return self.queue",
                "self.queue = Other()\n        return self.queue",
            ),
            CLIENT.replace(
                "self.queue.send_batch(data)",
                "'self.queue.send_batch(data)'",
            ),
        ] {
            assert!(search(&change, 2).is_empty(), "{change}");
        }
    }
    #[test]
    fn unambiguous_package_reexport() {
        let added = run(
            &[
                ("client.py", CLIENT),
                ("delivery/__init__.py", "from .worker import Queue\n"),
                ("delivery/worker.py", QUEUE),
            ],
            2,
        );
        assert_eq!(added.len(), 1);
    }
    #[test]
    fn same_package_accessor_result() {
        let src = "package jobs
func (c *Client) queue() *Queue { return c.pending }
func (c *Client) send_batch(data []byte) {
    c.queue().send_batch(data)
}";
        let target = "package jobs
func (q *Queue) send_batch(data []byte) {
   q.send(data)
}";
        let search = |src: &str, target: &str| run(&[("client.go", src), ("worker.go", target)], 2);
        assert_eq!(search(src, target).len(), 1);
        assert!(search(&src.replace("*Queue", "*Other"), target).is_empty());
        assert!(search(src, &target.replace("jobs", "other")).is_empty());
    }
    #[test]
    fn implicit_receiver_cannot_justify_a_free_function() {
        let src = "int send_batch(int data) {
    return data;
}
class Client {
public:
    int send_batch(int data) {
        return send_batch(data - 1);
    }
};";
        assert!(run(&[("client.cpp", src)], 2).is_empty());
    }

    #[test]
    fn typed_field_must_belong_to_the_caller() {
        let src = "struct Client { queue: Queue }
struct Queue;
impl Client {
    fn send_batch(&self) {
        self.queue.send_batch()
    }
}
impl Queue {
    fn send_batch(&self) {
        transmit()
    }
}";
        assert_eq!(run(&[("client.rs", src)], 2).len(), 1);
        for changed in [
            src.replace("struct Client", "struct Client<Queue>"),
            src.replace("queue: Queue", "queue: [Queue; 2]"),
            src.replace("impl Client", "mod other { impl Client") + "}",
        ] {
            assert!(run(&[("client.rs", &changed)], 2).is_empty(), "{changed}");
        }
    }
    #[test]
    fn direct_function_does_not_cross_rust_modules() {
        let src = "impl Client {
    fn send_batch(&self, data: &[u8]) {
        send_batch(data)
    }
}";
        let target = "fn send_batch(data: &[u8]) {
   transmit(data)
}";
        assert_eq!(
            run(&[("client.rs", &format!("{src}\n{target}"))], 2).len(),
            1
        );
        assert!(run(&[("client.rs", src), ("other.rs", target)], 2).is_empty());
        let shadowed = src.replace(
            "send_batch(data)",
            "let send_batch = logger; send_batch(data)",
        );
        assert!(run(&[("client.rs", &format!("{shadowed}\n{target}"))], 2).is_empty());
    }
}
