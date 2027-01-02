//! Optional resolution of a visible member call against the already filtered
//! definition pool. The daemon cannot supply source or expand the search scope.
use super::*;
use crate::lsp_integration::{LspClient, LspConfig};
use lsp_daemon::protocol::Location;
use std::io::Read;
use std::time::Duration;

const DEADLINE: Duration = Duration::from_millis(350);

// Only read paths supplied by the ranked pool, including when rechecking
// after the IPC round trip. An intervening symlink must not redirect a read.
fn source(path: &Path) -> Option<String> {
    const LIMIT: u64 = 2 * 1024 * 1024;
    if path
        .ancestors()
        .any(crate::path_safety::is_symlink_or_junction)
    {
        return None;
    }
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > LIMIT {
        return None;
    }
    let mut src = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(meta.len() + 1)
        .read_to_string(&mut src)
        .ok()?;
    (src.len() as u64 == meta.len()).then_some(src)
}

/// Select a visible receiver call whose name matches a ranked candidate.
/// Tree-sitter columns are bytes; LSP's default encoding counts UTF-16 units.
fn selector<'a>(
    best: &Candidate,
    src: &str,
    visible: Option<&[usize]>,
    targets: &[&'a Candidate],
) -> Option<(&'a str, u32, u32)> {
    let path = best.path.as_path();
    let tree = get_or_parse_tree_pooled(path.to_str()?, src, path.extension()?.to_str()?).ok()?;
    let focus = support::focus_node(tree.root_node(), best.lines)?;
    if focus.has_error() || support::text(wrapper(focus), src) != best.code {
        return None;
    }
    let mut stack = vec![focus.child_by_field_name("body")?];
    let mut cursor = focus.walk();
    let mut selected = None;
    while let Some(node) = stack.pop() {
        if super::super::search_output::is_function(node.kind()) {
            continue;
        }
        stack.extend(node.named_children(&mut cursor));
        let name =
            if node.kind() == "method_invocation" && node.child_by_field_name("object").is_some() {
                node.child_by_field_name("name")
            } else if let Some(callee) = node.child_by_field_name("function") {
                callee
                    .child_by_field_name("property")
                    .or_else(|| callee.child_by_field_name("field"))
                    .or_else(|| callee.child_by_field_name("attribute"))
                    .or_else(|| callee.child_by_field_name("name"))
            } else {
                None
            };
        let Some(name) = name else { continue };
        let start = name.start_position();
        if visible.is_some_and(|v| {
            (start.row + 1)
                .checked_sub(best.lines.0)
                .is_none_or(|offset| !v.contains(&offset))
        }) {
            continue;
        }
        let key = support::text(name, src);
        if let Some(i) = targets.iter().position(|t| t.name == key) {
            let col = src[name.start_byte() - start.column..name.start_byte()]
                .encode_utf16()
                .count();
            let value = (i, start.row, col);
            if selected.is_none_or(|old| value < old) {
                selected = Some(value);
            }
        }
    }
    selected.map(|(i, line, col)| (targets[i].name.as_str(), line as u32, col as u32))
}

// Search is synchronous and is also used from single-threaded Tokio callers.
// Run a single bounded request independently of the caller's executor.
fn definition(path: &Path, line: u32, col: u32) -> Option<Location> {
    let path = path.to_path_buf();
    std::thread::Builder::new()
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()?;
            runtime.block_on(async {
                tokio::time::timeout(DEADLINE, async {
                    let mut client = LspClient::new_non_blocking(LspConfig {
                        auto_start: false,
                        timeout_ms: DEADLINE.as_millis() as u64,
                        ..Default::default()
                    })
                    .await?;
                    let (locations, synced) =
                        client.call_live_definition(&path, line, col).await.ok()?;
                    if !synced {
                        return None;
                    }
                    let [target]: [Location; 1] = locations.try_into().ok()?;
                    Some(target)
                })
                .await
                .ok()
                .flatten()
            })
        })
        .ok()?
        .join()
        .ok()?
}

fn target<'a>(
    targets: &[&'a Candidate],
    name: &str,
    location: Location,
    before: &HashMap<&Path, blake3::Hash>,
) -> Option<&'a Candidate> {
    let uri = url::Url::parse(&location.uri).ok()?;
    if uri.scheme() != "file"
        || uri.host().is_some()
        || uri.query().is_some()
        || uri.fragment().is_some()
    {
        return None;
    }
    let path = uri.to_file_path().ok()?;
    let start = location.range.start;
    let end = location.range.end;
    // Some servers return a caret, others the identifier range.
    let width = end.character.checked_sub(start.character)? as usize;
    if end.line != start.line || (width != 0 && width != name.encode_utf16().count()) {
        return None;
    }
    // The URI can only select a previously admitted path. Read that original
    // path and resolve the exact column before checking uniqueness.
    let (&file, fingerprint) = before
        .iter()
        .find(|(file, _)| std::path::absolute(file).is_ok_and(|p| p == path))?;
    let src = source(file)?;
    if fingerprint != &blake3::hash(src.as_bytes()) {
        return None;
    }
    let line = src.lines().nth(start.line as usize)?;
    let mut matches = targets.iter().copied().filter(|d| {
        d.path.as_path() == file
            && d.name == name
            && d.name_row == start.line as usize
            && line
                .get(..d.name_column)
                .is_some_and(|prefix| prefix.encode_utf16().count() == start.character as usize)
    });
    let doc = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let (node, ranked) = owner_context::method(doc)?;
    (ranked == src
        && support::text(wrapper(node), ranked) == doc.code
        && evidence::owner(node, ranked).0 == doc.owner)
        .then_some(doc)
}

pub(super) fn resolve(
    docs: &[Candidate],
    visible: Option<&[usize]>,
    out: &[SearchResult],
    intent: &Intent,
) -> Option<SearchResult> {
    let best = &docs[0];
    if best.test || best.code.len() > 64 * 1024 {
        return None;
    }
    let targets: Vec<_> = docs
        .iter()
        .skip(1)
        .take(32)
        .filter(|doc| {
            !doc.test
                && doc.code.len() <= 24 * 1024
                && doc.name != best.name
                && !out.iter().any(|r| {
                    Path::new(&r.file) == doc.path.as_path()
                        && r.lines.0 <= doc.lines.1
                        && doc.lines.0 <= r.lines.1
                })
        })
        .collect();
    if targets.is_empty() {
        return None;
    }
    let caller = source(&best.path)?;
    let (name, line, column) = selector(best, &caller, visible, &targets)?;
    // Only fingerprint files with a matching declaration. An owner or import
    // can change without moving the method or changing its body.
    let mut before = HashMap::new();
    before.insert(best.path.as_path(), blake3::hash(caller.as_bytes()));
    for d in targets.iter().filter(|d| d.name == name) {
        if let std::collections::hash_map::Entry::Vacant(slot) = before.entry(d.path.as_path()) {
            if let Some(text) = source(d.path.as_path()) {
                slot.insert(blake3::hash(text.as_bytes()));
            }
        }
    }
    let location = definition(&best.path, line, column)?;
    let doc = target(&targets, name, location, &before)?;
    if doc.path != best.path && source(&best.path)? != caller {
        return None;
    }
    let mut hit = result(doc, ContextRole::Support, intent);
    hit.call_site = Some(crate::models::CallSite::at(&best.path, line as usize + 1));
    Some(hit)
}
