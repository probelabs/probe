//! Rank optional exact reads within the source files actually shown.
//! An identifier match is only lexical evidence, never a call edge.
use super::super::{cache, definitions, support, tokenization};
use super::*;
use crate::models::DeferredRead;
use std::cmp::Reverse;

const FILES: usize = 8;
const MAX_FILE: usize = 512 * 1024;

pub(super) struct Query {
    slots: usize,
    behavior: bool,
    subject: Option<String>,
    pub(super) names: HashSet<String>,
    parts: HashSet<String>,
    pub(super) invoked: HashSet<String>,
}

// A module pointer is independent of declarations in displayed files.
// Reserve its slot and span without disabling ordinary page completion.
pub(super) fn compatible(primary: &SearchResult) -> bool {
    primary.deferred_reads.iter().all(|r| {
        matches!(
            r,
            DeferredRead::Candidate {
                reason: "matching filename",
                paired: false,
                ..
            }
        )
    })
}

fn part(word: &str) -> bool {
    word.len() >= 3 && !tokenization::is_stop_word(word)
}

impl Query {
    pub(super) fn new(
        options: &super::super::SearchOptions<'_>,
        results: &[SearchResult],
    ) -> Option<Self> {
        let (Some(id), [q]) = (options.session, options.queries) else {
            return None;
        };
        if q.len() > 2048 || q.split_whitespace().nth(1).is_none() {
            return None;
        }
        let slots = options
            .max_results
            .unwrap_or(usize::MAX)
            .saturating_sub(results.len())
            .min(4);
        // The generic usage detector leaves all short queries alone. An
        // explicit pair of API identifiers has a separate, stricter parser.
        let question = q.trim_end().ends_with('?');
        let pair = definitions::pair::identifiers(q).is_some_and(|names| {
            names
                .iter()
                .any(|id| definitions::compound(id) || id.starts_with(char::is_uppercase))
        });
        let eligible = pair
            || if question {
                !definitions::asks_for_usage(q, true)
            } else {
                super::plain_multiword(q)
            };
        if !eligible || options.exact
            || options.files_only
            || options.dry_run
            || options.no_merge
            || options.reranker != "bm25"
            || options.max_bytes.is_some()
            || slots == 0
            // A concrete, locally linked expansion already names the arm.
            // Partial token matches on other functions suggest wrong reads.
            || results.first()?.node_type == "macro_invocation" && results[0].context_role == Some(ContextRole::Primary)
            || !compatible(results.first()?)
            || options.max_tokens.is_some_and(|n| n < 2000)
            // Qualified requests have their own receiver-aware selector.
            || q.split('.').skip(1).any(|suffix| {
                suffix.starts_with(|c: char| c.is_alphabetic() || c == '_')
            })
            || q.contains([':', '"', '|', '*', '!', '/', '\\', '>', '<'])
            || q.split_whitespace()
                .any(|w| matches!(w, "AND" | "OR" | "NOT") || w.starts_with(['-', '+']))
            || cache::SessionCache::get_cache_path(id, &cache::hash_query(q)).exists()
        {
            return None;
        }
        let names: HashSet<_> = q
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|w| w.len() <= 80 && part(&w.to_lowercase()))
            .map(str::to_owned)
            .collect();
        let mut parts = HashSet::new();
        for name in &names {
            definitions::words(name, |w| {
                let w = w.to_lowercase();
                if part(&w) {
                    parts.insert(w);
                }
            });
        }
        let invoked = q
            .match_indices('(')
            .filter_map(|(i, _)| {
                let id = q[..i]
                    .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
                    .next()?;
                names.get(id).cloned()
            })
            .collect();
        let mut subjects = names.iter().filter(|s| definitions::compound(s));
        let subject = subjects
            .next()
            .filter(|_| question && subjects.next().is_none())
            .cloned();
        (names.len() >= 2).then_some(Self {
            behavior: question && !definitions::overloads::asks_for_types(q),
            subject,
            invoked,
            slots,
            names,
            parts,
        })
    }
}

struct Proposal {
    score: usize,
    file: String,
    name: String,
    range: (usize, usize),
    partial: bool,
    uses_subject: bool,
    weak: Option<[String; 2]>,
}

#[derive(Default)]
pub(super) struct Menu {
    slots: usize,
    files: usize,
    candidates: Vec<Proposal>,
}

impl Menu {
    // Reuse the existing shortlist. A partial-body window may happen to
    // overlap a smaller helper but it is not a request for that helper.
    pub(super) fn proposes_whole(&self, file: &str, span: (usize, usize)) -> bool {
        self.candidates
            .iter()
            .any(|p| !p.partial && p.file == file && p.range == span)
    }

    pub(super) fn completed(&mut self, file: &str, r: (usize, usize)) {
        self.candidates
            .retain(|p| p.file != file || p.range.0 < r.0 || p.range.1 > r.1);
    }

    pub(super) fn consider(&mut self, file: &str) -> bool {
        if self.files >= FILES {
            return false;
        }
        self.files += 1;
        let path = Path::new(file);
        definitions::safe_target(path)
            && !crate::language::is_test_file(path)
            && path
                .metadata()
                .is_ok_and(|m| m.is_file() && m.len() <= MAX_FILE as u64)
    }

    pub(super) fn collect(
        &mut self,
        q: &Query,
        file: &str,
        src: &OutlineSource<'_>,
        seen: &HashSet<usize>,
    ) {
        let (Some(tree), Some(lang)) = (&src.tree, &src.language) else {
            return;
        };
        if seen.is_empty() || src.text.len() > MAX_FILE {
            return;
        }
        self.slots = q.slots;
        let mut local = Vec::new();
        let imports = definitions::overloads::Imports::default();
        let mut stack = vec![tree.root_node()];
        let mut cursor = tree.root_node().walk();
        while let Some(node) = stack.pop() {
            if lang.is_test_node(&node, src.text.as_bytes()) {
                continue;
            }
            if let Some(name) = function_name(node).or_else(|| {
                if !matches!(node.kind(), "arrow_function" | "function_expression") {
                    return None;
                }
                let parent = node.parent()?;
                let lhs = parent
                    .child_by_field_name("left")
                    .or_else(|| parent.child_by_field_name("key"))?;
                Some(lhs.child_by_field_name("property").unwrap_or(lhs))
            }) {
                if let Some(p) = proposal(node, name, q, src, seen, file) {
                    if q.behavior
                        && file.ends_with(".py")
                        && definitions::overloads::implementation(node, src.text, &imports)
                            .is_some()
                    {
                        continue;
                    }
                    local.push(p);
                }
            } else {
                let start = stack.len();
                stack.extend(node.named_children(&mut cursor));
                stack[start..].reverse();
            }
        }
        // Check the entire physical span, including siblings sharing the
        // opening or closing line. Limit extra tree walks to the shortlist.
        local.sort_by_key(|p| Reverse(p.score));
        self.candidates.extend(
            local
                .into_iter()
                .take(q.slots)
                .filter(|p| definitions::test_free(tree, src.text, lang.as_ref(), p.range)),
        );
    }

    pub(super) fn select(&self, existing: &[DeferredRead]) -> Vec<DeferredRead> {
        let slots = self.slots.saturating_sub(existing.len());
        if slots == 0 {
            return Vec::new();
        }
        let mut choices: Vec<_> = self.candidates.iter().collect();
        choices.sort_by_key(|p| Reverse(p.score));
        let mut reads = Vec::new();
        let mut left = 120usize;
        for read in existing {
            if let DeferredRead::Candidate {
                range: (lo, hi), ..
            } = read
            {
                left = left.saturating_sub(hi - lo + 1);
            }
        }
        let mut uses = 0;
        let mut weak = HashSet::new();
        for p in choices {
            let count = p.range.1 - p.range.0 + 1;
            let overlap = reads.iter().any(|v| match v {
                DeferredRead::Candidate { target, range, .. } => {
                    *target == p.file && range.0 <= p.range.1 && p.range.0 <= range.1
                }
                _ => false,
            });
            if count > left || overlap || !crate::extract::can_suggest(Path::new(&p.file)) {
                continue;
            }
            // Give identical fragment pairs one slot per file. Wait until
            // the proposal is usable so an invalid or completed range
            // cannot hide the next candidate. Keep exact and partial reads.
            if p.weak
                .as_ref()
                .is_some_and(|pair| !weak.insert((&p.file, pair)))
            {
                continue;
            }
            reads.push(DeferredRead::Candidate {
                paired: false,
                target: p.file.clone(),
                symbol: p.name.clone(),
                range: p.range,
                reason: if p.uses_subject && uses < 2 {
                    uses += 1;
                    "same-name use"
                } else if p.partial {
                    "partial body"
                } else {
                    "matching identifiers"
                },
            });
            left -= count;
            if reads.len() == slots {
                break;
            }
        }
        reads
    }
}

// The read menu knows source positions but not dynamic receiver types.
// A same-spelling call is a useful lead, never proof of a binding.
fn invocation(id: Node, src: &str, unshadowed: impl FnOnce() -> bool) -> bool {
    let Some(parent) = id.parent() else {
        return false;
    };
    if parent.kind() == "method_invocation" {
        return parent.child_by_field_name("name") == Some(id);
    }
    if parent.kind() == "token_tree" {
        // Inside a Rust macro the parser only exposes token groups.
        return id
            .prev_sibling()
            .is_some_and(|n| matches!(n.kind(), "." | "::"))
            && id.next_sibling().is_some_and(|n| {
                n.kind() == "token_tree" && support::text(n, src).starts_with('(')
            });
    }
    let target = if matches!(
        parent.kind(),
        "attribute"
            | "member_expression"
            | "scoped_identifier"
            | "field_expression"
            | "selector_expression"
    ) && ["property", "name", "field", "attribute"]
        .iter()
        .any(|key| parent.child_by_field_name(key) == Some(id))
    {
        parent
    } else {
        id
    };
    let bare = target == id;
    // In JavaScript a function can also be invoked via .call or .apply.
    let target = target
        .parent()
        .filter(|n| {
            n.kind() == "member_expression"
                && n.child_by_field_name("object") == Some(target)
                && n.child_by_field_name("property")
                    .is_some_and(|p| matches!(support::text(p, src), "call" | "apply"))
        })
        .unwrap_or(target);
    // In Rust, foo::<T> by itself is a function value.
    let target = target
        .parent()
        .filter(|n| {
            n.kind() == "generic_function" && n.child_by_field_name("function") == Some(target)
        })
        .unwrap_or(target);
    target.parent().is_some_and(|n| {
        matches!(n.kind(), "call" | "call_expression")
            && n.child_by_field_name("function") == Some(target)
    }) && (!bare || unshadowed())
}

fn proposal(
    node: Node,
    name: Node,
    q: &Query,
    src: &OutlineSource<'_>,
    seen: &HashSet<usize>,
    file: &str,
) -> Option<Proposal> {
    let name = support::text(name, src.text);
    let (a, b) = support::range(node);
    if b <= a
        || b - a >= 400
        || node.has_error()
        || name.len() > 80
        || !name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '$'))
        || src
            .lines
            .get(a - 1..b)?
            .iter()
            .map(|s| s.len() + 2)
            .sum::<usize>()
            > 32000
    {
        return None;
    }
    let fresh = |n: &usize| !seen.contains(n) && !src.lines[*n - 1].trim().is_empty();
    let partial = (a..=b).any(|n| seen.contains(&n));
    let named = q.names.contains(name);
    let mut exact = HashSet::new();
    let mut calls = Vec::new();
    let mut unshadowed = None;
    let mut hits = HashSet::new();
    let mut scores = vec![(0usize, 0usize); b - a + 1];
    let mut stack = vec![node];
    let mut cursor = node.walk();
    while let Some(child) = stack.pop() {
        let kind = child.kind();
        let n = child.start_position().row + 1;
        if !seen.contains(&n) && n <= b {
            if is_guard(kind) || matches!(kind, "return_statement" | "return_expression") {
                scores[n - a].1 += 1;
            }
            if kind.ends_with("identifier") {
                let id = support::text(child, src.text);
                if q.names.contains(id) {
                    exact.insert(id);
                    scores[n - a].0 += 3;
                    if q.subject.as_deref() == Some(id)
                        && id != name
                        && invocation(child, src.text, || {
                            *unshadowed.get_or_insert_with(|| {
                                support::references(node, src.text, None).contains_key(&(id, false))
                            })
                        })
                    {
                        calls.push(n);
                    }
                }
                definitions::words(id, |w| {
                    if let Some(k) = q.parts.get(&w.to_lowercase()) {
                        hits.insert(k);
                        scores[n - a].0 += 2;
                    }
                });
            }
        }
        if !kind.contains("comment") && !kind.contains("string") {
            stack.extend(child.named_children(&mut cursor));
        }
    }
    // A lone generic identifier (often a parameter or a short verb)
    // cannot establish a relationship with a different declaration.
    let distinctive = exact.iter().any(|id| definitions::compound(id));
    if !partial && hits.len() < 2 && !distinctive {
        return None;
    }
    let score = 10 * usize::from(named) + 2 * exact.len().min(3) + hits.len().min(4);
    if score == 0 && !scores.iter().any(|&(_, guards)| guards > 0) {
        return None;
    }
    // An unrelated sequence of branches must not crowd out the actual
    // query match. Use control flow only to break ties between excerpts.
    let evidence = |l: usize, r: usize| {
        scores[l - a..=r - a]
            .iter()
            .fold((0, 0), |(ids, guards), &(i, g)| (ids + i, guards + g))
    };
    let (lo, hi) = if b - a < FULL_LINES {
        (a, b)
    } else {
        let width = FULL_LINES;
        let start = (0..=scores.len() - width)
            .max_by_key(|&i| (evidence(i + a, i + a + width - 1), Reverse(i)))?
            + a;
        (start, start + width - 1)
    };
    // Avoid a nearly complete reread just to bridge isolated holes.
    // The menu may have no spare target to split this declaration later.
    let (lo, hi) = if (lo..=hi).filter(|n| seen.contains(n)).count() * 2 > hi - lo + 1 {
        super::remaining_reads((lo, hi), |n| seen.contains(n), FULL_LINES)
            .into_iter()
            .max_by_key(|&(l, r)| (evidence(l, r), r - l, Reverse(l)))?
    } else {
        (lo, hi)
    };
    let lo = (lo..=hi).find(fresh)?;
    let hi = (lo..=hi).rfind(fresh)?;
    if hi <= lo
        || (!partial && evidence(lo, hi).0 == 0)
        || (lo..=hi).filter(fresh).count() < 2
        || src.lines[lo - 1..hi]
            .iter()
            .map(|s| s.len() + 2)
            .sum::<usize>()
            > 12000
    {
        return None;
    }
    let weak = if !partial
        && hits.len() == 2
        && exact.is_empty()
        && hits
            .iter()
            .any(|hit| !q.names.iter().any(|id| id.eq_ignore_ascii_case(hit)))
    {
        let mut words = hits.into_iter().cloned().collect::<Vec<_>>();
        words.sort_unstable();
        words.try_into().ok()
    } else {
        None
    };
    Some(Proposal {
        weak,
        score,
        file: file.into(),
        name: name.into(),
        range: (lo, hi),
        // An overlapping window needs the partial-body splitter. Keep
        // that label even if one of its gaps contains an invocation.
        uses_subject: calls.iter().any(|n| (lo..=hi).contains(n))
            && !(lo..=hi).any(|n| seen.contains(&n)),
        partial: partial || lo != a || hi != b,
    })
}
