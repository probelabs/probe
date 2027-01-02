//! Recover the source of settings already observed on a search page. Restrict
//! evidence to local syntax and exact names. No cross-file dispatch claims.
use super::*;
use crate::search::search_output::{binding, focused_rows, prepared, prepared_lines};
use related::commonjs::{constant, named, single};
use support::{range, text, unwrap_declaration};
mod python;
mod residual;

type Spans = Vec<(usize, usize)>;

struct Page<'a> {
    src: &'a str,
    words: &'a [&'a str],
    shown: &'a HashSet<usize>,
}

fn field<'a>(n: Node<'a>, key: &str) -> Option<Node<'a>> {
    n.child_by_field_name(key)
}

fn statements(body: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    named(body)
        .filter(|n| !n.is_extra())
        .map(unwrap_declaration)
}

fn nodes(root: Node<'_>) -> Option<Vec<Node<'_>>> {
    let mut stack = vec![root];
    let mut out = vec![];
    while let Some(n) = stack.pop() {
        if out.len() + stack.len() + n.named_child_count() > 8192 {
            return None;
        }
        out.push(n);
        stack.extend(named(n));
    }
    Some(out)
}

fn name<'s>(n: Node, src: &'s str) -> Option<&'s str> {
    Some(text(field(n, "name")?, src))
}

fn parameter<'t>(func: Node<'t>, key: &str, src: &str) -> Option<Node<'t>> {
    single(
        named(field(func, "parameters")?).filter(|p| arguments::simple_name(*p, src) == Some(key)),
    )
}

// Reject local rebinding (including destructuring) and nested scopes
// that could change the meaning of an otherwise identical spelling.
fn shadows(n: Node, word: &str, src: &str) -> bool {
    let target = match n.kind() {
        "import_statement"
        | "import_from_statement"
        | "delete_statement"
        | "as_pattern"
        | "update_expression" => Some(n),
        "for_statement" | "for_in_statement" | "for_in_clause" => field(n, "left"),
        "function_definition"
        | "function_declaration"
        | "class_definition"
        | "class_declaration" => field(n, "name"),
        _ => binding(n),
    };
    target.is_some_and(|lhs| {
        text(lhs, src)
            .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '$')
            .any(|s| s == word)
            && !matches!(
                lhs.kind(),
                "attribute" | "member_expression" | "subscript" | "subscript_expression"
            )
    })
}

impl Page<'_> {
    fn visible(&self, n: Node) -> bool {
        self.shown.contains(&range(n).0)
    }

    fn select(&self, root: Node) -> Option<Spans> {
        if root.has_error() || root.named_child_count() > 1024 {
            return None;
        }
        let declarations: Vec<_> = statements(root).collect();
        let mut options = vec![];
        for &d in &declarations {
            if d.kind() == "class_definition" {
                if let Some(spans) = self.class_flow(d, &declarations) {
                    options.push(spans)
                }
                continue;
            }
            if !matches!(d.kind(), "function_definition" | "function_declaration") {
                continue;
            }
            let Some(id) = name(d, self.src).filter(|id| self.words.contains(id)) else {
                continue;
            };
            if declarations
                .iter()
                .any(|&s| s != d && shadows(s, id, self.src))
            {
                continue;
            }
            for &other in &declarations {
                if other == d || other.kind() != d.kind() || range(other).1 - range(other).0 > 256 {
                    continue;
                }
                if !self.visible(d) && !self.visible(other) {
                    continue;
                }
                let found = if d.kind() == "function_declaration" {
                    self.visible(d)
                        .then(|| self.derived_argument(other, id))
                        .flatten()
                } else {
                    self.parameter_flow(other, d, id)
                };
                if let Some(spans) = found {
                    options.push(spans)
                }
            }
        }
        single(options.into_iter())
    }

    // A requested property selects a constant which is passed directly to
    // a visible operation. Keep a short caller whole, including the sink.
    fn derived_argument(&self, caller: Node, id: &str) -> Option<Spans> {
        if range(caller).1 - range(caller).0 >= 24
            || caller.byte_range().len() > 1800
            // Include rest parameters and nested destructuring patterns.
            || nodes(field(caller,"parameters")?)?.iter().any(|&n|
                matches!(n.kind(),"identifier"|"shorthand_property_identifier_pattern")&&text(n,self.src)==id)
        {
            return None;
        }
        let body = field(caller, "body")?;
        let all = nodes(body)?;
        if all.iter().any(|&n| {
            shadows(n, id, self.src)
                || matches!(
                    n.kind(),
                    "function_declaration"
                        | "function_expression"
                        | "arrow_function"
                        | "method_definition"
                        | "class_declaration"
                        | "catch_clause"
                )
        }) {
            return None;
        }
        for decl in named(body).filter_map(constant) {
            let local = field(decl, "name")?;
            let value = field(decl, "value")?;
            if local.kind() != "identifier" || value.kind() != "ternary_expression" {
                continue;
            }
            let test = field(value, "condition")?;
            if test.kind() != "member_expression"
                || !self
                    .words
                    .contains(&text(field(test, "property")?, self.src))
            {
                continue;
            }
            let base = field(test, "object")?;
            if base.kind() != "identifier"
                || parameter(caller, text(base, self.src), self.src).is_none()
            {
                continue;
            }
            let key = text(local, self.src);
            if all.iter().any(|&n| {
                n != decl
                    && n.kind() != "lexical_declaration"
                    && (shadows(n, key, self.src) || shadows(n, text(base, self.src), self.src))
            }) {
                continue;
            }
            if all.iter().any(|&n| {
                n.kind() == "call_expression"
                    && n.start_byte() > value.end_byte()
                    && field(n, "function")
                        .is_some_and(|f| f.kind() == "identifier" && text(f, self.src) == id)
                    && field(n, "arguments").is_some_and(|args| {
                        named(args).any(|x| x.kind() == "identifier" && text(x, self.src) == key)
                    })
            }) {
                return Some(vec![range(caller)]);
            }
        }
        None
    }
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) {
    let Some(words) = instantiation::operands(options) else {
        return;
    };
    let limit = options.max_results.unwrap_or(usize::MAX);
    if out.is_empty() || out.len() >= limit {
        return;
    }
    let mut seen = HashSet::new();
    let visible: Vec<_> = out
        .iter()
        .map(|r| PathBuf::from(&r.file))
        .filter(|p| allowed.contains(p) && !is_test_file(p) && seen.insert(p.clone()))
        .take(6)
        .collect();
    let mut left = 420;
    let mut slots = 8;
    for path in &visible {
        if slots == 0 || left == 0 || out.len() >= limit {
            break;
        }
        let Some(ext @ ("rs" | "go" | "py" | "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx")) =
            path.extension().and_then(|e| e.to_str())
        else {
            continue;
        };
        let Some(lang) = get_language_impl(ext) else {
            continue;
        };
        let parsed;
        let (src, tree) =
            if let Some(doc) = docs.iter().find(|d| !d.test && d.path.as_path() == path) {
                let Some(snapshot) = doc.snapshot() else {
                    continue;
                };
                snapshot
            } else {
                let Some(snapshot) = related::parse(path) else {
                    continue;
                };
                parsed = snapshot;
                &parsed
            };
        if src.len() > 512 * 1024 || words.iter().filter(|&&s| src.contains(s)).count() < 2 {
            continue;
        }
        let lines: Vec<_> = src.lines().collect();
        let mut shown = HashSet::new();
        for hit in out.iter().filter(|r| {
            Path::new(&r.file) == path && !matches!(r.context_role, Some(ContextRole::Alternative))
        }) {
            if prepared(hit) {
                shown.extend(prepared_lines(hit).filter_map(|(n, s)| {
                    n.filter(|&n| lines.get(n - 1).is_some_and(|row| row.trim() == s.trim()))
                }));
            } else {
                shown.extend(focused_rows(hit, src))
            }
        }
        let page = Page {
            src,
            words: &words,
            shown: &shown,
        };
        let root = tree.root_node();
        if root.has_error() || ext == "rs" && macro_links::gated_file(root, src) {
            continue;
        }
        // A standalone declaration must never displace a stronger chain.
        let chain = if ext == "go" {
            None
        } else {
            page.select(root).or_else(|| page.cover(root))
        };
        let Some(spans) = chain.or_else(|| page.declaration(root, &lines)) else {
            continue;
        };
        let mut rows: Vec<_> = spans
            .into_iter()
            .flat_map(|(lo, hi)| lo..=hi)
            .filter(|n| !shown.contains(n))
            .collect();
        rows.sort_unstable();
        rows.dedup();
        if rows.is_empty()
            || rows.len() > 40
            || rows
                .iter()
                .any(|&n| lines.get(n - 1).is_none_or(|s| s.len() > 320))
        {
            continue;
        }
        let mut extra = vec![];
        for run in rows.chunk_by(|a, b| *a + 1 == *b) {
            let span = (run[0], run[run.len() - 1]);
            let hit = SearchResult {
                file: path.to_string_lossy().into_owned(),
                lines: span,
                code: lines[span.0 - 1..span.1].join("\n"),
                context_role: Some(ContextRole::Related),
                ..Default::default()
            };
            if !test_free(tree, src, lang.as_ref(), span)
                || prepared_lines(&hit).any(|(n, _)| n.is_none())
            {
                extra.clear();
                break;
            }
            extra.push(hit)
        }
        if extra.is_empty() || extra.len() > slots || out.len() + extra.len() > limit {
            continue;
        }
        let Some(cost) = instantiation::cost(out, &extra, options).filter(|&n| n <= left) else {
            continue;
        };
        // Only retire a standalone candidate when its entire range is
        // covered. Keep partial-body and paired extract actions intact.
        for h in out.iter_mut() {
            let mut reads = std::mem::take(&mut h.deferred_reads).into_vec();
            reads.retain(|r| !matches!(r,crate::models::DeferredRead::Candidate{paired:false,target,range,..}
                if Path::new(target)==path && extra.iter().any(|s|s.lines.0<=range.0&&s.lines.1>=range.1)));
            h.deferred_reads = reads.into_boxed_slice();
        }
        // A full declaration now supersedes the one-line preview.
        out.retain(|h| {
            h.context_role != Some(ContextRole::Alternative)
                || Path::new(&h.file) != path
                || !(h.lines.0..=h.lines.1).all(|n| shown.contains(&n) || rows.contains(&n))
        });
        slots -= extra.len();
        left -= cost;
        out.extend(extra);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn choose(ext: &str, src: &str, words: &[&str], rows: &[usize]) -> Spans {
        let tree = get_or_parse_tree_pooled(&format!("flow.{ext}"), src, ext).unwrap();
        let root = tree.root_node();
        assert!(!root.has_error(), "{}", root.to_sexp());
        let shown = rows.iter().copied().collect();
        Page {
            src,
            words,
            shown: &shown,
        }
        .select(root)
        .unwrap_or_default()
    }
    #[test]
    fn exact_derived_argument_only() {
        let src = "function applyRules(x) {return x}\nfunction run(opts) {\n const chosen = opts.verboseMode ? x : y;\n applyRules(chosen);\n}";
        let pick = |s: &str| choose("js", s, &["applyRules", "verboseMode"], &[1]);
        assert_eq!(pick(src), [(2, 5)]);
        for call in [
            "obj.applyRules(chosen);",
            "applyRules(data);",
            "runLater(() => applyRules(chosen));",
            "const applyRules = other; applyRules(chosen);",
        ] {
            assert!(
                pick(&src.replace("applyRules(chosen);", call)).is_empty(),
                "{call}"
            );
        }
        assert!(pick(&format!("{src}\napplyRules = other;")).is_empty());
        assert!(pick(&src.replace("opts.verboseMode", "peer.verboseMode")).is_empty());
        for args in [
            "opts, {applyRules}",
            "opts, {other: applyRules}",
            "opts, [applyRules]",
            "opts, ...applyRules",
        ] {
            assert!(
                pick(&src.replace("run(opts)", &format!("run({args})"))).is_empty(),
                "{args}"
            );
        }
    }
    #[test]
    fn validated_parameter_matches_position_and_scope() {
        let src = "def send_mail(dest, strict): pass\ndef run(to, strict=True):\n    if not to and strict:\n        raise ValueError()\n    return send_mail(to,strict)";
        let pick = |s: &str| choose("py", s, &["strict", "send_mail"], &[1]);
        assert_eq!(pick(src), [(2, 2), (3, 4), (5, 5)]);
        assert_eq!(
            pick(&src.replace("return send_mail", "if enabled:\n        return send_mail")),
            [(2, 2), (3, 4), (5, 6)]
        );
        for change in [
            "send_mail(strict,to)",
            "send_mail(to,not strict)",
            "client.send_mail(to,strict)",
            "(lambda strict: send_mail(to,strict))(False)",
        ] {
            assert!(
                pick(&src.replace("send_mail(to,strict)", change)).is_empty(),
                "{change}"
            );
        }
        assert!(
            pick(&src.replace("return send_mail", "strict = False\n    return send_mail"))
                .is_empty()
        );
        assert!(pick(&format!("{src}\nsend_mail = other")).is_empty());
    }
    #[test]
    fn forwarded_default_can_select_terminal_decision() {
        let src = "def render_cell(value, wide_mode=False):\n    if wide_mode and value:\n        return 2\n    return 1\ndef render_row(wide_mode=False):\n    return lambda x: render_cell(x, wide_mode)";
        let pick = |s: &str| {
            choose(
                "py",
                s,
                &["render_row", "render_cell", "wide_mode"],
                &[5, 6],
            )
        };
        assert_eq!(pick(src), [(1, 1), (2, 3), (4, 4)]);
        assert!(pick(&src.replace("lambda x", "lambda wide_mode")).is_empty());
        assert!(pick(&src.replace("if wide_mode", "if other")).is_empty());
    }
    #[test]
    fn attribute_requires_unique_owner_and_unchanged_input() {
        let src = "DEFAULT_SIZE = 16\nclass Reader:\n    def __init__(self,max_size=DEFAULT_SIZE):\n        self._max_size = max_size\n    def can_read(self):\n        return self._max_size > 0";
        let pick = |s: &str| choose("py", s, &["can_read", "max_size"], &[5, 6, 7]);
        assert_eq!(pick(src), [(3, 3), (4, 4), (1, 1)]);
        assert!(pick(&src.replace(
            "return self.",
            "self._max_size, other = load()\n        return self."
        ))
        .is_empty());
        for extra in ["max_size = 7", "self._max_size = 30"] {
            assert!(pick(&src.replace(
                "self._max_size = max_size",
                &format!("{extra}\n        self._max_size = max_size")
            ))
            .is_empty());
        }
        assert!(pick(&src.replace("return self.", "return other.")).is_empty());
        assert!(pick(&format!("{src}\nclass Reader: pass")).is_empty());
        assert!(pick(&src.replace("return self._max_size > 0", "self._max_size = 6")).is_empty());
        assert!(
            pick(&src.replace("class Reader:", "class Reader:\n    DEFAULT_SIZE = 64")).is_empty()
        );
    }
    #[test]
    fn setting_effect_requires_an_unambiguous_direct_guard() {
        let src = "class Sink:\n    def __init__(self,flush_on_write=False):\n        self.flush_on_write = flush_on_write\n    def write(self):\n        if self.flush_on_write:\n            self.flush()";
        let pick = |s: &str| choose("py", s, &["Sink", "flush_on_write"], &[2, 3]);
        assert_eq!(pick(src), [(4, 4), (5, 6)]);
        assert!(pick(&src.replace("if self.", "if other.")).is_empty());
        assert!(pick(&format!(
            "{src}\n    def send(self):\n        if self.flush_on_write: self.flush()"
        ))
        .is_empty());
    }
    #[test]
    fn nested_default_must_link_through_actual_receiver() {
        let src = "class Converter:\n    class Base:\n        output_mode = 3\n    def __init__(self, options):\n        self.opts = vars(self.Base)\n        self.opts.update(options)\n    def render(self):\n        return self.opts['output_mode']";
        let pick = |s: &str| choose("py", s, &["render", "output_mode"], &[7, 8]);
        assert_eq!(pick(src), [(1, 1), (2, 2), (3, 3), (4, 4), (5, 5), (6, 6)]);
        assert!(pick(&src.replace("self.Base", "other.Base")).is_empty());
        assert!(pick(&src.replace("vars(self.Base)", "arbitrary(self.Base)")).is_empty());
        let visible = |s: &str| choose("py", s, &["render", "output_mode"], &[7, 8, 9, 10, 11]);
        assert!(visible(&src.replace(
            "self.opts = vars",
            "self.Base = Other\n        self.opts = vars"
        ))
        .is_empty());
        assert!(visible(&src.replace(
            "self.opts.update(options)",
            "self.opts.update(options)\n        self.tmp = 1\n        self.opts.update(changes)"
        ))
        .is_empty());
        for change in [
            "self.opts['output_mode'] = 7",
            "self.opts['output_mode'] = 7\n        return self.opts['output_mode']",
            "self.opts.update(values)\n        return self.opts['output_mode']",
            "del self.opts['output_mode']",
        ] {
            assert!(
                visible(&src.replace("return self.opts['output_mode']", change)).is_empty(),
                "{change}"
            );
        }
        let local = format!(
            "def adapt(source): return dict((k,getattr(source,k)) for k in dir(source))\n{}",
            src.replace("vars(self.Base)", "adapt(self.Base)")
        );
        assert!(!visible(&local).is_empty());
        assert!(
            pick(&src.replace("self.opts.update(options)", "self.opts['output_mode'] = 7"))
                .is_empty()
        );
    }
}
