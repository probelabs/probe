//! A local lookup on shared state is useful context, not proof of dispatch.
use super::*;

fn member<'n, 's>(n: Node<'n>, code: &'s str) -> Option<(Node<'n>, &'s str)> {
    if !matches!(n.kind(), "attribute" | "member_expression") {
        return None;
    }
    let obj = n.child_by_field_name("object")?;
    let key = n
        .child_by_field_name("attribute")
        .or_else(|| n.child_by_field_name("property"))?;
    Some((obj, text(key, code)))
}

fn lookup<'s>(f: Node, code: &'s str, receiver: &str) -> Option<&'s str> {
    let params = f.child_by_field_name("parameters")?;
    if params.named_children(&mut params.walk()).any(|n| {
        !matches!(
            n.kind(),
            "identifier" | "typed_parameter" | "required_parameter"
        )
    }) {
        return None;
    }
    let body = f.child_by_field_name("body")?;
    let mut cursor = body.walk();
    let mut stmts = body
        .named_children(&mut cursor)
        .filter(|n| !is_comment_node(n));
    let mut ret = stmts.next()?;
    if ret.kind() == "expression_statement" && ret.named_child(0)?.kind() == "string" {
        ret = stmts.next()?;
    }
    if stmts.next().is_some() || ret.kind() != "return_statement" || ret.named_child_count() != 1 {
        return None;
    }
    let value = ret.named_child(0)?;
    let field = match value.kind() {
        "call" | "call_expression" => {
            let (base, op) = member(value.child_by_field_name("function")?, code)?;
            let args = value.child_by_field_name("arguments")?;
            if op != "get"
                || args.named_child_count() != 1
                || args.named_child(0)?.kind() != "identifier"
            {
                return None;
            }
            base
        }
        "subscript" | "subscript_expression" => {
            if value.named_child_count() != 2 || value.named_child(1)?.kind() != "identifier" {
                return None;
            }
            value.named_child(0)?
        }
        _ => value,
    };
    let (obj, key) = member(field, code)?;
    (text(obj, code) == receiver).then_some(key)
}

pub(super) fn getter(
    ops: [Node; 2],
    src: &OutlineSource,
    shown: &HashSet<usize>,
) -> Option<(usize, usize)> {
    let scope = ops[0].parent()?;
    if scope.has_error() || scope.descendant_count() > 24000 {
        return None;
    }
    let receiver = match scope.kind() {
        "block" if scope.parent()?.kind() == "class_definition" => "self",
        "class_body" => "this",
        _ => return None,
    };
    let code = src.text;
    let instance = |f: Node| {
        f.parent() == Some(scope)
            && !support::static_method(f)
            && if receiver == "self" {
                support::receiver_binding(f, code).is_some_and(|id| text(id, code) == receiver)
            } else {
                f.kind() == "method_definition"
            }
    };
    let mut fields = [HashSet::new(), HashSet::new()];
    let mut calls = std::collections::HashMap::new();
    for (f, used) in ops.into_iter().zip(&mut fields) {
        if !instance(f)
            || !shown.contains(&range(function_name(f)?).0)
            || !definitions::test_free(src.tree.as_ref()?, code, src.language.as_deref()?, range(f))
        {
            return None;
        }
        let mut pending = vec![f.child_by_field_name("body")?];
        while let Some(n) = pending.pop() {
            if continuity::callable(n.kind())
                || matches!(n.kind(), "class_definition" | "class" | "class_declaration")
            {
                continue;
            }
            pending.extend(n.named_children(&mut n.walk()));
            if receiver == "self"
                && n.kind() == "identifier"
                && text(n, code) == "self"
                && n.parent()?.child_by_field_name("object") != Some(n)
            {
                return None;
            }
            let Some((obj, key)) = member(n, code) else {
                continue;
            };
            if text(obj, code) != receiver {
                continue;
            }
            let p = n.parent()?;
            let call = p.child_by_field_name("function") == Some(n);
            let (lo, hi) = range(if call { p } else { n });
            if !(lo..=hi).all(|i| shown.contains(&i)) {
                continue;
            }
            if call {
                let args = p.child_by_field_name("arguments")?;
                if args
                    .named_children(&mut args.walk())
                    .any(|arg| arg.kind() != "identifier")
                {
                    continue;
                }
                if !std::iter::successors(p.parent(), |n| n.parent())
                    .take_while(|n| *n != f)
                    .any(|n| matches!(n.kind(), "call" | "call_expression"))
                {
                    *calls.entry(key).or_insert(0usize) += 1;
                }
            } else {
                used.insert(key);
            }
        }
    }
    let writes = support::member_writes(scope, code);
    let peers: Vec<_> = scope.named_children(&mut scope.walk()).collect();
    let mut selected = None;
    for &f in &peers {
        let Some(name) = function_name(f).map(|n| text(n, code)) else {
            continue;
        };
        let (a, b) = range(f);
        if calls.get(name) != Some(&1)
            || writes.contains(name)
            || !instance(f)
            || b - a >= 6
            || (a..=b).any(|i| shown.contains(&i))
            || !isolated(f, code)
            || f.has_error()
            || !lookup(f, code, receiver).is_some_and(|k| fields.iter().all(|s| s.contains(k)))
            || peers
                .iter()
                .filter(|&&n| support::declaration(n, code).is_some_and(|(id, _)| id == name))
                .count()
                != 1
            || !definitions::test_free(src.tree.as_ref()?, code, src.language.as_deref()?, (a, b))
        {
            continue;
        }
        if selected.replace((a, b)).is_some() {
            return None;
        }
    }
    selected
}

#[cfg(test)]
mod tests {
    use super::*;

    fn select(path: &str, code: &str, rows: &[usize]) -> Option<(usize, usize)> {
        let shown = rows.iter().copied().collect();
        let src = OutlineSource::new(path, code);
        let ops = operations(&["open".into(), "close".into()], &src, &shown)?;
        getter(ops, &src, &shown)
    }

    const PY: &str = "class Ledger:
    def open(self, k):
        self.items[k] = True
    def close(self, k):
        if self.lookup(k):
            self.items.pop(k)
    def lookup(self, k):
        \"Find an entry.\"
        return self.items.get(k)";

    #[test]
    fn requires_visible_shared_state_and_a_direct_call() {
        let run = |code: &str| select("ledger.py", code, &[2, 3, 4, 5, 6]);
        assert_eq!(run(PY), Some((7, 9)));
        for hidden in 2..=6 {
            let visible: Vec<_> = (2..=6).filter(|&n| n != hidden).collect();
            assert_eq!(select("ledger.py", PY, &visible), None);
        }
        let shadowed = PY.replace(
            "if self.lookup(k)",
            "self = other\n        if self.lookup(k)",
        );
        assert_eq!(select("ledger.py", &shadowed, &[2, 3, 4, 6, 7]), None);
        for code in [
            PY.replace("if self.lookup(k)", "if bool(self.lookup(k))"),
            PY.replace("if self.lookup(k)", "if other.lookup(k)"),
            PY.replace("if self.lookup(k)", "if self.lookup(convert(k))"),
            PY.replace("if self.lookup(k)", "if lambda: self.lookup(k)"),
            PY.replace("items.get(k)", "items.get(convert(k))"),
            PY.replace("items.get(k)", "other.get(k)"),
            PY.replace("items.pop(k)", "other.pop(k)"),
            format!("{PY}\n    lookup = replacement"),
            format!("{PY}\n    def lookup(self, k): return None"),
            format!("{PY}\n    def swap(self): self.lookup = replacement"),
        ] {
            assert_eq!(run(&code), None, "{code}");
        }
        assert_eq!(select("ledger.py", PY, &[2, 3, 4, 5, 6, 8]), None);
    }

    #[test]
    fn requires_an_instance_method_on_the_same_class() {
        let js = "class Ledger {
    open(k) { this.items[k] = true; }
    close(k) { if (this.lookup(k)) delete this.items[k]; }
    lookup(k) { return this.items[k]; }
}";
        let run = |s: &str| select("ledger.js", s, &[2, 3]);
        assert_eq!(run(js), Some((4, 4)));
        assert_eq!(run(&js.replace("    lookup(", "    static lookup(")), None);
        assert_eq!(
            run(&js.replace("    lookup(", "}\nclass Alternate {\n    lookup(")),
            None
        );
        assert_eq!(
            run(&js.replace("    lookup(", "    lookup = other;\n    lookup(")),
            None
        );
        assert_eq!(
            run(&js.replace("this.lookup(k)", "this.lookup(k) || this.lookup(k)")),
            None
        );
    }
}
