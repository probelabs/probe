//! Two arguments normalized by the same small helper, then combined.
//! Offer the two exact bodies together only if the caller is visible.
use super::*;
use related::commonjs::{named, single};

fn scalar(node: Node<'_>) -> Option<Node<'_>> {
    if node.kind() == "expression_list" {
        single(named(node))
    } else {
        Some(node)
    }
}

fn assignment<'a>(statement: Node, src: &'a str) -> Option<(&'a str, &'a str, &'a str)> {
    let key = scalar(binding(statement)?)?;
    let mut decl = statement;
    if matches!(
        decl.kind(),
        "expression_statement" | "lexical_declaration" | "variable_declaration"
    ) {
        decl = single(named(decl))?;
    }
    let call = scalar(
        decl.child_by_field_name("value")
            .or_else(|| decl.child_by_field_name("right"))?,
    )?;
    let arg = single(named(call.child_by_field_name("arguments")?))?;
    let fun = call.child_by_field_name("function")?;
    (matches!(call.kind(), "call" | "call_expression")
        && key.kind() == "identifier"
        && arg.kind() == "identifier")
        .then(|| (text(key, src), text(fun, src), text(arg, src)))
}

fn producer(d: &Candidate) -> Option<String> {
    d.with_body(|body, src| {
        let decl = body.parent()?;
        let body = named(body)
            .find(|n| n.kind() == "statement_list")
            .unwrap_or(body);
        let mut stmts = named(body).filter(|n| !n.is_extra());
        let (x, f, a) = assignment(stmts.next()?, src)?;
        let (y, g, b) = assignment(stmts.next()?, src)?;
        let receiver = f.split_once('.').map_or(f, |(base, _)| base);
        if x == y || a == b || f != g || x == b || [x, y, a, b].contains(&receiver) {
            return None;
        }
        let args = decl.child_by_field_name("parameters")?;
        let formal = |id| {
            named(args).any(|param| {
                arguments::simple_name(param, src) == Some(id)
                    || param.kind() == "parameter_declaration"
                        && param
                            .children_by_field_name("name", &mut param.walk())
                            .any(|n| text(n, src) == id)
            })
        };
        if !formal(a) || !formal(b) {
            return None;
        }
        // Require a single operation on the values before any intervening statement.
        let mut join = stmts.next()?;
        while matches!(
            join.kind(),
            "lexical_declaration"
                | "variable_declaration"
                | "expression_statement"
                | "return_statement"
                | "return_expression"
        ) {
            join = single(named(join))?;
        }
        join = match join.kind() {
            "variable_declarator" | "let_declaration" => join.child_by_field_name("value")?,
            "short_var_declaration" | "assignment" => scalar(join.child_by_field_name("right")?)?,
            _ => join,
        };
        let operands = match join.kind() {
            "binary_expression" | "binary_operator" | "comparison_operator" => join,
            "call" | "call_expression" => join.child_by_field_name("arguments")?,
            _ => return None,
        };
        let values: Vec<_> = named(operands).map(|n| text(n, src)).collect();
        if values != [x, y] && values != [y, x] {
            return None;
        }
        let name = if d.static_method {
            let (owner, method) = f.split_once('.')?;
            if owner != d.owner
                || !support::references(decl, src, None).contains_key(&(owner, false))
            {
                return None;
            }
            method
        } else {
            if !d.owner.is_empty()
                || !support::references(decl, src, None).contains_key(&(f, false))
            {
                return None;
            }
            f
        };
        Some(name.to_owned())
    })
}

// A class can be patched in either module. Keep class values that
// escape through arguments, aliases or computed access out of hints.
fn stable_class(source: &Candidate, owner: &str, target: &Candidate, leaf: &Candidate) -> bool {
    let Some((src, tree)) = source.snapshot() else {
        return false;
    };
    let root = tree.root_node();
    let (writes, _) = support::possible_writes(root, src);
    if root.has_error()
        || [owner, &target.name, &leaf.name]
            .iter()
            .any(|name| writes.contains(*name))
    {
        return false;
    }
    let mut todo = vec![root];
    while let Some(n) = todo.pop() {
        if n.kind() == "identifier"
            && text(n, src) == owner
            && !n.parent().is_some_and(|p| {
                matches!(
                    p.kind(),
                    "import_clause" | "import_specifier" | "class_declaration"
                ) || p.kind() == "member_expression" && p.child_by_field_name("object") == Some(n)
            })
        {
            return false;
        }
        todo.extend(named(n));
    }
    true
}

pub(super) fn find<'a>(
    out: &[SearchResult],
    docs: &'a [Candidate],
    allowed: &HashSet<PathBuf>,
) -> Option<[&'a Candidate; 2]> {
    let safe = |d: &Candidate| {
        d.eligible
            && evidence::linkable(d)
            && !d.test
            && !d.lexical_owner
            && d.code.len() <= FULL_BYTES
            && allowed.contains(&*d.path)
            && !cooccurrence::overlap(d, out)
    };
    let mut probes = 8usize;
    let mut answer = None;
    for d in docs
        .iter()
        .take(128)
        .filter(|d| {
            d.name.len() >= 4
                && d.lines.1 - d.lines.0 < 64
                && (d.owner.is_empty() || d.static_method)
                && d.code.matches('=').take(2).count() == 2
                && out.iter().take(8).any(|h| h.code.contains(&d.name))
                && safe(d)
        })
        .take(8)
    {
        let Some(name) = producer(d) else { continue };
        let Some(leaf) = single(
            docs.iter()
                .filter(|c| c.path == d.path && c.name == name && c.owner == d.owner),
        ) else {
            continue;
        };
        if leaf.lines.1 - leaf.lines.0 >= 10
            || !safe(leaf)
            || !d.same_scope(leaf)
            || d.static_method != leaf.static_method
            || d.owner_range != leaf.owner_range
            || !navigation::safe_target(&d.path)
            || !crate::extract::can_suggest(&d.path)
            || !leaf
                .with_body(|body, src| {
                    Some(arguments::formals(body.parent()?, src, true)?.len() == 1)
                })
                .unwrap_or(false)
        {
            continue;
        }
        let Some((src, tree)) = d.snapshot() else {
            continue;
        };
        let root = tree.root_node();
        if root.has_error() || support::uncertain_callable(root, src, &name) {
            continue;
        }
        if d.static_method {
            if !stable_class(d, &d.owner, d, leaf) {
                continue;
            }
        } else {
            let (writes, _) = support::possible_writes(root, src);
            if writes.contains(name.as_str()) || writes.contains(d.name.as_str()) {
                continue;
            }
        }
        let mut attempts = 0;
        let connected = out.iter().take(8).any(|h| {
            if h.context_role == Some(ContextRole::Alternative) || !h.code.contains(&d.name) {
                return false;
            }
            let Some(caller) = docs
                .iter()
                .take(80)
                .find(|c| c.lines == h.lines && c.path.as_path() == Path::new(&h.file))
            else {
                return false;
            };
            let Some(rows) = within::visible(h, caller) else {
                return false;
            };
            if caller.path == d.path {
                return caller.same_scope(d)
                    && caller.direct.iter().any(|&site| {
                        let (id, member, offset) = &caller.calls[site];
                        id == &d.name
                            && rows.contains(&(caller.lines.0 + offset))
                            && evidence::invocation(caller, d, site, *member)
                    });
            }
            if probes == 0 || attempts >= 2 {
                return false;
            }
            probes -= 1;
            attempts += 1;
            if d.static_method {
                let Some(import) = single(
                    caller
                        .snapshot()
                        .map(|(src, tree)| {
                            related::resolve(&caller.path, allowed, tree.root_node(), src)
                        })
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|i| {
                            i.file == d.path.as_path()
                                && (i.symbol == "default" || i.symbol == d.owner)
                        }),
                ) else {
                    return false;
                };
                if !stable_class(caller, &import.local, d, leaf) {
                    return false;
                }
            }
            let anchors: Vec<_> = rows
                .iter()
                .filter_map(|i| i.checked_sub(h.lines.0))
                .collect();
            related::dependencies_with_local(h, Some(&anchors), allowed, false, &[], &[])
                .iter()
                .any(|r| Path::new(&r.file) == d.path.as_path() && r.lines == d.lines)
        });
        if connected && answer.replace([d, leaf]).is_some() {
            return None;
        }
    }
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(input: &str, lib: &str) -> Option<[(usize, usize); 2]> {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let intent = Intent {
            terms: ["score", "distance", "scale"].map(term).into(),
            related: HashMap::new(),
            identifier: None,
            forced: false,
            question: true,
            plain_name: false,
            actions: HashSet::new(),
        };
        let mut docs = Vec::new();
        let mut allowed = HashSet::new();
        for (file, source) in [("score.js", input), ("math.js", lib)] {
            let path = root.join(file);
            std::fs::write(&path, source).unwrap();
            docs.extend(collect_definitions(&path, source, &intent, false, None));
            allowed.insert(path);
        }
        let caller = docs.iter().find(|c| c.name == "score").unwrap();
        let hit = result(caller, ContextRole::Related, &intent);
        find(&[hit], &docs, &allowed).map(|pair| pair.map(|d| d.lines))
    }

    const CALLER: &str = "import Chart from './math.js';
function score(x, y) {
  return [1, 2].includes(Chart.distance(x, y));
}";
    const LIB: &str = "export default class Chart {
  static scale(v) {
    return v * 2;
  }
  static distance(left, right) {
    const a = Chart.scale(left);
    const b = Chart.scale(right);
    const spread = Math.max(a, b);
    return spread > 0;
  }
}";

    #[test]
    fn both_ranges_are_specific_to_the_invocation() {
        assert_eq!(pair(CALLER, LIB), Some([(5, 10), (2, 4)]));
        for patch in [
            "Chart.scale = other;",
            "Object.defineProperty(Chart, 'distance', {});",
        ] {
            assert!(pair(&format!("{CALLER}\n{patch}"), LIB).is_none());
            assert!(pair(CALLER, &format!("{LIB}\n{patch}")).is_none());
        }
        assert!(pair(&CALLER.replace("score(x, y)", "score(x, y, Chart)"), LIB).is_none());
        assert!(pair(
            &CALLER.replace("Chart.distance(x, y)", "'Chart.distance(x, y)'"),
            LIB
        )
        .is_none());
    }

    #[test]
    fn reject_duplicate_or_modified_helpers_and_unrelated_values() {
        for lib in [
            LIB.replace(
                "static distance",
                "static scale(x) { return 0; }\n  static distance",
            ),
            LIB.replace("scale(right)", "scale(left)"),
            LIB.replace("const a =", "const Chart =")
                .replace("max(a, b)", "max(Chart, b)"),
            LIB.replace("const b =", "const Chart =")
                .replace("max(a, b)", "max(a, Chart)"),
            LIB.replace("left, right", "left, fallback = right"),
            LIB.replace("max(a, b)", "max(a, right)"),
            LIB.replace("static scale", "scale"),
            format!("{LIB}\nChart.scale = other;"),
        ] {
            assert!(pair(CALLER, &lib).is_none(), "{lib}");
        }
    }
}
