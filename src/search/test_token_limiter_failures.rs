#[cfg(test)]
mod token_limiter_failure_tests {
    use super::super::search_limiter::apply_limits;
    use crate::models::SearchResult;
    use crate::search::search_tokens::count_block_tokens;

    /// Helper function to create a SearchResult with specific code content
    fn create_test_result(code: &str, rank: Option<usize>) -> SearchResult {
        SearchResult {
            file: "test.rs".to_string(),
            lines: (1, 1),
            node_type: "test".to_string(),
            code: code.to_string(),
            symbol_signature: None,
            matched_by_filename: None,
            rank,
            score: None,
            tfidf_score: Some(1.0),
            bm25_score: Some(1.0),
            tfidf_rank: None,
            bm25_rank: None,
            new_score: None,
            hybrid2_rank: None,
            combined_score_rank: None,
            file_unique_terms: None,
            file_total_matches: None,
            file_match_rank: None,
            block_unique_terms: None,
            block_total_matches: None,
            parent_file_id: None,
            block_id: None,
            matched_keywords: None,
            matched_lines: None,
            tokenized_content: None,
            lsp_info: None,
            parent_context: None,
        }
    }

    #[test]
    fn test_compressed_code_respects_budget() {
        let compressed_blocks = [
            "let[a,b,c,d,e,f,g,h,i,j,k,l,m,n,o,p,q,r,s,t,u,v,w,x,y,z]=[1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26];",
            "const{x,y,z,w}={x:1,y:2,z:3,w:4};if(x>y){z=x+y}else{z=x-y}for(let i=0;i<10;i++){console.log(i)}",
            "()=>({a:1,b:2,c:3,d:4,e:5}).map((k,v)=>k+v).filter(x=>x>5).reduce((a,b)=>a+b,0)",
        ];

        let results: Vec<SearchResult> = compressed_blocks
            .iter()
            .enumerate()
            .map(|(i, code)| create_test_result(code, Some(i)))
            .collect();

        let token_limit = 100;
        let limited = apply_limits(results, None, None, Some(token_limit));

        let actual_total_tokens: usize = limited
            .results
            .iter()
            .map(|r| count_block_tokens(&r.code))
            .sum();

        assert!(actual_total_tokens <= token_limit);
        assert_eq!(
            limited.limits_applied.unwrap().total_tokens,
            actual_total_tokens
        );
        let first_skipped = &limited.skipped_files[0];
        assert!(actual_total_tokens + count_block_tokens(&first_skipped.code) > token_limit);
    }

    #[test]
    fn test_underestimated_last_block_is_skipped() {
        // Create blocks that stay under 90% estimation but exceed 100% actual
        // The key is to use content that tokenizes inefficiently (many tokens per character)
        let deceptive_blocks = [
            "function normal() { return 42; }",  // Normal code (~8 tokens, 33 chars)
            "const value = getData();",          // Normal code (~6 tokens, 25 chars)
            // Killer block: lots of individual tokens that don't compress well
            "const a1=1,a2=2,a3=3,a4=4,a5=5,a6=6,a7=7,a8=8,a9=9,a10=10,a11=11,a12=12,a13=13,a14=14,a15=15,a16=16,a17=17,a18=18,a19=19,a20=20,a21=21,a22=22,a23=23,a24=24,a25=25,a26=26,a27=27,a28=28,a29=29,a30=30,a31=31,a32=32,a33=33,a34=34,a35=35,a36=36,a37=37,a38=38,a39=39,a40=40,a41=41,a42=42,a43=43,a44=44,a45=45,a46=46,a47=47,a48=48,a49=49,a50=50;",
        ];

        let results: Vec<SearchResult> = deceptive_blocks
            .iter()
            .enumerate()
            .map(|(i, code)| create_test_result(code, Some(i)))
            .collect();

        let token_limit = 150;
        let ninety_percent_threshold = (token_limit as f64 * 0.9) as usize;

        // Calculate what the estimation would show
        let estimated_total: usize = results.iter().map(|r| (r.code.len() / 4).max(1)).sum();

        let actual_total: usize = results.iter().map(|r| count_block_tokens(&r.code)).sum();

        assert!(estimated_total < ninety_percent_threshold && actual_total > token_limit);
        let limited = apply_limits(results, None, None, Some(token_limit));
        assert_eq!(limited.results.len(), 2);
        assert_eq!(limited.skipped_files.len(), 1);
        assert_eq!(limited.skipped_files[0].code, deceptive_blocks[2]);
        let totals = limited.limits_applied.unwrap();
        assert_eq!(
            totals.total_tokens,
            actual_total - count_block_tokens(deceptive_blocks[2])
        );
        assert_eq!(
            totals.total_bytes,
            deceptive_blocks[0].len() + deceptive_blocks[1].len()
        );
    }

    #[test]
    fn test_symbol_heavy_code_underestimation() {
        let symbol_blocks = [
            "()[]{}()[]{}()",
            "{}[](){}[](){}[](){}[](){}[](){}[](){}[](){}[](){}",
            "(((())))[[[[]]]]{{{{}}}}",
        ];

        let results: Vec<SearchResult> = symbol_blocks
            .iter()
            .enumerate()
            .map(|(i, code)| create_test_result(code, Some(i)))
            .collect();

        // Calculate estimation vs actual
        let estimated_total: usize = results.iter().map(|r| (r.code.len() / 4).max(1)).sum();

        let actual_total: usize = results.iter().map(|r| count_block_tokens(&r.code)).sum();

        let error_percent =
            ((estimated_total as f64 - actual_total as f64) / actual_total as f64) * 100.0;

        // Symbol-heavy code should show severe underestimation (>50% error)
        assert!(
            error_percent < -50.0,
            "Expected severe underestimation for symbol-heavy code, got {error_percent:.1}% error"
        );
    }

    #[test]
    fn test_accumulation_of_estimation_errors() {
        // Create many small blocks with low bytes/token ratios
        let mut small_blocks = Vec::new();
        for i in 0..25 {
            small_blocks.push(format!("a{i}=1;b{i}=2;c{i}=3;"));
        }

        let results: Vec<SearchResult> = small_blocks
            .iter()
            .enumerate()
            .map(|(i, code)| create_test_result(code, Some(i)))
            .collect();

        let token_limit = 150;
        let limited = apply_limits(results, None, None, Some(token_limit));

        let reported_tokens = limited
            .limits_applied
            .as_ref()
            .map(|l| l.total_tokens)
            .unwrap_or(0);

        let actual_tokens: usize = limited
            .results
            .iter()
            .map(|r| count_block_tokens(&r.code))
            .sum();

        assert!(actual_tokens > 0 && actual_tokens <= token_limit);
        assert_eq!(actual_tokens, reported_tokens);
    }

    #[test]
    fn test_unicode_tokenization_surprises() {
        let unicode_blocks = [
            "变量一=1;变量二=2;变量三=3;",
            "const emoji = '🚀🎉💻';",
            "函数名() { 返回值 = 42; }",
        ];

        let results: Vec<SearchResult> = unicode_blocks
            .iter()
            .enumerate()
            .map(|(i, code)| create_test_result(code, Some(i)))
            .collect();

        // Calculate bytes/token ratio for Unicode content
        let total_bytes: usize = results.iter().map(|r| r.code.len()).sum();
        let total_tokens: usize = results.iter().map(|r| count_block_tokens(&r.code)).sum();
        let actual_ratio = total_bytes as f64 / total_tokens as f64;

        // Unicode content often has lower bytes/token ratios than expected
        println!("Unicode bytes/token ratio: {actual_ratio:.2}");

        // This test documents the behavior rather than asserting failure
        // but shows that Unicode can cause unexpected tokenization
        assert!(actual_ratio > 0.0, "Sanity check: ratio should be positive");
    }

    #[test]
    fn test_mixed_content_unpredictability() {
        // Mix normal and problematic content to show unpredictable behavior
        let mixed_blocks = [
            "// This is a normal comment that should have decent bytes/token ratio",
            "function calculateValue(input) { return input * 2; }",
            "let[a,b,c]=[1,2,3];", // Compressed
            "const MESSAGE = 'This is a longer string with more typical natural language content';",
            "()[]{}()[]{}()", // Symbol soup
        ];

        let results: Vec<SearchResult> = mixed_blocks
            .iter()
            .enumerate()
            .map(|(i, code)| create_test_result(code, Some(i)))
            .collect();

        // Show how mixed content makes the overall ratio unpredictable
        let total_bytes: usize = results.iter().map(|r| r.code.len()).sum();
        let total_tokens: usize = results.iter().map(|r| count_block_tokens(&r.code)).sum();
        let actual_ratio = total_bytes as f64 / total_tokens as f64;

        println!("Mixed content bytes/token ratio: {actual_ratio:.2}");

        // The 4.0 assumption could be wrong in either direction
        let error_from_assumption = ((4.0 - actual_ratio) / actual_ratio * 100.0).abs();

        // Document that mixed content makes estimation unreliable
        if error_from_assumption > 15.0 {
            println!("WARNING: Mixed content shows {error_from_assumption:.1}% deviation from 4.0 assumption");
        }

        assert!(actual_ratio > 0.0, "Sanity check: ratio should be positive");
    }

    #[test]
    fn test_dense_block_must_fit_in_full() {
        let dense = "a=1;b=2;".repeat(15);
        let cost = count_block_tokens(&dense);
        let results = vec![
            create_test_result("x", Some(2)),
            create_test_result(&dense, Some(1)),
        ];

        let too_small = apply_limits(results.clone(), None, None, Some(cost - 1));
        assert!(too_small.results.is_empty());
        assert_eq!(too_small.skipped_files.len(), 2);
        assert_eq!(too_small.limits_applied.unwrap().total_tokens, 0);

        let exact = apply_limits(results, None, None, Some(cost));
        assert_eq!(exact.results.len(), 1);
        assert_eq!(exact.results[0].code, dense);
        assert_eq!(exact.limits_applied.unwrap().total_tokens, cost);
        assert_eq!(exact.skipped_files[0].code, "x");
    }

    #[test]
    fn test_count_and_byte_limits_without_token_budget() {
        let results = vec![
            create_test_result("last", None),
            create_test_result("second", Some(2)),
            create_test_result("é", Some(1)),
        ];
        let zero = apply_limits(results.clone(), Some(0), None, None);
        assert!(zero.results.is_empty());
        assert_eq!(zero.skipped_files.len(), 2);

        let limited = apply_limits(results.clone(), Some(2), Some(2), None);
        assert_eq!(limited.results.len(), 1);
        assert_eq!(limited.results[0].code, "é");
        assert_eq!(limited.skipped_files.len(), 1);
        assert_eq!(limited.skipped_files[0].code, "second");
        let totals = limited.limits_applied.unwrap();
        assert_eq!(totals.total_bytes, 2);
        assert_eq!(totals.total_tokens, 0);

        let unlimited = apply_limits(results, None, None, None);
        assert!(unlimited.limits_applied.is_none());
        assert_eq!(unlimited.results[0].code, "last");
    }
}
