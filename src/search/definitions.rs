//! Rank callable definitions before line-based results are limited. A call site can
//! repeat every word in the query without explaining the operation.
mod adjacent;
mod aliases;
mod arguments;
mod associated;
pub(super) use arguments::Signature;
mod bindings;
mod bridge;
mod call_flow;
mod chain;
mod cluster;
mod companion;
mod competition;
mod complement;
mod concentration;
mod conditions;
mod consumers;
mod consumption;
mod continuation;
mod continuity;
mod contracts;
mod cooccurrence;
mod copies;
mod coverage;
mod decisions;
mod delegation;
mod dispatcher;
mod downstream;
mod edges;
mod evidence;
pub(super) mod examples;
mod exception;
mod excerpt;
mod explicit;
mod exports;
mod first;
pub(super) mod flow;
pub(super) mod follow;
mod forwarding;
mod graph;
mod handoff;
mod heritage;
pub(super) use heritage::{concrete, needs_binding_check, possible_class};
mod identifiers;
mod initialize;
mod instantiation;
pub(super) use instantiation::operands as binding_operands;
mod invoked;
mod joint;
pub(super) mod lexical;
pub(super) mod local_ops;
mod local_steps;
mod lsp;
pub(super) mod macro_links;
pub(super) mod members;
mod module_read;
mod named_units;
mod navigation;
mod neighborhood;
pub(super) mod overloads;
pub(super) use navigation::{safe_target, test_free};
mod field;
mod input_bridge;
mod lookalikes;
mod owner_context;
pub(super) mod pair;
mod paired_state;
mod paths;
mod prototypes;
pub(super) mod qualified;
mod regions;
mod requested;
mod residual;
mod retrieval;
mod roots;
mod ruby_alias;
mod ruby_delegate;
mod sections;
mod selector;
mod settings;
mod siblings;
mod slicing;
mod stateflow;
pub(super) mod terminal;
pub(super) mod trace;
pub(super) mod types;
mod upstream;
pub(super) mod values;
mod within;
use super::{
    cache, early_ranker::EarlyRankResult, related, search_tokens::count_block_tokens, support,
    SearchOptions,
};
use crate::language::{factory::get_language_impl, get_or_parse_tree_pooled, is_test_file};
use crate::models::{ContextRole, SearchResult};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tree_sitter::Node;

pub(super) fn bare_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 256 && name.chars().all(|c| c.is_alphanumeric() || c == '_')
}

fn numbered_name(name: &str) -> bool {
    bare_name(name)
        && name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name.bytes().any(|b| b.is_ascii_digit())
}

pub(super) fn bare_compound(name: &str) -> bool {
    if !bare_name(name) {
        return false;
    }
    let mut count = 0;
    words(name, |_| count += 1);
    count >= 2
}

pub(super) fn compound(word: &str) -> bool {
    let word = word.trim_matches('_');
    word.len() >= 4
        && (word.contains('_')
            || word.as_bytes().windows(2).any(|p| {
                p[0].is_ascii_lowercase() && (p[1].is_ascii_uppercase() || p[1].is_ascii_digit())
            }))
}

const CANDIDATE_FILES: usize = 20;
pub(super) const FULL_LINES: usize = 45;
pub(super) const FULL_BYTES: usize = 5000;

// Split both camelCase and HTTPServer-style names, as well as snake_case.
// Keep identifiers whole for the exact-name bonus.
pub(super) fn words(text: &str, mut emit: impl FnMut(&str)) {
    for word in text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
    {
        let mut start = 0;
        let mut prev = ' ';
        let mut chars = word.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            if i > 0
                && c.is_uppercase()
                && (prev.is_lowercase()
                    || prev.is_numeric()
                    || (i - start > prev.len_utf8()
                        && chars.peek().is_some_and(|(_, next)| next.is_lowercase())))
            {
                emit(&word[start..i]);
                start = i;
            }
            prev = c;
        }
        emit(&word[start..]);
    }
}

pub(super) fn term(word: &str) -> String {
    crate::ranking::get_stemmer()
        .stem(&word.to_lowercase())
        .into_owned()
}

// Every distinct stem needs one bit in the evidence mask.
const MAX_TERMS: usize = u16::BITS as usize;

pub(super) fn term_mask(text: &str, terms: &[String]) -> u16 {
    let mut bits = 0;
    words(text, |word| {
        let stem = term(word);
        if let Some(i) = terms.iter().position(|t| t == &stem) {
            bits |= 1 << i;
        }
    });
    bits
}

// Close vocabulary matches give partial credit. They never add files to the
// lexical candidate set and cannot satisfy a literal identifier lookup.
const RELATED: &[&[&str]] = &[
    &["find", "lookup", "search", "locate"],
    &["get", "fetch", "read", "load"],
    &["set", "configure", "update"],
    &["build", "create", "make", "generate"],
    &["merge", "combine", "join"],
    &[
        "check", "verify", "validate", "test", "detect", "inspect", "scan",
    ],
    &["calculate", "compute", "estimate", "computation"],
    &["delete", "remove", "clear", "cleanup"],
    &["expire", "stale", "outdated"],
    &["convert", "transform", "turn"],
    &["parse", "decode"],
    &["encode", "serialize"],
    &["split", "break", "broken", "splitter"],
    &["write", "writable", "put"],
    &["read", "readable"],
    &["argument", "arg", "parameter", "param"],
    &["command", "cli"],
    &["configuration", "configure", "config"],
    &["directory", "dir", "folder"],
    &["dictionary", "dict", "vocabulary", "vocab"],
    &["package", "dependency", "dep"],
    &["limit", "budget", "quota"],
    &["hash", "digest", "checksum"],
    &["redirect", "redirection"],
    &["integer", "int"],
    &["string", "str"],
    &["length", "len"],
    &["normalize", "normalization"],
    &["summary", "summarize", "summarizer"],
    &["active", "activity"],
    &["upward", "up", "parent"],
    &["downward", "down", "child"],
    &["infinity", "infinite"],
    &["combine", "concatenate", "concat", "append"],
];

#[derive(Clone)]
pub(super) struct Intent {
    pub(super) terms: Vec<String>,
    related: HashMap<String, usize>,
    identifier: Option<String>,
    forced: bool,
    pub(super) question: bool,
    plain_name: bool,
    actions: HashSet<String>,
}

// A caller question names the callee, not its declaration. Scan for
// this identifier only, but rank the hits with the full question so
// qualifiers still count. Keep query syntax and ambiguous names literal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CallerRequest {
    pub name: String,
    pub followup: bool,
    pub conditions: Option<std::sync::Arc<super::search_output::usage::Conditions>>,
    pub owner: Option<String>,
}

pub(super) fn usage_subject(query: &str) -> Option<CallerRequest> {
    let query = query.trim();
    if query.len() > 512 {
        return None;
    }
    // An explicit target can be a single word. The remaining bare words
    // rank callers, never expand the scan or consume filter syntax.
    if let Some(rest) = query.strip_prefix("caller:") {
        let mut words = rest.split_whitespace();
        let name = words.next()?;
        if rest.starts_with(name)
            && name.starts_with(|c: char| c == '_' || c.is_alphabetic())
            && name.chars().any(char::is_alphabetic)
            && std::iter::once(name).chain(words.clone()).all(|w| {
                w.chars().all(|c| c == '_' || c.is_alphanumeric())
                    && !matches!(w.to_ascii_lowercase().as_str(), "and" | "or" | "not")
            })
        {
            return Some(CallerRequest {
                name: name.to_owned(),
                followup: true,
                conditions: None,
                owner: words
                    .next()
                    .filter(|_| words.next().is_none())
                    .map(str::to_owned),
            });
        }
        return None;
    }
    let text = query.strip_suffix('?').unwrap_or(query);
    // A prefatory condition and a follow-up can qualify the same call.
    // Only narrow the scan if there's one unambiguous caller clause.
    // Ranking still sees the full query.
    let (focus, detail) = match text.split_once('?') {
        Some((first, rest)) => {
            let rest = rest.strip_prefix(char::is_whitespace)?.trim();
            let tail = rest.strip_suffix('.').unwrap_or(rest);
            // Require a reference back to the call or a conditional
            // outcome. "How does shutdown work?" could be a new target.
            if !caller_context(tail) || !same_call(tail) {
                return None;
            }
            (first, true)
        }
        None => (text, false),
    };
    let mut request = caller_clause(focus).or_else(|| {
        let (lead, question) = focus.rsplit_once([',', '.'])?;
        let question = question.strip_prefix(char::is_whitespace)?;
        let mut words = lead.split_whitespace();
        let first = words.next()?.to_ascii_lowercase();
        // A bare qualifier such as "In config" could be a second operand.
        words.nth(1)?;
        if !matches!(
            first.as_str(),
            "when" | "if" | "once" | "after" | "before" | "during" | "while" | "in" | "on" | "for"
        ) || !caller_context(lead)
        {
            return None;
        }
        caller_clause(question)
    })?;
    request.followup |= detail;
    Some(request)
}

fn same_call(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let mut words = lower.split_whitespace();
    let Some(first) = words.next() else {
        return false;
    };
    if !question_word(first)
        && !matches!(
            first,
            "do" | "does" | "is" | "are" | "can" | "will" | "should"
        )
    {
        return false;
    }
    if first == "what"
        && words.clone().next() == Some("happens")
        && matches!(words.clone().nth(1), None | Some("if" | "when" | "next"))
    {
        return true;
    }
    words.any(|word| {
        matches!(
            word.trim_end_matches(','),
            "it" | "they" | "this" | "that" | "its" | "their"
        )
    })
}

fn restrictive(word: &str) -> bool {
    matches!(
        word.to_ascii_lowercase().as_str(),
        "no" | "not" | "without" | "except" | "instead" | "only" | "exclude" | "excluding"
    )
}

fn instruction(word: &str) -> bool {
    matches!(
        word.to_ascii_lowercase().as_str(),
        "compare" | "contrast" | "explain" | "describe"
    )
}

fn question_word(word: &str) -> bool {
    matches!(
        word,
        "who" | "where" | "what" | "which" | "when" | "how" | "why"
    )
}

// Reject explicit syntax, additional identifiers and independent
// call requests, including single-word targets such as "calls parse".
fn caller_context(text: &str) -> bool {
    text.split_whitespace().all(|word| {
        let word = word.strip_suffix(',').unwrap_or(word);
        !matches!(
            word.to_ascii_lowercase().as_str(),
            "and"
                | "or"
                | "not"
                | "calls"
                | "call"
                | "callers"
                | "uses"
                | "use"
                | "invokes"
                | "invoke"
                | "references"
                | "called"
                | "invoked"
                | "referenced"
                | "used"
        ) && word.split(['\'', '’']).all(|part| {
            !part.is_empty() && part.chars().all(char::is_alphabetic) && !bare_compound(part)
        })
    })
}

fn caller_clause(text: &str) -> Option<CallerRequest> {
    let mut words = text.split_whitespace();
    let first = words.next()?.to_ascii_lowercase();
    // Purpose and behavior questions ("what happens when ... calls X",
    // "what is X used for") still need the implementation.
    let caller = match first.as_str() {
        "who" | "which" | "where" => true,
        "how" | "why" | "what"
            if words
                .clone()
                .take(4)
                .any(|token| token.eq_ignore_ascii_case("callers")) =>
        {
            true
        }
        "what" => words.clone().next().is_some_and(|w| {
            matches!(
                w.to_ascii_lowercase().as_str(),
                "calls" | "uses" | "invokes" | "references"
            )
        }),
        _ => false,
    };
    if !caller {
        return None;
    }
    // A follow-up question about the same call can contain more
    // conjunctions. Still validate the entire tail for syntax and
    // additional identifiers. A bare "and operand" stays Boolean.
    let mut followup = matches!(first.as_str(), "how" | "why");
    let mut before = String::new();
    let mut prev = first;
    let mut subject = None;
    while let Some(token) = words.next() {
        let word = token.strip_suffix(',').unwrap_or(token);
        let name = word.strip_suffix("()").unwrap_or(word);
        if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || c == '_') {
            if followup
                && word.split_once(['\'', '’']).is_some_and(|(a, b)| {
                    !a.is_empty()
                        && !b.is_empty()
                        && a.chars().chain(b.chars()).all(char::is_alphabetic)
                })
            {
                continue;
            }
            return None;
        }
        let lower = name.to_ascii_lowercase();
        match lower.as_str() {
            "and" if token == "and" && subject.is_some() => {
                let mut tail = words.clone();
                let next = tail.next()?.to_ascii_lowercase();
                let auxiliary = match next.as_str() {
                    "can't" | "can’t" => "can",
                    _ => next
                        .strip_suffix("n't")
                        .or_else(|| next.strip_suffix("n’t"))
                        .unwrap_or(&next),
                };
                let more = tail.next().is_some();
                if !question_word(&next)
                    && !(more
                        && matches!(
                            auxiliary,
                            "does" | "do" | "did" | "can" | "is" | "are" | "will" | "should"
                        ))
                {
                    return None;
                }
                followup |= more;
            }
            "or" | "not" | "and" => return None,
            _ if compound(name) && bare_compound(name) => {
                let direct = matches!(
                    prev.as_str(),
                    "calls" | "call" | "uses" | "use" | "references" | "invokes" | "invoke"
                );
                let indirect = matches!(
                    (before.as_str(), prev.as_str()),
                    ("call" | "calls" | "reference" | "references", "to")
                        | (
                            "caller"
                                | "callers"
                                | "usage"
                                | "usages"
                                | "use"
                                | "uses"
                                | "invocation"
                                | "invocations",
                            "of"
                        )
                );
                let passive = matches!(prev.as_str(), "is" | "are" | "was" | "were")
                    && words.clone().next().is_some_and(|w| {
                        matches!(
                            w.trim_end_matches(',').to_ascii_lowercase().as_str(),
                            "called" | "used" | "invoked" | "referenced"
                        )
                    });
                if !(direct || passive || indirect) || subject.replace(name).is_some() {
                    return None;
                }
            }
            _ if name != word => return None,
            _ => {}
        }
        before = prev;
        prev = lower;
    }
    Some(CallerRequest {
        name: subject?.to_owned(),
        conditions: None,
        owner: None,
        followup,
    })
}

// The caller and callee may already be supplied, as in "When X calls
// Y, what happens?" Only classify the remaining question in that case.
// Retrieval still uses the original text, including both names.
fn after_supplied_call(text: &str) -> Option<&str> {
    if !text.contains("calls") && !text.contains("uses") {
        return None;
    }
    let first = text.split_whitespace().next()?;
    let conditional = matches!(first, "when" | "if" | "while" | "after" | "before");
    if !conditional
        && (question_word(first)
            || instruction(first)
            || matches!(
                first,
                "show" | "find" | "list" | "give" | "locate" | "search" | "identify"
            ))
    {
        return None;
    }
    let (setup, ask) = if conditional {
        text.split_once(',')?
    } else {
        text.split_once(". ")?
    };
    let mut words = setup
        .split_whitespace()
        .skip(usize::from(conditional))
        .peekable();
    let mut subject = false;
    let mut supplied = false;
    while let Some(word) = words.next() {
        if word.contains('?')
            || question_word(word)
            || matches!(
                word,
                "callers" | "usages" | "references" | "examples" | "imports" | "called"
            )
        {
            return None;
        }
        if matches!(word, "uses" | "calls") {
            // Noun phrases such as "trace calls to X" still request uses.
            if !subject || matches!(words.peek(), None | Some(&"of" | &"to" | &"for" | &"in")) {
                return None;
            }
            supplied = true;
        }
        subject = !matches!(word, "all" | "the" | "of" | "and" | "or");
    }
    // A second request can ask for additional call sites even with a
    // caller already supplied. Keep that lookup on the original path.
    if ask.split_whitespace().any(|w| {
        matches!(
            w.trim_matches([',', '?', '.']),
            "call" | "use" | "invoke" | "invokes" | "callsite" | "callsites" | "who" | "where"
        )
    }) {
        return None;
    }
    let mut tail = ask.split_whitespace();
    let outcome = match tail.next()? {
        "what" | "how" | "why" | "when" | "if" | "does" | "do" | "can" | "is" | "are" | "will"
        | "would" | "should" | "could" => true,
        "under" | "in" => tail.next() == Some("what"),
        _ => false,
    };
    (supplied && outcome).then_some(ask.trim_start())
}

// Distinguish requests for callers and references from prose describing a
// condition or a sequence of operations. Only prose gets these exceptions.
pub(super) fn asks_for_usage(query: &str, question: bool) -> bool {
    let text = query.to_ascii_lowercase();
    if text.starts_with("list ") || text.split_whitespace().count() < 3 {
        return true;
    }
    let text = if question {
        after_supplied_call(&text).unwrap_or(&text)
    } else {
        &text
    };
    let mut words = text
        .split_whitespace()
        .map(|w| w.trim_matches([',', '?']))
        .peekable();
    let mut previous = "";
    let mut before_previous = "";
    let mut subquestion = false;
    while let Some(word) = words.next() {
        // Distinguish "which function uses X" from an operation followed
        // by a question about the fate of one of its inputs.
        if matches!(word, "what" | "which") {
            subquestion = question && (previous == "and" || text.starts_with("when "));
        }
        let usage = match word {
            // "when two references overlap" describes data. Keep
            // requests like "what has two references to X?" lexical.
            "references"
                if question
                    && matches!(before_previous, "when" | "if" | "while")
                    && !text.split_whitespace().any(|w| {
                        matches!(
                            w.trim_matches([',', '?', '.']),
                            "who" | "where" | "which" | "list" | "show" | "find" | "locate"
                        )
                    })
                    && (previous.parse::<usize>().is_ok()
                        || matches!(previous, "two" | "both" | "multiple" | "several")) =>
            {
                false
            }
            "uses" => {
                let mut object = words.clone();
                let input = match object.next() {
                    Some("it" | "them") => true,
                    Some("the" | "its" | "this") => object
                        .take(2)
                        .any(|noun| matches!(noun, "argument" | "parameter" | "input")),
                    _ => false,
                };
                !(subquestion && input)
            }
            "usage" | "usages" | "callers" | "examples" | "imports" | "throughout" => true,
            "all" => !question,
            "calls" => {
                !question || !(previous == "of" || matches!(words.peek(), Some(&"and" | &"or")))
            }
            "called" => {
                // Only a delimited name in a declarative preamble, as in
                // "I have an item called blue. What happens ...?". Leave
                // "is a method called before X?" on the usage path.
                let introduces_name = question
                    && matches!(before_previous, "a" | "an")
                    && text.split_once(" called ").is_some_and(|(prefix, rest)| {
                        !prefix.contains('?')
                            && !rest.contains(" called ")
                            && rest
                                .split_whitespace()
                                .next()
                                .is_some_and(|name| name.ends_with([',', '.']) && name.len() > 1)
                            && rest.contains(". ")
                    })
                    && !text
                        .split_whitespace()
                        .any(|w| matches!(w, "who" | "where"));
                let condition = question
                    && matches!(previous, "when" | "if")
                    && words.peek() == Some(&"with")
                    && !text
                        .split_whitespace()
                        .any(|w| matches!(w.trim_matches([',', '?']), "who" | "where"));
                !introduces_name
                    && !condition
                    && (!question
                        || previous != "be"
                        || matches!(words.peek(), None | Some(&"by" | &"in" | &"from")))
            }
            "every" => !question || !matches!(previous, "if" | "when" | "and" | "unless"),
            // A final plural noun in "how does ... handle ... references?"
            // has no object, unlike a request to find references to a symbol.
            "references" => {
                !question
                    || !(previous.ends_with("ed")
                        || words.peek().is_none() && text.starts_with("how does "))
            }
            _ => false,
        };
        if usage {
            return true;
        }
        before_previous = previous;
        previous = word;
    }
    false
}

impl Intent {
    pub(super) fn bare_lookup(&self) -> bool {
        self.identifier.is_some() && !self.question && !self.forced
    }

    /// Only a symbol explicitly marked in a question needs an additional
    /// content check. Bare identifiers already have their own shortlist.
    pub(super) fn question_symbol(&self) -> Option<&str> {
        self.identifier.as_deref().filter(|_| self.question)
    }

    // An explicit call or a quoted symbol in a question is a stronger
    // definition anchor than incidental prose. Keep the full expression
    // for lexical matching and fall back to it if no definition qualifies.
    fn symbol_anchor(raw: &str, question: bool) -> Option<&str> {
        if !raw.contains(['"', '(']) || raw.len() > 2048 {
            return None;
        }
        let prose = raw.contains(char::is_whitespace);
        if prose && (!question || asks_for_usage(raw, true)) {
            return None;
        }
        let mut anchor = None;
        for word in raw.split_whitespace() {
            let word = if prose {
                word.trim_end_matches(['?', ','])
            } else {
                word
            };
            let uncalled = word.strip_suffix("()");
            let token = uncalled.unwrap_or(word);
            let quoted = token.strip_prefix('"').and_then(|s| s.strip_suffix('"'));
            let name = quoted.unwrap_or(token);
            if name.is_empty()
                || !name.chars().all(|c| c.is_alphanumeric() || c == '_')
                || matches!(name, "AND" | "OR" | "NOT")
            {
                return None;
            }
            if uncalled.is_some() || (prose && quoted.is_some()) {
                // A quoted word can also be a literal value in a comparison.
                if uncalled.is_none() && !compound(name) {
                    return None;
                }
                if anchor.is_some() || super::filters::is_filename_like(name) {
                    return None;
                }
                anchor = Some(name);
            } else if prose
                && matches!(
                    name.to_ascii_lowercase().as_str(),
                    "where"
                        | "who"
                        | "or"
                        | "used"
                        | "referenced"
                        | "invoke"
                        | "invokes"
                        | "invoked"
                        | "consumed"
                        | "import"
                        | "imported"
                        | "tested"
                )
            {
                return None;
            }
        }
        anchor
    }

    pub(super) fn parse(options: &SearchOptions<'_>) -> (Option<Self>, Option<String>) {
        let [query] = options.queries else {
            return (None, None);
        };
        // Resolve qualified names before the lexical field parser sees a colon.
        if query.contains(['.', ':']) {
            if let Some((intent, text)) = Self::member_question(options).or_else(|| {
                query.find("::")?;
                Self::example(options)
            }) {
                return (Some(intent), Some(text));
            }
        }
        if let Some(intent) = Self::detect(options) {
            return (Some(intent), None);
        }
        match Self::inline_question(options, query.trim())
            .or_else(|| Self::code_question(options, query.trim()))
            .or_else(|| examples::question(options, query.trim()))
        {
            Some((intent, text)) => (Some(intent), Some(text)),
            None => (None, None),
        }
    }

    // Agents frequently paste short Markdown code spans into questions.
    // Keep their names as prose operands, so other words still guide
    // ranking. Refuse filters, compound expressions and broken delimiters.
    fn code_question(options: &SearchOptions<'_>, text: &str) -> Option<(Self, String)> {
        if options.reranker != "bm25"
            || options.no_merge
            || options.dry_run
            || text.len() > 2048
            || !text.ends_with('?')
            || !text.contains('`')
            || text.split_whitespace().count() < 5
        {
            return None;
        }
        let clean = Self::inline_examples(text)?;
        let mut intent = Self::detect(&SearchOptions {
            queries: std::slice::from_ref(&clean),
            ..*options
        })?;
        if !intent.question || intent.identifier.is_some() {
            return None;
        }
        let mut words = clean.split_whitespace();
        let opener = words.next()?.to_ascii_lowercase();
        let verb = words.next()?;
        // Keep requests for call sites on the ordinary search path.
        // A plural subject takes "call" rather than "calls".
        if clean
            .split_whitespace()
            .any(|w| matches!(w.to_ascii_lowercase().as_str(), "who" | "where"))
            || matches!(opener.as_str(), "which" | "what")
                && !verb.eq_ignore_ascii_case("does")
                && clean.split_whitespace().any(|w| {
                    matches!(
                        w.to_ascii_lowercase().as_str(),
                        "call" | "use" | "invoke" | "invokes" | "reference" | "import"
                    )
                })
        {
            return None;
        }
        // A named subject takes priority over helpers that happen to
        // match several examples or argument names in the question.
        if matches!(opener.as_str(), "how" | "why" | "when" | "what")
            && verb.eq_ignore_ascii_case("does")
        {
            let subject = words.next()?;
            if pair::distinctive(subject) {
                intent.identifier = Some(subject.to_lowercase());
            }
        }
        Some((intent, clean))
    }

    fn inline_examples(text: &str) -> Option<String> {
        let mut pieces = text.split('`');
        let mut clean = pieces.next()?.to_owned();
        let mut operands = HashSet::new();
        while let Some(span) = pieces.next() {
            let rest = pieces.next()?;
            if clean.ends_with(|c: char| !c.is_whitespace())
                || rest.starts_with(|c: char| c.is_alphanumeric() || c == '_')
                || span.is_empty()
                || span.len() > 128
            {
                return None;
            }
            let name = span.strip_suffix("()").unwrap_or(span);
            if matches!(span, "." | ".." | "/" | "./" | "../") {
                clean.push(' ');
            } else if name.starts_with(|c: char| c.is_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_alphanumeric() || c == '_')
                && !matches!(name.to_ascii_uppercase().as_str(), "AND" | "OR" | "NOT")
            {
                operands.insert(name);
                clean.push_str(name);
            } else {
                return None;
            }
            clean.push_str(rest);
        }
        if !clean.split_whitespace().any(|s| {
            matches!(
                s.to_ascii_lowercase().as_str(),
                "how" | "what" | "when" | "which" | "why" | "does" | "can"
            )
        }) {
            return None;
        }
        // A lone marked subject can be a deliberate literal lookup. Only
        // reinterpret examples when there is another independent operand.
        if operands.len() < 2
            && !clean
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|w| !operands.contains(w) && pair::distinctive(w))
        {
            return None;
        }
        Some(clean)
    }

    // Lowercase conjunctions can eliminate the subject before ranking. An
    // incidental comment hit then suppresses the normal empty-result retry.
    // Accept only simple inline examples. Leave grouped terms, filters and
    // other query syntax intact for the ordinary detector to reject.
    fn inline_question(options: &SearchOptions<'_>, text: &str) -> Option<(Self, String)> {
        if text.len() > 2048
            || !text.ends_with('?')
            || !text.contains([';', '(', '['])
            || !text.split_whitespace().any(|w| {
                matches!(
                    w.to_ascii_lowercase().as_str(),
                    "what" | "when" | "which" | "how" | "why" | "does" | "can"
                )
            })
        {
            return None;
        }
        // Keep lowercase Boolean groups and explicit operators lexical.
        if text.split_whitespace().any(|word| {
            let word = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '_');
            matches!(word, "AND" | "OR" | "NOT")
                || word.eq_ignore_ascii_case("who")
                || word.eq_ignore_ascii_case("where")
        }) {
            return None;
        }
        static EXAMPLE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            // Keep calls with named arguments on the lexical path. They can
            // lead to compact parameter checks in a linked implementation.
            regex::Regex::new(concat!(
                r"(?:^|\s)\((\$?[\p{L}_]\w*\??)\)",
                r"|\([0-9]+\)",
                r"|\[\s*(?:-?[0-9]+|'-?[0-9]+')(?:\s*,\s*(?:-?[0-9]+|'-?[0-9]+'))*\s*\]",
                r"|;\s+"
            ))
            .unwrap()
        });
        let clean = EXAMPLE.replace_all(text, |m: &regex::Captures<'_>| {
            m[0].replace(['(', ')', '[', ']', ';', '?', '-', '$'], " ")
        });
        if clean == text {
            return None;
        }
        let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut intent = Self::detect(&SearchOptions {
            queries: std::slice::from_ref(&clean),
            ..*options
        })?;
        // A lone parenthesized name is an explicit subject. A comment
        // mentioning it cannot justify promoting the next declaration.
        let mut names = EXAMPLE.captures_iter(text).filter_map(|m| m.get(1));
        if let Some(name) = names.next() {
            // Parentheses can also enclose an aside. Do not treat a trailing
            // ordinary word or a second name as the subject of the question.
            let is_separator = |c: char| !c.is_alphanumeric() && c != '_';
            let other_symbol = text[..name.start()]
                .split(is_separator)
                .chain(text[name.end()..].split(is_separator))
                .any(compound);
            let name = name.as_str();
            if names.next().is_some()
                || other_symbol
                || (text.ends_with(")?") && !compound(name) && !name.contains(['$', '?']))
            {
                return None;
            }
            intent.identifier = Some(name.to_lowercase());
        }
        intent.question.then_some((intent, clean))
    }

    // Only on a genuine first-pass miss. Inline code can contain ordinary
    // punctuation that would otherwise be interpreted as query operators.
    // Keep the surrounding prose, filters and explicit syntax intact.
    pub(super) fn retry_example(options: &SearchOptions<'_>) -> Option<(Self, String)> {
        if let Some(existing) = Self::example(options) {
            return Some(existing);
        }
        let [q] = options.queries else { return None };
        if !q.contains('`')
            || !lexical::plain_question(q)
            || options.no_merge
            || options.dry_run
            || options.lsp
        {
            return None;
        }
        let mut clean = String::new();
        let mut parts = q.split('`');
        clean.push_str(parts.next()?);
        while let Some(span) = parts.next() {
            let tail = parts.next()?;
            if !clean.ends_with(char::is_whitespace)
                || tail.starts_with(|c: char| c.is_alphanumeric() || c == '_')
                || span.contains(':')
                || span
                    .split_whitespace()
                    .any(|w| w.starts_with(['-', '+']) || matches!(w, "AND" | "OR" | "NOT"))
            {
                return None;
            }
            clean.push_str(&span.replace(|c: char| !c.is_alphanumeric() && c != '_', " "));
            clean.push_str(tail);
        }
        Self::example(&SearchOptions {
            queries: std::slice::from_ref(&clean),
            ..*options
        })
    }

    // In a full question, examples like config.mode, foo(a, b), a[0] and
    // negative numbers often break lexical query parsing. Only fall back
    // on this interpretation when the usual intent detector declined.
    pub(super) fn example(options: &SearchOptions<'_>) -> Option<(Self, String)> {
        let [query] = options.queries else {
            return None;
        };
        let raw = query.trim();
        if options.reranker != "bm25"
            || options.exact
            || options.files_only
            || raw.len() > 2048
            || !(raw.ends_with('?') || raw.contains("::"))
            || raw.split_whitespace().count() < 8
            // Do not let the ordinary example parser strip an unmatched
            // delimiter or turn an inline signed constraint into prose.
            || raw.matches('`').count() % 2 != 0
            || raw.contains(['"', '|', '\\', '*', '!'])
            || raw.split_whitespace().any(|w| {
                let w = w.trim_matches('`');
                let token = w.trim_matches(|c: char| !c.is_alphanumeric() && c != '_');
                matches!(token, "AND" | "NOT" | "OR")
                    || w.starts_with('+')
                    || w.strip_prefix('-').is_some_and(|s| {
                        let number = s.trim_end_matches([',', '.', '?', ';', ']', ')']);
                        !number.starts_with(|c: char| c.is_ascii_digit())
                            || number.parse::<f64>().is_err()
                    })
                    || w.contains(':')
                        && w.split("::")
                            .any(|part| part.is_empty() || part.contains(':'))
                    || super::filters::is_filename_like(w.trim_end_matches(['.', ',', '?']))
            })
        {
            return None;
        }
        let words: Vec<_> = raw
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|w| !w.is_empty())
            .collect();
        if !words.iter().any(|w| {
            matches!(
                w.to_ascii_lowercase().as_str(),
                "what" | "when" | "which" | "how" | "why" | "where" | "does"
            )
        }) {
            return None;
        }
        let clean = format!("{}?", words.join(" "));
        let opts = SearchOptions {
            queries: std::slice::from_ref(&clean),
            ..*options
        };
        Self::detect(&opts)
            .filter(|intent| intent.question)
            .map(|intent| (intent, clean))
    }

    /// A bare qualified symbol requests one implementation. Only probe a
    /// type-shaped owner, leaving instance properties and filenames lexical.
    pub(super) fn member_lookup(
        options: &SearchOptions<'_>,
        outline: bool,
    ) -> Option<(Self, String)> {
        let [raw] = options.queries else {
            return None;
        };
        if options.reranker != "bm25"
            || options.no_merge
            || options.dry_run
            || options.exact
            || options.files_only
        {
            return None;
        }
        let query = raw.trim();
        if query.contains(char::is_whitespace)
            || !(query.starts_with(char::is_uppercase)
                || outline
                    && !options.lsp
                    && (query.contains("::")
                        || query
                            .trim_start_matches('_')
                            .starts_with(char::is_uppercase)))
        {
            return None;
        }
        let qualified::Member { token, scope, name } = qualified::member(query)?;
        if token != query {
            return None;
        }
        let clean = format!("{scope} {name}");
        let intent = Self::classify(
            &SearchOptions {
                queries: std::slice::from_ref(&clean),
                ..*options
            },
            true,
        )
        .unwrap_or_else(|| {
            // A short type or method can be a stop word in prose. Keep
            // both names for structural matching even in that case.
            Self {
                terms: vec![term(&scope.to_lowercase()), term(&name.to_lowercase())],
                identifier: None,
                question: true,
                plain_name: false,
                forced: false,
                related: HashMap::new(),
                actions: HashSet::new(),
            }
        });
        Some((intent, format!("{scope} {name}()")))
    }

    pub(super) fn member_question(options: &SearchOptions<'_>) -> Option<(Self, String)> {
        let [query] = options.queries else {
            return None;
        };
        let qualified::Member { token, scope, name } = qualified::member(query)?;
        let clean = query.replacen(token, &format!("{scope} {name}"), 1);
        let intent = Self::detect(&SearchOptions {
            queries: std::slice::from_ref(&clean),
            ..*options
        })?;
        if !intent.question || intent.identifier.is_some() {
            return None;
        }
        // The lexer keeps a call name intact, including spellings lost by
        // stemming (copy -> copi). Keep the original question as the key.
        let prose = query.replacen(token, &format!("{scope} {name}()"), 1);
        Some((intent, prose))
    }

    /// Stop-word removal can erase the subject while leaving incidental
    /// prose. Only recover the subject of a plain question, never a later
    /// argument, a filter or an operand in an explicit expression.
    pub(super) fn erased_subject(
        query: &str,
        existing: Option<&Self>,
        options: &SearchOptions<'_>,
    ) -> Option<(super::elastic_query::Expr, Self)> {
        if query.len() > 2048 {
            return None;
        }
        let text = query.strip_suffix('?').unwrap_or(query);
        let mut parts = text.split_whitespace();
        let first = parts.next()?.to_ascii_lowercase();
        if !question_word(&first) || first == "who" {
            return None;
        }
        // Skip only plain question scaffolding. A preceding searchable word
        // or identifier may itself be the subject.
        let token = loop {
            let word = parts.next()?;
            if word.contains(['_', '`']) || pair::distinctive(word) {
                break word;
            }
            if !pair::operand(word) || !super::tokenization::tokenize(word).is_empty() {
                return None;
            }
        };
        let name = token
            .strip_prefix('`')
            .and_then(|s| s.strip_suffix('`'))
            .unwrap_or(token);
        if !(pair::distinctive(name) || name.contains('_') && name.len() >= 3)
            || !pair::operand(name)
            || !super::tokenization::tokenize(name).is_empty()
            || !parts.clone().all(|s| pair::operand(s) || s == "call")
        {
            return None;
        }
        let literal = super::elastic_query::parse_query(name, true).ok()?;
        // Preserve the original terms and their positions, including any
        // conditions and receiver clues. Add missing symbol components last.
        let original = if token != name {
            let unquoted = query.replacen(token, name, 1);
            Self::detect(&SearchOptions {
                queries: std::slice::from_ref(&unquoted),
                ..*options
            })
        } else {
            existing.cloned()
        };
        let mut intent = original.unwrap_or_else(|| Self {
            terms: Vec::new(),
            identifier: None,
            question: true,
            forced: false,
            plain_name: false,
            related: HashMap::new(),
            actions: HashSet::new(),
        });
        for symbol in
            std::iter::once(name).chain(parts.filter(|s| pair::distinctive(s) || s.contains('_')))
        {
            words(symbol, |w| {
                let stem = term(w);
                if !intent.terms.contains(&stem) {
                    intent.terms.push(stem);
                }
            });
        }
        if intent.terms.is_empty() || intent.terms.len() > MAX_TERMS {
            return None;
        }
        intent.question = true;
        intent.identifier = Some(name.to_lowercase());
        Some((literal, intent))
    }

    /// A stem such as "empti" can find "emptiness" but not "is_empty".
    /// Keep that lexical match, while also letting the literal declaration
    /// enter the same filtered pool. Only bare identifier lists are eligible.
    pub(super) fn retain_spelling(
        mut ast: super::elastic_query::Expr,
        content: &str,
    ) -> super::elastic_query::Expr {
        use super::elastic_query::{parse_query, Expr};
        if !content.split_whitespace().all(pair::operand) {
            return ast;
        }
        for name in content.split_whitespace().filter(|s| pair::distinctive(s)) {
            let lower = name.to_lowercase();
            if !super::tokenization::tokenize(name)
                .iter()
                .any(|stem| !stem.is_empty() && lower.contains(stem))
            {
                if let Ok(literal) = parse_query(name, true) {
                    ast = Expr::Or(Box::new(ast), Box::new(literal));
                }
            }
        }
        ast
    }

    /// A scope operand limits the file inventory. It must not become an owner,
    /// a search term, or a reason to discard an implementation lookup.
    /// Inspect the original spelling because tokenization stems identifiers and
    /// simplification can erase the distinction between implicit and explicit OR.
    pub(super) fn scoped_identifiers(options: &SearchOptions<'_>) -> Option<String> {
        let [query] = options.queries else {
            return None;
        };
        if options.exact
            || options.lsp
            || options.no_merge
            || options.dry_run
            || options.files_only
            || options.reranker != "bm25"
            || query.contains(['"', '(', ')', '|'])
        {
            return None;
        }
        let mut names = Vec::new();
        let mut filters = 0;
        let mut path_filter = false;
        let mut explicit_and = false;
        for (i, word) in query.split_whitespace().enumerate() {
            if i == 1 && word == "AND" {
                explicit_and = true;
                continue;
            }
            if let Some((key, value)) = word.split_once(':') {
                if !super::filters::is_filter_field(key)
                    || value.is_empty()
                    || value.starts_with(':')
                {
                    return None;
                }
                filters += 1;
                path_filter = matches!(
                    key.to_ascii_lowercase().as_str(),
                    "file" | "path" | "filename" | "dir" | "directory"
                );
            } else if pair::operand(word) {
                names.push(word);
            } else {
                return None;
            }
        }
        // "name AND dir:pkg" has just one content operand. It can carry
        // a declaration preview alongside uses. A Boolean expression over
        // content or multiple filters must keep its lexical semantics.
        if explicit_and {
            return (filters == 1 && path_filter && names.len() == 1).then(|| names[0].to_owned());
        }
        if filters == 0 || !names.iter().any(|name| pair::distinctive(name)) {
            return None;
        }
        Some(names.join(" "))
    }

    pub(super) fn pair(options: &SearchOptions<'_>) -> Option<Self> {
        let [query] = options.queries else {
            return None;
        };
        if options.no_merge || options.dry_run || options.reranker != "bm25" {
            return None;
        }
        pair::names(query)?;
        Self::classify(options, true)
    }

    pub(super) fn detect(options: &SearchOptions<'_>) -> Option<Self> {
        Self::classify(options, false)
    }

    fn classify(options: &SearchOptions<'_>, bare_pair: bool) -> Option<Self> {
        Self::classify_with_common(options, bare_pair, None)
    }

    fn classify_with_common(
        options: &SearchOptions<'_>,
        bare_pair: bool,
        common: Option<&str>,
    ) -> Option<Self> {
        if options.files_only
            || options.exact
            || options.queries.len() != 1
            || !matches!(options.reranker, "bm25" | "definitions")
        {
            return None;
        }
        let forced = options.reranker == "definitions";
        let raw = options.queries[0].trim();
        let q = raw
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(raw);
        let q = if q.contains(char::is_whitespace) && raw == q {
            q.strip_suffix('?').unwrap_or(q)
        } else {
            q
        };
        let single = !q.contains(char::is_whitespace);
        // Lowercase conjunctions within a complete question are prose. Keep
        // explicit operators, filters and ordinary Boolean searches unchanged.
        // A trailing question mark is sufficient for prose regardless of
        // word order. Still exclude explicit operators and filters below.
        let interrogative = |word: &str| {
            matches!(
                word.to_ascii_lowercase().as_str(),
                "where" | "how" | "why" | "when" | "which" | "what" | "does" | "can" | "is"
            )
        };
        // An additional instruction after the question must not turn a
        // named API into a quoted lexical restriction. Keep free-form
        // descriptions without an identifier on their existing path.
        let followed_question = raw.split_once('?').is_some_and(|(before, after)| {
            after.starts_with(char::is_whitespace)
                && before.split_whitespace().any(interrogative)
                // Quoted data can look like identifiers. Only extend the
                // question path for unquoted prose, including contractions.
                && !raw.split_whitespace().any(|word| word.starts_with(['\'', '‘']))
                && raw
                    .split(|c: char| !c.is_alphanumeric() && c != '_')
                    .any(pair::distinctive)
        });
        // Imperative requests use the same prose rules as questions.
        // Keep explicit filters, operators and caller searches lexical.
        let instruction = instruction(raw.split_whitespace().next()?)
            && !raw.split_whitespace().any(restrictive)
            && !matches!(raw.split_whitespace().nth(1), Some("and" | "or" | "not"))
            && raw
                .trim_end_matches(['.', '?'])
                .chars()
                .all(|c| c.is_alphanumeric() || c.is_whitespace() || matches!(c, '_' | ','))
            && raw.split_whitespace().any(|w| {
                matches!(
                    w,
                    "and" | "versus" | "vs" | "with" | "between" | "how" | "what"
                )
            });
        let question = bare_pair
            || raw.split_whitespace().count() >= 4
                && (raw.ends_with('?')
                    || followed_question
                    || instruction
                    || interrogative(raw.split_whitespace().next()?));
        let q = if question && (followed_question || instruction) {
            q.strip_suffix('.').unwrap_or(q)
        } else {
            q
        };
        if let Some(name) = Self::symbol_anchor(raw, question) {
            let symbol = name.to_owned();
            let mut intent = Self::detect(&SearchOptions {
                queries: std::slice::from_ref(&symbol),
                ..*options
            })?;
            intent.question = question;
            return Some(intent);
        }
        // Keep explicit exclusions and glob-like forms out of prose.
        // An internal hyphen joins words, and another question can follow
        // a sentence-ending question mark.
        let internal_punctuation = question
            && q.char_indices().all(|(i, c)| match c {
                '-' => {
                    q[..i]
                        .chars()
                        .next_back()
                        .is_some_and(char::is_alphanumeric)
                        && q[i + 1..].chars().next().is_some_and(char::is_alphanumeric)
                }
                '.' if q.as_bytes()[..i].last().is_some_and(u8::is_ascii_digit)
                    && q.as_bytes().get(i + 1).is_some_and(u8::is_ascii_digit) =>
                {
                    true
                }
                '.' | '?' => {
                    q[..i]
                        .chars()
                        .next_back()
                        .is_some_and(char::is_alphanumeric)
                        && q[i + 1..].starts_with(char::is_whitespace)
                }
                _ => true,
            });
        let plain_name = !forced
            && single
            && q == raw
            && q.len() >= 6
            && q.chars().all(|c| c.is_ascii_lowercase());
        let identifier = single
            && (forced
                || plain_name
                || q.contains('_')
                // Splitting a copied name into terms can drop a numeric
                // suffix. Require a live declaration of the full spelling
                // before replacing the ordinary lexical result.
                || (raw == q && numbered_name(q))
                || q.chars().any(char::is_lowercase) && q.chars().any(char::is_uppercase));
        // Explicit query syntax, phrases and usage questions keep the lexical pipeline.
        if (raw.starts_with('"') && !identifier)
            || q.contains(|c: char| {
                !c.is_alphanumeric()
                    && !c.is_whitespace()
                    && c != '_'
                    && !(internal_punctuation && matches!(c, '-' | '?' | '.'))
                    && !(question && matches!(c, ',' | '\'' | '’'))
            })
            || q.split_whitespace().any(|w| {
                matches!(w.to_ascii_uppercase().as_str(), "AND" | "OR" | "NOT")
                    && !(question && matches!(w, "and" | "or" | "not"))
            })
            || !bare_pair && !forced && !identifier && asks_for_usage(q, question)
        {
            return None;
        }
        let (mut terms, actions) = Self::query_terms(q, question);
        // Only co_declared supplies a common name. Keep the ordinary
        // minimum term count for questions and qualified lookups.
        if let Some(word) = common.filter(|_| terms.len() == 1) {
            let key = term(&word.to_lowercase());
            if terms[0] != key {
                terms.push(key);
            }
        }
        // A long natural-language question should still benefit from definition
        // selection. Keep both the subject and the final condition within the
        // fixed mask. The lexical pass still searches the entire question.
        if question && terms.len() > MAX_TERMS {
            terms.retain(|w| {
                !matches!(
                    w.as_str(),
                    "has"
                        | "have"
                        | "been"
                        | "alreadi"
                        | "would"
                        | "should"
                        | "could"
                        | "other"
                        | "their"
                        | "there"
                )
            });
            if terms.len() > MAX_TERMS {
                if followed_question && !raw.ends_with('?') {
                    Self::prefer_question(&mut terms, q);
                }
                if terms.len() > MAX_TERMS {
                    terms.drain(MAX_TERMS / 2..terms.len() - MAX_TERMS / 2);
                }
            }
        }
        if terms.is_empty()
            || terms.len() > MAX_TERMS
            || (!forced && !identifier && terms.len() < 2)
        {
            return None;
        }
        let mut related = HashMap::new();
        if !identifier {
            for group in RELATED {
                let forms: Vec<_> = group.iter().map(|w| term(w)).collect();
                if let Some(i) = terms.iter().position(|t| forms.contains(t)) {
                    related.extend(forms.into_iter().map(|t| (t, i)));
                }
            }
        }
        Some(Self {
            related,
            terms,
            identifier: identifier.then(|| q.to_lowercase()),
            forced,
            question,
            plain_name,
            actions,
        })
    }

    // When both the introduction and the final instruction compete for
    // the mask, keep the intervening questions. Rank the entire request
    // as before if the only API name is in the setup or the follow-up.
    fn prefer_question(terms: &mut Vec<String>, query: &str) {
        let mut focus = HashSet::new();
        let mut named = false;
        let Some((questions, _)) = query.rsplit_once('?') else {
            return;
        };
        for (index, sentence) in questions.split('?').enumerate() {
            let start = sentence
                .rmatch_indices('.')
                .find(|(i, _)| sentence[i + 1..].starts_with(char::is_whitespace));
            if index == 0 && start.is_none() {
                return;
            }
            let text = start.map_or(sentence, |(i, _)| &sentence[i + 1..]);
            named |= roots::words_of(text).into_iter().any(pair::distinctive);
            focus.extend(Self::query_terms(text, true).0);
        }
        if !named {
            return;
        }
        let count = terms.iter().filter(|t| focus.contains(*t)).count();
        if count >= MAX_TERMS {
            terms.retain(|t| focus.contains(t));
            return;
        }
        // Fill spare slots from both ends, preserving adjacency order.
        let first = (MAX_TERMS - count).div_ceil(2);
        let last = first + terms.len() - MAX_TERMS;
        let mut index = 0;
        terms.retain(|t| {
            if focus.contains(t) {
                return true;
            }
            index += 1;
            index <= first || index > last
        });
    }

    // Only recompute the original stems on an otherwise rejected direct
    // match. An exactly full mask or a stop word alone is insufficient.
    fn clipped_name(&self, query: &str, name: &str) -> bool {
        if self.terms.len() != MAX_TERMS {
            return false;
        }
        let (all, _) = Self::query_terms(query, true);
        all.len() > MAX_TERMS
            && Self::query_terms(name, true)
                .0
                .iter()
                .any(|t| all.contains(t) && !self.terms.contains(t))
    }

    fn query_terms(q: &str, question: bool) -> (Vec<String>, HashSet<String>) {
        let mut terms = Vec::new();
        let mut actions = HashSet::new();
        words(q, |w| {
            let w = w.to_lowercase();
            if question
                && matches!(
                    w.as_str(),
                    "or" | "not"
                        | "on"
                        | "do"
                        | "happens"
                        | "happen"
                        | "before"
                        | "after"
                        | "between"
                        | "different"
                        | "all"
                        | "versus"
                        | "instead"
                        | "then"
                        | "use"
                        | "during"
                        | "why"
                        | "across"
                )
            {
                return;
            }
            if w.len() > 1
                && !matches!(
                    w.as_str(),
                    "as" | "to"
                        | "in"
                        | "up"
                        | "using"
                        | "for"
                        | "of"
                        | "the"
                        | "and"
                        | "with"
                        | "is"
                        | "how"
                        | "where"
                        | "does"
                        | "what"
                        | "which"
                        | "are"
                        | "from"
                        | "that"
                        | "by"
                        | "into"
                        | "if"
                        | "an"
                        | "it"
                        | "its"
                        | "can"
                        | "when"
                        | "while"
                        | "be"
                )
            {
                let mut normalized = term(&w);
                // Stemming a doubled final consonant can lose a short verb
                // entirely (e.g. adding -> ad, whereas the API says add).
                if question && normalized.len() <= 2 {
                    if let Some(base) = w.strip_suffix("ing").or_else(|| w.strip_suffix("ed")) {
                        if base.len() == 3
                            && base.starts_with(&normalized)
                            && base.as_bytes()[1] == base.as_bytes()[2]
                        {
                            normalized = base.to_owned();
                        }
                    }
                }
                if question && w.len() > 4 && (w.ends_with("ing") || w.ends_with("ed")) {
                    actions.insert(normalized.clone());
                }
                if !terms.contains(&normalized) {
                    terms.push(normalized);
                }
            }
        });

        // Standard stream names are lexical units. Matching "standard"
        // alone often selects a configuration method unrelated to I/O.
        if question {
            if let Some(i) = terms.iter().position(|t| t == "standard") {
                let stream = match terms.get(i + 1).map(String::as_str) {
                    Some("output") => Some("stdout"),
                    Some("input") => Some("stdin"),
                    Some("error") => Some("stderr"),
                    _ => None,
                };
                if let Some(name) = stream {
                    terms.splice(i..=i + 1, [name.to_owned()]);
                }
            }
        }
        (terms, actions)
    }
}

type SourceSnapshot = std::sync::OnceLock<Option<(String, tree_sitter::Tree)>>;

struct Candidate {
    fingerprint: Option<blake3::Hash>,
    snapshot: Arc<SourceSnapshot>,
    path: Arc<PathBuf>,
    name: String,
    runtime_row: Option<usize>,
    name_row: usize,
    name_column: usize,
    kind: String,
    signature: String,
    header_lines: usize,
    lines: (usize, usize),
    doc_start: usize,
    code: String,
    // Normalized term frequency per query term, not an index of the entire file.
    frequency: Vec<f64>,
    eligible: bool,
    name_hits: f64,
    pairs: usize,
    leading: f64,
    doc_hits: usize,
    docstring: Option<(usize, usize)>,
    branch_doc_hits: usize,
    distinguishes_cases: bool,
    doc_mask: u16,
    documented: bool,
    doc: String,
    owner: String,
    lexical_owner: bool,
    static_method: bool,
    owner_range: (usize, usize),
    scope_score: f64,
    scope_hits: usize,
    calls: Vec<(String, bool, usize)>,
    // Resolved target location and zero-based call offset, stable across re-ranking.
    links: Vec<(Arc<PathBuf>, usize, usize)>,
    direct: Vec<usize>,
    imported: Vec<usize>,
    linkable: bool,
    named_export: bool,
    steps: Vec<usize>,
    caller: Option<(Arc<PathBuf>, usize, Vec<usize>)>,
    test: bool,
    ambiguous: bool,
    exact_name: bool,
    name_len: usize,
    score: f64,
}

pub(super) fn function_name<'a>(node: Node<'a>) -> Option<Node<'a>> {
    match node.kind() {
        "function_item"
        | "function_declaration"
        | "function_definition"
        | "method_declaration"
        | "method_definition"
        | "method"
        | "singleton_method"
        | "constructor_declaration"
        | "generator_function_declaration"
        | "local_function_statement" => {
            if let Some(name) = node.child_by_field_name("name") {
                return Some(name);
            }
            crate::extract::symbol_finder::declarator_name(node)
        }
        "arrow_function" | "function_expression" => {
            let parent = node.parent()?;
            if matches!(
                parent.kind(),
                "field_definition" | "public_field_definition"
            ) && parent.child_by_field_name("value") == Some(node)
            {
                let name = parent
                    .child_by_field_name("name")
                    .or_else(|| parent.child_by_field_name("property"))?;
                return matches!(
                    name.kind(),
                    "property_identifier" | "private_property_identifier"
                )
                .then_some(name);
            }
            parent.child_by_field_name("name")
        }
        _ => None,
    }
}

// Module-level assignments and registrations can be the entire public
// implementation. They do not establish a bare name in the lexical scope.
fn module_property<'a>(node: Node<'a>, src: &str) -> Option<(Node<'a>, Node<'a>)> {
    // An anonymous assignment might be one of many prototype mutations.
    // Leave those to lexical search rather than picking one as an entry.
    if node.kind() != "function_expression" || node.child_by_field_name("name").is_none() {
        return None;
    }
    let (name, outer) = if let Some(binding) = property_initializer(node) {
        binding
    } else {
        // A named callback explicitly registered under its own literal key.
        let args = node.parent()?;
        let call = args.parent()?;
        let name = node.child_by_field_name("name")?;
        let key = node.prev_named_sibling()?;
        if args.kind() != "arguments"
            || call.kind() != "call_expression"
            || key.kind() != "string"
            || key.named_child_count() != 1
            || support::text(key.named_child(0)?, src) != support::text(name, src)
        {
            return None;
        }
        (name, call.parent()?)
    };
    (outer.kind() == "expression_statement"
        && outer.parent()?.kind() == "program"
        && !outer.has_error())
    .then_some((name, outer))
}

pub(super) fn property_initializer(node: Node<'_>) -> Option<(Node<'_>, Node<'_>)> {
    if node.kind() == "func_literal" {
        // Go wraps even a single initializer in an expression list. Never
        // infer correspondence across tuple assignments or anonymous callbacks.
        let values = node.parent()?;
        let binding = values.parent()?;
        if values.kind() != "expression_list"
            || values.named_child_count() != 1
            || binding.has_error()
        {
            return None;
        }
        let (name, outer) = match binding.kind() {
            "var_spec" if binding.child_by_field_name("value") == Some(values) => {
                let mut cursor = binding.walk();
                let mut names = binding.children_by_field_name("name", &mut cursor);
                let name = names.next()?;
                if names.next().is_some() {
                    return None;
                }
                let parent = binding.parent()?;
                (
                    name,
                    if parent.kind() == "var_declaration" && parent.named_child_count() == 1 {
                        parent
                    } else {
                        binding
                    },
                )
            }
            "short_var_declaration" if binding.child_by_field_name("right") == Some(values) => {
                let left = binding.child_by_field_name("left")?;
                if left.named_child_count() != 1 {
                    return None;
                }
                (left.named_child(0)?, binding)
            }
            _ => return None,
        };
        return (name.kind() == "identifier").then_some((name, outer));
    }
    if !matches!(node.kind(), "arrow_function" | "function_expression") {
        return None;
    }
    let parent = node.parent()?;
    if parent.has_error() {
        return None;
    }
    let (key, outer) = match parent.kind() {
        "field_definition" | "public_field_definition"
            if parent.child_by_field_name("value") == Some(node) =>
        {
            (
                parent
                    .child_by_field_name("property")
                    .or_else(|| parent.child_by_field_name("name"))?,
                parent,
            )
        }
        "pair" if parent.child_by_field_name("value") == Some(node) => {
            if parent.parent()?.parent()?.kind() == "arguments" {
                return None;
            }
            (parent.child_by_field_name("key")?, parent)
        }
        "assignment_expression" if parent.child_by_field_name("right") == Some(node) => {
            let statement = parent.parent()?;
            let member = parent.child_by_field_name("left")?;
            if statement.kind() != "expression_statement" || member.kind() != "member_expression" {
                return None;
            }
            (member.child_by_field_name("property")?, statement)
        }
        _ => return None,
    };
    (key.kind() == "property_identifier").then_some((key, outer))
}

fn wrapper(mut node: Node<'_>) -> Node<'_> {
    while let Some(parent) = node.parent() {
        if node.kind() == "arrow_function"
            && matches!(
                parent.kind(),
                "public_field_definition" | "field_definition"
            )
            && parent.child_by_field_name("value") == Some(node)
        {
            return parent;
        }
        if !matches!(
            parent.kind(),
            "decorated_definition"
                | "export_statement"
                | "variable_declarator"
                | "lexical_declaration"
                | "variable_declaration"
                | "template_declaration"
        ) {
            break;
        }
        if matches!(
            parent.kind(),
            "lexical_declaration" | "variable_declaration"
        ) && parent.named_child_count() > 1
        {
            break;
        }
        node = parent;
    }
    node
}

struct RankedFile<'a> {
    common_name: Option<&'a str>,
    matches: &'a super::early_ranker::FileMatchInfo,
    requested_names: &'a [&'a str],
}

fn candidates(
    file: &EarlyRankResult,
    intent: &Intent,
    allow_tests: bool,
    names: &[&str],
) -> Vec<Candidate> {
    let Ok(source) = std::fs::read_to_string(&file.path) else {
        return vec![];
    };
    collect_definitions(
        &file.path,
        &source,
        intent,
        allow_tests,
        Some(RankedFile {
            common_name: None,
            matches: &file.match_info,
            requested_names: names,
        }),
    )
}

fn candidates_in_source(
    file: &EarlyRankResult,
    source: &str,
    intent: &Intent,
    allow_tests: bool,
) -> Vec<Candidate> {
    collect_definitions(
        &file.path,
        source,
        intent,
        allow_tests,
        // Identifier searches and dependency lookups need externally
        // addressable declarations, never a function-local spelling.
        Some(RankedFile {
            common_name: None,
            matches: &file.match_info,
            requested_names: &[],
        }),
    )
}

fn leading_context<'t>(outer: Node<'t>, source: &str) -> (Node<'t>, String) {
    let start = outer.start_position().row + 1;
    let bytes = source.as_bytes();
    let mut first = outer;
    let mut doc = String::new();
    while let Some(prev) = first.prev_named_sibling() {
        let gap = if prev.kind() == "comment" && support::text(prev, source).starts_with("/**") {
            2
        } else {
            1
        };
        if !matches!(
            prev.kind(),
            "line_comment" | "block_comment" | "comment" | "attribute_item"
        ) || prev.end_position().row + gap < first.start_position().row
            || start > prev.start_position().row + 16
        {
            break;
        }
        let comment = prev.utf8_text(bytes).unwrap_or_default();
        doc.push_str(comment);
        doc.push('\n');
        first = prev;
    }
    (first, doc)
}

// A declaration used solely as supporting evidence need not contain a
// query term. Keep it out of the ranked pool and the document frequencies.
fn collect_definitions(
    path: &Path,
    source: &str,
    intent: &Intent,
    allow_tests: bool,
    lexical: Option<RankedFile<'_>>,
) -> Vec<Candidate> {
    collect_matching(path, source, intent, allow_tests, lexical, None)
}

fn collect_matching(
    path: &Path,
    source: &str,
    intent: &Intent,
    allow_tests: bool,
    lexical: Option<RankedFile<'_>>,
    member: Option<&str>,
) -> Vec<Candidate> {
    // A stub's ellipsis is a function body to the parser. It cannot be
    // ranked as a runtime implementation or displace one from the shortlist.
    if crate::language::extensions::declaration_stub(path) {
        return vec![];
    }
    let extension = crate::language::extensions::grammar(
        path.extension().and_then(|e| e.to_str()).unwrap_or(""),
    );
    let Some(lang) = get_language_impl(extension) else {
        return vec![];
    };
    let Ok(tree) = get_or_parse_tree_pooled(&path.to_string_lossy(), source, extension) else {
        return vec![];
    };
    if trace::enabled() {
        trace::emit("parsed", path);
    }
    let bytes = source.as_bytes();
    let path = Arc::new(path.to_owned());
    let snapshot = Arc::new(SourceSnapshot::new());
    let fingerprint = follow::fingerprint(source);
    let mut results = Vec::new();
    let test_file = is_test_file(&path);
    if !allow_tests && test_file {
        return results;
    }
    let mut stems = HashMap::new();
    let mut module_bindings = None;
    let mut class_writes = HashMap::new();
    let overload_imports = overloads::Imports::default();
    let properties = intent.question
        && !intent.forced
        && matches!(extension, "js" | "jsx" | "ts" | "tsx" | "go");
    // Each export proof examines the module for conflicting assignments.
    let mut export_checks = 0;
    let mut stack = match member {
        Some(name) => qualified::operands::nodes(tree.root_node(), source, name)
            .into_iter()
            .filter(|node| {
                // Direct identifier lookup must respect the same skipped
                // subtrees as the ordinary walk, including #if 0.
                let mut child = *node;
                while let Some(parent) = child.parent() {
                    if (!allow_tests && lang.is_test_node(&parent, bytes))
                        || (crate::language::tree_cache::inactive_branch(parent, source)
                            && parent.child_by_field_name("alternative") != Some(child))
                    {
                        return false;
                    }
                    child = parent;
                }
                true
            })
            .collect(),
        None => vec![tree.root_node()],
    };
    let mut cursor = tree.walk();
    while let Some(node) = stack.pop() {
        if !allow_tests && lang.is_test_node(&node, bytes) {
            continue;
        }
        if crate::language::tree_cache::inactive_branch(node, source) {
            stack.extend(node.child_by_field_name("alternative"));
            continue;
        }
        let property = if properties {
            property_initializer(node)
        } else if !intent.forced
            && !intent.question
            && intent.identifier.is_none()
            && matches!(extension, "js" | "jsx" | "ts" | "tsx" | "cjs" | "mjs")
        {
            module_property(node, source)
                .or_else(|| {
                    let (name, outer) = property_initializer(node)?;
                    let root = outer.parent()?;
                    if root.kind() != "program"
                        || root.descendant_count() > 40000
                        || !matches!(node.kind(), "arrow_function" | "function_expression")
                    {
                        return None;
                    }
                    let key = support::text(name, source);
                    if export_checks >= 8
                        || term_mask(key, &intent.terms) == 0
                        || !support::text(outer, source).starts_with("exports.")
                    {
                        return None;
                    }
                    export_checks += 1;
                    (related::commonjs::exported_member(root, source, key)? == node)
                        .then_some((name, outer))
                })
                .filter(|(name, _)| term_mask(support::text(*name, source), &intent.terms) != 0)
        } else {
            None
        };
        // Conditional bindings are evidence only. As with property initializers,
        // give them no bare function identity or inferred call edges.
        let property = property.or_else(|| {
            if properties && extension != "go" && intent.identifier.is_none() {
                bindings::decision(node, source, &intent.terms)
            } else {
                None
            }
        });
        let property = property
            .or_else(|| bindings::named_branch(node, source, lexical.as_ref()?.requested_names));
        // A returned module closure has a bare binding, but its
        // initializer is not a call site of the returned function.
        let closure = if !intent.forced
            && property.is_none()
            && node.kind() == "variable_declarator"
            && matches!(extension, "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs")
        {
            bindings::returned_closure(node, source, &intent.terms)
        } else {
            None
        };
        let initializer = property.or(closure);
        // TypeScript's public_field_definition uses the generic "name"
        // field, including for computed keys. Do not bypass the check above.
        if properties
            && property.is_none()
            && matches!(node.kind(), "arrow_function" | "function_expression")
            && node.parent().is_some_and(|p| {
                p.kind() == "public_field_definition"
                    && p.child_by_field_name("name")
                        .is_some_and(|n| n.kind() == "computed_property_name")
            })
        {
            continue;
        }
        // A damaged C++ declarator can absorb subsequent definitions
        // into its return type as well as its body. Visit all its children
        // once, even when the enclosing node has no usable name or body.
        let recover = matches!(extension, "h" | "hpp" | "hxx" | "cpp" | "cc" | "cxx")
            && node.kind() == "function_definition"
            && node.has_error();
        let Some(name) = initializer
            .map(|(key, _)| key)
            .or_else(|| function_name(node))
        else {
            stack.extend(node.named_children(&mut cursor));
            continue;
        };
        if recover && member.is_none() {
            stack.extend(node.named_children(&mut cursor));
        }
        let body_field = if node.kind() == "variable_declarator" {
            "value"
        } else {
            "body"
        };
        let Some(body) = node.child_by_field_name(body_field) else {
            continue;
        };
        if !intent.forced
            && (node.kind() == "constructor_declaration"
                || (matches!(extension, "cpp" | "cc" | "hpp" | "cxx")
                    && node.kind() == "function_definition"
                    && node.child_by_field_name("type").is_none()))
        {
            continue;
        }
        if member.is_none()
            && !recover
            && (intent.identifier.is_some() || intent.question && !test_file)
        {
            // A closure or factory may define the actual operation locally.
            stack.extend(body.named_children(&mut cursor));
        }
        let outer = initializer.map_or_else(|| wrapper(node), |(_, outer)| outer);
        let start = outer.start_position().row + 1;
        let end = outer.end_position().row + 1;
        let (first, mut doc) = leading_context(outer, source);
        let test = test_file || lang.is_test_node(&node, bytes);
        if test && !allow_tests {
            continue;
        }
        // Use every definition to estimate term rarity, but only return
        // definitions with a live match after filters and session exclusion.
        let eligible = lexical.as_ref().is_none_or(|file| {
            // Only a verified bare pair can request an exact name which
            // lexical filtering removed. Never reactivate arbitrary hits.
            file.common_name
                .is_some_and(|word| name.utf8_text(bytes).ok() == Some(word))
                || file.matches.content_matches.values().any(|numbers| {
                    let i = numbers.partition_point(|&n| n <= first.start_position().row);
                    numbers.get(i).is_some_and(|&n| n <= end)
                })
        });
        if extension == "py" {
            if let Some(string) = body
                .named_child(0)
                .and_then(|n| n.named_child(0))
                .filter(|n| n.kind() == "string")
            {
                doc.push_str(string.utf8_text(bytes).unwrap_or_default());
            }
        }
        let name_row = name.start_position().row;
        let name_column = name.start_position().column;
        let name = name.utf8_text(bytes).unwrap_or_default();
        if property.is_some() && extension == "go" && name == "_" {
            continue;
        }
        let code = outer.utf8_text(bytes).unwrap_or_default();
        let signature = source[outer.start_byte()..body.start_byte()].trim();
        let mut frequency = vec![0.0; intent.terms.len()];
        let mut name_len = 0;
        let mut name_hits = 0.;
        let mut pairs = 0;
        let mut leading = 0.;
        let mut doc_hits = 0;
        let mut doc_mask = 0;
        let mut prev = None;
        // BM25F-style field normalization. Repetition in a long caller saturates,
        // while a matching name counts independently of implementation length.
        for (k, (text, weight, avg)) in [
            (name, 6., 4.),
            (doc.as_str(), 3., 16.),
            (signature, 1., 14.),
            (body.utf8_text(bytes).unwrap_or_default(), 1., 100.),
        ]
        .into_iter()
        .enumerate()
        {
            let mut len = 0;
            let mut counts = [0f64; MAX_TERMS];
            words(text, |w| {
                if w.len() < 2 {
                    return;
                }
                len += 1;
                let t = if let Some(t) = stems.get(w) {
                    t
                } else {
                    stems.entry(w.to_owned()).or_insert_with(|| term(w))
                };
                let exact = intent.terms.iter().position(|v| v == t);
                let matched = if k == 0 {
                    exact.or_else(|| intent.related.get(t).copied())
                } else {
                    exact
                };
                if let Some(i) = matched {
                    counts[i] += if exact.is_some() { 1. } else { 0.45 };
                    if k == 0 && len == 1 && i == 0 {
                        leading = counts[i];
                    }
                    if k == 0 && prev == i.checked_sub(1) && i > 0 {
                        pairs += 1;
                    }
                }
                prev = matched;
            });
            if k == 0 {
                name_len = len;
                name_hits = counts.iter().map(|n| n.min(1.)).sum();
            }
            if k == 1 {
                for (i, &count) in counts.iter().enumerate() {
                    if count > 0. {
                        doc_mask |= 1 << i;
                    }
                }
                doc_hits = counts.iter().filter(|&&n| n > 0.).count();
            }
            for (tf, count) in frequency.iter_mut().zip(counts) {
                *tf += weight * count / (0.5 + 0.5 * len as f64 / avg);
            }
        }
        // A short comment at the decision itself can describe a policy
        // hidden behind a generic function name. Count only distinct terms
        // on one line immediately inside the branch.
        let mut branch_doc_hits = 0;
        if eligible && intent.question && name_hits < 1. && code.len() <= FULL_BYTES {
            let mut branch = false;
            for line in code.lines() {
                let text = line.trim();
                if branch && (text.starts_with("//") || text.starts_with('#')) {
                    let mut mask = 0u16;
                    words(text, |word| {
                        let t = term(word);
                        if let Some(i) = intent.terms.iter().position(|q| q == &t) {
                            mask |= 1 << i;
                        }
                    });
                    branch_doc_hits = branch_doc_hits.max(mask.count_ones() as usize);
                }
                branch = ["if ", "if(", "else ", "case ", "match "]
                    .iter()
                    .any(|kw| text.starts_with(kw));
            }
        }
        let mut calls = Vec::new();
        let mut direct = Vec::new();
        let mut imported = Vec::new();
        let mut linkable = false;
        if eligible
            && intent.identifier.is_none()
            && initializer.is_none()
            && (code.len() <= FULL_BYTES || intent.question && code.len() <= 96 * 1024)
            && !test
        {
            let bindings = module_bindings
                .get_or_insert_with(|| support::module_bindings(tree.root_node(), source));
            // Large bodies can be targets without scanning their call sites.
            if code.len() <= FULL_BYTES {
                calls =
                    support::call_sites(node, source, start, &mut direct, &mut imported, bindings);
            }
            linkable = !outer.has_error()
                && !bindings.contains_key(name)
                && !evidence::local_import(&path, node, source);
        }
        let (owner, owner_range, lexical_owner) = evidence::owner(node, source);
        // Preserve searchable signatures and short documentation in alternate
        // definitions. Only the syntax header must survive every budget attempt.
        let header_lines = if bytes.get(body.start_byte()) != Some(&b'{') {
            super::search_output::signature_tail(node, body)
                .and_then(|last| source.get(outer.start_byte()..last.end_byte()))
                .map_or(signature, str::trim)
        } else {
            signature
        }
        .lines()
        .count();
        results.push(Candidate {
            fingerprint,
            snapshot: snapshot.clone(),
            owner,
            owner_range,
            lexical_owner,
            static_method: node.kind() == "method_definition" && support::static_method(node),
            calls,
            links: Vec::new(),
            direct,
            imported,
            linkable,
            named_export: outer.kind() == "export_statement"
                && !outer.children(&mut cursor).any(|n| n.kind() == "default"),
            steps: Vec::new(),
            doc_mask,
            documented: !doc.is_empty(),
            doc: doc.chars().take(2048).collect(),
            scope_score: 0.,
            scope_hits: 0,
            caller: None,
            path: path.clone(),
            // A property key is neither an overload of a bare function nor
            // a resolved member of the enclosing callback's receiver. Keep
            // its selector distinct from unqualified call-site identifiers.
            name: if property.is_some() {
                format!(".{name}")
            } else {
                name.into()
            },
            runtime_row: if extension == "py" {
                overloads::implementation(node, source, &overload_imports)
            } else {
                None
            },
            name_row,
            name_column,
            kind: node.kind().into(),
            signature: signature.into(),
            header_lines,
            lines: (start, end),
            doc_start: first.start_position().row + 1,
            code: if eligible { code.into() } else { String::new() },
            eligible,
            pairs,
            leading,
            doc_hits,
            docstring: if extension == "py" && intent.question && eligible {
                regions::docstring(body, source)
            } else {
                None
            },
            branch_doc_hits,
            distinguishes_cases: eligible
                && intent.question
                && !test
                && end - start < FULL_LINES
                && code.len() <= FULL_BYTES
                && frequency.iter().filter(|v| **v > 0.).count() >= 2
                && evidence::distinguishes_cases(body, source, intent),
            frequency,
            test,
            ambiguous: matches!(node.kind(), "function_definition" | "method_definition")
                && outer.parent().is_some_and(|scope| {
                    class_writes
                        .entry(scope.id())
                        .or_insert_with(|| support::member_writes(scope, source))
                        .contains(name)
                }),
            exact_name: intent
                .identifier
                .as_ref()
                .is_some_and(|id| name.to_lowercase() == *id),
            name_hits,
            name_len,
            score: 0.,
        });
    }
    // Count overloads before removing declarations that lack a lexical
    // match or were already shown in the session. Neither resolves a call.
    if intent.question || (!intent.forced && intent.identifier.is_none()) {
        let mut declarations = HashMap::new();
        let mut ambiguous = HashSet::new();
        let mut starts = HashMap::new();
        let mut shared_rows = HashSet::new();
        for (i, d) in results.iter().enumerate() {
            if let Some(previous) = declarations.insert((&d.owner, &d.name), i) {
                ambiguous.extend([previous, i]);
            }
            // Source coordinates must identify exactly one declaration,
            // including when the other definition has no lexical matches.
            if let Some(previous) = starts.insert(d.lines.0, i) {
                shared_rows.extend([previous, i]);
            }
        }
        for i in ambiguous {
            results[i].ambiguous = true;
        }
        for i in shared_rows {
            results[i].linkable = false;
        }
    }
    results
}

impl Candidate {
    // Share a single lazy syntax snapshot between selectors for this file.
    // Re-check the selected span against the originally ranked bytes.
    fn snapshot(&self) -> Option<&(String, tree_sitter::Tree)> {
        self.snapshot
            .get_or_init(|| {
                let path = self.path.as_path();
                let meta = path.symlink_metadata().ok()?;
                if !meta.is_file() || meta.len() > 2 * 1024 * 1024 {
                    return None;
                }
                let src = std::fs::read_to_string(path).ok()?;
                let tree = get_or_parse_tree_pooled(
                    &path.to_string_lossy(),
                    &src,
                    path.extension()?.to_str()?,
                )
                .ok()?;
                Some((src, tree))
            })
            .as_ref()
    }

    fn with_body<T>(&self, inspect: impl FnOnce(Node<'_>, &str) -> Option<T>) -> Option<T> {
        let (src, tree) = self.snapshot()?;
        let node = support::focus_node(tree.root_node(), self.lines)?;
        if node.has_error() || support::text(wrapper(node), src) != self.code {
            return None;
        }
        inspect(node.child_by_field_name("body")?, src)
    }

    // Same file does not mean same module. An inline namespace can declare
    // another type with exactly the same name. Use the syntax scope, not text.
    fn same_scope(&self, other: &Self) -> bool {
        if self.path != other.path {
            return false;
        }
        let scope = |d: &Candidate| {
            d.with_body(|body, _| {
                // A method is in the scope containing its owner. An outer
                // class or function still separates two identically named types.
                let mut skip_owner = !d.owner.is_empty();
                let outer = std::iter::successors(body.parent()?.parent(), |n| n.parent()).find(
                    |n| match n.kind() {
                        "mod_item" | "namespace_definition" | "module" => true,
                        "statement_block" => true,
                        "block"
                            if n.parent().is_some_and(|p| {
                                !matches!(
                                    p.kind(),
                                    "class_definition" | "function_definition" | "function_item"
                                )
                            }) =>
                        {
                            true
                        }
                        "class_definition" | "class_declaration" | "class" | "class_specifier" => {
                            !std::mem::take(&mut skip_owner)
                        }
                        kind => super::search_output::is_function(kind),
                    },
                );
                Some(outer.map(|n| n.byte_range()))
            })
        };
        scope(self).is_some_and(|s| Some(s) == scope(other))
    }

    // Go declares the receiver separately on every method, unlike
    // methods in a common class or implementation block.
    fn same_type(&self, other: &Self) -> bool {
        !self.owner.is_empty()
            && self.owner == other.owner
            && self.path == other.path
            && (self.owner_range == other.owner_range
                || self.path.extension().is_some_and(|e| e == "go"))
            && self.same_scope(other)
    }

    fn implicit_receiver(&self) -> bool {
        self.lexical_owner
            || !self.owner.is_empty()
                && support::implicit_receiver(
                    self.path.extension().and_then(|s| s.to_str()).unwrap_or(""),
                )
    }

    fn can_call(&self, callee: &Self, member: bool) -> bool {
        !callee.ambiguous
            && if member || self.implicit_receiver() {
                self.owner == callee.owner
                    && self.static_method == callee.static_method
                    && (!matches!(
                        self.kind.as_str(),
                        "method_definition" | "function_definition"
                    ) || self.owner_range == callee.owner_range)
            } else {
                callee.owner.is_empty()
            }
    }
}

fn rank(
    docs: &mut Vec<Candidate>,
    intent: &Intent,
    options: &SearchOptions<'_>,
    roots: &[PathBuf],
) -> Vec<Candidate> {
    evidence::enrich(docs, intent, roots, !options.exclude_filenames);
    let mut df = vec![0; intent.terms.len()];
    for doc in docs.iter() {
        for (i, &tf) in doc.frequency.iter().enumerate() {
            if tf > 0. {
                df[i] += 1;
            }
        }
    }
    let n = docs.len() as f64;
    // Keep non-matching members of an explicitly named type out of BM25.
    // The context pass can still inspect these declarations on demand.
    let unranked = owner_context::reserve(docs, options);
    // A comment about a named API is a lexical hit, but it does not make
    // an unrelated declaration below it an implementation of that API.
    // Conceptual questions can legitimately rely on documentation alone.
    if intent.question && !intent.forced && intent.identifier.is_none() {
        if let [query] = options.queries {
            let mut names = query
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .filter(|w| compound(w));
            if let Some(name) = names.next().filter(|n| names.all(|w| w == *n)) {
                docs.retain(|d| {
                    d.doc_hits == 0
                        || d.scope_hits > 0
                        || d.name_hits > 0.
                        || d.code.len() > FULL_BYTES
                        || d.name.eq_ignore_ascii_case(name)
                        || term_mask(&d.code, &intent.terms) != 0
                });
            }
        }
    }
    let input_match = match options.queries {
        [query]
            if intent.question
                && !intent.forced
                && intent.identifier.is_none()
                && !options.exact =>
        {
            qualified::input_match(docs, query, intent)
        }
        _ => None,
    };
    for (i, doc) in docs.iter_mut().enumerate() {
        let mut score = 0.;
        for (&tf, &freq) in doc.frequency.iter().zip(&df) {
            let idf = ((1. + n) / (1. + freq as f64)).ln();
            score += idf * tf / (tf + 2.);
        }
        // Reward broad agreement between fields. A filename can confirm a
        // term found in the definition but cannot supply missing evidence.
        if (doc.name_hits >= 2. || doc.doc_hits >= 2) && doc.frequency.iter().all(|v| *v > 0.) {
            score += 1.;
        }
        if let Some(stem) = doc
            .path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|_| !options.exclude_filenames)
        {
            let stem = term(stem);
            if intent
                .terms
                .iter()
                .zip(&doc.frequency)
                .any(|(t, &freq)| *t == stem && freq > 0.)
            {
                score += 1.5;
            }
        }
        let hits = doc.name_hits;
        doc.score = score
            + doc.scope_score
            + 2. * hits
            + hits / doc.name_len.max(1) as f64
            + doc.pairs as f64 * 0.6
            + if intent.question {
                0.
            } else {
                2.5 * doc.leading
            }
            + 0.6 * doc.doc_hits as f64;
        if intent.question {
            // Full questions frequently describe the condition and result
            // after the subject. Reward agreement beyond a single noun.
            let hits = doc.frequency.iter().filter(|v| **v > 0.).count();
            doc.score += hits.min(6) as f64 * 0.65;
            if doc.distinguishes_cases {
                // Two distinct tested concepts get the same weight as a
                // fully matched two-word name. Count the distinction once,
                // independent of the number of branches or repeated tests.
                doc.score += 2. * 2. + 1.;
            }
            if hits >= 3 && doc.branch_doc_hits >= 2 {
                doc.score += 2.;
            }
            if hits == 1 && doc.scope_hits == 0 {
                doc.score *= 0.5;
            } else if doc.lines.1 - doc.lines.0 <= 2
                && hits <= 2
                && intent.terms.len() >= 5
                && (doc.calls.is_empty() || doc.doc_hits >= 2 || doc.scope_hits > 0)
            {
                // Thin forwarders rarely explain edge conditions.
                doc.score *= 0.84;
            } else if hits >= 3
                && doc.name_hits >= 1.
                && doc.doc_hits == 0
                && doc.code.len() <= FULL_BYTES
                && doc.lines.1 - doc.lines.0 > 2
                && doc.lines.1 - doc.lines.0 < FULL_LINES
                && doc.name_len <= 3
                && (doc.owner.is_empty()
                    || doc.code.lines().any(|line| {
                        let line = line.trim_start();
                        line.starts_with("switch ")
                            || line.starts_with("match ")
                            || line.starts_with("case ")
                    }))
            {
                // An operation with several distinct concepts in its body
                // can disambiguate short names that only match the verb.
                doc.score += 1.;
            }
        }
        if doc.test && !intent.terms.iter().any(|w| w == "test") {
            doc.score *= 0.6;
        }
        if doc.exact_name || input_match == Some(i) {
            doc.score += 10.;
        }
    }
    sort_candidates(docs);
    unranked
}

fn sort_candidates(docs: &mut [Candidate]) {
    docs.sort_by(|a, b| {
        b.exact_name
            .cmp(&a.exact_name)
            .then_with(|| b.score.total_cmp(&a.score))
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.lines.cmp(&b.lines))
    });
}

// Keep the declaration, high-information statements, and exits in a long function.
// The outline renderer resolves enclosing guards and local definitions from the AST.
fn code_anchors(
    code: &str,
    header: usize,
    intent: &Intent,
    limit: usize,
    slice: Option<&slicing::Slice>,
) -> Vec<usize> {
    let mut anchors: Vec<_> = (0..header).collect();
    let lines: Vec<_> = code.lines().collect();
    // Cap repeated hits for the same term in a single part of the body.
    // Mutations, calls and early exits typically explain more than log strings.
    let mut choices = Vec::new();
    let mut setup = None;
    let mut logging = 0;
    for (line, text) in lines.iter().enumerate().skip(anchors.len()) {
        let text = text.trim();
        if ["println!(", "console.log(", "logger.", "debug!(", "trace!("]
            .iter()
            .any(|s| text.starts_with(s))
            && text.ends_with('(')
        {
            logging = 10;
        }
        if logging > 0 {
            logging = if text.ends_with(");") || text == ")" {
                0
            } else {
                logging - 1
            };
            continue;
        }
        if text.is_empty()
            || ["//", "#", "/*", "* ", "\"", "'"]
                .iter()
                .any(|p| text.starts_with(p))
            || [
                "debug_mode",
                "console.",
                "log.",
                "println!",
                "logger.",
                "debug!",
                "trace!",
            ]
            .iter()
            .any(|s| text.contains(s))
        {
            continue;
        }
        let hits = slice
            .map_or_else(|| term_mask(text, &intent.terms), |s| s.hits(line))
            .count_ones() as usize;
        let exit = ["return ", "return(", "throw ", "raise ", "yield "]
            .iter()
            .any(|s| text.starts_with(s));
        let call = text.contains('(');
        let assignment = text.contains(" = ") || text.contains(" := ");
        let initialization = setup.is_none() && assignment && line < anchors.len() + 10;
        if initialization {
            setup = Some(line);
        }
        let write =
            assignment && (text.starts_with('*') || text.contains("] = ") || text.contains("->"));
        // When reducing the outline, prefer an operation named in the
        // question over incidental reads of several matching variables.
        let mut operation = false;
        if limit < 12 && call && hits > 0 {
            for (at, _) in text.match_indices('(') {
                let name = text[..at]
                    .trim_end()
                    .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
                    .next()
                    .unwrap_or_default();
                words(name, |word| {
                    operation |= intent.terms.contains(&term(word));
                });
            }
        }
        let score = 4 * hits
            + 8 * usize::from(operation)
            + 7 * usize::from(write)
            + 2 * usize::from(exit)
            + 2 * usize::from(call)
            + usize::from(assignment)
            + 5 * usize::from(initialization);
        let score = slice.map_or(score, |slice| slice.score(line, score));
        if score > 1 {
            choices.push((std::cmp::Reverse(score), line));
        }
    }
    choices.sort_unstable();
    let mut taken = [0; 4];
    let initial = anchors.len();
    for &(_, line) in &choices {
        let section = line * 4 / lines.len();
        if slice.is_some() || taken[section] < limit.div_ceil(4) {
            taken[section] += 1;
            anchors.push(line);
            if anchors.len() - initial == limit {
                break;
            }
        }
    }
    if limit == 1 {
        // The tightest budget may omit transitive dependencies, so keep
        // the initial configuration or default alongside the operation.
        anchors.extend(setup);
    }
    if let Some(i) = lines
        .iter()
        .rposition(|s| !matches!(s.trim(), "" | "}" | "end"))
        .filter(|&i| slice.is_none_or(|s| s.include_tail(i)))
    {
        anchors.push(i);
    }
    if let Some(slice) = slice {
        if limit >= 6 && intent.question {
            anchors.extend(slice.complementary_call(&anchors, &choices));
        }
        slice.controls(&mut anchors, limit);
    }
    anchors.sort_unstable();
    anchors.dedup();
    anchors
}

fn result(doc: &Candidate, role: ContextRole, intent: &Intent) -> SearchResult {
    let alternative = role == ContextRole::Alternative;
    let code = if alternative {
        format!("{} …", doc.signature)
    } else {
        doc.code.clone()
    };
    let last = if alternative {
        doc.lines.0 + code.lines().count().saturating_sub(1)
    } else {
        doc.lines.1
    };
    SearchResult {
        file: doc.path.to_string_lossy().into_owned(),
        lines: (doc.lines.0, last),
        code,
        context_role: Some(role),
        node_type: doc.kind.clone(),
        symbol_signature: Some(if doc.owner.is_empty() {
            doc.signature.clone()
        } else {
            format!("{} · {}", doc.owner, doc.signature)
        }),
        parent_context: (!doc.owner.is_empty()).then(|| {
            vec![crate::models::ParentContext {
                node_type: "owner".into(),
                start_line: doc.owner_range.0,
                end_line: doc.owner_range.1,
                context_line: doc.owner.clone(),
                preceding_comments: vec![],
            }]
        }),
        score: Some(doc.score),
        matched_keywords: Some(
            intent
                .terms
                .iter()
                .zip(&doc.frequency)
                .filter(|(_, tf)| **tf > 0.)
                .map(|(term, _)| term.clone())
                .collect(),
        ),
        ..Default::default()
    }
}

// Late additions must fit beside the already selected results. Never
// evict a higher-ranked result just to restore a few lines of context.
pub(super) fn fits_page(
    out: &[SearchResult],
    replace: Option<usize>,
    code: &str,
    options: &SearchOptions<'_>,
) -> bool {
    let blocks = || {
        out.iter()
            .enumerate()
            .filter(|(i, _)| Some(*i) != replace)
            .map(|(_, h)| h.code.as_str())
            .chain(std::iter::once(code))
    };
    options
        .max_bytes
        .is_none_or(|n| blocks().map(str::len).sum::<usize>() <= n)
        && options
            .max_tokens
            .is_none_or(|n| blocks().map(count_block_tokens).sum::<usize>() <= n)
}

pub(super) fn fits(code: &str, options: &SearchOptions<'_>) -> bool {
    options.max_bytes.is_none_or(|n| code.len() <= n)
        && options
            .max_tokens
            .is_none_or(|n| count_block_tokens(code) <= n)
}

// A caller earns output space only when the actual call and a missing
// query term occur in the same short decision. Do not print usage lists.
fn caller_excerpt(best: &Candidate, docs: &[Candidate], intent: &Intent) -> Option<SearchResult> {
    let (path, start, selected) = best.caller.as_ref()?;
    let caller = docs
        .iter()
        .find(|d| d.path == *path && d.lines.0 == *start)?;
    // A small caller often binds values outside the callback and then
    // registers it. Slicing just the call hides both halves of that link.
    if caller.lines.1 - caller.lines.0 < 24 && caller.code.len() <= 1600 {
        return Some(result(caller, ContextRole::Support, intent));
    }
    if selected.is_empty() {
        return Some(result(caller, ContextRole::Support, intent));
    }
    render_caller(caller, selected, intent)
}

fn render_caller(caller: &Candidate, selected: &[usize], intent: &Intent) -> Option<SearchResult> {
    let mut hit = result(caller, ContextRole::Focused, intent);
    hit.matched_lines = Some(selected.to_vec());
    hit.code = super::search_output::compact_caller(&hit, 20, 1600)?;
    hit.matched_lines = None;
    hit.context_role = Some(ContextRole::Support);
    Some(hit)
}

// Apply the remaining budget in presentation order. An oversized supporting
// function should shrink before it is discarded. Never re-outline a prepared
// caller excerpt, since its code no longer maps one-to-one to source lines.
fn budget_context(out: &mut Vec<SearchResult>, options: &SearchOptions<'_>, intent: &Intent) {
    let mut bytes = options.max_bytes.unwrap_or(usize::MAX);
    let mut tokens = options.max_tokens.unwrap_or(usize::MAX);
    let cost = |code: &str| {
        if options.max_tokens.is_some() {
            count_block_tokens(code)
        } else {
            0
        }
    };
    out.retain_mut(|hit| {
        let height = hit.lines.1 - hit.lines.0 + 1;
        let support = hit.context_role == Some(ContextRole::Support);
        let fits = |code: &str| code.len() <= bytes && cost(code) <= tokens;
        if support
            && (height > FULL_LINES
                && hit
                    .code
                    .lines()
                    .filter(|line| !matches!(line.trim(), "" | "}" | "{"))
                    .count()
                    > FULL_LINES
                || hit.code.len() > FULL_BYTES
                || !fits(&hit.code))
            && height == hit.code.lines().count()
            && !hit.code.contains(" omitted ...")
            && !hit.code.ends_with(" ...")
            && (hit.node_type.contains("function")
                || hit.node_type.contains("method")
                || matches!(
                    hit.node_type.as_str(),
                    "export_statement" | "decorated_definition" | "lexical_declaration"
                ))
        {
            hit.context_role = Some(ContextRole::Focused);
            let mut compact = None;
            let slice =
                slicing::Slice::for_body(Path::new(&hit.file), hit.lines, &hit.code, intent);
            for (limit, trace) in [(8, true), (4, true), (2, true), (1, true), (1, false)] {
                hit.matched_lines = Some(code_anchors(&hit.code, 1, intent, limit, slice.as_ref()));
                let excerpt = super::search_output::compact_support(hit, trace);
                if excerpt.len() <= FULL_BYTES && fits(&excerpt) {
                    compact = Some(excerpt);
                    break;
                }
            }
            hit.context_role = Some(ContextRole::Support);
            hit.matched_lines = None;
            let Some(excerpt) = compact else { return false };
            let full = std::mem::replace(&mut hit.code, excerpt);
            if intent.question && hit.call_site.is_some() {
                super::search_output::record_omitted_decision(hit, &full, &intent.terms);
            }
        }
        if !fits(&hit.code) {
            return false;
        }
        bytes -= hit.code.len();
        tokens -= cost(&hit.code);
        true
    });
}

// Only the primary can propose a read. A signature, a shared spelling or
// an inaccessible file cannot establish a link. The renderer checks the
// actual call row again after budgeting and preserves existing gap hints.
fn suggest_delegate(out: &mut [SearchResult], docs: &[Candidate], intent: &Intent) {
    let Some((primary, rest)) = out.split_first_mut() else {
        return;
    };
    let caller = &docs[0];
    if caller.links.is_empty()
        || caller.test
        || caller.ambiguous
        || primary.lines != caller.lines
        || Path::new(&primary.file) != caller.path.as_path()
    {
        return;
    }
    let covered = rest
        .iter()
        .fold(coverage::coverage(&primary.code, intent), |mask, r| {
            mask | coverage::coverage(&r.code, intent)
        });
    // Keep the ranked alternatives through final line clipping. A hidden
    // first invocation must not suppress another visible invocation.
    let mut reads = Vec::new();
    for (path, start, offset) in &caller.links {
        let Some(d) = docs
            .iter()
            .take(128)
            .find(|d| d.path == *path && d.lines.0 == *start)
        else {
            continue;
        };
        if !d.eligible
            || d.ambiguous
            || d.test
            || d.name.is_empty()
            || d.name.len() > 80
            || !d
                .name
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '$'))
            || d.code.len() > 96 * 1024
            || rest.iter().chain(std::iter::once(&*primary)).any(|r| {
                Path::new(&r.file) == path.as_path()
                    && r.lines.0 <= d.lines.1
                    && d.lines.0 <= r.lines.1
            })
        {
            continue;
        }
        let (body, branch) = siblings::body_evidence(d, intent);
        let novel = body & !covered;
        if body == 0 {
            continue;
        }
        let range = if d.lines.1 - d.lines.0 < 24 && d.code.len() <= 2400 {
            // A known concept can still have a short unseen decision.
            // Longer targets require a new, precisely addressable signal.
            if novel == 0 && !(branch && d.name_hits >= 1.) {
                continue;
            }
            d.lines
        } else {
            let Some(window) =
                super::search_output::delegate_window(&d.code, d.lines, &intent.terms, novel)
            else {
                continue;
            };
            window
        };
        let score = (novel.count_ones(), branch, body.count_ones());
        reads.push((
            score,
            crate::models::DeferredRead::Call {
                line: caller.lines.0 + offset,
                target: path.to_string_lossy().into_owned(),
                symbol: d.name.clone(),
                range,
            },
        ));
    }
    reads.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    primary.deferred_reads = reads.into_iter().map(|(_, call)| call).collect();
}

type Session<'a> = (
    &'a cache::SessionCache,
    &'a mut super::search_runner::FileMatches,
);

// Early line filtering cannot associate a leading comment with the callable
// it documents. Once the AST establishes that link, suppress just that prefix
// for the lexical pass too. Other hits in the same file must survive.
fn exclude_cached(docs: &mut [Candidate], session: &mut Option<Session<'_>>, intent: &Intent) {
    let Some((cache, live)) = session else {
        return;
    };
    for d in docs.iter_mut().filter(|d| d.eligible) {
        if !cache.is_cached(&cache::range_key(&d.path.to_string_lossy(), d.lines)) {
            continue;
        }
        d.eligible = false;
        // A bare preview can precede the lexical batch containing the
        // declaration. Its range does not include a leading comment. Let
        // normal line receipts account for any such comment already seen.
        if !intent.bare_lookup() && d.doc_start < d.lines.0 {
            if let Some(matches) = live.get_mut(d.path.as_ref()) {
                matches.retain(|_, lines| {
                    lines.retain(|n| !(d.doc_start..d.lines.0).contains(n));
                    !lines.is_empty()
                });
                if matches.is_empty() {
                    live.remove(d.path.as_ref());
                }
            }
        }
    }
}

// The spelling must occupy the binding position. Do not promote
// assignments to shadowing locals as a global value.
fn value_name(id: Node, src: &str, ext: &str) -> bool {
    let Some(decl) = id.parent() else {
        return false;
    };
    // Ruby gives constants their own syntax kind, including mixed-case
    // names. Only a direct assignment at file or namespace scope binds
    // the bare name. A qualified write or a runtime block does not.
    if ext == "rb" && id.kind() == "constant" {
        if decl.kind() != "assignment" || decl.child_by_field_name("left") != Some(id) {
            return false;
        }
        let mut scope = decl.parent();
        while let Some(body) = scope.filter(|n| n.kind() == "body_statement") {
            let Some(owner) = body
                .parent()
                .filter(|n| matches!(n.kind(), "class" | "module"))
            else {
                return false;
            };
            scope = owner.parent();
        }
        return scope.is_some_and(|n| n.kind() == "program");
    }
    if !id.kind().ends_with("identifier") {
        return false;
    }
    let bound = decl
        .child_by_field_name("name")
        .or_else(|| decl.child_by_field_name("left"));
    bound == Some(id)
        && (matches!(
            decl.kind(),
            "enum_variant" | "enum_constant" | "enum_assignment" | "field_declaration"
        ) || matches!(
            support::declaration(decl, src),
            Some((_, support::Kind::Constant))
        ))
        && !std::iter::successors(decl.parent(), |p| p.parent()).any(|p| {
            matches!(
                p.kind(),
                "function_definition"
                    | "function_declaration"
                    | "method_declaration"
                    | "constructor_declaration"
                    | "func_literal"
                    | "generator_function"
                    | "generator_function_declaration"
                    | "lambda_expression"
                    | "static_initializer"
                    | "class_static_block"
                    | "function_item"
                    | "method_definition"
                    | "arrow_function"
                    | "function_expression"
                    | "closure_expression"
                    | "lambda"
            )
        })
}

// A case-folded method is a weak answer if the requested spelling
// actually names a value in the same set of source files. Check the
// existing shortlist only. References and strings are not declarations.
fn value_binding(path: &Path, src: &str, name: &str, allow_tests: bool) -> Option<ValueBinding> {
    if !allow_tests && is_test_file(path) {
        return None;
    }
    // Avoid parsing a second batch of files containing only calls or references.
    // This cheap filter is deliberately permissive. Only the AST can prove a binding.
    let mut offsets = src
        .match_indices(name)
        .filter_map(|(i, _)| {
            let before = src[..i].trim_end_matches([' ', '\t']).chars().next_back();
            let after = src[i + name.len()..]
                .trim_start_matches([' ', '\t'])
                .chars()
                .next();
            if matches!(before, Some('.' | '#' | '"' | '\'' | '='))
                || matches!(after, Some(')' | ']' | '.'))
                || src[..i]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c == '_' || c.is_alphanumeric())
                || src[i + name.len()..]
                    .chars()
                    .next()
                    .is_some_and(|c| c == '_' || c.is_alphanumeric())
            {
                return None;
            }
            Some(i)
        })
        .take(128)
        .peekable();
    offsets.peek()?;
    let ext = path.extension()?.to_str()?;
    let lang = get_language_impl(ext)?;
    let tree = get_or_parse_tree_pooled(&path.to_string_lossy(), src, ext).ok()?;
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }
    offsets.find_map(|offset| {
        let id = root.named_descendant_for_byte_range(offset, offset + name.len())?;
        if id.byte_range() != (offset..offset + name.len())
            || !value_name(id, src, ext)
            || !(allow_tests || test_free(&tree, src, lang.as_ref(), support::range(id)))
        {
            return None;
        }
        let row = id.start_position().row;
        Some(ValueBinding {
            dependencies: initializer_names(id.parent()?, src),
            file: path.to_owned(),
            line: row + 1,
            source: src.lines().nth(row)?.trim().to_owned(),
        })
    })
}

// A default can point at another constant. Preserve lexical results
// for names used in the initializer, including a binding in another file.
// Stay within the existing candidate set and avoid expanding large tables.
fn initializer_names(decl: Node, src: &str) -> HashSet<String> {
    let mut names = HashSet::new();
    let Some(value) = decl
        .child_by_field_name("right")
        .or_else(|| decl.child_by_field_name("value"))
    else {
        return names;
    };
    if value.byte_range().len() > 4096 {
        return names;
    }
    let mut qualified = HashSet::new();
    let mut cursor = value.walk();
    let mut stack = vec![value];
    for _ in 0..128 {
        let Some(node) = stack.pop() else {
            break;
        };
        let kind = node.kind();
        if kind.ends_with("identifier") && node.named_child_count() == 0 {
            let name = support::text(node, src);
            // Match the same class of compound names as the search.
            // A common namespace, builtin or type is not a second seed.
            if !bare_compound(name) {
                continue;
            }
            if node
                .prev_sibling()
                .is_some_and(|n| matches!(n.kind(), "." | "::" | "->" | "?."))
            {
                qualified.insert(name);
            }
            names.insert(name.to_owned());
        } else if matches!(kind, "call" | "call_expression") {
            // Converting a value should not hide its source. A call target
            // itself is not evidence for an initializer dependency.
            if let Some(args) = node.child_by_field_name("arguments") {
                stack.push(args);
            }
        } else if !kind.contains("string")
            && !kind.contains("comment")
            && !matches!(
                kind,
                "object"
                    | "dictionary"
                    | "array"
                    | "list"
                    | "array_expression"
                    | "composite_literal"
            )
        {
            stack.extend(node.named_children(&mut cursor));
        }
    }
    // A bare name declared in this scope already has a local source.
    // Leave qualified references and unresolved imports conservative.
    if let Some(scope) = decl.parent() {
        let mut cursor = scope.walk();
        for sibling in scope.named_children(&mut cursor).take(512) {
            if names.is_empty() {
                break;
            }
            if sibling == decl {
                continue;
            }
            if let Some((name, support::Kind::Constant)) = support::declaration(sibling, src) {
                if !qualified.contains(name) {
                    names.remove(name);
                }
            }
        }
    }
    names
}

pub(super) struct ValueBinding {
    pub dependencies: HashSet<String>,
    pub file: PathBuf,
    pub line: usize,
    pub source: String,
}

pub(super) enum Selection {
    // An ambiguous owner can influence order without replacing lexical hits.
    Prefer(Vec<SearchResult>),
    // A preview cannot establish ownership. Retain lexical matches too.
    Preview(Vec<SearchResult>),
    Receivers(Vec<SearchResult>),
    // The full definition pass deliberately abstained on a common word.
    // A bounded declaration preview may still accompany lexical results.
    BroadWord,
    // Unverified declarations must share the page with literal uses.
    MemberChoices(Vec<SearchResult>),
    Ranked(Vec<SearchResult>),
    WithTests(Vec<SearchResult>, Vec<SearchResult>),
    WithCallers(Vec<SearchResult>),
    Binding(ValueBinding),
    Type(Vec<SearchResult>),
    RelatedType(String, Vec<SearchResult>),
    Accessors(Vec<SearchResult>, HashSet<String>),
    Lexical(paths::Pool),
}

struct BareLookup<'a> {
    spelling: &'a str,
    companion: Option<SearchResult>,
}

fn retrieve(
    lookup: Option<&mut BareLookup<'_>>,
    mut methods: Option<(&HashSet<PathBuf>, &mut Vec<SearchResult>)>,
    pool: &[&EarlyRankResult],
    intent: &Intent,
    options: &SearchOptions<'_>,
    mut session: Option<Session<'_>>,
    mut preloaded: std::collections::BTreeMap<usize, Vec<Candidate>>,
) -> (Vec<Candidate>, Option<Selection>) {
    let spelling = lookup.as_ref().map(|q| q.spelling);
    let allow_tests = options.allow_tests;
    if let Some(id) = &intent.identifier {
        let type_name = spelling.filter(|name| types::eligible(name, options));
        let (sources, complete) = retrieval::identifier_sources(
            pool,
            id,
            intent.forced,
            type_name,
            methods.as_ref().map(|(misses, _)| *misses),
        );
        let mut fallback = Vec::new();
        let mut external = None;
        for batch in sources.chunks(CANDIDATE_FILES) {
            let mut docs: Vec<_> = batch
                .par_iter()
                .flat_map_iter(|(i, src)| candidates_in_source(pool[*i], src, intent, allow_tests))
                .collect();
            exclude_cached(&mut docs, &mut session, intent);
            // A C++ method's declarator contains its owner. Inspect the
            // batch before an exact-name miss can discard all its candidates.
            if let (Some(name), Some((excluded, group))) = (spelling, methods.take()) {
                let bounded =
                    pool.len() <= retrieval::SCAN_FILES && sources.len() <= CANDIDATE_FILES;
                // Stemming and split identifiers can fill a lexical pool with
                // unrelated substrings. Check the source inventory before
                // expanding a wide search beyond the original ranking.
                if let Some(hits) = qualified::bare_methods(&docs, name, intent, options, pool) {
                    // Across different receivers, an interface signature
                    // or a rebinding can be just as relevant as a body.
                    // Keep the lexical matches available alongside the group.
                    if hits
                        .iter()
                        .any(|h| !qualified::supports_overloads(Path::new(&h.file)))
                    {
                        if qualified::accounted(name, intent, pool, &sources, excluded) {
                            return (Vec::new(), Some(Selection::Receivers(hits)));
                        }
                    } else if hits.iter().any(|h| h.symbol_signature.is_none()) {
                        // A preview is display-only. Never use it for dispatch
                        // or helper discovery. Only replace enclosed matches
                        // when every candidate keeps its entire source span.
                        if hits
                            .iter()
                            .all(|h| h.context_role == Some(ContextRole::Candidate))
                        {
                            let complete = hits.len() > 1
                                && bounded
                                && docs.iter().any(|d| d.eligible && !d.test && d.exact_name)
                                && qualified::accounted(name, intent, pool, &sources, excluded)
                                && !docs
                                    .iter()
                                    .any(|d| !d.test && qualified::named_leaf(d, name));
                            external = Some(
                                if complete
                                    && qualified::external_page(name, &sources, pool, &docs)
                                        == Some(true)
                                {
                                    Selection::Ranked(hits)
                                } else {
                                    Selection::Preview(hits)
                                },
                            );
                        }
                    } else if docs
                        .iter()
                        .any(|d| !d.test && qualified::named_leaf(d, name))
                    {
                        if bounded && qualified::accounted(name, intent, pool, &sources, excluded) {
                            external = qualified::external_page(name, &sources, pool, &docs).map(
                                |resolved| {
                                    if resolved {
                                        Selection::Ranked(hits)
                                    } else {
                                        Selection::Prefer(hits)
                                    }
                                },
                            );
                        }
                    } else if bounded
                        || qualified::accounted(name, intent, pool, &sources, excluded)
                    {
                        *group = hits;
                    }
                }
            }
            if docs.iter().any(|d| d.eligible && d.exact_name) {
                fallback = docs;
                break;
            }
            // Approximate matches are only useful for a forced definition search.
            if intent.forced && fallback.is_empty() && docs.iter().any(|d| d.eligible) {
                fallback = docs;
            }
        }
        // The callable ranker folds case. An exact value binding in the
        // shortlisted source can be stronger, even outside the first
        // lexical batch. Tell the fallback which file to process first.
        if let Some(name) =
            spelling.filter(|&s| !fallback.iter().any(|d| d.eligible && d.name == s))
        {
            if let Some(page) = types::lookup(name, &sources, pool, options) {
                return (Vec::new(), Some(Selection::Type(page)));
            }
            if bare_compound(name) {
                if let Some(binding) = sources.par_iter().find_map_first(|(i, src)| {
                    value_binding(&pool[*i].path, src, name, allow_tests)
                }) {
                    return (Vec::new(), Some(Selection::Binding(binding)));
                }
                if complete && fallback.is_empty() && external.is_none() {
                    if let Some(page) = types::related(name, &sources, pool, options) {
                        return (Vec::new(), Some(page));
                    }
                }
            }
        }
        if let (Some(name), Some(lookup)) = (type_name, lookup) {
            lookup.companion = types::companion(name, &fallback, &sources, pool, options);
        }
        // A class or value with the requested spelling still takes precedence.
        return (fallback, external);
    }

    let mut names = Vec::new();
    if intent.question && !intent.forced && options.queries.len() == 1 {
        names.extend(
            options.queries[0]
                .split_whitespace()
                .map(|word| word.trim_matches([',', '?', '.']))
                .filter(|word| bare_compound(word)),
        );
    }
    // A failed direct lookup can still resolve through a base class. Reuse
    // the AST work at its original lexical position in either batch.
    let names = names.as_slice();
    let mut collect = |indices: Vec<usize>| {
        indices
            .into_iter()
            .map(|i| (i, preloaded.remove(&i)))
            .collect::<Vec<_>>()
            .into_par_iter()
            .flat_map_iter(move |(i, docs)| {
                docs.unwrap_or_else(|| candidates(pool[i], intent, allow_tests, names))
            })
    };
    let mut docs: Vec<_> = collect((0..pool.len().min(CANDIDATE_FILES)).collect()).collect();
    exclude_cached(&mut docs, &mut session, intent);
    // Look beyond the lexical prefix when a short search lacks agreement
    // between fields, or a question has no unique strong hit. Score the union
    // once so that term rarity is comparable across retrieval strategies.
    if pool.len() > CANDIDATE_FILES {
        let mut strong = docs.iter().filter(|d| {
            if !d.eligible {
                return false;
            }
            let hits = d.frequency.iter().filter(|tf| **tf > 0.).count();
            if intent.question {
                d.name_hits >= 2. && hits == intent.terms.len()
            } else {
                d.name_hits >= 2. || d.name_hits >= 1. && d.doc_hits >= 2
            }
        });
        if strong.next().is_none() || intent.question && strong.next().is_some() {
            let extra = retrieval::shortlist(pool, intent);
            let first_extra = docs.len();
            docs.par_extend(collect(extra));
            exclude_cached(&mut docs[first_extra..], &mut session, intent);
        }
    }
    // Both lexical batches remove the files they consumed. A qualified
    // method can rank below both cutoffs even when we have already parsed
    // its declaration. Keep matching files, including out-of-class
    // definitions that can compete with an inline overload.
    // The full pool is still needed for ownership and inheritance.
    if !preloaded.is_empty() {
        if let Some(member) = options.queries.first().and_then(|q| qualified::member(q)) {
            let start = docs.len();
            for file in preloaded.into_values() {
                if file.iter().any(|d| {
                    qualified::matches_member(d, &member)
                        || qualified::external(d, member.scope, member.name)
                }) {
                    docs.extend(file);
                }
            }
            exclude_cached(&mut docs[start..], &mut session, intent);
        }
    }
    (docs, None)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn select(
    intent: &Intent,
    files: &[EarlyRankResult],
    content_files: &HashSet<PathBuf>,
    scoped_files: &HashSet<PathBuf>,
    roots: &[PathBuf],
    options: &SearchOptions<'_>,
    outline: bool,
    standalone_identifier: bool,
    dotted: Option<&str>,
    excluded_members: &HashSet<PathBuf>,
    class_files: &HashSet<PathBuf>,
    session: Option<Session<'_>>,
    pending: Option<&mut Option<SearchResult>>,
) -> Option<Selection> {
    let member = options
        .queries
        .first()
        .filter(|_| intent.question && intent.identifier.is_none() && !intent.forced)
        .and_then(|query| qualified::member(query));
    // A bare lookup has no other words to support a guess. A namesake
    // on another receiver is not evidence for the requested declaration.
    let bare = member
        .as_ref()
        .is_some_and(|m| m.token == options.queries[0].trim());
    // Split identifiers can match hundreds of unrelated files. Shortlist
    // literal occurrences first, then apply the same AST definition check.
    let mut pool: Vec<_> = files
        .iter()
        .filter(|r| {
            // Documentation, manifests and unsupported formats can consume
            // the whole shortlist before any callable definition is parsed.
            content_files.contains(&r.path)
                && !crate::language::extensions::declaration_stub(&r.path)
                && r.path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| {
                        !matches!(ext, "md" | "markdown" | "yml" | "yaml" | "html" | "htm")
                            && get_language_impl(ext).is_some()
                    })
        })
        .collect();
    // A test cannot establish the production owner. Let ordinary
    // references in tests participate in the subsequent literal pass,
    // without displacing a definition from the bounded AST shortlist.
    if bare && outline && options.allow_tests {
        pool.retain(|file| !is_test_file(&file.path));
    }
    let tracing = trace::enabled();
    if tracing {
        let mut paths: Vec<_> = scoped_files.iter().collect();
        paths.sort();
        trace::emit("scope", paths);
        trace::emit("lexical", files.iter().map(|f| &f.path).collect::<Vec<_>>());
        trace::emit("pool", pool.iter().map(|f| &f.path).collect::<Vec<_>>());
    }
    if options.allow_tests
        && intent.question
        && !intent.terms.iter().any(|t| t == "test")
        && pool
            .iter()
            .take(CANDIDATE_FILES)
            .filter(|f| is_test_file(&f.path))
            .count()
            > CANDIDATE_FILES / 2
    {
        // Keep lexical order inside each group. A wall of similarly named
        // tests should not consume the entire primary AST budget.
        pool.sort_by_cached_key(|file| is_test_file(&file.path));
    }
    let debug = !options.dry_run && std::env::var("PROBE_DEBUG").is_ok_and(|s| s == "1");
    if debug {
        for (index, file) in pool.iter().enumerate().take(CANDIDATE_FILES) {
            eprintln!(
                "DEBUG: definition file {} {} {}",
                index + 1,
                file.score,
                file.path.display()
            );
        }
    }
    let cached = session.as_ref().map(|(cache, _)| *cache);
    if dotted.is_none()
        && outline
        && !intent.forced
        && intent.identifier.is_none()
        && cached.is_none_or(|c| c.block_identifiers.is_empty() && c.coverage.is_empty())
    {
        if let Some(results) = macro_links::resolve(&pool, scoped_files, options) {
            if tracing {
                trace::results("macro_links", &results);
            }
            return Some(Selection::Ranked(results));
        }
    }
    let spelling = if outline
        && options.reranker == "bm25"
        && options.queries.len() == 1
        && !options.exact
        && !intent.forced
        && !intent.question
        && !options.no_merge
        && !options.dry_run
        && cached.is_none_or(|c| c.block_identifiers.is_empty() && c.coverage.is_empty())
    {
        options.queries.first().map(|q| q.trim())
    } else {
        None
    };
    let first_lookup = member.is_some()
        && !options.lsp
        && cached.is_none_or(|c| c.block_identifiers.is_empty() && c.coverage.is_empty());
    let preload_allowed = outline && first_lookup;
    let choices_allowed = bare && preload_allowed;
    let contract = || {
        if !bare || !first_lookup || roots.len() != 1 {
            return None;
        }
        contracts::choices(
            files,
            content_files,
            scoped_files,
            member.as_ref()?,
            options,
        )
        .map(Selection::MemberChoices)
    };
    let qualified::Preload {
        complete: complete_preload,
        files: preloaded,
    } = if preload_allowed {
        qualified::preload(
            &pool,
            excluded_members,
            class_files,
            intent,
            options.allow_tests,
        )
    } else {
        None
    }
    .unwrap_or_default();
    let matches = |d: &Candidate| {
        member
            .as_ref()
            .is_some_and(|m| qualified::matches_member(d, m))
    };
    // A live definition can supplement a bare name. It does not replace
    // the original spelling, alternate owners or the lexical scan.
    let method_scope = spelling.is_some()
        && intent.identifier.is_some()
        && roots.len() == 1
        && pool.iter().all(|f| scoped_files.contains(&f.path));
    if intent.plain_name && pool.len() > CANDIDATE_FILES {
        // Broad ordinary words keep lexical results. Only consider names
        // with a small set of exact matches, never the entire stemmed pool.
        if !method_scope {
            return None;
        }
        if !excluded_members.is_empty() {
            if let Some(methods) =
                qualified::word_methods(spelling?, intent, options, &pool, excluded_members)
            {
                return Some(Selection::Prefer(methods));
            }
        }
        return Some(Selection::BroadWord);
    }
    let mut bare_methods = Vec::new();
    let mut lookup = spelling.map(|spelling| BareLookup {
        spelling,
        companion: None,
    });
    let (mut docs, selection) = if choices_allowed
        && complete_preload
        && preloaded
            .values()
            .flatten()
            .filter(|d| matches(d))
            .nth(1)
            .is_some()
    {
        // Every remaining file was parsed. The literal pass still sees the
        // original inventory, including uses on other receivers.
        pool.retain(|f| !excluded_members.contains(&f.path));
        (preloaded.into_values().flatten().collect(), None)
    } else {
        retrieve(
            lookup.as_mut(),
            method_scope.then_some((excluded_members, &mut bare_methods)),
            &pool,
            intent,
            options,
            session,
            preloaded,
        )
    };
    if selection.is_some() {
        return selection;
    }
    if tracing {
        trace::candidates("candidates", &docs);
    }
    // Collect all bodies before ranking can discard an overload. Never
    // infer a single declaration file from the truncated lexical shortlist.
    if choices_allowed
        && roots.len() == 1
        && pool
            .iter()
            .skip(CANDIDATE_FILES)
            .all(|f| excluded_members.contains(&f.path))
    {
        if let Some(group) = member
            .as_ref()
            .and_then(|m| qualified::declarations(&docs, m.scope, &[m.name], intent, options))
        {
            if group
                .iter()
                .all(|hit| scoped_files.contains(Path::new(&hit.file)))
            {
                return Some(Selection::MemberChoices(group));
            }
        }
    }
    // A plain pair can name an overload family without a dot. Only
    // present the family together when every plausible source was parsed.
    if let Some((scope, name)) = qualified::operands::pair_name(options) {
        if outline
            && !intent.forced
            && dotted.is_none()
            && roots.len() == 1
            && cached.is_none_or(|c| c.block_identifiers.is_empty() && c.coverage.is_empty())
        {
            let scanned: HashSet<_> = docs.iter().map(|d| d.path.as_path()).collect();
            let complete = pool.iter().all(|f| {
                excluded_members.contains(&f.path)
                    || (scoped_files.contains(&f.path) && scanned.contains(f.path.as_path()))
            });
            if let Some(group) = complete
                .then(|| qualified::declarations(&docs, scope, &[name], intent, options))
                .flatten()
            {
                if group.len() > 1 {
                    // Like other receiver previews, keep the first uses
                    // alongside the candidates and page the remaining hits.
                    return Some(Selection::Receivers(group));
                }
            }
        }
    }
    // The literal pass still has the external definitions if ownership,
    // result limits or a file boundary prevented a complete overload group.
    if bare
        && member.as_ref().is_some_and(|m| {
            docs.iter().any(|d| qualified::matches_member(d, m))
                && docs.iter().any(|d| qualified::external(d, m.scope, m.name))
        })
    {
        return None;
    }
    let missing = if outline
        && dotted.is_none()
        && pool.len() <= CANDIDATE_FILES
        && cached.is_none_or(|c| c.block_identifiers.is_empty() && c.coverage.is_empty())
    {
        pair::Missing::find(&docs, intent, options, scoped_files)
    } else {
        None
    };
    // Even an ineligible declaration (e.g. on a line too long for the
    // lexical matcher) prevents an exhaustive choice or a unique winner.
    let before = if choices_allowed {
        docs.iter().filter(|d| matches(d)).count()
    } else {
        0
    };
    let mut unranked = rank(&mut docs, intent, options, roots);
    if before > 1 && docs.iter().filter(|d| matches(d)).count() != before {
        return None;
    }
    if intent.plain_name && docs.iter().filter(|d| d.exact_name).count() != 1 {
        return spelling
            .and_then(|name| types::accessors(name, &docs, intent, options))
            .or_else(|| (!bare_methods.is_empty()).then_some(Selection::Prefer(bare_methods)))
            .or_else(|| {
                // A broad overload set can still offer owner-diverse
                // previews. Do not retry rejected property lookups.
                (method_scope
                    && docs
                        .iter()
                        .any(|d| d.exact_name && qualified::supports_overloads(&d.path)))
                .then_some(Selection::BroadWord)
            });
    }
    // A single large implementation may be the last lexical match. Its
    // hidden branch must remain reachable even without another definition.
    if docs.is_empty() {
        if let Some(cache) =
            cached.filter(|cache| outline && intent.question && !cache.coverage.is_empty())
        {
            let allowed = scoped_files;
            let mut tail = continuation::previous(cache, allowed, intent, options);
            budget_context(&mut tail, options, intent);
            if !tail.is_empty() {
                return Some(Selection::Ranked(tail));
            }
        }
        return contract();
    }
    // The lexical ranking uses evidence from the entire file, including
    // neighbors outside any callable. Let it break close ties in a question
    // without allowing a file mention to beat a good definition on its own.
    if intent.question {
        let file_ranks: HashMap<_, _> = files
            .iter()
            .take(CANDIDATE_FILES)
            .enumerate()
            .map(|(i, f)| (&f.path, i))
            .collect();
        for d in &mut docs {
            if let Some(&i) = file_ranks.get(d.path.as_ref()) {
                d.score += 4. / (4 + i) as f64;
            }
        }
        sort_candidates(&mut docs);
    }
    let allowed = scoped_files;
    let mut deferred_tests = Vec::new();
    if intent.question
        && !intent.terms.iter().any(|t| t == "test")
        && docs
            .iter()
            .any(|d| !d.test && (d.name_hits >= 2. || d.doc_hits >= 2))
    {
        if outline {
            // Cached declarations have already been excluded by retrieve.
            deferred_tests = examples::test_locations(&docs, options);
        }
        docs.retain(|d| !d.test);
    }
    evidence::connect(&mut docs, allowed, intent);
    sort_candidates(&mut docs);
    // A doc comment or file name can contain the requested casing even
    // when the declaration itself does not. Prefer the spelled identifier
    // for a direct lookup. Preserve the existing order within each group
    // and the case-insensitive fallback when no declaration matches.
    if let Some(name) =
        spelling.filter(|_| standalone_identifier && method_scope && !intent.plain_name)
    {
        docs.sort_by_key(|d| !(d.eligible && !d.test && d.exact_name && d.name == name));
    }
    if outline
        && !intent.forced
        && intent.identifier.is_none()
        && dotted.is_none()
        && !options.exact
        && !options.no_merge
        && options.reranker == "bm25"
        && cached.is_none_or(|c| c.block_identifiers.is_empty() && c.coverage.is_empty())
        && options.queries.len() == 1
    {
        copies::prefer(&mut docs, &mut unranked, &options.queries[0]);
    }
    let mut resolution = member
        .as_ref()
        .map(|m| heritage::resolve(&mut docs, m, &pool, allowed, bare, class_files));
    let uncertain_owner = resolution.as_ref().is_some_and(|r| !r.verified);
    let follow_calls = !intent.forced
        && !uncertain_owner
        && cached.is_none_or(|c| c.block_identifiers.is_empty() && c.coverage.is_empty());
    if bare && uncertain_owner {
        if choices_allowed {
            if let Some(choices) = qualified::choices(
                &docs,
                &pool,
                member.as_ref()?,
                allowed,
                excluded_members,
                intent,
                options,
            ) {
                return Some(Selection::MemberChoices(choices));
            }
        }
        // A different owner with a same-named method cannot displace an
        // exact declaration. This check applies to every output format.
        return (!docs.iter().any(matches)).then(contract).flatten();
    }
    let has_base = resolution.as_ref().is_some_and(|r| r.detail.is_some());
    let inherited = has_base && !uncertain_owner;
    let qualified = qualified::prefer(&mut docs, options, intent);
    let runtime = outline
        && !options.exact
        && !bare
        && !has_base
        && cached.is_none_or(|c| c.block_identifiers.is_empty() && c.coverage.is_empty())
        && matches!(options.queries, [query] if overloads::focus(&mut docs, query, intent));
    if debug {
        for d in docs.iter().take(5) {
            eprintln!(
                "DEBUG: definition score {:.2} {} {}:{}",
                d.score,
                d.name,
                d.path.display(),
                d.lines.0
            );
            eprintln!("DEBUG: name matches {:.2}, documentation matches {}, owner '{}', local calls {:?}, connected steps {:?}", d.name_hits, d.doc_hits, d.owner, d.calls, d.steps);
        }
    }
    if tracing {
        trace::candidates("ranked", &docs);
    }
    // Resolve before the confidence gate. Even when the next page goes
    // lexical, a previously selected short helper may still be ranked.
    if let (Some(slot), Some(cache)) = (pending, cached) {
        if let Some(key) = cache.pending_support {
            *slot = docs
                .iter()
                .take(32)
                .find(|d| {
                    let file = d.path.to_string_lossy();
                    !d.test
                        && d.eligible
                        && allowed.contains(d.path.as_path())
                        && cache::support_key(&file, d.lines, &d.code) == Some(key)
                        && cache.unprinted(&file, d.lines)
                })
                .map(|d| result(d, ContextRole::Support, intent));
        }
        // Fallback only for a compact definition whose name is supported
        // independently by the file, a multi-word spelling, or a local sibling.
        // Do not infer dispatch or override a previously selected helper.
        if slot.is_none()
            && !cache.cues.is_empty()
            && !intent.forced
            && !options.no_merge
            && intent.identifier.is_none()
            && dotted.is_none()
            && member.is_none()
        {
            let mut strongest = None;
            for d in docs.iter().take(128) {
                if d.test
                    || !d.eligible
                    || d.code.len() > FULL_BYTES
                    || d.lines.1 - d.lines.0 >= FULL_LINES
                    || !allowed.contains(&*d.path)
                    || !cache.unprinted(&d.path.to_string_lossy(), d.lines)
                {
                    continue;
                }
                let affinity = cache::cue(&cache.cues, &d.path, &d.name);
                if affinity < 2 || affinity == 3 && !compound(&d.name) {
                    continue;
                }
                let hits = coverage::coverage(&d.code, intent).count_ones();
                if hits == 0 || affinity == 3 && hits < 2 {
                    continue;
                }
                let priority = (affinity, hits);
                if strongest.is_none_or(|(old, _)| priority > old) {
                    strongest = Some((priority, d));
                }
            }
            if let Some((_, d)) = strongest {
                *slot = Some(result(d, ContextRole::Support, intent));
            }
        }
    }
    if outline
        && intent.question
        && !intent.forced
        && !options.lsp
        && !options.dry_run
        && std::env::var_os("PROBE_CAPTURE_SPANS").is_some_and(|v| v == "1")
        && cached.is_none_or(|c| c.block_identifiers.is_empty() && c.coverage.is_empty())
    {
        follow::emit(&docs);
    }
    let mut decision = None;
    if dotted.is_none()
        && outline
        && !uncertain_owner
        && !inherited
        && member.is_none()
        && cached.is_none_or(|c| c.block_identifiers.is_empty() && c.coverage.is_empty())
    {
        let module = spelling
            .filter(|_| intent.identifier.is_none())
            .and_then(|q| paths::scoped_files(q, &pool, options, allowed));
        let primary = module.and_then(|mut scope| {
            decision = paths::decisions(&mut scope, options);
            if qualified.is_some() {
                return None;
            }
            if decision.is_some() {
                // Preserve exact declarations even in a sibling file. A compact
                // branch alone can hide the requested setup and cleanup.
                if !scope.may_replace
                    || scope.named_pair(&docs)
                    || docs.iter().chain(&unranked).any(|d| scope.declares(d))
                {
                    return None;
                }
                return decision.take();
            }
            paths::scoped_calls(&scope, &docs, intent, options)
        });
        if let Some(out) = primary
            .or_else(|| roots::comparison(&docs, intent, options, allowed))
            .or_else(|| roots::shared_operation(&docs, intent, options, allowed))
            .or_else(|| owner_context::callable_example(&docs, intent, options, allowed))
        {
            if tracing {
                trace::results("selected", &out);
                trace::results("budget", &out);
            }
            return Some(Selection::Ranked(out));
        }
    }
    let best = docs.first()?;
    if dotted.is_none()
        && outline
        && !bare
        && !has_base
        && cached.is_none_or(|c| c.block_identifiers.is_empty() && c.coverage.is_empty())
    {
        if let Some(mut out) = exports::entry::select(&pool, &docs, allowed, intent, options) {
            if tracing {
                trace::results("selected", &out);
            }
            budget_context(&mut out, options, intent);
            if uncertain_owner {
                qualified::mark_candidates(&mut out);
            }
            if tracing {
                trace::results("budget", &out);
            }
            return Some(Selection::Ranked(out));
        }
    }
    let matches = best.frequency.iter().filter(|&&v| v > 0.).count();
    let exact_name = best.exact_name;
    let supported_question = intent.question
        && matches + best.scope_hits >= 2
        && (best.name_hits >= 1.
            || best.distinguishes_cases
            || super::fallback::has_local_evidence(&best.code, &intent.terms)
            || matches >= 3 && (best.doc_hits >= 2 || best.branch_doc_hits >= 2));

    let needs_replacement = matches == 0
        || (!intent.forced
            && !exact_name
            && !has_base
            && !supported_question
            && qualified.is_none()
            && (intent.identifier.is_some()
                || best.name_hits == 0.
                || matches < 2
                || matches * 2 < intent.terms.len()));
    let lexical_fallback = outline
        && follow_calls
        && intent.question
        && member.is_none()
        && dotted.is_none()
        && intent.identifier.is_none()
        && !options.exact
        && !options.no_merge
        && !options.lsp;
    let rescued = (needs_replacement && lexical_fallback)
        .then(|| pair::caller(&docs, options))
        .flatten();
    if let Some(i) = rescued {
        docs[..=i].rotate_right(1);
    }
    let needs_replacement = needs_replacement && rescued.is_none();
    if standalone_identifier
        && method_scope
        && docs
            .iter()
            .filter(|d| !d.test && Some(d.name.as_str()) == spelling)
            .take(3)
            .any(identifiers::shared_line)
    {
        // The normal lexical renderer can keep the entire shared row.
        return None;
    }
    let best = docs.first()?;
    let replacement = member
        .as_ref()
        .filter(|_| {
            uncertain_owner
                && !has_base
                && cached.is_none_or(|c| c.block_identifiers.is_empty() && c.coverage.is_empty())
        })
        .and_then(|member| heritage::binding::find(member, &docs));
    // Long questions can lose the operation's terms from the bounded
    // scoring mask. An unambiguous direct declaration verified against
    // the original query is stronger evidence than a lexical sibling.
    let recover_member = needs_replacement
        && outline
        && !bare
        && !has_base
        && dotted.is_none()
        && best.name_hits == 0.
        && best.eligible
        && !best.lexical_owner
        && resolution.as_ref().is_some_and(|r| r.verified)
        && member.as_ref().is_some_and(|m| {
            qualified::owner(best) == m.scope
                && best.name.trim_start_matches('.') == m.name
                && intent.clipped_name(&options.queries[0], m.name)
        })
        && cached.is_none_or(|c| c.block_identifiers.is_empty() && c.coverage.is_empty());
    if !bare && needs_replacement && !recover_member && replacement.is_none() {
        // Promoting a wrapper can consume the last strong definition on
        // page one. Prefer its direct dependency to a weak lexical fallback.
        if let Some(cache) = cached.filter(|_| outline && intent.question) {
            if let Some(prior) = cache.coverage.iter().find(|p| p.linked) {
                let mut tail = continuation::resume(prior, cache, allowed, intent, options);
                budget_context(&mut tail, options, intent);
                if !tail.is_empty() {
                    return Some(Selection::Ranked(tail));
                }
            }
        }
        // A list of identifiers can be a strong match collectively even
        // when no single declaration covers the other names. Only use
        // the complete ranked prefix on a fresh, bounded search.
        if outline
            && follow_calls
            && !intent.question
            && intent.identifier.is_none()
            && unranked.is_empty()
        {
            return roots::group(&docs, &pool, intent, options, allowed, roots).or_else(|| {
                if member.is_some() || dotted.is_some() || options.lsp {
                    return None;
                }
                concentration::select(&docs, &pool, intent, options, allowed)
            });
        }
        if lexical_fallback {
            return Some(Selection::Lexical(paths::Pool(docs)));
        }
        return None;
    }
    let threshold = if intent.identifier.is_some() {
        30
    } else {
        FULL_LINES
    };
    let big = best.lines.1 - best.lines.0 >= threshold || best.code.len() > FULL_BYTES;
    let over = !fits(&best.code, options);
    let role = if big || over {
        ContextRole::Focused
    } else {
        ContextRole::Primary
    };
    let mut primary = result(best, role, intent);
    primary.owner_resolution = resolution
        .as_mut()
        .and_then(|r| r.detail.take())
        .map(Box::new);
    // Reuse the same AST analysis and term masks for every budget attempt.
    let slice = if role == ContextRole::Focused {
        slicing::Slice::for_body(&best.path, best.lines, &best.code, intent)
    } else {
        None
    };
    let anchors =
        |limit| code_anchors(&best.code, best.header_lines, intent, limit, slice.as_ref());
    if role == ContextRole::Focused {
        // Each anchor can bring guards and dependencies into the excerpt.
        let deep = intent.question && best.lines.1 - best.lines.0 > FULL_LINES * 3;
        let mut rows = anchors(if deep { 8 } else { 12 });
        // When an entire method fits but the renderer still compacts it,
        // retain literal hits on this page. Compaction consumes the span
        // for subsequent pages, including any matches it leaves out.
        if !over && spelling == Some(best.name.as_str()) {
            // Count each literal source row once. Split terms can match
            // the same row several times, or only match part of the name.
            let literal = best
                .code
                .lines()
                .enumerate()
                .filter_map(|(i, line)| types::mentions(line, &best.name).then_some(i))
                .take(32);
            rows.extend(literal);
            rows.sort_unstable();
            rows.dedup();
        }
        primary.matched_lines = Some(rows);
    }

    if over {
        // Retain the most informative anchors as the budget shrinks. Reuse
        // the same AST renderer so that line positions and guards survive.
        let mut compacted = None;
        // As a last resort keep the statement and enclosing control flow
        // without recursively pulling in assignments from the entire scope.
        for (limit, dependencies) in [
            (12, true),
            (6, true),
            (4, true),
            (2, true),
            (1, true),
            (1, false),
        ] {
            if limit != 12 && dependencies {
                primary.matched_lines = Some(anchors(limit));
            }
            let compact = super::search_output::compact_outline(&primary, dependencies);
            if fits(&compact, options) {
                compacted = Some(compact);
                break;
            }
        }
        primary.code = compacted?;
        primary.matched_lines = None;
    }
    let direct_name = spelling.filter(|s| {
        standalone_identifier && *s == best.name && method_scope && exact_name && !intent.plain_name
    });
    let mut out = vec![primary];
    if dotted.is_none() && (bare || recover_member) && options.max_results == Some(1) {
        out[0].rank = Some(1);
        return Some(Selection::Ranked(out));
    }
    let expand = options.max_results != Some(1);
    let selected_lines =
        (role == ContextRole::Focused && (expand || dotted.is_some())).then(|| {
            let primary = &out[0];
            let sources = super::search_output::create_file_content_cache(&[primary]);
            super::search_output::collect_outline_lines(primary, &primary.file, &sources)
                .0
                .into_iter()
                .filter_map(|(n, _)| n.checked_sub(primary.lines.0))
                .collect::<Vec<_>>()
        });
    if dotted
        .is_some_and(|token| !qualified::supported(best, &docs, token, selected_lines.as_deref()))
    {
        return None;
    }
    let keywords = !intent.forced
        && !intent.question
        && intent.identifier.is_none()
        && cached.is_none_or(|c| c.coverage.is_empty());
    if expand {
        out.extend(support::supporting_context_with_ranking(
            &best.path,
            best.lines,
            options.allow_tests,
            selected_lines.as_deref(),
            true,
            intent.question,
        ));
        let imports = related::dependencies_with_local(
            &out[0],
            selected_lines.as_deref(),
            allowed,
            options.allow_tests,
            &intent.terms,
            &out[1..],
        );
        // A bare lookup has no other requested behavior. A recovered
        // member has insufficient lexical evidence for sibling selection.
        // In both cases keep only the declaration and its dependencies.
        if bare || recover_member {
            out.extend(imports);
            if follow_calls {
                heritage::add_parent(&mut out, &docs, allowed, options);
                graph::forwarded(&mut out, allowed, options, intent);
            }
            if tracing {
                trace::results("selected", &out);
            }
            budget_context(&mut out, options, intent);
            if let Some(proof) = resolution {
                heritage::append_headers(&mut out, proof.headers, options);
            }
            if tracing {
                trace::results("budget", &out);
            }
            for (i, hit) in out.iter_mut().enumerate() {
                hit.rank = Some(i + 1);
            }
            return Some(Selection::Ranked(out));
        }
        for start in &best.steps {
            if let Some(step) = docs
                .iter()
                .find(|d| d.path == best.path && d.lines.0 == *start)
            {
                if step.code.len() <= FULL_BYTES
                    && !out
                        .iter()
                        .any(|r| r.lines.0 == *start && Path::new(&r.file) == best.path.as_path())
                {
                    out.push(result(step, ContextRole::Support, intent));
                }
            }
        }
        out.extend(imports);
        if let Some(caller) = caller_excerpt(best, &docs, intent) {
            if !out
                .iter()
                .any(|hit| hit.file == caller.file && hit.lines.0 == caller.lines.0)
            {
                out.push(caller);
            }
        }
        let primary = if intent.identifier.is_none() {
            // A qualifier identifies the requested operation. Once that
            // operation is shown, its namespace alone is not new evidence.
            let scope = member
                .as_ref()
                .filter(|m| best.name.trim_start_matches('.') == m.name)
                .map_or(0, |m| term_mask(m.scope, &intent.terms));
            scope | coverage::primary_terms(&out[0], selected_lines.as_deref(), intent)
        } else {
            0
        };
        coverage::complement(&docs, intent, selected_lines.as_deref(), &mut out, primary);
        // A small predicate or conversion can be the decision inside
        // a delegate. Follow at most one more local edge. Prefer a small
        // answer to a second layer of types, constants or broad utilities.
        let short = best.lines.1 - best.lines.0 <= 8;
        let extend = keywords
            && outline
            && !options.lsp
            && out.len() < options.max_results.unwrap_or(usize::MAX)
            && cached.is_none_or(|c| c.block_identifiers.is_empty());
        if short || intent.question || extend {
            let mut next = vec![];
            for wrapper in out
                .iter()
                .skip(1)
                .filter(|r| {
                    r.context_role == Some(ContextRole::Support)
                        && !r.code.contains(" omitted ...")
                        && r.code.contains('(')
                        && (r.node_type.contains("function")
                            || r.node_type.contains("method")
                            || r.node_type == "export_statement")
                        && (intent.question && r.lines.1 - r.lines.0 <= 24
                            || short && r.lines.1 - r.lines.0 <= 4
                            || extend
                                && r.call_site.is_some()
                                && r.lines.1 - r.lines.0 <= 8
                                && r.code.len() <= 800)
                })
                .take(5)
            {
                let children = support::supporting_context(
                    Path::new(&wrapper.file),
                    wrapper.lines,
                    options.allow_tests,
                    None,
                    false,
                );
                for child in children {
                    if out
                        .iter()
                        .any(|r| r.file == child.file && r.lines.0 == child.lines.0)
                    {
                        continue;
                    }
                    // For longer keyword results spend spare capacity only on
                    // a small value used by the wrapper, never a side effect.
                    if !intent.question
                        && (!short || wrapper.lines.1 - wrapper.lines.0 > 4)
                        && (child.lines.1 - child.lines.0 > 7
                            || child.code.len() > 600
                            || !graph::callable(&child)
                            || !fits_page(&out, None, &child.code, options)
                            || !graph::value_call(best, wrapper, &child).unwrap_or(false))
                    {
                        continue;
                    }
                    let evidence = coverage::coverage(&child.code, intent);
                    let small = (child.lines.1 - child.lines.0 <= 8
                        || intent.question && child.lines.1 - child.lines.0 < 20 && evidence != 0)
                        && child.code.len() < 1200
                        && (wrapper.lines.1 - wrapper.lines.0 <= 12 || evidence & !primary != 0);
                    let decision = intent.question
                        && (evidence & !primary != 0
                            || evidence.count_ones() >= 2 && wrapper.code.contains("=>"))
                        && child.lines.1 - child.lines.0 < FULL_LINES
                        && wrapper.lines.1 - wrapper.lines.0 <= 8
                        && child.code.len() <= FULL_BYTES;
                    if (small || decision)
                        && (child.node_type.contains("function")
                            || child.node_type.contains("method"))
                        || wrapper.lines.1 - wrapper.lines.0 <= 4
                            && best.lines.1 - best.lines.0 <= 8
                            && child.code.len() <= FULL_BYTES
                    {
                        let priority = (
                            // A short guard may decide the entire result.
                            // Prefer it to another copy of the same operation.
                            std::cmp::Reverse((evidence & !primary).count_ones() >= 2),
                            std::cmp::Reverse(child.lines.1 - child.lines.0 <= 8),
                            std::cmp::Reverse((evidence & !primary).count_ones()),
                            child.code.len(),
                        );
                        next.push((priority, child));
                    }
                }
            }
            if let Some((_, helper)) = next.into_iter().min_by_key(|(priority, _)| *priority) {
                out.push(helper);
            }
        }
        graph::complete(
            &mut out,
            &docs,
            intent,
            allowed,
            options.allow_tests,
            primary,
            selected_lines.as_deref(),
        );
        if tracing {
            trace::results("connected", &out);
        }
        coverage::prune_branch_targets(&mut out, &docs, intent);
        let joint = outline
            && intent.question
            && intent.identifier.is_none()
            && !intent.forced
            && !best.test
            && cached.is_none_or(|cache| cache.coverage.is_empty());
        let mut covered = if joint {
            out[1..].iter().fold(primary, |bits, hit| {
                bits | coverage::coverage(&hit.code, intent)
            })
        } else {
            coverage::order(&mut out, intent, primary)
        };
        if options.lsp
            && direct_name.is_none()
            && (joint || out.len() < options.max_results.unwrap_or(usize::MAX))
        {
            if let Some(hit) = lsp::resolve(&docs, selected_lines.as_deref(), &out, intent) {
                covered |= coverage::coverage(&hit.code, intent);
                out.push(hit);
            }
        }
        // A continuation has its own promotion step that also looks for
        // importing callers. Do not consume its local candidate early.
        let mut origins = Vec::new();
        if joint {
            origins.resize(out.len(), selector::Origin::Local);
        }
        let mut focus = None;
        let covered = if cached.is_none_or(|cache| cache.coverage.is_empty()) {
            let covered =
                siblings::expand(&mut out, &docs, intent, selected_lines.as_deref(), covered);
            if joint {
                graph::upstream(&mut out, &docs, intent);
                exception::expand(&mut out, &docs, intent, &options.queries[0]);
                origins.resize(out.len(), selector::Origin::Related);
            }
            let (covered, visible_calls) = graph::expand_files(
                &mut out,
                &docs,
                intent,
                allowed,
                options,
                selected_lines.as_deref(),
                covered,
                joint.then_some(&mut origins),
            );
            if joint {
                focus = visible_calls.and_then(|calls| graph::Focus::new(best, calls, options));
            }
            if joint || out.len() < options.max_results.unwrap_or(usize::MAX) {
                graph::short_operations(
                    &mut out,
                    &docs,
                    intent,
                    options,
                    covered,
                    joint,
                    focus.as_ref(),
                )
            } else {
                covered
            }
        } else {
            covered
        };
        if joint {
            origins.resize(out.len(), selector::Origin::Lexical);
            if let Some(hit) = stateflow::writer(&out, &docs, intent) {
                out.push(hit);
                origins.push(selector::Origin::Related);
            }
        }
        // Ambiguous names/close scores get navigable alternatives, never another
        // entire file or a second copy of an included helper.
        let mut alternatives = 0;
        let comparable = if intent.question {
            best.score
        } else {
            best.score - best.scope_score
        };
        for other in docs.iter().skip(1).take(8) {
            let signature_only =
                runtime && other.runtime_row == Some(best.name_row) && other.path == best.path;
            if intent.question && signature_only {
                continue;
            }
            let same_name = other.name.eq_ignore_ascii_case(&best.name);
            let novel = intent.question
                && other
                    .frequency
                    .iter()
                    .enumerate()
                    .any(|(i, tf)| *tf > 0. && covered & (1 << i) == 0);
            let threshold = if novel && alternatives == 0 {
                0.75
            } else {
                0.90
            };
            if other.score <= 0.
                || (!same_name && (exact_name || other.score < comparable * threshold))
                || (intent.question && !same_name && (alternatives > 0 || !novel && out.len() > 2))
                || (other.test && !best.test)
            {
                continue;
            }
            if out
                .iter()
                .any(|r| Path::new(&r.file) == other.path.as_path() && r.lines.0 == other.lines.0)
            {
                continue;
            }
            // For a behavior question a short, closely ranked candidate can
            // settle the question more cheaply than a hint and a second read.
            if (intent.question
                || intent.terms.len() >= 3 && !intent.forced && intent.identifier.is_none())
                && alternatives < 2
                && !other.ambiguous
                && other.lines.1 - other.lines.0 < 32
                && other.code.len() <= 2400
                && other.score >= comparable * 0.75
                && cached.is_none_or(|cache| cache.coverage.is_empty())
                && !out.iter().any(|hit| {
                    Path::new(&hit.file) == other.path.as_path()
                        && hit.lines.0 <= other.lines.1
                        && other.lines.0 <= hit.lines.1
                })
            {
                let (body, branch) = siblings::body_evidence(other, intent);
                let useful = body != 0
                    && (novel
                        || branch && other.name_hits >= 1.
                        || (body & !covered) != 0 && body.count_ones() >= 2);
                let named = !same_name
                    && !intent.question
                    && (best.owner.is_empty() && other.owner.is_empty() || best.same_type(other))
                    && coverage::spelled_out(other, options);
                let wrong_owner = same_name
                    && !novel
                    && body & !covered == 0
                    && coverage::unrequested_owner(best, other, &out[0], options);
                if named || useful && !wrong_owner {
                    out.push(result(other, ContextRole::Support, intent));
                    alternatives += 1;
                    continue;
                }
            }
            let mut alternative = result(other, ContextRole::Alternative, intent);
            if signature_only {
                // Same scope as the selected implementation. A direct lookup
                // still shows the signatures without suggesting a scope switch.
                alternative.matched_lines = Some(Vec::new());
            }
            if intent.question {
                // Preserve the source span of the implementation behind this
                // signature. The body stays eligible on subsequent pages.
                // Only actionable evidence missing from the selected results
                // can justify recommending another read.
                alternative.lines = other.lines;
                // A different parameter alone rarely justifies another
                // read. Require stronger coverage in the public signature.
                let signature =
                    |doc: &Candidate| coverage::coverage(&doc.signature, intent).count_ones();
                alternative.matched_lines = Some(
                    if same_name
                        && other.owner != best.owner
                        && other.lines.1 - other.lines.0 < 24
                        && coverage::coverage(&other.owner, intent) & !covered != 0
                    {
                        vec![0]
                    } else if signature(other) > signature(best).max(1) {
                        coverage::missing_evidence(other, intent, covered)
                    } else {
                        Vec::new()
                    },
                );
            }
            if outline
                && intent.question
                && !other.name.contains("::")
                && (other.lines.1 - other.lines.0 >= FULL_LINES
                    || !other.calls.iter().any(|(name, _, _)| name == &best.name))
                && cached.is_none_or(|cache| cache.coverage.is_empty())
            {
                graph::outcome(&mut alternative, other);
            }
            out.push(alternative);
            alternatives += 1;
            if alternatives == 2 {
                break;
            }
        }
        if joint {
            origins.resize(out.len(), selector::Origin::Lexical);
            selector::pack(
                &mut out,
                &docs,
                intent,
                options,
                primary,
                selected_lines.as_deref(),
                &origins,
            );
            upstream::predicate(&mut out, &docs, options, intent);
            sections::append(&mut out, &docs, intent, options, selected_lines.as_deref());
            regions::trim(&mut out, &docs);
            regions::append(&mut out, &docs, intent, options);
            decisions::expand(
                &mut out,
                &docs,
                intent,
                options,
                selected_lines.as_deref(),
                focus.as_ref(),
            );
            if out.len() < options.max_results.unwrap_or(usize::MAX) {
                exception::append_import(&mut out, best, selected_lines.as_deref());
            }
            if cached.is_none_or(|c| c.block_identifiers.is_empty()) {
                pair::prioritize_member(&mut out, &docs, intent, options);
            }
        }
    }
    if let Some(cache) = cached {
        out.retain(|r| !cache.is_cached(&cache::generate_cache_key(r)));
        if outline
            && intent.question
            && !cache.coverage.is_empty()
            && (out.is_empty() || options.max_results != Some(1))
        {
            let mut extra = continuation::previous(cache, allowed, intent, options);
            if let Some(hit) = continuation::alternative(&docs, &out, intent, cache) {
                // Promoting a short definition consumes its session entry. Resolve
                // its caller now so that this edge isn't lost on the next page.
                let promoted = docs.iter().skip(1).take(8).find(|d| {
                    d.lines.1 - d.lines.0 < 32
                        && Path::new(&hit.file) == d.path.as_path()
                        && d.lines == hit.lines
                });
                let mask = term_mask(&hit.code, &intent.terms);
                extra.push(hit);
                if let Some(secondary) = promoted {
                    if let Some(caller) = caller_excerpt(secondary, &docs, intent) {
                        extra.push(caller);
                    } else {
                        graph::caller(
                            &mut extra,
                            &docs,
                            intent,
                            allowed,
                            options.allow_tests,
                            secondary,
                            mask,
                        );
                    }
                }
            }
            for hit in extra {
                if cache.is_cached(&cache::generate_cache_key(&hit)) {
                    continue;
                }
                if out.iter().any(|r| {
                    r.context_role != Some(ContextRole::Alternative)
                        && r.file == hit.file
                        && r.lines.0 <= hit.lines.1
                        && hit.lines.0 <= r.lines.1
                }) {
                    continue;
                }
                out.retain(|r| {
                    r.context_role != Some(ContextRole::Alternative)
                        || r.file != hit.file
                        || r.lines.1 < hit.lines.0
                        || hit.lines.1 < r.lines.0
                });
                let at = out
                    .iter()
                    .position(|r| r.context_role == Some(ContextRole::Alternative))
                    .unwrap_or(out.len());
                out.insert(at, hit);
            }
        }
    }
    // A focused body can fit by itself yet leave too little room for
    // helpers. Only materialize it here if the page is under pressure.
    // Otherwise keep normal render-time formatting and avoid a second parse.
    if outline
        && out.len() > 1
        && out[0].context_role == Some(ContextRole::Focused)
        && out[0].matched_lines.is_some()
    {
        let page = || out.iter().take(options.max_results.unwrap_or(usize::MAX));
        if options
            .max_bytes
            .is_some_and(|n| page().map(|h| h.code.len()).sum::<usize>() > n)
            || options
                .max_tokens
                .is_some_and(|n| page().map(|h| count_block_tokens(&h.code)).sum::<usize>() > n)
        {
            let compact = super::search_output::compact_outline(&out[0], true);
            if compact.len() < out[0].code.len() && fits(&compact, options) {
                out[0].code = compact;
                out[0].matched_lines = None;
            }
        }
    }
    if qualified.is_some_and(|i| i > 0) {
        qualified::prune(&mut out, &docs, options);
    }
    // Only spend spare capacity after ordinary selection. Recheck cache
    // coordinates even for a helper recovered outside the ranked list.
    if keywords && !out.is_empty() {
        let limit = options.max_results.unwrap_or(usize::MAX);
        let available = |hit: &SearchResult| {
            !cached.is_some_and(|c| c.is_cached(&cache::generate_cache_key(hit)))
        };
        if out.len() < limit {
            if let Some(hit) =
                invoked::follow(&out, &docs, options, intent, allowed).filter(available)
            {
                out.push(hit);
            }
        }
        if out.len() < limit {
            let remaining = limit - out.len();
            let related = cooccurrence::find(&out, &docs, options, intent);
            out.extend(related.into_iter().filter(available).take(remaining));
        }
        if out.len() < limit {
            if let Some(hit) = edges::find(&out, &docs, options, intent).filter(available) {
                out.push(hit);
            }
        }
        if out.len() < limit {
            if let Some(hit) = complement::find(&out, &docs, options, intent).filter(available) {
                out.push(hit);
            }
        }
        if outline && out.len() < limit {
            if let Some(hit) =
                requested::find(&out, &docs, options, intent, allowed).filter(available)
            {
                out.push(hit);
            }
        }
    }
    if follow_calls {
        heritage::add_parent(&mut out, &docs, allowed, options);
        graph::forwarded(&mut out, allowed, options, intent);
    }
    if tracing {
        trace::results("selected", &out);
    }
    budget_context(&mut out, options, intent);
    if outline && keywords {
        within::restore(&mut out, &docs, options);
        if cached.is_none_or(|c| c.block_identifiers.is_empty()) {
            companion::append(&mut out, &docs, options, intent);
            paired_state::append(&mut out, &docs, options, intent);
            ruby_alias::append(&mut out, &docs, options, intent);
            requested::methods(&mut out, &docs, options, intent);
            initialize::append(&mut out, &docs, options, intent);
            dispatcher::append(&mut out, &docs, options, intent, allowed);
            edges::complete(&mut out, &docs, options, intent, allowed);
            requested::entry(&mut out, &docs, options, intent, allowed);
            selector::connected::append(&mut out, &docs, intent, options, allowed);
            prototypes::append(&mut out, &docs, options, intent, allowed);
            handoff::suggest(&mut out, &docs, options);
        }
    }
    if outline
        && !intent.forced
        && intent.identifier.is_none()
        && cached
            .is_none_or(|cache| cache.block_identifiers.is_empty() && cache.coverage.is_empty())
        && out.len() < options.max_results.unwrap_or(usize::MAX)
    {
        if let Some(hit) = related::commonjs::constructor(&out, allowed, &intent.terms)
            .or_else(|| related::commonjs::decision(&out, allowed, &intent.terms))
            .filter(|hit| fits_page(&out, None, &hit.code, options))
        {
            out.push(hit);
        }
    }
    if exact_name && !intent.forced && intent.identifier.is_some() {
        forwarding::expose(&mut out, &docs, options, cached);
        let setting = spelling.filter(|s| *s == best.name && (!options.lsp || method_scope));
        if let Some(mut group) = qualified::complete(bare_methods, &out, best, options) {
            if let Some(name) = setting {
                let n = group.len();
                consumers::append(&mut group, &docs, name, intent, options);
                if group.len() > n && !super::search_output::choices_fit(&group, options) {
                    group.truncate(n);
                }
                if standalone_identifier {
                    identifiers::complete(&mut group, &docs, name, intent, options);
                }
            }
            return Some(Selection::Ranked(group));
        }
        if outline && cached.is_none_or(|c| c.block_identifiers.is_empty() && c.coverage.is_empty())
        {
            forwarding::checked_helper(&mut out, &docs, options);
            if let Some(name) = setting {
                consumers::append(&mut out, &docs, name, intent, options);
                consumption::append(&mut out, &docs, name, intent, options, allowed);
            }
        }
    }
    if outline
        && intent.question
        && intent.identifier.is_none()
        && !intent.forced
        && cached.is_none_or(|c| c.coverage.is_empty())
    {
        let shown = options.max_results.unwrap_or(out.len()).min(out.len());
        suggest_delegate(&mut out[..shown], &docs, intent);
        first::append(&mut out, &docs, options, intent);
        if cached.is_none_or(|c| c.block_identifiers.is_empty()) {
            selector::connected::append(&mut out, &docs, intent, options, allowed);
            residual::append(&mut out, &docs, options, intent, allowed);
            arguments::restore(&mut out, options, intent);
            arguments::values(&mut out, options, intent);
        }
    }
    if outline
        && (keywords || intent.question && intent.identifier.is_none() && !intent.forced)
        && cached.is_none_or(|c| c.block_identifiers.is_empty() && c.coverage.is_empty())
    {
        if member.is_none() && !uncertain_owner && !inherited {
            named_units::append(&mut out, &pool, &docs, options, allowed);
        }
        exports::append(&mut out, &docs, options, intent, allowed);
        if keywords {
            cluster::append(&mut out, &docs, options, intent, allowed);
        }
        explicit::append(&mut out, &docs, options, intent, allowed);
        if member.is_none() && intent.question && !intent.forced && intent.identifier.is_none() {
            explicit::requested(&mut out, &docs, options, intent, allowed);
        }
        exports::constructed(&mut out, &docs, options, allowed);
        if !uncertain_owner && !inherited && out.len() < options.max_results.unwrap_or(usize::MAX) {
            upstream::append(&mut out, &docs, options, intent);
            downstream::append(&mut out, &docs, intent, options, allowed);
        }
        if intent.question {
            if let [q] = options.queries {
                if let Some(pair) = pair::names(q) {
                    pair::extend(
                        &mut out,
                        &pool,
                        &docs,
                        options,
                        pair,
                        member.is_none() && !uncertain_owner && !inherited,
                    );
                }
            }
        }
        if !uncertain_owner && !inherited {
            selector::connected::trace_visible(&mut out, &docs, options, intent, allowed);
            continuity::consolidate(&mut out, &docs, options, intent);
        }
        if keywords && !uncertain_owner && !inherited && member.is_none() {
            joint::append(&mut out, &docs, options, intent, allowed);
        }
        if !uncertain_owner && !inherited && member.is_none() {
            call_flow::append(&mut out, &docs, options, intent, allowed);
        }
        excerpt::complete(&mut out, &docs, options);
        navigation::offer_reads(&mut out, &docs, options, allowed, keywords);
        if keywords && !uncertain_owner && !inherited && member.is_none() {
            competition::promote(&mut out, &docs, options, intent, allowed, false);
        }
        if !uncertain_owner && !inherited && member.is_none() {
            roots::include(&mut out, &docs, intent, options, allowed);
            roots::counterpart(&mut out, &docs, intent, options, allowed);
            neighborhood::append(&mut out, &docs, intent, options, allowed);
            if intent.question {
                delegation::append(&mut out, &docs, options, intent, allowed);
            }
        }
        if !uncertain_owner && !inherited {
            within::bridge(&mut out, &docs, options);
            if member.is_none() {
                named_units::trim_pair(&mut out, &docs, options);
                if !intent.forced {
                    instantiation::append(&mut out, &docs, options, allowed);
                    settings::append(&mut out, &docs, options, allowed);
                    if let Some(complete) = roots::operations(&out, &docs, intent, options, allowed)
                    {
                        out = complete;
                    }
                    owner_context::append(&mut out, &docs, &unranked, intent, options, allowed);
                    flow::append(&mut out, &docs, intent, options, allowed);
                    if intent.question || keywords {
                        edges::input(&mut out, &docs, options, intent, allowed);
                    }
                    local_ops::restore(&mut out, &docs, options, allowed);
                    if keywords {
                        competition::promote(&mut out, &docs, options, intent, allowed, true);
                        if spelling.is_some() {
                            roots::declarations(
                                &mut out,
                                &docs,
                                intent,
                                options,
                                allowed,
                                pool.len() <= CANDIDATE_FILES,
                            );
                        }
                    }
                }
            }
        }
    }
    if outline
        && follow_calls
        && !inherited
        && member.is_none()
        && (keywords || intent.question && intent.identifier.is_none())
    {
        if let Some(hit) = requested::reverse::find(&out, &docs, intent, options, allowed) {
            out.push(hit);
        }
    }
    if outline
        && follow_calls
        && !inherited
        && !uncertain_owner
        && member.is_none()
        && intent.question
        && !intent.forced
        && intent.identifier.is_none()
    {
        field::follow(&mut out, &docs, intent, options, allowed);
        requested::expand_preview(&mut out, &docs, intent, options, allowed);
    }
    if outline && keywords && follow_calls && !inherited && member.is_none() {
        ruby_delegate::follow(&mut out, &docs, intent, options, allowed);
        input_bridge::follow(&mut out, &docs, intent, options, allowed);
    }
    if outline
        && follow_calls
        && !inherited
        && member.is_none()
        && intent.identifier.is_none()
        && (keywords || intent.question)
    {
        paths::complete(&mut out, &docs, intent, options, allowed, false);
        flow::checked::append(&mut out, &docs, intent, options, allowed);
    }
    if uncertain_owner {
        qualified::mark_candidates(&mut out);
        if let Some(pair) = replacement {
            let shown = heritage::binding::reorder(&mut out, pair, intent, options);
            if shown.is_none() && needs_replacement {
                return None;
            }
        }
    } else if inherited
        && cached.is_none_or(|c| c.block_identifiers.is_empty() && c.coverage.is_empty())
    {
        if let Some(proof) = resolution {
            heritage::append_headers(&mut out, proof.headers, options);
        }
    }
    if rescued.is_some() {
        if let Some(hit) = heritage::declaring_class(best) {
            heritage::append_headers(&mut out, vec![hit], options);
        }
    }
    if outline && keywords && follow_calls && member.is_none() {
        if let Some(hit) = selector::connected::receiver_header(&out, &docs, options, allowed) {
            heritage::append_headers(&mut out, vec![hit], options);
        }
    }
    if outline && follow_calls && !inherited && member.is_none() {
        lookalikes::prune(&mut out, &docs, intent, options);
        aliases::append(&mut out, &docs, options, allowed);
        if let Some(missing) = missing {
            missing.append(&mut out, options);
        }
        if intent.question && intent.identifier.is_none() && dotted.is_none() {
            module_read::offer(&mut out, &pool, allowed, intent, options);
        }
    }
    if let Some(mut hits) = decision {
        hits.retain(|hit| {
            !out.iter()
                .any(|r| roots::overlaps(r, Path::new(&hit.file), hit.lines))
        });
        let size = out.len();
        if !hits.is_empty() && size + hits.len() <= options.max_results.unwrap_or(usize::MAX) {
            out.extend(hits);
            if fits_page(&out, None, "", options) {
                let (first, extra) = out.split_at_mut(size);
                roots::refresh_reads(first, extra);
            } else {
                out.truncate(size);
            }
        }
    }
    if outline && !options.lsp && member.is_none() {
        conditions::attach(&mut out, &docs, options);
    }
    if let Some(hit) = lookup
        .filter(|q| best.name == q.spelling)
        .and_then(|q| q.companion)
    {
        if out.first().is_some_and(|r| {
            r.context_role == Some(ContextRole::Primary)
                && Path::new(&r.file) == best.path.as_path()
                && r.lines == best.lines
        }) && !out
            .iter()
            .any(|r| roots::overlaps(r, Path::new(&hit.file), hit.lines))
            && fits_page(&out, None, &hit.code, options)
        {
            out.push(hit);
        }
    }
    if let Some(name) = direct_name {
        identifiers::complete(&mut out, &docs, name, intent, options);
        // Do not budget a speculative LSP result ahead of a requested
        // implementation or an alternative. Resolve only a visible call.
        if options.lsp
            && out.len() < options.max_results.unwrap_or(usize::MAX)
            && out
                .first()
                .is_some_and(|h| h.lines == best.lines && Path::new(&h.file) == best.path.as_path())
        {
            if let Some(hit) = lsp::resolve(&docs, selected_lines.as_deref(), &out, intent) {
                out.push(hit);
                if !identifiers::fits(&out, options) {
                    out.pop();
                }
            }
        }
    }
    if outline
        && exact_name
        && !intent.forced
        && intent.identifier.is_some()
        && cached.is_none_or(|c| c.block_identifiers.is_empty() && c.coverage.is_empty())
    {
        navigation::uses(&mut out, &docs, intent, options, allowed);
    }
    if tracing {
        trace::results("budget", &out);
    }
    for (i, hit) in out.iter_mut().enumerate() {
        hit.rank = Some(i + 1);
    }
    if !deferred_tests.is_empty() {
        return Some(Selection::WithTests(out, deferred_tests));
    }
    Some(Selection::Ranked(out))
}

#[test]
fn distinguish_caller_requests_from_supplied_calls() {
    for q in [
        "When a worker uses localCache, what is returned on a miss?",
        "When a worker\tuses localCache, what is returned on a miss?",
        "If the loader calls fetchRows, how does it handle zero rows?",
        "A reader uses scanBlocks. Does it discard a partial block?",
        "Why is there an error when multiple references share one key?",
        "When parse calls split, under what conditions can it fail?",
    ] {
        assert!(!asks_for_usage(q, true), "{q}");
    }
    for q in [
        "Which function uses fetchRows?",
        "After the reader calls split, what calls flush?",
        "When a worker uses localCache, where is it called?",
        "Who calls a worker, and what happens to the data?",
        "Find all calls to load. How are they grouped?",
        "What calls reset. How does the caller handle an error?",
        "Trace calls to reset. Does it retry?",
        "If a handler calls verify, what other methods call verify?",
        "After a client uses readBytes, how many files invoke it?",
        "If multiple references to verify exist, where can I see them?",
        "After an adapter calls finish, what are the call sites?",
        "Count uses of cache. How does it grow?",
        "What has two references to a field?",
        "When an operation calls reset, what uses reset?",
        "When an operation calls reset, which component is responsible?",
        "When are references to a method imported?",
        "A loader calls readBytes. Which worker uses it?",
        "If the loader calls fetchRows, who calls the loader?",
    ] {
        assert!(asks_for_usage(q, true), "{q}");
    }
    assert!(asks_for_usage(
        "if a worker uses localCache, what is returned",
        false
    ));
}

#[test]
fn usage_subject_respects_operand_direction_and_query_syntax() {
    for q in [
        "Where is cache_entry used in a reader?",
        "Who calls cache_entry, and why?",
        "Which update path invokes cache_entry()?",
        "What Calls cache_entry?",
    ] {
        assert_eq!(
            usage_subject(q).as_ref().map(|r| r.name.as_str()),
            Some("cache_entry"),
            "{q}"
        );
    }
    for q in [
        "Who calls cache_entry and how does it use the result?",
        "Where is cache_entry called, and why can't it retry?",
        "How do callers of cache_entry handle errors?",
        "Who calls cache_entry and doesn't it retry?",
        "Which function calls cache_entry and does it exit on failure?",
    ] {
        let request = usage_subject(q).unwrap();
        assert_eq!(request.name, "cache_entry");
        assert!(request.followup);
    }
    for q in [
        "What is cache_entry used for?",
        "Why is cache_entry used?",
        "What happens when client calls cache_entry?",
        "What calls retry in chosen_code and why?",
        "What does cache_entry call and why?",
        "Who calls cache_entry from other_path?",
        "Who calls cache_entry AND why?",
        "Who calls cache_entry and how does it use other_path?",
        "Who calls cache_entry and why not test?",
        "Who calls cache_entry and how does it work and retry later?",
        "Where is cache_entry called and what follows OR retry?",
        "Where is cache_entry called and when file:worker.py?",
        "Which routine calls cache_entry and how does it work and retry?",
        "Who calls cache_entry and retry?",
        "Who calls cache_entry OR persist?",
        "Who calls cache_entry -test?",
        "Who calls \"cache_entry\"?",
        "Who calls cache_entry file:io.rs?",
        "Who calls cache_entry(x)?",
        "Who calls cache_entry | log?",
        "cache_entry and why?",
        "Who calls load?",
    ] {
        assert_eq!(usage_subject(q), None, "{q}");
    }
}

#[test]
fn caller_context_requires_one_target() {
    for q in [
        "Where is read_packet called? How does it handle errors?",
        "Who calls read_packet()? Why doesn't it retry?  ",
        "Who calls read_packet? What happens if it's empty?",
        "After the connection drops, which reader calls read_packet? Can it retry?",
        "When empty, during startup, who calls read_packet?",
    ] {
        let request = usage_subject(q).unwrap_or_else(|| panic!("{q}"));
        assert_eq!(request.name, "read_packet");
        assert_eq!(
            request.followup,
            q.trim_end_matches(['?', ' ']).contains('?')
        );
    }
    for q in [
        "Who calls read_packet? Who calls XMLParser?",
        "Who calls read_packet? Who calls shutdown?",
        "Who calls read_packet? Where is shutdown defined?",
        "Who calls read_packet? How does shutdown work?",
        "Who calls read_packet? What is shutdown?",
        "Who calls read_packet? I want the shutdown",
        "Who calls read_packet? What happens to shutdown?",
        "Who calls read_packet? How does the shutdown work?",
        "In shutdown, who calls read_packet?",
        "Who calls read_packet? How does the XMLParser work?",
        "Who calls read_packet? Does it invoke shutdown?",
        "List callers of XMLParser. Who calls read_packet?",
        "After fetchData, who calls read_packet?",
        "Who calls read_packet? OR shutdown",
        "Who calls read_packet? How does it handle file:cache?",
        "Who calls read_packet? How does it handle \"retry\"?",
        "Who calls read_packet? How does it handle Cache::empty?",
        "Who calls read_packet? How does it handle empty()?",
        "Who calls read_packet?How does it handle errors?",
    ] {
        assert_eq!(usage_subject(q), None, "{q}");
    }
}

#[test]
fn explicit_caller_preserves_operators_and_filters() {
    for query in [
        "caller:read",
        "  caller:_readPacket retry_queue  ",
        "caller:保存 再試行",
    ] {
        let request = usage_subject(query).unwrap();
        assert!(request.followup);
        assert_eq!(
            request.name,
            query
                .trim()
                .strip_prefix("caller:")
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap()
        );
    }
    for query in [
        "caller:",
        "caller: read",
        "caller:__",
        "caller:42",
        "caller:2read",
        "caller:AND",
        "caller:read AND foo",
        "caller:read or write",
        "caller:read -test",
        "caller:read path:src",
        "caller:read()",
        "caller:Client.read",
        "caller::read",
        "\"caller:read\"",
        "caller:read +write",
        "caller:read|write",
        "caller:read caller:write",
    ] {
        assert_eq!(usage_subject(query), None, "{query}");
    }
    assert!(usage_subject(&format!("caller:{}", "x".repeat(506))).is_none());
}
