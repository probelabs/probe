//! Rust outer attributes are siblings of the declaration. Keep their source
//! coordinates separate from body ranking and from the declaration's own row.
use super::{Coordinate, File};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};
use tree_sitter::Node;

/// Keep the byte boundaries too. A condition can end on the declaration line.
pub(in crate::search) fn rust_conditions<'t>(item: Node<'t>, source: &str) -> Vec<Node<'t>> {
    let mut conditions = Vec::new();
    let mut previous = item.prev_named_sibling();
    while let Some(node) = previous {
        previous = node.prev_named_sibling();
        match node.kind() {
            "line_comment" | "block_comment" => continue,
            "attribute_item" => {}
            _ => break,
        }
        let Some(attr) = node.named_child(0) else {
            continue;
        };
        if node.has_error()
            || attr.child_by_field_name("arguments").is_none()
            || !attr.named_child(0).is_some_and(|path| {
                matches!(path.utf8_text(source.as_bytes()), Ok("cfg" | "cfg_attr"))
            })
        {
            continue;
        }
        conditions.push(node);
    }
    conditions.reverse();
    conditions
}

#[derive(Default)]
pub(super) struct Guards(BTreeMap<usize, Vec<usize>>);

impl Guards {
    pub(super) fn record(&mut self, item: Node<'_>, source: &str) {
        let declaration = item.start_position().row;
        let mut rows = Vec::new();
        for attr in rust_conditions(item, source) {
            let start = attr.start_position();
            // Do not lift the end of an unrelated item into this excerpt.
            if rows.last() != Some(&start.row)
                && !source[attr.start_byte() - start.column..attr.start_byte()]
                    .trim()
                    .is_empty()
            {
                continue;
            }
            let end = (attr.end_position().row + 1).min(declaration);
            rows.extend(start.row..end);
        }
        rows.dedup();
        if !rows.is_empty() {
            self.0.insert(declaration, rows);
        }
    }
}

pub(super) struct Guarded<'a> {
    rows: Cow<'a, [Coordinate]>,
    // Each range ends with its declaration. Earlier rows are its conditions.
    groups: Vec<Range<usize>>,
}

pub(super) fn expand<'a>(files: &[File], selected: &'a [Coordinate]) -> Guarded<'a> {
    let mut result = Guarded {
        rows: Cow::Borrowed(selected),
        groups: Vec::new(),
    };
    if files.iter().all(|f| f.guards.0.is_empty()) {
        return result;
    }
    // Only augment already selected implementations. Limit the extra work
    // before exact token accounting, including for repeated common names.
    let mut attached = BTreeMap::new();
    let mut moved = BTreeSet::new();
    for &site @ (fi, row) in selected {
        let file = &files[fi];
        let Some(attrs) = file.guards.0.get(&row) else {
            continue;
        };
        if moved.len() + attrs.len() > 32
            || !attrs
                .iter()
                .all(|&n| file.visible[n] || file.lines[n].trim().is_empty())
        {
            continue;
        }
        let rows: Vec<_> = attrs
            .iter()
            .filter(|&&n| file.visible[n])
            .map(|&n| (fi, n))
            .collect();
        moved.extend(rows.iter().copied());
        attached.insert(site, rows);
    }
    // A requested owner may have already selected these attributes. Move
    // those rows alongside their method instead of printing them twice.
    let mut rows = Vec::with_capacity(selected.len() + moved.len());
    for &site in selected {
        if moved.contains(&site) {
            continue;
        }
        if let Some(attrs) = attached.get(&site) {
            let start = rows.len();
            rows.extend(attrs);
            result.groups.push(start..rows.len() + 1);
        }
        rows.push(site);
    }
    result.rows = Cow::Owned(rows);
    result
}

impl Guarded<'_> {
    pub(super) fn as_slice(&self) -> &[Coordinate] {
        &self.rows
    }

    // A clipped prefix cannot leave half an attribute or a condition with
    // no declaration. Explicit query hits remain independently admissible.
    pub(super) fn skip(&self, i: usize, limit: usize, required: &[Coordinate]) -> bool {
        self.groups.iter().any(|g| g.contains(&i) && g.end > limit)
            && !required.contains(&self.rows[i])
    }

    // An independently required lexical hit can still occupy part of a
    // condition group when its build condition exceeds the hard cap.
    pub(super) fn incomplete(&self, limit: usize, required: &[Coordinate]) -> bool {
        self.groups.iter().filter(|g| g.end > limit).any(|g| {
            let rows = &self.rows[g.clone()];
            rows.iter().any(|r| required.contains(r)) && !rows.iter().all(|r| required.contains(r))
        })
    }

    // Ambiguous implementations are absent from unique-definition rescue.
    // Fit each condition and declaration together after preserving the hits.
    pub(super) fn reserve(
        &self,
        required: &mut Vec<Coordinate>,
        fits: impl Fn(&[Coordinate]) -> bool,
    ) {
        for group in &self.groups {
            let before = required.len();
            for row in &self.rows[group.clone()] {
                if !required.contains(row) {
                    required.push(*row);
                }
            }
            if !fits(required) {
                required.truncate(before);
            }
        }
    }
}
