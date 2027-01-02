//! A named operation may delegate the requested decision to another
//! method. It can also test a shared setting. A match
//! supplies related evidence without asserting runtime dispatch.
use super::super::search_output::{compact_caller, is_function, is_guard};
use super::*;
use support::text;

fn calls(a: &Candidate, b: &Candidate) -> bool {
    a.path == b.path
        && !a.owner.is_empty()
        && !a.lexical_owner
        && !a.ambiguous
        && !b.test
        && b.eligible
        && !b.ambiguous
        && a.owner == b.owner
        && a.direct.iter().any(|&i| {
            let (name, member, _) = &a.calls[i];
            *member && name == &b.name
        })
}

// Require an identifier in a real condition, not a comment or a parameter.
// When following a call inside a visible condition, its return value may
// itself be the requested decision.
fn decision(d: &Candidate, names: &[&str], predicate: bool) -> Option<(usize, usize)> {
    d.with_body(|body, src| {
        let mut todo = vec![(body, None)];
        let mut best = None;
        let mut returned = None;
        while let Some((n, enclosing)) = todo.pop() {
            let kind = n.kind();
            if is_function(kind) || kind.contains("string") || kind.contains("comment") {
                continue;
            }
            if (kind.ends_with("identifier")
                || matches!(
                    kind,
                    "field_expression" | "member_expression" | "attribute" | "field_access"
                ))
                && names.contains(&text(n, src))
            {
                if let Some(span) = enclosing {
                    best = Some(best.map_or(span, |old| std::cmp::min(old, span)));
                } else if predicate
                    && n.parent().is_some_and(|p| {
                        let parent = if p.kind() == "expression_list" {
                            p.parent().unwrap_or(p)
                        } else {
                            p
                        };
                        matches!(
                            parent.kind(),
                            "return_statement" | "return_expression" | "return"
                        )
                    })
                {
                    returned = Some(support::range(n));
                }
            }
            let test = n
                .child_by_field_name("condition")
                .filter(|_| is_guard(kind));
            let mut c = n.walk();
            todo.extend(n.named_children(&mut c).map(|child| {
                let span = if Some(child) == test {
                    let span = support::range(n);
                    (support::range(child).1 - span.0 < 21).then_some(span)
                } else {
                    enclosing
                };
                (child, span)
            }));
        }
        best.or(returned)
    })
}

fn compact(hit: &mut SearchResult, d: &Candidate, span: (usize, usize)) -> Option<()> {
    let start = d.lines.0;
    let mut anchors: Vec<_> = (0..d.signature.lines().count()).collect();
    let from = span.0.checked_sub(start)?;
    let to = span.1.checked_sub(start)?;
    // Let the focused renderer restore controlling decisions and inputs.
    anchors.extend(
        d.code
            .lines()
            .enumerate()
            .skip(from)
            .take((to - from + 1).min(21))
            .filter_map(|(i, line)| {
                let t = line.trim();
                (!t.is_empty() && !t.starts_with("//") && !t.starts_with('#')).then_some(i)
            }),
    );
    hit.context_role = Some(ContextRole::Focused);
    hit.matched_lines = Some(anchors);
    hit.code = compact_caller(hit, 45, 3400)?;
    hit.context_role = Some(ContextRole::Related);
    hit.matched_lines = None;
    Some(())
}

pub(super) fn delegated(caller: &Candidate, docs: &[Candidate], word: &str) -> bool {
    word.len() >= 4
        && compound(word)
        && docs.iter().take(48).any(|d| {
            calls(caller, d)
                && d.lines.1 - d.lines.0 < 16
                && d.code.contains(word)
                && decision(d, &[word], false).is_some()
        })
}

// A builder and a consumer may have different owners. Require both
// operations to be explicitly requested and the same nested receiver
// path to be assigned by the former and tested by the latter.
fn setting(d: &Candidate) -> Option<String> {
    d.with_body(|body, src| {
        let mut stack = vec![body];
        while let Some(n) = stack.pop() {
            if is_function(n.kind()) {
                continue;
            }
            if matches!(
                n.kind(),
                "assignment" | "assignment_expression" | "assignment_statement"
            ) {
                let Some(lhs) = n.child_by_field_name("left") else {
                    continue;
                };
                let key = text(lhs, src);
                let mut parts = key.split('.');
                if matches!(parts.next(), Some("self" | "this"))
                    && parts.next().is_some()
                    && parts.next_back() == Some(d.name.as_str())
                    && key
                        .chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, '.' | '_'))
                {
                    return Some(key.to_owned());
                }
            }
            stack.extend(n.named_children(&mut n.walk()));
        }
        None
    })
}

pub(super) fn append(
    out: &mut Vec<SearchResult>,
    docs: &[Candidate],
    options: &SearchOptions<'_>,
    intent: &Intent,
) {
    let ([q], Some(primary)) = (options.queries, docs.first()) else {
        return;
    };
    let words: Vec<_> = q.split_whitespace().collect();
    let Some(extra) = words
        .windows(2)
        .take(2)
        .position(|pair| pair == [qualified::owner(primary), primary.name.as_str()])
        .map(|i| &words[i + 2..])
    else {
        return;
    };
    if extra.is_empty()
        || primary.test
        || primary.ambiguous
        || primary.lexical_owner
        || is_test_file(&primary.path)
    {
        return;
    }
    let limit = options.max_results.unwrap_or(usize::MAX);
    let visible = |d: &Candidate| {
        out.iter().take(limit).any(|h| {
            matches!(
                h.context_role,
                Some(ContextRole::Primary | ContextRole::Support | ContextRole::Related)
            ) && h.matched_lines.is_none()
                && h.lines == d.lines
                && Path::new(&h.file) == d.path.as_path()
                && h.code == d.code
        })
    };
    if !visible(primary) {
        return;
    }
    let callers: Vec<_> = docs
        .iter()
        .take(48)
        .filter(|d| {
            (d.lines == primary.lines && d.path == primary.path || calls(primary, d)) && visible(d)
        })
        .collect();
    let settings = std::cell::OnceCell::new();
    for d in docs.iter().skip(1).take(48) {
        let large = d.lines.1 - d.lines.0 >= 16;
        if d.path != primary.path
            || d.test
            || d.ambiguous
            || d.owner.is_empty()
            || d.lexical_owner
            || d.lines.1 - d.lines.0 >= 256
            || d.code.len() > 32768
        {
            continue;
        }
        let replace = out.iter().take(limit).position(|h| {
            h.context_role == Some(ContextRole::Alternative)
                && h.lines.0 == d.lines.0
                && Path::new(&h.file) == d.path.as_path()
        });
        if out.iter().enumerate().any(|(i, h)| {
            Some(i) != replace
                && Path::new(&h.file) == d.path.as_path()
                && h.lines.0 <= d.lines.1
                && h.lines.1 >= d.lines.0
        }) || replace.is_none() && out.len() >= options.max_results.unwrap_or(usize::MAX)
        {
            continue;
        }
        let delegate = callers.iter().any(|a| calls(a, d));
        if !delegate && (!extra.contains(&d.name.as_str()) || d.owner == primary.owner) {
            continue;
        }
        let predicate = !large
            && delegate
            && callers
                .iter()
                .any(|a| calls(a, d) && decision(a, &[d.name.as_str()], false).is_some());
        let names: Vec<_> = if delegate {
            extra
                .iter()
                .copied()
                .filter(|w| w.len() >= 4 && d.code.contains(w))
                .collect()
        } else {
            settings
                .get_or_init(|| {
                    docs.iter()
                        .take(8)
                        .filter(|s| {
                            s.path == primary.path
                                && s.owner == primary.owner
                                && !s.ambiguous
                                && words.contains(&s.name.as_str())
                                && visible(s)
                                && compound(&s.name)
                        })
                        .filter_map(setting)
                        .collect::<Vec<_>>()
                })
                .iter()
                .map(String::as_str)
                .filter(|w| d.code.contains(w) && shared_field(primary, d, w))
                .collect()
        };
        if names.is_empty() {
            continue;
        }
        let Some(span) = decision(d, &names, predicate) else {
            continue;
        };
        let mut hit = result(d, ContextRole::Related, intent);
        if large && compact(&mut hit, d, span).is_none() {
            continue;
        }
        if !fits_page(out, replace, &hit.code, options) {
            continue;
        }
        if let Some(i) = replace {
            out[i] = hit
        } else {
            out.push(hit)
        }
        break;
    }
}

// Equal spelling on two owners is insufficient. Resolve a single
// file-local field declaration on each and compare their declared types.
fn shared_field(a: &Candidate, b: &Candidate, key: &str) -> bool {
    let Some(field) = key.split('.').nth(1) else {
        return false;
    };
    let Some((src, tree)) = a.snapshot() else {
        return false;
    };
    let ty = |owner: &str| {
        let root = tree.root_node();
        let mut cursor = root.walk();
        let mut types = root.named_children(&mut cursor).filter(|n| {
            matches!(n.kind(), "struct_item" | "class_declaration")
                && n.child_by_field_name("name")
                    .is_some_and(|n| text(n, src) == owner)
        });
        let decl = types.next()?;
        if types.next().is_some() || decl.has_error() {
            return None;
        }
        let body = decl.child_by_field_name("body")?;
        let mut fields = body.walk();
        let mut matches = body.named_children(&mut fields).filter(|n| {
            n.kind() == "field_declaration"
                && n.child_by_field_name("name")
                    .is_some_and(|n| text(n, src) == field)
        });
        let f = matches.next()?.child_by_field_name("type")?;
        (matches.next().is_none() && f.kind() == "type_identifier").then(|| text(f, src))
    };
    ty(qualified::owner(a)).is_some_and(|t| ty(qualified::owner(b)) == Some(t))
}
