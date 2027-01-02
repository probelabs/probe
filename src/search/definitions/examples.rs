//! A question containing a call or an example can still benefit from
//! structural ranking when it needs the original lexical search as well.
use super::super::search_output::secondary;
use super::*;

pub(in crate::search) struct Question {
    pub(in crate::search) intent: Intent,
    pub(in crate::search) text: String,
    root: PathBuf,
}

// A leading parenthesis can introduce an explicit query group.
fn numeric_tuple(token: &str) -> bool {
    token
        .trim_end_matches(['.', ',', '?', ';'])
        .strip_prefix('(')
        .and_then(|v| v.strip_suffix(')'))
        .is_some_and(|v| {
            v.split(',')
                .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
}

pub(in crate::search) fn intent(options: &SearchOptions<'_>) -> Option<Question> {
    let [text] = options.queries else {
        return None;
    };
    if options.exact
        || options.files_only
        || options.no_merge
        || options.dry_run
        || options.session.is_none()
        || options.reranker != "bm25"
        || options.max_bytes.is_some()
        || options.max_tokens.is_some_and(|n| n < 2000)
        || options.max_results.is_some_and(|n| n < 6)
        || text.len() > 2048
        || !text.contains('?')
        || text.split_whitespace().count() < 8
        || text.contains([
            '"', '|', '*', '!', ':', '+', '\\', '/', '<', '>', '&', '=', '~', '^', '`',
        ])
        || asks_for_usage(text, true)
    {
        return None;
    }
    for token in text.split_whitespace() {
        if token.starts_with('-')
            || token.starts_with('(') && !numeric_tuple(token)
            || super::super::filters::is_filename_like(token.trim_end_matches(['.', ',', '?', ';']))
        {
            return None;
        }
    }
    let parts = text
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| !s.is_empty() && !s.bytes().all(|b| b.is_ascii_digit()))
        .collect::<Vec<_>>();
    if parts.iter().any(|s| matches!(*s, "AND" | "OR" | "NOT"))
        || !parts.iter().any(|s| {
            matches!(
                s.to_ascii_lowercase().as_str(),
                "what" | "which" | "when" | "how" | "why" | "does" | "can"
            )
        })
    {
        return None;
    }
    let (root, _) = secondary::implementation(options)?;
    let text = parts.join(" ") + "?";
    let intent = Intent::detect(&SearchOptions {
        queries: std::slice::from_ref(&text),
        ..*options
    })?;
    intent.question.then_some(Question { intent, text, root })
}

impl Question {
    pub(in crate::search) fn missing(&self, files: &HashSet<PathBuf>) -> bool {
        files
            .iter()
            .all(|p| secondary::is_secondary(&self.root, &p.to_string_lossy()))
    }
    pub(in crate::search) fn accepts(&self, out: &[SearchResult]) -> bool {
        !out.iter()
            .any(|h| h.context_role.is_some() || h.matched_by_filename == Some(true))
            && out.iter().any(|h| secondary::source(&self.root, &h.file))
    }
    pub(in crate::search) fn combine(
        &self,
        out: &mut Vec<SearchResult>,
        mut extra: Vec<SearchResult>,
        options: &SearchOptions<'_>,
    ) -> Option<usize> {
        if trace::enabled() {
            trace::results("supplement", &extra);
        }
        let cap = options.max_results.unwrap_or(usize::MAX);
        let side = |r: &SearchResult| secondary::is_secondary(&self.root, &r.file);
        let overlap = |a: &SearchResult, b: &SearchResult| {
            a.file == b.file && a.lines.0 <= b.lines.1 && b.lines.0 <= a.lines.1
        };
        extra.retain(|r| {
            r.context_role != Some(ContextRole::Alternative)
                && secondary::source(&self.root, &r.file)
        });
        if extra.is_empty() {
            return options.max_results;
        }
        let prefix = out.len().min(cap);
        let anchors = |r: &SearchResult| extra.iter().position(|a| overlap(a, r));
        let budgeted = out[..prefix].iter().filter(|r| !side(r)).count();
        // Preserve the lexical page. Rank corroborated spans first,
        // then fill vacancies only from other corroborated matches.
        out[..prefix].sort_by_cached_key(|r| anchors(r).unwrap_or(usize::MAX));
        out.sort_by_cached_key(side);
        let count = out.partition_point(|r| !side(r));
        let rest = &mut out[budgeted..count];
        rest.sort_by_cached_key(|r| anchors(r).unwrap_or(usize::MAX));
        let first = (budgeted + rest.iter().take_while(|r| anchors(r).is_some()).count())
            .min(cap)
            .max(1);
        // Spend at most a quarter of the page (up to 1500 tokens)
        // on additional, non-overlapping implementation spans.
        let mut allowance = options.max_tokens.unwrap_or(6000).min(6000) / 4;
        extra.retain(|a| {
            if out.iter().any(|r| overlap(a, r)) {
                return false;
            }
            let cost = count_block_tokens(&a.code);
            if cost > allowance {
                return false;
            }
            allowance -= cost;
            true
        });
        extra.truncate(cap.saturating_sub(count).min(6));
        for hit in &mut extra {
            hit.context_role = Some(ContextRole::Related);
            hit.deferred_reads = Default::default();
        }
        let page = first + extra.len();
        // Leave the tail for the session limiter so it is available
        // on later pages. Structural relevance alone implies no call edge.
        extra.append(out);
        *out = extra;
        for (i, r) in out.iter_mut().enumerate() {
            r.rank = Some(i + 1);
        }
        if page < out.len() {
            Some(cap.min(page))
        } else {
            options.max_results
        }
    }
}

// A single call with literal arguments supplies an example, not a Boolean
// group. Leave comparisons of several calls, quoted operands outside the
// call and qualified paths to the regular query parser.
pub(super) fn question(options: &SearchOptions<'_>, text: &str) -> Option<(Intent, String)> {
    if options.reranker != "bm25"
        || options.exact
        || options.files_only
        || options.lsp
        || options.no_merge
        || options.dry_run
        || text.len() > 2048
        || !text.contains('?')
        || !text.contains('(')
    {
        return None;
    }
    let (_, clean) = call_question(text)?;
    let intent = Intent::detect(&SearchOptions {
        queries: std::slice::from_ref(&clean),
        ..*options
    })?;
    (intent.question && intent.identifier.is_none()).then_some((intent, clean))
}

pub(super) fn call_question(text: &str) -> Option<(&str, String)> {
    literal_example(text).map(|(name, _, clean)| (name, clean))
}

fn literal_example(text: &str) -> Option<(&str, &str, String)> {
    static CALL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        let number = r"-?(?:0[xX][0-9a-fA-F]+|0[bB][01]+|[0-9]+(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?)";
        let arg = format!(r#"(?:{number}|"[^"\\\r\n]*")"#);
        regex::Regex::new(&format!(
            r"(?P<name>[\p{{L}}_]\w*)\( *{arg}(?: *, *{arg})* *\)"
        ))
        .unwrap()
    });
    let caps = CALL.captures(text)?;
    let span = caps.get(0)?;
    let name = caps.name("name")?.as_str();
    let prefix = &text[..span.start()];
    let rest = &text[span.end()..];
    if !pair::distinctive(name)
        || !pair::operand(name)
        || !prefix.is_empty() && !prefix.ends_with(char::is_whitespace)
        || !rest.is_empty()
            && !rest.starts_with(|c: char| c.is_whitespace() || matches!(c, '?' | '.' | ','))
    {
        return None;
    }
    let clean = format!("{prefix}{name}{rest}");
    let mut words = clean.split_whitespace();
    let first = words.next()?.to_ascii_lowercase();
    if matches!(
        first.as_str(),
        "where" | "who" | "find" | "list" | "locate" | "search" | "show"
    ) || words.count() < 4
        || clean.contains(['"', '(', ')'])
        || !clean.split_whitespace().any(|w| {
            matches!(
                w.to_ascii_lowercase().as_str(),
                "how" | "what" | "when" | "why" | "does" | "can" | "which"
            )
        })
    {
        return None;
    }
    Some((name, span.as_str(), clean))
}

// The example grammar permits numbers and double-quoted literals without
// escapes. Only whitespace outside those literals can differ in a test.
fn compact_call(text: &str) -> impl Iterator<Item = char> + '_ {
    let mut quoted = false;
    text.chars().filter(move |&c| {
        if c == '"' {
            quoted = !quoted;
        }
        quoted || !c.is_whitespace()
    })
}

// A literal example can take the definition route before the lexical
// supplement runs. Keep verified test locations available to the pager
// without letting them compete with the implementation on page one.
pub(super) fn test_locations(docs: &[Candidate], options: &SearchOptions<'_>) -> Vec<SearchResult> {
    let [query] = options.queries else {
        return Vec::new();
    };
    if !options.allow_tests
        || options.session.is_none()
        || !query.contains('(')
        || !docs.iter().any(|doc| doc.test)
        || options.exact
        || options.dry_run
        || options.no_merge
        || options.reranker != "bm25"
        || query.len() > 2048
        || secondary::implementation(options).is_none()
    {
        return Vec::new();
    }
    let Some((name, example, _)) = literal_example(query) else {
        return Vec::new();
    };
    docs.iter()
        .filter(|d| d.test && d.code.contains(name))
        .take(32)
        .filter_map(|doc| {
            doc.with_body(|body, src| {
                for (offset, _) in support::text(body, src).match_indices(name) {
                    let start = body.start_byte() + offset;
                    let Some(id) = body.named_descendant_for_byte_range(start, start + name.len())
                    else {
                        continue;
                    };
                    // A member call has a selector between the name and
                    // the call. Only skip a receiver verified by the AST.
                    let call = std::iter::successors(id.parent(), |n| n.parent())
                        .take(2)
                        .find(|&n| local_ops::invoked_name(n) == Some(id));
                    if call.is_some_and(|n| {
                        compact_call(&src[id.start_byte()..n.end_byte()]).eq(compact_call(example))
                    }) {
                        return Some(SearchResult {
                            file: doc.path.to_string_lossy().into_owned(),
                            lines: doc.lines,
                            matched_keywords: Some(vec![name.to_owned()]),
                            ..Default::default()
                        });
                    }
                }
                None
            })
        })
        .collect()
}

#[test]
fn spacing_inside_quoted_arguments_is_significant() {
    assert!(compact_call("run_task( 4, \"a b\" )").eq(compact_call("run_task(4,\"a b\")")));
    assert!(!compact_call("run_task(\"a b\")").eq(compact_call("run_task(\"ab\")")));
}
