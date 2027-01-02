//! Follow one named occurrence through a running language server.
//! Recheck the returned location against local syntax and read permissions.
use super::{formatter::check_text_budget, ranges::checked_path};
use crate::{
    language::{
        declaration,
        factory::get_language_impl,
        get_or_parse_tree_pooled,
        parser::{extraction_language, inclusive_end_row},
    },
    lsp_integration::{LspClient, LspConfig},
};
use anyhow::{anyhow, bail, ensure, Result};
use regex::Regex;
use std::{
    fs,
    io::Read,
    num::NonZeroUsize,
    path::{Component, Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};
use tree_sitter::{Node, Tree};

const MAX_BYTES: u64 = 2 * 1024 * 1024;
const PREVIEW_LINES: usize = 80;
const MAX_DECLARATION_LINES: usize = 400;
const DEADLINE: Duration = Duration::from_secs(3);

struct Workspace<'a> {
    root: PathBuf,
    ignores: &'a [String],
    allow_tests: bool,
}

struct File {
    absolute: PathBuf,
    relative: String,
    text: String,
    tree: Tree,
}

impl Workspace<'_> {
    fn open(&self, path: &Path) -> Result<File> {
        let denied = || {
            anyhow!(
                "definition: expected a readable, non-ignored source file in the current workspace"
            )
        };
        let rel = if path.is_absolute() {
            let root = self.root.as_path();
            // Windows canonicalization adds a verbatim prefix to drive paths.
            // Compare the URI's spelling, then walk from the canonical root.
            #[cfg(windows)]
            let root = {
                use std::path::Prefix;
                match root.components().next() {
                    Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::VerbatimDisk(_)) => {
                        let path = root.to_str().ok_or_else(denied)?;
                        Path::new(path.strip_prefix(r"\\?\").ok_or_else(denied)?)
                    }
                    _ => root,
                }
            };
            path.strip_prefix(root).map_err(|_| denied())?
        } else {
            path
        };
        let mut absolute = self.root.clone();
        for part in rel.components() {
            if part == Component::CurDir {
                continue;
            }
            let Component::Normal(part) = part else {
                return Err(denied());
            };
            let s = part.to_str().ok_or_else(denied)?;
            if s.contains(['#', ':', '\\']) || s.chars().any(char::is_control) || s == ".git" {
                return Err(denied());
            }
            absolute.push(part);
            if absolute
                .symlink_metadata()
                .map_err(|_| denied())?
                .is_symlink()
            {
                return Err(denied());
            }
        }
        let relative = absolute
            .strip_prefix(&self.root)
            .map_err(|_| denied())?
            .to_str()
            .ok_or_else(denied)?
            .replace('\\', "/");
        let ext = absolute
            .extension()
            .and_then(|s| s.to_str())
            .ok_or_else(denied)?;
        if get_language_impl(ext).is_none()
            || !absolute.is_file()
            || super::ranges::ignored_from(&absolute, &self.root, ".ignore", false)
                .map_err(|_| denied())?
            || checked_path(&absolute, self.allow_tests, false, self.ignores)
                .map_err(|_| denied())?
                != absolute
        {
            return Err(denied());
        }
        let mut text = String::new();
        fs::File::open(&absolute)
            .and_then(|f| f.take(MAX_BYTES + 1).read_to_string(&mut text))
            .map_err(|_| denied())?;
        ensure!(
            text.len() as u64 <= MAX_BYTES && !text.contains('\0'),
            "definition: expected UTF-8 source up to 2 MiB"
        );
        let tree = get_or_parse_tree_pooled(absolute.to_str().ok_or_else(denied)?, &text, ext)
            .map_err(|_| anyhow!("definition: unable to parse source"))?;
        Ok(File {
            absolute,
            relative,
            text,
            tree,
        })
    }
}

// Follow only the binding itself, never a parameter, callback or use in the body.
fn callable_name(node: Node<'_>) -> Option<Node<'_>> {
    match node.kind() {
        "function_definition" | "declaration" | "field_declaration" => {
            let mut name = crate::language::cpp::declarator_name(node)?;
            if name.parent()?.kind() != "function_declarator" {
                return None;
            }
            while name.kind() == "qualified_identifier" {
                name = name.child_by_field_name("name")?;
            }
            Some(name)
        }
        "pair" | "field_definition" | "public_field_definition" => {
            crate::language::javascript::callable_name(node)
        }
        _ => None,
    }
}

impl File {
    /// Both sides use one-based UTF-16 columns. Only whole syntax tokens count.
    fn occurrence(&self, name: &str, line: u32, col: Option<u32>) -> Result<(Node<'_>, u32)> {
        let missing = || {
            anyhow!("definition: no matching identifier at this position. Check the name and line, or refresh the source.")
        };
        let row = line.checked_sub(1).ok_or_else(missing)? as usize;
        let text = self.text.lines().nth(row).ok_or_else(missing)?;
        let root = self.tree.root_node();
        let mut found = None;
        let mut units = 0;
        let mut prev = 0;
        for (byte, _) in text.match_indices(name) {
            let Some(node) = root.descendant_for_point_range(
                tree_sitter::Point::new(row, byte),
                tree_sitter::Point::new(row, byte + name.len()),
            ) else {
                continue;
            };
            if node.start_position().column != byte
                || node.start_position().row != row
                || node.end_byte() - node.start_byte() != name.len()
                || !(node.kind().ends_with("identifier")
                    || matches!(node.kind(), "name" | "constant"))
            {
                continue;
            }
            units += text[prev..byte].encode_utf16().count();
            prev = byte;
            let column = units as u32 + 1;
            if col.is_some_and(|c| c != column) {
                continue;
            }
            ensure!(
                found.is_none(),
                "definition: name occurs more than once. Specify FILE:LINE:COLUMN at its start (1-based UTF-16)."
            );
            found = Some((node, column));
        }
        let (node, column) = found.ok_or_else(missing)?;
        Ok((node, column))
    }

    // A same-line sibling or a nested test may be visible even when the
    // requested identifier itself is outside any test.
    fn exclude_tests(&self, start: usize, end: usize) -> Result<()> {
        let lang = self
            .absolute
            .extension()
            .and_then(|s| s.to_str())
            .and_then(extraction_language)
            .ok_or_else(|| anyhow!("definition: unable to check source"))?;
        let mut stack = vec![self.tree.root_node()];
        while let Some(node) = stack.pop() {
            if inclusive_end_row(node) + 1 < start || node.start_position().row + 1 > end {
                continue;
            }
            ensure!(
                !lang.is_test_node(&node, self.text.as_bytes()),
                "definition: test code excluded"
            );
            stack.extend(node.named_children(&mut node.walk()));
        }
        Ok(())
    }

    // TypeScript can resolve a call to just the first overload, for
    // example the null-only signature. Keep the server's exact location
    // and offer adjacent signatures from the same owner when they fit.
    fn overloads(&self, id: Node<'_>) -> Option<(usize, usize)> {
        let signature = id.parent()?;
        if signature.kind() != "method_signature"
            || signature.parent()?.kind() != "interface_body"
            || signature.child(0) != Some(id)
            || signature.child_by_field_name("name") != Some(id)
            || !matches!(
                self.absolute.extension()?.to_str()?,
                "ts" | "tsx" | "mts" | "cts"
            )
        {
            return None;
        }
        let same = |other: &Node<'_>| {
            other.kind() == signature.kind()
                && !other.has_error()
                && other.child_by_field_name("name").is_some_and(|n| {
                    other.child(0) == Some(n)
                        && self.text[n.byte_range()] == self.text[id.byte_range()]
                })
        };
        // A later overload is a specific selection. Never prepend another
        // signature or mix in accessors, class members or other owners.
        if signature.prev_named_sibling().is_some_and(|n| same(&n)) {
            return None;
        }
        let first = signature;
        let mut last = first;
        while let Some(next) = last.next_named_sibling().filter(same) {
            if inclusive_end_row(next) - first.start_position().row >= PREVIEW_LINES {
                return None;
            }
            last = next;
        }
        (first != last).then(|| {
            (
                declaration::start(first).start_position().row + 1,
                inclusive_end_row(last) + 1,
            )
        })
    }

    fn bounds(&self, id: Node<'_>) -> Result<(usize, usize)> {
        let invalid = || {
            anyhow!("definition: location does not match a supported declaration. Refresh the server or search by name.")
        };
        let ext = self
            .absolute
            .extension()
            .and_then(|s| s.to_str())
            .ok_or_else(invalid)?;
        let lang = get_language_impl(ext).ok_or_else(invalid)?;
        let owner = std::iter::successors(id.parent(), |n| n.parent())
            .find(|n| {
                n.children_by_field_name("name", &mut n.walk())
                    .any(|binding| binding == id)
                    && (lang.is_symbol_node(n)
                        || matches!(
                            n.kind(),
                            "variable_declarator"
                                | "preproc_def"
                                | "preproc_function_def"
                                | "type_spec"
                                | "const_spec"
                                | "var_spec"
                                | "method_elem"
                                | "method_spec"
                                | "function_signature"
                                | "method_signature"
                        ))
                    || n.kind() == "assignment" && n.child_by_field_name("left") == Some(id)
                    || callable_name(*n) == Some(id)
            })
            .ok_or_else(invalid)?;
        ensure!(
            !owner.has_error(),
            "definition: cannot validate an incomplete declaration"
        );
        Ok((
            declaration::start(owner).start_position().row + 1,
            inclusive_end_row(owner) + 1,
        ))
    }
}

fn file_uri(uri: &str) -> Result<PathBuf> {
    let invalid = || anyhow!("definition: expected a local file location");
    let url = url::Url::parse(uri).map_err(|_| invalid())?;
    if url.scheme() != "file"
        || url.host_str().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    url.to_file_path().map_err(|_| invalid())
}

async fn lookup(file: &Path, line: u32, col: u32) -> Result<(PathBuf, u32, u32)> {
    let (locations, synced) = tokio::time::timeout(DEADLINE, async {
        // Keep both transport timers outside the overall deadline. A slow
        // handshake must not be misreported as an absent daemon.
        let transport_timeout = DEADLINE + Duration::from_secs(1);
        let mut client = LspClient::with_connect_timeout(
            LspConfig {
                auto_start: false,
                use_daemon: true,
                timeout_ms: transport_timeout.as_millis() as u64,
                ..Default::default()
            },
            transport_timeout,
        )
        .await
        .ok_or_else(|| {
            anyhow!(
                "definition: no active daemon. Use search, or run probe lsp init --daemon first."
            )
        })?;
        client
            .call_live_definition(file, line - 1, col - 1)
            .await
            .map_err(|_| {
                anyhow!(
                    "definition: lookup failed. Check the running daemon version or use search."
                )
            })
    })
    .await
    .map_err(|_| {
        anyhow!("definition: language server timed out. Retry once ready or use search.")
    })??;
    ensure!(
        synced,
        "definition: workspace changes could not be checked. Search by name or inspect the raw result with probe lsp call definition FILE:LINE:COLUMN."
    );
    let target = match locations.as_slice() {
        [t] => t,
        [] => bail!("definition: no location returned. Check the use site or try probe search NAME --reranker definitions and verify the owner."),
        _ => bail!(
            "definition: multiple locations returned. Inspect them with probe lsp call definition FILE:LINE:COLUMN."
        ),
    };
    let pos = &target.range.start;
    let invalid = || anyhow!("definition: invalid position");
    Ok((
        file_uri(&target.uri)?,
        pos.line.checked_add(1).ok_or_else(invalid)?,
        pos.character.checked_add(1).ok_or_else(invalid)?,
    ))
}

pub async fn run(
    files: &[String],
    name: &str,
    format: &str,
    ignores: &[String],
    allow_tests: bool,
    limit: Option<NonZeroUsize>,
) -> Result<()> {
    static NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[\p{L}_$][\p{L}\p{M}\p{N}_$]*$").unwrap());
    ensure!(
        name.len() <= 256 && NAME.is_match(name),
        "definition: provide one identifier"
    );
    ensure!(
        matches!(format, "color" | "plain" | "json"),
        "definition: use plain or json format"
    );
    let syntax = || {
        anyhow!("definition: expected one relative FILE:LINE or FILE:LINE:COLUMN (1-based UTF-16)")
    };
    let [spec] = files else { return Err(syntax()) };
    let mut parts = spec.split(':');
    let path = Path::new(parts.next().ok_or_else(syntax)?);
    let number = |s: &str| s.parse::<u32>().ok().filter(|&n| n > 0).ok_or_else(syntax);
    let line = number(parts.next().ok_or_else(syntax)?)?;
    let col = parts.next().map(number).transpose()?;
    if path.is_absolute() || parts.next().is_some() {
        return Err(syntax());
    }
    let root = std::env::current_dir()
        .and_then(|p| p.canonicalize())
        .map_err(|_| syntax())?;
    let workspace = Workspace {
        root,
        ignores,
        allow_tests,
    };
    let input = workspace.open(path)?;
    let (_, column) = input.occurrence(name, line, col)?;
    if !allow_tests {
        input.exclude_tests(line as usize, line as usize)?;
    }
    let (target_path, target_line, target_col) = lookup(&input.absolute, line, column).await?;
    let target = workspace.open(&target_path)?;
    let (node, _) = target.occurrence(name, target_line, Some(target_col))?;
    let (first, last) = target.bounds(node)?;
    ensure!(
        workspace.open(path)?.text == input.text,
        "definition: source changed during lookup. Refresh before retrying."
    );

    // Long docstrings and comments can push even a small body past 80 rows.
    // Keep a complete declaration when it fits the definition preview policy.
    // Explicit source ranges have their own byte and token budgets.
    let limit = limit.unwrap_or_else(|| NonZeroUsize::new(5_000).unwrap());
    let excerpt = |start, end| {
        target
            .text
            .lines()
            .skip(start - 1)
            .take(end - start + 1)
            .collect::<Vec<_>>()
            .join("\n")
    };
    let fits = |code: &str| {
        // A byte-pair token consumes at least one byte. Most declarations
        // fit without initializing the tokenizer in this short-lived process.
        code.len() <= 256 * 1024
            && (code.len() <= limit.get()
                || check_text_budget(std::iter::once(code), limit).is_ok())
    };
    let complete = |(start, end): (usize, usize)| {
        (end - start < MAX_DECLARATION_LINES)
            .then(|| excerpt(start, end))
            .filter(|code| fits(code))
            .map(|code| (start, end, code))
    };
    let full = target
        .overloads(node)
        .and_then(complete)
        .or_else(|| complete((first, last)));
    let (start, end, code) = if let Some(full) = full {
        full
    } else {
        let start = first.max((target_line as usize).saturating_sub(PREVIEW_LINES / 4));
        let end = last.min(start + PREVIEW_LINES - 1);
        let code = excerpt(start, end);
        ensure!(fits(&code), "definition: excerpt exceeds the source budget. Increase --max-tokens or request a smaller range.");
        (start, end, code)
    };
    if !allow_tests {
        target.exclude_tests(start, end)?;
    }
    let truncated = start > first || end < last;
    if format == "json" {
        let reply = serde_json::json!({
            "schema":"probe.definition.v1","file":input.relative,"line":line,"column":column,"name":name,
            "target":{"file":target.relative,"line":target_line,"column":target_col,"start":start,"end":end,"code":code,"truncated":truncated}
        });
        println!("{reply}");
    } else {
        println!(
            "LSP definition of {name} at {}:{line}:{column} -> {}:{target_line}:{target_col}",
            input.relative, target.relative
        );
        println!("File: {}", target.relative);
        for (i, row) in code.split('\n').enumerate() {
            println!("{} {row}", start + i);
        }
        if truncated {
            println!(
                "Partial declaration. Full range: {}:{first}-{last}",
                target.relative
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load_bounds(ext: &str, text: &str, line: u32) -> Result<(usize, usize)> {
        let relative = format!("binding.{ext}");
        let file = File {
            absolute: PathBuf::from(&relative),
            tree: get_or_parse_tree_pooled(&relative, text, ext).unwrap(),
            relative,
            text: text.into(),
        };
        let (name, _) = file.occurrence("load", line, None).unwrap();
        file.bounds(name)
    }

    #[test]
    fn overloads_stop_at_other_members_and_owners() {
        let text = "interface Source {\n  load(v: null): null;\n  load(v: string): string;\n  save(): void;\n  load(v: number): number;\n}\ninterface More {\n  load(v: string): string;\n}";
        let file = File {
            absolute: "source.ts".into(),
            relative: "source.ts".into(),
            text: text.into(),
            tree: get_or_parse_tree_pooled("source.ts", text, "ts").unwrap(),
        };
        for line in [2, 3, 5, 8] {
            let (id, _) = file.occurrence("load", line, None).unwrap();
            assert_eq!(file.overloads(id), (line == 2).then_some((2, 3)));
            assert_eq!(file.bounds(id).unwrap(), (line as usize, line as usize));
        }
    }

    #[test]
    fn overload_context_excludes_accessors_and_static_members() {
        for text in [
            "interface Store {\n get load(): string;\n set load(s: string);\n}",
            "declare class Store {\n static load(n: number): number;\n load(s: string): string;\n}",
        ] {
            let file = File {
                absolute: "members.ts".into(),
                relative: "members.ts".into(),
                text: text.into(),
                tree: get_or_parse_tree_pooled("members.ts", text, "ts").unwrap(),
            };
            let (id, _) = file.occurrence("load", 2, None).unwrap();
            assert_eq!(file.overloads(id), None);
        }
    }

    #[test]
    fn macros_stop_on_the_last_occupied_row() {
        for text in ["#define load 42\n", "#define load 42\nint unrelated;\n"] {
            assert_eq!(load_bounds("c", text, 1).unwrap(), (1, 1));
        }
    }

    #[test]
    fn secondary_bound_names_are_declarations_but_values_are_not() {
        for kind in ["const", "var"] {
            let code = format!("package app\n{kind} size, load = 4, 5\n");
            assert_eq!(load_bounds("go", &code, 2).unwrap(), (2, 2));
        }
        assert!(load_bounds("go", "package app\nvar x = load\n", 2).is_err());
    }

    #[test]
    fn c_declarators_select_the_function_name_only() {
        for (ext, text) in [
            ("c", "int *load(void) {\n  return 0;\n}"),
            ("cpp", "int& ns::Store::load() {\n  return value;\n}"),
        ] {
            assert_eq!(load_bounds(ext, text, 1).unwrap(), (1, 3));
        }
        assert!(load_bounds("c", "int run(int load) { return 0; }", 1).is_err());
    }

    #[test]
    fn script_bindings_require_a_direct_callable_initializer() {
        for (ext, text) in [
            ("js", "const obj = {\n  load: () =>\n    1\n};"),
            ("js", "class Store {\n  load = () =>\n    1;\n}"),
            ("ts", "class Store {\n  load = () =>\n    1;\n}"),
        ] {
            assert_eq!(load_bounds(ext, text, 2).unwrap(), (2, 3));
        }
        assert!(load_bounds("js", "const obj = { load: wrap(() => 1) };", 1).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn local_drive_uri_matches_only_its_canonical_workspace() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        fs::create_dir(&root).unwrap();
        let workspace = Workspace {
            root: root.canonicalize().unwrap(),
            ignores: &[],
            allow_tests: true,
        };
        for path in [root.join("a.js"), temp.path().join("a.js")] {
            fs::write(&path, "function load() {}").unwrap();
            let uri = url::Url::from_file_path(&path).unwrap();
            let target = file_uri(uri.as_str()).unwrap();
            assert_eq!(workspace.open(&target).is_ok(), path.starts_with(&root));
        }
    }
}
