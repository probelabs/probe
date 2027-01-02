//! Small, optional exact reads for first-page sessions. These are separate
//! from the delivered outline, its recommended action and session coverage.
use super::*;
use std::sync::LazyLock;
use support::{range, text};

// Distinct literal identifiers carry more information than matching several
// pieces of a single name. Never use comments or strings as evidence.
pub(super) fn occurrences(
    d: &Candidate,
    names: &[&str],
    include_nested: bool,
) -> Vec<(usize, usize)> {
    let inspect = |body: Node<'_>, src: &str| {
        let mut pending = vec![body];
        let mut hits = Vec::new();
        let mut cursor = body.walk();
        while let Some(n) = pending.pop() {
            let kind = n.kind();
            if kind.contains("comment")
                || kind.contains("string")
                || !include_nested && n != body && within::nested_function(n)
            {
                continue;
            }
            if kind.ends_with("identifier") {
                if let Some(i) = names.iter().position(|word| *word == text(n, src)) {
                    hits.push((n.start_position().row + 1, i));
                }
            }
            pending.extend(n.named_children(&mut cursor));
        }
        hits.sort_unstable();
        Some(hits)
    };
    // Named JS properties are ranked by the enclosing assignment. Match
    // that exact statement before traversing its anonymous outer scope.
    if d.kind == "function_expression" && d.name.starts_with('.') {
        let Some((src, tree)) = d.snapshot() else {
            return Vec::new();
        };
        let root = tree.root_node();
        let mut cursor = root.walk();
        let mut statements = root
            .named_children(&mut cursor)
            .filter(|n| range(*n) == d.lines && text(*n, src) == d.code && !n.has_error());
        if let Some(stmt) = statements.next() {
            let Some(body) = stmt
                .named_child(0)
                .and_then(|expr| expr.child_by_field_name("right"))
                .and_then(|func| func.child_by_field_name("body"))
            else {
                return Vec::new();
            };
            return inspect(body, src).unwrap_or_default();
        }
        return Vec::new();
    }
    d.with_body(inspect).unwrap_or_default()
}

// For a large definition offer a single local passage around a cluster
// of distinct query names. Never expand the whole body into the outline.
fn passage(d: &Candidate, hits: &[(usize, usize)]) -> Option<(usize, usize)> {
    if d.lines.1 - d.lines.0 < 120 && d.code.len() <= 12000 {
        return Some(d.lines);
    }
    let mut best = None;
    let mut counts = [0usize; 12];
    let mut left = 0;
    for (i, &(hi, k)) in hits.iter().enumerate() {
        counts[k] += 1;
        while hi - hits[left].0 > 96 {
            counts[hits[left].1] -= 1;
            left += 1;
        }
        let distinct = counts.iter().filter(|v| **v > 0).count();
        let lo = hits[left].0;
        if distinct >= 2 {
            let score = (distinct, i - left, std::cmp::Reverse(hi - lo));
            if best.as_ref().is_none_or(|&(prev, _)| score > prev) {
                best = Some((
                    score,
                    (
                        lo.saturating_sub(9).max(d.lines.0),
                        (hi + 14).min(d.lines.1),
                    ),
                ));
            }
        }
    }
    let (_, range) = best?;
    let bytes = d
        .code
        .lines()
        .skip(range.0 - d.lines.0)
        .take(range.1 - range.0 + 1)
        .map(|s| s.len() + 1)
        .sum::<usize>();
    (bytes <= 12000).then_some(range)
}

pub(in crate::search) fn safe_target(target: &Path) -> bool {
    let Some(path) = target.to_str() else {
        return false;
    };
    static UNSAFE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]").unwrap());
    let cwd = std::env::current_dir().ok();
    !(path.contains(['"', '\'', '\n', '\r', '#', '`'])
        || UNSAFE.is_match(path)
        || cwd
            .as_ref()
            .and_then(|base| target.strip_prefix(base).ok())
            .unwrap_or(target)
            .to_str()
            .is_some_and(|s| s.starts_with(['-', '~']) || s.starts_with(char::is_whitespace))
        || cfg!(unix) && path.contains([':', '\\']))
}

// Rank a requested entry and its implementation together when the latter
// contains independent query evidence. A name match alone is insufficient.
fn connected(a: &Candidate, b: &Candidate) -> bool {
    if a.lexical_owner || b.lexical_owner || b.ambiguous {
        return false;
    }
    if a.links
        .iter()
        .any(|(p, start, _)| p == &b.path && *start == b.lines.0)
    {
        return true;
    }
    a.path == b.path
        && a.direct.iter().any(|&i| {
            let (name, member, _) = &a.calls[i];
            name == &b.name
                && a.can_call(b, *member)
                && (!member
                    || !a.owner.is_empty()
                        && (a.owner_range == b.owner_range
                            || a.path.extension().is_some_and(|e| e == "go")))
        })
        && a.same_scope(b)
}

// Exact ranges are navigation choices only. They must not change coverage
// or claim that a same-named method is the runtime target of a call.
pub(super) fn offer_reads(
    out: &mut [SearchResult],
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
    keywords: bool,
) {
    let [query] = options.queries else { return };
    let names: Vec<_> = query.split_whitespace().collect();
    let capacity = options
        .max_results
        .unwrap_or(usize::MAX)
        .saturating_sub(out.len())
        .min(4);
    if options.session.is_none()
        || options.dry_run
        || out.is_empty()
        || capacity == 0
        || options.max_bytes.is_some()
        || options.max_tokens.is_some_and(|n| n < 2000)
    {
        return;
    }
    if keywords {
        keyword_reads(out, docs, options, allowed, &names, capacity);
    }
    chain::suggest(out, docs, options, allowed);
    if !keywords {
        named_read(out, docs, allowed, query);
    }
    // Validate the final, bounded set once, including chain suggestions.
    // Both ends of a paired read must survive, even when only one is unsafe.
    use crate::models::DeferredRead::Candidate as Read;
    let reads = &mut out[0].deferred_reads;
    if !reads.iter().any(|r| matches!(r, Read { .. })) {
        return;
    }
    let valid = |read: &crate::models::DeferredRead| match read {
        Read { target, range, .. } => docs
            .iter()
            .find(|d| {
                d.path.as_path() == Path::new(target)
                    && d.lines.0 <= range.0
                    && range.1 <= d.lines.1
            })
            .is_some_and(|d| readable(d, *range, options.allow_tests)),
        _ => true,
    };
    let pair = reads
        .iter()
        .filter(|r| matches!(r, Read { paired: true, .. }))
        .all(valid);
    let mut kept = std::mem::take(reads).into_vec();
    kept.retain(|r| match r {
        Read { paired: true, .. } => pair,
        _ => valid(r),
    });
    *reads = kept.into_boxed_slice();
}

// Exact extraction reads physical lines, including indentation, CRLF, and
// anything after the closing delimiter. The declaration alone can be tiny.
pub(super) fn readable(d: &Candidate, (lo, hi): (usize, usize), allow_tests: bool) -> bool {
    if lo == 0 || hi < lo || hi - lo >= 120 {
        return false;
    }
    let Some((src, tree)) = d.snapshot() else {
        return false;
    };
    let mut lines = src.split_inclusive('\n').skip(lo - 1);
    let mut bytes = 0;
    for _ in lo..=hi {
        let Some(line) = lines.next() else {
            return false;
        };
        bytes += line.len();
        if bytes > 12000 {
            return false;
        }
    }
    if allow_tests {
        return true;
    }
    let Some(lang) = d
        .path
        .extension()
        .and_then(|s| s.to_str())
        .and_then(get_language_impl)
    else {
        return false;
    };
    test_free(tree, src, lang.as_ref(), (lo, hi))
}

pub(in crate::search) fn test_free(
    tree: &tree_sitter::Tree,
    src: &str,
    lang: &dyn crate::language::language_trait::LanguageImpl,
    (lo, hi): (usize, usize),
) -> bool {
    // A production function can contain a test. Check every overlapping
    // subtree, including siblings sharing the boundary lines of this read.
    let mut stack = vec![tree.root_node()];
    let mut cursor = tree.walk();
    while let Some(node) = stack.pop() {
        if lang.is_test_node(&node, src.as_bytes()) {
            return false;
        }
        stack.extend(node.named_children(&mut cursor).filter(|&child| {
            let (start, end) = range(child);
            start <= hi && lo <= end
        }));
    }
    true
}

// A call through the current receiver can dispatch to a subclass. Only
// exclude a different owner if the target has no possible inheritance
// edge in the syntax we understand. Unknown declarations remain eligible.
fn independent_owner(d: &Candidate) -> bool {
    match d.path.extension().and_then(|x| x.to_str()) {
        Some("rs" | "go") => true,
        Some("py" | "js" | "jsx" | "ts" | "tsx") => {
            d.with_body(|body, _| {
                let class = std::iter::successors(body.parent(), |n| n.parent()).find(|n| {
                    matches!(n.kind(), "class" | "class_declaration" | "class_definition")
                })?;
                let mut cursor = class.walk();
                let derived = class.child_by_field_name("superclasses").is_some()
                    || class
                        .named_children(&mut cursor)
                        .any(|n| n.kind() == "class_heritage");
                Some(!derived && class.parent()?.kind() != "decorated_definition")
            }) == Some(true)
        }
        _ => false,
    }
}

// A local method corroborates a receiver only within its syntax scope.
// Rust can declare methods in separate impls, including a trait impl for
// &T that invokes an inherent method on T. Compare the actual type nodes.
fn owns_method(caller: &Candidate, local: &Candidate) -> bool {
    if local.test || local.lexical_owner || local.ambiguous || caller.path != local.path {
        return false;
    }
    if caller.can_call(local, true) && caller.same_type(local) {
        return true;
    }
    if caller.kind != "function_item" || !caller.same_scope(local) {
        return false;
    }
    caller.with_body(|body, src| {
        let item = body.parent()?.parent()?.parent()?;
        if item.kind() != "impl_item" {
            return None;
        }
        let mut ty = item.child_by_field_name("type")?;
        if ty.kind() == "reference_type" {
            ty = ty.child_by_field_name("type")?;
        }
        Some(text(ty, src) == local.owner)
    }) == Some(true)
        && local.with_body(|body, _| {
            let decl = body.parent()?;
            let item = decl.parent()?.parent()?;
            Some(
                item.kind() == "impl_item"
                    && item.child_by_field_name("trait").is_none()
                    && decl
                        .child_by_field_name("parameters")?
                        .named_child(0)?
                        .kind()
                        == "self_parameter",
            )
        }) == Some(true)
}

// Candidate.direct already accounts for shadowing, rebound receivers and
// callbacks. Count *all* visible identifiers against those sites: a single
// other.f on the very same row as self.f must leave f unconstrained.
fn member_owners<'a>(
    caller: &'a Candidate,
    hit: &SearchResult,
    docs: &'a [Candidate],
) -> Option<HashMap<&'a str, &'a str>> {
    if caller.owner.is_empty() || caller.lexical_owner || caller.direct.is_empty() {
        return None;
    }
    let shown = within::visible(hit, caller)?;
    let mut remaining = HashMap::new();
    for &i in &caller.direct {
        let (name, member, offset) = &caller.calls[i];
        if *member && shown.contains(&(caller.lines.0 + offset)) {
            *remaining.entry(name.as_str()).or_insert(0usize) += 1;
        }
    }
    if remaining.is_empty() {
        return None;
    }
    caller.with_body(|body, src| {
        let mut pending = vec![body.parent()?];
        let mut cursor = body.walk();
        while let Some(n) = pending.pop() {
            if n.kind().ends_with("identifier") && shown.contains(&range(n).0) {
                let name = text(n, src);
                if let Some(count) = remaining.get_mut(name) {
                    if *count == 0 || !shown.contains(&range(n.parent()?).0) {
                        remaining.remove(name);
                    } else {
                        *count -= 1;
                    }
                }
            }
            pending.extend(n.named_children(&mut cursor));
        }
        Some(())
    })?;
    Some(
        docs.iter()
            .take(80)
            .filter(|d| remaining.get(d.name.as_str()) == Some(&0) && owns_method(caller, d))
            .map(|d| (d.name.as_str(), qualified::owner(d)))
            .collect(),
    )
}

fn keyword_reads(
    out: &mut [SearchResult],
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
    names: &[&str],
    capacity: usize,
) {
    if !(3..=12).contains(&names.len())
        || !names
            .iter()
            .any(|w| compound(w) || w.chars().filter(|c| c.is_uppercase()).count() > 1)
    {
        return;
    }
    let mut calls = HashMap::new();
    for hit in out.iter().take(8) {
        if hit.context_role == Some(ContextRole::Alternative) {
            continue;
        }
        if let Some(d) = docs
            .iter()
            .take(80)
            .find(|d| d.lines == hit.lines && d.path.as_path() == Path::new(&hit.file))
        {
            if let Some(names) = selector::connected::visible_calls(d, hit) {
                let owners = member_owners(d, hit, docs).unwrap_or_default();
                for name in names {
                    let owner = owners.get(name).copied();
                    // Do not let an unrelated use mask a valid second caller.
                    calls
                        .entry(name)
                        .and_modify(|prior| {
                            if *prior != owner {
                                *prior = None;
                            }
                        })
                        .or_insert(owner);
                }
            }
        }
    }

    let identifier = |s: &str| {
        !s.is_empty()
            && s.len() <= 80
            && s.chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '$'))
    };
    struct Choice<'a> {
        order: (u8, std::cmp::Reverse<u32>),
        doc: &'a Candidate,
        path: &'a str,
        range: (usize, usize),
        name: &'a str,
        owner: Option<&'a str>,
        reason: &'static str,
        entry: bool,
        complement: bool,
    }
    let mut choices = Vec::new();
    let seen = |name: &str| {
        docs.iter().take(80).any(|prior| {
            prior.name.trim_start_matches('.') == name
                && out.iter().any(|h| {
                    h.context_role != Some(ContextRole::Alternative)
                        && prior.lines == h.lines
                        && Path::new(&h.file) == prior.path.as_path()
                })
        })
    };

    for (rank, d) in docs.iter().take(80).enumerate() {
        let name = d.name.trim_start_matches('.');
        if !d.eligible
            || d.test
            || !allowed.contains(&*d.path)
            || name.len() < 2
            || !identifier(name)
            || d.lines.1 <= d.lines.0
            || d.lines.1 - d.lines.0 >= 400
            || d.code.len() > 32000
        {
            continue;
        }
        let owner = qualified::owner(d);
        let scoped = !d.lexical_owner && identifier(owner);
        let requested = names.contains(&name);
        let requested_owner = scoped && names.contains(&owner);
        let called = calls.contains_key(name);
        let constructed = scoped
            && calls.contains_key(owner)
            && matches!(
                name,
                "__init__" | "__new__" | "constructor" | "initialize" | "new"
            );
        let path_match = !options.exclude_filenames
            && d.path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|file| names.iter().any(|w| w.eq_ignore_ascii_case(file)));
        if rank >= 12 && !(requested || requested_owner || called && compound(name)) {
            continue;
        }
        let hits = occurrences(d, names, true);
        let distinct = hits
            .iter()
            .fold(0u16, |mask, (_, i)| mask | 1 << i)
            .count_ones();
        let other = hits
            .iter()
            .any(|&(_, k)| names[k] != owner && names[k] != name);
        let entry = requested && !seen(name);
        let delegate = other
            && hits.iter().any(|&(_, k)| compound(names[k]))
            && rank < 12
            && docs
                .iter()
                .take(12)
                .any(|a| names.contains(&a.name.as_str()) && !seen(&a.name) && connected(a, d));
        let (priority, reason) = if constructed || called && path_match {
            (0, "matching call name")
        } else if requested_owner && (requested || other && distinct >= 2) {
            (1, "requested type")
        } else if entry
            && rank >= 12
            && !compound(name)
            && called
            && !d.ambiguous
            && !d.lexical_owner
            && calls[name].is_none_or(|known| owner == known)
            && !docs
                .iter()
                .any(|a| !std::ptr::eq(a, d) && !a.test && a.name.trim_start_matches('.') == name)
            && d.with_body(|_, _| Some(())).is_some()
        {
            // A visible use of an explicitly requested name corroborates
            // a lookup even below the lexical shortlist. Never claim
            // a resolved edge or choose between competing declarations.
            (1, "requested")
        } else if requested && (rank < 12 || compound(name)) && (!seen(name) || rank < 12) {
            (if seen(name) { 3 } else { 1 }, "requested")
        } else if distinct >= 2
            && other
            && rank < 12
            && (d.lines.1 - d.lines.0 >= 120 || distinct >= 3)
        {
            (2, "query terms")
        } else if called && !d.ambiguous && (compound(name) || other || rank < 4) {
            (3, "matching call name")
        } else if delegate {
            (4, "query terms")
        } else {
            continue;
        };
        let Some(range) = passage(d, &hits) else {
            continue;
        };
        if d.path == docs[0].path
            && !d.owner.is_empty()
            && d.owner == docs[0].owner
            && !d.same_scope(&docs[0])
        {
            continue;
        }
        let mut partial = false;
        if out.iter().any(|h| {
            if h.context_role == Some(ContextRole::Alternative)
                || Path::new(&h.file) != d.path.as_path()
                || h.lines.1 < d.lines.0
                || d.lines.1 < h.lines.0
            {
                return false;
            }
            if h.lines == d.lines
                && within::visible(h, d).is_some_and(|rows| {
                    (range.0..=range.1).filter(|n| !rows.contains(n)).count() > 4
                })
            {
                partial = true;
                return false;
            }
            true
        }) {
            continue;
        }
        let Some(path) = d.path.to_str() else {
            continue;
        };
        if !safe_target(&d.path) {
            continue;
        }
        choices.push(Choice {
            order: (
                priority + u8::from(partial && !requested),
                std::cmp::Reverse(distinct),
            ),
            doc: d,
            path,
            range,
            name,
            owner: scoped.then_some(owner),
            reason: if partial || range != d.lines {
                "partial body"
            } else {
                reason
            },
            entry: entry && range == d.lines,
            complement: range == d.lines && (delegate || requested && partial),
        });
    }
    choices.sort_by_key(|c| c.order);
    // Prefer complementary source over another overload of the entry.
    // Select the pair atomically. Dropping either half during validation
    // must never pair the remaining range with an unrelated alternative.
    let mut checked = HashMap::new();
    let mut allowed_read = |c: &Choice<'_>| {
        *checked
            .entry(c.path.to_owned())
            .or_insert_with(|| crate::extract::can_suggest(Path::new(c.path)))
    };
    let mut reads = Vec::new();
    if capacity >= 2 {
        for a in choices.iter().filter(|c| c.entry) {
            if let Some(b) = choices.iter().find(|b| {
                b.complement
                    && a.name != b.name
                    && (a.path != b.path || a.range.1 < b.range.0 || b.range.1 < a.range.0)
                    && connected(a.doc, b.doc)
                    && allowed_read(a)
                    && allowed_read(b)
            }) {
                reads.extend([a, b]);
                break;
            }
        }
    }
    let paired = reads.len();
    for c in &choices {
        if reads.len() == capacity {
            break;
        }
        if reads.iter().filter(|r| r.name == c.name).count() >= 2
            || reads
                .iter()
                .any(|r| r.path == c.path && r.range.0 <= c.range.1 && c.range.0 <= r.range.1)
            || !allowed_read(c)
        {
            continue;
        }
        reads.push(c);
    }
    // Preserve a recommended pair. In the remaining choices put
    // requested symbols before generic calls, since an agent may have
    // room for only one or two ranges in its next tool call.
    reads[paired..].sort_by_key(|c| match c.reason {
        "requested" | "requested type" => 0,
        "partial body" if names.contains(&c.name) => 1,
        "partial body" => 2,
        _ => 3,
    });
    // Validate the final spelling-based suggestions after selection. Filling
    // freed slots with weaker name matches can point at unrelated receivers.
    // A paired read has independent evidence from its entry operation.
    let mut index = 0;
    reads.retain(|c| {
        let pair = index < paired;
        index += 1;
        pair || c.reason != "matching call name"
            || names.contains(&c.name)
            || c.owner.is_none_or(|owner| {
                names.contains(&owner)
                    || calls
                        .get(c.name)
                        .copied()
                        .flatten()
                        .is_none_or(|known| known == owner || !independent_owner(c.doc))
            })
    });
    if !reads.is_empty() {
        let mut deferred = std::mem::take(&mut out[0].deferred_reads).into_vec();
        deferred.extend(reads.iter().enumerate().map(|(i, c)| {
            crate::models::DeferredRead::Candidate {
                paired: i < paired,
                target: c.path.to_owned(),
                symbol: c
                    .owner
                    .map_or_else(|| c.name.to_owned(), |owner| format!("{owner}.{}", c.name)),
                range: c.range,
                reason: c.reason,
            }
        }));
        out[0].deferred_reads = deferred.into_boxed_slice();
    }
}

// Keep a qualified request intact. Splitting Owner.method into two
// independent requests can turn an unrelated method into an executable
// "requested" read. Do not guess the receiver of a longer path or alias.
fn read_names(query: &str) -> HashMap<&str, Option<&str>> {
    static WORD: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"[\p{L}\p{N}_$]+").unwrap());
    let mut names = HashMap::new();
    let mut ambiguous = HashSet::new();
    let previous = |end| {
        let before = &query[..end];
        // A period followed by whitespace usually ends a sentence.
        before
            .strip_suffix('.')
            .or_else(|| before.trim_end().strip_suffix("::"))
            .map(str::trim_end)
    };
    for word in WORD.find_iter(query) {
        let name = word.as_str();
        let after = query[word.end()..].trim_start();
        if !(3..=80).contains(&name.len())
            || !(compound(name) || name.starts_with(char::is_uppercase))
            || after.starts_with("::")
            || after.starts_with("->")
            || after.strip_prefix('.').is_some_and(|tail| {
                tail.starts_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '$'))
            })
        {
            continue;
        }
        if query[..word.start()].trim_end().ends_with("->") {
            ambiguous.insert(name);
            continue;
        }
        let owner = if let Some(before) = previous(word.start()) {
            let scope = before
                .rsplit(|c: char| !c.is_alphanumeric() && c != '_' && c != '$')
                .next()
                .unwrap_or_default();
            if scope.is_empty()
                || scope.len() > 80
                || previous(before.len() - scope.len()).is_some()
                || before[..before.len() - scope.len()]
                    .trim_end()
                    .ends_with("->")
            {
                ambiguous.insert(name);
                continue;
            }
            Some(scope)
        } else {
            None
        };
        if names
            .insert(name, owner)
            .is_some_and(|prior| prior != owner)
        {
            ambiguous.insert(name);
        }
    }
    names.retain(|name, _| !ambiguous.contains(name));
    names
}

// A prose example may name a declaration in a file that did not fit on
// page one. Offer a read without promoting its body or claiming a binding.
fn named_read(
    out: &mut [SearchResult],
    docs: &[Candidate],
    allowed: &HashSet<PathBuf>,
    query: &str,
) {
    use crate::models::DeferredRead;
    let Some(primary) = out.first() else {
        return;
    };
    if query.len() > 2048
        || primary
            .deferred_reads
            .iter()
            .any(|r| matches!(r, DeferredRead::Candidate { .. }))
    {
        return;
    }
    let names = read_names(query);
    if names.is_empty() {
        return;
    }
    let matches_request = |d: &Candidate| {
        names.get(d.name.as_str()).is_some_and(|scope| {
            scope.is_none_or(|owner| !d.lexical_owner && qualified::owner(d) == owner)
        })
    };
    let mut seen = HashSet::new();
    let mut ambiguous = HashSet::new();
    for d in docs {
        if matches_request(d) && !seen.insert(&d.name) {
            ambiguous.insert(&d.name);
        }
    }
    for d in docs.iter().take(96) {
        if !matches_request(d)
            || ambiguous.contains(&d.name)
            || !d.eligible
            || d.test
            || d.ambiguous
            || d.lines.1 <= d.lines.0
            || d.lines.1 - d.lines.0 >= 120
            || d.code.len() > 12000
            || !allowed.contains(&*d.path)
            || out.iter().any(|h| Path::new(&h.file) == d.path.as_path())
            || !safe_target(&d.path)
            || !crate::extract::can_suggest(&d.path)
        {
            continue;
        }
        let mut reads = std::mem::take(&mut out[0].deferred_reads).into_vec();
        reads.push(DeferredRead::Candidate {
            paired: false,
            reason: "requested",
            target: d.path.to_string_lossy().into_owned(),
            symbol: names[d.name.as_str()]
                .map_or_else(|| d.name.clone(), |owner| format!("{owner}.{}", d.name)),
            range: d.lines,
        });
        out[0].deferred_reads = reads.into_boxed_slice();
        break;
    }
}

// When a closure or a long argument separates a call from its inputs,
// move the start of the optional read back to a nearby binding. This
// selects a contiguous passage and does not assert which write was live.
fn input_start(call: Node, body: Node, src: &str) -> Option<usize> {
    use super::super::search_output::{binding, identifiers};
    let args = call.child_by_field_name("arguments")?;
    let mut names = HashSet::new();
    for arg in args.named_children(&mut args.walk()) {
        if arg.kind() == "identifier" {
            names.insert(text(arg, src));
        }
    }
    let mut stmt = call;
    while stmt != body {
        let parent = stmt.parent()?;
        if matches!(
            parent.kind(),
            "block" | "statement_block" | "statement_list"
        ) {
            break;
        }
        stmt = parent;
    }
    let mut start = None;
    for _ in 0..24 {
        let Some(prev) = stmt.prev_named_sibling() else {
            break;
        };
        let row = range(prev).0;
        if names.is_empty() || range(call).0.saturating_sub(row) > 48 {
            break;
        }
        if let Some(lhs) = binding(prev) {
            let mut written = HashSet::new();
            identifiers(lhs, src.as_bytes(), &mut written);
            for id in written {
                if names.remove(id) {
                    start = Some(row);
                }
            }
        }
        stmt = prev;
    }
    start
}

// Exact names can be called through dynamic receivers or occur inside a
// macro. Offer a source location without asserting a resolved graph edge.
fn use_range(d: &Candidate, best: &Candidate) -> Option<(usize, usize)> {
    d.with_body(|body, src| {
        let name = best.name.as_str();
        let mut sites = Vec::new();
        let mut free = None;
        let mut begin = usize::MAX;
        let mut stack = vec![body];
        let mut cursor = body.walk();
        while let Some(n) = stack.pop() {
            let kind = n.kind();
            if kind.contains("comment")
                || kind.contains("string")
                || n != body && within::nested_function(n)
            {
                continue;
            }
            if kind.ends_with("identifier") && text(n, src) == name {
                let parent = n.parent()?;
                let mut target = n;
                for field in ["property", "field", "attribute", "name"] {
                    if parent.child_by_field_name(field) == Some(n)
                        && matches!(
                            parent.kind(),
                            "attribute"
                                | "member_expression"
                                | "field_expression"
                                | "selector_expression"
                                | "scoped_identifier"
                        )
                    {
                        target = parent;
                        break;
                    }
                }
                let called = target
                    .parent()
                    .is_some_and(|p| p.child_by_field_name("function") == Some(target));
                let member = !best.owner.is_empty();
                // A macro's grouped arguments are tokens, not a call node.
                // Only accept a member immediately followed by parentheses.
                let macro_call = member
                    && parent.kind() == "token_tree"
                    && n.prev_sibling()
                        .is_some_and(|p| matches!(p.kind(), "." | "::"))
                    && n.next_sibling().is_some_and(|args| {
                        args.kind() == "token_tree" && text(args, src).starts_with('(')
                    });
                let alias = member
                    && target != n
                    && target.parent().is_some_and(|p| {
                        super::super::search_output::binding(p).is_some()
                            && (p.child_by_field_name("right") == Some(target)
                                || p.child_by_field_name("value") == Some(target))
                    });
                let direct = called
                    && if target == n {
                        !member
                            && *free.get_or_insert_with(|| {
                                body.parent().is_some_and(|f| {
                                    support::references(f, src, None).get(&(name, false))
                                        == Some(&true)
                                })
                            })
                    } else {
                        member
                    };
                if direct || alias || macro_call {
                    if direct {
                        if let Some(start) = input_start(target.parent()?, body, src) {
                            begin = begin.min(start);
                        }
                    }
                    sites.push(range(n).0);
                }
            }
            stack.extend(n.named_children(&mut cursor));
        }
        let first = *sites.iter().min()?;
        let last = sites.into_iter().filter(|n| n - first <= 30).max()?;
        Some((
            first.saturating_sub(16).min(begin).max(d.lines.0),
            (last + 14).min(d.lines.1),
        ))
    })
}

pub(super) fn uses(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
    allowed: &HashSet<PathBuf>,
) {
    let ([query], Some(primary), Some(best)) = (options.queries, out.first(), docs.first()) else {
        return;
    };
    let word = query.trim();
    let quoted = word.strip_prefix('"').and_then(|s| s.strip_suffix('"'));
    let capacity = options
        .max_results
        .unwrap_or(usize::MAX)
        .saturating_sub(out.len())
        .min(2);
    if capacity == 0
        || options.no_merge
        || options.session.is_none()
        || options.dry_run
        || options.max_bytes.is_some()
        || options.max_tokens.is_some_and(|n| n < 2000)
        || best.test
        || quoted.unwrap_or(word) != best.name
        || !bare_compound(&best.name)
        || !matches!(
            primary.context_role,
            Some(ContextRole::Primary | ContextRole::Focused)
        )
        || !primary.deferred_reads.is_empty()
        || primary.lines != best.lines
        || Path::new(&primary.file) != best.path.as_path()
        || docs.iter().skip(1).any(|d| d.exact_name && !d.test)
    {
        return;
    }
    let mut reads = Vec::new();
    let mut inline = Vec::new();
    for d in docs.iter().skip(1).take(24) {
        if d.test
            || !d.eligible
            || d.code.len() > 32000
            || !d.code.contains(&best.name)
            || d.name.len() > 100
            || !d.name.chars().all(|c| c.is_alphanumeric() || c == '_')
            || !allowed.contains(&*d.path)
            || !safe_target(&d.path)
            || cooccurrence::overlap(d, out)
        {
            continue;
        }
        let Some(range) = use_range(d, best) else {
            continue;
        };
        if reads.iter().any(|r| {
            matches!(r,
                crate::models::DeferredRead::Candidate { target, range: (lo,hi), .. }
                if Path::new(target) == d.path.as_path() && *lo <= range.1 && *hi >= range.0
            )
        }) {
            continue;
        }
        if !readable(d, range, false) || !crate::extract::can_suggest(&d.path) {
            continue;
        }
        // For a quoted free function, use_range requires a direct,
        // unshadowed call. A method, alias or macro remains a hint.
        // Only consider complete small bodies already eligible for a read.
        if quoted.is_some()
            && best.owner.is_empty()
            && !options.lsp
            && !d.ambiguous
            && d.path.parent() == best.path.parent()
            && range == d.lines
            && d.lines.1 - d.lines.0 < FULL_LINES
            && d.code.len() <= FULL_BYTES
        {
            inline.push((reads.len(), d));
        }
        reads.push(crate::models::DeferredRead::Candidate {
            paired: false,
            reason: "same-name use",
            target: d.path.to_string_lossy().into_owned(),
            symbol: d.name.clone(),
            range,
        });
        if reads.len() == capacity {
            break;
        }
    }
    // The navigation shortlist already bounds this to two candidates.
    // Use source order within a file. Never displace the implementation or
    // charge an extra result to show a hint for the block we just included.
    inline.sort_by(|(_, a), (_, b)| a.path.cmp(&b.path).then(a.lines.cmp(&b.lines)));
    for (index, doc) in inline {
        out.push(result(doc, ContextRole::Support, intent));
        if identifiers::fits(out, options) {
            reads.remove(index);
            break;
        }
        out.pop();
    }
    out[0].deferred_reads = reads.into_boxed_slice();
}

#[cfg(test)]
mod tests {
    use super::read_names;

    #[test]
    fn requests_keep_receivers_and_abstain_on_conflicts() {
        let names = read_names("Compare Train.price_trip() with Bus::calcFee and price_car?");
        assert_eq!(names["price_trip"], Some("Train"));
        assert_eq!(names["calcFee"], Some("Bus"));
        assert_eq!(names["price_car"], None);
        assert!(!names.contains_key("Train"));
        assert_eq!(
            read_names("Fix cache. ParseConfig fails")["ParseConfig"],
            None
        );
        assert!(!read_names("Foo.$bar_baz").contains_key("Foo"));
        for query in [
            "Rail.cost_of and Auto.cost_of",
            "Rail::cost_of and cost_of",
            "pkg.Rail.cost_of",
            "pkg::Rail::cost_of",
            "car->cost_of",
            "car->T.cost_of",
            "value().cost_of",
        ] {
            assert!(!read_names(query).contains_key("cost_of"), "{query}");
        }
    }
}
