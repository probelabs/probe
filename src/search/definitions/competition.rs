//! Include one more requested operation when the agent would otherwise
//! have to choose between independent reads. This is not a call edge.
use super::*;
use crate::models::DeferredRead;

// A term naming an input may be asking about the parameter, even if
// the current class also defines a method spelled exactly that way.
pub(super) fn parameter(caller: &Candidate, name: &str) -> bool {
    caller
        .with_body(|body, src| {
            let params = body.parent()?.child_by_field_name("parameters")?;
            Some(
                related::commonjs::named(params)
                    .any(|p| arguments::simple_name(p, src) == Some(name)),
            )
        })
        .unwrap_or(false)
}

fn same_context(out: &[SearchResult], docs: &[Candidate], d: &Candidate) -> bool {
    out.iter().any(|hit| {
        // A related spelling must not bootstrap another spelling match.
        matches!(
            hit.context_role,
            Some(ContextRole::Primary | ContextRole::Focused | ContextRole::Support)
        ) && Path::new(&hit.file) == d.path.as_path()
            && docs
                .iter()
                .find(|a| a.path == d.path && a.lines == hit.lines)
                .is_some_and(|a| {
                    (d.same_type(a) || d.owner.is_empty() && a.owner.is_empty() && d.same_scope(a))
                        && !parameter(a, d.name.trim_start_matches('.'))
                })
    })
}

fn requested(d: &Candidate, docs: &[Candidate], names: &HashSet<&str>) -> Option<bool> {
    let name = d.name.trim_start_matches('.');
    let typed = names.contains(qualified::owner(d));
    // A common word alone is weak evidence. An explicit type can also
    // disambiguate a method, unless another requested type defines it.
    if !names.contains(name)
        || !(typed || compound(name) || name.starts_with(char::is_uppercase))
        || docs.iter().any(|o| {
            !std::ptr::eq(o, d)
                && !o.test
                && o.name.trim_start_matches('.') == name
                && (!typed || names.contains(qualified::owner(o)))
        })
    {
        return None;
    }
    Some(typed)
}

// A factory or adapter can expose an explicitly named type and a method
// as a callback without calling it. The visible names justify including
// the requested implementation, not a claim about dispatch.
fn visible_pair(out: &[SearchResult], docs: &[Candidate], d: &Candidate) -> bool {
    let names = [qualified::owner(d), d.name.trim_start_matches('.')];
    if names[0] == names[1] || names[0].is_empty() {
        return false;
    }
    out.iter().take(6).any(|hit| {
        if !matches!(
            hit.context_role,
            Some(ContextRole::Primary | ContextRole::Focused)
        ) || Path::new(&hit.file) != d.path.as_path()
        {
            return false;
        }
        let Some(caller) = docs
            .iter()
            .find(|a| a.path == d.path && a.lines == hit.lines)
        else {
            return false;
        };
        let Some(shown) = within::visible(hit, caller) else {
            return false;
        };
        caller.with_body(|body, src| {
            let mut owner = false;
            let mut member = false;
            let mut nodes = vec![body];
            let mut cursor = body.walk();
            while let Some(node) = nodes.pop() {
                let kind = node.kind();
                if kind.contains("comment")
                    || kind.contains("string")
                    || node != body
                        && within::nested_function(node)
                        && node.child_by_field_name("name").is_some()
                {
                    continue;
                }
                if kind.ends_with("identifier") && shown.contains(&(node.start_position().row + 1))
                {
                    let word = support::text(node, src);
                    owner |= word == names[0];
                    if word == names[1]
                        && node.parent().is_some_and(|parent| {
                            ["field", "attribute", "property"]
                                .iter()
                                .any(|field| parent.child_by_field_name(field) == Some(node))
                        })
                    {
                        member = true;
                    }
                    if owner && member {
                        return Some(true);
                    }
                }
                nodes.extend(node.named_children(&mut cursor));
            }
            Some(false)
        }) == Some(true)
    })
}

fn shown_wrapper(out: &[SearchResult], docs: &[Candidate], method: &Candidate) -> bool {
    // Instance construction can install another method or even return a
    // different object. Keep the extract hint when dispatch is unclear.
    if method.kind == "method_definition"
        && method.with_body(|body, src| {
            let class = body.parent()?.parent()?;
            let has_constructor = class.named_children(&mut class.walk()).any(|n| {
                n.child_by_field_name("name")
                    .is_some_and(|name| support::text(name, src) == "constructor")
            });
            Some(has_constructor)
        }) != Some(false)
    {
        return false;
    }
    docs.iter().take(80).any(|caller| {
        caller.name == method.name
            && caller.owner.is_empty()
            && caller.path == method.path
            && caller.eligible
            && !caller.test
            && evidence::linkable(caller)
            && caller.lines.1 - caller.lines.0 <= 4
            && caller.code.len() <= 512
            && out.iter().any(|hit| {
                matches!(
                    hit.context_role,
                    Some(ContextRole::Primary | ContextRole::Support | ContextRole::Related)
                ) && Path::new(&hit.file) == caller.path.as_path()
                    && hit.lines == caller.lines
                    && hit.code == caller.code
            })
            && caller.same_scope(method)
            && forwarding::namesake(caller)
                .and_then(|receiver| forwarding::declared_type(caller, receiver))
                == Some(method.owner.as_str())
    })
}

pub(super) fn promote(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
    allowed: &HashSet<PathBuf>,
    wrapper: bool,
) {
    let Some(primary) = out.first() else { return };
    let [query] = options.queries else { return };
    let reads = &primary.deferred_reads;
    // A sole read needs corroboration by a visible, statically bound
    // wrapper. Wait until the independent operations have been restored.
    let skip = if wrapper {
        !matches!(
            reads.as_ref(),
            [DeferredRead::Candidate {
                reason: "requested type",
                ..
            }]
        ) || options.session.is_none()
            || options.exact
            || options.dry_run
    } else {
        reads.len() < 2
    };
    if skip
        || reads
            .iter()
            .any(|r| !matches!(r, DeferredRead::Candidate { paired: false, .. }))
        || options.no_merge
        || options.reranker != "bm25"
        || out.len() + reads.len() > options.max_results.unwrap_or(usize::MAX)
        || !query
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c.is_whitespace())
    {
        return;
    }
    let names: HashSet<_> = query.split_whitespace().collect();
    // Same shortlist as navigation::keyword_reads.
    let pool = &docs[..docs.len().min(80)];
    let mut choices = Vec::new();
    for (index, read) in reads.iter().enumerate() {
        let DeferredRead::Candidate { target, range, .. } = read else {
            continue;
        };
        let Some((rank, d)) = pool
            .iter()
            .enumerate()
            .find(|(_, d)| d.path.as_path() == Path::new(target) && d.lines == *range)
        else {
            continue;
        };
        if d.test
            || d.ambiguous
            || d.lexical_owner
            || !d.eligible
            || d.code.len() > FULL_BYTES
            || d.lines.1 - d.lines.0 >= FULL_LINES
            || !allowed.contains(d.path.as_ref())
        {
            continue;
        }
        let Some(typed) = requested(d, docs, &names) else {
            continue;
        };
        let prior = out.iter().position(|h| {
            h.context_role == Some(ContextRole::Alternative)
                && Path::new(&h.file) == d.path.as_path()
                && h.lines.0 == d.lines.0
        });
        let corroborated = if wrapper {
            typed
                && prior.is_none()
                && !d.static_method
                && evidence::linkable(d)
                && shown_wrapper(out, pool, d)
        } else {
            typed && (prior.is_some() || visible_pair(out, pool, d)) || same_context(out, pool, d)
        };
        if out.iter().enumerate().any(|(j, h)| {
            Some(j) != prior
                && Path::new(&h.file) == d.path.as_path()
                && h.lines.0 <= d.lines.1
                && d.lines.0 <= h.lines.1
        }) || !corroborated
            || chain::forwards(d, None).is_some()
            || !fits_page(out, prior, &d.code, options)
        {
            continue;
        }
        choices.push((
            (typed, prior.is_some(), std::cmp::Reverse(rank)),
            d,
            prior,
            index,
        ));
    }
    let Some((_, d, prior, index)) = choices.iter().max_by_key(|c| c.0).copied() else {
        return;
    };
    if !navigation::readable(d, d.lines, false) {
        return;
    }
    let hit = result(d, ContextRole::Related, intent);
    // A folded body still needs its exact read.
    if super::super::search_output::prepared_lines(&hit).any(|(n, _)| n.is_none()) {
        return;
    }
    if let Some(i) = prior {
        out[i] = hit;
    } else {
        out.push(hit);
    }
    let mut kept = std::mem::take(&mut out[0].deferred_reads).into_vec();
    // When the query disambiguates several alternatives by type, prefer
    // each exact read to a generic "other definition" hint. That hint
    // would otherwise hide the exact range from the agent's batch.
    let mut typed_names = HashSet::new();
    for &((typed, _, _), other, alternative, _) in &choices {
        if typed {
            typed_names.insert(other.name.trim_start_matches('.'));
            if let Some(j) = alternative.filter(|_| !std::ptr::eq(other, d)) {
                out[j].matched_lines = Some(Vec::new());
            }
        }
    }
    kept.remove(index);
    // Keep a competing owner if the query asks for it. Do not substitute
    // another receiver for a method on an explicitly requested type.
    let selected = |r: &DeferredRead| {
        if let DeferredRead::Candidate { symbol, .. } = r {
            if let Some((owner, name)) = symbol.split_once('.') {
                return names.contains(owner) || !typed_names.contains(name);
            }
        }
        true
    };
    if kept.iter().any(selected) {
        kept.retain(selected);
    }
    out[0].deferred_reads = kept.into_boxed_slice();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::early_ranker::FileMatchInfo;

    #[test]
    fn method_and_receiver_must_both_be_visible_in_the_implementation() {
        for (setup, statement, expected) in [
            ("w := &Writer{}", "return w.Flush", true),
            ("w := &Writer{}", "// return w.Flush\n return nil", false),
            ("w := NewWriter()", "return w.Flush", false),
            ("w := &Writer{}", "return Flush(w)", false),
            ("w := &Writer{}", "log(\"Flush\"); return w.Close", false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("adapter.go");
            let source=format!("package examples\ntype Writer struct{{}}\nfunc (w *Writer) Flush() {{\n send()\n}}\nfunc createAdapter() func() {{\n {setup}\n {statement}\n}}");
            std::fs::write(&path, &source).unwrap();
            let file = EarlyRankResult {
                match_info: FileMatchInfo {
                    path: path.clone(),
                    content_matches: HashMap::from([(0, (1..=source.lines().count()).collect())]),
                    filename_matched_terms: HashSet::new(),
                    estimated_lines: source.lines().count(),
                },
                path,
                score: 1.,
            };
            let intent = Intent {
                terms: vec![term("create"), term("writer"), term("flush")],
                related: HashMap::new(),
                identifier: None,
                forced: false,
                question: false,
                plain_name: false,
                actions: HashSet::new(),
            };
            let docs = candidates_in_source(&file, &source, &intent, false);
            let candidate = |name: &str| docs.iter().find(|d| d.name == name).unwrap();
            let mut hit = result(candidate("createAdapter"), ContextRole::Primary, &intent);
            assert_eq!(
                visible_pair(std::slice::from_ref(&hit), &docs, candidate("Flush")),
                expected,
                "{source}"
            );
            hit.context_role = Some(ContextRole::Alternative);
            assert!(!visible_pair(&[hit], &docs, candidate("Flush")));
        }
    }
}
