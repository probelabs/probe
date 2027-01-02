//! A short declaration or binding may be the only link between multiple
//! exact names. Collect its source even when callable ranking only sees
//! a neighboring function or an abbreviated signature.
use super::*;

impl Page<'_> {
    fn terms<'s>(&'s self, node: Node) -> Option<HashSet<&'s str>> {
        Some(
            nodes(node)?
                .into_iter()
                .filter_map(|n| {
                    let id = if n.kind().ends_with("identifier") || n.kind() == "primitive_type" {
                        text(n, self.src)
                    } else if n.kind() == "string"
                        && n.parent().is_some_and(|p| {
                            p.kind() == "subscript_expression" && field(p, "index") == Some(n)
                        })
                    {
                        text(n, self.src).trim_matches(['\'', '"'])
                    } else {
                        return None;
                    };
                    self.words.contains(&id).then_some(id)
                })
                .collect(),
        )
    }

    // Keep a single module declaration when the request explicitly
    // names a missing binding, or a visible assignment reads that
    // constant directly. Return source only, with no resolution claim.
    pub(super) fn declaration(&self, root: Node, lines: &[&str]) -> Option<Spans> {
        if self.words.len() < 3 || self.shown.is_empty() || root.named_child_count() > 1024 {
            return None;
        }
        let mut reads = HashSet::new();
        let mut visible = HashSet::new();
        for &i in self.shown {
            let row = *lines.get(i - 1)?;
            visible.extend(row.split(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '$')));
            if let Some((lhs, rhs)) = row.trim_end_matches([';', ' ', '\t']).rsplit_once(" = ") {
                let start = tree_sitter::Point::new(i - 1, lhs.len() + 3);
                let end = tree_sitter::Point::new(i - 1, start.column + rhs.len());
                if self
                    .words
                    .iter()
                    .any(|word| compound(word) && word.eq_ignore_ascii_case(lhs.trim()))
                    && root
                        .named_descendant_for_point_range(start, end)
                        .is_some_and(|n| n.kind() == "identifier" && text(n, self.src) == rhs)
                {
                    reads.insert(rhs);
                }
            }
        }
        let name = |n| {
            binding(n)
                .or_else(|| field(n, "name"))
                .map(|id| text(id, self.src))
        };
        let mut found = None;
        for stmt in named(root) {
            if !matches!(
                stmt.kind(),
                "lexical_declaration"
                    | "variable_declaration"
                    | "const_declaration"
                    | "var_declaration"
                    | "const_item"
                    | "static_item"
            ) {
                continue;
            }
            let (lo, hi) = range(stmt);
            if lo != hi
                || self.shown.contains(&lo)
                || !macro_links::own_rows(stmt, self.src)
                || instantiation::conditional(stmt, self.src)
                || stmt.byte_range().len() > 320
            {
                continue;
            }
            let Some(id) = name(stmt) else {
                continue;
            };
            let decl = match stmt.kind() {
                "const_item" | "static_item" => stmt,
                _ => {
                    let Some(d) = single(named(stmt).filter(|n| !n.is_extra())) else {
                        continue;
                    };
                    d
                }
            };
            if !compound(id)
                || field(decl, "value").is_none()
                || decl
                    .children_by_field_name("name", &mut decl.walk())
                    .count()
                    != 1
                || root.kind() == "source_file" && macro_links::gated_body(stmt, self.src)
            {
                continue;
            }
            let requested = self.words.contains(&id) && !visible.contains(id);
            // Allow a single direct read of a constant. Additional occurrences
            // could be a parameter, local declaration or another rebinding.
            let read = reads.contains(id)
                && matches!(stmt.kind(), "const_declaration" | "const_item")
                && self.src.match_indices(id).take(3).count() == 2;
            if !(requested || read) {
                continue;
            }
            if named(root).any(|other| {
                if other == stmt {
                    return false;
                }
                let unit = unwrap_declaration(other);
                name(unit) == Some(id)
                    || shadows(unit, id, self.src)
                    || (matches!(unit.kind(), "variable_declaration" | "lexical_declaration")
                        && named(unit).any(|d| name(d) == Some(id)))
            }) || found.replace((lo, hi)).is_some()
            {
                return None;
            }
        }
        Some(vec![found?])
    }

    pub(super) fn cover(&self, root: Node) -> Option<Spans> {
        let src = self.src;
        if self.words.len() < 3
            || root.has_error()
            || root.named_child_count() > 1024
            || self.shown.is_empty()
            || (root.kind() == "source_file" && macro_links::gated_file(root, src))
        {
            return None;
        }
        let lines: Vec<_> = src.lines().collect();
        let mut choices = Vec::new();
        let mut literals = HashMap::new();
        for stmt in named(root) {
            if instantiation::conditional(stmt, src) || stmt.byte_range().len() > 2400 {
                continue;
            }
            let unit = unwrap_declaration(stmt);
            let (lo, hi) = range(stmt);
            if hi - lo >= 24 || (lo..=hi).all(|i| self.shown.contains(&i)) {
                continue;
            }
            if !matches!(
                unit.kind(),
                "assignment_expression" | "assignment" | "macro_invocation" | "impl_item"
            ) {
                continue;
            }
            let hits = self.terms(unit)?;
            if hits.len() < 2
                || !hits.iter().any(|id| pair::distinctive(id))
                || root.kind() == "source_file" && macro_links::gated_body(stmt, src)
            {
                continue;
            }
            match unit.kind() {
                // Only a named trait AND type identify a concrete contract.
                "impl_item" => {
                    let Some(contract) = field(unit, "trait") else {
                        continue;
                    };
                    if self.terms(contract)?.is_empty()
                        || self.terms(field(unit, "type")?)?.is_empty()
                    {
                        continue;
                    }
                }
                "macro_invocation" => {
                    // The body is opaque. Only display a flat invocation
                    // with a requested macro name or two compound operands,
                    // one of which already appears on the page.
                    let Some(args) = named(unit).find(|n| n.kind() == "token_tree") else {
                        continue;
                    };
                    if (!self.words.contains(&text(field(unit, "macro")?, src))
                        && (lo != hi
                            || !hits.iter().all(|w| compound(w))
                            || !self.shown.iter().any(|&i| {
                                lines.get(i - 1).is_some_and(|row| {
                                    row.split(|c: char| !c.is_alphanumeric() && c != '_')
                                        .any(|id| hits.contains(id))
                                })
                            })))
                        || named(args).any(|n| n.kind() == "token_tree")
                    {
                        continue;
                    }
                }
                _ => {
                    let (Some(left), Some(right)) = (field(unit, "left"), field(unit, "right"))
                    else {
                        continue;
                    };
                    let bound = self.terms(left)?;
                    if bound.is_empty() || hits == bound {
                        continue;
                    }
                    match right.kind() {
                        "call" | "call_expression"
                            if field(right, "function")
                                .is_some_and(|f| self.words.contains(&text(f, src))) => {}
                        "function_expression" | "arrow_function"
                            if hits.len() >= 3 && left.kind() == "member_expression" =>
                        {
                            // Prototype assignments require a separate check for
                            // mutation and shadowing. Never undo its rejection.
                            if field(left, "object")
                                .and_then(|object| field(object, "property"))
                                .is_some_and(|property| text(property, src) == "prototype")
                            {
                                continue;
                            }
                        }
                        _ => continue,
                    }
                }
            }
            if !src[..stmt.start_byte()]
                .rsplit('\n')
                .next()?
                .trim()
                .is_empty()
                || !matches!(src[stmt.end_byte()..].split('\n').next()?.trim(), "" | ";")
            {
                continue;
            }
            let mut end = hi;
            if unit.kind() == "macro_invocation" {
                if let Some(next) = stmt
                    .next_named_sibling()
                    .filter(|n| n.kind() == "impl_item" && range(*n).0 == hi + 1)
                {
                    if self.shown.iter().any(|&i| i > hi + 1 && i < range(next).1)
                        && !instantiation::conditional(next, src)
                        && !self.terms(field(next, "type")?)?.is_disjoint(&hits)
                        && range(field(next, "body")?).0 == hi + 1
                    {
                        end += 1;
                    }
                }
            }
            for &id in &hits {
                *literals.entry(id).or_insert(0usize) += 1;
            }
            choices.push((hits, (lo, end)));
            if choices.len() > 6 {
                return None;
            }
        }
        let mut spans = vec![];
        for (hits, span) in choices {
            if hits.iter().any(|id| literals[id] == 1)
                || hits.len() >= 3 && literals.values().any(|&n| n == 1)
            {
                spans.push(span);
            }
        }
        (!spans.is_empty() && spans.len() <= 3).then_some(spans)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn collect(ext: &str, src: &str, words: &[&str]) -> Spans {
        let tree = get_or_parse_tree_pooled(&format!("example.{ext}"), src, ext).unwrap();
        assert!(!tree.root_node().has_error());
        Page {
            src,
            shown: &HashSet::from([1]),
            words,
        }
        .cover(tree.root_node())
        .unwrap_or_default()
    }
    #[test]
    fn generic_assignments_do_not_bypass_the_prototype_check() {
        let words = ["WidgetStore", "save", "recordData"];
        for field in [
            "WidgetStore.save",
            "WidgetStore.api.save",
            "WidgetStore.prototype.save",
        ] {
            let src = format!(
                "function WidgetStore() {{}}\n{field} = function () {{ return this.recordData; }};"
            );
            let spans = collect("js", &src, &words);
            if field.contains("prototype") {
                assert!(spans.is_empty());
            } else {
                assert_eq!(spans, [(2, 2)]);
            }
        }
    }

    #[test]
    fn single_declarations_need_an_anchor_and_must_be_unique() {
        fn pick(src: &str, ext: &str) -> Spans {
            let tree = get_or_parse_tree_pooled(&format!("example.{ext}"), src, ext).unwrap();
            Page {
                src,
                words: &["preferredMode", "applyMode", "modeName"],
                shown: &HashSet::from([if src.contains("func run(") { 4 } else { 3 }]),
            }
            .declaration(tree.root_node(), &src.lines().collect::<Vec<_>>())
            .unwrap_or_default()
        }
        assert_eq!(
            pick(
                "package q\nconst preferredMode = true\nfunc applyMode(){}",
                "go"
            ),
            [(2, 2)]
        );
        assert_eq!(
            pick(
                "package q\nconst defaultModeName = 1\nfunc applyMode() {}",
                "go"
            ),
            []
        );
        assert_eq!(
            pick(
                "package q\nconst defaultModeName = 1\nfunc run() {\nmodeName = defaultModeName\n}",
                "go"
            ),
            [(2, 2)]
        );
        assert_eq!(
            pick(
                "const preferredMode=true;\nconst preferredMode=false;\napplyMode();",
                "js"
            ),
            []
        );
        assert_eq!(
            pick(
                "package q\nconst defaultModeName = 1\n// choice = defaultModeName",
                "go"
            ),
            []
        );
        assert_eq!(
            pick(
                "package q\nconst demodeName = 1\nvar choice = demodeName",
                "go"
            ),
            []
        );
        assert_eq!(pick("package q\nconst defaultModeName = 1\nfunc run(defaultModeName int) {\nmodeName = defaultModeName\n}", "go"),[]);
        for change in [
            "var other = 0, preferredMode = false;",
            "preferredMode = false;",
            "preferredMode++;",
        ] {
            let src = format!("var preferredMode = true;\n{change}\napplyMode();");
            assert!(pick(&src, "js").is_empty(), "{change}");
        }
        assert_eq!(
            pick("var preferredMode, other=3;\n\napplyMode();", "js"),
            []
        );
        assert_eq!(pick("const preferredMode: bool = select!(# /* gap */ [cfg(test)] secret());\n\nfn applyMode(){}","rs"),[]);
        assert_eq!(
            pick("const preferredMode=true; other();\n\napplyMode();", "js"),
            []
        );
    }

    #[test]
    fn registration_requires_a_flat_explicit_call() {
        assert!(collect(
            "rs",
            "struct Item;\nimpl RunMode for TaskMode { emit!(# /* gap */ [test] fn secret() {}); }",
            &["RunMode", "TaskMode", "execute_now"]
        )
        .is_empty());
        let words = ["make_type", "NewEntry", "lookup"];
        assert_eq!(
            collect("rs", "struct Item;\nmake_type!(NewEntry);", &words),
            [(2, 2)]
        );
        for src in [
            "make_type! { #[cfg(test)] fn NewEntry() {} }",
            "make_type!(other!(NewEntry));",
            "other!(make_type,NewEntry);",
            "#[cfg(test)]\nmake_type!(NewEntry);",
        ] {
            assert!(collect("rs", &format!("struct Item;\n{src}"), &words).is_empty());
        }
    }
    #[test]
    fn ambiguous_function_bodies_cannot_restore_a_rejected_proposal() {
        assert!(collect(
            "py",
            "def send_mail(a): pass\ndef wrapper(send_mail, strict=True): return send_mail(strict)",
            &["send_mail", "strict", "wrapper"]
        )
        .is_empty());
        assert!(collect(
            "rs",
            "struct Other;\nimpl Other {fn update_state(&self){}}",
            &["Other", "update_state", "run_tasks"]
        )
        .is_empty());
    }
    #[test]
    fn assigned_call_must_bind_the_requested_name() {
        let words = ["parseData", "userKey", "strict"];
        let src = "const store = {};\nstore['userKey'] = parseData({strict:true});";
        assert_eq!(collect("js", src, &words), [(2, 2)]);
        for other in [
            src.replace("userKey", "other"),
            src.replace("parseData", "guess"),
        ] {
            assert!(collect("js", &other, &words).is_empty());
        }
    }
}
