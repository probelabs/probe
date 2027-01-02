//! Keep a constrained caller lookup anchored on the whole callee spelling.
use super::{QueryPlan, SearchFilters};
use crate::search::{definitions, elastic_query, filters, query};

/// Only recognize explicit positive conjunctions and known scope fields.
/// Bare hints, disjunctions and more complex syntax retain their existing paths.
pub(super) fn parse(
    text: &str,
) -> Option<(definitions::CallerRequest, SearchFilters, Option<QueryPlan>)> {
    let text = text.trim();
    if text.len() > 512 || !text.starts_with("caller:") {
        return None;
    }
    let mut words = text.split_whitespace();
    let request = definitions::usage_subject(words.next()?)?;
    let mut terms = Vec::new();
    while let Some(word) = words.next() {
        let explicit = word == "AND";
        let term = if explicit { words.next()? } else { word };
        if let Some((field, value)) = term.split_once(':') {
            if !filters::is_filter_field(field)
                || value.is_empty()
                || !value
                    .chars()
                    .all(|c| c.is_alphanumeric() || "_-./*?,".contains(c))
            {
                return None;
            }
        } else if !explicit
            || !term.chars().all(|c| c.is_alphanumeric() || c == '_')
            || matches!(term.to_ascii_lowercase().as_str(), "and" | "or" | "not")
        {
            return None;
        }
        terms.push(term);
    }
    if terms.is_empty() {
        return None;
    }
    // Adjacent filters constrain the inventory even without a written AND.
    // Only the remaining expression is checked against the enclosing caller.
    let ast = elastic_query::parse_query(&terms.join(" AND "), false).ok()?;
    let (filters, content) = SearchFilters::extract_and_simplify(ast);
    let condition = content
        .map(|expr| query::create_query_plan_from_ast(expr, false))
        .transpose()
        .ok()?;
    Some((request, filters, condition))
}
