//! Reduce incidental context after allocation. Lower ranks cannot refill the
//! space or displace a previously selected match. Never slice caller bodies
//! around individual hits here, as that can hide the controlling branch.
use super::{initializer, words, Coordinate, File, Names, Scope};
use std::collections::{BTreeMap, BTreeSet};

// The first ranking has already covered some names in this file. A
// local pass should not reintroduce unrelated methods solely because
// they repeat one of those names.
pub(super) fn retain_connected(
    rows: &mut Vec<Coordinate>,
    file: &File,
    scopes: &[Scope<'_>],
    at: &[Option<usize>],
    known: &BTreeSet<&String>,
    requested: impl Fn(&Scope<'_>) -> bool,
) {
    let mut roots: BTreeSet<_> = rows
        .iter()
        .filter_map(|&(_, n)| {
            let i = at[n]?;
            file.hits
                .get(&n)?
                .iter()
                .any(|k| !known.contains(k))
                .then_some(i)
        })
        .collect();
    for (i, scope) in scopes.iter().enumerate() {
        if scope.function && (requested(scope) || scope.terms.len() > 1) {
            roots.insert(i);
        }
    }

    // Keep one hop in either direction. An identifier passed as a
    // callback is relevant even when the call appears in another method.
    // Never follow a type's implicit edges to all of its members.
    let mut keep = roots.clone();
    for (i, scope) in scopes.iter().enumerate().filter(|(_, s)| s.function) {
        if roots.contains(&i) {
            keep.extend(&scope.links);
        }
        if !scope.links.is_disjoint(&roots) {
            keep.insert(i);
        }
    }
    // A hit may invoke a small intermediate function which in turn
    // reaches the new term. Keep such callers without recursively
    // following references through unrelated siblings.
    rows.retain(|&(_, n)| {
        at[n].is_none_or(|i| {
            let scope = &scopes[i];
            !scope.function
                || scope.partially_visible
                || keep.contains(&i)
                || (!scope.terms.is_empty() && !scope.direct.is_disjoint(&keep))
        })
    });
}

pub(super) fn trim(
    selected: &mut Vec<Coordinate>,
    anchors: &[Coordinate],
    files: &[File],
    keys: &Names,
    scopes: &[Scope<'_>],
    at: &[Vec<Option<usize>>],
    witnesses: &[BTreeSet<&str>],
) {
    // A unique module qualifier can identify the intended caller directly.
    let mut modules = files.iter().enumerate().filter(|(_, f)| f.module.is_some());
    let module = modules
        .next()
        .filter(|_| modules.next().is_none())
        .map(|(i, _)| i);
    if selected.iter().all(|&(fi, _)| Some(fi) == module) {
        return;
    }

    let mut first = BTreeMap::new();
    let mut active = BTreeSet::new();
    let mut protected: BTreeSet<_> = anchors.iter().copied().collect();
    let mut keep = BTreeSet::<usize>::new();
    for &(fi, n) in selected.iter() {
        let Some(i) = at[fi][n] else { continue };
        let s = &scopes[i];
        first
            .entry(i)
            .and_modify(|r: &mut usize| *r = (*r).min(n))
            .or_insert(n);
        if s.function && keys.contains(s.name) {
            active.insert((fi, s.owner));
        }
        if Some(fi) == module || files[fi].hits.contains_key(&n) {
            keep.insert(i);
        }
    }

    // A selected decorator hit identifies its method even if the query
    // doesn't name the method. Decorators may belong to the parent scope.
    let rows: BTreeSet<_> = selected.iter().copied().collect();
    for (fi, file) in files
        .iter()
        .enumerate()
        .filter(|(_, f)| f.name.ends_with(".py"))
    {
        for d in file.declarations.iter().filter(|d| d.scope_start < d.start) {
            for &row in rows.range((fi, d.scope_start)..(fi, d.start)) {
                protected.insert(row);
                if file.hits.contains_key(&row.1) {
                    keep.extend(at[fi][d.start]);
                }
            }
        }
    }
    for &i in first.keys() {
        let s = &scopes[i];
        if (s.is_type && s.name.is_empty())
            || keys.contains(s.name)
            || !s.terms.is_empty()
            || initializer(s)
            || witnesses[i].len() > 1
            || s.requested_owner && (s.size <= 12 || !active.contains(&(s.file, s.owner)))
        {
            keep.insert(i);
        }
    }
    // Completion can recover a named caller later. Keep its direct targets
    // and follow two levels of references through selected operations. This
    // also covers callbacks passed as values. Types link to every member,
    // so following their synthetic edges would retain all unrelated methods.
    let mut next = BTreeSet::new();
    for s in scopes.iter().filter(|s| s.implementation) {
        next.extend(s.direct.iter().copied());
    }
    for _ in 0..2 {
        for &i in first.keys().filter(|i| keep.contains(*i)) {
            if !scopes[i].is_type {
                next.extend(&scopes[i].links);
            }
        }
        keep.append(&mut next);
    }

    let long_type = |i: usize| {
        scopes[i].is_type && scopes[i].size > 16 && !files[scopes[i].file].plain_fields.is_empty()
    };
    let mut fields = BTreeSet::new();
    let check_fields = first.keys().any(|&i| keep.contains(&i) && long_type(i));
    for &(fi, n) in selected.iter() {
        let Some(i) = at[fi][n] else { continue };
        if !keep.contains(&i) {
            continue;
        }
        if let Some(row) = scopes[i].owner_start {
            protected.insert((fi, row));
        }
        if check_fields && scopes[i].function {
            // Selectors and keyed literals identify fields without letting
            // common modifiers or primitive types match every declaration.
            let line = &files[fi].lines[n];
            fields.extend(
                line.split('.')
                    .skip(1)
                    .filter_map(|part| words(part).next()),
            );
            fields.extend(
                line.split_inclusive(':')
                    .filter(|part| part.ends_with(':'))
                    .filter_map(|part| words(part).last()),
            );
        }
    }
    selected.retain(|&(fi, n)| {
        let Some(i) = at[fi][n] else { return true };
        if Some(fi) == module || protected.contains(&(fi, n)) {
            return true;
        }
        if !keep.contains(&i) {
            return false;
        }
        !long_type(i)
            || !files[fi].plain_fields.contains(&n)
            || n - first[&i] <= 2
            || files[fi]
                .hits
                .range(n.saturating_sub(1)..=n + 1)
                .next()
                .is_some()
            || words(&files[fi].lines[n]).any(|t| fields.contains(t))
    });
}
