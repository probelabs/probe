use super::query::QueryPlan;
#[cfg(feature = "bert-reranker")]
use probe_code::bert_reranker;
use probe_code::models::SearchResult;
use probe_code::ranking;
use std::path::Path;
use std::time::Instant;

// BM25 uses the lowercase, unsplit spelling of a quoted operand. Splitting
// and stemming document tokens can otherwise discard every block matching
// only that operand in a mixed query.
#[derive(Default)]
pub(super) struct Literals<'a> {
    positive: Vec<&'a str>,
    literal_only: std::collections::HashSet<&'a str>,
    ordinary: std::collections::HashSet<&'a str>,
    required: bool,
}

impl<'a> Literals<'a> {
    pub(super) fn for_query(plan: &'a QueryPlan, query: &str) -> Self {
        if !plan.exact && query.contains('"') {
            Self::mixed(plan)
        } else {
            Self::default()
        }
    }

    fn mixed(plan: &'a QueryPlan) -> Self {
        use probe_code::search::elastic_query::Expr::*;
        let mut terms = Self::default();
        let mut ordinary = std::collections::HashSet::new();
        let mut pending = vec![&plan.ast];
        while let Some(expr) = pending.pop() {
            match expr {
                And(a, b) | Or(a, b) => pending.extend([a.as_ref(), b.as_ref()]),
                Term {
                    exact: true,
                    field: None,
                    excluded,
                    required,
                    lowercase_keywords,
                    ..
                } => {
                    for keyword in lowercase_keywords {
                        if !keyword.is_empty() {
                            terms.literal_only.insert(keyword);
                            if !excluded && !plan.excluded_terms.contains(keyword) {
                                terms.required |= required;
                                terms.positive.push(keyword);
                            }
                        }
                    }
                }
                Term {
                    lowercase_keywords, ..
                } => ordinary.extend(lowercase_keywords.iter().map(String::as_str)),
            }
        }
        if ordinary.is_empty() {
            return Self::default();
        }
        // BM25 uses the same key for a stem and a literal with identical
        // spelling. Don't erase evidence for the ordinary operand.
        terms.literal_only.retain(|k| !ordinary.contains(k));
        terms.positive.retain(|k| terms.literal_only.contains(k));
        terms.positive.sort_unstable();
        terms.positive.dedup();
        terms.ordinary = ordinary;
        terms
    }

    // A stem or compound can put an apparent literal in matched_keywords
    // even when that spelling never occurs on a matched row.
    fn verified(&self, result: &mut SearchResult) -> (Vec<&'a str>, usize) {
        let mut pending: Vec<_> = self
            .positive
            .iter()
            .copied()
            .filter(|lower| {
                result
                    .matched_keywords
                    .as_ref()
                    .is_some_and(|keys| keys.iter().any(|k| k == *lower))
            })
            .collect();
        let mut verified = Vec::new();
        if let Some(rows) = &result.matched_lines {
            for (i, line) in result.code.lines().enumerate() {
                if pending.is_empty() {
                    break;
                }
                if rows.binary_search(&i).is_err() {
                    continue;
                }
                let lower_line = line.to_lowercase();
                pending.retain(|&lower| {
                    if lower_line.contains(lower) {
                        verified.push(lower);
                        false
                    } else {
                        true
                    }
                });
            }
        }
        // A result without matched rows cannot verify literal evidence.
        // Count each unsupported query term once, even for duplicate labels.
        if let Some(keys) = &mut result.matched_keywords {
            keys.retain(|k| {
                !self.literal_only.contains(k.as_str()) || verified.contains(&k.as_str())
            });
        }
        (verified, pending.len())
    }

    // Extraction has deduplicated the keys, including scanner hits that
    // tokenization split. Only freshly extracted blocks share this count.
    pub(super) fn extracted_count(&self, result: &mut SearchResult) -> Option<usize> {
        if self.literal_only.is_empty()
            || result.matched_lines.is_none()
            || !result
                .matched_keywords
                .as_ref()?
                .iter()
                .any(|k| self.literal_only.contains(k.as_str()))
        {
            return None;
        }
        let _ = self.verified(result);
        Some(result.matched_keywords.as_ref()?.len())
    }

    fn restore(&self, result: &mut SearchResult, tokens: &mut Vec<String>) {
        let (verified, unsupported) = self.verified(result);
        // The lexical AST already enforced negatives against the original
        // source. An unrelated stem must not veto the block during ranking.
        let mut rejected = std::collections::HashSet::new();
        tokens.retain(|s| {
            if !self.literal_only.contains(s.as_str()) || verified.contains(&s.as_str()) {
                true
            } else {
                if result.matched_keywords.is_none() && self.positive.contains(&s.as_str()) {
                    rejected.insert(s.clone());
                }
                false
            }
        });
        // Callers may supply their own independent totals or omit keyword
        // metadata. Discount only the distinct false positives we observed.
        let removed = unsupported + rejected.len();
        if let Some(count) = &mut result.block_unique_terms {
            *count = count.saturating_sub(removed);
        }
        // A block matching both operands must get the same literal key as
        // a block matching the phrase alone, including for document frequency.
        for &lower in &verified {
            if !tokens.iter().any(|s| s == lower) {
                tokens.push(lower.to_owned());
            }
        }
    }
}

/// Count the same normalized terms used for matching. A CLI search uses a
/// single input string even when the query contains many positive terms.
fn positive_term_count(plan: &QueryPlan) -> usize {
    if plan.is_universal_query {
        return 0;
    }
    plan.term_indices
        .len()
        .saturating_sub(plan.excluded_terms.len())
}

/// Calculate coverage boost based on unique terms matched in the block
fn calculate_coverage_boost(block_unique_terms: Option<usize>, query_term_count: usize) -> f64 {
    let block_unique = block_unique_terms.unwrap_or(0) as f64;
    let query_count = query_term_count as f64;
    let coverage = if query_count > 0.0 {
        (block_unique / query_count).min(1.0)
    } else {
        0.0
    };
    // Exponential coverage boost to strongly favor blocks matching more unique terms
    1.0 + coverage.powf(1.5) * 2.0 // Max 3x boost for 100% coverage
}

/// Calculate node type boost based on the type of code structure
fn calculate_node_type_boost(node_type: &str, lines: (usize, usize)) -> f64 {
    match node_type {
        // Function/method implementations are most relevant (2.0x boost)
        "function_item"
        | "function_declaration"
        | "method_declaration"
        | "function_definition"
        | "function_expression"
        | "arrow_function"
        | "method_definition"
        | "method"
        | "singleton_method"
        | "constructor_declaration" => 2.0,

        // Type definitions and implementations are highly relevant (1.8x boost)
        "impl_item"
        | "struct_item"
        | "class_declaration"
        | "type_definition"
        | "interface_declaration"
        | "class_specifier"
        | "struct_specifier"
        | "struct_declaration"
        | "interface_type"
        | "protocol_declaration"
        | "type_alias_declaration"
        | "typealias_declaration" => 1.8,

        // Enums, traits, and type specifications (1.6x boost)
        "enum_item"
        | "trait_item"
        | "enum_declaration"
        | "enum_specifier"
        | "type_declaration"
        | "type_spec"
        | "trait_declaration"
        | "extension_declaration"
        | "delegate_declaration" => 1.6,

        // Module, namespace, and package definitions (1.4x boost)
        "module"
        | "mod_item"
        | "namespace"
        | "namespace_declaration"
        | "namespace_definition"
        | "module_declaration"
        | "package_declaration" => 1.4,

        // Properties, constants, and event declarations (1.3x boost)
        "property_declaration"
        | "event_declaration"
        | "const_declaration"
        | "var_declaration"
        | "variable_declaration"
        | "constant_declaration"
        | "const_spec"
        | "var_spec" => 1.3,

        // Documentation blocks for functions (multi-line) (1.2x boost)
        "doc_comment" | "block_comment" if lines.1 - lines.0 > 3 => 1.2,

        // Export statements and declarations (1.1x boost)
        "export_statement" | "declare_statement" | "declaration" => 1.1,

        // Test code is less relevant (0.7x penalty)
        node_type if node_type.contains("test") || node_type.contains("Test") => 0.7,

        // Single line comments are least relevant (0.5x penalty)
        "line_comment" | "comment" | "//" | "/*" | "*/" => 0.5,

        // Other acceptable but less specific node types (1.0x - no change)
        "object"
        | "array"
        | "jsx_element"
        | "jsx_self_closing_element"
        | "property_identifier"
        | "class_body"
        | "class"
        | "identifier" => 1.0,

        // Default for any other node types
        _ => 1.0,
    }
}

/// Helper function to format duration in a human-readable way
fn format_duration(duration: std::time::Duration) -> String {
    if duration.as_millis() < 1000 {
        let millis = duration.as_millis();
        format!("{millis}ms")
    } else {
        let secs = duration.as_secs_f64();
        format!("{secs:.2}s")
    }
}

/// BM25 writes a ranked prefix into a fixed-size slice. When the ranker
/// drops documents, the remaining slots still contain arbitrary input rows,
/// including possible duplicates of the prefix. Never page those stale rows.
/// With no scored documents the slice still contains all original matches,
/// so keep the lexical fallback (e.g. a filename-only match).
pub(super) fn rank_candidates(
    results: &mut Vec<SearchResult>,
    queries: &[String],
    reranker: &str,
    question: Option<&str>,
    plan: &QueryPlan,
) {
    rank_search_results(results, queries, reranker, question, plan);
    if results.first().is_some_and(|r| r.rank != Some(usize::MAX)) {
        results.retain(|r| r.rank != Some(usize::MAX));
    }
}

// Recover only plain names from the original spelling. Walk the plan
// alongside the query so a discarded stopword cannot justify a block.
fn name_operands<'a>(query: &'a str, plan: &QueryPlan) -> Option<Vec<&'a str>> {
    use probe_code::search::elastic_query::Expr;
    if plan.exact || query.len() > 2048 {
        return None;
    }
    let mut words = query.split_whitespace();
    let mut pending = vec![&plan.ast];
    let mut names = Vec::new();
    while let Some(expr) = pending.pop() {
        match expr {
            Expr::Or(left, right) => {
                pending.push(right);
                pending.push(left);
            }
            Expr::Term {
                keywords,
                field: None,
                required: false,
                excluded: false,
                exact: false,
                ..
            } => {
                let word = words.next()?;
                if !super::definitions::bare_name(word) || names.len() >= 12 {
                    return None;
                }
                if !keywords.is_empty() {
                    names.push(word);
                }
                if !pending.is_empty() && words.next()? != "OR" {
                    return None;
                }
            }
            _ => return None,
        }
    }
    (words.next().is_none() && !names.is_empty()).then_some(names)
}

fn matched_name(hit: &SearchResult, names: &[&str]) -> bool {
    // Include combining marks and dollar signs in identifier boundaries.
    // PHP uses a leading dollar sign as a variable sigil.
    static WORD: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"[\w$]+").unwrap());
    let Some(offsets) = hit.matched_lines.as_deref().filter(|rows| !rows.is_empty()) else {
        return false;
    };
    let php = hit.file.ends_with(".php");
    hit.code.lines().enumerate().any(|(i, line)| {
        offsets.binary_search(&i).is_ok()
            && WORD.find_iter(line).any(|m| {
                let mut word = m.as_str();
                if php {
                    word = word.strip_prefix('$').unwrap_or(word);
                }
                names.iter().any(|name| {
                    word.eq_ignore_ascii_case(name)
                        || ((!word.is_ascii() || !name.is_ascii())
                            && word
                                .chars()
                                .flat_map(char::to_lowercase)
                                .eq(name.chars().flat_map(char::to_lowercase)))
                })
            })
    })
}

// An exact substring (e.g. ready? in already?) or a differently cased
// compound name can have no BM25 tokens in common with its query. Keep
// verified lexical hits behind scored ones before rewriting the slice.
fn preserve_unscored_matches(
    results: &[SearchResult],
    ranked: &[(usize, f64)],
    query: &str,
    plan: &QueryPlan,
    output: &mut Vec<SearchResult>,
) {
    if ranked.is_empty() || ranked.len() == results.len() {
        return;
    }
    let exact = plan.exact || super::query::is_exact_search(&plan.ast);
    let names = if exact {
        None
    } else if let Some(names) = name_operands(query, plan) {
        Some(names)
    } else {
        return;
    };
    let mut scored = vec![false; results.len()];
    for &(i, _) in ranked {
        scored[i] = true;
    }
    for (hit, present) in results.iter().zip(scored) {
        if present {
            continue;
        }
        let verified = if let Some(names) = &names {
            matched_name(hit, names)
        } else {
            // Exact queries already passed literal scanning and AST
            // filtering. No identifier boundary is required here.
            hit.matched_lines
                .as_ref()
                .is_some_and(|rows| !rows.is_empty())
                || hit.matched_by_filename == Some(true)
        };
        if verified {
            let mut kept = hit.clone();
            kept.score = Some(0.0);
            kept.bm25_score = None;
            output.push(kept);
        }
    }
}

/// Function to rank search results based on query relevance using various algorithms
pub fn rank_search_results(
    results: &mut [SearchResult],
    queries: &[String],
    reranker: &str,
    question: Option<&str>,
    plan: &QueryPlan,
) {
    let start_time = Instant::now();

    // Check if debug mode is enabled
    let debug_mode = std::env::var("PROBE_DEBUG").unwrap_or_default() == "1";

    if debug_mode {
        eprintln!(
            "DEBUG: Starting result ranking with {} results",
            results.len()
        );
        eprintln!("DEBUG: Using reranker: {reranker}");
        eprintln!("DEBUG: Queries: {queries:?}");
    }

    // Handle BERT-based reranking for MS-MARCO models
    if reranker == "ms-marco-tinybert"
        || reranker == "ms-marco-minilm-l6"
        || reranker == "ms-marco-minilm-l12"
    {
        handle_bert_reranking(
            results, queries, reranker, question, debug_mode, start_time, plan,
        );
        return;
    }

    // Combine all queries into a single string for ranking
    let query_combine_start = Instant::now();
    let combined_query = queries.join(" ");
    let query_combine_duration = query_combine_start.elapsed();

    if debug_mode {
        eprintln!(
            "DEBUG: Query combination completed in {} - Combined query: '{}'",
            format_duration(query_combine_duration),
            combined_query
        );
    }

    // Extract document texts for ranking, including filename in each document
    let document_extraction_start = Instant::now();
    // This ensures filename terms are considered in the ranking algorithms
    let documents: Vec<String> = results
        .iter()
        .map(|r| {
            let filename = Path::new(&r.file)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy();
            let mut doc = String::with_capacity(filename.len() + r.code.len() + 15);
            doc.push_str("// Filename: ");
            doc.push_str(&filename);
            doc.push('\n');
            doc.push_str(&r.code);
            doc
        })
        .collect();
    let documents_refs: Vec<&str> = documents.iter().map(|s| s.as_str()).collect();
    let document_extraction_duration = document_extraction_start.elapsed();

    if debug_mode {
        eprintln!(
            "DEBUG: Document extraction completed in {} - Extracted {} documents",
            format_duration(document_extraction_duration),
            documents.len()
        );
    }

    // Rank the documents
    let metrics_extraction_start = Instant::now();
    // Get metrics from the first result (assuming they're the same for all results in this set)
    let file_unique_terms = results.first().and_then(|r| r.file_unique_terms);
    let file_total_matches = results.first().and_then(|r| r.file_total_matches);
    let block_unique_terms = results.first().and_then(|r| r.block_unique_terms);
    let block_total_matches = results.first().and_then(|r| r.block_total_matches);
    let metrics_extraction_duration = metrics_extraction_start.elapsed();

    if debug_mode {
        eprintln!(
            "DEBUG: Metrics extraction completed in {}",
            format_duration(metrics_extraction_duration)
        );
        eprintln!(
            "DEBUG: Extracted metrics - file_unique_terms: {file_unique_terms:?}, file_total_matches: {file_total_matches:?}, block_unique_terms: {block_unique_terms:?}, block_total_matches: {block_total_matches:?}"
        );
    }

    // Extract pre-tokenized content if available
    let tokenized_extraction_start = Instant::now();
    let literals = Literals::for_query(plan, &combined_query);
    let mut pre_tokenized: Vec<Vec<String>> = results
        .iter()
        .filter_map(|r| r.tokenized_content.clone())
        .collect();
    if !literals.literal_only.is_empty() {
        if pre_tokenized.len() != results.len() {
            pre_tokenized = results
                .iter()
                .zip(&documents)
                .map(|(r, doc)| {
                    r.tokenized_content
                        .clone()
                        .unwrap_or_else(|| ranking::tokenize(doc))
                })
                .collect();
        }
        // With no scoring keys at all, the existing fallback preserves
        // every lexical block. Repairing only a subset would drop the rest.
        if literals.required
            || pre_tokenized.iter().flatten().any(|s| {
                literals.ordinary.contains(s.as_str()) || literals.positive.contains(&s.as_str())
            })
        {
            for (result, tokens) in results.iter_mut().zip(&mut pre_tokenized) {
                literals.restore(result, tokens);
            }
        }
    }
    let has_tokenized = !pre_tokenized.is_empty() && pre_tokenized.len() == results.len();

    if debug_mode {
        if has_tokenized {
            eprintln!(
                "DEBUG: Using pre-tokenized content from {} results",
                pre_tokenized.len()
            );
        } else {
            eprintln!(
                "DEBUG: Pre-tokenized content not available for all results (found {}/{}), falling back to tokenization",
                pre_tokenized.len(),
                results.len()
            );
        }
    }

    let tokenized_extraction_duration = tokenized_extraction_start.elapsed();

    if debug_mode {
        eprintln!(
            "DEBUG: Tokenized content extraction completed in {}",
            format_duration(tokenized_extraction_duration)
        );
    }

    let ranking_params = ranking::RankingParams {
        documents: &documents_refs,
        query: &combined_query,
        pre_tokenized: if has_tokenized {
            Some(&pre_tokenized)
        } else {
            None
        },
    };

    let document_ranking_start = Instant::now();
    if debug_mode {
        eprintln!("DEBUG: Starting document ranking...");
    }

    // Get ranked indices from the ranking module (BM25 scores)
    // Use SIMD-optimized ranking by default, can be disabled with DISABLE_SIMD_RANKING=1
    let use_simd = std::env::var("DISABLE_SIMD_RANKING").unwrap_or_default() != "1";
    let ranked_indices = if use_simd {
        if debug_mode {
            eprintln!("DEBUG: Using SIMD-optimized ranking (default)");
        }
        ranking::rank_documents_simd(&ranking_params)
    } else {
        if debug_mode {
            eprintln!("DEBUG: Using traditional ranking (SIMD disabled)");
        }
        // The scalar ranker returns zeroes for documents with no matching
        // optional tokens. Treat these as unscored, just like SIMD, before
        // restoring verified lexical hits below.
        let mut ranked = ranking::rank_documents(&ranking_params);
        ranked.retain(|&(_, score)| score > 0.0);
        ranked
    };

    let document_ranking_duration = document_ranking_start.elapsed();

    if debug_mode {
        eprintln!(
            "DEBUG: Document ranking completed in {} - Ranked {} documents",
            format_duration(document_ranking_duration),
            ranked_indices.len()
        );
    }

    // Update scores for all results returned by the ranking module
    // We don't filter by BM25 score here because the ranking module already does some filtering
    // based on the query, and we want to preserve OR query behavior
    let filtering_start = Instant::now();
    let mut updated_results = Vec::new();

    let term_count = positive_term_count(plan);
    // Update scores for all results
    for (rank_index, (original_index, bm25_score)) in ranked_indices.iter().enumerate() {
        if let Some(result) = results.get(*original_index) {
            let mut result_clone = result.clone();
            result_clone.rank = Some(rank_index + 1); // 1-based rank

            // Calculate coverage boost based on unique terms matched in the block
            let coverage_boost =
                calculate_coverage_boost(result_clone.block_unique_terms, term_count);

            // EXPERIMENT: Apply node type boosting for better relevance
            let node_type_boost =
                calculate_node_type_boost(&result_clone.node_type, result_clone.lines);

            let boosted_score = bm25_score * coverage_boost * node_type_boost;
            result_clone.score = Some(boosted_score);
            result_clone.bm25_score = Some(*bm25_score); // Keep original BM25 score
            updated_results.push(result_clone);
        }
    }

    if plan.exact || (reranker == "bm25" && question.is_none() && queries.len() == 1) {
        preserve_unscored_matches(
            results,
            &ranked_indices,
            &combined_query,
            plan,
            &mut updated_results,
        );
    }
    let updated_len = updated_results.len();

    if debug_mode {
        eprintln!("DEBUG: Score update completed - Updated {updated_len} results");
    }

    // Sort updated results by BM25 score in descending order
    let reranker_sort_start = Instant::now();

    if debug_mode {
        eprintln!("DEBUG: Using BM25 ranking (Okapi BM25 algorithm)");
    }

    // Sort by boosted score in descending order
    updated_results.sort_by(|a, b| {
        let score_a = a.score.unwrap_or(0.0); // Use boosted score
        let score_b = b.score.unwrap_or(0.0);
        score_b
            .partial_cmp(&score_a)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.lines.cmp(&b.lines))
    });

    // Reassign ranks based on the sorted order
    for (rank, result) in updated_results.iter_mut().enumerate() {
        result.bm25_rank = Some(rank + 1); // 1-based rank
        result.rank = Some(rank + 1);
    }

    let reranker_sort_duration = reranker_sort_start.elapsed();

    if debug_mode {
        eprintln!(
            "DEBUG: Reranker-specific sorting completed in {}",
            format_duration(reranker_sort_duration)
        );
    }

    // Replace original results with updated results
    if updated_len < results.len() {
        // If we have fewer results than the original array, copy only what we have
        for (i, result) in updated_results.into_iter().enumerate() {
            results[i] = result;
        }

        // Instead of truncating, we'll keep the original file paths
        // but mark these results with a special flag
        for result in results.iter_mut().skip(updated_len) {
            // Set a special flag to indicate this result should be skipped
            // but preserve the file path
            result.matched_by_filename = Some(false);
            result.score = Some(0.0);
            result.rank = Some(usize::MAX);
        }
    } else {
        // If we have the same number of results, just replace them all
        for (i, result) in updated_results.into_iter().enumerate() {
            results[i] = result;
        }
    }

    let filtering_duration = filtering_start.elapsed();

    if debug_mode {
        eprintln!(
            "DEBUG: Result processing completed in {} - Processed {} results",
            format_duration(filtering_duration),
            updated_len
        );
    }

    let total_duration = start_time.elapsed();

    if debug_mode {
        eprintln!(
            "DEBUG: Total result ranking completed in {}",
            format_duration(total_duration)
        );
    }
}

/// Handle BERT-based reranking using the ms-marco-tinybert model
fn handle_bert_reranking(
    results: &mut [SearchResult],
    queries: &[String],
    reranker: &str,
    question: Option<&str>,
    debug_mode: bool,
    #[cfg_attr(not(feature = "bert-reranker"), allow(unused_variables))] start_time: Instant,
    plan: &QueryPlan,
) {
    if debug_mode {
        eprintln!("DEBUG: Using BERT reranking with {reranker}");
        if let Some(q) = question {
            eprintln!("DEBUG: Using custom question for reranking: '{q}'");
        } else {
            eprintln!("DEBUG: Using search keywords for reranking: {queries:?}");
        }
    } else {
        eprintln!("Using BERT reranking with {reranker}");
        if let Some(q) = question {
            eprintln!("Using custom question: '{q}'");
        }
    }

    #[cfg(feature = "bert-reranker")]
    {
        use tokio::runtime::Runtime;

        // Use thread-based approach to avoid nested runtime issues
        let bert_result = std::thread::spawn({
            let results_clone = results.to_vec();
            let queries_clone = queries.to_vec();
            let question_clone = question.map(|s| s.to_string());
            let reranker_clone = reranker.to_string();
            move || {
                let rt = Runtime::new().expect("Failed to create runtime for BERT reranking");
                rt.block_on(async {
                    // Create a mutable copy to work with
                    let mut results_copy = results_clone;

                    // Map reranker name to model name
                    let model_name = match reranker_clone.as_str() {
                        "ms-marco-tinybert" => "cross-encoder/ms-marco-TinyBERT-L-2-v2",
                        "ms-marco-minilm-l6" => "cross-encoder/ms-marco-MiniLM-L-6-v2",
                        "ms-marco-minilm-l12" => "cross-encoder/ms-marco-MiniLM-L-12-v2",
                        _ => "cross-encoder/ms-marco-TinyBERT-L-2-v2", // default fallback
                    };

                    bert_reranker::rerank_with_bert(
                        &mut results_copy,
                        &queries_clone,
                        model_name,
                        question_clone.as_deref(),
                    )
                    .await
                    .map(|_| results_copy)
                })
            }
        })
        .join();

        let bert_result = match bert_result {
            Ok(inner_result) => inner_result,
            Err(_) => {
                eprintln!("BERT reranking thread panicked");
                eprintln!("Falling back to BM25 ranking...");
                rank_search_results(results, queries, "bm25", None, plan);
                return;
            }
        };

        match bert_result {
            Ok(reranked_results) => {
                // Copy the reranked results back to the original slice
                for (i, reranked_result) in reranked_results.into_iter().enumerate() {
                    if i < results.len() {
                        results[i] = reranked_result;
                    }
                }

                let total_duration = start_time.elapsed();
                if debug_mode {
                    eprintln!(
                        "DEBUG: BERT reranking completed successfully in {}",
                        format_duration(total_duration)
                    );
                }
            }
            Err(e) => {
                eprintln!("BERT reranking failed: {e}");
                eprintln!("Falling back to BM25 ranking...");
                rank_search_results(results, queries, "bm25", None, plan);
            }
        }
    }

    #[cfg(not(feature = "bert-reranker"))]
    {
        eprintln!("BERT reranker '{reranker}' is not available.");
        eprintln!("To enable BERT reranking, build with: cargo build --features bert-reranker");
        eprintln!("Falling back to BM25 ranking...");
        rank_search_results(results, queries, "bm25", None, plan);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::query::{create_query_plan, create_universal_query_plan};

    #[test]
    fn mixed_queries_score_verified_literals_even_with_partial_token_caches() {
        for literal in ["_fold", "ResolveChunk", "silver maple"] {
            let query = format!(r#"copper "{literal}""#);
            let plan = create_query_plan(&query, false).unwrap();
            let keyword = literal.to_lowercase();
            let exact = SearchResult {
                file: "a.rs".into(),
                code: format!("prefix\n{literal}"),
                matched_lines: Some(vec![1]),
                matched_keywords: Some(vec![keyword.clone()]),
                tokenized_content: Some(vec!["prefix".into()]),
                ..Default::default()
            };
            let adjacent = SearchResult {
                file: format!("{literal}.rs"),
                matched_lines: Some(vec![0]),
                ..exact.clone()
            };
            let bare = SearchResult {
                file: "b.rs".into(),
                code: "copper".into(),
                ..Default::default()
            };
            for mut hits in [
                vec![exact.clone(), bare.clone(), adjacent.clone()],
                vec![adjacent, bare, exact],
            ] {
                rank_candidates(&mut hits, std::slice::from_ref(&query), "bm25", None, &plan);
                assert_eq!(hits.len(), 2, "{literal}");
                let scored = hits.iter().find(|h| h.file == "a.rs").unwrap();
                assert_eq!(scored.tokenized_content.as_deref().unwrap(), ["prefix"]);
                assert!(hits.iter().any(|h| h.file == "b.rs"));
            }
        }
    }

    #[test]
    fn a_literal_cannot_replace_an_entirely_unscored_lexical_pool() {
        let q = r#"prefix "_fold""#;
        let plan = create_query_plan(q, false).unwrap();
        let mut results: Vec<_> = [("prefixed", "prefix"), ("_fold", "_fold")]
            .into_iter()
            .map(|(code, label)| SearchResult {
                file: "a.rs".into(),
                code: code.into(),
                tokenized_content: Some(vec!["other".into()]),
                matched_lines: Some(vec![0]),
                matched_keywords: Some(vec![label.into()]),
                ..Default::default()
            })
            .collect();
        rank_candidates(&mut results, &[q.to_owned()], "bm25", None, &plan);
        assert_eq!(results.len(), 2);
    }

    #[test]
    fn a_stem_is_not_a_literal_or_a_negative_match() {
        let sample = SearchResult {
            matched_lines: Some(vec![0]),
            matched_keywords: Some(vec!["empti".into()]),
            code: "empty".into(),
            ..Default::default()
        };
        for q in [
            r#"copper "empti""#,
            r#"copper AND -"empti""#,
            r#"copper "EmpTi""#,
            r#"copper AND -"EmpTi""#,
        ] {
            let plan = create_query_plan(q, false).unwrap();
            let mut tokens = vec!["empti".to_owned(), "copper".to_owned()];
            let mut r = sample.clone();
            Literals::mixed(&plan).restore(&mut r, &mut tokens);
            assert_eq!(tokens, ["copper"], "{q}");
            assert!(r.matched_keywords.unwrap().is_empty(), "{q}");
        }
        let plan = create_query_plan(r#"empty "empti""#, false).unwrap();
        let mut r = sample;
        let mut tokens = vec!["empti".to_owned()];
        Literals::mixed(&plan).restore(&mut r, &mut tokens);
        assert_eq!(tokens, ["empti"]);
        assert_eq!(r.matched_keywords.unwrap(), ["empti"]);
    }

    #[test]
    fn missing_rows_and_duplicate_labels_discount_a_literal_once() {
        let plan = create_query_plan(r#"copper OR "empti""#, false).unwrap();
        for matched_lines in [None, Some(vec![0])] {
            let mut hit = SearchResult {
                code: "copper empty".into(),
                matched_lines,
                matched_keywords: Some(vec!["copper".into(), "empti".into(), "empti".into()]),
                block_unique_terms: Some(2),
                file_unique_terms: Some(2),
                ..Default::default()
            };
            let mut tokens = vec!["copper".into(), "empti".into()];
            Literals::mixed(&plan).restore(&mut hit, &mut tokens);
            assert_eq!(tokens, ["copper"]);
            assert_eq!(hit.matched_keywords.unwrap(), ["copper"]);
            assert_eq!(hit.block_unique_terms, Some(1));
            assert_eq!(hit.file_unique_terms, Some(2));
        }
    }

    #[test]
    fn mixed_literals_discount_false_hits_without_rewriting_independent_totals() {
        for (literal, code, token) in [
            ("empti", "copper empty", "empti"),
            ("beta_theta", "copper beta theta", "beta"),
        ] {
            let plan = create_query_plan(&format!(r#"copper OR "{literal}""#), false).unwrap();
            let literals = Literals::mixed(&plan);
            let mut hit = SearchResult {
                code: code.into(),
                matched_lines: Some(vec![0]),
                matched_keywords: Some(vec!["copper".into(), literal.into()]),
                block_unique_terms: Some(2),
                block_total_matches: Some(2),
                file_unique_terms: Some(2),
                file_total_matches: Some(2),
                ..Default::default()
            };
            let mut tokens = vec!["copper".into(), token.into()];
            literals.restore(&mut hit, &mut tokens);
            assert_eq!(hit.matched_keywords.unwrap(), ["copper"]);
            assert_eq!(hit.block_unique_terms, Some(1));
            assert_eq!(hit.block_total_matches, Some(2));
            assert_eq!(hit.file_unique_terms, Some(2));
            assert_eq!(hit.file_total_matches, Some(2));
        }
    }

    #[test]
    fn multiple_verified_phrases_do_not_override_caller_metrics() {
        let plan = create_query_plan(r#"copper OR "beta theta" OR "gamma delta""#, false).unwrap();
        let mut hit = SearchResult {
            code: "copper beta theta gamma delta".into(),
            matched_lines: Some(vec![0]),
            matched_keywords: Some(vec![
                "copper".into(),
                "beta theta".into(),
                "gamma delta".into(),
            ]),
            block_unique_terms: Some(1),
            block_total_matches: Some(2),
            file_unique_terms: Some(2),
            file_total_matches: Some(3),
            ..Default::default()
        };
        let literals = Literals::mixed(&plan);
        let mut tokens = vec!["copper".into()];
        literals.restore(&mut hit, &mut tokens);
        assert_eq!(tokens, ["copper", "beta theta", "gamma delta"]);
        assert_eq!(hit.block_unique_terms, Some(1));
        assert_eq!(hit.block_total_matches, Some(2));
        assert_eq!(hit.file_unique_terms, Some(2));
        assert_eq!(hit.file_total_matches, Some(3));
        assert_eq!(literals.extracted_count(&mut hit), Some(3));
    }

    #[test]
    fn missing_keyword_metadata_never_erases_unrelated_coverage() {
        let plan = create_query_plan(r#"copper OR "empti""#, false).unwrap();
        let mut hit = SearchResult {
            code: "copper empty".into(),
            matched_lines: Some(vec![0]),
            block_unique_terms: Some(2),
            ..Default::default()
        };
        let mut tokens = vec!["copper".into(), "empti".into(), "empti".into()];
        Literals::mixed(&plan).restore(&mut hit, &mut tokens);
        assert_eq!(tokens, ["copper"]);
        assert_eq!(hit.block_unique_terms, Some(1));
        assert!(hit.matched_keywords.is_none());
        assert!(hit.file_unique_terms.is_none());
    }

    #[test]
    fn coverage_uses_distinct_positive_terms_from_the_query_plan() {
        let plan =
            create_query_plan(r#"alphaBeta OR copper OR copper -"silver bells""#, false).unwrap();
        assert_eq!(positive_term_count(&plan), 3);
        assert_eq!(
            positive_term_count(&create_query_plan("alpha beta", true).unwrap()),
            1
        );
        assert_eq!(positive_term_count(&create_universal_query_plan()), 0);
    }

    #[test]
    fn exact_substrings_survive_when_only_whole_tokens_score() {
        let plan = create_query_plan("ready?", true).unwrap();
        let hit = SearchResult {
            file: "z.rb".into(),
            code: "def ready?".into(),
            matched_lines: Some(vec![0]),
            ..Default::default()
        };
        let substring = SearchResult {
            file: "a.rb".into(),
            code: "def already?".into(),
            ..hit.clone()
        };
        for mut results in [vec![hit.clone(), substring.clone()], vec![substring, hit]] {
            rank_candidates(&mut results, &["ready?".into()], "bm25", None, &plan);
            assert_eq!(results.len(), 2);
            assert_eq!(results[0].file, "z.rb");
            assert_eq!(results[1].file, "a.rb");
            assert_eq!(results[1].rank, Some(2));
            assert_eq!(results[1].bm25_score, None);
        }
    }

    #[test]
    fn ranked_pages_exclude_the_unscored_slice_tail_in_either_input_order() {
        let query = "copper";
        let plan = create_query_plan(query, false).unwrap();
        let hit = SearchResult {
            file: "a.rs".into(),
            code: "copper".into(),
            ..Default::default()
        };
        let miss = SearchResult {
            file: "b.rs".into(),
            code: "zebra".into(),
            ..Default::default()
        };
        for mut results in [vec![hit.clone(), miss.clone()], vec![miss, hit]] {
            rank_candidates(&mut results, &[query.to_owned()], "bm25", None, &plan);
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].file, "a.rs");
        }
    }

    #[test]
    fn one_cli_pattern_can_have_partial_coverage() {
        let query = "copper alpha beta";
        let plan = create_query_plan(query, false).unwrap();
        let mut results = [
            SearchResult {
                file: "a.rs".into(),
                code: "alpha beta copper".into(),
                block_unique_terms: Some(1),
                ..Default::default()
            },
            SearchResult {
                file: "z.rs".into(),
                code: "alpha beta copper".into(),
                block_unique_terms: Some(3),
                ..Default::default()
            },
            SearchResult {
                file: "f.rs".into(),
                code: "zebra".into(),
                block_unique_terms: Some(0),
                ..Default::default()
            },
        ];
        rank_search_results(&mut results, &[query.to_owned()], "bm25", None, &plan);
        assert_eq!(results[0].file, "z.rs");
        assert!(results[0].score > results[1].score);
    }
}
