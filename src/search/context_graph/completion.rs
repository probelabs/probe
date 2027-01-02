//! Fill small holes in files already on the explicit graph page. All rows are
//! candidates from that same parse, with no assumptions about runtime dispatch.
use super::{Coordinate, File, Names};
use std::collections::BTreeSet;

// A long method can lose the connection to the other endpoint between
// two ranked chunks. Restore a bounded interior only if it refers to two
// members also present in the other operation. No prefix or tail expansion.
pub(super) fn interior(files: &[File], selected: &[Coordinate]) -> Vec<Coordinate> {
    let seen: BTreeSet<_> = selected.iter().copied().collect();
    let mut methods = Vec::new();
    for (fi, f) in files.iter().enumerate() {
        if seen.range((fi, 0)..=(fi, usize::MAX)).next().is_none() {
            continue;
        }
        for d in &f.declarations {
            if d.implementation && seen.contains(&(fi, d.start)) {
                methods.push((fi, d));
            }
        }
    }
    if !(2..=12).contains(&methods.len()) {
        return Vec::new();
    }
    let mut extra = BTreeSet::new();
    for &(fi, d) in &methods {
        let f = &files[fi];
        let displayed: Vec<_> = seen
            .range((fi, d.start)..(fi, d.end))
            .map(|&(_, n)| n)
            .collect();
        for pair in displayed.windows(2) {
            let gap: Vec<_> = (pair[0] + 1..pair[1])
                .filter(|&n| f.visible[n])
                .take(65)
                .collect();
            if gap.is_empty() || gap.len() > 64 || gap.len() > displayed.len() {
                continue;
            }
            let fields: BTreeSet<_> = gap
                .iter()
                .flat_map(|n| f.properties.get(n).into_iter().flatten())
                .collect();
            if fields.len() < 2 {
                continue;
            }
            if methods.iter().any(|&(j, other)| {
                if fi == j && d.start < other.end && other.start < d.end {
                    return false;
                }
                let mut matches = BTreeSet::new();
                seen.range((j, other.start)..(j, other.end))
                    .flat_map(|&(_, n)| files[j].properties.get(&n).into_iter().flatten())
                    .filter(|w| fields.contains(w) && matches.insert(*w))
                    .nth(1)
                    .is_some()
            }) {
                extra.extend(gap.into_iter().map(|n| (fi, n)));
                if extra.len() > 64 {
                    return Vec::new();
                }
            }
        }
    }
    extra.into_iter().collect()
}

pub(super) fn missing(files: &[File], keys: &Names, selected: &[Coordinate]) -> Vec<Coordinate> {
    if keys.len() < 3 {
        return Vec::new();
    }
    let seen: BTreeSet<_> = selected.iter().copied().collect();
    let mut extra = BTreeSet::new();
    for (i, f) in files.iter().enumerate() {
        let shown = |n| seen.contains(&(i, n));
        if seen.range((i, 0)..=(i, usize::MAX)).next().is_none() {
            continue;
        }
        let alternatives: BTreeSet<_> = f
            .declarations
            .iter()
            .filter(|d| d.function && keys.contains(&d.name) && shown(d.start))
            .map(|d| &d.name)
            .collect();
        let mut parents = Vec::<&super::source::Declaration>::new();
        for (at, d) in f.declarations.iter().enumerate() {
            while parents.last().is_some_and(|p| p.end <= d.start) {
                parents.pop();
            }
            let parent = parents.last().copied();
            if d.owner || d.function {
                parents.push(d);
            }
            if !keys.contains(&d.name) || !f.visible[d.start] {
                continue;
            }
            let mut offer = |range: std::ops::Range<usize>| {
                extra.extend(range.filter(|&n| f.visible[n] && !shown(n)).map(|n| (i, n)));
            };
            if d.implementation && !shown(d.start) && d.end - d.start <= 24 {
                // A requested caller with a requested call inside, or a
                // second implementation under an already displayed owner.
                let calls = f.calls.range(d.start..d.end).any(|(&n, words)| {
                    f.visible[n] && words.keys().any(|w| w != &d.name && keys.contains(w))
                });
                let alternative = parent.is_some_and(|p| p.owner && shown(p.start))
                    && alternatives.contains(&d.name)
                    && f.hits
                        .range(d.start..d.end)
                        .any(|(&n, h)| f.visible[n] && h.iter().any(|w| w != &d.name));
                if calls || alternative {
                    if let Some(owner) = parent.filter(|p| p.owner) {
                        offer(owner.start..owner.start + 1);
                    }
                    offer(d.scope_start..d.end);
                }
            } else if d.alias && shown(d.start) && d.end == d.start + 1 {
                // Show the nearby calls of a local binding, never the next
                // function's homonyms. Skip single incidental uses.
                let Some(body) = parent.filter(|p| p.function) else {
                    continue;
                };
                let Some(calls) = f.bare.get(&d.name) else {
                    continue;
                };
                // A nested helper can interrupt this caller without ending it.
                // Exclude its whole range, including local shadows, and keep
                // the excerpts on each side within their own lexical block.
                let end = (d.end + 48).min(body.end);
                let mut start = d.end;
                let mut windows = Vec::new();
                for next in f.declarations[at + 1..]
                    .iter()
                    .take_while(|n| n.start < end)
                    .map(Some)
                    .chain(std::iter::once(None))
                {
                    if next.is_some_and(|n| {
                        n.start < start || !(n.function || n.owner || n.name == d.name)
                    }) {
                        continue;
                    }
                    let stop = next.map_or(end, |n| n.start);
                    if start < stop {
                        for site in calls.range(start..stop).copied().filter(|&n| f.visible[n]) {
                            windows.push((
                                site,
                                site.saturating_sub(3).max(start)..(site + 3).min(stop),
                            ));
                        }
                    }
                    let Some(n) = next else {
                        break;
                    };
                    if n.name == d.name {
                        break;
                    }
                    start = n.end;
                }
                if windows.len() >= 2 {
                    for (site, rows) in windows {
                        if !shown(site) {
                            offer(rows);
                        }
                    }
                }
            }
            if extra.len() > 32 {
                return Vec::new();
            }
        }
    }
    extra.into_iter().collect()
}

// Only accept a method directly inside a named type or implementation.
// In particular, a nested helper inside a class field is not a method.
pub(super) fn owner_header(method: tree_sitter::Node, lines: &[String]) -> Option<usize> {
    let mut body = method.parent()?;
    if body.kind() == "decorated_definition" {
        body = body.parent()?;
    }
    let owner = body.parent()?;
    if !matches!(
        owner.kind(),
        "class_definition"
            | "class_declaration"
            | "class"
            | "impl_item"
            | "trait_item"
            | "struct_specifier"
            | "class_specifier"
            | "interface_declaration"
    ) || owner.child_by_field_name("body") != Some(body)
        || owner.has_error()
    {
        return None;
    }
    let name = owner
        .child_by_field_name("name")
        .or_else(|| owner.child_by_field_name("type"))?;
    let row = owner.start_position().row;
    let line = lines.get(row)?;
    let prefix = line.get(..owner.start_position().column)?.trim();
    if row >= method.start_position().row
        || name.end_position().row != row
        || line.len() > 200
        || !matches!(prefix, "" | "export" | "export default")
    {
        return None;
    }
    // A mixed line can contain another member or a different declaration.
    let clean = if owner.kind() == "class_definition" {
        line.trim_end().ends_with(':') && body.start_position().row > row
    } else {
        body.start_position().row == row
            && line.get(body.start_position().column..)?.trim_end() == "{"
    };
    clean.then_some(row)
}

pub(super) fn owners(files: &[File], selected: &[Coordinate]) -> Vec<Coordinate> {
    let chosen: BTreeSet<_> = selected.iter().copied().collect();
    let mut extra = BTreeSet::new();
    for (fi, file) in files.iter().enumerate() {
        if chosen.range((fi, 0)..=(fi, usize::MAX)).next().is_none() {
            continue;
        }
        for d in &file.declarations {
            let Some(row) = d.owner_header else { continue };
            if d.implementation
                && chosen.contains(&(fi, d.start))
                && file.hits.get(&d.start).is_some_and(|h| h.contains(&d.name))
                && !chosen.contains(&(fi, row))
                && file.visible[row]
            {
                extra.insert((fi, row));
                if extra.len() > 12 {
                    return Vec::new();
                }
            }
        }
    }
    extra.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::super::{source, visible::Shown};
    use super::*;
    use std::path::Path;

    fn file(name: &str, text: &str, keys: &Names) -> File {
        let prior = Shown::parse(Path::new("."), &[]).unwrap();
        source::analyze(Path::new(name), name.into(), text, keys, Some(&prior)).unwrap()
    }

    fn extra(name: &str, text: &str, query: &str, rows: &[usize]) -> Vec<Coordinate> {
        let keys: Names = query.split_whitespace().map(String::from).collect();
        let f = file(name, text, &keys);
        let selected = rows.iter().map(|&n| (0, n)).collect::<Vec<_>>();
        missing(&[f], &keys, &selected)
    }

    #[test]
    fn add_each_selected_impl_once_even_when_methods_share_a_name() {
        let code = "impl Disk {
    fn read(&self) {}
    fn write(&self) {}
}
impl Read for Buffer {
    fn read(&self) {}
}
fn read() {}";
        let keys = Names::from(["read".into(), "write".into()]);
        let files = [file("file.rs", code, &keys)];
        assert_eq!(owners(&files, &[(0, 5)]), vec![(0, 4)]);
        assert_eq!(
            owners(&files, &[(0, 5), (0, 1), (0, 2), (0, 1)]),
            vec![(0, 0), (0, 4)]
        );
        assert!(owners(&files, &[(0, 4), (0, 5)]).is_empty());
        assert!(owners(&files, &[(0, 7)]).is_empty());
        assert!(owners(&files, &[]).is_empty());
    }

    #[test]
    fn add_the_class_only_for_a_selected_direct_method() {
        let py = "class Stub:
    def read(self): pass
class Buffer:
    @staticmethod
    def read():
        return 1";
        let ts = "export class Disk {
    read() { return 1; }
    load = () => {
        function read() { return 2; }
        return read();
    };
}";
        let keys = Names::from(["read".into()]);
        let files = [file("file.py", py, &keys), file("file.ts", ts, &keys)];
        assert_eq!(owners(&files, &[(0, 4), (1, 1)]), vec![(0, 2), (1, 0)]);
        assert!(owners(&files, &[(0, 1), (0, 3), (0, 5), (1, 3)]).is_empty());
    }

    #[test]
    fn skip_mixed_and_multiline_owner_headers() {
        let keys = Names::from(["read".into()]);
        for header in [
            "impl Disk {} impl Buffer {",
            "impl Buffer { fn write(&self) {}",
            "impl Read for\n    Buffer {",
            "impl Buffer\n{",
        ] {
            let code = format!("{header}\n    fn read(&self) {{}}\n}}");
            let files = [file("file.rs", &code, &keys)];
            let selected = [(0, header.lines().count())];
            assert!(owners(&files, &selected).is_empty(), "{header}");
        }
    }

    #[test]
    fn restore_the_owner_with_a_requested_caller() {
        let code="class Renderer {\n  draw(x) {\n    return this.convert(x);\n  }\n  convert(x) { return x; }\n}";
        let query = "Renderer draw convert";
        assert_eq!(
            extra("file.js", code, query, &[4]),
            vec![(0, 0), (0, 1), (0, 2), (0, 3)]
        );
        assert!(extra("file.js", code, query, &[]).is_empty());
        assert!(extra(
            "file.js",
            &code.replace(
                "    return",
                &format!("{}    return", "    step();\n".repeat(30))
            ),
            query,
            &[34]
        )
        .is_empty());
    }

    #[test]
    fn local_alias_stops_at_function_boundary() {
        let source="def run(x):\n    process = _convert\n    if x:\n        return process(x)\n    return process(0)\ndef elsewhere(process):\n    return process(3)\n";
        let query = "render process convert";
        for other in [
            "    other.process(0)\n    other.process(1)",
            "    def nested(process):\n        process()\n        process()",
            "    process = reset()\n    process()\n    process()",
        ] {
            let example = format!("def run(x):\n    process = _convert\n{other}\n");
            assert!(
                extra("file.py", &example, query, &[1]).is_empty(),
                "{example}"
            );
        }
        assert_eq!(
            extra("file.py", source, query, &[1]),
            vec![(0, 2), (0, 3), (0, 4)]
        );
        assert!(extra("file.py", &source.replace("process(0)", "0"), query, &[1]).is_empty());
    }

    #[test]
    fn resume_after_nested_helper_but_exclude_its_calls() {
        let code="def run(x):\n    process = _convert\n    y = process(x)\n    def nested(process):\n        return process(y)\n    return process(y)\n";
        assert_eq!(
            extra("file.py", code, "render process convert", &[1]),
            vec![(0, 2), (0, 5)]
        );
        assert!(extra(
            "file.py",
            &code.replace("    return process(y)\n", "    return y\n"),
            "render process convert",
            &[1]
        )
        .is_empty());
    }

    #[test]
    fn show_an_alternative_under_its_selected_owner() {
        let code="impl ForA {\n fn read(x: Data) {}\n}\nimpl ForB {\n fn read(x: Data) {\n    handle(x);\n }\n}";
        let query = "read Data handle";
        assert_eq!(
            extra("file.rs", code, query, &[1, 3]),
            vec![(0, 4), (0, 5), (0, 6)]
        );
        assert!(extra("file.rs", code, "read Data format", &[1]).is_empty());
        assert_eq!(
            extra("file.rs", code, "read Data format", &[1, 3]),
            vec![(0, 4), (0, 5), (0, 6)]
        );
    }
    #[test]
    fn only_bridge_a_single_gap_with_two_visible_shared_properties() {
        let keys = Names::from(["put".into(), "apply".into()]);
        let test = |gap: &str, peer: &str| {
            let js=format!("class Options {{\n put(x) {{\n  return {{ {peer} }};\n }}\n apply(obj) {{\n  {gap}\n  return obj;\n }}\n}}");
            let files = [file("options.js", &js, &keys)];
            interior(&files, &[(0, 1), (0, 2), (0, 4), (0, 6)])
        };
        let peer = "enabled: true, timeout: 200";
        assert_eq!(
            test("if (obj.enabled) wait(obj.timeout);", peer),
            vec![(0, 5)]
        );
        assert!(test("send('obj.enabled.timeout');", peer).is_empty());
        assert!(test("wait(obj.timeout); // obj.enabled", peer).is_empty());
        assert!(test(
            "if (obj.enabled) wait(obj.timeout);",
            "text: 'enabled timeout'"
        )
        .is_empty());
        let js = "class Options {
 put() { return {enabled: true, timeout: 1}; }
 apply(obj) {
  trace(obj.enabled);
  reset();
  wait(obj.timeout);
  return obj;
 }
}";
        let files = [file("options.js", js, &keys)];
        assert!(interior(&files, &[(0, 1), (0, 2), (0, 4), (0, 6)]).is_empty());
    }
}
