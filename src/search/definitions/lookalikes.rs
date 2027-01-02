//! Omit redundant peers of an explicitly requested operation on the first
//! outline. A matching word in a sibling name is not a call edge. Do this
//! after selection so a dropped peer cannot make room for a weaker match.
use super::*;

fn mentions(code: &str, name: &str) -> bool {
    !name.is_empty()
        && code
            .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '$')
            .any(|s| s == name)
}

fn peer_name(primary: &str, other: &str, query: &str) -> bool {
    if primary == other || !bare_compound(other) || mentions(query, other) {
        return false;
    }
    let mut shared = false;
    let mut extra = false;
    let mut parts = Vec::new();
    words(primary, |p| parts.push(p.to_lowercase()));
    words(other, |p| {
        let word = p.to_lowercase();
        if parts.contains(&word) {
            shared |= word.chars().count() >= 3;
        } else {
            extra = true;
        }
    });
    shared && extra
}

fn linked(from: &Candidate, to: &Candidate) -> bool {
    mentions(&from.code, &to.name)
        || from.calls.iter().any(|(name, _, _)| name == &to.name)
        || from
            .links
            .iter()
            .any(|(path, row, _)| *path == to.path && *row == to.lines.0)
}

// A sibling can supply a value without being invoked in the selected
// snippet. Preserve writes to names used in the primary, including fields.
fn may_write_input(peer: &Candidate, inputs: &HashSet<&str>) -> bool {
    peer.with_body(|body, src| {
        let mut cursor = body.walk();
        let mut stack = vec![body];
        while let Some(node) = stack.pop() {
            let shared = |part| {
                roots::words_of(support::text(part, src))
                    .iter()
                    .any(|word| !matches!(*word, "this" | "self") && inputs.contains(word))
            };
            if node.kind().contains("assignment") || node.kind() == "update_expression" {
                if shared(
                    node.child_by_field_name("left")
                        .or_else(|| node.named_child(0))?,
                ) {
                    return Some(true);
                }
            } else if node.kind() == "reference_expression"
                && support::text(node, src).starts_with("&mut ")
                && shared(node)
            {
                return Some(true);
            } else if local_ops::invoked_name(node).is_some() {
                // Preserve a mutation through a shared argument or receiver
                // when a statement discards the call's return value.
                let parent = std::iter::successors(node.parent(), |n| n.parent()).find(|n| {
                    !matches!(
                        n.kind(),
                        "await_expression"
                            | "await"
                            | "try_expression"
                            | "parenthesized_expression"
                    )
                });
                if parent.is_some_and(|n| {
                    matches!(
                        n.kind(),
                        "expression_statement" | "body_statement" | "statement_list"
                    )
                }) {
                    let receiver = node
                        .child_by_field_name("receiver")
                        .or_else(|| node.child_by_field_name("object"))
                        .or_else(|| {
                            let f = node.child_by_field_name("function")?;
                            f.child_by_field_name("object")
                                .or_else(|| f.child_by_field_name("value"))
                                .or_else(|| f.child_by_field_name("operand"))
                        });
                    if receiver.is_some_and(shared)
                        || node.child_by_field_name("arguments").is_some_and(shared)
                    {
                        return Some(true);
                    }
                }
            }
            stack.extend(node.named_children(&mut cursor));
        }
        Some(false)
    })
    .unwrap_or(true)
}

fn candidate<'a>(docs: &'a [Candidate], hit: &SearchResult) -> Option<&'a Candidate> {
    let mut found = docs
        .iter()
        .filter(|d| d.lines == hit.lines && d.path.as_path() == Path::new(&hit.file));
    let d = found.next()?;
    (found.next().is_none() && !d.ambiguous && !d.test).then_some(d)
}

pub(super) fn prune(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    intent: &Intent,
    options: &SearchOptions<'_>,
) {
    let [query] = options.queries else { return };
    if !intent.question
        || intent.forced
        || options.exact
        || options.no_merge
        || !(4..=16).contains(&out.len())
        || usage_subject(query).is_some()
    {
        return;
    }
    let first = &out[0];
    if first.context_role != Some(ContextRole::Primary) || first.owner_resolution.is_some() {
        return;
    }
    let Some(primary) = candidate(docs, first) else {
        return;
    };
    if !bare_compound(&primary.name)
        || !mentions(query, &primary.name)
        || first.code != primary.code
        || primary.code.len() > FULL_BYTES
    {
        return;
    }

    // Restrict removal to complete, callable siblings of the same owner.
    // Keep every attached read, explicitly requested body, possible caller
    // and binding referenced by another result (even as a callback).
    let inputs: HashSet<_> = roots::words_of(&primary.code).into_iter().collect();
    let sources: Vec<_> = out.iter().map(|h| candidate(docs, h)).collect();
    let mut covered = 0;
    let mut discard = Vec::new();
    for (i, hit) in out.iter().enumerate() {
        let mask = coverage::coverage(&hit.code, intent);
        if hit.file == first.file
            && matches!(
                hit.context_role,
                Some(ContextRole::Related | ContextRole::Support)
            )
            && hit.call_site.is_none()
            && hit.owner_resolution.is_none()
            && hit.deferred_reads.is_empty()
            && hit.code.len() <= FULL_BYTES
            && hit
                .code
                .lines()
                .filter(|s| !s.trim().is_empty())
                .take(5)
                .count()
                >= 5
            && graph::callable(hit)
            && mask & !covered == 0
        {
            if let Some(peer) = sources[i] {
                if peer.code == hit.code
                    && peer.owner == primary.owner
                    && peer_name(&primary.name, &peer.name, query)
                    && !linked(peer, primary)
                    && !explicit::pending(out, peer)
                    && !out.iter().enumerate().any(|(j, other)| {
                        i != j
                            && (mentions(&other.code, &peer.name)
                                || sources[j].is_some_and(|d| linked(d, peer)))
                    })
                    && (primary.same_type(peer)
                        || primary.owner.is_empty() && primary.same_scope(peer))
                    && !may_write_input(peer, &inputs)
                {
                    discard.push(i);
                    continue;
                }
            }
        }
        // A partial outline cannot establish that a query term is visible.
        if hit.matched_lines.is_none() && hit.context_role != Some(ContextRole::Alternative) {
            covered |= mask;
        }
    }
    for i in discard.into_iter().rev() {
        out.remove(i);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_compound_and_unrequested_sibling() {
        let q = "How does exportRecord serialize nested values?";
        assert!(mentions(q, "exportRecord"));
        assert!(!mentions(q, "export"));
        assert!(peer_name("exportRecord", "exportTable", q));
        assert!(!peer_name("exportRecord", "exportRecord", q));
        assert!(!peer_name("exportRecord", "parseValue", q));
        assert!(!peer_name(
            "exportRecord",
            "exportTable",
            "Compare exportRecord and exportTable."
        ));
    }

    #[test]
    fn distinguishes_tokens_and_keeps_callbacks() {
        assert!(mentions("records.map(write_row)", "write_row"));
        assert!(!mentions("records.map(rewrite_row)", "write_row"));
        assert!(peer_name(
            "write_row",
            "write_batch",
            "How does write_row handle null?"
        ));
        assert!(!peer_name(
            "write_row",
            "write",
            "How does write_row handle null?"
        ));
    }
}
