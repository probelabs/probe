/// Returns the longest prefix of `text` that fits in `max_bytes` and ends on a
/// UTF-8 char boundary.
///
/// Slicing a `&str` at a raw byte offset panics when a multi-byte character
/// (such as CJK text or an em dash) straddles that offset.
///
/// # Examples
///
/// ```
/// use probe_code::utils::text::truncate_to_char_boundary;
///
/// assert_eq!(truncate_to_char_boundary("short", 10), "short");
/// assert_eq!(truncate_to_char_boundary("a表b", 2), "a");
/// assert_eq!(truncate_to_char_boundary("a表b", 4), "a表");
/// ```
pub fn truncate_to_char_boundary(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Returns the longest suffix of `text` that fits in `max_bytes` and starts on
/// a UTF-8 char boundary.
///
/// # Examples
///
/// ```
/// use probe_code::utils::text::truncate_tail_to_char_boundary;
///
/// assert_eq!(truncate_tail_to_char_boundary("short", 10), "short");
/// assert_eq!(truncate_tail_to_char_boundary("a表b", 2), "b");
/// assert_eq!(truncate_tail_to_char_boundary("a表b", 4), "表b");
/// ```
pub fn truncate_tail_to_char_boundary(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut start = text.len() - max_bytes;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

#[cfg(test)]
mod tests {
    use super::{truncate_tail_to_char_boundary, truncate_to_char_boundary};

    #[test]
    fn test_truncate_to_char_boundary() {
        assert_eq!(truncate_to_char_boundary("short", 50), "short");
        assert_eq!(truncate_to_char_boundary("abcdef", 3), "abc");
        // Em dash occupies bytes 1..4, so a 2-byte budget backs off to 1.
        assert_eq!(truncate_to_char_boundary("a\u{2014}b", 2), "a");
        assert_eq!(truncate_to_char_boundary("a\u{2014}b", 4), "a\u{2014}");
        // CJK character '表' occupies bytes 1..4; cutting inside it backs off to 1.
        assert_eq!(truncate_to_char_boundary("a表b", 2), "a");
        assert_eq!(truncate_to_char_boundary("a表b", 3), "a");
        assert_eq!(truncate_to_char_boundary("a表b", 4), "a表");
        assert_eq!(truncate_to_char_boundary("表", 0), "");
    }

    #[test]
    fn test_truncate_tail_to_char_boundary() {
        assert_eq!(truncate_tail_to_char_boundary("short", 50), "short");
        assert_eq!(truncate_tail_to_char_boundary("abcdef", 3), "def");
        // '表' occupies bytes 1..4 in "a表b" (len 5); start = 5 - 3 = 2 lands inside '表'.
        assert_eq!(truncate_tail_to_char_boundary("a表b", 2), "b");
        assert_eq!(truncate_tail_to_char_boundary("a表b", 3), "b");
        assert_eq!(truncate_tail_to_char_boundary("a表b", 4), "表b");
        assert_eq!(truncate_tail_to_char_boundary("表", 0), "");
    }
}
