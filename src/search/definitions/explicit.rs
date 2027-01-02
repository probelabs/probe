//! Restore directly requested operations that a stronger partial name can crowd out.
use super::*;
use crate::models::DeferredRead;

fn symbol(d: &Candidate) -> &str {
    d.name.trim_start_matches('.')
}

pub(super) fn pending(out: &[SearchResult], d: &Candidate) -> bool {
    pending_except(out, &d.path, d.lines, |_| false)
}

pub(super) fn pending_except(
    out: &[SearchResult],
    path: &Path,
    lines: (usize, usize),
    ignore: impl Fn(&DeferredRead) -> bool,
) -> bool {
    out.iter().any(|h| {
        h.deferred_reads.iter().any(|r| {
            if ignore(r) {
                return false;
            }
            let (file, range) = match r {
                DeferredRead::Named { range, .. } => (&h.file, range),
                DeferredRead::Call { target, range, .. }
                | DeferredRead::Candidate { target, range, .. } => (target, range),
                DeferredRead::Omitted { .. } => return false,
            };
            Path::new(file) == path && range.0 <= lines.1 && lines.0 <= range.1
        })
    })
}

// Ordinary noun phrases (e.g. "return value") can accidentally match
// an unrelated symbol. Require the question to identify a callable.
fn names_operation(name: &str, query: &[&str]) -> bool {
    if name.starts_with('_') {
        return false;
    }
    let mut parts = Vec::new();
    words(name, |w| parts.push(w.to_owned()));
    parts.len() >= 2
        && query.windows(parts.len() + 1).any(|chunk| {
            matches!(chunk[parts.len()], "function" | "method" | "routine")
                && chunk
                    .iter()
                    .zip(&parts)
                    .all(|(q, n)| q.eq_ignore_ascii_case(n))
        })
}

fn available(out: &[SearchResult], d: &Candidate, allowed: &HashSet<PathBuf>) -> bool {
    d.score > 0.
        && d.linkable
        && d.code.len() <= FULL_BYTES
        && d.lines.0 < d.lines.1
        && unseen(out, d, allowed)
}

fn unseen(out: &[SearchResult], d: &Candidate, allowed: &HashSet<PathBuf>) -> bool {
    d.eligible
        && !d.test
        && !d.lexical_owner
        && !d.ambiguous
        && allowed.contains(d.path.as_ref())
        && !pending(out, d)
        && !out.iter().any(|h| {
            Path::new(&h.file) == d.path.as_path()
                && h.lines.0 <= d.lines.1
                && d.lines.0 <= h.lines.1
        })
}

// For a namesake in a different owner require the visible wrapper to
// return a field call with the same signature. Check a single call site,
// never a union of identifiers from unrelated expressions. This is still
// only evidence for a related snippet, not resolved dynamic dispatch.
fn parameters(body: Node, src: &str) -> Option<Vec<(String, String)>> {
    let params = body.parent()?.child_by_field_name("parameters")?;
    let mut cursor = params.walk();
    let mut names = Vec::new();
    for p in params.named_children(&mut cursor) {
        if p.kind() == "self_parameter" || support::text(p, src) == "self" {
            continue;
        }
        let id = p
            .child_by_field_name("name")
            .or_else(|| p.child_by_field_name("pattern"))
            .unwrap_or(p);
        if id.kind() != "identifier" {
            return None;
        }
        let ty = p
            .child_by_field_name("type")
            .map_or("", |n| support::text(n, src));
        names.push((support::text(id, src).to_owned(), ty.to_owned()));
    }
    (names.len() >= 2).then_some(names)
}

fn forwards(other: &Candidate, hit: &SearchResult, target: &Candidate) -> Option<bool> {
    let visible = within::visible(hit, other)?;
    let params = target.with_body(parameters)?;
    other.with_body(|body, src| {
        if parameters(body, src)? != params {
            return None;
        }
        let mut call = body.named_child(body.named_child_count().checked_sub(1)?)?;
        while matches!(
            call.kind(),
            "return_statement" | "return_expression" | "expression_list" | "statement_list"
        ) {
            if call.named_child_count() != 1 {
                return None;
            }
            call = call.named_child(0)?;
        }
        if !matches!(call.kind(), "call_expression" | "call")
            || !(call.start_position().row + 1..=call.end_position().row + 1)
                .all(|line| visible.contains(&line))
        {
            return None;
        }
        let func = call.child_by_field_name("function")?;
        let path = support::text(func, src);
        let (receiver, called) = path.rsplit_once('.')?;
        let (base, member) = receiver.split_once('.')?;
        if called != symbol(target)
            || ![base, member]
                .iter()
                .all(|s| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_'))
        {
            return None;
        }
        let args = call.child_by_field_name("arguments")?;
        Some(
            args.named_child_count() == params.len()
                && params.iter().enumerate().all(|(i, (name, _))| {
                    args.named_child(i)
                        .is_some_and(|n| n.kind() == "identifier" && support::text(n, src) == name)
                }),
        )
    })
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
    allowed: &HashSet<PathBuf>,
) {
    // Keyword lists often describe several unrelated symbols. Let the
    // existing binding and scope checks handle these requests.
    if !intent.question {
        return;
    }
    let [query] = options.queries else { return };
    let start = out.len();
    // Preserve the existing capacity for navigation on tightly limited pages.
    let limit = options
        .max_results
        .unwrap_or(usize::MAX)
        .saturating_sub(start)
        .saturating_sub(usize::from(options.session.is_some()) * 4)
        .min(2);
    if limit == 0 || start == 0 || options.dry_run || query.len() > 2048 {
        return;
    }
    let parts: Vec<_> = query
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .collect();
    // A clearly named API takes precedence over phrases that also happen
    // to be identifier spellings in the project.
    let mut names = parts.iter().copied().filter(|w| compound(w));
    let named = names.next();
    if names.any(|word| Some(word) != named) {
        return;
    }
    let mut left = 600;
    let mut seed = None;
    for (rank, d) in docs.iter().take(24).enumerate() {
        let name = symbol(d);
        if !compound(name)
            || d.lines.1.saturating_sub(d.lines.0) >= FULL_LINES
            || !available(out, d, allowed)
        {
            continue;
        }
        let literal = named == Some(name);
        if named.is_some() && !literal {
            continue;
        }
        if !literal
            && !(rank < 12
                && names_operation(name, &parts)
                && out[..start].iter().any(|h| {
                    Path::new(&h.file) == d.path.as_path()
                        && matches!(
                            h.context_role,
                            Some(ContextRole::Primary | ContextRole::Focused)
                        )
                }))
        {
            continue;
        }
        let mut others = docs
            .iter()
            .filter(|c| !std::ptr::eq(*c, d) && symbol(c) == name && !c.test);
        if let Some(other) = others.next() {
            if !literal
                || others.next().is_some()
                || d.owner.is_empty()
                || other.owner.is_empty()
                || d.owner == other.owner
                || !out[..start].iter().any(|h| {
                    Path::new(&h.file) == other.path.as_path()
                        && h.lines == other.lines
                        && matches!(
                            h.context_role,
                            Some(
                                ContextRole::Primary | ContextRole::Focused | ContextRole::Support
                            )
                        )
                        && forwards(other, h, d) == Some(true)
                })
            {
                continue;
            }
        }
        let cost = count_block_tokens(&d.code);
        if cost > left || !fits_page(out, None, &d.code, options) {
            continue;
        }
        left -= cost;
        seed = Some(d);
        out.push(result(d, ContextRole::Related, intent));
        if out.len() - start == limit {
            return;
        }
    }

    // A short entry point may only name the real implementation. Follow
    // one unambiguous local operation if there is still room. This step
    // cannot displace a directly requested definition.
    let Some(seed) = seed else {
        return;
    };
    let mut targets = docs.iter().take(16).filter(|d| {
        compound(symbol(d))
            && symbol(d) != symbol(seed)
            && available(out, d, allowed)
            && d.lines.1 - d.lines.0 < 60
            && docs
                .iter()
                .filter(|x| symbol(x) == symbol(d) && !x.test)
                .count()
                == 1
            && (seed
                .links
                .iter()
                .any(|(file, start, _)| file == &d.path && *start == d.lines.0)
                || (d.owner.is_empty()
                    && seed.direct.iter().any(|&i| {
                        let (name, member, _) = &seed.calls[i];
                        !member && name == symbol(d)
                    })
                    && (seed.same_scope(d)
                        || (d.path.extension().is_some_and(|s| s == "go")
                            && selector::connected::local(seed, d)))))
    });
    let Some(d) = targets.next() else {
        return;
    };
    if targets.next().is_some() {
        return;
    }
    let body = result(d, ContextRole::Support, intent);
    let mut hit = match selector::slice_hit(&body, intent, false) {
        Some(sliced) => sliced,
        None if d.lines.1 - d.lines.0 < FULL_LINES => body,
        _ => return,
    };
    if count_block_tokens(&hit.code) <= left && fits_page(out, None, &hit.code, options) {
        hit.context_role = Some(ContextRole::Related);
        out.push(hit);
    }
}

// A later assignment may replace a property with a non-callable or alias.
// Record the last direct write per property once per relevant JS/TS file.
// Even a different receiver is enough to abstain from the extra suggestion.
fn last_writes(d: &Candidate) -> Option<HashMap<String, usize>> {
    let (source, tree) = d.snapshot()?;
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }
    let mut writes = HashMap::new();
    let mut todo = vec![root];
    while let Some(node) = todo.pop() {
        if node.kind().ends_with("assignment_expression") {
            if let Some(key) = node.child_by_field_name("left").and_then(|lhs| {
                lhs.child_by_field_name("property")
                    .or_else(|| lhs.child_by_field_name("index"))
            }) {
                let name = support::text(key, source).trim_matches(['\'', '"']);
                let last = writes.entry(name.to_owned()).or_insert(0);
                *last = (*last).max(node.end_position().row + 1);
            }
        }
        let mut cursor = node.walk();
        todo.extend(node.named_children(&mut cursor));
    }
    Some(writes)
}

// Verify literal spellings in the raw question before stemming conflates
// distinct APIs. Keep the existing primary and only use remaining room.
// A property assignment can match by spelling without proving a call.
pub(super) fn requested(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
    allowed: &HashSet<PathBuf>,
) {
    let [query] = options.queries else { return };
    if options.dry_run
        || out.is_empty()
        || query.len() > 2048
        || query.split_whitespace().count() < 4
    {
        return;
    }
    let names: HashSet<_> = query
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| pair::distinctive(w))
        .collect();
    if names.is_empty() {
        return;
    }
    let mut candidates = HashMap::new();
    for d in docs.iter().filter(|d| !d.test && names.contains(symbol(d))) {
        *candidates.entry(symbol(d)).or_insert(0) += 1;
    }
    let limit = options
        .max_results
        .unwrap_or(usize::MAX)
        .saturating_sub(usize::from(options.session.is_some()) * 4)
        .min(out.len() + 2);
    let mut left = 600;
    let mut writes = HashMap::new();
    for d in docs {
        if out.len() >= limit {
            break;
        }
        if candidates.get(symbol(d)) != Some(&1)
            || !(d.linkable || d.name.starts_with('.'))
            || d.code.len() > 96 * 1024
            || !unseen(out, d, allowed)
        {
            continue;
        }
        // A unique method spelling does not select its owner. Leave an
        // unrelated receiver to the existing optional-read suggestions.
        if !d.owner.is_empty()
            && !query
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|w| w == d.owner)
            && !out.iter().any(|h| {
                Path::new(&h.file) == d.path.as_path()
                    && h.parent_context.iter().flatten().any(|p| {
                        p.node_type == "owner"
                            && p.context_line == d.owner
                            && (p.start_line, p.end_line) == d.owner_range
                    })
            })
        {
            continue;
        }
        if d.name.starts_with('.')
            && d.path.extension().is_some_and(|ext| ext != "go")
            && writes
                .entry(&d.path)
                .or_insert_with(|| last_writes(d))
                .as_ref()
                .is_none_or(|m| m.get(symbol(d)).is_some_and(|&last| last > d.lines.1))
        {
            continue;
        }
        let body = result(d, ContextRole::Support, intent);
        let mut hit = match selector::slice_hit(&body, intent, false) {
            Some(sliced) => sliced,
            None if d.lines.1 - d.lines.0 < FULL_LINES => body,
            _ => continue,
        };
        let cost = count_block_tokens(&hit.code);
        if cost <= left && fits_page(out, None, &hit.code, options) {
            left -= cost;
            hit.context_role = Some(ContextRole::Related);
            out.push(hit);
        }
    }
}
