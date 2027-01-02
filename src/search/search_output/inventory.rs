//! Budget complete structured inventory replies. A path may grow when
//! escaped, and an unshown path must never leak into skipped source blocks.
use super::{escape_xml, json_results, SearchLimits, SearchResult};
use crate::search::context_graph::tokenizer;
use anyhow::Result;
use std::fmt::Write;

pub(super) fn render(
    paths: &[SearchResult],
    skipped: usize,
    unchecked: usize,
    format: &str,
    limits: Option<&SearchLimits>,
    session: Option<&str>,
) -> Result<String> {
    let total = paths.len() + skipped;
    let serialize = |n: usize| -> Result<String> {
        let selected = &paths[..n];
        if format == "json" {
            let entries = selected.iter().collect::<Vec<_>>();
            let mut response = json_results(&entries, None, limits, session, &[]);
            response["summary"]["omitted_paths"] = (total - n).into();
            response["summary"]["unchecked_files"] = unchecked.into();
            return Ok(serde_json::to_string(&response)? + "\n");
        }

        // Use the same XML elements as a source search without evaluating
        // outlines or allocating an empty code cache for every path.
        let outline = format == "outline-xml";
        let root = if outline { "matches" } else { "probe_results" };
        let mut body = format!("<{root}>\n");
        if let Some(id) = session.filter(|_| !outline) {
            writeln!(body, "<session>{}</session>", escape_xml(id))?;
        }
        for hit in selected {
            let file = escape_xml(&hit.file);
            if outline {
                writeln!(body, "<file path=\"{file}\">\n</file>")?;
            } else {
                writeln!(body, "<result><file>{file}</file><lines>1-1</lines><node_type>file</node_type><code></code></result>")?;
            }
        }
        if let Some(id) = session.filter(|_| outline) {
            writeln!(body, "<session>{}</session>", escape_xml(id))?;
        }
        if !outline {
            writeln!(body, "<summary><count>{n}</count><total_bytes>0</total_bytes><total_tokens>0</total_tokens></summary>")?;
        }
        if let Some(limits) = limits {
            body.push_str("<limits>\n");
            for (name, value) in [
                ("max_results", limits.max_results),
                ("max_tokens", limits.max_tokens),
                ("max_bytes", limits.max_bytes),
            ] {
                if let Some(v) = value {
                    writeln!(body, "<{name}>{v}</{name}>")?;
                }
            }
            body.push_str("<total_bytes>0</total_bytes><total_tokens>0</total_tokens></limits>\n");
        }
        writeln!(body, "<omitted_paths>{}</omitted_paths>", total - n)?;
        writeln!(body, "<unchecked_files>{unchecked}</unchecked_files>")?;
        if !outline {
            writeln!(body, "<version>{}</version>", crate::version::get_version())?;
        }
        writeln!(body, "</{root}>")?;
        Ok(body)
    };

    let mut hi = paths.len();
    let full = serialize(hi)?;
    let Some(cap) = limits.and_then(|l| l.max_tokens).filter(|&n| n >= 1024) else {
        return Ok(full);
    };
    if full.len() <= cap || tokenizer()?.count(&full) <= cap {
        return Ok(full);
    }
    // Keep only complete serializations, including counts and session.
    let bpe = tokenizer()?;
    let mut lo = 0;
    let mut best = serialize(0)?;
    anyhow::ensure!(
        bpe.count(&best) <= cap,
        "Use a shorter session ID or increase --max-tokens."
    );
    while hi.saturating_sub(lo) > 1 {
        let mid = lo + (hi - lo) / 2;
        let proposal = serialize(mid)?;
        if bpe.count(&proposal) <= cap {
            lo = mid;
            best = proposal;
        } else {
            hi = mid;
        }
    }
    Ok(best)
}
