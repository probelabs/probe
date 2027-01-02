use super::*;

fn header(n: Node) -> Option<(usize, usize)> {
    let start = range(n).0;
    let end = range(field(n, "return_type").or_else(|| field(n, "parameters"))?).1;
    (end - start < 8).then_some((start, end))
}

fn default<'t>(f: Node<'t>, key: &str, src: &str) -> Option<Node<'t>> {
    field(parameter(f, key, src)?, "value")
}

fn member<'s>(n: Node, src: &'s str) -> Option<&'s str> {
    (n.kind() == "attribute" && text(field(n, "object")?, src) == "self").then_some(())?;
    Some(text(field(n, "attribute")?, src))
}

// A subscript or member may be a target deep inside an unpacking or
// deletion. Stop at a selector: writing a key does not replace the map.
fn written(mut n: Node) -> bool {
    while let Some(p) = n.parent() {
        match p.kind() {
            "pattern_list"
            | "tuple_pattern"
            | "list_pattern"
            | "list_splat_pattern"
            | "as_pattern_target"
            | "parenthesized_expression"
            | "expression_list"
            | "tuple"
            | "list" => n = p,
            "delete_statement" | "as_pattern" => return true,
            _ => return field(p, "left") == Some(n),
        }
    }
    false
}

// Accept a direct mapping constructor or a unique one-expression local
// adapter which actually reads the supplied object's attributes.
fn mapping(cls: Node, init: Node, setup: &[Node], rhs: Node, src: &str) -> Option<()> {
    let callee = field(rhs, "function")?;
    let id = text(callee, src);
    if callee.kind() != "identifier"
        || parameter(init, id, src).is_some()
        || setup.iter().any(|&n| shadows(n, id, src))
    {
        return None;
    }
    let root = std::iter::successors(Some(cls), |n| n.parent()).last()?;
    let mut definitions = statements(root).filter(|&n| shadows(n, id, src));
    if matches!(id, "vars" | "dict") {
        return definitions.next().is_none().then_some(());
    }
    let helper = single(definitions)?;
    if helper.kind() != "function_definition" || helper.byte_range().len() > 600 {
        return None;
    }
    let arg = arguments::simple_name(single(named(field(helper, "parameters")?))?, src)?;
    let ret = single(statements(field(helper, "body")?))?;
    if ret.kind() != "return_statement" {
        return None;
    }
    let expr = ret.named_child(0)?;
    let is_dict = matches!(expr.kind(), "dictionary" | "dictionary_comprehension")
        || field(expr, "function").is_some_and(|n| matches!(text(n, src), "dict" | "vars"));
    (is_dict
        && nodes(expr)?.iter().any(|&n| {
            field(n, "function").is_some_and(|f| matches!(text(f, src), "getattr" | "vars"))
                && field(n, "arguments")
                    .and_then(|a| a.named_child(0))
                    .is_some_and(|v| text(v, src) == arg)
        }))
    .then_some(())
}

fn method(n: Node, src: &str) -> bool {
    n.kind() == "function_definition"
        && field(n, "parameters")
            .and_then(|p| p.named_child(0))
            .is_some_and(|p| text(p, src) == "self")
}

// Only use direct parameters. Do not infer positions past splats, or
// transfer a similarly named value through an unrelated keyword.
fn passes(call: Node, func: Node, key: &str, src: &str) -> Option<()> {
    let mut params = named(field(func, "parameters")?).filter(|n| !n.is_extra());
    let mut positional = true;
    for arg in named(field(call, "arguments")?).filter(|n| !n.is_extra()) {
        if arg.kind() == "keyword_argument" {
            positional = false;
            if name(arg, src) == Some(key) && text(field(arg, "value")?, src) == key {
                return Some(());
            }
        } else if positional {
            if matches!(arg.kind(), "list_splat" | "dictionary_splat") {
                return None;
            }
            let param = arguments::simple_name(params.next()?, src)?;
            if param == key && text(arg, src) == key {
                return Some(());
            }
        }
    }
    None
}

fn decision(n: Node, key: &str, terminal: &str, src: &str) -> Option<()> {
    if n.kind() != "if_statement"
        || field(n, "alternative").is_some()
        || range(n).1 - range(n).0 >= 5
    {
        return None;
    }
    let condition = field(n, "condition")?;
    let action = single(statements(field(n, "consequence")?))?;
    (action.kind() == terminal
        && nodes(condition)?.iter().any(|&id| {
            id.kind() == "identifier"
                && text(id, src) == key
                && !id.parent().is_some_and(|p| {
                    field(p, "attribute") == Some(id) || field(p, "name") == Some(id)
                })
        }))
    .then_some(())
}

impl Page<'_> {
    // Either the page shows the receiver of a validated option, or it
    // shows the forwarding expression and the target's decision is missing.
    pub(super) fn parameter_flow(&self, caller: Node, callee: Node, id: &str) -> Option<Spans> {
        let src = self.src;
        let key = single(self.words.iter().copied().filter(|&s| {
            s != id && default(caller, s, src).is_some() && parameter(callee, s, src).is_some()
        }))?;
        if parameter(caller, id, src).is_some() {
            return None;
        }
        let body = field(caller, "body")?;
        let all = nodes(body)?;
        if all.iter().any(|&n| {
            matches!(n.kind(), "function_definition" | "class_definition")
                || shadows(n, key, src)
                || shadows(n, id, src)
                || n.kind() == "lambda"
                    && (parameter(n, key, src).is_some() || parameter(n, id, src).is_some())
        }) {
            return None;
        }
        let call = all
            .iter()
            .copied()
            .filter(|&n| {
                n.kind() == "call"
                    && field(n, "function").is_some_and(|f| text(f, src) == id)
                    && passes(n, callee, key, src).is_some()
            })
            .min_by_key(|n| n.start_byte())?;
        if self.visible(call)
            && self.words.contains(&name(caller, src)?)
            && default(callee, key, src).is_some()
        {
            let target = field(callee, "body")?;
            if nodes(target)?.iter().any(|&n| shadows(n, key, src)) {
                return None;
            }
            let statements: Vec<_> = statements(target).collect();
            if let [.., branch, fallback] = statements.as_slice() {
                if fallback.kind() == "return_statement"
                    && decision(*branch, key, "return_statement", src).is_some()
                {
                    return Some(vec![header(callee)?, range(*branch), range(*fallback)]);
                }
            }
        }
        if !self.visible(callee) || self.visible(call) {
            return None;
        }
        let guard = single(statements(body).filter(|&s| {
            s.end_byte() < call.start_byte() && decision(s, key, "raise_statement", src).is_some()
        }))?;
        // Keep every enclosing condition. Do not present a conditional
        // call as unconditional if the owning statement is too large.
        let statement =
            std::iter::successors(Some(call), |n| n.parent()).find(|n| n.parent() == Some(body))?;
        if !matches!(
            statement.kind(),
            "expression_statement" | "return_statement" | "if_statement"
        ) || range(statement).1 - range(statement).0 >= 8
        {
            return None;
        }
        Some(vec![header(caller)?, range(guard), range(statement)])
    }

    pub(super) fn class_flow(&self, cls: Node, top: &[Node]) -> Option<Spans> {
        let src = self.src;
        let owner = name(cls, src)?;
        let members: Vec<_> = statements(field(cls, "body")?).collect();
        let init = single(
            members
                .iter()
                .copied()
                .filter(|&m| method(m, src) && name(m, src) == Some("__init__")),
        )?;
        let owner_visible = self.words.contains(&owner) && self.visible(init);
        let uses = single(members.iter().copied().filter(|&m| {
            method(m, src)
                && self.visible(m)
                && name(m, src).is_some_and(|s| self.words.contains(&s))
        }));
        if !(owner_visible || uses.is_some())
            || top.iter().any(|&n| n != cls && shadows(n, owner, src))
        {
            return None;
        }
        let init_body = field(init, "body")?;
        let setup = nodes(init_body)?;
        let reads = if let Some(m) = uses {
            nodes(field(m, "body")?)?
        } else {
            vec![]
        };
        if setup.iter().chain(&reads).any(|&n| {
            matches!(
                n.kind(),
                "function_definition" | "class_definition" | "lambda"
            ) || shadows(n, "self", src)
        }) {
            return None;
        }
        let mut proposals = vec![];
        for assign in statements(init_body).filter(|n| n.kind() == "assignment") {
            let Some(dst) = field(assign, "left") else {
                continue;
            };
            let Some(attr) = member(dst, src) else {
                continue;
            };
            let Some(rhs) = field(assign, "right") else {
                continue;
            };
            if !(rhs.kind() == "identifier" && self.words.contains(&text(rhs, src))
                || rhs.kind() == "call" && !reads.is_empty())
            {
                continue;
            }
            if setup
                .iter()
                .chain(&reads)
                .any(|&s| s != dst && member(s, src) == Some(attr) && written(s))
            {
                continue;
            }

            // self._option = option, with an exact read on the same owner.
            let key = text(rhs, src);
            if rhs.kind() == "identifier"
                && self.words.contains(&key)
                && (attr == key || attr.strip_prefix('_') == Some(key))
                && !setup.iter().any(|&n| shadows(n, key, src))
            {
                let Some(value) = default(init, key, src) else {
                    continue;
                };
                if reads
                    .iter()
                    .any(|&n| self.visible(n) && member(n, src) == Some(attr))
                {
                    let mut spans = vec![header(init)?, range(assign)];
                    if value.kind() == "identifier" {
                        let symbol = text(value, src);
                        if members
                            .iter()
                            .any(|&m| m.start_byte() < init.start_byte() && shadows(m, symbol, src))
                        {
                            continue;
                        }
                        if let Some(decl) = single(
                            top.iter().copied().filter(|&n| shadows(n, symbol, src)),
                        )
                        .filter(|&d| {
                            d.kind() == "assignment"
                                && d.end_byte() < cls.start_byte()
                                && field(d, "left").is_some_and(|l| text(l, src) == symbol)
                        }) {
                            spans.push(range(decl))
                        }
                    }
                    proposals.push(spans);
                }
                if owner_visible && self.visible(assign) {
                    let mut effects = vec![];
                    for m in members
                        .iter()
                        .copied()
                        .filter(|&m| method(m, src) && m != init)
                    {
                        for branch in
                            statements(field(m, "body")?).filter(|n| n.kind() == "if_statement")
                        {
                            if field(branch, "condition").and_then(|n| member(n, src)) == Some(attr)
                                && range(branch).1 - range(branch).0 < 4
                                && field(branch, "alternative").is_none()
                            {
                                if nodes(field(m, "body")?)?.iter().any(|&n| {
                                    shadows(n, "self", src)
                                        || (member(n, src) == Some(attr) && written(n))
                                }) {
                                    continue;
                                }
                                effects.push(vec![header(m)?, range(branch)])
                            }
                        }
                    }
                    if let Some(effect) = single(effects.into_iter()) {
                        proposals.push(effect)
                    }
                }
            }

            // self.map = convert(self.Template), followed by map updates.
            if rhs.kind() == "call" {
                if let Some(spans) =
                    self.nested_defaults(cls, &members, init, assign, &reads, &setup)
                {
                    proposals.push(spans)
                }
            }
        }
        single(proposals.into_iter())
    }

    fn nested_defaults(
        &self,
        cls: Node,
        members: &[Node],
        init: Node,
        assign: Node,
        reads: &[Node],
        setup: &[Node],
    ) -> Option<Spans> {
        let src = self.src;
        let attr = member(field(assign, "left")?, src)?;
        let key = single(reads.iter().copied().filter_map(|n| {
            if n.kind() != "subscript"
                || written(n)
                || !self.visible(n)
                || member(field(n, "value")?, src)? != attr
            {
                return None;
            }
            let raw = text(field(n, "subscript")?, src);
            let key = raw
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
                .or_else(|| raw.strip_prefix('"')?.strip_suffix('"'))?;
            self.words.contains(&key).then_some(key)
        }))?;
        let rhs = field(assign, "right")?;
        mapping(cls, init, setup, rhs, src)?;
        let base = member(single(named(field(rhs, "arguments")?))?, src)?;
        let template = single(members.iter().copied().filter(|&n| shadows(n, base, src)))?;
        if template.kind() != "class_definition" {
            return None;
        }
        let setting = single(statements(field(template, "body")?).filter(|&n| {
            n.kind() == "assignment" && field(n, "left").is_some_and(|l| text(l, src) == key)
        }))?;
        if setup.iter().chain(reads).any(|&n| {
            written(n)
                && (member(n, src) == Some(base)
                    || n.kind() == "subscript"
                        && field(n, "value").and_then(|v| member(v, src)) == Some(attr)
                        && field(n, "subscript").is_none_or(|k| {
                            text(k, src).trim_matches(['\'', '"']) == key || k.kind() != "string"
                        }))
        }) {
            return None;
        }
        let mut spans = vec![
            (range(cls).0, range(cls).0),
            (range(template).0, range(template).0),
            range(setting),
            header(init)?,
            range(assign),
        ];
        for n in statements(field(init, "body")?)
            .skip_while(|&n| n != assign)
            .skip(1)
        {
            if n.kind() != "call" {
                break;
            }
            let fun = field(n, "function")?;
            if fun.kind() != "attribute"
                || member(field(fun, "object")?, src) != Some(attr)
                || text(field(fun, "attribute")?, src) != "update"
            {
                break;
            }
            spans.push(range(n));
        }
        // Every mutating operation must be part of the shown override
        // chain. A later update could silently replace the requested key.
        if setup.iter().chain(reads).any(|&n| {
            n.kind() == "call"
                && field(n, "function").is_some_and(|f| {
                    field(f, "object").and_then(|v| member(v, src)) == Some(attr)
                        && field(f, "attribute").is_some_and(|id| {
                            matches!(
                                text(id, src),
                                "update"
                                    | "clear"
                                    | "pop"
                                    | "popitem"
                                    | "setdefault"
                                    | "__setitem__"
                                    | "__delitem__"
                            )
                        })
                })
                && !spans.contains(&range(n))
        }) {
            return None;
        }
        Some(spans)
    }
}
