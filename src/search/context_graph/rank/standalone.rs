//! Focus the first explicit graph reply. Ordinary search and refinements
//! have their own admission rules based on previously displayed source.
use super::{initializer, Chunk, File, Names, Scope, CHUNK_ROWS};
use std::collections::BTreeSet;

pub(super) fn focus(
    chunks: &mut [Chunk],
    files: &[File],
    keys: &Names,
    scopes: &[Scope<'_>],
    containing: &[Vec<Option<usize>>],
    requested: impl Fn(&Scope<'_>) -> bool,
) {
    let scope = |c: &Chunk| containing[c.file][c.lines[0]];
    let concrete = |s: &Scope<'_>| s.implementation && requested(s);
    let names: BTreeSet<_> = scopes
        .iter()
        .filter(|s| concrete(s))
        .map(|s| s.name)
        .collect();

    // A call or signature next to a requested implementation can be
    // the link the reader needs. Preserve that order. Rescue compact
    // implementations only if all the leading hits missed them.
    let mut unseen = names.clone();
    let has_implementation = chunks.iter().any(|c| {
        c.lines.iter().any(|n| {
            files[c.file].hits.get(n).is_some_and(|hits| {
                hits.iter().any(|name| {
                    unseen.remove(name.as_str())
                        && scope(c).is_some_and(|i| concrete(&scopes[i]) && scopes[i].name == name)
                })
            })
        })
    });
    if !names.is_empty() && !has_implementation {
        chunks.sort_by_key(|c| {
            !scope(c).is_some_and(|i| concrete(&scopes[i]) && scopes[i].size <= CHUNK_ROWS)
        });
    }

    // A literal module can put a caller ahead of unrelated homonyms.
    // Promote the chunks with actual operation hits, not an entire file
    // or large function. Keep alternative public entry points in the race.
    // A parent shared by several matching files does not identify a
    // caller. It may simply be a common receiver or parameter name.
    let mut hints = files.iter().filter_map(|f| f.module.as_deref());
    let qualifier = hints.next().filter(|_| hints.next().is_none());
    let operation = |name: &str| Some(name) != qualifier;
    let hit = |fi: usize, n: usize| {
        files[fi]
            .hits
            .get(&n)
            .is_some_and(|hits| hits.iter().any(|k| operation(k)))
    };
    if qualifier.is_some() {
        chunks.sort_by_cached_key(|c| {
            let entry = c.primary
                && scope(c).is_some_and(|i| {
                    scopes[i].implementation && scopes[i].top_level && scopes[i].owner.is_empty()
                });
            !(entry || (files[c.file].module.is_some() && c.lines.iter().any(|&n| hit(c.file, n))))
        });
    }
    // Keep broad discovery when the query is split across files. When
    // a file accounts for every term, require a second name to justify
    // incidental matches. Single-name definitions and their callers may
    // still be needed to explain a call through a different module.
    let concrete_query = names.len() == keys.len();
    let counts: Vec<_> = files
        .iter()
        .map(|f| {
            if concrete_query || keys.len() < 3 {
                0
            } else {
                f.visible_names()
                    .into_iter()
                    .filter(|k| operation(k))
                    .count()
            }
        })
        .collect();
    if !concrete_query && qualifier.is_none() && !counts.contains(&keys.len()) {
        for c in chunks {
            c.anchored = true;
        }
        return;
    }
    let mut primary = vec![false; files.len()];
    let mut linked = BTreeSet::new();
    let mut owners = BTreeSet::new();
    for (i, s) in scopes.iter().enumerate() {
        if concrete_query && requested(s) {
            // Matching a nested C/C++ declarator establishes the name,
            // not the surrounding file as its scope. Keep the definition,
            // other hits and linked helpers under the normal rules below.
            primary[s.file] |= !s.has_declarator;
            linked.insert(i);
        }
        let witness = if concrete_query {
            !s.terms.is_empty()
        } else {
            (requested(s) && (s.function || s.is_type || s.top_level))
                || (counts[s.file] >= 2 && s.terms.iter().any(|k| operation(k)))
                || s.direct.iter().any(|&j| requested(&scopes[j]))
        };
        if witness {
            linked.insert(i);
            if let Some(start) = s.owner_start {
                owners.insert((s.file, start));
            }
        }
    }
    // Keep helpers through the same two steps used for propagation.
    // Links are hints for inclusion and never prove runtime dispatch.
    for _ in 0..2 {
        let next: BTreeSet<_> = linked
            .iter()
            .flat_map(|&i| scopes[i].links.iter().copied())
            .collect();
        linked.extend(next);
    }
    for c in chunks {
        c.anchored = primary[c.file]
            || c.lines.iter().any(|n| {
                (concrete_query || counts[c.file] >= 2) && hit(c.file, *n)
                    || owners.contains(&(c.file, *n))
            })
            || scope(c).is_some_and(|i| {
                let s = &scopes[i];
                linked.contains(&i)
                    || (initializer(s)
                        && s.owner_start
                            .is_some_and(|start| owners.contains(&(s.file, start))))
            });
    }
}
