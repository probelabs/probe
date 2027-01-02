//! Two visible implementations may omit both the dispatcher and the
//! condition choosing between them. Verify its actual local imports before
//! restoring a short, self-contained path.
use super::*;
use support::{range, text, unwrap_declaration};

use related::commonjs::{binding, constant, export_value, named, single};
// Follow a single direct export. Decline mutable declarations, export
// aliases, spreads, conditional assignments and additional export writes.
fn exported<'t>(root: Node<'t>, src: &str, id: &str, default: bool) -> Option<Node<'t>> {
    let value = export_value(root, src)?;
    let name = if default && value.kind() == "identifier" {
        text(value, src)
    } else if !default
        && value.kind() == "object"
        && named(value).all(|n| n.kind() == "shorthand_property_identifier")
    {
        single(named(value).filter(|n| text(*n, src) == id))?;
        id
    } else {
        return None;
    };
    single(named(root).filter(|n| {
        constant(*n)
            .and_then(|v| v.child_by_field_name("name"))
            .is_some_and(|key| text(key, src) == name)
    }))
}

fn callee<'s>(call: Node<'_>, src: &'s str) -> Option<&'s str> {
    let id = call.child_by_field_name("function")?;
    (call.kind() == "call_expression" && id.kind() == "identifier").then(|| text(id, src))
}

// Keep the predicate's short chain of immediately preceding constant
// inputs. Stop at the first declaration not used in the shown expression.
fn inputs<'t>(mut start: Node<'t>, src: &str) -> Node<'t> {
    for _ in 0..3 {
        let Some(prev) = start.prev_named_sibling() else {
            break;
        };
        let Some(key) = constant(prev).and_then(|v| v.child_by_field_name("name")) else {
            break;
        };
        let mut pending = vec![start];
        let mut used = false;
        while let Some(node) = pending.pop() {
            if node.kind() == "identifier" && text(node, src) == text(key, src) {
                used = true;
                break;
            }
            pending.extend(named(node));
        }
        if !used {
            break;
        }
        start = prev;
    }
    start
}

fn path_evidence(
    root: Node<'_>,
    body: Node<'_>,
    src: &str,
    path: &Path,
    allowed: &HashSet<PathBuf>,
    out: &[SearchResult],
) -> Option<[SearchResult; 2]> {
    if root.has_error() || !allowed.contains(path) {
        return None;
    }
    let ret = body.named_child(body.named_child_count().checked_sub(1)?)?;
    let branch = ret.named_child(0)?;
    if ret.kind() != "return_statement" || branch.kind() != "ternary_expression" {
        return None;
    }
    let yes = branch.child_by_field_name("consequence")?;
    let no = branch.child_by_field_name("alternative")?;
    let test = branch.child_by_field_name("condition")?;
    let param = single(named(test.child_by_field_name("arguments")?))?;
    if param.kind() != "identifier" {
        return None;
    }
    let setup = unwrap_declaration(ret.prev_named_sibling()?);
    if setup.kind() != "assignment_expression"
        || text(setup.child_by_field_name("left")?, src) != text(param, src)
    {
        return None;
    }
    let init = setup.child_by_field_name("right")?;
    if text(single(named(init.child_by_field_name("arguments")?))?, src) != text(param, src) {
        return None;
    }
    let mut arms = Vec::new();
    let mut files = HashSet::new();
    let mut support = Vec::new();
    for (index, call) in [yes, no, init, test].into_iter().enumerate() {
        let id = callee(call, src)?;
        let (file, default) = binding(root, src, id, path, allowed, false)?;
        if !files.insert(file.clone()) {
            return None;
        }
        let (code, tree) = related::parse(&file)?;
        if tree.root_node().has_error() {
            return None;
        }
        let decl = exported(tree.root_node(), &code, id, default)?;
        if index < 2 {
            if !named(call.child_by_field_name("arguments")?)
                .any(|n| text(n, src) == text(param, src))
            {
                return None;
            }
            let hit = out.iter().find(|h| {
                Path::new(&h.file) == file
                    && h.lines == range(decl)
                    && h.code.trim() == text(decl, &code).trim()
            })?;
            arms.push(hit.context_role);
            if !matches!(
                hit.context_role,
                Some(ContextRole::Primary | ContextRole::Support)
            ) {
                return None;
            }
            continue;
        }
        let start = if index == 3 {
            inputs(decl, &code)
        } else {
            decl
        };
        let lines = (range(start).0, range(decl).1);
        let excerpt = &code[start.start_byte()..decl.end_byte()];
        if lines.1 - lines.0 >= 24
            || excerpt.len() > 1500
            || out.iter().any(|h| Path::new(&h.file) == file)
        {
            return None;
        }
        support.push(SearchResult {
            file: file.to_string_lossy().into_owned(),
            lines,
            code: excerpt.to_owned(),
            node_type: decl.kind().to_owned(),
            context_role: Some(ContextRole::Related),
            ..Default::default()
        });
    }
    if arms.len() != 2 || arms[0] == arms[1] {
        return None;
    }
    support.try_into().ok()
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
    allowed: &HashSet<PathBuf>,
) {
    if out.len() < 2
        || out.len() + 3 > options.max_results.unwrap_or(usize::MAX)
        || !out[0].file.ends_with(".js")
        || out[0].context_role != Some(ContextRole::Primary)
        || !out
            .iter()
            .any(|r| r.context_role == Some(ContextRole::Support))
    {
        return;
    }
    let covered = out
        .iter()
        .fold(0, |bits, r| bits | term_mask(&r.code, &intent.terms));
    for d in docs
        .iter()
        .take(24)
        .filter(|d| {
            !d.test
                && !d.ambiguous
                && d.owner.is_empty()
                && d.path.extension().is_some_and(|e| e == "js")
                && d.code.len() < 920
                && d.lines.1 - d.lines.0 < 13
                && d.code.contains('?')
                && d.code.contains("return")
                && !out.iter().any(|h| Path::new(&h.file) == d.path.as_path())
        })
        .take(3)
    {
        let Some(extra) = d.with_body(|body, src| {
            let (_, tree) = d.snapshot()?;
            path_evidence(tree.root_node(), body, src, &d.path, allowed, out)
        }) else {
            continue;
        };
        if term_mask(&extra[1].code, &intent.terms) & !covered == 0 {
            continue;
        }
        let old = out.len();
        for hit in std::iter::once(result(d, ContextRole::Related, intent)).chain(extra) {
            if !fits_page(out, None, &hit.code, options) {
                out.truncate(old);
                return;
            }
            out.push(hit);
        }
        return;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    const ROUTER: &str = r#"const {fast} = require('./fast.js')
const {safe} = require('./safe.js')
const choose = require('./choose.js')
const hydrate = require('./hydrate.js')
const deliver = cfg => {
  cfg = hydrate(cfg)
  return choose(cfg) ? fast(cfg) : safe(cfg)
}
module.exports = deliver"#;
    const RULE:&str="const unrelated = 17\nconst version = process.version\nconst current = +version.split('.')[0] > 13\nconst choose = current ? opt => opt.ready : () => false\nmodule.exports = choose";
    fn sample(
        router: &str,
        policy: &str,
        omit: bool,
        duplicate: bool,
    ) -> Option<[SearchResult; 2]> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("router.js");
        let mut allowed = HashSet::new();
        for (name, code) in [
            ("router.js", router),
            ("choose.js", policy),
            (
                "hydrate.js",
                "const hydrate = opt => ({ready: true, ...opt})\nmodule.exports = hydrate",
            ),
        ] {
            let file = dir.path().join(name);
            fs::write(&file, code).unwrap();
            if !omit || name != "hydrate.js" {
                allowed.insert(file);
            }
        }
        let mut out = Vec::new();
        for (name, role) in [
            ("fast", ContextRole::Primary),
            ("safe", ContextRole::Support),
        ] {
            let file = dir.path().join(format!("{name}.js"));
            let code = format!("const {name} = opt => run(opt)");
            let extra = if duplicate && name == "safe" {
                "\nmodule.exports = fallback"
            } else {
                ""
            };
            fs::write(&file, format!("{code}\nmodule.exports = {{{name}}}{extra}")).unwrap();
            allowed.insert(file.clone());
            out.push(SearchResult {
                file: file.to_string_lossy().into_owned(),
                lines: (1, 1),
                code,
                context_role: Some(role),
                ..Default::default()
            });
        }
        let (src, tree) = related::parse(&path)?;
        let root = tree.root_node();
        let body = support::focus_node(root, (5, 8))?.child_by_field_name("body")?;
        path_evidence(root, body, &src, &path, &allowed, &out)
    }
    #[test]
    fn restore_the_visible_branch_inputs_and_predicate() {
        let [init, rule] = sample(ROUTER, RULE, false, false).unwrap();
        assert!(init.code.contains("ready: true"));
        assert!(rule.code.contains("version.split"));
        assert!(!rule.code.contains("unrelated"));
        assert_eq!(rule.lines, (2, 4));
        for r in [init, rule] {
            assert_eq!(r.context_role, Some(ContextRole::Related));
            assert!(r.call_site.is_none());
        }
    }
    #[test]
    fn refuse_shadowed_uncertain_and_unrelated_branches() {
        for router in [
            ROUTER.replace("cfg => {", "(cfg, fast) => {"),
            ROUTER.replace("cfg => {", "(cfg, require) => {"),
            ROUTER.replace("require('./fast.js')", "require('third-party')"),
            ROUTER.replace("safe(cfg)", "safe(other)"),
            ROUTER.replace("choose(cfg)", "choose(other)"),
            ROUTER.replace("hydrate(cfg)", "hydrate(other)"),
            ROUTER.replace("safe(cfg)", "other.safe(cfg)"),
            ROUTER.replace("cfg = hydrate", "other = hydrate"),
        ] {
            assert!(sample(&router, RULE, false, false).is_none(), "{router}");
        }
        assert!(sample(ROUTER, RULE, true, false).is_none());
        assert!(sample(ROUTER, RULE, false, true).is_none());
        assert!(sample(
            ROUTER,
            &RULE.replace("module.exports", "exports.alias"),
            false,
            false
        )
        .is_none());
    }
}
