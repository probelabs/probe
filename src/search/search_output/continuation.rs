//! Verify a stateless outline before acknowledging it in a fresh session.
//! This checksum detects stale output. It never selects paths or authorizes reads.
use super::super::{cache::SearchScope, SearchOptions};
use super::RenderedOutline;
use std::hash::{DefaultHasher, Hash, Hasher};

#[derive(Default)]
pub(super) struct Continuation {
    digest: Option<DefaultHasher>,
    pub(super) replay: bool,
    pub(super) buffer: Option<super::delivery::Buffer>,
}

impl Continuation {
    pub(super) fn new(options: &SearchOptions<'_>, scope: SearchScope, replay: bool) -> Self {
        let mut digest = DefaultHasher::new();
        (
            "outline-1",
            scope.session(""),
            options.queries,
            options.reranker,
            options.frequency_search,
            options.max_tokens,
            options.max_bytes,
            options.max_results,
            options.no_merge,
            options.merge_threshold,
            options.question,
        )
            .hash(&mut digest);
        Self {
            digest: Some(digest),
            replay,
            buffer: None,
        }
    }

    pub(super) fn line(&mut self, args: std::fmt::Arguments<'_>) {
        if let Some(output) = &mut self.buffer {
            use std::fmt::Write;
            writeln!(output, "{args}").unwrap();
        } else if !self.replay {
            println!("{args}");
        }
    }

    pub(super) fn note_calls(&mut self, file: &str, shown: &[usize]) {
        let Some(output) = &mut self.buffer else {
            return;
        };
        if let Some(label) = super::usage::owners::caption(&output.owners, file, shown) {
            output.captions.push((output.text.len(), label));
        }
    }

    // Compute the annotated footer against a trial digest. A rejected
    // annotation must not change the cursor for the delivered source page.
    pub(super) fn with_captions(&self, captions: &[(usize, String)]) -> Self {
        let mut digest = self.digest.clone();
        if let Some(hash) = digest.as_mut() {
            for (_, label) in captions {
                label.hash(hash);
            }
        }
        Self {
            digest,
            replay: self.replay,
            buffer: None,
        }
    }

    // Include the actual rendered bytes, not just the range of the enclosing function.
    pub(super) fn block(&mut self, path: &str, block: &str) {
        if let Some(hash) = self.digest.as_mut() {
            // Color is a property of the terminal, not the requested rows.
            static COLOR: std::sync::LazyLock<regex::Regex> =
                std::sync::LazyLock::new(|| regex::Regex::new(r"\x1b\[[0-9;]*m").unwrap());
            path.hash(hash);
            if block.contains('\x1b') {
                COLOR.replace_all(block, "").as_ref().hash(hash);
            } else {
                block.hash(hash);
            }
        }
        if let Some(output) = &mut self.buffer {
            use std::fmt::Write;
            output.write_str(block).unwrap();
        } else if !self.replay {
            print!("{block}");
        }
    }
}

impl RenderedOutline {
    /// Copy this session argument when asking for the page after a stateless reply.
    pub fn continuation(&self) -> Option<String> {
        if self.ranges.is_empty() {
            return None;
        }
        let mut hash = self.continuation.digest.clone()?;
        self.ranges.hash(&mut hash);
        Some(format!("new:{:016x}", hash.finish()))
    }
}
