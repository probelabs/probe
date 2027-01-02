//! Count ordinary tokens and retain exact byte boundaries for clipping.
//! The same immutable vocabulary index serves every thread and process.
mod ranks;

#[cfg(test)]
mod rank_tests;

use fancy_regex::Regex;
use std::{cell::OnceCell, thread::LocalKey};
use tiktoken_rs::Rank;

// The two patterns only distinguish letters, numbers, whitespace and
// punctuation outside ASCII, with one exception for case-insensitive 's.
// The long s folds to s in cl100k but must not match lowercase s in p50k.
fn piece_class(c: char) -> u8 {
    static STARTS: &[(u32, u8)] = include!(concat!(env!("OUT_DIR"), "/piece_classes.rs"));
    match c {
        c if c.is_ascii() => c as u8,
        'ſ' => b'S',
        _ => STARTS[STARTS.partition_point(|&(start, _)| start <= c as u32) - 1].1,
    }
}

#[derive(Clone, Copy)]
pub(super) enum Encoding {
    P50k,
    Cl100k,
}

impl Encoding {
    fn pattern(self) -> &'static str {
        match self {
            Self::P50k => {
                r"'s|'t|'re|'ve|'m|'ll|'d| ?\p{L}+| ?\p{N}+| ?[^\s\p{L}\p{N}]+|\s+(?!\S)|\s+"
            }
            Self::Cl100k => {
                r"(?i:'s|'t|'re|'ve|'m|'ll|'d)|[^\r\n\p{L}\p{N}]?\p{L}+|\p{N}{1,3}| ?[^\s\p{L}\p{N}]+[\r\n]*|\s*[\r\n]+|\s+(?!\S)|\s+"
            }
        }
    }

    // Scan one representative byte per scalar, then take the original
    // UTF-8 slice for merging. No byte offsets are inferred from the scan.
    fn unicode_pieces(self, text: &str, mut emit: impl FnMut(&[u8])) {
        let classes: Vec<_> = text.chars().map(piece_class).collect();
        let mut rest = classes.as_slice();
        let mut chars = text.chars();
        while !rest.is_empty() {
            let count = self.piece(rest);
            let before = chars.as_str();
            chars.nth(count - 1).expect("one class per scalar");
            emit(&before.as_bytes()[..before.len() - chars.as_str().len()]);
            rest = &rest[count..];
        }
    }

    /// Length of the next ordinary tokenization piece in nonempty ASCII.
    fn piece(self, bytes: &[u8]) -> usize {
        let cl = matches!(self, Self::Cl100k);
        let first = bytes[0];
        let newline = |b| matches!(b, b'\r' | b'\n');
        // Rust's is_ascii_whitespace excludes vertical tab. Regex \s includes it.
        let space = |b: u8| b.is_ascii_whitespace() || b == 0x0b;
        let symbol = |b: u8| !space(b) && !b.is_ascii_alphanumeric();

        // Contractions take precedence over a punctuation-prefixed word.
        if first == b'\'' {
            let fold = |b: u8| if cl { b.to_ascii_lowercase() } else { b };
            match bytes.get(1).copied().map(fold) {
                Some(b's' | b't' | b'm' | b'd') => return 2,
                Some(b'r' | b'v') if bytes.get(2).copied().map(fold) == Some(b'e') => return 3,
                Some(b'l') if bytes.get(2).copied().map(fold) == Some(b'l') => return 3,
                _ => {}
            }
        }

        let prefix = usize::from(first == b' ');
        let word = if cl {
            usize::from(!first.is_ascii_alphanumeric() && !newline(first))
        } else {
            prefix
        };
        if bytes.get(word).is_some_and(u8::is_ascii_alphabetic) {
            let mut n = word + 1;
            while n < bytes.len() && bytes[n].is_ascii_alphabetic() {
                n += 1;
            }
            return n;
        }
        let number = if cl { 0 } else { prefix };
        if bytes.get(number).is_some_and(u8::is_ascii_digit) {
            let mut n = number + 1;
            while n < bytes.len() && (!cl || n < 3) && bytes[n].is_ascii_digit() {
                n += 1;
            }
            return n;
        }
        if bytes.get(prefix).is_some_and(|&b| symbol(b)) {
            let mut n = prefix + 1;
            while n < bytes.len() && symbol(bytes[n]) {
                n += 1;
            }
            if cl {
                while n < bytes.len() && newline(bytes[n]) {
                    n += 1;
                }
            }
            return n;
        }

        // cl100k first tries \s*[\r\n]+, consuming through the last
        // newline. Otherwise \s+(?!\S) leaves one space for the next
        // piece, except at EOF. The final \s+ takes a lone space.
        debug_assert!(space(first));
        let mut n = 1;
        let mut last_break = usize::from(cl && newline(first));
        while n < bytes.len() && space(bytes[n]) {
            if cl && newline(bytes[n]) {
                last_break = n + 1;
            }
            n += 1;
        }
        if last_break > 0 {
            last_break
        } else if n > 1 && n < bytes.len() {
            n - 1
        } else {
            n
        }
    }
}

pub(in crate::search) struct Counter {
    encoding: Encoding,
    ranks: &'static [u8],
    pattern: once_cell::sync::OnceCell<Regex>,
    local: &'static LocalKey<OnceCell<Regex>>,
}

impl Counter {
    pub(super) const fn new(
        ranks: &'static [u8],
        encoding: Encoding,
        local: &'static LocalKey<OnceCell<Regex>>,
    ) -> Self {
        Self {
            ranks,
            encoding,
            pattern: once_cell::sync::OnceCell::new(),
            local,
        }
    }

    // byte_pair_split in tiktoken-rs 0.6 requires an owned Vec for every
    // vocabulary key. Apply its leftmost-lowest-rank rule directly to the
    // packed index, reusing the boundary vector for the next regex piece.
    fn split(&self, bytes: &[u8], parts: &mut Vec<(usize, Rank)>, emit: &mut impl FnMut(usize)) {
        let rank = |key: &[u8]| ranks::lookup(self.ranks, key).unwrap_or(Rank::MAX);
        if bytes.is_empty() {
            return;
        }
        if bytes.len() == 1 || rank(bytes) != Rank::MAX {
            emit(bytes.len());
            return;
        }
        parts.clear();
        parts.reserve(bytes.len() + 1);
        parts.extend(
            bytes
                .windows(2)
                .enumerate()
                .map(|(i, pair)| (i, rank(pair))),
        );
        parts.push((bytes.len() - 1, Rank::MAX));
        parts.push((bytes.len(), Rank::MAX));
        loop {
            let mut best = Rank::MAX;
            let mut at = 0;
            for (i, &(_, r)) in parts.iter().enumerate() {
                if r < best {
                    best = r;
                    at = i;
                }
            }
            if best == Rank::MAX {
                break;
            }
            parts.remove(at + 1);
            // Only the merged token and its left neighbor have new pairs.
            for i in at.saturating_sub(1)..=at {
                parts[i].1 = match parts.get(i + 2) {
                    Some(&(end, _)) => rank(&bytes[parts[i].0..end]),
                    None => Rank::MAX,
                };
            }
        }
        for pair in parts.windows(2) {
            emit(pair[1].0 - pair[0].0);
        }
    }

    // Each encoding has its own scratch space on each worker.
    fn visit(&self, text: &str, mut token: impl FnMut(usize)) -> Option<()> {
        let mut parts = Vec::new();
        let mut emit = |bytes: &[u8]| self.split(bytes, &mut parts, &mut token);
        // Keep pathological whitespace runs on the existing regex path,
        // including its backtracking limit. Apply the cap in original bytes.
        if text.len() <= 128 * 1024 {
            if !text.is_ascii() {
                self.encoding.unicode_pieces(text, emit);
                return Some(());
            }
            let mut rest = text.as_bytes();
            while !rest.is_empty() {
                let (piece, tail) = rest.split_at(self.encoding.piece(rest));
                emit(piece);
                rest = tail;
            }
            return Some(());
        }
        self.local.with(|slot| {
            // Short inputs finish above without needing a
            // Unicode matcher. Share compilation, but keep worker scratch
            // state separate when an input does need the full pattern.
            let regex = match slot.get() {
                Some(regex) => regex,
                None => {
                    let pattern = self
                        .pattern
                        .get_or_try_init(|| Regex::new(self.encoding.pattern()))
                        .ok()?;
                    slot.get_or_init(|| pattern.clone())
                }
            };
            let mut end = 0;
            for piece in regex.find_iter(text) {
                let piece = piece.ok()?;
                if piece.start() != end {
                    return None;
                }
                end = piece.end();
                emit(piece.as_str().as_bytes());
            }
            (end == text.len()).then_some(())
        })
    }

    pub(super) fn try_count(&self, text: &str) -> Option<usize> {
        let mut n = 0;
        self.visit(text, |_| n += 1)?;
        Some(n)
    }

    pub(in crate::search) fn count(&self, text: &str) -> usize {
        self.try_count(text).unwrap_or(text.len())
    }

    /// For clipping, keep only the token lengths. Each fits in a byte by
    /// construction. Charge one per byte if a regex match fails.
    pub(in crate::search) fn encode_ordinary<'a>(&self, text: &'a str) -> Encoded<'a> {
        let mut sizes = Vec::with_capacity(text.len() / 3);
        if self.visit(text, |n| sizes.push(n as u8)).is_none() {
            sizes.clear();
            sizes.resize(text.len(), 1);
        }
        Encoded { text, sizes }
    }
}
pub(in crate::search) struct Encoded<'a> {
    text: &'a str,
    sizes: Vec<u8>,
}

impl Encoded<'_> {
    pub(in crate::search) fn len(&self) -> usize {
        self.sizes.len()
    }

    /// Mirror decoding n tokens and retrying up to three shorter
    /// prefixes if the last token ends inside a Unicode scalar.
    pub(in crate::search) fn prefix_len(&self, n: usize) -> usize {
        let prefix = &self.sizes[..n];
        let mut end = prefix.iter().map(|&len| len as usize).sum::<usize>();
        for &size in prefix.iter().rev().take(3) {
            if self.text.is_char_boundary(end) {
                return end;
            }
            end -= size as usize;
        }
        if self.text.is_char_boundary(end) {
            end
        } else {
            0
        }
    }
}

pub(in crate::search) fn cl100k() -> anyhow::Result<&'static Counter> {
    // Keep in sync with tiktoken-rs 0.6.0 cl100k_base.
    thread_local! { static LOCAL: OnceCell<Regex> = const { OnceCell::new() }; }
    static TABLE: Counter = Counter::new(
        include_bytes!(concat!(env!("OUT_DIR"), "/cl100k.ranks")),
        Encoding::Cl100k,
        &LOCAL,
    );
    Ok(&TABLE)
}

#[cfg(test)]
mod tests {
    use super::cl100k;

    #[test]
    fn unicode_pattern_is_lazy_and_worker_local() {
        use super::{Counter, Encoding, OnceCell, Regex};
        thread_local! { static LOCAL: OnceCell<Regex> = const { OnceCell::new() }; }
        let counter = Counter::new(
            include_bytes!(concat!(env!("OUT_DIR"), "/cl100k.ranks")),
            Encoding::Cl100k,
            &LOCAL,
        );
        assert_eq!(counter.try_count("hello world"), Some(2));
        assert!(counter.try_count("日本語").is_some());
        let mut long = "日 ".repeat(32 * 1024);
        assert_eq!(long.len(), 128 * 1024);
        assert!(counter.try_count(&long).is_some());
        long.push('x');
        assert!(counter.pattern.get().is_none());
        std::thread::scope(|scope| {
            scope.spawn(|| {
                assert!(counter.try_count(&long).is_some());
                LOCAL.with(|slot| assert!(slot.get().is_some()));
            });
        });
        assert!(counter.pattern.get().is_some());
        LOCAL.with(|slot| assert!(slot.get().is_none()));
        assert!(counter.try_count(&long).is_some());
        LOCAL.with(|slot| assert!(slot.get().is_some()));
    }

    #[test]
    fn ascii_pieces_match_both_pinned_patterns() {
        use super::Encoding;
        let mut corpus = String::new();
        for a in 0..=127u8 {
            for b in 0..=127u8 {
                corpus.push(a as char);
                corpus.push(b as char);
                corpus.push(' ');
            }
        }
        for encoding in [Encoding::P50k, Encoding::Cl100k] {
            let regex = fancy_regex::Regex::new(encoding.pattern()).unwrap();
            for text in [
                &corpus[..],
                "we'll It's HE'LL they're 'd 't 'S 'RE 've 'veX can't! 'l \x0bX",
                " \n\r   \t12345678_abc.. \r\n\r!!\r\n  \x0b !  \x0c\n   ",
                "a_1_b; \t_x\tab\r\n  // $42.0 +2\0_3   ",
            ] {
                let mut start = 0;
                for piece in regex.find_iter(text) {
                    let piece = piece.unwrap();
                    assert_eq!(piece.start(), start);
                    let len = encoding.piece(&text.as_bytes()[start..]);
                    assert_eq!(len, piece.end() - start, "offset {start}");
                    start += len;
                }
                assert_eq!(start, text.len());
            }
        }
    }

    #[test]
    fn ascii_piece_boundaries_match_at_eof_and_with_lookahead() {
        use super::Encoding;

        for encoding in [Encoding::P50k, Encoding::Cl100k] {
            let regex = fancy_regex::Regex::new(encoding.pattern()).unwrap();
            let check = |text: &str| {
                let mut offset = 0;
                for piece in regex.find_iter(text) {
                    let piece = piece.unwrap();
                    assert_eq!(piece.start(), offset);
                    let rest = &text.as_bytes()[offset..];
                    assert_eq!(
                        encoding.piece(rest),
                        piece.end() - offset,
                        "pattern {}, offset {offset}, next bytes {:?}",
                        encoding.pattern(),
                        &rest[..rest.len().min(16)]
                    );
                    offset = piece.end();
                }
                assert_eq!(offset, text.len());
            };

            // Short inputs exercise both end of input and lookahead.
            let alphabet = b"a0'! \t\x0b\r\nsrvleSE";
            for len in 0..=3 {
                for mut code in 0..alphabet.len().pow(len) {
                    let mut bytes = [0; 3];
                    let part = &mut bytes[..len as usize];
                    for byte in &mut *part {
                        *byte = alphabet[code % alphabet.len()];
                        code /= alphabet.len();
                    }
                    check(std::str::from_utf8(part).unwrap());
                }
            }
            // A trailing letter distinguishes a contraction from a prefixed word.
            for &first in b"stmdrvlSTMDRVL" {
                for &second in b"eElLx" {
                    let bytes = [b'\'', first, second, b'z'];
                    for end in 2..=bytes.len() {
                        check(std::str::from_utf8(&bytes[..end]).unwrap());
                    }
                }
            }

            // Exercise maximum-length whitespace without paying for BPE merges.
            let spaces = " ".repeat(128 * 1024 - 2);
            check(&format!("\n{spaces}7"));
            check(&format!("\t{spaces} "));
            check(&" ".repeat(128 * 1024));
        }
    }

    #[test]
    fn large_ascii_counts_keep_the_original_boundary() {
        let reference = tiktoken_rs::cl100k_base().unwrap();
        let source = tiktoken_rs::p50k_base().unwrap();
        let s = "fn x() { return 12345; }\n".repeat(6000);
        for n in [128 * 1024 - 1, 128 * 1024, 128 * 1024 + 1] {
            let text = &s[..n];
            assert_eq!(
                cl100k().unwrap().count(text),
                reference.encode_ordinary(text).len()
            );
            assert_eq!(
                super::super::p50k::count(text),
                source.encode_with_special_tokens(text).len()
            );
        }
    }
    #[test]
    fn ordinary_counts_lengths_and_every_utf8_cut_match_cl100k() {
        let reference = tiktoken_rs::cl100k_base().unwrap();
        let delivery = cl100k().unwrap();
        let long = format!("{}\r\n{}", "a".repeat(500), " ".repeat(1024));
        for text in [
            "",
            "1234567890_12 SELECT zip(Δ, 𐐷, 日本語);\r\n\t ",
            "'s 'D 'm 'll 're 've can't  x1_中 + null=\0\u{200b} \n\n",
            "🍦👩‍🔬\u{2028}a\u{301}⛳️𐀀\r\n",
            "<|endoftext|><|fim_prefix|>\n<|endofprompt|>",
            "I'll walk 123456_x..\r\n  // x\x0bY \t123\n  ",
            &long,
        ] {
            let ids = reference.encode_ordinary(text);
            let lengths = delivery.encode_ordinary(text);
            assert_eq!(delivery.count(text), ids.len());
            let expected: Vec<u8> = reference
                ._decode_native_and_split(ids.clone())
                .map(|part| u8::try_from(part.len()).unwrap())
                .collect();
            assert_eq!(lengths.sizes, expected);
            for n in 0..=ids.len() {
                let decoded = (n.saturating_sub(3)..=n)
                    .rev()
                    .find_map(|stop| reference.decode(ids[..stop].to_vec()).ok())
                    .unwrap_or_default();
                assert_eq!(&text[..lengths.prefix_len(n)], decoded);
            }
        }
    }

    #[test]
    fn source_and_delivery_patterns_remain_separate_on_workers() {
        let source = tiktoken_rs::p50k_base().unwrap();
        let reference = tiktoken_rs::cl100k_base().unwrap();
        std::thread::scope(|scope| {
            for first in [true, false, false, true, false, true] {
                let (source, reference) = (&source, &reference);
                scope.spawn(move || {
                    for s in ["10_5000341", "UTF\n\n\r文", "<|endoftext|>", "  +!= .ᚠ"] {
                        let check_source = || {
                            assert_eq!(
                                super::super::p50k::count(s),
                                source.encode_with_special_tokens(s).len()
                            );
                        };
                        if first {
                            check_source();
                        }
                        assert_eq!(
                            cl100k().unwrap().count(s),
                            reference.encode_ordinary(s).len()
                        );
                        check_source();
                    }
                });
            }
        });
    }
}
