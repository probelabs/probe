//! Syntax-only dependencies for already displayed Rust operations. Macro names
//! never enter the ordinary method index, including in a newly read module.
use super::{
    rank::Chunk,
    source::{self, File, Names},
    visible::Shown,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    path::{Path, PathBuf},
};
use tree_sitter::Node;

#[derive(Default)]
pub(super) struct Facts {
    children: BTreeMap<String, Option<usize>>,
    gated: bool,
    imports: Vec<(usize, String)>,
    definitions: BTreeMap<String, Option<Range<usize>>>,
    tables: BTreeMap<String, Option<Range<usize>>>,
    calls: Vec<(usize, String)>,
    reads: Vec<(usize, String)>,
}

impl Facts {
    pub fn visit(&mut self, n: Node, src: &str, rows: Range<usize>) {
        let text = |v: Node| v.utf8_text(src.as_bytes()).unwrap_or_default();
        let name = |v: Node| {
            (v.kind() == "identifier" && v.end_byte() - v.start_byte() <= 128)
                .then(|| text(v).to_owned())
        };
        match n.kind() {
            "inner_attribute_item"
                if n.named_child(0)
                    .and_then(|a| a.named_child(0))
                    .is_some_and(|a| text(a) == "cfg") =>
            {
                self.gated = true
            }
            "macro_invocation" | "index_expression" => {
                let is_call = n.kind() == "macro_invocation";
                let node = if is_call {
                    n.child_by_field_name("macro")
                } else {
                    n.named_child(0)
                };
                if let Some(id) = node.and_then(name) {
                    let refs = if is_call {
                        &mut self.calls
                    } else {
                        &mut self.reads
                    };
                    refs.push((rows.start, id));
                }
            }
            "macro_definition" | "mod_item" | "static_item" | "const_item" => {
                let Some(id) = n.child_by_field_name("name").and_then(name) else {
                    return;
                };
                let top = n.parent().is_some_and(|p| p.kind() == "source_file");
                let attrs =
                    std::iter::successors(n.prev_named_sibling(), |a| a.prev_named_sibling())
                        .take_while(|a| {
                            matches!(
                                a.kind(),
                                "attribute_item" | "line_comment" | "block_comment"
                            )
                        })
                        .filter(|a| a.kind() == "attribute_item")
                        .map(text);
                if n.kind() == "mod_item" {
                    if top {
                        let plain = !n.has_error() && n.child_by_field_name("body").is_none();
                        let attrs: Vec<_> = attrs.collect();
                        if plain && attrs == ["#[macro_use]"] {
                            self.imports.push((rows.start, id.clone()));
                        }
                        self.children
                            .entry(id)
                            .and_modify(|v| *v = None)
                            .or_insert((plain && attrs.is_empty()).then_some(rows.start));
                    }
                    return;
                }
                let mac = n.kind() == "macro_definition";
                // We can only emit entire rows. Avoid leaking an adjacent
                // declaration when a source file puts two items on one line.
                let start = n.start_byte();
                let clean_start = src[start - n.start_position().column..start]
                    .trim()
                    .is_empty();
                let clean_end = src[n.end_byte()..].lines().next().is_none_or(|s| {
                    let tail = s.trim_start().trim_start_matches(';').trim_start();
                    tail.is_empty() || tail.starts_with("//")
                });
                let usable = top
                    && clean_start
                    && clean_end
                    && !n.has_error()
                    && rows.len() <= 32
                    && attrs
                        .into_iter()
                        .all(|a| !a.contains("cfg") && !a.contains("test"))
                    && (!mac || !crate::search::definitions::macro_links::gated_body(n, src));
                let defs = if mac {
                    &mut self.definitions
                } else {
                    &mut self.tables
                };
                defs.entry(id)
                    .and_modify(|d| *d = None)
                    .or_insert(usable.then_some(rows));
            }
            _ => {}
        }
    }
}

// A caller can receive textual macros from a preceding module declaration
// in this file or from its parent. Use only the walker's paths and an
// explicit mod item. Extra files never participate in general ranking.
struct Modules<'a> {
    root: &'a Path,
    paths: &'a [PathBuf],
    shown: &'a Shown<'a>,
    shared: bool,
    remaining: usize,
}

impl Modules<'_> {
    fn load<const N: usize>(
        &mut self,
        files: &mut Vec<File>,
        choices: [PathBuf; N],
    ) -> Option<usize> {
        let mut paths = choices.into_iter().filter(|p| self.paths.contains(p));
        let path = paths.next()?;
        let relative = path.strip_prefix(self.root).ok()?;
        if paths.next().is_some() || (self.shared && !self.shown.contains(relative)) {
            return None;
        }
        let i = if let Some(i) = files.iter().position(|v| Path::new(&v.name) == relative) {
            i
        } else {
            self.remaining = self.remaining.checked_sub(1)?;
            files.push(source::module(self.root, &path)?);
            files.len() - 1
        };
        (!files[i].rust.gated).then_some(i)
    }

    fn imported(&mut self, files: &mut Vec<File>, i: usize, pending: &mut Names) -> Option<usize> {
        let caller = Path::new(&files[i].name);
        let mut dir = self.root.join(caller.parent()?);
        let mut parent = i;
        let mut before = usize::MAX;
        if files[i].rust.imports.is_empty() {
            let mut child = caller.file_stem()?.to_str()?.to_owned();
            match child.as_str() {
                "main" | "lib" => return None,
                "mod" => {
                    child = dir.file_name()?.to_str()?.to_owned();
                    if dir == self.root || !dir.pop() {
                        return None;
                    }
                }
                _ => {}
            }
            parent = self.load(files, ["mod.rs", "lib.rs", "main.rs"].map(|s| dir.join(s)))?;
            // A parent definition can shadow the import. Do not guess
            // which binding wins, even for a conditional definition.
            pending.retain(|id| !files[parent].rust.definitions.contains_key(id));
            if pending.is_empty() {
                return None;
            }
            before = files[parent].rust.children.get(&child).copied().flatten()?;
        } else if !matches!(
            caller.file_name()?.to_str()?,
            "lib.rs" | "main.rs" | "mod.rs"
        ) {
            dir.push(caller.file_stem()?);
        }
        let [(line, name)] = files[parent].rust.imports.as_slice() else {
            return None;
        };
        if *line >= before {
            return None;
        }
        self.load(
            files,
            [
                dir.join(format!("{name}.rs")),
                dir.join(name).join("mod.rs"),
            ],
        )
    }
}

// Only the explicit follow-up can use imported modules. A default
// opening reuses the existing file and follows strictly local evidence.
pub(super) fn local(
    f: &File,
    keys: &Names,
    shown: &Shown,
    opening: bool,
) -> (Vec<Range<usize>>, Names) {
    let facts = &f.rust;
    if facts.gated
        || (facts.calls.is_empty() && facts.reads.is_empty())
        || !shown.contains(Path::new(&f.name))
    {
        return (Vec::new(), Names::new());
    }
    // On page one, expand calls in short wrappers where the macro
    // carries the implementation. Keep individual steps of long routines
    // available through the explicit linked read.
    let mut wrapper = vec![false; f.lines.len()];
    let mut anchor = vec![false; f.lines.len()];
    for d in &f.declarations {
        if !d.owner && keys.contains(&d.name) && shown.covers(f, d.start) {
            anchor[d.start..d.end].fill(true);
            if d.end - d.start <= 6 {
                wrapper[d.start..d.end].fill(true);
            }
        }
    }
    // A small helper displayed alongside its caller may itself index
    // a lookup table. Do not promote other users of the same table.
    let helpers: Names = f
        .calls
        .iter()
        .filter(|(n, _)| anchor[**n] && f.visible[**n] && shown.covers(f, **n))
        .flat_map(|(_, names)| names.keys().cloned())
        .collect();
    for d in &f.declarations {
        if !d.owner
            && d.end - d.start <= 32
            && helpers.contains(&d.name)
            && shown.covers(f, d.start)
        {
            anchor[d.start..d.end].fill(true);
        }
    }
    let visible = |n: usize| anchor[n] && f.visible[n] && shown.covers(f, n);
    let tables: BTreeMap<_, _> = facts
        .reads
        .iter()
        .filter(|(n, _)| visible(*n))
        .filter_map(|(_, id)| Some((id, facts.tables.get(id)?.clone()?)))
        .collect();
    let mut dependency = vec![false; f.lines.len()];
    for r in tables.values() {
        dependency[r.clone()].fill(true);
    }
    let calls: Vec<_> = facts
        .calls
        .iter()
        .filter(|(n, _)| (visible(*n) && (!opening || wrapper[*n])) || dependency[*n])
        .cloned()
        .collect();
    let mut ranges: Vec<_> = tables.into_values().collect();
    let mut pending = Names::new();
    for (n, id) in calls {
        if let Some(local) = facts.definitions.get(&id) {
            if let Some(r) = local.as_ref().filter(|r| r.end <= n) {
                ranges.push(r.clone());
            }
        } else if facts.imports.is_empty()
            || matches!(facts.imports.as_slice(), [(line,_)] if *line<n)
        {
            pending.insert(id);
        }
    }

    (ranges, pending)
}

pub(super) fn prioritize(
    root: &Path,
    paths: &[PathBuf],
    files: &mut Vec<File>,
    keys: &Names,
    shown: &Shown,
    shared: bool,
    chunks: &mut Vec<Chunk>,
) {
    let mut selected = BTreeSet::new();
    let mut extra = Vec::new();
    let mut modules = Modules {
        root,
        paths,
        shown,
        shared,
        remaining: 2,
    };
    let initial = files.len();
    for i in 0..initial {
        let f = &files[i];
        let (ranges, mut pending) = local(f, keys, shown, false);
        let mut add = |j: usize, file: &File, range: Range<usize>| {
            let lines: Vec<_> = range
                .filter(|&n| {
                    file.visible[n] && !shown.covers(file, n) && !selected.contains(&(j, n))
                })
                .collect();
            // Reserve at least half the row allowance for the normal
            // graph. Never split a definition to meet this soft quota.
            if !lines.is_empty() && lines.len() + selected.len() <= super::visible::MAX_ROWS / 2 {
                selected.extend(lines.iter().map(|&n| (j, n)));
                extra.push(Chunk {
                    anchored: false,
                    primary: false,
                    ambiguous: false,
                    file: j,
                    lines,
                    score: 0.,
                });
            }
        };
        for range in ranges {
            add(i, f, range);
        }
        if pending.is_empty() {
            continue;
        }
        let Some(j) = modules.imported(files, i, &mut pending) else {
            continue;
        };
        for id in pending {
            if let Some(Some(range)) = files[j].rust.definitions.get(&id) {
                add(j, &files[j], range.clone());
            }
        }
    }
    if extra.is_empty() {
        return;
    }
    for chunk in chunks.iter_mut() {
        chunk
            .lines
            .retain(|&n| !selected.contains(&(chunk.file, n)));
    }
    chunks.retain(|c| !c.lines.is_empty());
    let at = chunks
        .iter()
        .rposition(|c| c.primary && c.lines.iter().any(|&n| !shown.covers(&files[c.file], n)))
        .map_or(0, |i| i + 1);
    chunks.splice(at..at, extra);
}
