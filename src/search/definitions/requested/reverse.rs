//! A named entry can sit above a displayed helper even when neither is
//! the leading match. Only spend a spare slot on a verified invocation.
use super::*;

fn usable(d: &Candidate, allowed: &HashSet<PathBuf>) -> bool {
    d.eligible
        && evidence::linkable(d)
        && !d.test
        && !d.lexical_owner
        && d.name.len() >= 4
        && allowed.contains(d.path.as_ref())
}

fn linked(d: &Candidate, target: &Candidate, allowed: &HashSet<PathBuf>) -> bool {
    if d.path == target.path {
        if d.same_scope(target)
            && d.direct.iter().any(|&site| {
                let (name, member, _) = &d.calls[site];
                *name == target.name && evidence::invocation(d, target, site, *member)
            })
        {
            return true;
        }
    } else if target.owner.is_empty()
        && selector::connected::import_site(d, target, allowed).is_some()
    {
        return true;
    }
    binding::matches(d, target, allowed).is_some()
}

pub(in crate::search::definitions) fn find(
    out: &[SearchResult],
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) -> Option<SearchResult> {
    let names = roots::query_words(options)?;
    if out.is_empty() || intent.forced || out.len() >= options.max_results.unwrap_or(usize::MAX) {
        return None;
    }
    let mut winner = None;
    // Require uniqueness across the entire ranking, even beyond the search window.
    for d in docs.iter().take(12) {
        if !names.contains(&d.name.as_str())
            || !usable(d, allowed)
            || d.lines.1 - d.lines.0 >= FULL_LINES
            || d.code.len() > 2400
            || cooccurrence::overlap(d, out)
            || out.iter().any(|h| {
                h.code.contains(&d.name) && roots::words_of(&h.code).contains(&d.name.as_str())
            })
            || docs
                .iter()
                .filter(|c| !c.test && c.name == d.name)
                .nth(1)
                .is_some()
            || !d
                .with_body(|body, src| Some(related::unconditional(&d.path, body.parent()?, src)))
                .unwrap_or(false)
        {
            continue;
        }
        let found = docs.iter().take(48).any(|t| {
            usable(t, allowed)
                && t.name != d.name
                && d.code.contains(&t.name)
                && out.iter().any(|h| {
                    matches!(
                        h.context_role,
                        Some(ContextRole::Primary | ContextRole::Support | ContextRole::Related)
                    ) && Path::new(&h.file) == t.path.as_path()
                        && h.lines == t.lines
                        && within::visible(h, t)
                            .is_some_and(|rows| rows.contains(&(t.name_row + 1)))
                })
                && linked(d, t, allowed)
        });
        // Compare competing requests before testing fit.
        if found && winner.replace(d).is_some() {
            return None;
        }
    }
    let hit = result(winner?, ContextRole::Related, intent);
    (count_block_tokens(&hit.code) <= 420 && fits_page(out, None, &hit.code, options))
        .then_some(hit)
}
