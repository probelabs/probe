//! Exact p50k counts without constructing the decoder, sorted vocabulary
//! and special-token machinery needed by the public token ID API.
use super::packed::{Counter, Encoding};
use fancy_regex::Regex;
use std::cell::OnceCell;

// Keep in sync with tiktoken-rs 0.6.0 p50k_base. The canonical encoder
// handles inputs with special tokens and any regex matching errors.
fn counter() -> &'static Counter {
    thread_local! { static LOCAL: OnceCell<Regex> = const { OnceCell::new() }; }
    static COUNTER: Counter = Counter::new(
        include_bytes!(concat!(env!("OUT_DIR"), "/p50k.ranks")),
        Encoding::P50k,
        &LOCAL,
    );
    &COUNTER
}

pub(super) fn count(text: &str) -> usize {
    if !text.contains("<|endoftext|>") {
        if let Some(n) = counter().try_count(text) {
            return n;
        }
    }
    super::get_tokenizer()
        .encode_with_special_tokens(text)
        .len()
}
