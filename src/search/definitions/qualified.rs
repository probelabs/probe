//! An explicit owner and operation can disambiguate a keyword search even
//! when the base class or forwarding wrapper has better documentation.
mod bare;
mod controls;
mod local;
pub(in crate::search) mod operands;
pub(super) use bare::{
    accounted, bare_methods, complete, external_page, named_leaf, preview, supports_overloads,
    word_methods,
};
pub(super) use local::{declarations, external};
mod python;
mod rust;
use super::{
    fits_page, heritage, owner_context, retrieval, term_mask, Candidate, ContextRole, HashSet,
    Intent, Path, PathBuf, SearchOptions, SearchResult,
};

// A generic implementation keeps its full type in the output. Its base
// identifier still matches the type that an agent can name in a query.
pub(super) fn owner(d: &Candidate) -> &str {
    d.owner
        .split_once(['<', '['])
        .map_or(d.owner.as_str(), |(base, _)| base.trim())
}

// Disambiguate an operation declared both on a type and on a consumer
// of that type. An isolated mention of a type is not an input constraint.
fn requested_input<'a>(words: &[&'a str]) -> Option<&'a str> {
    let mut role = None;
    for (i, word) in words.iter().enumerate() {
        match word.to_ascii_lowercase().as_str() {
            "parameter" | "argument" => {
                if role.replace(i).is_some() {
                    return None;
                }
            }
            "no" | "not" | "never" | "except" | "without" | "excluding" | "or" => return None,
            _ => {}
        }
    }
    let i = role?;
    let name = match &words[i + 1..] {
        ["of", "type", ty, ..] | ["type", ty, ..] => *ty,
        ["of" | "type" | "named", ..] => return None,
        _ => *words.get(i.checked_sub(1)?)?,
    };
    // Prefer silence for ordinary prose, e.g. "an optional parameter".
    (name.chars().next()?.is_uppercase() || super::compound(name)).then_some(name)
}

// Only a unique same-name pair can supply the extra ranking evidence.
// Neither the lexical candidate set nor the spelling proves a binding.
pub(super) fn input_match(docs: &[Candidate], query: &str, intent: &Intent) -> Option<usize> {
    if query.len() > 2048 || query.contains(['.', ':', '/', '"', '|', '*', '!', '\'', '’']) {
        return None;
    }
    let words: Vec<_> = query
        .split_whitespace()
        .map(|w| w.trim_matches(['?', ',', '(', ')', '`']))
        .collect();
    let ty = requested_input(&words)?;
    let names: std::collections::HashSet<_> = words.into_iter().filter(|w| !w.is_empty()).collect();
    let mut receivers = docs
        .iter()
        .filter(|d| owner(d) == ty && names.contains(d.name.as_str()));
    let receiver = receivers.next()?;
    if receivers.next().is_some()
        || receiver.name == ty
        || term_mask(&receiver.name, &intent.terms) == 0
    {
        return None;
    }
    // Reject an additional possible consumer even if its type annotation
    // is unsupported. Only the two remaining declarations need AST checks.
    let mentions_type = |text: &str| {
        text.split(|c: char| !c.is_alphanumeric() && c != '_')
            .any(|s| s == ty)
    };
    let alternatives = docs
        .iter()
        .enumerate()
        .filter(|(_, d)| d.name == receiver.name && owner(d) != ty);
    let mut found = None;
    for (i, d) in alternatives {
        if names.contains(owner(d)) {
            return None;
        }
        if mentions_type(&d.signature) {
            if found.is_some() {
                return None;
            }
            found = Some(i);
        }
    }
    let i = found?;
    let target = &docs[i];
    if [receiver, target]
        .iter()
        .any(|d| d.test || d.lexical_owner || !d.eligible || d.ambiguous)
        || !super::selector::connected::takes(target, ty)
    {
        return None;
    }
    // Require the receiver's formal parameters to rule out even a
    // possible second input, including qualified or nested references.
    // Missing syntax and unsupported type forms must not imply uniqueness.
    receiver.with_body(|body, source| {
        let params = body.parent()?.child_by_field_name("parameters")?;
        (!mentions_type(super::support::text(params, source))).then_some(i)
    })
}

// Accept a single qualified operation in a question. A filename or a
// Boolean expression must never become a symbol or lose its filtering role.
pub(in crate::search) struct Member<'a> {
    pub token: &'a str,
    pub scope: &'a str,
    pub name: &'a str,
}

pub(in crate::search) fn member(query: &str) -> Option<Member<'_>> {
    let member = parse(query)?;
    // A lowercase property or data path alone does not establish an owner.
    if member.token.contains('.')
        && !member.token.ends_with("()")
        && !member.token.chars().any(char::is_uppercase)
        && !super::compound(member.name)
    {
        return None;
    }
    Some(member)
}

pub(in crate::search) fn dotted_question<'a>(
    options: &SearchOptions<'a>,
) -> Option<(Intent, &'a str)> {
    let [raw] = options.queries else {
        return None;
    };
    let text = raw.trim();
    if !text.contains('.')
        || !super::lexical::plain_question(text)
        || !super::question_word(&text.split_whitespace().next()?.to_ascii_lowercase())
    {
        return None;
    }
    let m = parse(text)?;
    if !m.token.contains('.') || m.token.ends_with("()") {
        return None;
    }
    // Analyze both words for scoring without changing the original query,
    // inventing a call or resolving the left-hand side as a type.
    let clean = text.replacen(m.token, &format!("{} {}", m.scope, m.name), 1);
    Intent::detect(&SearchOptions {
        queries: std::slice::from_ref(&clean),
        ..*options
    })
    .filter(|i| i.question && i.identifier.is_none())
    .map(|intent| (intent, m.token))
}

// A matching phrase in a comment, string, or unrelated declaration cannot
// replace the original lexical result. Accept a real access in the rendered
// lines or a definition of the member, including its nested functions.
pub(super) fn supported(
    best: &Candidate,
    docs: &[Candidate],
    token: &str,
    visible: Option<&[usize]>,
) -> bool {
    best.with_body(|body, src| {
        let (scope, name) = token.split_once('.')?;
        for node in std::iter::successors(body.parent(), |n| n.parent()) {
            if super::function_name(node).is_some_and(|n| super::support::text(n, src) == name)
                && super::evidence::owner(node, src).0 == scope
            {
                return Some(true);
            }
        }
        // A unique access in one file can still be the wrong platform
        // implementation. Check the other retrieved definitions without
        // broadening the file scan. Even a second mention in a comment
        // conservatively leaves the original lexical search in charge.
        if docs
            .iter()
            .any(|d| d.path != best.path && d.code.contains(token))
        {
            return None;
        }
        let (prefix, rest) = src.split_once(token)?;
        if rest.contains(token) {
            return None;
        }
        let start = prefix.len();
        let end = start + token.len();
        let n = body.named_descendant_for_byte_range(start, end)?;
        Some(
            n.byte_range() == (start..end)
                && matches!(
                    n.kind(),
                    "attribute"
                        | "selector_expression"
                        | "member_expression"
                        | "field_expression"
                        | "field_access"
                        | "member_access_expression"
                )
                && visible.is_none_or(|lines| {
                    (n.start_position().row + 1)
                        .checked_sub(best.lines.0)
                        .is_some_and(|row| lines.contains(&row))
                }),
        )
    })
    .unwrap_or(false)
}

pub(in crate::search) fn parse(query: &str) -> Option<Member<'_>> {
    if query.len() > 2048 || !query.contains(['.', ':']) {
        return None;
    }
    // A passive use-site request can look like a behavior question.
    // A later clause can instead be asking how the result is used.
    let mut previous = "";
    for word in query.split_whitespace() {
        let word = word.trim_end_matches([',', '?', '.']);
        match word.to_ascii_lowercase().as_str() {
            "caller" | "who" | "referenced" | "imported" | "invoked" => return None,
            "used" if !matches!(previous, "it" | "they" | "them") => return None,
            _ => previous = word,
        }
    }
    let mut parts = query
        .split_whitespace()
        .map(|word| word.trim_end_matches([',', '?', '.']))
        .filter(|word| word.contains(['.', ':']));
    let token = parts.next()?;
    let path = token.strip_suffix("()").unwrap_or(token);
    if parts.next().is_some() || super::super::filters::is_filename_like(path) {
        return None;
    }
    let (scope, name) = path.split_once('.').or_else(|| path.split_once("::"))?;
    for part in [scope, name] {
        if !part.starts_with(|c: char| c.is_alphabetic() || c == '_')
            || !part.chars().all(|c| c.is_alphanumeric() || c == '_')
            || super::super::filters::is_filename_like(part)
            || matches!(part.to_ascii_uppercase().as_str(), "AND" | "OR" | "NOT")
        {
            return None;
        }
    }
    Some(Member { token, scope, name })
}

#[derive(Default)]
pub(super) struct Preload {
    pub(super) complete: bool,
    pub(super) files: std::collections::BTreeMap<usize, Vec<Candidate>>,
}

// For a broad qualified lookup, try the files that can contain a direct
// member first. Retain the original positions for ranking and fallback.
pub(super) fn preload(
    pool: &[&super::EarlyRankResult],
    excluded: &HashSet<PathBuf>,
    class_files: &HashSet<PathBuf>,
    intent: &Intent,
    allow_tests: bool,
) -> Option<Preload> {
    use rayon::prelude::*;
    if pool.len() <= super::CANDIDATE_FILES || (excluded.is_empty() && class_files.is_empty()) {
        return None;
    }
    let candidates = pool
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, f)| !excluded.contains(&f.path));
    // Preserve the complete preload whenever it fits. If it overflows,
    // use the narrower class search only for discovering candidates.
    // Never treat the narrower set as the full method inventory.
    let narrow =
        !class_files.is_empty() && candidates.clone().nth(super::CANDIDATE_FILES).is_some();
    let (positions, files): (Vec<_>, Vec<_>) = candidates
        .filter(|(_, f)| {
            !narrow || !super::needs_binding_check(&f.path) || class_files.contains(&f.path)
        })
        .take(super::CANDIDATE_FILES + 1)
        .unzip();
    // A single declaration file can contain the whole overload set.
    if !(1..=super::CANDIDATE_FILES).contains(&files.len()) {
        return None;
    }
    Some(Preload {
        complete: !narrow,
        files: retrieval::member_sources(&files)?
            .into_par_iter()
            .map(|(i, src)| {
                (
                    positions[i],
                    super::candidates_in_source(files[i], &src, intent, allow_tests),
                )
            })
            .collect(),
    })
}

pub(super) fn matches_member(d: &Candidate, member: &Member<'_>) -> bool {
    !d.test && d.name.trim_start_matches('.') == member.name && owner(d) == member.scope
}

// A qualified spelling need not appear verbatim at a declaration. When
// ownership is uncertain, give the reader locally checked declarations
// together or none at all. A single preview still cannot prove dispatch.
pub(super) fn choices(
    docs: &[Candidate],
    pool: &[&super::EarlyRankResult],
    member: &Member<'_>,
    allowed: &HashSet<PathBuf>,
    excluded: &HashSet<PathBuf>,
    intent: &Intent,
    options: &SearchOptions<'_>,
) -> Option<Vec<SearchResult>> {
    let matches_member = |d: &Candidate| matches_member(d, member);
    let mut matches: Vec<_> = docs.iter().filter(|d| matches_member(d)).take(5).collect();
    if !(1..=4).contains(&matches.len())
        || matches
            .iter()
            .any(|d| !d.eligible || d.lexical_owner || !allowed.contains(d.path.as_path()))
    {
        return None;
    }
    // More than one declaration can describe the same operation. Only
    // collapse a set when its syntax identifies a distinct concrete body.
    // This does not remove ambiguity from resolution or caller analysis.
    if matches.iter().any(|d| d.ambiguous) {
        let body = match matches[0].path.extension()?.to_str()? {
            "py" => python::concrete(&matches),
            "rs" => rust::inherent(&matches),
            _ => None,
        }?;
        matches = vec![body];
    }
    if options.max_results.is_some_and(|n| n < matches.len()) {
        return None;
    }
    // The AST shortlist may have skipped an owner. A partial scan,
    // or even an unexamined namesake, cannot justify a set of choices.
    let scanned: HashSet<_> = docs.iter().map(|d| d.path.as_path()).collect();
    // Query expansion can match a word that isn't present in either
    // definition. Only require terms common to the known declaration files.
    let mut known = pool
        .iter()
        .filter(|f| matches.iter().any(|d| f.path == *d.path));
    let mut terms: HashSet<_> = known
        .next()?
        .match_info
        .content_matches
        .keys()
        .copied()
        .collect();
    for file in known {
        terms.retain(|term| file.match_info.content_matches.contains_key(term));
    }
    let unseen: Vec<_> = pool
        .iter()
        .copied()
        .skip(super::CANDIDATE_FILES)
        .filter(|f| {
            // The same full-source exclusions apply when the initial
            // shortlist was too broad to preload.
            !scanned.contains(f.path.as_path())
                && !excluded.contains(&f.path)
                && terms
                    .iter()
                    .all(|t| f.match_info.content_matches.contains_key(t))
        })
        .collect();
    let mut checks = 0;
    for (i, source) in retrieval::member_sources(&unseen)? {
        if source.contains(member.scope) && source.contains(member.name) {
            checks += 1;
            if checks > super::CANDIDATE_FILES
                || super::candidates_in_source(unseen[i], &source, intent, options.allow_tests)
                    .iter()
                    .any(matches_member)
            {
                return None;
            }
        }
    }
    let mut paths = HashSet::new();
    let mut out = Vec::new();
    for d in matches {
        if !paths.insert(&d.path)
            // The owner may differ across files, but each file must pass
            // the same local shadowing and direct membership checks.
            || !heritage::possible_member(d, member)
        {
            return None;
        }
        let mut hit = owner_context::member_hit(d, intent)?;
        if !fits_page(&out, None, &hit.code, options) {
            return None;
        }
        hit.rank = Some(out.len() + 1);
        hit.context_role = Some(if hit.code == d.code {
            ContextRole::Candidate
        } else {
            ContextRole::CandidateOutline
        });
        out.push(hit);
    }
    super::super::search_output::choices_fit(&out, options).then_some(out)
}

// Keep the existing rank, compacted statements and continuation choices.
// Only the confidence communicated to the caller changes.
pub(super) fn mark_candidates(out: &mut [SearchResult]) {
    for hit in out {
        hit.context_role = match hit.context_role {
            Some(ContextRole::Primary) => Some(ContextRole::Candidate),
            Some(ContextRole::Focused) => Some(ContextRole::CandidateOutline),
            role => role,
        };
    }
}

pub(super) fn prefer(
    docs: &mut [Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
) -> Option<usize> {
    let ([query], Some(best)) = (options.queries, docs.first()) else {
        return None;
    };
    if intent.question || intent.forced || intent.identifier.is_some() {
        return None;
    }
    let mut words = query.split_whitespace();
    let (Some(scope), Some(operation)) = (words.next(), words.next()) else {
        return None;
    };
    // Allow a module or directory before an owner and an operation.
    // Only accept a path segment within the file's own module.
    let third = words.next();
    let qualified_path = |d: &Candidate| {
        !options.exclude_filenames
            && (d.path.file_stem().and_then(|s| s.to_str()) == Some(scope)
                || d.path
                    .parent()
                    .and_then(|p| p.file_name())
                    .and_then(|s| s.to_str())
                    == Some(scope))
    };
    // A module-qualified name alone already gets a compact alternative.
    // Displace the primary only for an independently requested body term.
    let nested = third.is_some_and(|name| {
        docs.iter().any(|d| {
            !d.test
                && d.name == name
                && owner(d) == operation
                && qualified_path(d)
                && words.clone().any(|extra| {
                    extra != scope
                        && extra != operation
                        && extra != name
                        && d.code
                            .split(|c: char| !c.is_alphanumeric() && c != '_')
                            .any(|id| id == extra)
                })
        })
    });
    let (type_name, operation) = if nested {
        (operation, third?)
    } else {
        (scope, operation)
    };
    // Preserve an explicitly requested operation already ranked first.
    // A filename can also identify an exact method when its body calls
    // another operation explicitly requested by the agent.
    let same = best.name == operation;
    if type_name == operation || (!same && query.split_whitespace().any(|w| w == best.name)) {
        return None;
    }
    let mut matches = docs.iter().enumerate().filter(|(_, d)| {
        !d.test
            && d.name == operation
            && (owner(d) == type_name && (!nested || qualified_path(d))
                || (!nested
                    && (same
                        || third.is_some_and(|next| {
                            next != scope
                                && next != operation
                                && d.calls.iter().any(|(name, _, _)| name == next)
                        }))
                    && !options.exclude_filenames
                    && d.path.file_stem().and_then(|s| s.to_str()) == Some(scope)))
    });
    let (index, candidate) = matches.next()?;
    if matches.next().is_some() || candidate.ambiguous || candidate.name_hits == 0. {
        return None;
    }
    // A scope shared by two different methods does not disambiguate
    // them. Preserve a better body match for an extra requested term.
    if !same && owner(best) == owner(candidate) && best.path == candidate.path {
        let mut names = query.split_whitespace().skip(if nested { 3 } else { 2 });
        if names.any(|w| {
            best.code.contains(w)
                && !candidate.code.contains(w)
                && !super::companion::delegated(candidate, docs, w)
        }) {
            return None;
        }
    }
    // Count only distinct query terms, including the exact qualifier. It
    // often appears outside the body and is absent from lexical frequency.
    let scope_terms = term_mask(scope, &intent.terms) | term_mask(type_name, &intent.terms);
    let hits = candidate
        .frequency
        .iter()
        .enumerate()
        .filter(|(i, tf)| **tf > 0. || scope_terms & (1 << i) != 0)
        .count();
    if hits < 2 || hits * 2 < intent.terms.len() {
        return None;
    }
    docs[..=index].rotate_right(1);
    Some(index)
}

// Once the scope has disambiguated the operation, broad lexical matches
// can still expand into long callers of other implementations. Preserve
// resolved calls, the displaced primary, and evidence for any other name.
pub(super) fn prune(out: &mut Vec<SearchResult>, docs: &[Candidate], options: &SearchOptions<'_>) {
    let ([query], [primary, previous, rest @ ..]) = (options.queries, docs) else {
        return;
    };
    let names: Vec<_> = query.split_whitespace().collect();
    let extra = if names.get(2) == Some(&primary.name.as_str()) {
        &names[3..]
    } else {
        &names[2..]
    };
    out.retain(|hit| {
        if hit.context_role != Some(ContextRole::Support)
            || hit.call_site.is_some()
            || hit.lines.1.saturating_sub(hit.lines.0) < 12
        {
            return true;
        }
        let Some(doc) = rest
            .iter()
            .find(|d| d.lines == hit.lines && d.path.as_path() == Path::new(&hit.file))
        else {
            return true;
        };
        names.contains(&doc.name.as_str())
            || names.contains(&owner(doc))
            || previous.calls.iter().any(|(name, _, _)| name == &doc.name)
            || doc
                .code
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|word| extra.contains(&word))
    });
}
