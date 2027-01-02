//! Keep decisions and outcomes near an identifier in a single-file outline.
use super::super::{definitions, support};
use super::*;

pub(super) fn extend(
    name: &str,
    section: &[&SearchResult],
    src: &OutlineSource,
    base: &[OutlineRow],
) -> Option<Vec<(usize, OutlineLineType)>> {
    if src.text.len() > 512 * 1024
        || base.len() > 1024
        || section.len() > 128
        || crate::language::is_test_file(Path::new(&section.first()?.file))
    {
        return None;
    }
    let tree = src.tree.as_ref()?;
    let lang = src.language.as_deref()?;
    let mut shown: BTreeMap<_, _> = base
        .iter()
        .filter_map(|r| Some((r.number?, r.kind)))
        .collect();
    let before = shown.len();
    let mut bytes = 0;
    let mut cover = |span: (usize, usize)| {
        let (lo, hi) = span;
        if lo == 0 || hi > src.lines.len() || lo > hi || hi - lo > 48 {
            return;
        }
        let mut cost = 0;
        let mut count = 0;
        for n in (lo..=hi).filter(|n| !shown.contains_key(n)) {
            // Never bring an omitted occurrence forward as context.
            if definitions::types::mentions(src.lines[n - 1], name) {
                return;
            }
            cost += src.lines[n - 1].len() + 1;
            count += 1;
        }
        if count == 0
            || bytes + cost > 6144
            || shown.len() + count > before + 96
            || !definitions::test_free(tree, src.text, lang, span)
        {
            return;
        }
        bytes += cost;
        for n in lo..=hi {
            shown.entry(n).or_insert(OutlineLineType::NestedContext);
        }
    };
    let mut tails = BTreeMap::new();
    for line in base
        .iter()
        .filter(|r| r.kind == OutlineLineType::MatchedLine)
        .filter_map(|r| r.number)
        .filter(|n| *n > 0 && src.lines.get(*n - 1).is_some_and(|s| s.contains(name)))
        .take(32)
    {
        let row = src.lines[line - 1];
        if row.len() > 2048 {
            continue;
        }
        let Some(id) = row.match_indices(name).take(8).find_map(|(column, _)| {
            let n = tree.root_node().named_descendant_for_point_range(
                Point::new(line - 1, column),
                Point::new(line - 1, column + name.len()),
            )?;
            ((n.kind().ends_with("identifier")
                || matches!(
                    n.kind(),
                    "name" | "constant" | "shorthand_property_identifier_pattern"
                ))
                && support::text(n, src.text) == name)
                .then_some(n)
        }) else {
            continue;
        };
        let Some(body) =
            std::iter::successors(id.parent(), |n| n.parent()).find(|n| is_function(n.kind()))
        else {
            continue;
        };
        if !invocation::covered(id, section, src) {
            continue;
        }
        // Some grammars recover inside modern syntax. Trust only a verbatim
        // suffix when the entire delimited body belongs to the ranked hit.
        if body.has_error() {
            if let Some(block) = body.child_by_field_name("body").filter(|b| {
                b.end_byte() == body.end_byte()
                    && support::text(*b, src.text).ends_with('}')
                    && invocation::covered(body, section, src)
            }) {
                tails.insert((support::range(block).1, body.start_byte()), line);
            }
            continue;
        }
        let (lo, hi) = support::range(body);
        tails.insert((hi, body.start_byte()), line);
        // Complete a short control-flow branch around this use.
        let mut first = line;
        let mut last = line;
        for parent in std::iter::successors(id.parent(), |n| n.parent()).take_while(|n| *n != body)
        {
            let (a, b) = support::range(parent);
            if b.saturating_sub(a) > 22 {
                break;
            }
            if is_guard(parent.kind())
                || parent.kind().ends_with("statement")
                || parent.kind() == "block"
            {
                first = a;
                last = b;
            }
        }
        let start = (first.saturating_sub(6).max(lo).max(1)..first)
            .rev()
            .filter(|n| !src.lines[n - 1].trim().is_empty())
            .take(2)
            .last()
            .unwrap_or(first);
        cover((start, last));
    }
    // The final use can transfer control to a return, yield or a callback
    // which no longer spells the field. Only finish a bounded suffix.
    for ((end, _), last) in tails {
        cover((last, end));
    }
    (shown.len() > before).then(|| shown.into_iter().collect())
}
