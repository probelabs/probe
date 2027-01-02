//! A qualified request can name an overload set, or a definition whose
//! declarator carries its own owner. Neither proves dispatch at a call site.
use super::super::*;
use crate::extract::symbol_finder::method_name;
use crate::search::search_output;

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    d: &Candidate,
    intent: &Intent,
    options: &SearchOptions<'_>,
    required: &[usize],
) -> Option<()> {
    let mut hit = owner_context::member_preserving(d, intent, required)?;
    if !fits_page(out, None, &hit.code, options) {
        return None;
    }
    hit.rank = Some(out.len() + 1);
    hit.context_role = Some(if hit.code == d.code {
        ContextRole::Candidate
    } else {
        ContextRole::CandidateOutline
    });
    out.push(hit);
    Some(())
}

// Read the scope and leaf from the declarator. A comment or whitespace
// between the scope operator and the method need not appear in the query.
pub(in crate::search::definitions) fn external(d: &Candidate, scope: &str, name: &str) -> bool {
    // A broken body does not prove an implementation, but its intact
    // declarator can still rule out a unique inline overload.
    d.name.contains("::")
        && d.name.ends_with(name)
        && owner_context::declaration_node(d).is_some_and(|(node, src)| {
            if node
                .child_by_field_name("declarator")
                .is_some_and(|decl| decl.has_error())
            {
                if let Some(pair) = misplaced_owner(node, src) {
                    return pair == (scope, name);
                }
                if crate::language::header_recovery::method_name(node).is_none() {
                    return false;
                }
            }
            method_name(node, src.as_bytes()) == Some((Some(scope), name))
        })
}

// A leading macro can make the parser consume the return type as the
// scope and put the real owner in a single ERROR just before "::".
// Only accept that precise shape for a preview. The normal preview
// checks still require an intact body, parameter list and isolated span.
fn misplaced_owner<'a>(node: Node<'_>, src: &'a str) -> Option<(&'a str, &'a str)> {
    let decl = node.child_by_field_name("declarator")?;
    let id = decl.child_by_field_name("declarator")?;
    if id.kind() != "qualified_identifier" || id.child_count() != 4 {
        return None;
    }
    let ty = id.child(0)?;
    let error = id.child(1)?;
    let owner = error.named_child(0)?;
    let op = id.child(2)?;
    let name = id.child(3)?;
    if ty.kind() != "namespace_identifier"
        || ty.has_error()
        || !error.is_error()
        || error.named_child_count() != 1
        || owner.kind() != "identifier"
        || owner.byte_range() != error.byte_range()
        || op.kind() != "::"
        || op.is_missing()
        || name.kind() != "identifier"
        || name.has_error()
        || [ty, owner, name].iter().any(|n| n.is_missing())
        || !src
            .get(ty.end_byte()..owner.start_byte())?
            .starts_with(char::is_whitespace)
    {
        return None;
    }
    for (parent, permitted) in [(node, decl), (decl, id), (id, error)] {
        if parent
            .children(&mut parent.walk())
            .any(|c| c.has_error() && c != permitted)
        {
            return None;
        }
    }
    Some((support::text(owner, src), support::text(name, src)))
}

pub(in crate::search::definitions) fn declarations(
    docs: &[Candidate],
    scope: &str,
    names: &[&str],
    intent: &Intent,
    options: &SearchOptions<'_>,
) -> Option<Vec<SearchResult>> {
    if !scope.starts_with(char::is_uppercase) && names.len() != 1 {
        return None;
    }
    let mut out = Vec::new();
    let mut owner = None;
    let mut file = None;
    for &name in names {
        let mut group: Vec<_> = docs
            .iter()
            .filter(|d| {
                (d.name == name && !d.lexical_owner && qualified::owner(d) == scope)
                    || external(d, scope, name)
            })
            .collect();
        // The AST is already available. A single name can have many
        // small forwarding variants. Bound verification work separately
        // from rendered size, and still require every choice to fit.
        let max_choices = if names.len() == 1 { 32 } else { 16 };
        if group.is_empty()
            || out.len() + group.len() > max_choices
            || options
                .max_results
                .is_some_and(|limit| out.len() + group.len() > limit)
        {
            return None;
        }
        // Leave unique directly declared members on the verified path.
        if names.len() == 1 && group.len() == 1 && group[0].name == name {
            return None;
        }
        group.sort_by_key(|d| d.lines);
        for d in group {
            if !d.eligible
                || d.test
                || *file.get_or_insert(d.path.as_path()) != d.path.as_path()
                || out.iter().any(|h| roots::overlaps(h, &d.path, d.lines))
            {
                return None;
            }
            let (node, src) = owner_context::declaration_node(d)?;
            let parent = wrapper(node).parent()?;
            if node.has_error() {
                // Display only. A modifier may confuse the return type
                // without changing the qualified identifier or body.
                if names.len() != 1 {
                    return None;
                }
                if !matches!(
                    parent.kind(),
                    "translation_unit" | "declaration_list" | "compound_statement"
                ) {
                    return None;
                }
                // A namespace macro may be parsed as a block, but a
                // well-formed enclosing function cannot define a method.
                if parent.kind() == "compound_statement"
                    && parent.parent().is_some_and(|outer| {
                        outer
                            .child_by_field_name("declarator")
                            .is_some_and(|d| d.kind() == "function_declarator" && !d.has_error())
                    })
                {
                    return None;
                }
                let mut hit = qualified::preview(d, name, intent)?;
                let prefix = if let Some((owner, _)) = misplaced_owner(node, src) {
                    owner
                } else {
                    let id = crate::language::header_recovery::method_name(node)?;
                    support::text(id, src).rsplit_once("::")?.0.trim()
                };
                let key = (parent.id(), Some(prefix));
                if *owner.get_or_insert(key) != key || !fits_page(&out, None, &hit.code, options) {
                    return None;
                }
                hit.rank = Some(out.len() + 1);
                out.push(hit);
                continue;
            }
            let key = match (node.kind(), parent.kind()) {
                ("method_declaration", "class_body" | "declaration_list")
                | ("function_definition", "field_declaration_list") => {
                    let class = parent.parent()?;
                    if !matches!(
                        class.kind(),
                        "class_declaration"
                            | "struct_declaration"
                            | "class_specifier"
                            | "struct_specifier"
                    ) || support::text(class.child_by_field_name("name")?, src) != scope
                        || d.name != name
                    {
                        return None;
                    }
                    if parent.kind() == "field_declaration_list" {
                        // The class and its out-of-class definition must
                        // share the same lexical namespace, not just a name.
                        (class.parent()?.id(), Some(scope))
                    } else {
                        (class.id(), None)
                    }
                }
                ("function_definition", "translation_unit" | "declaration_list") => {
                    // East::C and West::C can share a translation unit.
                    let (prefix, _) = d.name.rsplit_once("::")?;
                    (parent.id(), Some(prefix.trim()))
                }
                _ => return None,
            };
            if *owner.get_or_insert(key) != key {
                return None;
            }
            append(
                &mut out,
                d,
                intent,
                options,
                &super::controls::required(d, intent)?,
            )?;
        }
    }
    search_output::choices_fit(&out, options).then_some(out)
}
