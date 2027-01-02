//! Query-local declaration graph. A shared identifier suggests a connection.
//! It does not prove a resolved call, particularly across dynamic dispatch.
use super::source::{words, File, Names, Scores};
use super::Coordinate;
use std::collections::{BTreeMap, BTreeSet};

mod context;
mod standalone;

const CHUNK_ROWS: usize = 48;

#[derive(Default)]
struct Scope<'a> {
    shown: bool,
    declaration_shown: bool,
    partially_visible: bool,
    qualified: bool,
    is_type: bool,
    requested_owner: bool,
    top_level: bool,
    property_alias: bool,
    has_declarator: bool,
    function: bool,
    implementation: bool,
    name: &'a str,
    file: usize,
    owner: &'a str,
    owner_start: Option<usize>,
    direct: BTreeSet<usize>,
    links: BTreeSet<usize>,
    terms: BTreeSet<&'a str>,
    size: usize,
    weight: f64,
}

pub struct Chunk {
    pub anchored: bool,
    pub primary: bool,
    pub ambiguous: bool,
    pub file: usize,
    pub lines: Vec<usize>,
    pub(super) score: f64,
}

#[derive(Default)]
struct Access {
    read: bool,
    write: bool,
    read_shown: bool,
    write_shown: bool,
}

fn initializer(s: &Scope<'_>) -> bool {
    matches!(s.name, "initialize" | "__init__" | "constructor")
}

// A method may read state established elsewhere without calling its writer.
// Use these inferred links after direct calls, before incidental references.
// A shared field must belong to the same enclosing declaration in this file.
fn state_support(
    files: &[File],
    containing: &[Vec<Option<usize>>],
    scopes: &[Scope<'_>],
    hops: &[usize],
    shown: &super::visible::Shown,
) -> BTreeMap<usize, usize> {
    let mut initializers = BTreeMap::<_, Vec<usize>>::new();
    for (i, s) in scopes.iter().enumerate() {
        if !s.owner.is_empty() && initializer(s) {
            initializers.entry((s.file, s.owner)).or_default().push(i);
        }
    }
    let mut support = BTreeMap::new();
    for (fi, f) in files.iter().enumerate() {
        let mut usage = BTreeMap::<_, BTreeMap<usize, Access>>::new();
        for (&n, fields) in &f.fields {
            let Some(id) = containing[fi][n] else {
                continue;
            };
            let Some(owner) = scopes[id].owner_start else {
                continue;
            };
            if !f.visible[n] {
                continue;
            }
            let displayed = shown.covers(f, n) && hops[id] <= 1;
            for (name, write) in fields {
                let a = usage
                    .entry((owner, name))
                    .or_default()
                    .entry(id)
                    .or_default();
                if *write {
                    a.write = true;
                    a.write_shown |= displayed;
                } else {
                    a.read = true;
                    a.read_shown |= displayed;
                }
            }
        }
        for ids in usage.values().filter(|v| v.len() <= 8) {
            for (&target, a) in ids {
                let s = &scopes[target];
                if s.size > 24 && !initializer(s) {
                    continue;
                }
                if ids.iter().any(|(&id, b)| {
                    id != target && (a.read && b.write_shown || a.write && b.read_shown)
                }) {
                    *support.entry(target).or_insert(0usize) += 1;
                }
            }
        }
        for (&n, classes) in &f.constructors {
            let Some(id) = containing[fi][n] else {
                continue;
            };
            if hops[id] > 1 || !f.visible[n] {
                continue;
            }
            for name in classes {
                if let Some(&[target]) = initializers.get(&(fi, name.as_str())).map(Vec::as_slice) {
                    if id != target && scopes[target].size <= 32 {
                        // One instance creation is stronger than two matching fields.
                        support
                            .entry(target)
                            .and_modify(|v| *v = (*v).max(3))
                            .or_insert(3);
                    }
                }
            }
        }
    }
    support.retain(|&id, count| *count >= 2 || scopes[id].size <= 5 || initializer(&scopes[id]));
    support
}

fn propagate(scopes: &mut [Scope]) {
    // A definition used by several anchors receives votes from each.
    // Attenuate high-fanout scopes and second-degree connections.
    for (forward, reverse) in [(1.35, 0.55), (0.55, 0.18)] {
        let mut next: Vec<_> = scopes.iter().map(|s| s.weight).collect();
        for (i, s) in scopes.iter().enumerate() {
            for &j in &s.links {
                next[j] += s.weight.min(1.) * forward / (s.links.len() as f64).powf(0.35);
                next[i] += scopes[j].weight.min(1.) * reverse;
            }
        }
        for (s, n) in scopes.iter_mut().zip(next) {
            s.weight = n;
        }
    }
}

#[derive(Default)]
pub(super) struct Ranking {
    pub chunks: Vec<Chunk>,
    pub selected: Vec<Coordinate>,
    pub anchors: Vec<Coordinate>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode<'a> {
    Opening,
    Graph,
    SingleFile,
    Supplement {
        known: &'a BTreeSet<&'a String>,
        previous: &'a BTreeSet<usize>,
    },
}

pub(super) fn order(
    files: &[File],
    keys: &Names,
    idf: &Scores,
    shown: &super::visible::Shown,
    mode: Mode<'_>,
) -> Ranking {
    let opening = mode == Mode::Opening;
    let single = matches!(mode, Mode::SingleFile | Mode::Supplement { .. });
    if !files
        .iter()
        .any(|file| file.hits.keys().any(|&row| file.visible[row]))
    {
        return Ranking::default();
    }
    let mut scopes = Vec::new();
    let mut index: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    let mut containing = vec![];
    for (fi, f) in files.iter().enumerate() {
        let mut at = vec![None; f.lines.len()];
        let mut ancestors: Vec<&super::source::Declaration> = vec![];
        let mut owners = vec![];
        let mut work = 0;
        // A local function can be a sibling of the requested operations
        // in a module factory. Keep its own scope instead of absorbing it
        // into the outer function.
        let anchors: BTreeSet<_> = f
            .declarations
            .iter()
            .filter(|d| opening && keys.contains(&d.name) && shown.covers(f, d.start))
            .map(|d| d.start)
            .collect();
        for d in &f.declarations {
            while ancestors.last().is_some_and(|a| a.end <= d.start) {
                ancestors.pop();
            }
            let rows = d.end - d.start;
            let parent = ancestors.last();
            let named = keys.contains(&d.name);
            // Keep nested support in its enclosing function. Only retained
            // scopes can absorb children, so skipping a large outer scope
            // still permits discovery of the declarations within it.
            if !named
                && (parent.is_some_and(|a| {
                    !a.owner
                        && !(d.function && anchors.range((a.start + 1)..a.end).next().is_some())
                }) || (rows > 301 && !d.owner))
            {
                continue;
            }
            let class = parent
                .filter(|a| a.owner)
                .map(|a| a.name.as_str())
                .unwrap_or(&d.receiver);
            let requested_owner = !class.is_empty() && keys.contains(class);
            let qualified = named && requested_owner && class != d.name;
            let owner_start = parent.filter(|a| a.owner).map(|a| a.start);
            ancestors.push(d);
            work += rows;
            if work > 32 * f.lines.len() {
                break;
            }
            let id = scopes.len();
            if !d.name.is_empty() {
                index.entry(&d.name).or_default().push(id)
            }
            scopes.push(Scope {
                declaration_shown: shown.covers(f, d.start),
                // A displayed assignment can belong to a nested declaration.
                // Test the whole span before mapping rows to their innermost scope.
                partially_visible: matches!(mode, Mode::Supplement { previous, .. }
                    if d.function && previous.range(d.start..d.end).next().is_some()),
                name: &d.name,
                top_level: d.top_level,
                property_alias: d.property_alias,
                function: d.function,
                has_declarator: d.has_declarator,
                implementation: d.implementation,
                qualified,
                is_type: d.owner,
                requested_owner,
                file: fi,
                owner: class,
                owner_start,
                ..Scope::default()
            });
            // Associate a requested method's decorators with the method.
            // Leave unrelated annotations in place until after allocation.
            let start = if qualified { d.scope_start } else { d.start };
            at[start..d.end].fill(Some(id));
            if d.owner && keys.contains(&d.name) {
                owners.push((id, d.start, d.end))
            }
        }
        for (id, a, b) in owners {
            scopes[id]
                .links
                .extend(at[a..b].iter().flatten().copied().filter(|j| *j != id));
        }
        containing.push(at);
    }
    let mut referenced = vec![false; scopes.len()];
    let mut resolved = vec![false; scopes.len()];
    let mut frequency: BTreeMap<&str, usize> = BTreeMap::new();
    for (fi, f) in files.iter().enumerate() {
        // Operator methods lack a word token. Use the exact AST declaration
        // within this receiver, never a spelling match in another class.
        let at = &containing[fi];
        // Python subscriptions are calls even though the syntax never
        // names the method. Resolve reads, writes and deletes separately.
        for &(site, method) in &f.self_index {
            let Some(i) = at[site] else {
                continue;
            };
            let caller = &scopes[i];
            if !f.visible[site]
                || !shown.covers(f, site)
                || !caller.function
                || caller.owner_start.is_none()
                || !keys.contains(caller.name)
            {
                continue;
            }
            let mut targets = index
                .get(method)
                .into_iter()
                .flatten()
                .copied()
                .filter(|&j| scopes[j].file == fi && scopes[j].owner_start == caller.owner_start);
            if let (Some(j), None) = (targets.next(), targets.next()) {
                if i != j && scopes[j].function {
                    scopes[i].direct.insert(j);
                    scopes[i].links.insert(j);
                    referenced[j] = true;
                    resolved[j] = true;
                }
            }
        }
        for (caller, site, target) in f.operators.edges() {
            let (Some(i), Some(j)) = (at[caller], at[target]) else {
                continue;
            };
            if i == j
                || at[site] != Some(i)
                || !f.visible[site]
                || !f.visible[target]
                || !scopes[i].function
                || !scopes[j].function
                || (!scopes[j].name.is_empty() && (opening || !shown.covers(f, site)))
                || scopes[i].owner_start.is_none()
                || scopes[i].owner_start != scopes[j].owner_start
                || (opening && !shown.covers(f, site))
            {
                continue;
            }
            scopes[i].direct.insert(j);
            scopes[i].links.insert(j);
            referenced[j] |= shown.covers(f, site);
            resolved[j] = true;
        }
        for (n, line) in f.lines.iter().enumerate() {
            let Some(id) = containing[fi][n] else {
                continue;
            };
            if !f.visible[n] {
                continue;
            }
            scopes[id].size += 1;
            // A disambiguating type header identifies its methods. It is
            // not evidence that the agent needs unrelated class attributes
            // or the decorators on every other method of the same type.
            let qualifier =
                scopes[id].is_type && !keys.contains(scopes[id].name) && f.paths.qualifier(n);
            let delivered = !qualifier && shown.covers(f, n);
            scopes[id].shown |= delivered;
            for word in words(line) {
                if keys.contains(word) && scopes[id].terms.insert(word) {
                    *frequency.entry(word).or_default() += 1
                }
                let Some(targets) = index.get(word) else {
                    continue;
                };
                if word.len() < 2 || targets.len() > 64 {
                    continue;
                }
                let local = targets.iter().any(|&j| scopes[j].file == fi);
                let mut choices = targets
                    .iter()
                    .copied()
                    .filter(|&j| !local || scopes[j].file == fi)
                    .take(5)
                    .collect::<Vec<_>>();
                // Resolve the receiver before counting alternatives. The
                // lexical and method namespaces can contain the same name.
                if opening && delivered && choices.len() > 1 && choices.len() <= 4 {
                    // A member and a bare call can share a spelling and
                    // row. Never transfer binding evidence between them.
                    if let Some(dispatch) = f
                        .calls
                        .get(&n)
                        .and_then(|calls| calls.get(word))
                        .filter(|dispatch| {
                            let member = matches!(dispatch, super::source::Dispatch::Current);
                            f.verified_calls
                                .get(&(n, member))
                                .is_some_and(|names| names.contains(word))
                        })
                    {
                        let mut allowed = choices.iter().copied().filter(|&j| {
                            let target = &scopes[j];
                            dispatch.permits(scopes[id].owner, target.owner)
                        });
                        if let (Some(j), None) = (allowed.next(), allowed.next()) {
                            let target = &scopes[j];
                            let caller = &scopes[id];
                            if j != id
                                && target.function
                                && !caller.has_declarator
                                && !target.has_declarator
                                && (if target.owner.is_empty() {
                                    target.top_level
                                } else {
                                    target.owner_start == caller.owner_start
                                })
                            {
                                resolved[j] = true;
                                choices = vec![j];
                            }
                        }
                    }
                }
                if choices.len() <= 4 {
                    if choices.len() == 1
                        && choices[0] != id
                        // A C/C++ name is useful for ranking and completing a
                        // visible declaration. It does not resolve callbacks,
                        // out-of-class definitions or namespace lookup.
                        && !scopes[id].has_declarator
                        && !scopes[choices[0]].has_declarator
                        && f.calls
                            .get(&n)
                            .and_then(|calls| calls.get(word))
                            .is_some_and(|dispatch| {
                                !opening
                                    || dispatch.permits(scopes[id].owner, scopes[choices[0]].owner)
                            })
                    {
                        scopes[id].direct.insert(choices[0]);
                    }
                    if delivered && choices.len() == 1 && choices[0] != id {
                        // A displayed reference can identify a small constant,
                        // type or implicit method even without call syntax.
                        referenced[choices[0]] = true;
                    }
                    choices.retain(|&j| j != id);
                    scopes[id].links.extend(choices);
                }
            }
        }
    }
    // When a query names a type and a member of that type, restrict the
    // exact-name bonus for this member to its matching owner(s).
    let mut pairs = BTreeMap::new();
    for s in scopes.iter().filter(|s| s.qualified) {
        *pairs.entry(s.name).or_insert(0_usize) += 1;
    }
    let requested =
        |s: &Scope| keys.contains(s.name) && (!pairs.contains_key(s.name) || s.qualified);
    let alternatives = |s: &Scope| {
        pairs
            .get(s.name)
            .copied()
            .unwrap_or_else(|| index[s.name].len())
    };
    for s in &mut scopes {
        s.weight = s
            .terms
            .iter()
            .map(|k| 1. / (frequency[k] as f64).sqrt())
            .sum();
        if requested(s) {
            s.weight += 6. / (alternatives(s) as f64).sqrt();
        }
    }
    // A unique target of a call from a matching declaration is stronger
    // evidence than a shared identifier. Do not redistribute these votes.
    // Follow one more call through a method of the requested type only
    // when a named declaration calls that method unambiguously.
    let immediate: BTreeSet<_> = scopes
        .iter()
        .filter(|s| requested(s))
        .flat_map(|s| s.direct.iter().copied())
        .collect();
    let mut votes = vec![0.0_f64; scopes.len()];
    for (i, s) in scopes.iter().enumerate() {
        if requested(s) || s.terms.len() >= 2 || (s.requested_owner && immediate.contains(&i)) {
            for &target in &s.direct {
                // A call alone cannot tell us which chunk of a long helper
                // matters. Keep its graph links, but avoid giving the full
                // direct-call bonus to every part of a large body.
                if scopes[target].size <= CHUNK_ROWS {
                    votes[target] += 4.0 / (s.direct.len() as f64).sqrt();
                }
            }
        }
    }
    propagate(&mut scopes);
    for (scope, vote) in scopes.iter_mut().zip(votes) {
        scope.weight += vote;
    }
    // Prefer a bridge independently reached by two query anchors.
    let mut support = vec![false; scopes.len()];
    let mut witnesses = vec![BTreeSet::new(); scopes.len()];
    for (i, scope) in scopes.iter().enumerate() {
        for &target in &scope.links {
            if requested(scope) {
                witnesses[target].insert(scope.name);
                support[target] = true;
            }
            if requested(&scopes[target]) {
                witnesses[i].insert(scopes[target].name);
            }
        }
    }
    // For follow-ups omit incidental matches. Prefer unfinished operations
    // and callees of visible declarations. Follow one further unique call.
    // Lower tiers prefer a declaration whose name the agent searched
    // or a direct callee over one inferred from a reference.
    let mut incoming = vec![0; scopes.len()];
    if !opening && !shown.is_empty() {
        for caller in &scopes {
            for &target in &caller.direct {
                incoming[target] += 1;
            }
        }
    }
    let mut hops = vec![usize::MAX; scopes.len()];
    if !shown.is_empty() {
        for (i, s) in scopes.iter().enumerate() {
            if s.shown && requested(s) {
                hops[i] = 0;
            } else if referenced[i]
                || support[i]
                || witnesses[i].len() > 1
                || (s.shown && s.declaration_shown)
                || (s.size <= 8
                    && s.direct.iter().any(|&target| {
                        // Seeing a popular factory need not bring in every
                        // unrelated initializer that happens to use it.
                        let dest = &scopes[target];
                        dest.shown
                            && dest.declaration_shown
                            && (opening
                                || requested(dest)
                                || s.function
                                || s.is_type
                                || incoming[target] < 3)
                    }))
            {
                hops[i] = hops[i].min(2);
            }
            if !s.shown || (!requested(s) && !s.declaration_shown) {
                continue;
            }
            for &target in &s.direct {
                hops[target] = hops[target].min(1);
                if requested(s) {
                    for &second in &scopes[target].direct {
                        hops[second] = hops[second].min(2);
                    }
                }
            }
        }
    }
    // Data declarations can be necessary to interpret a visible
    // expression. Prefer them without propagating further votes.
    if !opening && !shown.is_empty() {
        for (fi, f) in files.iter().enumerate() {
            let at = &containing[fi];
            for edge in &f.receivers {
                if !f.visible[edge.assignment]
                    || !f.visible[edge.site]
                    || !shown.covers(f, edge.site)
                {
                    continue;
                }
                let Some(ids) = index
                    .get(edge.method.as_str())
                    .filter(|ids| ids.len() <= 32)
                else {
                    continue;
                };
                let mut targets = ids.iter().copied().filter(|&i| {
                    let s = &scopes[i];
                    s.function
                        && s.owner == edge.class
                        && requested(s)
                        && edge.compatible(&f.name, &files[s.file].name)
                });
                if let (Some(i), None) = (targets.next(), targets.next()) {
                    hops[i] = hops[i].min(1);
                }
            }
            for &(site, target) in &f.binding_reads {
                let (Some(i), Some(j)) = (at[site], at[target]) else {
                    continue;
                };
                if i != j
                    && scopes[i].function
                    && requested(&scopes[i])
                    && hops[i] == 0
                    && shown.covers(f, site)
                    && f.visible[site]
                    && f.visible[target]
                    && !scopes[j].function
                    && !scopes[j].is_type
                    && scopes[j].size <= 12
                {
                    hops[j] = hops[j].min(1);
                }
            }
        }
    }
    let fallback = if shown.is_empty() {
        BTreeMap::new()
    } else {
        state_support(files, &containing, &scopes, &hops, shown)
    };
    let mut chunks = vec![];
    for (fi, f) in files.iter().enumerate() {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        let mut anchors = vec![];
        for (&n, names) in &f.hits {
            if !f.visible[n] {
                continue;
            }
            anchors.push(n);
            for name in names {
                *counts.entry(name).or_default() += 1;
            }
        }
        let mut runs: Vec<Vec<usize>> = vec![];
        let at = &containing[fi];
        for (n, &show) in f.visible.iter().enumerate() {
            if !show {
                continue;
            }
            if runs.last().is_none_or(|prev| {
                let last = *prev.last().unwrap();
                at[n] != at[last] || (!opening && n - last > 5) || prev.len() >= CHUNK_ROWS
            }) {
                runs.push(vec![])
            }
            runs.last_mut().unwrap().push(n);
        }
        for lines in runs {
            // A detached optimizer hint does not explain the associated
            // method. Keep substantive attributes and all requested rows.
            if !shown.is_empty()
                && f.name.ends_with(".rs")
                && lines.iter().all(|&n| {
                    !f.hits.contains_key(&n)
                        && matches!(
                            f.lines[n].trim(),
                            "#[inline]" | "#[inline(always)]" | "#[inline(never)]"
                        )
                })
            {
                continue;
            }

            if !shown.is_empty()
                && at[lines[0]]
                    .is_none_or(|id| hops[id] == usize::MAX && !fallback.contains_key(&id))
            {
                continue;
            }
            // On the first page keep only small dependencies with local
            // evidence. A broad match or a shared word alone is insufficient.
            if opening {
                let Some(id) = at[lines[0]] else { continue };
                let s = &scopes[id];
                // Complete an already shown definition even if the name
                // also occurs in a same-name property export. This does
                // not authorize following a call to an unseen definition.
                let exported = || {
                    s.top_level
                        && s.function
                        && s.declaration_shown
                        && requested(s)
                        && index[s.name]
                            .iter()
                            .all(|&j| j == id || scopes[j].property_alias)
                };
                if s.is_type
                    || s.size > if requested(s) { CHUNK_ROWS } else { 32 }
                    || (!resolved[id]
                        && (s.name.is_empty() || index[s.name].len() != 1 && !exported()))
                {
                    continue;
                }
                // A field read alone cannot establish a call to an
                // arbitrary writer (for example a reset operation).
                let implicit = fallback.contains_key(&id)
                    && initializer(s)
                    && (s.declaration_shown || referenced[id]);
                let direct = hops[id] == 1
                    && immediate.contains(&id)
                    && (referenced[id] || s.declaration_shown);
                // A read can explain state that the visible mutation
                // changes. Require two independent shared fields. Do not
                // infer the reverse edge from a read to a writer.
                let state_reader = s.name == "__getitem__"
                    && fallback.get(&id).is_some_and(|count| *count >= 2)
                    && f.self_index.iter().any(|&(n, method)| {
                        method == "__setitem__"
                            && f.visible[n]
                            && shown.covers(f, n)
                            && at[n].is_some_and(|j| {
                                requested(&scopes[j]) && s.owner_start == scopes[j].owner_start
                            })
                    });
                if !(requested(s) && s.declaration_shown || direct || implicit || state_reader) {
                    continue;
                }
            }
            let mut distance = usize::MAX;
            let mut names = BTreeSet::new();
            for &n in &lines {
                if let Some(keys) = f.hits.get(&n) {
                    names.extend(keys.iter().map(String::as_str))
                }
                let i = anchors.partition_point(|&v| v < n);
                for &a in &anchors[i.saturating_sub(1)..(i + 1).min(anchors.len())] {
                    distance = distance.min(a.abs_diff(n));
                }
            }
            let mut score = names
                .iter()
                .map(|k| idf[*k] / (counts[k] as f64).sqrt())
                .sum::<f64>();
            if let Some(id) = at[lines[0]] {
                let s = &scopes[id];
                score += s.weight;
                if !shown.is_empty() {
                    score += match hops[id] {
                        0 => 15.,
                        1 => 7.,
                        _ => 0.,
                    };
                }
                if witnesses[id].len() >= 2 {
                    score += 2.0;
                }
                if support[id] {
                    score += 1.0;
                }
                if requested(s) {
                    score = score.max(4.) + 5.;
                } else if s.weight > 2. && names.is_empty() && s.size > 64 {
                    score *= 0.5
                }
            }
            // A file selected via a comment or test can still define
            // a helper linked from a visible query hit in another file.
            if !anchors.is_empty() {
                score += (f.weight / files[0].weight).sqrt() / (1. + distance as f64 / 10.);
            }
            score /= 1. + lines.len() as f64 / 90.;
            if score >= 0.15 {
                chunks.push(Chunk {
                    anchored: at[lines[0]].is_some_and(|id| {
                        scopes[id].declaration_shown
                            || requested(&scopes[id])
                            || witnesses[id].len() >= 2
                            || (resolved[id] && scopes[id].size <= 24)
                    }),
                    file: fi,
                    ambiguous: at[lines[0]]
                        .is_some_and(|id| requested(&scopes[id]) && alternatives(&scopes[id]) > 1),
                    primary: at[lines[0]].is_some_and(|id| requested(&scopes[id])),
                    lines,
                    score,
                })
            }
        }
    }
    chunks.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| files[a.file].name.cmp(&files[b.file].name))
            .then_with(|| a.lines[0].cmp(&b.lines[0]))
    });
    if !opening && shown.is_empty() {
        if single {
            // A literal path already fixes the module. Do not expand from
            // a matching class to every sibling or from a hit to its file.
            let owners: BTreeSet<_> = scopes
                .iter()
                .filter(|s| s.qualified)
                .map(|s| s.owner)
                .collect();
            // A compact function referenced by a requested C/C++ definition
            // can help explain it even when dispatch cannot be resolved.
            let helpers: BTreeSet<_> = scopes
                .iter()
                .filter(|s| requested(s) && s.function && s.has_declarator)
                .flat_map(|s| s.links.iter().copied())
                .filter(|&j| {
                    scopes[j].function
                        && scopes[j].size <= CHUNK_ROWS
                        && alternatives(&scopes[j]) == 1
                })
                .collect();
            for c in &mut chunks {
                let id = containing[c.file][c.lines[0]];
                // A receiver repeated in every method signature is not
                // sufficient evidence when a specific method was named.
                let receiver = id
                    .map(|i| &scopes[i])
                    .filter(|s| s.function && owners.contains(s.owner))
                    .map(|s| s.owner);
                let hit = c.lines.iter().any(|n| {
                    files[c.file]
                        .hits
                        .get(n)
                        .is_some_and(|names| names.iter().any(|k| Some(k.as_str()) != receiver))
                });
                c.anchored = c.primary
                    || hit
                    || id.is_some_and(|id| {
                        let s = &scopes[id];
                        // Retain data members such as other enum variants.
                        (s.requested_owner && !s.function)
                            || helpers.contains(&id)
                            || immediate.contains(&id)
                            || witnesses[id].len() >= 2
                    });
            }
        } else {
            standalone::focus(&mut chunks, files, keys, &scopes, &containing, requested);
        }
    }
    // Put the highest-ranked hit for each distinct name before additional
    // context for an already represented name. Preserve rank within tiers.
    let mut seen = BTreeSet::new();
    let (mut anchors, rest): (Vec<_>, Vec<_>) = chunks.into_iter().partition(|chunk| {
        let before = seen.len();
        for line in &chunk.lines {
            if let Some(names) = files[chunk.file].hits.get(line) {
                seen.extend(names);
            }
        }
        seen.len() > before
    });
    anchors.extend(rest);
    if !shown.is_empty() {
        anchors.sort_by_key(|c| {
            let Some(id) = containing[c.file][c.lines[0]] else {
                return 0;
            };
            // Preserve compact type headers explicitly referenced by a
            // displayed operation, including its exception hierarchy.
            if hops[id] <= 1 || (referenced[id] && scopes[id].is_type && scopes[id].size <= 4) {
                0
            } else {
                usize::MAX - fallback.get(&id).copied().unwrap_or(0)
            }
        });
    }
    let mut ranking = Ranking {
        chunks: anchors,
        ..Default::default()
    };
    if !opening && shown.is_empty() {
        (ranking.selected, ranking.anchors) = super::select(keys.len(), files, &ranking.chunks);
        // A file or a third name helps distinguish shared context
        // from incidental matches like fields of a long struct.
        if single || keys.len() >= 3 {
            context::trim(
                &mut ranking.selected,
                &ranking.anchors,
                files,
                keys,
                &scopes,
                &containing,
                &witnesses,
            );
        }
    }
    if let Mode::Supplement { known, .. } = mode {
        context::retain_connected(
            &mut ranking.selected,
            &files[0],
            &scopes,
            &containing[0],
            known,
            requested,
        );
    }
    ranking
}

// Broader matches lower confidence in extra context. Bound the additional
// reading independently of the hard limit on the final response.
pub fn allowance(files: &[File], terms: usize) -> usize {
    let rows = files.iter().map(|f| f.lines.len()).sum::<usize>() as f64;
    let hits = files.iter().map(|f| f.hits.len()).sum::<usize>() as f64;
    let spread = ((hits / (8 * terms) as f64).max(1.) * (files.len() as f64 / 3.).max(1.)).sqrt();
    (360. / ((rows / 600.).sqrt() * spread.sqrt()).max(1.))
        .round()
        .max(144.) as usize
}
