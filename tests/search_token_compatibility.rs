//! Counting governs page admission, so even one token of drift matters.
use probe_code::search::search_tokens::{
    batch_count_tokens_with_deduplication, count_block_tokens, count_tokens, get_tokenizer,
    sum_tokens_with_deduplication,
};

#[test]
fn ordinary_special_and_cached_counts_match_p50k_ids() {
    let reference = tiktoken_rs::p50k_base().unwrap();
    let long = "a".repeat(1024);
    let spaces = " ".repeat(2048);
    let code = "let path = 队列.写入('Δ');\n\tfoo(false, x + b)  \r\n".repeat(10);
    let texts = [
        "",
        "'s 't 're 've 'm 'll 'd 'S",
        "foo  bar   2\r\n \t",
        "a\0🇦🇷e\u{301}١ʔ\u{200d}💻\u{00a0}\u{000b}\u{2028}x",
        "<|endoftext|>",
        "x <|endoftext|><|endoftext|>  文",
        "<|endoftext|",
        "<|fim_prefix|>",
        &long,
        &spaces,
        &code,
        &code,
    ];
    let expected: Vec<_> = texts
        .iter()
        .map(|&text| {
            let ids = reference.encode_with_special_tokens(text);
            assert_eq!(get_tokenizer().encode_with_special_tokens(text), ids);
            ids.len()
        })
        .collect();
    for _ in 0..2 {
        assert_eq!(batch_count_tokens_with_deduplication(&texts), expected);
        assert_eq!(
            sum_tokens_with_deduplication(&texts),
            expected.iter().sum::<usize>()
        );
        for (text, &n) in texts.iter().zip(&expected) {
            assert_eq!(count_tokens(text), n, "{text:?}");
            assert_eq!(count_block_tokens(text), n, "{text:?}");
        }
    }
}

#[test]
fn every_utf8_vocabulary_entry_has_the_canonical_count() {
    let reference = tiktoken_rs::p50k_base().unwrap();
    let mut checked = 0;
    for bytes in reference._decode_native_and_split((0..=50280).collect()) {
        if let Ok(text) = std::str::from_utf8(&bytes) {
            assert_eq!(
                count_tokens(text),
                reference.encode_with_special_tokens(text).len(),
                "{text:?}"
            );
            checked += 1;
        }
    }
    assert!(checked > 49000);
}

#[test]
fn independent_workers_agree_on_uncached_short_pieces() {
    let reference = tiktoken_rs::p50k_base().unwrap();
    std::thread::scope(|scope| {
        for i in 0..8 {
            let reference = &reference;
            scope.spawn(move || {
                for j in 0..128 {
                    let text = format!(" {i}{}u{j} =\t'a'👋", char::from_u32(j).unwrap());
                    assert_eq!(
                        count_tokens(&text),
                        reference.encode_with_special_tokens(&text).len()
                    );
                }
            });
        }
    });
}
