//! A workspace query can spend the allowance on one implementation of a
//! common name and leave a different operation in an already chosen file
//! unseen. Reconsider that file first, then a short anonymous export
//! behind a verified call on the original page.
use super::{
    completion, rank, render, source, tokenizer, trim_detached, Coordinate, File, Fit, Names,
};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

mod helper;
pub(super) use helper::Helpers;

pub(super) fn page(
    query: &str,
    files: &mut Vec<File>,
    keys: &Names,
    selected: &mut Vec<Coordinate>,
    base: &str,
    cap: usize,
    inventory: (&Path, &[PathBuf]),
) -> Option<String> {
    // Leave small pages alone. Only reconsider the ranked files when a
    // full default graph page could still fit after the current answer.
    const SPARE: usize = 2000;
    if cap <= SPARE || tokenizer().ok()?.count(base) + SPARE > cap {
        return None;
    }
    let mut order = Vec::new();
    let mut shown = vec![BTreeSet::new(); files.len()];
    for &(fi, n) in selected.iter() {
        if shown[fi].is_empty() {
            order.push(fi);
        }
        shown[fi].insert(n);
    }
    // With one file all identifiers have the same document frequency.
    let idf: source::Scores = keys.iter().cloned().map(|k| (k, 1.)).collect();
    let mut best = None;
    for &fi in &order {
        let f = &files[fi];
        let seen = &shown[fi];
        let represented: BTreeSet<_> = seen
            .iter()
            .flat_map(|n| f.hits.get(n).into_iter().flatten())
            .collect();
        let new_name = |n: usize| {
            f.hits
                .get(&n)
                .is_some_and(|names| names.iter().any(|name| !represented.contains(name)))
        };
        if !f.hits.keys().any(|&n| f.visible[n] && new_name(n)) {
            continue;
        }
        let local = std::slice::from_ref(f);
        let mut rows = rank::order(
            local,
            keys,
            &idf,
            &Default::default(),
            rank::Mode::Supplement {
                known: &represented,
                previous: seen,
            },
        )
        .selected;
        trim_detached(&mut rows, local);
        rows.extend(completion::missing(local, keys, &rows));
        // Demand a connection between two different requested names. A
        // single incidental occurrence in an import or owner is insufficient.
        if !rows.iter().any(|&(_, n)| new_name(n)) {
            continue;
        }
        if represented.is_empty() {
            let mut names = rows
                .iter()
                .flat_map(|&(_, n)| f.hits.get(&n).into_iter().flatten());
            let first = names.next()?;
            if !names.any(|other| other != first) {
                continue;
            }
        }
        rows.extend(completion::owners(local, &rows));
        let before = selected.len();
        selected.extend(
            rows.into_iter()
                .filter(|&(_, n)| !seen.contains(&n))
                .map(|(_, n)| (fi, n)),
        );
        // The original file order is retained by grouped rendering. Admit
        // the whole local contribution or keep the preceding layout intact.
        if let Ok(page) = render(
            query,
            files,
            selected,
            &[],
            cap,
            Fit::Grouped(""),
            super::GRAPH_HEADING,
        ) {
            best = Some(page);
        } else {
            selected.truncate(before);
        }
    }
    // Never follow calls in newly added context. Try selected files, then
    // existing snapshots, and finally at most two additional reads.
    let (root, paths) = inventory;
    let mut attempts = 0;
    for target in helper::requests(root, paths, files, &shown, &order) {
        let i = if let Some(i) = target.snapshot {
            i
        } else {
            if attempts == 2 {
                break;
            }
            attempts += 1;
            let Some(file) = source::short_module(root, paths, target.index, keys) else {
                continue;
            };
            files.push(file);
            shown.push(BTreeSet::new());
            files.len() - 1
        };
        let Some(mut rows) = helper::rows(&target, files, &shown, i) else {
            continue;
        };
        rows.retain(|r| !selected.contains(r));
        let before = selected.len();
        selected.extend(rows);
        if let Ok(page) = render(
            query,
            files,
            selected,
            &[],
            cap,
            Fit::Grouped(""),
            super::GRAPH_HEADING,
        ) {
            return Some(page);
        }
        selected.truncate(before);
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUERY: &str = "make route";

    fn expand(sources: &[&str], selected: &mut Vec<Coordinate>, cap: usize) -> Option<String> {
        let keys = QUERY.split_whitespace().map(str::to_owned).collect();
        let shown = Default::default();
        let mut files: Vec<_> = sources
            .iter()
            .enumerate()
            .map(|(i, text)| {
                let name = format!("file{i}.py");
                source::analyze(Path::new(&name), name.clone(), text, &keys, Some(&shown)).unwrap()
            })
            .collect();
        let base = render(
            QUERY,
            &files,
            selected,
            &[],
            cap,
            Fit::Full,
            super::super::GRAPH_HEADING,
        )
        .unwrap();
        page(
            QUERY,
            &mut files,
            &keys,
            selected,
            &base,
            cap,
            (Path::new("."), &[]),
        )
    }

    #[test]
    fn preserves_ranked_files_and_adds_local_connections_once() {
        let files = [
            "def make():\n    return route()\n",
            "def route():\n    # hidden\n    return make()\n",
            "def route():\n    return make(42)\n",
        ];
        let mut rows = vec![(1, 0), (0, 0)];
        let text = expand(&files, &mut rows, 5000).unwrap();
        assert_eq!(rows, [(1, 0), (0, 0), (1, 2), (0, 1)]);
        assert!(text.find("file1.py").unwrap() < text.find("file0.py").unwrap());
        assert_eq!(text.matches("def route()").count(), 1);
        assert!(!text.contains("file2.py") && !text.contains("hidden"));
    }

    #[test]
    fn local_filter_preserves_guard_of_a_displayed_assignment() {
        let mut selected = vec![(0, 2)];
        let file = "def reset(o):\n    if hasattr(o, 'make'):\n        o.make = None\ndef route():\n    return 7\n";
        let page = expand(&[file], &mut selected, 5000).unwrap();
        assert!(
            page.contains("def reset") && page.contains("if hasattr"),
            "{page}"
        );
        assert_eq!(page.matches("o.make = None").count(), 1);
        assert!(page.contains("def route"));
    }

    #[test]
    fn local_filter_keeps_callers_and_callbacks_but_drops_incidental_methods() {
        let file = "from api import make\ndef start():\n    return middle(make())\ndef middle(x):\n    return route(x)\ndef route(x):\n    return x\ndef bind():\n    return register(make(), route)\ndef unrelated():\n    return make('other')\n";
        let mut selected = vec![(0, 0)];
        let page = expand(&[file], &mut selected, 5000).unwrap();
        assert!(
            page.contains("middle(make())") && page.contains("route(x)"),
            "{page}"
        );
        assert!(page.contains("register(make(), route)"), "{page}");
        assert!(
            !page.contains("unrelated") && !page.contains("other"),
            "{page}"
        );
    }

    #[test]
    fn skips_repeated_names_hidden_matches_and_small_budgets() {
        let mut rows = vec![(0, 0)];
        let same = ["def route():\n    # make\n    return route()\n"];
        assert!(expand(&same, &mut rows, 5000).is_none());
        let one = ["def helper():\n    return make()\n"];
        assert!(expand(&one, &mut rows, 5000).is_none());
        let new = ["def route():\n    return make()\n"];
        assert!(expand(&new, &mut rows, 2000).is_none());
        assert_eq!(rows, [(0, 0)]);
    }

    #[test]
    fn oversized_file_does_not_block_a_smaller_connection() {
        let large = format!("def make():\n    return route('{}')\n", "x7".repeat(2300));
        let mut rows = vec![(0, 0), (1, 0)];
        let text = expand(
            &[&large, "def route():\n    return make()\n"],
            &mut rows,
            3000,
        )
        .unwrap();
        assert_eq!(rows, [(0, 0), (1, 0), (1, 1)]);
        assert!(!text.contains("x7") && !text.contains("(token limit)"));
        assert!(tokenizer().unwrap().encode_ordinary(&text).len() <= 3000);
    }
}
