//! Share suffixes across language filters, syntax selection and test discovery.
//! Preserve the actual path for exact extension filters and module resolution.
use std::path::Path;

pub(crate) const JAVASCRIPT: &[&str] = &["js", "jsx", "mjs", "cjs"];
pub(crate) const TYPESCRIPT: &[&str] = &["ts", "tsx", "mts", "cts"];
pub(crate) const PYTHON: &[&str] = &["py", "pyw", "pyi"];

/// Only for syntax decisions. A grammar match says nothing about runtime ownership.
pub(crate) fn grammar(ext: &str) -> &str {
    match ext {
        "mts" | "cts" => "ts",
        "pyi" | "pyw" => "py",
        _ => ext,
    }
}

pub(crate) fn declaration_stub(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "pyi")
        || path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.ends_with(".d.ts") || s.ends_with(".d.cts") || s.ends_with(".d.mts"))
}
