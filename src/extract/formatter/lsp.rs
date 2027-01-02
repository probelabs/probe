//! Human-readable LSP locations. JSON keeps the server's original coordinates.
use probe_code::language::is_test_file;
use serde_json::Value;
use std::fmt::{self, Write};
use std::path::{Path, PathBuf};

fn display_path(raw: &str, cwd: Option<&Path>) -> String {
    let path = if raw.starts_with("file://") {
        // Protocol URIs are escaped. Some legacy cache entries use literal
        // delimiters in file names instead of percent encoding them.
        let escaped = raw.replace('#', "%23").replace('?', "%3F");
        let Some(path) = url::Url::parse(&escaped)
            .ok()
            .and_then(|uri| uri.to_file_path().ok())
        else {
            return raw.to_owned();
        };
        path
    } else {
        PathBuf::from(raw)
    };
    let display = cwd
        .and_then(|dir| path.strip_prefix(dir).ok())
        .unwrap_or(&path);
    display.to_string_lossy().into_owned()
}

#[derive(Clone, Copy)]
enum Kind {
    Call,
    Reference,
    Search,
}

fn list(
    out: &mut String,
    title: &str,
    items: &Value,
    kind: Kind,
    cwd: Option<&Path>,
) -> fmt::Result {
    let Some(entries) = items.as_array() else {
        return Ok(());
    };
    let mut rows = Vec::with_capacity(entries.len());
    for entry in entries.iter().filter(|item| item.is_object()) {
        let name = match kind {
            Kind::Call => entry["name"].as_str().unwrap_or("unknown"),
            _ => entry["context"].as_str().unwrap_or("reference"),
        };
        let path = display_path(entry["file_path"].as_str().unwrap_or_default(), cwd);
        let line = entry["line"].as_u64().and_then(|n| match kind {
            // Text search already supplies 1-based source lines.
            Kind::Search => (n > 0).then_some(n),
            _ => n.checked_add(1),
        });
        rows.push((
            is_test_file(Path::new(&path)),
            path,
            line,
            entry["column"].as_u64(),
            name,
        ));
    }
    if !rows.is_empty() {
        // Language servers can return the same relationships in arbitrary order.
        rows.sort_unstable();
        writeln!(out, "  {title}:")?;
        let mut in_tests = false;
        for (test, path, line, _, name) in rows {
            if test && !in_tests {
                writeln!(out, "    Tests:")?;
                in_tests = true;
            }
            write!(out, "    - {name}")?;
            if !path.is_empty() {
                write!(out, " ({path}")?;
                if let Some(line) = line {
                    write!(out, ":{line}")?;
                }
                write!(out, ")")?;
            }
            writeln!(out)?;
        }
    }
    Ok(())
}

pub(super) fn render(out: &mut String, info: &Value, markdown: bool) -> fmt::Result {
    let cwd = std::env::current_dir().ok();
    let cwd = cwd.as_deref();
    let calls = &info["call_hierarchy"];
    let search_only = info["source"] == "search_fallback";
    if markdown {
        writeln!(out, "\n### LSP Information")?;
    } else {
        writeln!(out, "\nLSP Information:")?;
    }
    if let Some(symbol) = info["symbol"]
        .as_str()
        .or_else(|| info["name"].as_str())
        .filter(|s| !s.is_empty())
    {
        writeln!(out, "  Symbol: {symbol}")?;
    }
    let start = out.len();
    if calls.is_object() {
        writeln!(out, "  Call Hierarchy:")?;
        let header = out.len();
        list(
            out,
            "Outgoing Calls",
            &calls["outgoing_calls"],
            Kind::Call,
            cwd,
        )?;
        list(
            out,
            "Incoming Calls",
            &calls["incoming_calls"],
            Kind::Call,
            cwd,
        )?;
        if out.len() == header {
            out.truncate(start);
        }
    }
    if search_only {
        list(
            out,
            "References (from search)",
            &info["references"],
            Kind::Search,
            cwd,
        )?;
    } else {
        list(out, "References", &info["references"], Kind::Reference, cwd)?;
        list(
            out,
            "References (from search)",
            &info["search_references"],
            Kind::Search,
            cwd,
        )?;
    }
    if out.len() == start {
        writeln!(out, "  No calls or references returned.")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn one_based_locations_stable_production_first() {
        let mut info = json!({
            "symbol": "process",
            "call_hierarchy": {
                "incoming_calls": [
                    {"name":"test", "file_path":"a_test.go", "line":0},
                    {"name":"run", "file_path":"z.go", "line":29},
                    {"name":"init", "file_path":"z.go", "line":0}
                ],
                "outgoing_calls": [{"name":"sink", "file_path":"f.go", "line":8}]
            },
            "references": [{"file_path":"src/f.go", "line":9, "context":"use"}],
            "search_references": [{"file_path":"src/other.go", "line":9, "context":"found"}]
        });
        let mut output = String::new();
        render(&mut output, &info, true).unwrap();
        assert!(output.contains("### LSP Information\n  Symbol: process"));
        let init = output.find("init (z.go:1)").unwrap();
        let run = output.find("run (z.go:30)").unwrap();
        let test = output.find("test (a_test.go:1)").unwrap();
        assert!(init < run && run < test);
        assert!(output.contains("sink (f.go:9)"));
        assert!(output.contains("use (src/f.go:10)"));
        assert!(output.contains("found (src/other.go:9)"));
        info["call_hierarchy"]["incoming_calls"]
            .as_array_mut()
            .unwrap()
            .reverse();
        let mut reversed = String::new();
        render(&mut reversed, &info, true).unwrap();
        assert_eq!(output, reversed);
    }

    #[test]
    fn fallback_and_missing_fields_do_not_invent_locations() {
        let mut output = String::new();
        let info = json!({
            "source":"search_fallback",
            "references":[{"file_path":"a.py", "line":23}, {"file_path":"b.py"}]
        });
        render(&mut output, &info, false).unwrap();
        assert_eq!(output.matches("a.py:23").count(), 1);
        assert!(output.contains("reference (b.py)"));
        assert!(!output.contains("Call Hierarchy"));
        let mut out = String::new();
        render(&mut out, &json!({"call_hierarchy":null}), false).unwrap();
        assert!(out.contains("No calls or references returned"));
    }

    #[test]
    fn file_uris_are_local_only_when_under_the_working_directory() {
        let cwd = std::env::current_dir().unwrap();
        let uri = url::Url::from_file_path(cwd.join("é #1.txt")).unwrap();
        assert_eq!(display_path(uri.as_str(), Some(&cwd)), "é #1.txt");
        let external = cwd.with_file_name("elsewhere").join("b.rs");
        let uri = url::Url::from_file_path(&external).unwrap();
        assert_eq!(
            display_path(uri.as_str(), Some(&cwd)),
            external.to_string_lossy()
        );
        assert_eq!(display_path("untitled:1", Some(&cwd)), "untitled:1");
        #[cfg(unix)]
        assert_eq!(display_path("file:///src/a#b.c", None), "/src/a#b.c");
    }
}
