//! Recover a relevant operation outside the lexical shortlist. A selector
//! identifies a possible implementation, never a proven dynamic dispatch.
//! Keep only definitions with independent evidence in their executable body.
use super::*;

#[derive(Default)]
pub(super) struct Targets {
    pub calls: HashSet<String>,
    pub offsets: Vec<(String, usize)>,
    pub types: HashSet<String>,
    pub defaults: HashSet<String>,
    pub receivers: HashMap<String, HashSet<String>>,
    pub catches: bool,
    pub free: HashSet<String>,
}

pub(super) fn targets(best: &Candidate, visible: Option<&[usize]>) -> Targets {
    collect(best, visible, false)
}

pub(super) fn collect(best: &Candidate, visible: Option<&[usize]>, scoped: bool) -> Targets {
    let mut result = Targets::default();
    let Some(body) = best.path.extension().and_then(|s| s.to_str()) else {
        return result;
    };
    let path = best.path.as_path();
    if !path
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= 2 * 1024 * 1024)
    {
        return result;
    }
    let Ok(src) = std::fs::read_to_string(path) else {
        return result;
    };
    let Ok(tree) = get_or_parse_tree_pooled(&path.to_string_lossy(), &src, body) else {
        return result;
    };
    let Some(node) = support::focus_node(tree.root_node(), best.lines)
        .or_else(|| slicing::bound_literal(tree.root_node(), &src, best.lines, &best.code))
    else {
        return result;
    };
    if node.has_error() || node.byte_range().len() > 128 * 1024 {
        return result;
    }
    if scoped && visible.is_some() {
        // A parameter, local binding or reassignment can shadow a module.
        let refs = support::references_with_sites(node, &src, None, |_, _| {}).0;
        result.free.extend(
            refs.keys()
                .filter(|(_, member)| !member)
                .map(|(name, _)| name.to_string()),
        );
        let mut cursor = tree.root_node().walk();
        for child in tree.root_node().named_children(&mut cursor) {
            if let Some(name) = function_name(child) {
                result.free.remove(support::text(name, &src));
            }
        }
    }
    let minimum = if scoped { 4 } else { 5 };
    let mut stack = vec![node];
    let mut cursor = node.walk();
    while let Some(n) = stack.pop() {
        if n != node && function_name(n).is_some() {
            continue;
        }
        stack.extend(n.named_children(&mut cursor));
        result.catches |= matches!(n.kind(), "except_clause" | "catch_clause" | "catch_block");
        let constructor = matches!(
            n.kind(),
            "object_creation_expression" | "new_expression" | "object_creation"
        );
        let name = if constructor {
            n.child_by_field_name("type")
                .or_else(|| n.child_by_field_name("constructor"))
        } else if matches!(
            n.kind(),
            "method_invocation" | "member_call_expression" | "nullsafe_member_call_expression"
        ) {
            n.child_by_field_name("name")
        } else if let Some(f) = n.child_by_field_name("function") {
            // For a qualified constructor/conversion the type may be
            // more distinctive than the final verb (e.g. Codec::from).
            if f.kind() == "scoped_identifier" {
                if let Some(path) = f.child_by_field_name("path") {
                    let ty = path.child_by_field_name("name").unwrap_or(path);
                    let key = support::text(ty, &src);
                    if key.chars().next().is_some_and(char::is_uppercase)
                        && key.len() <= 96
                        && visible.is_none_or(|rows| {
                            (ty.start_position().row + 1)
                                .checked_sub(best.lines.0)
                                .is_some_and(|r| rows.contains(&r))
                        })
                    {
                        result.types.insert(key.to_owned());
                    }
                }
            }
            f.child_by_field_name("field")
                .or_else(|| f.child_by_field_name("property"))
                .or_else(|| f.child_by_field_name("attribute"))
                .or_else(|| f.child_by_field_name("name"))
                .or(Some(f))
        } else {
            None
        };
        let Some(name) = name else { continue };
        let key = support::text(name, &src);
        if !(minimum..=96).contains(&key.len())
            || !key.chars().all(|c| c == '_' || c.is_alphanumeric())
            || visible.is_some_and(|rows| {
                (name.start_position().row + 1)
                    .checked_sub(best.lines.0)
                    .is_none_or(|offset| !rows.contains(&offset))
            })
        {
            continue;
        }
        if constructor {
            // Bind the constructor to its nearest arm, not a fixed number
            // of lines after a label that could include the next case.
            let mut arm = n.parent();
            while let Some(a) = arm {
                if a == node {
                    break;
                }
                if matches!(
                    a.kind(),
                    "switch_section"
                        | "switch_case"
                        | "switch_default"
                        | "switch_block_statement_group"
                        | "case_statement"
                        | "match_arm"
                ) {
                    let text = support::text(a, &src).trim_start();
                    if a.kind() == "switch_default"
                        || text.starts_with("default:")
                        || text.starts_with("_ =>")
                    {
                        result.defaults.insert(key.to_owned());
                    }
                    break;
                }
                arm = a.parent();
            }
        } else {
            let receiver = n.child_by_field_name("object").or_else(|| {
                n.child_by_field_name("function").and_then(|f| {
                    f.child_by_field_name("object")
                        .or_else(|| f.child_by_field_name("value"))
                        .or_else(|| f.child_by_field_name("operand"))
                })
            });
            if let Some(object) = receiver.filter(|r| r.byte_range().len() <= 96) {
                result
                    .receivers
                    .entry(key.to_owned())
                    .or_default()
                    .insert(support::text(object, &src).to_owned());
            }
            if let Some(offset) = (name.start_position().row + 1).checked_sub(best.lines.0) {
                result.offsets.push((key.to_owned(), offset));
            }
        }
        let set = if constructor {
            &mut result.types
        } else {
            &mut result.calls
        };
        set.insert(key.to_owned());
    }
    result
}

// A distinctive segment of a directly invoked free function often names
// its translation unit. Use at most two in-scope neighbors. Never claim a
// call edge: the build configuration and linker are unknown.
pub(super) fn neighboring_function(
    best: &Candidate,
    names: &Targets,
    intent: &Intent,
    allowed: &HashSet<PathBuf>,
    out: &[SearchResult],
) -> Option<SearchResult> {
    let path = best.path.as_path();
    let ext = path.extension()?.to_str()?;
    if !matches!(ext, "c" | "cc" | "cxx" | "cpp") {
        return None;
    }
    let mut probes = Vec::new();
    for &index in &best.direct {
        let (name, member, _) = &best.calls[index];
        if *member
            || !names.calls.contains(name)
            || term_mask(name, &intent.terms) == 0
            || out
                .iter()
                .skip(1)
                .any(|r| r.code.lines().take(3).any(|s| s.contains(name)))
        {
            continue;
        }
        words(name, |part| {
            if part.len() >= 3 {
                let target = path.with_file_name(part.to_lowercase()).with_extension(ext);
                if target != path && allowed.contains(&target) && !is_test_file(&target) {
                    probes.push((target, name));
                }
            }
        });
    }
    probes.sort_unstable();
    probes.dedup();
    for (target, name) in probes.into_iter().take(2) {
        if !target
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= 512 * 1024)
        {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&target) else {
            continue;
        };
        if !text.contains(name) {
            continue;
        }
        let Ok(tree) = get_or_parse_tree_pooled(&target.to_string_lossy(), &text, ext) else {
            continue;
        };
        let mut cursor = tree.root_node().walk();
        let mut defs = tree.root_node().named_children(&mut cursor).filter(|node| {
            node.kind() == "function_definition"
                && function_name(*node).is_some_and(|id| support::text(id, &text) == name)
        });
        let Some(node) = defs.next() else { continue };
        if defs.next().is_some() || node.has_error() || node.byte_range().len() > FULL_BYTES {
            continue;
        }
        let lines = support::range(node);
        let code = support::text(node, &text);
        let mut cursor = node.walk();
        if lines.1 - lines.0 >= FULL_LINES
            || node.named_children(&mut cursor).any(|c| {
                c.kind() == "storage_class_specifier" && support::text(c, &text) == "static"
            })
        {
            continue;
        }
        let Some(body) = node.child_by_field_name("body") else {
            continue;
        };
        if !body
            .named_children(&mut cursor)
            .any(|c| matches!(c.kind(), "if_statement" | "switch_statement"))
        {
            continue;
        }
        return Some(SearchResult {
            file: target.to_string_lossy().into_owned(),
            lines,
            code: code.into(),
            node_type: node.kind().into(),
            context_role: Some(ContextRole::Support),
            ..Default::default()
        });
    }
    None
}
