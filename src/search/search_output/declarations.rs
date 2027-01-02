//! Search for overlooked declarations inside the files already on an
//! agent's page. Visible identifiers are lexical evidence, not call edges.
use super::super::{cache, definitions, support, tokenization, SearchOptions};
use super::*;
use std::collections::{BTreeMap, BTreeSet};

// Only a standalone invocation discards its value. Never infer this from
// a call used in an assignment, a return, a predicate or another call.
fn standalone_without_inputs(id: Node, member: bool) -> Option<bool> {
    let target = if member { id.parent()? } else { id };
    let call = target.parent()?;
    Some(
        call.child_by_field_name("function") == Some(target)
            && call.child_by_field_name("arguments")?.named_child_count() == 0
            && call.parent()?.kind() == "expression_statement",
    )
}

const EXTRA_ROWS: usize = 40;
pub(super) const MAX_FILE: usize = 128 * 1024;
pub(super) struct Query {
    terms: BTreeSet<String>,
    slots: usize,
    requested: HashSet<String>,
    primary_files: HashSet<String>,
    pair: bool,
}

fn terms(text: &str) -> BTreeSet<String> {
    let mut words = BTreeSet::new();
    for name in text.split(|c: char| !c.is_alphanumeric() && c != '_') {
        if !(2..=120).contains(&name.len()) || !name.chars().any(char::is_alphabetic) {
            continue;
        }
        let mut add = |w: &str| {
            let lower = w.to_lowercase();
            if lower.len() >= 2 && !tokenization::is_stop_word(&lower) {
                words.insert(lower);
            }
        };
        add(name);
        definitions::words(name, |w| add(w));
    }
    words
}

impl Query {
    pub(super) fn new(o: &SearchOptions<'_>, results: &[SearchResult]) -> Option<Self> {
        let (Some(id), [query]) = (o.session, o.queries) else {
            return None;
        };
        let slots = o
            .max_results
            .unwrap_or(usize::MAX)
            .saturating_sub(results.len());
        // The usage detector rejects all two-word searches. Only admit
        // explicit API pairs, and only for the direct receiver check below.
        let pair = !o.lsp
            && query.len() <= 2048
            && definitions::pair::identifiers(query).is_some_and(|names| {
                names.iter().all(|id| (3..=80).contains(&id.len()))
                    && names.iter().any(|id| definitions::compound(id))
            });
        if slots == 0
            || o.exact
            || o.files_only
            || o.dry_run
            || o.no_merge
            || o.max_bytes.is_some()
            || o.reranker != "bm25"
            || query.len() > 2048
            || query.split_whitespace().nth(1).is_none()
            || o.max_tokens.is_some_and(|n| n < 2000)
            || query.contains([':', '"', '|', '*', '!', '/', '\\', '>', '<'])
            || query
                .split_whitespace()
                .any(|w| matches!(w, "AND" | "OR" | "NOT") || w.starts_with(['-', '+']))
            || !pair && definitions::asks_for_usage(query, query.ends_with('?'))
            || cache::SessionCache::get_cache_path(id, &cache::hash_query(query)).exists()
            || !super::supplement::compatible(results.first()?)
        {
            return None;
        }
        let terms = terms(query);
        (terms.len() >= 2).then_some(Self {
            pair,
            terms,
            slots,
            primary_files: results
                .iter()
                .filter(|hit| hit.context_role != Some(ContextRole::Related))
                .map(|hit| hit.file.clone())
                .collect(),
            requested: query
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .filter(|name| name.len() >= 3)
                .map(str::to_owned)
                .collect(),
        })
    }
}

struct Choice {
    file: String,
    span: (usize, usize),
    body: BTreeSet<String>,
    name: BTreeSet<String>,
    referenced: bool,
    rows: Vec<(usize, String)>,
}
#[derive(Default)]
pub(super) struct Pool {
    choices: Vec<Choice>,
    pub(super) emitted: HashMap<String, HashSet<usize>>,
    files: HashSet<String>,
}

fn binding(node: Node) -> Option<Node> {
    if is_function(node.kind()) {
        return definitions::function_name(node);
    }
    let parent = node.parent()?;
    if parent.parent().is_some()
        && !(parent.kind() == "expression_statement" && parent.parent()?.parent().is_none())
    {
        return None;
    }
    match node.kind() {
        "const_item" | "static_item" | "assignment" | "assignment_expression" => node
            .child_by_field_name("name")
            .or_else(|| node.child_by_field_name("left")),
        "var_declaration"
        | "const_declaration"
        | "variable_declaration"
        | "lexical_declaration"
            if node.named_child_count() == 1 =>
        {
            let spec = node.named_child(0)?;
            let mut cursor = spec.walk();
            let mut names = spec.children_by_field_name("name", &mut cursor);
            let first = names.next()?;
            (names.next().is_none() && first.kind() == "identifier").then_some(first)
        }
        _ => None,
    }
}

// An explicit prototype assignment is a searchable source location, not
// evidence of runtime dispatch. Never infer an owner from a bare property.
fn prototype<'a>(node: Node, src: &'a str) -> Option<(&'a str, &'a str)> {
    let assign = if node.kind() == "function_expression" {
        node.parent()?
    } else {
        node
    };
    if assign.kind() != "assignment_expression"
        || assign.parent()?.kind() != "expression_statement"
        || assign.parent()?.parent()?.kind() != "program"
        || assign.child_by_field_name("right")?.kind() != "function_expression"
    {
        return None;
    }
    let lhs = assign.child_by_field_name("left")?;
    let proto = lhs.child_by_field_name("object")?;
    let owner = proto.child_by_field_name("object")?;
    let name = lhs.child_by_field_name("property")?;
    (owner.kind() == "identifier"
        && lhs.kind() == "member_expression"
        && proto.kind() == "member_expression"
        && name.kind() == "property_identifier"
        && support::text(proto.child_by_field_name("property")?, src) == "prototype")
        .then(|| (support::text(owner, src), support::text(name, src)))
}

// A prototype alias, a computed write or a replacement can invalidate
// a seemingly unique assignment. Decline the extra source in those files.
fn clean_prototypes(root: Node, src: &str, names: &HashSet<String>) -> bool {
    let mut stack = vec![root];
    let mut cursor = root.walk();
    let mut seen = HashSet::new();
    while let Some(n) = stack.pop() {
        stack.extend(n.named_children(&mut cursor));
        if n.kind() == "subscript_expression"
            && n.child_by_field_name("object")
                .is_some_and(|o| o.kind() == "this")
        {
            return false;
        }
        if n.kind() != "member_expression" {
            continue;
        }
        let Some(key) = n.child_by_field_name("property") else {
            continue;
        };
        let key = support::text(key, src);
        if key == "prototype" {
            let Some(method) = n
                .parent()
                .and_then(|p| p.parent())
                .and_then(|p| prototype(p, src))
            else {
                return false;
            };
            if !seen.insert(method) {
                return false;
            }
        } else if names.contains(key)
            && n.child_by_field_name("object")
                .is_some_and(|o| o.kind() == "this")
            && !n
                .parent()
                .is_some_and(|p| p.child_by_field_name("function") == Some(n))
        {
            return false;
        }
    }
    true
}

impl Pool {
    pub(super) fn accepts(&self, file: &str) -> bool {
        self.files.len() < 8
            && !self.files.contains(file)
            && !crate::language::is_test_file(Path::new(file))
            && definitions::safe_target(Path::new(file))
    }

    pub(super) fn collect(
        &mut self,
        q: &Query,
        file: &str,
        src: &OutlineSource,
        seen: &HashSet<usize>,
        indented: Option<&HashSet<usize>>,
    ) {
        if seen.is_empty() || src.text.len() > MAX_FILE || !self.files.insert(file.to_owned()) {
            return;
        }
        let (Some(tree), Some(lang)) = (src.tree.as_ref(), src.language.as_deref()) else {
            return;
        };
        let root = tree.root_node();
        if root.has_error() || root.descendant_count() > 24000 {
            return;
        }
        let mut exact = seen.clone();
        exact.extend(indented.into_iter().flatten());
        let mut shown = exact.clone();
        // Later outline passes still need to distinguish printed (possibly
        // compacted) coordinates from verified verbatim source rows.
        shown.extend(self.emitted.get(file).into_iter().flatten());
        let mut stack = vec![root];
        let mut cursor = root.walk();
        let anchors = exact.iter().map(|x| x - 1).collect::<HashSet<_>>();
        let mut bound = HashMap::new();
        // A variable and its function expression can both expose the
        // same identifier. Keep the enclosing declaration on that visit.
        let mut ids = HashSet::new();
        let mut module_counts = HashMap::new();
        support::visit_module_bindings(root, src.text, |id, _| {
            *module_counts.entry(id).or_insert(0usize) += 1;
        });
        let mut writes = HashMap::new();
        let mut shadowed = HashSet::new();
        let mut references = HashSet::new();
        // A large second hop should not crowd out the actual reply.
        // Only apply this limit in a file shown solely as related context.
        let secondary = !q.primary_files.contains(file);
        let mut standalone = HashMap::new();
        let mut alternatives = HashMap::new();
        let mut local_functions = HashSet::new();
        let mut members = HashSet::new();
        let mut clean = None;
        let scope = |node: Node| {
            if q.pair {
                if let Some((proto, _)) = prototype(node, src.text) {
                    return (Some(root.id()), false, Some(format!("{proto}.prototype")));
                }
            }
            (
                node.parent().map(|n| n.id()),
                support::static_method(node),
                lang.get_receiver_type(&node, src.text.as_bytes()),
            )
        };
        let mut candidates = Vec::new();
        while let Some(node) = stack.pop() {
            if is_function(node.kind()) {
                if let Some(id) = definitions::function_name(node) {
                    local_functions.insert(support::text(id, src.text));
                }
                let (a, b) = support::range(node);
                if (a..=b).any(|i| shown.contains(&i)) {
                    if let Some(vars) = node.child_by_field_name("parameters") {
                        shadowed.extend(
                            support::text(vars, src.text)
                                .split(|c: char| !c.is_alphanumeric() && c != '_'),
                        );
                    }
                    let mut direct = HashSet::new();
                    let refs = support::visit_references(
                        node,
                        src.text,
                        Some(&anchors),
                        |(name, member), id, invoked| {
                            if q.pair {
                                if member
                                    && invoked
                                    && exact.contains(&a)
                                    && q.requested.contains(name)
                                    && id.parent().is_some_and(|access| {
                                        let (first, last) = support::range(access);
                                        first == last && exact.contains(&first)
                                    })
                                {
                                    direct.insert(name);
                                }
                                return;
                            }
                            if secondary {
                                // A reference on just one side of a choice
                                // does not establish that its body is needed.
                                let target = if member { id.parent() } else { Some(id) };
                                *alternatives.entry(name).or_insert(true) &=
                                    target.and_then(|n| n.parent()).is_some_and(|call| {
                                        if call.child_by_field_name("function") != target {
                                            return false;
                                        }
                                        let Some(choice) = call.parent().filter(|p| {
                                            matches!(
                                                p.kind(),
                                                "ternary_expression" | "conditional_expression"
                                            )
                                        }) else {
                                            return false;
                                        };
                                        let (Some(left), Some(right)) = (
                                            choice.child_by_field_name("consequence"),
                                            choice.child_by_field_name("alternative"),
                                        ) else {
                                            return false;
                                        };
                                        let other = if call == left {
                                            right
                                        } else if call == right {
                                            left
                                        } else {
                                            return false;
                                        };
                                        !support::text(other, src.text).contains(name)
                                    });
                                *standalone.entry(name).or_insert(true) &=
                                    standalone_without_inputs(id, member) == Some(true);
                            }
                        },
                    );
                    for &(id, member) in refs.keys() {
                        if q.pair && !direct.contains(id) {
                            continue;
                        }
                        if member {
                            members.insert((id, scope(node)));
                        } else {
                            references.insert(id);
                        }
                    }
                }
            } else {
                // Conditional writes and updates can invalidate a constant
                // even if they are ineligible as standalone declarations.
                if matches!(
                    node.kind(),
                    "augmented_assignment" | "augmented_assignment_expression"
                ) || (matches!(node.kind(), "assignment" | "assignment_expression")
                    && node.parent().and_then(|p| p.parent()) != Some(root))
                {
                    for lhs in node
                        .child_by_field_name("left")
                        .into_iter()
                        .flat_map(support::assignment_targets)
                    {
                        shadowed.insert(support::text(lhs, src.text));
                    }
                }
                stack.extend(node.named_children(&mut cursor));
            }
            if let Some(id) = binding(node) {
                if !ids.insert(id.id()) {
                    continue;
                }
                let name = support::text(id, src.text);
                *bound.entry(name).or_insert(0usize) += 1;
                candidates.push((node, name));
            }
        }
        for (node, name) in candidates {
            if self.choices.len() >= 256 {
                break;
            }
            if bound[name] != 1 || shadowed.contains(name) {
                continue;
            }
            let (lo, hi) = support::range(node);
            if lo == 0
                || hi < lo
                || hi > src.lines.len()
                || hi - lo >= FULL_LINES
                || node.byte_range().len() > FULL_BYTES
                || !completion::isolated(node, src.text)
            {
                continue;
            }
            // Only trust syntax at an exact visible coordinate. Text in
            // a string, an elided signature or a comment is not a use.
            let partial = (lo..=hi).any(|n| exact.contains(&n));
            let top_level = node.parent() == Some(root)
                || node.parent().is_some_and(|p| {
                    matches!(
                        p.kind(),
                        "export_statement" | "decorated_definition" | "expression_statement"
                    ) && p.parent() == Some(root)
                });
            // Avoid presenting a stale definition when an import, unpacking
            // assignment or instance write could change the visible binding.
            if top_level {
                // visit_module_bindings skips function initializers. Every
                // reported assignment to such a name is a competing write.
                let function_value = node
                    .named_child(0)
                    .filter(|spec| spec.kind() == "variable_declarator")
                    .and_then(|spec| spec.child_by_field_name("value"))
                    .filter(|v| matches!(v.kind(), "arrow_function" | "function_expression"));
                // A supplemental declaration consumes a session result. A
                // previously unseen wrapper should stay eligible for the
                // next page, where it can be ranked with its local callees.
                if !partial
                    && function_value.is_some_and(|f| {
                        support::references(f, src.text, None).iter().any(
                            |(&(callee, member), &called)| {
                                called
                                    && !member
                                    && callee != name
                                    && local_functions.contains(callee)
                            },
                        )
                    })
                {
                    continue;
                }
                let allowed = usize::from(!is_function(node.kind()) && function_value.is_none());
                if module_counts.get(name).copied().unwrap_or(0) > allowed {
                    continue;
                }
            } else if let Some(parent) = node.parent() {
                if writes
                    .entry(parent.id())
                    .or_insert_with(|| support::member_writes(parent, src.text))
                    .contains(name)
                {
                    continue;
                }
            }
            let (name, referenced) = if q.pair {
                let owner = scope(node);
                let proto = prototype(node, src.text);
                let method = proto.map_or(name, |(_, key)| key);
                // Every requested method must be wholly unseen and called
                // directly on the displayed receiver. File scope alone is
                // never sufficient to pair two unrelated free functions.
                if secondary
                    || (lo..=hi).any(|i| shown.contains(&i))
                    || !q.requested.contains(method)
                    || owner.2.is_none()
                        && !matches!(
                            node.parent().map(|p| p.kind()),
                            Some("class_body" | "declaration_list")
                        )
                        && support::receiver_binding(node, src.text).is_none()
                    || !members.contains(&(method, owner))
                    || proto.is_some()
                        && !*clean
                            .get_or_insert_with(|| clean_prototypes(root, src.text, &q.requested))
                {
                    continue;
                }
                (method, true)
            } else if top_level && node.child_by_field_name("receiver").is_none() {
                (name, references.contains(name))
            } else {
                (name, members.contains(&(name, scope(node))))
            };
            let explicit = q.requested.contains(name) && definitions::compound(name);
            if !partial && !referenced && !explicit {
                continue;
            }
            if !partial
                && !explicit
                && hi - lo >= EXTRA_ROWS / 2
                && alternatives.get(name) == Some(&true)
                && terms(name).is_disjoint(&q.terms)
            {
                continue;
            }
            let body = terms(support::text(node, src.text));
            // A reference alone can point to incidental work such as
            // diagnostics or logging. Do not let an unrequested helper
            // consume most of the supplemental page on that basis.
            if (!referenced
                || (!partial
                    && !explicit
                    && hi - lo >= EXTRA_ROWS / 2
                    && standalone.get(name) == Some(&true)))
                && body.is_disjoint(&q.terms)
            {
                continue;
            }
            let rows = (lo..=hi)
                .filter(|n| !shown.contains(n) && !src.lines[*n - 1].trim().is_empty())
                .map(|n| (n, src.lines[n - 1].to_owned()))
                .collect::<Vec<_>>();
            if !rows
                .iter()
                .any(|(_, s)| s.chars().any(char::is_alphanumeric))
                || !definitions::test_free(tree, src.text, lang, (lo, hi))
            {
                continue;
            }
            self.choices.push(Choice {
                file: file.to_owned(),
                span: (lo, hi),
                body,
                name: terms(name),
                referenced,
                rows,
            });
        }
    }

    pub(super) fn select(
        &mut self,
        q: &Query,
        mut allowance: usize,
        bindings_only: bool,
    ) -> Vec<completion::Fill> {
        let mut freq = HashMap::new();
        for c in &self.choices {
            for word in c.body.intersection(&q.terms) {
                *freq.entry(word.clone()).or_insert(0usize) += 1;
            }
        }
        let count = self.choices.len();
        let score = |set: &BTreeSet<String>| {
            set.intersection(&q.terms)
                .map(|s| {
                    1.0 + ((1 + count) as f64 / (1 + freq.get(s).copied().unwrap_or(0)) as f64).ln()
                })
                .sum::<f64>()
        };
        let rank = |c: &Choice| {
            (score(&c.body) / (1. + c.body.len() as f64 / 80.).sqrt()
                + 2. * score(&c.name)
                + if c.referenced { 3. } else { 0. })
                / (2. + c.rows.len() as f64).powf(0.3)
        };
        // Scores are finite and nonnegative. Keep source order on ties.
        self.choices.sort_by_key(|c| c.span);
        self.choices
            .sort_by_cached_key(|c| std::cmp::Reverse(rank(c).to_bits()));
        let mut remaining = EXTRA_ROWS;
        let mut slots = q.slots;
        type Selection = (BTreeMap<usize, String>, Vec<(usize, usize)>, usize);
        let mut files = BTreeMap::<String, Selection>::new();
        for c in self.choices.drain(..) {
            if slots == 0 {
                break;
            }
            if c.rows.len() > remaining || bindings_only && (!c.referenced || c.span.0 != c.span.1)
            {
                continue;
            }
            // Reserve each declaration before merging by file. A long
            // initializer cannot crowd out a shorter, independent result.
            let cost = c
                .rows
                .iter()
                .map(|(_, s)| count_tokens(s) + 3)
                .sum::<usize>();
            if cost > allowance {
                continue;
            }
            let (rows, ranges, tokens) = files.entry(c.file).or_default();
            if ranges.iter().any(|&(a, b)| a <= c.span.1 && b >= c.span.0) {
                continue;
            }
            *tokens += cost;
            allowance -= cost;
            remaining -= c.rows.len();
            slots -= 1;
            ranges.push(c.span);
            rows.extend(c.rows);
        }
        files
            .into_iter()
            .map(|(path, (rows, ranges, tokens))| {
                let mut out = Vec::new();
                let mut last = 0;

                for (n, text) in rows {
                    if last != 0 && n != last + 1 {
                        out.push(OutlineRow {
                            number: None,
                            text: "...".into(),
                            kind: OutlineLineType::NestedContext,
                        });
                    }
                    last = n;

                    out.push(OutlineRow {
                        number: Some(n),
                        text,
                        kind: OutlineLineType::NestedContext,
                    });
                }
                completion::Fill {
                    path,
                    rows: out,
                    ranges,
                    tokens,
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair_spans(file: &str, source: &str, shown: &[usize]) -> Vec<(usize, usize)> {
        let src = OutlineSource::new(file, source);
        let q = Query {
            pair: true,
            primary_files: HashSet::from([file.to_owned()]),
            terms: terms("renderPage normalize"),
            requested: HashSet::from(["renderPage".into(), "normalize".into()]),
            slots: 1,
        };
        let mut pool = Pool::default();
        pool.collect(&q, file, &src, &shown.iter().copied().collect(), None);
        pool.select(&q, 200, false)
            .into_iter()
            .flat_map(|f| f.ranges)
            .collect()
    }

    #[test]
    fn pair_requires_a_shown_call_on_the_declared_receiver() {
        let go = "package page\nfunc (p *Page) renderPage() {\n p.normalize()\n}\nfunc (p *Page) normalize() {}";
        assert_eq!(pair_spans("page.go", go, &[2, 3]), [(5, 5)]);
        for shown in [&[2][..], &[3], &[2, 3, 5]] {
            assert!(pair_spans("page.go", go, shown).is_empty());
        }
        for wrong in [
            go.replace("p.normalize()", "other.normalize()"),
            go.replace("p.normalize()", "if p := other; p != nil { p.normalize() }"),
            go.replace("p.normalize()", "_ = p.normalize"),
            go.replace("p.normalize()", "go func() { p.normalize() }()"),
            go.replace("*Page) normalize", "*Theme) normalize"),
            go.replace("p.normalize()", "// p.normalize()"),
        ] {
            assert!(pair_spans("page.go", &wrong, &[2, 3]).is_empty(), "{wrong}");
        }
    }

    #[test]
    fn explicit_prototype_members_share_only_their_own_receiver() {
        let js = "Page.prototype.renderPage = function () {\n this.normalize();\n};\nPage.prototype.normalize = function () { return 7; };";
        assert_eq!(pair_spans("page.js", js, &[1, 2]), [(4, 4)]);
        for wrong in [
            js.replace("this.normalize()", "other.normalize()"),
            js.replace("this.normalize()", "(function () { this.normalize(); })()"),
            js.replace("Page.prototype.normalize", "Page.normalize"),
            js.replace("Page.prototype.normalize", "Other.prototype.normalize"),
            format!("{js}\nPage.prototype.normalize = replacement;"),
            format!("{js}\nPage . prototype.normalize = function () {{return false;}};"),
            format!("{js}\nPage.prototype = replacement;"),
            format!("{js}\nfunction Page() {{ this.normalize = replacement; }}"),
            format!("{js}\nconst alias = Page.prototype;"),
        ] {
            assert!(pair_spans("page.js", &wrong, &[1, 2]).is_empty(), "{wrong}");
        }
    }

    fn declarations(file: &str, source: &str) -> Vec<(usize, usize)> {
        let src = OutlineSource::new(file, source);
        let q = Query {
            pair: false,
            primary_files: HashSet::from([file.to_owned()]),
            terms: terms("return rounded amount"),
            requested: HashSet::new(),
            slots: 4,
        };
        let mut pool = Pool::default();
        let row = source.lines().count();
        pool.collect(&q, file, &src, &HashSet::from([row]), None);
        pool.choices
            .iter()
            .filter(|c| c.span.0 == 1)
            .map(|c| c.span)
            .collect()
    }

    #[test]
    fn the_same_binding_reached_from_two_ast_nodes_is_one_declaration() {
        for (file, init) in [
            ("fees.js", "const roundFee = (n) => Math.ceil(n);"),
            (
                "fees.js",
                "var roundFee = function(n) { return Math.ceil(n); };",
            ),
            ("fees.ts", "const roundFee = (n: number) => Math.ceil(n);"),
        ] {
            let use_site = "function charge(amount) { return roundFee(amount); }";
            let source = format!("{init}\n{use_site}");
            assert_eq!(declarations(file, &source), vec![(1, 1)], "{source}");
            let replaced = format!("{init}\nroundFee = other;\n{use_site}");
            assert!(declarations(file, &replaced).is_empty(), "{replaced}");
            let destructured = format!("{init}\nvar [roundFee] = handlers;\n{use_site}");
            assert!(
                declarations(file, &destructured).is_empty(),
                "{destructured}"
            );
        }
    }

    #[test]
    fn a_hidden_wrapper_does_not_consume_the_next_pages_entry_point() {
        let code="const roundFee = (n) => roundUp(n);\nfunction roundUp(n) { return Math.ceil(n); }\nfunction charge(amount) { return roundFee(amount); }";
        assert!(declarations("fees.js", code).is_empty());
    }

    #[test]
    fn imported_calls_are_not_local_declarations() {
        let code="const roundFee = (n) => roundUp(n);\nconst roundUp = require('round-up');\nfunction charge(amount) { return roundFee(amount); }";
        assert_eq!(declarations("fees.js", code), vec![(1, 1)]);
    }

    #[test]
    fn distinct_declarations_with_the_same_name_remain_ambiguous() {
        let code="var roundFee = (n) => n;\nvar roundFee = (n) => n + 1;\nfunction charge(amount) { return roundFee(amount); }";
        assert!(declarations("fees.js", code).is_empty());
    }
}
