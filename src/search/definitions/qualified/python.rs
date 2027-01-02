//! A typing overload group can supply one declaration preview. Keep its
//! ambiguity intact for owner resolution and call edges.
use super::super::{
    overloads,
    related::commonjs::{named, single},
    support,
};
use super::Candidate;

pub(super) fn concrete<'a>(matches: &[&'a Candidate]) -> Option<&'a Candidate> {
    let row = matches.iter().find_map(|d| d.runtime_row)?;
    let live = single(matches.iter().copied().filter(|d| d.runtime_row.is_none()))?;
    if live.name_row != row
        || matches.iter().any(|d| {
            d.path != live.path
                || d.owner != live.owner
                || d.owner_range != live.owner_range
                || d.name != live.name
                || d.runtime_row.is_some_and(|r| r != row)
        })
    {
        return None;
    }

    live.with_body(|body, src| {
        // Require a plain method in a top-level class. The ambiguity flag
        // also covers class and receiver writes, independently of overloads.
        let scope = body.parent()?.parent()?;
        let class = scope.parent()?;
        let root = class.parent()?;
        if class.kind() != "class_definition"
            || root.kind() != "module"
            || root.has_error()
            || support::conditional_name(root, src, &[&live.owner])
            || support::conditional_name(scope, src, &[&live.name])
            || support::member_writes(scope, src).contains(live.name.as_str())
        {
            return None;
        }

        // Recheck the imports and the complete suite on this snapshot. A
        // duplicate outside the ranked rows cannot be treated as a stub.
        let imports = overloads::Imports::default();
        let mut seen = 0;
        for item in named(scope) {
            let def = support::unwrap_declaration(item);
            let Some(name) = def.child_by_field_name("name") else {
                continue;
            };
            if support::text(name, src) != live.name {
                continue;
            }
            let d = matches
                .iter()
                .find(|d| d.name_row == name.start_position().row)?;
            if def.kind() != "function_definition"
                || support::range(item) != d.lines
                || support::text(item, src) != d.code
                || overloads::implementation(def, src, &imports) != d.runtime_row
            {
                return None;
            }
            seen += 1;
        }
        (seen == matches.len()).then_some(live)
    })
}
