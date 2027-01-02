//! An explicit member may only have a type declaration in this scope.
//! Keep literal uses visible and never promote a stub to a runtime definition.
use super::{
    fits_page, qualified::Member, ContextRole, EarlyRankResult, HashSet, PathBuf, SearchOptions,
    SearchResult,
};
use crate::{
    extract::symbol_finder::find_all_symbols_in_file, language::extensions::declaration_stub,
};

pub(super) fn choices(
    files: &[EarlyRankResult],
    content_files: &HashSet<PathBuf>,
    scoped_files: &HashSet<PathBuf>,
    member: &Member<'_>,
    options: &SearchOptions<'_>,
) -> Option<Vec<SearchResult>> {
    // Use extract's exact owner and symbol checks. A file-level lexical
    // match (or a fallback text range) cannot establish a declaration.
    let symbol = format!("{}.{}", member.scope, member.name);
    let mut out: Vec<SearchResult> = Vec::new();
    let stubs = files.iter().filter(|f| {
        declaration_stub(&f.path)
            && scoped_files.contains(&f.path)
            && content_files.contains(&f.path)
            && (options.allow_tests || !crate::language::is_test_file(&f.path))
    });
    // Reuse the declaration shortlist limit. A stub file can contain
    // many overloads, so bound the work by file count and output budget.
    for f in stubs.take(super::CANDIDATE_FILES) {
        let Some(src) = super::super::related::read_bounded(&f.path) else {
            continue;
        };
        if !src.contains(member.scope) || !src.contains(member.name) {
            continue;
        }
        let Ok(hits) = find_all_symbols_in_file(&f.path, &symbol, &src, options.allow_tests, 0)
        else {
            continue;
        };
        for mut hit in hits {
            if hit.symbol_signature.as_deref() != Some(symbol.as_str())
                || !matches!(
                    hit.node_type.as_str(),
                    "method_signature"
                        | "function_signature"
                        | "abstract_method_signature"
                        | "function_definition"
                        | "method_definition"
                )
            {
                continue;
            }
            // Adjacent overloads of this same verified symbol form one
            // declaration block. Never bridge omitted rows or file boundaries.
            hit.tokenized_content = None;
            if let Some(last) = out
                .last_mut()
                .filter(|last| last.file == hit.file && last.lines.1 + 1 == hit.lines.0)
            {
                last.code.push('\n');
                last.code.push_str(&hit.code);
                last.lines.1 = hit.lines.1;
                continue;
            }
            if out.len() >= super::CANDIDATE_FILES
                || options.max_results.is_some_and(|n| out.len() >= n)
            {
                return None;
            }
            out.push(hit);
        }
    }
    let (last, rest) = out.split_last()?;
    if !fits_page(rest, None, &last.code, options) {
        return None;
    }
    for (i, hit) in out.iter_mut().enumerate() {
        hit.rank = Some(i + 1);
        hit.context_role = Some(ContextRole::Candidate);
        hit.parent_context = Some(vec![crate::models::ParentContext {
            node_type: "owner".into(),
            start_line: hit.lines.0,
            end_line: hit.lines.1,
            context_line: member.scope.into(),
            preceding_comments: vec![],
        }]);
    }
    super::super::search_output::choices_fit(&out, options).then_some(out)
}
