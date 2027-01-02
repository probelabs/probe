//! Select independent operations by declaration identity. A literal query
//! match is evidence for a definition, never for a call between two results.
use super::*;

pub(super) fn words_of(q: &str) -> Vec<&str> {
    q.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| !s.is_empty())
        .collect()
}

pub(super) fn request<'a>(options: &'a SearchOptions<'_>) -> Option<Vec<&'a str>> {
    options.session?;
    query_words(options)
}

pub(super) fn query_words<'a>(options: &'a SearchOptions<'_>) -> Option<Vec<&'a str>> {
    let [query] = options.queries else {
        return None;
    };
    if options.dry_run
        || options.no_merge
        || options.exact
        || options.reranker != "bm25"
        || query.len() > 2048
    {
        return None;
    }
    let words = words_of(query);
    (3..=80).contains(&words.len()).then_some(words)
}

fn available(d: &Candidate, allowed: &HashSet<PathBuf>) -> bool {
    d.eligible
        && !d.test
        && !d.lexical_owner
        && evidence::linkable(d)
        && d.lines.1 - d.lines.0 < FULL_LINES
        && d.code.len() <= FULL_BYTES
        && allowed.contains(d.path.as_ref())
}

pub(super) fn overlaps(h: &SearchResult, path: &Path, lines: (usize, usize)) -> bool {
    Path::new(&h.file) == path && h.lines.0 <= lines.1 && lines.0 <= h.lines.1
}

enum SupportScope {
    Comparison,
    Calls,
    LocalCalls,
}

// Preserve direct support when promoting a declaration. Otherwise caching
// the declaration can hide its only route to these targets on page two.
fn dependencies(
    out: &mut Vec<SearchResult>,
    roots: std::ops::Range<usize>,
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
    mut tokens: usize,
    scope: SupportScope,
) {
    // A comparison replaces ordinary primary selection. Preserve its
    // verified local support too, including constants and types. When
    // supplementing an existing page only follow calls.
    let comparison = matches!(scope, SupportScope::Comparison);
    for i in roots {
        if tokens == 0 || out.len() >= options.max_results.unwrap_or(usize::MAX) {
            break;
        }
        let a = &out[i];
        let local = support::supporting_context_with_ranking(
            Path::new(&a.file),
            a.lines,
            false,
            None,
            true,
            intent.question,
        );
        let imports = if matches!(scope, SupportScope::LocalCalls) {
            Vec::new()
        } else {
            related::dependencies_with_local(a, None, allowed, false, &intent.terms, &local)
        };
        let local = local
            .into_iter()
            .filter(|h| comparison || h.call_site.is_some());
        for hit in local.chain(imports.into_iter().filter(|h| h.call_site.is_some())) {
            if out.len() >= options.max_results.unwrap_or(usize::MAX) {
                break;
            }
            let path = Path::new(&hit.file);
            if !allowed.contains(path)
                || hit.code.len() > FULL_BYTES
                || hit.lines.1 - hit.lines.0 >= FULL_LINES
                || out.iter().any(|h| overlaps(h, path, hit.lines))
            {
                continue;
            }
            let cost = count_block_tokens(&hit.code);
            if cost <= tokens && fits_page(out, None, &hit.code, options) {
                tokens -= cost;
                out.push(hit);
            }
        }
    }
}

// The class header is a location, not a call site.
pub(super) fn callable_support(
    out: &mut Vec<SearchResult>,
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) {
    let end = out.len();
    dependencies(
        out,
        1..end,
        intent,
        options,
        allowed,
        500,
        SupportScope::Calls,
    );
}

// A grouped comparison ("A and B implement open and close") requests
// the matrix. Interleaved owners and methods must form adjacent pairs.
// Decline the entire shortcut on ambiguity, a partial set or overflow.
pub(super) fn comparison(
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) -> Option<Vec<SearchResult>> {
    if intent.forced || intent.identifier.is_some() {
        return None;
    }
    let words = request(options)?;
    let mut owners = Vec::new();
    let mut methods = Vec::new();
    let names: HashSet<_> = words.iter().copied().filter(|s| s.len() >= 2).collect();
    let mut scopes = HashSet::new();
    let mut operations = HashSet::new();
    for d in docs.iter().filter(|d| !d.test) {
        let owner = qualified::owner(d);
        if names.contains(owner) {
            scopes.insert(owner);
        }
        if names.contains(d.name.as_str()) {
            operations.insert(d.name.as_str());
        }
    }
    if !(2..=6).contains(&scopes.len())
        || !(1..=6).contains(&operations.len())
        || !operations.contains(docs.first()?.name.as_str())
        || !scopes.is_disjoint(&operations)
    {
        return None;
    }
    for (i, &word) in words.iter().enumerate() {
        if scopes.contains(word) {
            owners.push((i, word));
        }
        if operations.contains(word) {
            methods.push((i, word));
        }
    }
    let mut pairs = Vec::new();
    if owners.last()?.0 < methods[0].0 || methods.last()?.0 < owners[0].0 {
        for &(_, owner) in &owners {
            for &(_, method) in &methods {
                if !pairs.contains(&(owner, method)) {
                    pairs.push((owner, method));
                }
            }
        }
    } else if owners.len() == methods.len()
        && owners.iter().zip(&methods).all(|(a, b)| a.0 + 1 == b.0)
    {
        for (a, b) in owners.iter().zip(&methods) {
            pairs.push((a.1, b.1));
        }
    } else {
        return None;
    }
    if pairs.len() > options.max_results.unwrap_or(8).min(8) {
        return None;
    }
    let mut out = Vec::new();
    for (owner, method) in pairs {
        let mut matches = docs
            .iter()
            .filter(|d| !d.test && qualified::owner(d) == owner && d.name == method);
        let d = matches.next()?;
        if matches.next().is_some()
            || !available(d, allowed)
            || !navigation::readable(d, d.lines, false)
            || !fits_page(&out, None, &d.code, options)
            || out.iter().any(|h| overlaps(h, &d.path, d.lines))
        {
            return None;
        }
        out.push(result(
            d,
            if out.is_empty() {
                ContextRole::Primary
            } else {
                ContextRole::Related
            },
            intent,
        ));
    }
    let end = out.len();
    dependencies(
        &mut out,
        0..end,
        intent,
        options,
        allowed,
        700,
        SupportScope::Comparison,
    );
    Some(out)
}

pub(super) fn include(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) {
    let Some(words) = request(options) else {
        return;
    };
    requested_alternative(out, docs, &words, intent, options, allowed);
    let names: HashSet<_> = words.into_iter().filter(|s| s.len() >= 3).collect();
    let named = |d: &Candidate| names.contains(d.name.trim_start_matches('.'));
    let all: HashSet<_> = docs
        .iter()
        .filter(|d| !d.test && named(d))
        .map(|d| &d.name)
        .collect();
    let mut left = 700usize;
    let initial = out.len();
    let limit = (initial + 4).min(options.max_results.unwrap_or(usize::MAX));
    for d in docs.iter().take(48) {
        if out.len() >= limit {
            break;
        }
        let n = d.name.trim_start_matches('.');
        let multiple = d.name_hits >= 1. && d.frequency.iter().filter(|v| **v > 0.).count() >= 2;
        if !named(d) && !multiple
            || !available(d, allowed)
            || explicit::pending(out, d)
            || out.iter().any(|h| overlaps(h, &d.path, d.lines))
        {
            continue;
        }
        let seed = out[..initial]
            .iter()
            .take(6)
            .filter(|h| {
                Path::new(&h.file) == d.path.as_path()
                    && h.context_role != Some(ContextRole::Alternative)
            })
            .filter_map(|h| {
                docs.iter()
                    .take(64)
                    .find(|x| x.path == d.path && h.lines == x.lines)
                    .map(|x| (x, h))
            });
        if seed.clone().next().is_none() {
            continue;
        }
        let owner = names.contains(qualified::owner(d));
        let same = seed.clone().filter(|(a, _)| {
            d.owner == a.owner && (d.owner.is_empty() && d.same_scope(a) || d.same_type(a))
        });
        if !owner && same.clone().next().is_none() {
            continue;
        }
        let explicit = named(d)
            && (owner
                || compound(n)
                || n.starts_with(char::is_uppercase)
                || all.len() >= 2
                || !intent.question && multiple)
            && docs
                .iter()
                .filter(|c| {
                    !c.test
                        && c.name.trim_start_matches('.') == n
                        && (!owner || qualified::owner(c) == qualified::owner(d))
                })
                .count()
                == 1
            && !seed.clone().any(|(a, _)| competition::parameter(a, n));
        let edge = multiple
            && out
                .first()
                .is_some_and(|h| Path::new(&h.file) == d.path.as_path())
            && same.clone().any(|(a, h)| {
                a.direct.iter().any(|&i| {
                    a.calls[i].0 == n
                        && evidence::invocation(a, d, i, a.calls[i].1)
                        && within::visible(h, a)
                            .is_some_and(|rows| rows.contains(&(a.lines.0 + a.calls[i].2)))
                })
            });
        if !explicit && !edge {
            continue;
        }
        let hit = result(d, ContextRole::Related, intent);
        if !explicit && !selector::connected::visible_decision(d, &hit) {
            continue;
        }
        let cost = count_block_tokens(&d.code);
        if cost <= left
            && fits_page(out, None, &d.code, options)
            && navigation::readable(d, d.lines, false)
        {
            left -= cost;
            out.push(hit);
        }
    }
    let end = out.len();
    if !intent.question {
        dependencies(
            out,
            initial..end,
            intent,
            options,
            allowed,
            left,
            if initial == 0 {
                SupportScope::Comparison
            } else {
                SupportScope::Calls
            },
        );
    }
}

// Look for a requested pair of module names. An explicit comparison
// ("one and two") outranks an incidental third stem in the question.
fn modules(a: &Path, b: &Path, words: &[&str]) -> Option<bool> {
    let (a, b) = if a.parent() == b.parent() {
        (a, b)
    } else if a.file_name() == b.file_name() {
        (a.parent()?, b.parent()?)
    } else {
        return None;
    };
    if a.parent() != b.parent() {
        return None;
    }
    let stem = |p: &Path| {
        let s = p.file_stem()?.to_str()?;
        words
            .iter()
            .copied()
            .find(|w| w.len() >= 3 && w.eq_ignore_ascii_case(s))
    };
    let (x, y) = (stem(a)?, stem(b)?);
    if x.eq_ignore_ascii_case(y) {
        return None;
    }
    Some(words.windows(3).any(|w| {
        matches!(w[1], "and" | "or" | "vs" | "versus")
            && ((w[0] == x && w[2] == y) || (w[0] == y && w[2] == x))
    }))
}

// A signature can hide an operation specifically requested in prose.
// Require a literal phrase in its documentation that the primary lacks.
fn described(d: &Candidate, primary: &Candidate, words: &[&str]) -> bool {
    if d.doc_hits < 2
        || d.name == primary.name
        || d.path != primary.path
        || d.owner != primary.owner
        || !d.same_scope(primary)
    {
        return false;
    }
    let title: Vec<_> = d.doc.lines().map(words_of).collect();
    let other: Vec<_> = primary.doc.lines().map(words_of).collect();
    words.windows(2).any(|pair| {
        if pair
            .iter()
            .any(|w| w.len() < 4 || super::super::tokenization::is_stop_word(&w.to_lowercase()))
        {
            return false;
        }
        let same =
            |w: &[&str]| w[0].eq_ignore_ascii_case(pair[0]) && w[1].eq_ignore_ascii_case(pair[1]);
        // Leading comments are collected nearest first. Crossing a line
        // boundary could invent a phrase in reverse source order.
        title.iter().any(|line| line.windows(2).any(same))
            && !other.iter().any(|line| line.windows(2).any(same))
    })
}

fn requested_alternative(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    words: &[&str],
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) {
    let (Some(primary), Some(first)) = (docs.first(), out.first()) else {
        return;
    };
    if !intent.question
        || intent.identifier.is_some()
        || options.lsp
        || primary.lexical_owner
        || primary.ambiguous
        || primary.test
        || first.lines != primary.lines
        || Path::new(&first.file) != primary.path.as_path()
        || !graph::callable(first)
    {
        return;
    }
    let mut proposals = Vec::new();
    for d in docs.iter().skip(1).take(96).filter(|d| !d.test) {
        if !options.exclude_filenames
            && d.name == primary.name
            && d.owner == primary.owner
            && d.path != primary.path
            && d.path.extension() == primary.path.extension()
        {
            if let Some(explicit) = modules(&primary.path, &d.path, words) {
                proposals.push((if explicit { 2 } else { 1 }, d));
            }
        } else if out.iter().any(|h| {
            h.context_role == Some(ContextRole::Alternative)
                && Path::new(&h.file) == d.path.as_path()
                && h.lines.0 == d.lines.0
        }) && described(d, primary, words)
        {
            proposals.push((0, d));
        }
    }
    proposals.sort_by_key(|(e, _)| std::cmp::Reverse(*e));
    let Some(&(score, d)) = proposals.first() else {
        return;
    };
    if proposals.get(1).is_some_and(|(e, _)| *e == score)
        || !available(d, allowed)
        || !navigation::readable(d, d.lines, false)
    {
        return;
    }
    let alt = out.iter().position(|h| {
        h.context_role == Some(ContextRole::Alternative)
            && Path::new(&h.file) == d.path.as_path()
            && h.lines.0 == d.lines.0
    });
    if alt.is_none()
        && (out.len() >= options.max_results.unwrap_or(usize::MAX)
            || !out.iter().any(|h| Path::new(&h.file) == d.path.as_path()))
    {
        return;
    }
    let cost = count_block_tokens(&d.code);
    if cost > 500
        || out
            .iter()
            .enumerate()
            .any(|(j, h)| Some(j) != alt && overlaps(h, &d.path, d.lines))
        || !fits_page(out, alt, &d.code, options)
    {
        return;
    }
    let i = alt.unwrap_or(out.len());
    let hit = result(d, ContextRole::Related, intent);
    if alt.is_some() {
        out[i] = hit;
    } else {
        out.push(hit);
    }
    if score > 0 {
        dependencies(
            out,
            i..i + 1,
            intent,
            options,
            allowed,
            700 - cost,
            if i == 0 {
                SupportScope::Comparison
            } else {
                SupportScope::Calls
            },
        );
    }
}

// Preserve both calls and references such as callback registrations.
// When these anchors cannot fit, leave the original page available.
fn operation_view(
    d: &Candidate,
    names: &[&str],
    intent: &Intent,
    tight: bool,
    decorated: bool,
) -> Option<SearchResult> {
    let mut hit = result(d, ContextRole::Support, intent);
    if tight || d.lines.1 - d.lines.0 >= FULL_LINES || hit.code.len() > FULL_BYTES {
        let mut required: Vec<_> = navigation::occurrences(d, names, true)
            .into_iter()
            .filter(|&(_, i)| names[i] != d.name)
            .map(|(row, _)| row)
            .collect();
        // A wrapper and its arguments can span several lines. Reserve them
        // together so the shared compactor charges the entire declaration.
        if decorated {
            required.extend(d.lines.0..d.lines.0 + d.header_lines);
        }
        // Some grammars represent a call target with a non-identifier node.
        required.extend(
            d.direct
                .iter()
                .chain(&d.imported)
                .map(|&index| &d.calls[index])
                .filter(|(id, _, _)| id != &d.name && names.contains(&id.as_str()))
                .map(|(_, _, offset)| d.lines.0 + offset),
        );
        if let Some(mut slice) = selector::slice_preserving(&hit, intent, tight, &required) {
            let shown = within::visible(&slice, d)?;
            if required.iter().all(|row| shown.contains(row)) {
                slice.context_role = Some(ContextRole::Focused);
                return Some(slice);
            }
        }
        // An optional long sibling with no connecting site should stay
        // extractable when the outline cannot make it smaller.
        if required.is_empty() && d.lines.1 - d.lines.0 >= FULL_LINES {
            return None;
        }
    }
    hit.context_role = Some(ContextRole::Primary);
    Some(hit)
}

// The formatter knows which rows actually fit. Let it subtract those rows
// from outstanding reads instead of suggesting an already delivered body.
pub(super) fn refresh_reads(page: &mut [SearchResult], added: &[SearchResult]) {
    use crate::models::DeferredRead::Candidate;
    let Some(primary) = page.first_mut() else {
        return;
    };
    // A late promotion can fulfill a same-file comparison. Retire its
    // exact read only if the complete source will be displayed.
    if primary
        .deferred_reads
        .iter()
        .any(|r| matches!(r, crate::models::DeferredRead::Named { .. }))
    {
        let mut reads = std::mem::take(&mut primary.deferred_reads).into_vec();
        reads.retain(|read| {
            let crate::models::DeferredRead::Named { range, .. } = read else {
                return true;
            };
            !added.iter().any(|h| {
                h.file == primary.file
                    && h.lines == *range
                    && super::super::search_output::prepared(h)
                    && h.code.lines().count() == range.1 - range.0 + 1
                    && super::super::search_output::prepared_lines(h).all(|(n, _)| n.is_some())
            })
        });
        primary.deferred_reads = reads.into_boxed_slice();
    }
    let mut split_pair = false;
    for read in primary.deferred_reads.iter_mut() {
        if let Candidate {
            target,
            range,
            reason,
            paired,
            ..
        } = read
        {
            if added.iter().any(|h| overlaps(h, Path::new(target), *range)) {
                *reason = "partial body";
                split_pair |= *paired;
            }
        }
    }
    if split_pair {
        for read in primary.deferred_reads.iter_mut() {
            if let Candidate { paired, .. } = read {
                *paired = false;
            }
        }
    }
}

fn operation_names<'a>(options: &'a SearchOptions<'_>) -> Option<Vec<&'a str>> {
    options.session?;
    identifiers(options).filter(|names| names.len() <= options.max_results.unwrap_or(usize::MAX))
}

fn identifiers<'a>(options: &'a SearchOptions<'_>) -> Option<Vec<&'a str>> {
    let [query] = options.queries else {
        return None;
    };
    if options.lsp
        || options.reranker != "bm25"
        || options.exact
        || options.dry_run
        || options.no_merge
        || query.len() > 2048
    {
        return None;
    }
    let names: Vec<_> = query.split_whitespace().collect();
    if !(2..=5).contains(&names.len()) || !names.iter().all(|w| pair::operand(w)) {
        return None;
    }
    Some(names)
}

// A getter and setter can share a type even when the setter takes a
// parameter with the getter's name. Inspect only declared types.
fn signature_type(d: &Candidate, name: &str) -> bool {
    selector::connected::typed(d, name)
        || d.signature.contains(name)
            && d.with_body(|body, src| {
                if selector::connected::shadowed(body, src, name) {
                    return None;
                }
                let params = body.parent()?.child_by_field_name("parameters")?;
                Some(related::commonjs::named(params).any(|p| {
                    p.child_by_field_name("type").is_some_and(|ty| {
                        support::text(ty, src).trim_start_matches(':').trim() == name
                    })
                }))
            }) == Some(true)
}

// A short identifier list may describe a signature, or a set of operations
// qualified by their module or shared type. Keep the ordinary result and
// require the complete request to have one interpretation in the ranked pool.
pub(super) fn declarations(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
    full_pool: bool,
) {
    use related::commonjs::single;
    let Some(names) = identifiers(options) else {
        return;
    };
    if names.len() < 3 || names.iter().collect::<HashSet<_>>().len() != names.len() {
        return;
    }
    let named: Vec<_> = docs
        .iter()
        .filter(|d| !d.test && names.contains(&d.name.as_str()))
        .collect();
    let clues: Vec<_> = names
        .iter()
        .copied()
        .filter(|&n| !named.iter().any(|d| d.name == n))
        .collect();
    let shown = |d: &Candidate| {
        out.iter().any(|h| {
            Path::new(&h.file) == d.path.as_path()
                && h.lines == d.lines
                && h.context_role != Some(ContextRole::Alternative)
        })
    };
    let mut group = Vec::new();
    if let &[clue] = clues.as_slice() {
        let scoped: Vec<_> = named
            .iter()
            .copied()
            .filter(|d| {
                !options.exclude_filenames && d.path.file_stem().is_some_and(|s| s == clue)
                    || signature_type(d, clue)
            })
            .collect();
        // An independently unique declaration can disambiguate a sibling
        // with namesakes elsewhere. Never combine different owners.
        let matches = |n: &str| single(scoped.iter().copied().filter(|d| d.name == n));
        let Some(seed) = names.iter().find_map(|n| matches(n)) else {
            return;
        };
        // A partial shortlist can miss another declaration. In that case
        // only fill in a group local to an already visible source file.
        if !full_pool
            && !out
                .iter()
                .any(|h| Path::new(&h.file) == seed.path.as_path())
        {
            return;
        }
        for &name in names.iter().filter(|&&n| n != clue) {
            let Some(d) = single(scoped.iter().copied().filter(|d| {
                d.name == name
                    && (seed.same_type(d)
                        || seed.owner.is_empty() && d.owner.is_empty() && seed.same_scope(d))
            })) else {
                return;
            };
            group.push(d);
        }
        if !group.iter().any(|d| shown(d))
            && !group.iter().all(|d| selector::connected::typed(d, clue))
        {
            return;
        }
        if !group.iter().all(|d| signature_type(d, clue))
            && group.iter().any(|d| {
                group
                    .iter()
                    .any(|peer| competition::parameter(d, &peer.name))
            })
        {
            return;
        }
    } else if full_pool && clues.len() == names.len() - 1 {
        // Unknown formals (for example destructuring) must not make a
        // competing signature disappear from the uniqueness check.
        let Some(d) =
            single(named.iter().copied().filter(|d| {
                d.name == names[0] && names[1..].iter().all(|n| d.signature.contains(*n))
            }))
        else {
            return;
        };
        if d.with_body(|body, src| {
            let params = arguments::formals(body.parent()?, src, true)?;
            Some(names[1..].iter().all(|n| params.contains(n)))
        }) != Some(true)
        {
            return;
        }
        group.push(d);
    } else {
        return;
    }
    if group.iter().any(|d| !available(d, allowed)) {
        return;
    }
    group.retain(|d| !shown(d));
    if group.is_empty() || group.iter().map(|d| d.code.len()).sum::<usize>() > FULL_BYTES {
        return;
    }
    if let Some(merged) = fit_operations(out, &group, &names, intent, options, &[]) {
        *out = merged;
    }
}

fn requested_operations<'a>(
    docs: &'a [Candidate],
    names: &[&str],
    allowed: &HashSet<PathBuf>,
) -> Option<Vec<&'a Candidate>> {
    let mut requested = Vec::new();
    for &name in names {
        let mut matches = docs.iter().filter(|d| !d.test && d.name == name);
        let d = matches.next()?;
        if matches.next().is_some()
            || !d.eligible
            || d.lexical_owner
            || d.ambiguous
            || !allowed.contains(d.path.as_ref())
            || d.with_body(|_, _| Some(())).is_none()
            || requested.iter().any(|other: &&Candidate| {
                d.path == other.path && d.lines.0 <= other.lines.1 && other.lines.0 <= d.lines.1
            })
        {
            return None;
        }
        requested.push(d);
    }
    // When every word is ordinary prose, require a common declared
    // owner as extra evidence for an operation list.
    if !names.iter().any(|w| pair::distinctive(w))
        && !requested[1..]
            .iter()
            .all(|other| requested[0].same_type(other))
    {
        return None;
    }
    Some(requested)
}

// One declaration can cover too little of the query even when the
// leading declarations together cover every requested identifier.
// Only replace a lexical fallback for a complete, unambiguous group.
pub(super) fn group(
    docs: &[Candidate],
    pool: &[&EarlyRankResult],
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
    roots: &[PathBuf],
) -> Option<Selection> {
    let names = operation_names(options)?;
    if names.len() < 3 || !names.iter().all(|w| pair::distinctive(w)) {
        return None;
    }
    let files = local_ops::operation_files(pool, &names, options.allow_tests)?;
    // If a declaration was outside the lexical shortlist, score the
    // entire bounded pool. Callers still compete with declarations.
    let mut expanded;
    let ranked = if pool.len() > CANDIDATE_FILES
        && names
            .iter()
            .any(|name| !docs.iter().any(|d| d.name == *name))
    {
        expanded = files
            .sources
            .iter()
            .flat_map(|(i, src)| candidates_in_source(pool[*i], src, intent, options.allow_tests))
            .collect::<Vec<_>>();
        rank(&mut expanded, intent, options, roots);
        if trace::enabled() {
            trace::candidates("group_ranked", &expanded);
        }
        &expanded[..]
    } else {
        docs
    };
    let requested = requested_operations(ranked, &names, allowed)?;
    let leading = ranked.get(..names.len())?;
    let mut decorated = Vec::new();
    for (index, d) in leading.iter().enumerate() {
        if !requested.iter().any(|&r| std::ptr::eq(d, r)) {
            return None;
        }
        if let local_ops::Declaration::Decorated = local_ops::independent(d, &names)? {
            decorated.push(index);
        }
    }
    let ordered: Vec<_> = leading.iter().collect();
    let mut out = fit_operations(&[], &ordered, &names, intent, options, &decorated)?;
    // The wrapper is part of the declaration. Never present a partial
    // decorator as a plain function or infer dispatch through the wrapper.
    for &i in &decorated {
        let d = ordered[i];
        let hit = out.get(i)?;
        let shown = within::visible(hit, d)?;
        if Path::new(&hit.file) != d.path.as_path()
            || !(d.lines.0..d.lines.0 + d.header_lines).all(|row| shown.contains(&row))
        {
            return None;
        }
    }
    // Only use spare space for direct local calls in visible bodies.
    // Import expansion and unrelated types can crowd out follow-ups.
    if decorated.is_empty()
        && out
            .iter()
            .all(|h| h.context_role == Some(ContextRole::Primary))
    {
        let end = out.len();
        dependencies(
            &mut out,
            0..end,
            intent,
            options,
            allowed,
            700,
            SupportScope::LocalCalls,
        );
    }
    for (i, hit) in out.iter_mut().enumerate() {
        hit.rank = Some(i + 1);
    }
    if trace::enabled() {
        trace::results("selected", &out);
        trace::results("budget", &out);
    }
    // The definition route bypasses lexical selection. Its limit metadata
    // cannot report omitted call sites. Keep them out of the page receipt.
    let possible_callers = files.call_files.into_iter().any(|(i, sites)| {
        let path = &pool[i].path;
        if !allowed.contains(path) {
            return false;
        }
        // A caller can share a source file with one of the declarations.
        // Require calls to every requested operation outside shown ranges.
        let unseen = sites
            .into_iter()
            .filter(|(line, _)| {
                !out.iter()
                    .any(|h| Path::new(&h.file) == path && (h.lines.0..=h.lines.1).contains(line))
            })
            .fold(0usize, |mask, (_, bit)| mask | bit);
        unseen.count_ones() as usize == names.len()
    });
    Some(if possible_callers {
        Selection::WithCallers(out)
    } else {
        Selection::Ranked(out)
    })
}

// Supplement an exact list of operations only if every missing body fits.
// Keep the normal selection, including its evidence and navigation hints.
// A matching name does not imply runtime dispatch.
pub(super) fn operations(
    page: &[SearchResult],
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) -> Option<Vec<SearchResult>> {
    let names = operation_names(options)?;
    let mut requested = requested_operations(docs, &names, allowed)?;
    // Keep existing call sites, local context and deferred reads when
    // every requested operation is already represented.
    let represented = |d: &Candidate| {
        page.iter()
            .take(options.max_results.unwrap_or(usize::MAX))
            .any(|h| {
                Path::new(&h.file) == d.path.as_path()
                    && h.lines == d.lines
                    && h.context_role != Some(ContextRole::Alternative)
            })
    };
    // Avoid turning a parameter of a shown operation into a request
    // for an identically named method.
    if requested.iter().any(|&d| {
        !represented(d)
            && requested
                .iter()
                .any(|&caller| represented(caller) && competition::parameter(caller, &d.name))
    }) {
        return None;
    }
    // Keep an existing joint read intact when a compacted root cannot
    // itself be read. Supplying just its short sibling can hide the
    // sibling's dependencies on subsequent pages.
    if requested
        .iter()
        .any(|d| represented(d) && !navigation::readable(d, d.lines, false))
        && requested.iter().any(|d| {
            !represented(d)
                && explicit::pending_except(page, &d.path, d.lines, |r| {
                    !matches!(
                        r,
                        crate::models::DeferredRead::Candidate { paired: true, .. }
                    )
                })
        })
    {
        return None;
    }
    requested.retain(|&d| !represented(d));
    fit_operations(page, &requested, &names, intent, options, &[])
}

fn fit_operations(
    page: &[SearchResult],
    requested: &[&Candidate],
    names: &[&str],
    intent: &Intent,
    options: &SearchOptions<'_>,
    decorated: &[usize],
) -> Option<Vec<SearchResult>> {
    // The read limit applies to missing bodies. A compacted declaration
    // on the page already represents its name.
    if requested.is_empty()
        || requested
            .iter()
            .any(|d| !navigation::readable(d, d.lines, false))
    {
        return None;
    }
    for tight in [false, true] {
        let out: Vec<_> = requested
            .iter()
            .enumerate()
            .map(|(i, d)| operation_view(d, names, intent, tight, decorated.contains(&i)))
            .collect::<Option<_>>()?;
        if out.iter().any(|h| h.code.len() > FULL_BYTES) {
            continue;
        }
        let mut merged = page.to_vec();
        for extra in &out {
            let mut existing = merged
                .iter()
                .enumerate()
                .filter(|(_, h)| overlaps(h, Path::new(&extra.file), extra.lines));
            if let Some((i, _)) = existing.next() {
                // A signature may already be backed by a focused excerpt.
                if existing.next().is_some() {
                    return None;
                }
                if merged[i].context_role != Some(ContextRole::Alternative)
                    || merged[i].lines.0 != extra.lines.0
                {
                    return None;
                }
                merged[i] = extra.clone();
            } else {
                merged.push(extra.clone());
            }
        }
        if merged.len() <= options.max_results.unwrap_or(usize::MAX)
            && fits_page(&merged, None, "", options)
        {
            refresh_reads(&mut merged, &out);
            return Some(merged);
        }
    }
    None
}

// Revisit explicitly requested free functions called by the final selection.
// Multiple build variants can provide the same source. Only show a single
// related body on agreement, without attributing the call to a specific file.
pub(super) fn append_called(
    page: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
    names: &[&str],
) {
    if page.len() >= options.max_results.unwrap_or(usize::MAX) || docs.len() > 2048 {
        return;
    }
    for d in docs.iter().take(48) {
        if !names.contains(&d.name.as_str())
            || !pair::distinctive(&d.name)
            || !available(d, allowed)
            || !d.owner.is_empty()
            || d.code.is_empty()
            || page.iter().any(|h| overlaps(h, &d.path, d.lines))
        {
            continue;
        }
        let in_scope = |other: &Candidate| {
            (other.path == d.path && other.same_scope(d))
                || (d.path.extension().is_some_and(|e| e == "go")
                    && selector::connected::local(other, d))
        };
        let called = page.iter().take(10).any(|h| {
            if !matches!(
                h.context_role,
                Some(
                    ContextRole::Primary
                        | ContextRole::Related
                        | ContextRole::Support
                        | ContextRole::Focused
                )
            ) {
                return false;
            }
            let Some(c) = docs.iter().take(80).find(|c| {
                c.lines == h.lines
                    && c.path.as_path() == Path::new(&h.file)
                    && !c.test
                    && !c.lexical_owner
                    && !c.ambiguous
                    && evidence::linkable(c)
                    && in_scope(c)
            }) else {
                return false;
            };
            c.direct.iter().any(|&i| {
                let (name, member, offset) = &c.calls[i];
                !*member
                    && *name == d.name
                    && within::visible(h, c)
                        .is_some_and(|rows| rows.contains(&(c.lines.0 + offset)))
            })
        });
        if !called
            || docs.iter().any(|other| {
                !other.test
                    && other.name == d.name
                    && in_scope(other)
                    && (other.code != d.code
                        || !other.owner.is_empty()
                        || page.iter().any(|h| overlaps(h, &other.path, other.lines)))
            })
            || !d.snapshot().is_some_and(|(src, tree)| {
                !support::uncertain_callable(tree.root_node(), src, &d.name)
            })
            || !d
                .with_body(|b, s| Some(related::unconditional(&d.path, b.parent()?, s)))
                .unwrap_or(false)
            || count_block_tokens(&d.code) > 550
            || !fits_page(page, None, &d.code, options)
        {
            continue;
        }
        let hit = result(d, ContextRole::Related, intent);
        refresh_reads(page, std::slice::from_ref(&hit));
        page.push(hit);
        break;
    }
}

// A method name may also be a type or free function. If the general
// comparison cannot form a product, join only actual receiver-method
// declarations. Require a single shared operation and two unique bodies.
pub(super) fn shared_operation(
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) -> Option<Vec<SearchResult>> {
    if intent.forced
        || intent.identifier.is_some()
        || options.lsp
        || options.max_results.is_some_and(|k| k < 2)
    {
        return None;
    }
    let words = request(options)?;
    if words.iter().copied().any(restrictive) {
        return None;
    }
    // Only compare names grouped together in the request. Mentioning a
    // second type in a later condition is not a request for its methods.
    let owners: HashSet<_> = docs
        .iter()
        .filter(|d| !d.test)
        .map(qualified::owner)
        .filter(|owner| owner.len() >= 2 && words.contains(owner))
        .collect();
    if owners.len() != 2 {
        return None;
    }
    let mut named = words
        .iter()
        .enumerate()
        .filter(|(_, name)| owners.contains(**name));
    let (i, _) = named.next()?;
    let (j, _) = named.next()?;
    if named.next().is_some()
        || !matches!(&words[i + 1..j], [] | ["and" | "versus" | "vs" | "with"])
    {
        return None;
    }
    let methods: Vec<_> = docs
        .iter()
        .filter(|d| {
            !d.test
                && owners.contains(qualified::owner(d))
                && d.name.len() >= 2
                && !owners.contains(d.name.as_str())
                && words.contains(&d.name.as_str())
        })
        .collect();
    let [a, b] = methods.as_slice() else {
        return None;
    };
    if a.name != b.name || qualified::owner(a) == qualified::owner(b) {
        return None;
    }
    // Preserve a requested caller or third operation instead of
    // replacing the entire page with its two receiver declarations.
    if words.len() > 3
        && (j == i + 1
            || docs.iter().any(|d| {
                !d.test
                    && d.name != a.name
                    && !owners.contains(d.name.as_str())
                    && words.contains(&d.name.as_str())
            }))
    {
        return None;
    }
    let mut methods = [*a, *b];
    methods.sort_by_key(|d| words.iter().position(|&s| s == qualified::owner(d)));
    if methods.iter().any(|d| {
        !d.eligible || d.ambiguous || d.lexical_owner || !allowed.contains(d.path.as_ref())
    }) {
        return None;
    }
    fit_operations(&[], &methods, &words, intent, options, &[])
}

// A split identifier can cover every query term while hiding a separately
// requested shorter definition. Compare whole name components, not stems.
pub(super) fn counterpart(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) {
    if options.lsp || out.len() >= options.max_results.unwrap_or(usize::MAX) {
        return;
    }
    let Some(words) = request(options) else {
        return;
    };
    let Some(first) = out.first() else { return };
    let Some(seed) = docs
        .iter()
        .take(64)
        .find(|d| d.lines == first.lines && d.path.as_path() == Path::new(&first.file))
    else {
        return;
    };
    if seed.test || seed.ambiguous || !allowed.contains(seed.path.as_ref()) {
        return;
    }
    let main = seed.name.trim_start_matches('.');
    let parts = downstream::parts(main);
    if !words.contains(&main) || parts.len() < 2 {
        return;
    }
    for d in docs.iter().take(48) {
        let name = d.name.trim_start_matches('.');
        if name.len() < 3
            || d.path != seed.path
            || d.name == seed.name
            || d.test
            || d.ambiguous
            || d.lexical_owner
            || !d.eligible
            || d.code.len() > 16000
            || d.lines.1 - d.lines.0 > 240
            || out.iter().any(|h| overlaps(h, &d.path, d.lines))
        {
            continue;
        }
        let exact = words.contains(&name) && {
            let other = downstream::parts(name);
            !other.is_empty() && parts.len() > other.len() && parts.starts_with(&other)
        };
        if !exact || !navigation::occurrences(seed, &[name], true).is_empty() {
            continue;
        }
        if docs
            .iter()
            .any(|x| x.path == seed.path && !x.test && x.name == d.name && !std::ptr::eq(x, d))
            || competition::parameter(seed, name)
        {
            continue;
        }
        if !(seed.same_type(d) || seed.owner.is_empty() && d.owner.is_empty() && seed.same_scope(d))
        {
            continue;
        }
        let Some((src, tree)) = d.snapshot() else {
            continue;
        };
        let Some(lang) = d
            .path
            .extension()
            .and_then(|e| e.to_str())
            .and_then(get_language_impl)
        else {
            continue;
        };
        if !test_free(tree, src, lang.as_ref(), d.lines) {
            continue;
        }
        let Some((hit, _)) = sections::prepare(d, intent, 900, 5000) else {
            continue;
        };
        if !fits_page(out, None, &hit.code, options) {
            continue;
        }
        refresh_reads(out, std::slice::from_ref(&hit));
        out.push(hit);
        break;
    }
}
