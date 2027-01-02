//! A definition behind a build condition is not an unconditional match.
//! Preserve the condition when a complete, verified body is already on the page.
use super::*;
use crate::search::context_graph::guards::rust_conditions;

fn verified(d: &Candidate, paged: bool) -> Option<(usize, &str)> {
    // The attribute and function can share an entire line. Locate the
    // function by its ranked name position, then compare its full source.
    let (item, src) = owner_context::method(d)?;
    if item.kind() != "function_item" || support::text(item, src) != d.code {
        return None;
    }
    let attrs = rust_conditions(item, src);
    let first = *attrs.first()?;
    let start = first.start_position().row + 1;
    // The session key and continuation resolver both need the AST range.
    if (paged && start != d.lines.0)
        || d.lines.0.checked_sub(start)? > 16
        || leading_context(item, src).1 != d.doc
    {
        return None;
    }
    let prefix = &src[first.start_byte()..item.start_byte()];
    if prefix.len() > 1024
        || prefix
            .lines()
            .any(|line| line.chars().any(|c| c.is_control() && c != '\t'))
    {
        return None;
    }
    // Retrieval records sibling text nearest first. Only restore the exact
    // conditions it saw, with whitespace between them and the declaration.
    let mut end = item.start_byte();
    let mut doc = d.doc.as_str();
    for attr in attrs.into_iter().rev() {
        if !src[attr.end_byte()..end].trim().is_empty() {
            return None;
        }
        doc = doc
            .strip_prefix(support::text(attr, src))?
            .strip_prefix('\n')?;
        end = attr.start_byte();
    }
    navigation::readable(d, (start, d.lines.1), false)
        .then_some((start, &src[first.start_byte()..item.end_byte()]))
}

pub(super) fn attach(out: &mut [SearchResult], docs: &[Candidate], options: &SearchOptions<'_>) {
    let paged = options.session.is_some() || std::env::var_os("PROBE_SESSION_ID").is_some();
    for j in 0..out.len() {
        let h = &out[j];
        if !h.file.ends_with(".rs") || h.node_type != "function_item" || h.matched_lines.is_some() {
            continue;
        }
        let Some(d) = docs.iter().find(|d| {
            d.path.as_path() == Path::new(&h.file)
                && d.eligible
                && !d.test
                && d.ambiguous
                && d.doc.contains("cfg")
                && d.lines == h.lines
                && d.code == h.code
        }) else {
            continue;
        };
        let Some((start, code)) = verified(d, paged) else {
            continue;
        };
        if start < d.lines.0
            && out
                .iter()
                .any(|other| roots::overlaps(other, &d.path, (start, d.lines.0 - 1)))
        {
            continue;
        }
        if fits_page(out, Some(j), code, options) {
            out[j].lines.0 = start;
            out[j].code = code.into();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn restore(ranked: &str, current: &str, paged: bool) -> Option<(usize, String)> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("engine.rs");
        std::fs::write(&path, current).unwrap();
        let intent = Intent {
            terms: vec!["execute".into()],
            related: HashMap::new(),
            identifier: None,
            forced: false,
            question: false,
            plain_name: false,
            actions: HashSet::new(),
        };
        let docs = collect_definitions(&path, ranked, &intent, false, None);
        let d = docs.iter().find(|d| d.name == "execute")?;
        verified(d, paged).map(|(start, text)| (start, text.into()))
    }

    #[test]
    fn shared_rows_preserve_delimiters_and_session_identity() {
        let inline = "#[cfg(unix)] fn execute() {}";
        assert_eq!(restore(inline, inline, true), Some((1, inline.into())));
        let multiline = "#[cfg(any(\n    windows,\n))] fn execute() {}";
        assert_eq!(
            restore(multiline, multiline, false),
            Some((1, multiline.into()))
        );
        assert!(restore(multiline, multiline, true).is_none());
    }

    #[test]
    fn refuse_changed_guards_intervening_text_and_hidden_tests() {
        let original = "#[cfg(unix)]\nfn execute() {}";
        assert!(restore(original, &original.replace("unix", "windows"), false).is_none());
        let both = "#[cfg(feature = \"tiny\")]\n#[cfg(unix)]\nfn execute() {}";
        assert!(restore(both, &format!("\n{original}"), false).is_none());
        for src in [
            "#[cfg(unix)]\n// #[cfg(other)]\nfn execute() {}",
            "#[cfg(unix)]\nfn execute() { #[cfg(test)] fn hidden() {} }",
        ] {
            assert!(restore(src, src, false).is_none(), "{src}");
        }
    }
}
