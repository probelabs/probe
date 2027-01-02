//! Parse delivered text, never the larger spans remembered for pagination.
//! No path supplied in stdin is opened. File discovery is independent.
pub(super) const MAX_ROWS: usize = 96;
use super::{rank::Chunk, File};
use anyhow::{ensure, Result};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write,
    path::{Component, Path, PathBuf},
};

#[derive(Default)]
pub(super) struct Shown<'a>(HashMap<PathBuf, HashSet<(usize, &'a str, bool)>>);

fn relative<'a>(root: &Path, file: &'a str) -> Option<&'a Path> {
    let path = Path::new(file);
    let path = if path.is_absolute() {
        path.strip_prefix(root).ok()?
    } else {
        path
    };
    (file.len() <= 4096
        && !file.chars().any(char::is_control)
        && path
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir)))
    .then_some(path.strip_prefix(".").unwrap_or(path))
}

const SUPPLEMENT: &str = "Additional graph matches (possible links, paths relative to search root)";
const SDK_HEADING: &str = r#"Possible links, relative paths. Read with extract({"targets":["file:start-end"],"bounded_lines":true})."#;

#[derive(Clone, Copy)]
enum Gutter {
    Graph,
    Supplement,
    Outline,
}

fn gutter(lines: &[&str]) -> Gutter {
    // Ordinary queries can span lines. Check the first file as well as the
    // heading before interpreting the spaces following a number as source.
    match lines {
        [pattern, heading, file, ..]
            if pattern.starts_with("Pattern: ")
                && matches!(
                    *heading,
                    super::GRAPH_HEADING
                        | super::V1_HEADING
                        | super::SINGLE_HEADING
                        | super::V1_SINGLE_HEADING
                        | SDK_HEADING
                        | "Possible links, relative paths."
                )
                && file.starts_with("File: ") =>
        {
            Gutter::Graph
        }
        [SUPPLEMENT, "---", file, ..] if file.starts_with("File: ") => Gutter::Supplement,
        _ => Gutter::Outline,
    }
}

fn numbered(line: &str, format: Gutter) -> Option<(usize, &str, bool)> {
    let (num, raw) = line.trim_start_matches(' ').split_once(' ')?;
    if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = num.parse::<usize>().ok()?.checked_sub(1)?;
    // Standalone graph numbers are unpadded. Supplements right-align to
    // four columns. Neither removes any indentation from the source.
    let width = line.len() - raw.len() - 1;
    match format {
        Gutter::Graph => return (width == num.len()).then_some((n, raw, false)),
        Gutter::Supplement => return (width == num.len().max(4)).then_some((n, raw, false)),
        Gutter::Outline => {}
    }
    // Prepared AST results right-align numbers, ordinary outlines left-align
    // them. Adjacent AST nodes can each lose all leading indentation even when
    // their numbered rows are consecutive.
    let code = if !line.starts_with(' ') && num.len() < 4 {
        raw.strip_prefix(&"   "[..4 - num.len()]).unwrap_or(raw)
    } else {
        raw
    };
    let boundary = !code.starts_with(char::is_whitespace);
    Some((n, code, boundary))
}

// Read a whole extract by its declared line count, so code (including
// embedded Markdown fences) cannot be interpreted as another header.
fn extract(lines: &[&str]) -> Option<(usize, usize, usize, bool)> {
    let span = lines
        .first()?
        .trim_start_matches("### ")
        .strip_prefix("Lines: ")?;
    let (lo, hi) = span.split_once('-')?;
    let start = lo.parse::<usize>().ok()?.checked_sub(1)?;
    let count = hi.parse::<usize>().ok()?.checked_sub(start)?;
    if count == 0 || count > lines.len() {
        return None;
    }
    let mut at = 1 + usize::from(lines.get(1) == Some(&"EOF"));
    let kind = lines
        .get(at)?
        .trim_start_matches("### ")
        .strip_prefix("Type: ")?;
    at += 1;
    if lines
        .get(at)?
        .trim_start_matches("### ")
        .starts_with("Symbol: ")
    {
        at += 1
    }
    lines.get(at)?.strip_prefix("```")?;
    at += 1;
    let end = at + count;
    let fence = end + usize::from(lines.get(end) == Some(&""));
    (lines.get(fence) == Some(&"```")).then_some((start, at, count, kind != "range"))
}

impl<'a> Shown<'a> {
    pub fn parse(root: &Path, replies: &'a [String]) -> Result<Self> {
        ensure!(
            replies.len() <= 8 && replies.iter().map(String::len).sum::<usize>() <= 2 * 1024 * 1024,
            "Prior replies too large"
        );
        let mut seen = Self::default();
        for text in replies {
            let lines: Vec<_> = text.lines().collect();
            let format = gutter(&lines);
            let mut file = None;
            let mut i = 0;
            while i < lines.len() {
                let line = lines[i];
                i += 1;
                if let Some(name) = line.trim_start_matches("## ").strip_prefix("File: ") {
                    file = relative(root, name);
                    if let Some((start, offset, count, ast)) = extract(&lines[i..]) {
                        if let Some(path) = file {
                            let rows = seen.0.entry(path.to_owned()).or_default();
                            // From an AST extract, only the first row can lose
                            // its leading indentation at the node boundary.
                            for (j, &code) in
                                lines[i + offset..i + offset + count].iter().enumerate()
                            {
                                if ast && j == 0 && !code.starts_with(char::is_whitespace) {
                                    rows.insert((start, code, true));
                                } else {
                                    rows.insert((start + j, code, false));
                                }
                            }
                        }
                        file = None;
                        i += offset + count;
                    } else if lines.get(i).is_some_and(|s| {
                        s.starts_with("Lines: ")
                            || s.starts_with("### Lines: ")
                            || s.starts_with("```")
                    }) {
                        return Ok(Self::default());
                    }
                } else if let (Some(path), Some(row)) = (file, numbered(line, format)) {
                    seen.0.entry(path.to_owned()).or_default().insert(row);
                }
            }
        }
        Ok(seen)
    }

    pub(super) fn snapshot(file: &'a File, shown: impl Iterator<Item = usize>) -> Self {
        let rows = shown
            .filter_map(|n| Some((n, file.lines.get(n)?.as_str(), false)))
            .collect();
        Self(HashMap::from([(PathBuf::from(&file.name), rows)]))
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.0.contains_key(path)
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn covers(&self, f: &File, n: usize) -> bool {
        self.matches(&f.name, n, &f.lines[n])
    }

    pub(super) fn matches(&self, path: &str, n: usize, line: &str) -> bool {
        self.0.get(Path::new(path)).is_some_and(|rows| {
            rows.contains(&(n, line, false)) || rows.contains(&(n, line.trim_start(), true))
        })
    }

    pub fn supplement(&self, files: &[File], chunks: Vec<Chunk>, cap: usize) -> Result<String> {
        // An edited line at the same coordinate is new evidence. A
        // shortened outline row also does not cover its unabridged form.
        let mut text = format!("{SUPPLEMENT}\n");
        let mut ends = Vec::new();
        let mut prev = None;
        // The graph partitions each file into distinct ranked runs.
        // Bound the work independently of the requested token ceiling.

        // A detached closing delimiter cannot identify the operation it
        // closes. Keep it if another undisplayed row immediately precedes
        // it in the graph, regardless of the order the two runs are ranked.
        let mut adjacent = HashMap::new();
        let mut limited = false;
        'chunks: for chunk in &chunks {
            let i = chunk.file;
            let f = &files[i];
            if chunk.lines.iter().all(|&n| {
                self.covers(f, n)
                    || (f.lines[n]
                        .trim()
                        .chars()
                        .all(|ch| matches!(ch, '}' | ')' | ',' | ';' | ']'))
                        && !n.checked_sub(1).is_some_and(|before| {
                            !self.covers(f, before)
                                && adjacent
                                    .entry(i)
                                    .or_insert_with(|| {
                                        chunks
                                            .iter()
                                            .filter(|c| c.file == i)
                                            .flat_map(|c| c.lines.iter().copied())
                                            .collect::<HashSet<_>>()
                                    })
                                    .contains(&before)
                        }))
            }) {
                continue;
            }
            for &n in &chunk.lines {
                if self.covers(f, n) {
                    continue;
                }
                if ends.len() >= MAX_ROWS || text.len() + f.lines[n].len() > 128 * 1024 {
                    limited = true;
                    break 'chunks;
                }
                match prev {
                    Some((file, next)) if file == i => {
                        if n < next || f.lines[next..n].iter().any(|line| !line.trim().is_empty()) {
                            text.push_str("...\n");
                        }
                    }
                    _ => writeln!(text, "---\nFile: {}", f.name)?,
                }
                writeln!(text, "{:4} {}", n + 1, f.lines[n])?;
                ends.push(text.len());
                prev = Some((i, n + 1));
            }
        }
        if ends.is_empty() {
            return Ok(String::new());
        }
        if limited {
            text.push_str("... (related context limit)\n");
        }
        // Each cl100k ordinary token represents at least one input byte.
        // Small replies can therefore skip token counting entirely.
        if text.len() <= cap {
            return Ok(text);
        }
        let bpe = super::tokenizer()?;
        if bpe.count(&text) <= cap {
            return Ok(text);
        }
        let suffix = "... (token limit)\n";
        let mut low = 0;
        let mut high = ends.len();
        while high > low + 1 {
            let mid = (low + high) / 2;
            let s = format!("{}{suffix}", &text[..ends[mid - 1]]);
            if bpe.count(&s) <= cap {
                low = mid
            } else {
                high = mid
            }
        }
        if low == 0 {
            return Ok(String::new());
        }
        text.truncate(ends[low - 1]);
        text.push_str(suffix);
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::super::source::{analyze, Names};
    use super::*;

    use std::fs;

    #[test]
    fn graph_headings_keep_the_same_numbering_for_replayed_pages() {
        use super::super::{GRAPH_HEADING, SINGLE_HEADING, V1_HEADING, V1_SINGLE_HEADING};
        for heading in [GRAPH_HEADING, SINGLE_HEADING, V1_HEADING, V1_SINGLE_HEADING] {
            let format = gutter(&["Pattern: foo bar", heading, "File: example.py"]);
            assert_eq!(
                numbered("2     return bar", format),
                Some((1, "    return bar", false))
            );
        }
    }

    #[test]
    fn standalone_round_trip_preserves_indent_and_column_zero() {
        let dir = tempfile::tempdir().unwrap();
        let src = "def outer():\n    def inner():\n        return 17\n    return inner()\n";
        fs::write(dir.path().join("sample.py"), src).unwrap();
        let page = super::super::related("outer inner", dir.path(), 2000, &[], false).unwrap();
        assert!(
            page.contains("2     def inner():") && page.contains("3         return 17"),
            "{page}"
        );
        let replies = [page];
        let seen = Shown::parse(dir.path(), &replies).unwrap();
        for (i, line) in src.lines().enumerate() {
            assert!(seen.matches("sample.py", i, line), "{line}");
            assert!(!seen.matches("sample.py", i, &format!("    {line}")));
        }
        assert!(
            super::super::related("outer inner", dir.path(), 2000, &replies, false)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn sdk_graph_rows_and_outlines_keep_distinct_gutters_per_reply() {
        let dir = Path::new(".");
        let replies=[
            "Pattern: calc total\nPossible links, relative paths. Read with extract({\"targets\":[\"file:start-end\"],\"bounded_lines\":true}).\nFile: a.rs\n9     outer\n12     nested\n123     deepest\n1000 no_indent".to_string(),
            "Pattern: old new\nPossible links, relative paths.\nFile: b.rs\n4     update\n7   partial\n+8 invalid".to_string(),
            "Pattern: more\nPath: .\n---\nFile: c.rs\n1        right\n2    trimmed".to_string(),
            "Additional graph matches (possible links, paths relative to search root)\n---\nFile: d.rs\n   1     nested\n   2 flush".to_string(),
            "Pattern: query\nPossible links, relative paths.\nPath: .\n---\nFile: e.rs\n1        indented".to_string(),
        ];
        let seen = Shown::parse(dir, &replies).unwrap();
        assert!(seen.matches("a.rs", 8, "    outer"));
        assert!(seen.matches("a.rs", 11, "    nested"));
        assert!(seen.matches("a.rs", 122, "    deepest"));
        assert!(seen.matches("a.rs", 999, "no_indent"));
        assert!(!seen.matches("a.rs", 999, "    no_indent"));
        assert!(seen.matches("b.rs", 3, "    update"));
        assert!(!seen.matches("b.rs", 3, " update"));
        assert!(seen.matches("b.rs", 6, "  partial"));
        assert!(!seen.matches("b.rs", 7, "invalid"));
        assert!(seen.matches("c.rs", 0, "    right"));
        assert!(seen.matches("c.rs", 1, "        trimmed"));
        assert!(seen.matches("d.rs", 0, "    nested"));
        assert!(seen.matches("d.rs", 1, "flush"));
        assert!(!seen.matches("d.rs", 1, "    flush"));
        assert!(seen.matches("e.rs", 0, "    indented"));
    }

    #[test]
    fn drop_only_detached_closing_delimiters_in_any_rank_order() {
        let src = "function drive() {\n    step();\n}\n// implementation note\nfinish();";
        let file = analyze(
            Path::new("task.js"),
            "task.js".into(),
            src,
            &Names::from(["drive".into()]),
            None,
        )
        .unwrap();
        let render = |seen: &[usize], runs: Vec<Vec<usize>>| {
            let shown = Shown::snapshot(&file, seen.iter().copied());
            let chunks = runs
                .into_iter()
                .map(|lines| Chunk {
                    file: 0,
                    primary: false,
                    anchored: true,
                    ambiguous: false,
                    score: 1.,
                    lines,
                })
                .collect();
            shown
                .supplement(std::slice::from_ref(&file), chunks, 2000)
                .unwrap()
        };
        assert!(render(&[0, 1], vec![vec![1, 2]]).is_empty());
        for runs in [
            vec![vec![1], vec![2]],
            vec![vec![2], vec![1]],
            vec![vec![1, 2]],
        ] {
            let text = render(&[0], runs);
            assert!(text.contains("step();") && text.contains("   3 }"));
        }
        let text = render(&[0], vec![vec![2], vec![3, 4]]);
        assert!(!text.contains("   3 }"));
        assert!(text.contains("implementation note") && text.contains("finish();"));
    }
}
