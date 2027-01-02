//! Opt-in benchmark diagnostics. Emit source coordinates to stderr only.
//! A plain search never serializes the candidate pool or the source text.
use super::*;

pub(in crate::search) fn enabled() -> bool {
    std::env::var_os("PROBE_TRACE_RETRIEVAL").is_some_and(|v| v == "1")
}

pub(in crate::search) fn emit(stage: &str, value: impl serde::Serialize) {
    if let Ok(event) = serde_json::to_string(&(stage, value)) {
        eprintln!("probe-retrieval {event}");
    }
}

pub(super) fn candidates(stage: &str, docs: &[Candidate]) {
    emit(
        stage,
        docs.iter()
            .map(|d| (d.path.as_path(), d.lines))
            .collect::<Vec<_>>(),
    );
}

pub(in crate::search) fn results(stage: &str, hits: &[SearchResult]) {
    emit(
        stage,
        hits.iter()
            .map(|r| (&r.file, r.lines, r.context_role))
            .collect::<Vec<_>>(),
    );
}
