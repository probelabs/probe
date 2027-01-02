//! Compare complete source counts, including BPE merges after piece splitting.
use rand::{rngs::StdRng, Rng, SeedableRng};
use std::sync::LazyLock;

#[track_caller]
fn check(text: &str) {
    static REFERENCE: LazyLock<tiktoken_rs::CoreBPE> =
        LazyLock::new(|| tiktoken_rs::p50k_base().unwrap());
    static DELIVERY: LazyLock<tiktoken_rs::CoreBPE> =
        LazyLock::new(|| tiktoken_rs::cl100k_base().unwrap());
    assert_eq!(
        super::super::p50k::count(text),
        REFERENCE.encode_with_special_tokens(text).len(),
        "source {text:?}"
    );
    let expected: Vec<_> = DELIVERY
        ._decode_native_and_split(DELIVERY.encode_ordinary(text))
        .map(|piece| u8::try_from(piece.len()).unwrap())
        .collect();
    assert_eq!(
        super::cl100k().unwrap().encode_ordinary(text).sizes,
        expected,
        "delivery boundaries {text:?}"
    );
}

#[test]
fn raw_pairs_and_multi_merge_boundaries_match_the_pinned_splitter() {
    use super::{ranks, Counter, Encoding, OnceCell, Regex};
    use rustc_hash::FxHashMap;
    thread_local! { static LOCAL: OnceCell<Regex> = const { OnceCell::new() }; }
    let source = Counter::new(
        include_bytes!(concat!(env!("OUT_DIR"), "/p50k.ranks")),
        Encoding::P50k,
        &LOCAL,
    );
    for (counter, reference, end) in [
        (&source, tiktoken_rs::p50k_base().unwrap(), 50_281),
        (
            super::cl100k().unwrap(),
            tiktoken_rs::cl100k_base().unwrap(),
            100_256,
        ),
    ] {
        let keys = reference._decode_native_and_split((0..end).collect());
        let dict: FxHashMap<_, _> = keys
            .enumerate()
            .filter(|(_, key)| key != b"<|endoftext|>")
            .map(|(rank, key)| (key, rank as u32))
            .collect();
        for pair in 0..=u16::MAX {
            let key = pair.to_le_bytes();
            assert_eq!(
                ranks::lookup(counter.ranks, &key),
                dict.get(key.as_slice()).copied()
            );
        }
        counter.split(&[], &mut Vec::new(), &mut |_| {
            panic!("empty piece emitted a token")
        });
        // Include invalid UTF-8 and bytes that hit the same index bucket.
        let mut parts = Vec::new();
        let mut rng = StdRng::seed_from_u64(120);
        for len in 2..=48 {
            for _ in 0..64 {
                let mut piece = vec![0; len];
                rng.fill(&mut piece[..]);
                for b in &mut piece[..len / 2] {
                    *b = b'a' + *b % 4;
                }
                if dict.contains_key(&piece) {
                    continue;
                }
                let mut actual = Vec::new();
                counter.split(&piece, &mut parts, &mut |n| actual.push(n));
                let expected: Vec<_> = tiktoken_rs::byte_pair_split(&piece, &dict)
                    .into_iter()
                    .map(<[u8]>::len)
                    .collect();
                assert_eq!(actual, expected, "{piece:?}");
            }
        }
    }
}

#[test]
fn large_budget_prefixes_match_utf8_decoding() {
    let reference = tiktoken_rs::cl100k_base().unwrap();
    let text = "fn run(x: usize) { log!(\"東京 🧑‍🔬 Δ e\u{301} {}\", x + 42); }\r\n".repeat(1024);
    let ids = reference.encode_ordinary(&text);
    let encoded = super::cl100k().unwrap().encode_ordinary(&text);
    assert_eq!(encoded.len(), ids.len());
    assert!(ids.len() > 20_016);
    for cap in [5000usize, 10000, 20000] {
        let mut interior = false;
        for n in cap - 16..=cap + 16 {
            let expected = (n - 3..=n)
                .rev()
                .find_map(|end| {
                    let decoded = reference.decode(ids[..end].to_vec()).ok()?;
                    interior |= end != n;
                    Some(decoded)
                })
                .unwrap();
            assert_eq!(&text[..encoded.prefix_len(n)], expected);
        }
        assert!(interior, "expected a partial scalar near {cap}");
    }
}

#[test]
fn overlapping_merges_and_rare_ranks() {
    for text in [
        // In "aatr", "at" outranks "aa". In "tttr", the leftmost "tt" wins.
        "aatr",
        "tttr",
        "aeee",
        "tnnn",
        "antidisestablishmentarianism",
        "getHTTPRequestHandlerImplementation",
        // Ordinary ranks just below the reserved end-of-text rank, both as
        // whole pieces and as potential merges inside longer pieces.
        " Collider",
        " informants",
        " gazed",
        " gazedXYZ",
        " amplificationQ",
        "CommissionTerryRevolution",
        "794794794",
    ] {
        check(text);
    }
}

#[test]
fn repeated_pairs_and_long_pieces() {
    for unit in ["a", "ab", "000", "-", ".", "=", "_", "/", "—", "ÃÂ"] {
        for n in [15, 16, 17, 31, 32, 33, 63, 64, 65, 129] {
            check(&unit.repeat(n));
        }
    }
    check(&"a".repeat(1025));
    check(&"allocateBuffer".repeat(80));
    check(&"fn copy(x: u32) -> u32 { x + 1 }\r\n".repeat(128));
}

#[test]
fn indentation_and_whitespace_merges() {
    // p50k has dedicated ranks for runs of two through 25 spaces.
    for n in (0..=52).chain([63, 64, 65, 127, 256, 513]) {
        let indent = " ".repeat(n);
        check(&indent);
        check(&format!("{indent}return"));
        check(&format!("x\r\n{indent}+= 42;\t\x0b\x0c\n"));
    }
}

#[test]
fn source_fragments_and_special_token_boundaries() {
    for text in [
        "",
        "I'm sure they'll think we're done, but it's clear we haven't and I'd wait.",
        "WE'RE I'LL CAN'T 'reX 's 't 've 'm 'll 'd",
        "fn broken<'a>(x: &'a str { /* \0\x7f",
        "let x = r###\"unterminated \\u{d800} ###",
        "if(a!==b&&a?.b??=0xff_00){return /[a-z",
        "const π = １２３; // 東京 e\u{301} é 🧑‍💻𐐷",
        "λ\u{a0}⇒\u{200b}शब्द\u{2028}한글\r\n",
        "<|endoftext|>",
        "<|endoftext|><|endoftext|>",
        "a<|endoftext|>b",
        "日本語   <|endoftext|>  🦀",
        "<|endoftext|",
        "|endoftext|>",
        "<|endoftext| > <|ENDOfText|> <|fim_prefix|>",
    ] {
        check(text);
    }
}

#[test]
fn deterministic_source_mixtures() {
    let mut rng = StdRng::seed_from_u64(50_000);
    let fragments = [
        "fn ",
        "self",
        "read",
        "Bytes",
        "async",
        "return",
        "x",
        "_",
        "(",
        ")",
        "=>",
        ">>=",
        "{}",
        "/*",
        "//",
        ":",
        "!",
        "'",
        "'ll",
        "\"",
        "\\",
        "0x",
        "12345",
        "000",
        " ",
        "    ",
        "\t",
        "\r\n",
        "\0",
        "λ",
        "🦀",
        "日本語",
        "\u{301}",
    ];
    // Keep half the cases ASCII so they exercise the fast path.
    let ascii = fragments.partition_point(|s| s.is_ascii());
    for alphabet in [&fragments[..ascii], &fragments[..]] {
        for _ in 0..128 {
            let mut text = String::new();
            for _ in 0..rng.gen_range(1..=64) {
                text.push_str(alphabet[rng.gen_range(0..alphabet.len())]);
            }
            check(&text);
        }
    }
}

#[test]
fn every_unicode_piece_class_agrees_with_regex() {
    let letter = regex::Regex::new(r"^\p{L}$").unwrap();
    let number = regex::Regex::new(r"^\p{N}$").unwrap();
    let space = regex::Regex::new(r"^\s$").unwrap();
    let contraction = regex::Regex::new("^(?i:[stmdrvle])$").unwrap();
    for c in '\u{80}'..=char::MAX {
        let mut buf = [0; 4];
        let text = c.encode_utf8(&mut buf);
        let expected = if contraction.is_match(text) {
            assert_eq!(c, 'ſ');
            b'S'
        } else if letter.is_match(text) {
            b'a'
        } else if number.is_match(text) {
            b'0'
        } else if space.is_match(text) {
            b'\t'
        } else {
            b'!'
        };
        assert_eq!(super::piece_class(c), expected, "{c:?}");
    }
}

#[test]
fn unicode_piece_boundaries_match_pinned_patterns() {
    use super::Encoding;
    let mut rng = StdRng::seed_from_u64(314159);
    let atoms = [
        "x", "'ſ", "ſ", "A", "'t", "'S", "'re", "'VE", "'ll", "'d", "'", "!", " ", "0", "３", "٢",
        "Ⅷ", "²", "漢", "ñ", "ก", "字", "𐐀", "🦀", "\u{301}", "\u{200d}", "\u{a0}", "\u{b}",
        "\u{85}", "\u{2028}", "\u{2029}", "\n", "\r", "\t",
    ];
    let mut mixed = String::new();
    for _ in 0..16000 {
        mixed.push_str(atoms[rng.gen_range(0..atoms.len())]);
    }
    let edge = "漢\u{a0}abc!\n".repeat(8192) + &" ".repeat(32768);
    for encoding in [Encoding::P50k, Encoding::Cl100k] {
        let regex = fancy_regex::Regex::new(encoding.pattern()).unwrap();
        for text in [
            "he'ſa i'ſT 's'ſ 'ſſ ſ'LL 're字'Ve。\r\n\u{a0}\t Ⅷ2３4٢7",
            " \u{2028}\n\u{85}\u{b} 漢\u{301} 'ſ字🙂\u{200d}🤖  1\u{a0}",
            &mixed,
            &edge,
        ] {
            let mut expected = regex.find_iter(text);
            encoding.unicode_pieces(text, |piece| {
                let next = expected.next().unwrap().unwrap();
                assert_eq!(piece, next.as_str().as_bytes(), "at {}", next.start());
            });
            assert!(expected.next().is_none());
        }
    }
    check(&mixed);
}

#[test]
fn unicode_class_edges_match_both_tokenizer_patterns() {
    use super::Encoding;

    let mut probes = String::from("'ß 'ﬅ 'K ’s 'ſa 'ſſ ");
    let starts: &[(u32, u8)] = include!(concat!(env!("OUT_DIR"), "/piece_classes.rs"));
    for &(start, _) in starts {
        for c in [start.saturating_sub(1), start, start + 1]
            .into_iter()
            .filter_map(char::from_u32)
            .filter(|c| !c.is_ascii())
        {
            probes.push_str(&format!("'{c} | {c} |{c}a|{c}\n"));
        }
    }
    for encoding in [Encoding::P50k, Encoding::Cl100k] {
        let regex = fancy_regex::Regex::new(encoding.pattern()).unwrap();
        let mut expected = regex.find_iter(&probes);
        encoding.unicode_pieces(&probes, |piece| {
            let next = expected.next().unwrap().unwrap();
            assert_eq!(piece, next.as_str().as_bytes(), "at {}", next.start());
        });
        assert!(expected.next().is_none());
    }
}
