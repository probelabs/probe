//! Fit the delivered CLI outline before acknowledging any of its ranges.
//! A retry changes only the renderer. Ranking, scope and cursor options
//! remain those of the original request.
use super::{QueryPlan, RenderMode, RenderedOutline};
use crate::search::search_runner::SearchPage;

#[cfg_attr(test, derive(Default))]
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) struct Attempt {
    rows: usize,
    relative: bool,
    replay: bool,
    implicit: bool,
    allow_uses: bool,
    nearby_lines: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Snapshot {
    Original(u64),
    Verified,
    Changed,
}

pub(super) struct Buffer {
    pub text: String,
    pub allow_uses: bool,
    pub added_uses: bool,
    pub nearby_lines: usize,
    pub call_snapshots: super::HashMap<super::PathBuf, Snapshot>,
    pub added_nearby: bool,
    byte_limit: usize,
    overflow: bool,
    pub ranks: Vec<serde_json::Value>,
    pub relative: bool,
    remaining: usize,
    pub row_ends: Vec<usize>,
    pub cut: bool,
    pub summary: usize,
    pub owners: super::usage::owners::Files,
    pub captions: Vec<(usize, String)>,
}

// An annotation is optional. Bound the extra page allocation and BPE pass
// even if the caller requests an unusually large outline.
const ANNOTATION_BYTES: usize = 512 * 1024;

const IMPLICIT_BYTES: usize = super::DEFAULT_OUTLINE_TOKENS * 8;

// Without an explicit budget the CLI normally streams. Bound the optional
// preview, including file headings, paths, diagnostics and skipped rows.
impl std::fmt::Write for Buffer {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.overflow |= s.len() > self.byte_limit.saturating_sub(self.text.len());
        if !self.overflow {
            self.text.push_str(s);
        }
        Ok(())
    }
}

impl Buffer {
    pub(super) fn verify_call_source(&mut self, path: &super::Path, text: &str) {
        if let Some(entry) = self.call_snapshots.get_mut(path) {
            let hash =
                crate::search::file_processing::compute_content_hash(text, &path.to_string_lossy());
            *entry = if *entry == Snapshot::Original(hash) {
                Snapshot::Verified
            } else {
                Snapshot::Changed
            };
        }
    }

    pub fn new(pass: Attempt) -> Self {
        Self {
            text: String::new(),
            allow_uses: pass.allow_uses,
            added_uses: false,
            nearby_lines: pass.nearby_lines,
            call_snapshots: Default::default(),
            added_nearby: false,
            byte_limit: if pass.implicit {
                IMPLICIT_BYTES
            } else {
                usize::MAX
            },
            overflow: false,
            ranks: Vec::new(),
            relative: pass.relative,
            remaining: pass.rows,
            row_ends: Vec::new(),
            cut: false,
            summary: 0,
            owners: None,
            captions: Vec::new(),
        }
    }

    /// An ordinary token covers at least one byte. For short responses no
    /// second tokenizer needs to be initialized.
    fn cutoff(&self, header: &str, footer: &str, next: &str, limit: usize) -> Option<usize> {
        if header.len() + self.text.len() + footer.len() <= limit {
            return None;
        }
        let Ok(bpe) = crate::search::context_graph::tokenizer() else {
            return Some(limit.saturating_sub(header.len() + footer.len()));
        };
        let page = format!("{header}{}{footer}", self.text);
        let tokens = bpe.encode_ordinary(&page);
        if tokens.len() <= limit {
            return None;
        }
        // Include the compact footer and the source summary. The next attempt
        // is measured again, so a variable-length hint cannot overflow silently.
        let reserved = bpe.count(&format!(
            "... omitted at line 1000 (outline budget) ...\n{}{next}",
            &self.text[self.summary..]
        ));
        let end = limit.saturating_sub(reserved);
        Some(tokens.prefix_len(end).saturating_sub(header.len()))
    }

    /// Page admission and continuation take priority over orientation.
    /// Measure the entire annotated reply before committing any labels.
    fn annotated(&self, limit: usize) -> Option<String> {
        if self.cut || self.captions.is_empty() {
            return None;
        }
        let bytes = self
            .captions
            .iter()
            .try_fold(self.text.len(), |n, (_, label)| n.checked_add(label.len()))?;
        if bytes > ANNOTATION_BYTES.min(limit.saturating_mul(8)) {
            return None;
        }
        let mut full = String::with_capacity(bytes);
        let mut cursor = 0;
        for (end, label) in &self.captions {
            full.push_str(&self.text[cursor..*end]);
            full.push_str(label);
            cursor = *end;
        }
        full.push_str(&self.text[cursor..]);
        Some(full)
    }

    pub fn reserve_rows(&mut self, n: usize) -> usize {
        let take = n.min(self.remaining);
        self.remaining -= take;
        self.cut |= take < n;
        take
    }

    pub fn defer(&mut self) -> bool {
        self.cut |= self.remaining == 0;
        self.cut
    }
}

impl RenderMode {
    pub(super) fn replaying(self) -> bool {
        matches!(
            self,
            Self::Replay | Self::Buffered(Attempt { replay: true, .. })
        )
    }
}

impl SearchPage<'_> {
    /// Include CLI framing when applying an explicit, agent-sized budget.
    pub fn render_cli_page(
        &self,
        plan: Option<&QueryPlan>,
        heading: &str,
        footer: impl Fn(&RenderedOutline) -> String,
    ) -> Option<RenderedOutline> {
        self.deliver(plan, heading, &footer, false)
    }

    fn deliver(
        &self,
        plan: Option<&QueryPlan>,
        heading: &str,
        footer: &dyn Fn(&RenderedOutline) -> String,
        replay: bool,
    ) -> Option<RenderedOutline> {
        let mode = if replay {
            RenderMode::Replay
        } else {
            RenderMode::Cli
        };
        // A stateless continuation hashes the displayed rows. Replay
        // must make the same choices as the initial request.
        // A trailing open parenthesis requests call sites. Keep plain
        // name searches, truncated inventories and cache hits unchanged.
        let call_page = self.options.max_bytes.is_none()
            && self.options.max_results.is_none()
            && plan.is_some_and(|p| p.exact)
            && super::exact_name(plan).is_some_and(|term| term.ends_with('('))
            && self.results.cached_blocks_skipped.unwrap_or_default() == 0
            && self
                .results
                .files_skipped_early_termination
                .unwrap_or_default()
                == 0
            && !self.unlisted_exact_matches()
            && self.blocks().1.is_empty()
            && !self.notes.site_outline
            && self.compact_names.is_none();
        let nearby_lines = if call_page {
            super::initializer::nearby::width(
                self.blocks().0,
                self.options
                    .max_tokens
                    .unwrap_or(super::DEFAULT_OUTLINE_TOKENS),
            )
        } else {
            0
        };
        let implicit = self.options.max_tokens.is_none()
            && (call_page
                || self
                    .notes
                    .call_owners
                    .as_ref()
                    .is_some_and(|files| !files.is_empty()))
            && self
                .blocks()
                .0
                .iter()
                .try_fold(IMPLICIT_BYTES, |n, block| n.checked_sub(block.code.len()))
                .is_some();
        let Some(limit) = self
            .options
            .max_tokens
            .or(implicit.then_some(super::DEFAULT_OUTLINE_TOKENS))
            .filter(|&n| {
                n >= 1024
                    && self.format == "outline"
                    && !self.options.dry_run
                    && !self.options.files_only
                    && !self.options.lsp
                    && self.notes.direct_preview.is_none()
            })
        else {
            return self.render_mode(plan, mode);
        };
        // A random hex session ID has a variable token count. Charge a
        // fixed upper bound for its leading space and bytes so two fresh
        // sessions split at the same source row. The real ID is still printed.
        let mut heading = heading.to_owned();
        let mut limit = limit;
        if let Some(id) = self.options.session {
            if id.len() <= 32 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
                heading.push_str("Session ID:\n");
                limit = limit.saturating_sub(1 + id.len());
            } else {
                heading.push_str(&format!("Session ID: {id}\n"));
            }
        }
        let relative = !implicit
            && self.roots.len() == 1
            && std::env::current_dir().is_ok_and(|p| p == self.options.path)
            && std::env::var_os("PROBE_SEARCH_NO_FOLD").is_none();
        let mut pass = Attempt {
            rows: usize::MAX,
            relative,
            replay,
            implicit,
            allow_uses: !implicit || call_page,
            nearby_lines,
        };
        // At most three retries for optional context, followed by the
        // usual bounded retries through the last complete row.
        let mut retries = 0;
        while retries < 5 {
            let mut result = self.render_mode(plan, RenderMode::Buffered(pass))?;
            let mut output = result.continuation.buffer.take()?;
            if output.overflow {
                if output.added_nearby && pass.nearby_lines > 0 {
                    pass.nearby_lines = 0;
                    continue;
                }
                if output.added_uses && pass.allow_uses {
                    pass.allow_uses = false;
                    continue;
                }
                // Nothing has been emitted or acknowledged yet.
                return self.render_mode(plan, mode);
            }
            let next = if let Some(token) = result.continuation() {
                format!("More matches omitted. For the next page, repeat with --session {token}\n")
            } else if !result.ranges.is_empty() && self.options.session.is_some() {
                "Outline clipped. Repeat with the same --session <ID>.\n".to_owned()
            } else {
                "More matches omitted. Narrow the search or increase --max-tokens.\n".to_owned()
            };
            let mut shortened = output.cut;
            let mut tail = if shortened {
                next.clone()
            } else {
                footer(&result)
            };
            let mut cutoff = if implicit {
                None
            } else {
                output.cutoff(&heading, &tail, &next, limit)
            };
            // A list of skipped paths can cost more than all delivered code.
            // Shorten that list before sacrificing even a single source row.
            if cutoff.is_some_and(|n| n >= output.summary)
                && tail.len() > next.len()
                && (tail.contains("--session new:")
                    || tail.contains("--session <ID>")
                    || (self.options.session.is_some()
                        && self.options.max_results.is_some()
                        && !self.blocks().1.is_empty()))
            {
                shortened = true;
                tail.clone_from(&next);
                cutoff = output.cutoff(&heading, &tail, &next, limit);
            }
            if let Some(target) = cutoff {
                // Source reservations do not include all paths and framing.
                // Before clipping a match, retry the same page without
                // optional uses. Nothing has been printed or acknowledged.
                if output.added_nearby && pass.nearby_lines > 0 {
                    pass.nearby_lines = 0;
                    continue;
                }
                if pass.allow_uses && output.added_uses {
                    // An exact search of a subdirectory may repeat the
                    // absolute working directory on every file. Shorten
                    // those headings before giving up useful context.
                    if !pass.relative
                        && self.roots.len() == 1
                        && std::env::var_os("PROBE_SEARCH_NO_FOLD").is_none()
                        && std::env::current_dir()
                            .is_ok_and(|cwd| self.options.path.starts_with(cwd))
                    {
                        pass.relative = true;
                    } else {
                        pass.allow_uses = false;
                    }
                    continue;
                }
                // The first render fixes the order. Reserve space for guidance,
                // then replay through the last complete row that fits. Let the
                // ordinary renderer account for omitted rows and cache coverage.
                if pass.rows <= 1 {
                    break;
                }
                retries += 1;
                let keep = output.row_ends.partition_point(|&n| n <= target);
                pass.rows = keep.max(1).min(pass.rows.saturating_sub(1));
            } else {
                if let Some(full) = (!shortened).then(|| output.annotated(limit)).flatten() {
                    let trial = result.continuation.with_captions(&output.captions);
                    let original = std::mem::replace(&mut result.continuation, trial);
                    let annotated_tail = footer(&result);
                    let bytes = heading.len() + full.len() + annotated_tail.len();
                    if bytes <= limit
                        || (bytes <= ANNOTATION_BYTES
                            && crate::search::context_graph::tokenizer().is_ok_and(|bpe| {
                                bpe.count(&format!("{heading}{full}{annotated_tail}")) <= limit
                            }))
                    {
                        output.text = full;
                        tail = annotated_tail;
                    } else {
                        result.continuation = original;
                    }
                }
                result.cli_footer = Some(tail);
                if !replay {
                    for ranks in output.ranks {
                        eprintln!("PROBE_SEARCH_RANKS {ranks}");
                    }
                    print!("{}", output.text);
                }
                return Some(result);
            }
        }
        // No attempt fit. Do not cache or replay a page the client cannot see.
        Some(RenderedOutline {
            cli_footer: Some("No results found.\nNo source fit the token budget.\n".to_owned()),
            ..Default::default()
        })
    }

    pub fn resume_cli(
        &self,
        plan: Option<&QueryPlan>,
        token: &str,
        heading: &str,
        footer: impl Fn(&RenderedOutline) -> String,
    ) -> anyhow::Result<String> {
        self.resume_using(token, || self.deliver(plan, heading, &footer, true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write;

    #[test]
    fn implicit_preview_limits_included_framing_and_stops_appending() {
        let mut page = Buffer::new(Attempt {
            rows: usize::MAX,
            relative: false,
            replay: false,
            implicit: true,
            allow_uses: true,
            nearby_lines: 0,
        });
        page.write_str("File: ").unwrap();
        page.write_str(&"x".repeat(IMPLICIT_BYTES - 6)).unwrap();
        assert_eq!(page.text.len(), IMPLICIT_BYTES);
        assert!(!page.overflow);
        writeln!(page, "one more path").unwrap();
        page.write_str("source would follow").unwrap();
        assert!(page.overflow);
        assert_eq!(page.text.len(), IMPLICIT_BYTES);
    }
}
