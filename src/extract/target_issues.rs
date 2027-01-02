//! Record diagnostics while each request still has its own result family.
//! Counts alone cannot identify a miss after overloads and nested spans merge.
use super::FilePathInfo;
use probe_code::models::SearchResult;
use serde::Serialize;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    NoMatch,
    TextOnly,
    WholeFile,
    MultipleDefinitions,
    ReadError,
    MissingFile,
    Clamped,
    OutsideFile,
    RangeTooLong,
}

impl Kind {
    pub(super) fn message(self) -> &'static str {
        match self {
            Self::NoMatch => "No match. Check the file and symbol.",
            Self::TextOnly => "Text match only. Verify the definition.",
            Self::WholeFile => "Whole file. Symbol not resolved.",
            Self::MultipleDefinitions => "Multiple definitions. Check the owner and lines.",
            Self::ReadError => "Could not read target.",
            Self::MissingFile => "Skipped missing file. Search for its current location.",
            Self::Clamped => "Location adjusted to fit the file. Check the returned lines.",
            Self::OutsideFile => "Start outside the file. Search for a current location.",
            Self::RangeTooLong => "Range too long. Split into at most 400 lines per target.",
        }
    }
}

#[derive(Serialize)]
pub(super) struct Issue<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_number: Option<usize>,
    pub file: std::borrow::Cow<'a, str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symbol: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<usize>,
    pub kind: Kind,
    pub message: std::borrow::Cow<'static, str>,
}

impl<'a> Issue<'a> {
    pub(super) fn omission(&self) -> String {
        let (Some(number), Some(start), Some(end)) = (self.target_number, self.start, self.end)
        else {
            return self.message.to_string();
        };
        // Native tools resolve files to absolute paths before calling the CLI.
        // Keep the original path in machine formats and shorten local text hints.
        let path = std::path::Path::new(self.file.as_ref());
        let shown = std::env::current_dir()
            .ok()
            .and_then(|cwd| path.strip_prefix(cwd).ok())
            .unwrap_or(path);
        format!("{number}. {shown:?}:{start}-{end}. {}", self.message)
    }

    pub(super) fn new(target: &'a FilePathInfo, kind: Kind) -> Self {
        let (path, start, end, symbol, _) = target;
        Self {
            target_number: None,
            file: path.to_string_lossy(),
            symbol: symbol.as_deref(),
            start: *start,
            end: *end,
            kind,
            message: kind.message().into(),
        }
    }
}

pub(super) fn classify(
    target: &FilePathInfo,
    family: &[SearchResult],
    require_start: bool,
) -> Option<Kind> {
    let (_, start, end, symbol, specific) = target;
    if symbol.is_some() {
        return match family {
            [] => Some(Kind::NoMatch),
            rows if rows.iter().all(|r| r.node_type == "text_search") => Some(Kind::TextOnly),
            [r] if r.node_type == "file" => Some(Kind::WholeFile),
            [_, _, ..] => Some(Kind::MultipleDefinitions),
            _ => None,
        };
    }
    // A syntax read covers the requested lines even if it expands to a
    // parent. Diff hunks and explicit strict/bounded reads have other rules.
    // A file:line selector also stores a singleton set of requested lines.
    if specific
        .as_ref()
        .is_none_or(|s| s.len() == 1 && start.is_some_and(|n| s.contains(&n)))
    {
        if start.is_some() && family.is_empty() {
            return Some(Kind::NoMatch);
        }
        if let (Some(start), [r]) = (start, family) {
            let (lo, hi) = r.lines;
            if !(lo..=hi).contains(start) {
                return Some(if require_start {
                    Kind::OutsideFile
                } else {
                    Kind::Clamped
                });
            }
            if end.is_some_and(|n| n < *start || n > hi) {
                return Some(Kind::Clamped);
            }
        }
    }
    None
}
