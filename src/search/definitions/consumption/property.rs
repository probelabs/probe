//! A closure can install methods by assignment. These functions do not
//! have standalone definition candidates. Only use a direct call to an
//! immutable sibling helper, with its own arguments and consumed result.
use super::*;

pub(super) fn append(out: &mut Vec<SearchResult>, best: &Candidate, options: &SearchOptions<'_>) {
    if !matches!(
        best.path.extension().and_then(|p| p.to_str()),
        Some("js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs")
    ) {
        return;
    }
    let Some(hit) = best.with_body(|body, src| excerpt(best, body, src)) else {
        return;
    };
    if !out
        .iter()
        .any(|r| r.file == hit.file && r.lines.0 <= hit.lines.1 && hit.lines.0 <= r.lines.1)
        && instantiation::cost(out, std::slice::from_ref(&hit), options).is_some_and(|n| n <= 300)
    {
        out.push(hit);
    }
}

fn excerpt(best: &Candidate, body: Node, src: &str) -> Option<SearchResult> {
    let declarator = body.parent()?.parent()?;
    let decl = declarator.parent()?;
    let block = decl.parent()?;
    if declarator.kind() != "variable_declarator"
        || text(declarator.child_by_field_name("name")?, src) != best.name
        || decl.kind() != "lexical_declaration"
        || decl.child(0)?.kind() != "const"
        || block.kind() != "statement_block"
        || block.has_error()
        || block.byte_range().len() > 32_000
    {
        return None;
    }
    // Count even textual occurrences so that destructuring, nested
    // parameters or a second call can never be hidden by a traversal cap.
    let mut uses = text(block, src).match_indices(&best.name);
    let (offset, _) = uses.nth(1)?;
    let offset = block.start_byte() + offset;
    if uses.next().is_some() || offset < decl.end_byte() {
        return None;
    }
    let id = block.named_descendant_for_byte_range(offset, offset + best.name.len())?;
    let call = id.parent()?;
    let binding = call.parent()?;
    let stmt = binding.parent()?;
    let caller = stmt.parent()?.parent()?;
    let (_, outer) = property_initializer(caller)?;
    if id.kind() != "identifier"
        || text(id, src) != best.name
        || call.kind() != "call_expression"
        || call.child_by_field_name("function")? != id
        || binding.kind() != "variable_declarator"
        || binding.child_by_field_name("value")? != call
        || stmt.kind() != "lexical_declaration"
        || caller.child_by_field_name("body")? != stmt.parent()?
        || outer.parent()? != block
        || outer.kind() != "expression_statement"
        || outer.byte_range().len() > 1600
        || !isolated(outer, src)
        || text(caller, src).contains("\\u")
    {
        return None;
    }
    let result = binding.child_by_field_name("name")?;
    let next = stmt.next_named_sibling()?;
    let (lo, hi) = range(outer);
    if hi - lo > 21
        || !matches!(
            result.kind(),
            "identifier" | "array_pattern" | "object_pattern"
        )
        || !related::commonjs::named(result)
            .chain(std::iter::once(result))
            .any(|n| n.kind().ends_with("identifier") && reads_value(next, src, text(n, src)))
        || !navigation::readable(best, (lo, hi), false)
    {
        return None;
    }
    let rows = src
        .lines()
        .enumerate()
        .take(hi)
        .skip(lo - 1)
        .map(|(i, row)| (i + 1, row.to_owned()))
        .collect();
    pair::call_excerpt(&rows, range(id).0, best.path.to_str()?)
}
