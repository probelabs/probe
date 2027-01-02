use std::path::Path;

/// Match a test marker at an identifier boundary, not the tail of "latest",
/// "shortest" or "contest". Preserve camel case, digits and delimited names.
pub(super) fn test_name(name: &str) -> bool {
    if name.starts_with("test") || matches!(name, "unittest" | "selftest") {
        return true;
    }
    name.match_indices(['t', 'T']).any(|(i, ch)| {
        let left = name[..i].chars().next_back();
        if ch == "t" && left.is_some_and(|c| c.is_alphabetic()) {
            return false;
        }
        let Some(rest) = name[i + 1..].strip_prefix("est") else {
            return false;
        };
        let rest = rest.strip_prefix('s').unwrap_or(rest);
        !rest.starts_with(char::is_lowercase)
    })
}

// Only inspect the requested directory and its descendants. A checkout
// can itself be located under a developer or CI directory named Tests.
pub(crate) fn csharp_test_filter(root: &Path) -> impl Fn(&Path) -> bool + '_ {
    fn project(part: &std::ffi::OsStr) -> bool {
        matches!(
            part.to_str().and_then(|s| s.rsplit('.').next()),
            Some("Tests" | "UnitTests" | "IntegrationTests")
        )
    }
    let test_root = root
        .canonicalize()
        .ok()
        .as_deref()
        .unwrap_or(root)
        .file_name()
        .is_some_and(project);
    move |path| {
        let name = path.as_os_str().as_encoded_bytes();
        name.ends_with(b".cs")
            && (name.ends_with(b"Tests.cs")
                || test_root
                || path
                    .strip_prefix(root)
                    .is_ok_and(|rel| rel.iter().any(project)))
    }
}

/// Function to determine if a file is a test file based on common naming conventions and directory patterns
pub fn is_test_file(path: &Path) -> bool {
    let _debug_mode = std::env::var("PROBE_DEBUG").unwrap_or_default() == "1";

    if path.as_os_str().as_encoded_bytes().ends_with(b"Tests.cs") {
        if _debug_mode {
            eprintln!("DEBUG: Test file detected (C# pattern): {path:?}");
        }
        return true;
    }

    // Check file name patterns
    if let Some(file_name) = path.file_name().and_then(|f| f.to_str()) {
        // Rust: *_test.rs, *_tests.rs, test_*.rs, tests.rs
        if file_name.ends_with("_test.rs")
            || file_name.ends_with("_tests.rs")
            || (file_name.starts_with("test_") && file_name.ends_with(".rs"))
            || file_name == "tests.rs"
        {
            if _debug_mode {
                eprintln!("DEBUG: Test file detected (Rust pattern): {file_name}");
            }
            return true;
        }

        if let Some((stem, ext)) = file_name.rsplit_once('.') {
            use super::extensions::{JAVASCRIPT, PYTHON, TYPESCRIPT};
            let stem = if TYPESCRIPT.contains(&ext) {
                stem.strip_suffix(".d").unwrap_or(stem)
            } else {
                stem
            };
            if ((stem.ends_with(".test") || stem.ends_with(".spec"))
                && (JAVASCRIPT.contains(&ext) || TYPESCRIPT.contains(&ext)))
                || ((stem.starts_with("test_") || stem.ends_with("_test")) && PYTHON.contains(&ext))
            {
                if _debug_mode {
                    eprintln!("DEBUG: Test file detected (JS/TS/Python pattern): {file_name}");
                }
                return true;
            }
        }

        // Go: *_test.go
        if file_name.ends_with("_test.go") {
            if _debug_mode {
                eprintln!("DEBUG: Test file detected (Go pattern): {file_name}");
            }
            return true;
        }

        // Shared conventions for C/C++ sources and headers.
        if file_name.rsplit_once('.').is_some_and(|(stem, ext)| {
            matches!(ext, "c" | "h" | "cpp" | "hpp" | "cc" | "hh" | "hxx" | "cxx")
                && (stem.starts_with("test_")
                    || stem.ends_with("_test")
                    || stem.ends_with("_tests"))
        }) {
            if _debug_mode {
                eprintln!("DEBUG: Test file detected (C/C++ pattern): {file_name}");
            }
            return true;
        }

        // Java: *Test.java, Test*.java
        if file_name.ends_with("Test.java")
            || file_name.starts_with("Test") && file_name.ends_with(".java")
        {
            if _debug_mode {
                eprintln!("DEBUG: Test file detected (Java pattern): {file_name}");
            }
            return true;
        }

        // Ruby: test_*.rb, *_test.rb, *_spec.rb
        if file_name.starts_with("test_") && file_name.ends_with(".rb")
            || file_name.ends_with("_test.rb")
            || file_name.ends_with("_spec.rb")
        {
            if _debug_mode {
                eprintln!("DEBUG: Test file detected (Ruby pattern): {file_name}");
            }
            return true;
        }

        // Crystal: spec files conventionally use *_spec.cr
        if file_name.ends_with("_spec.cr") {
            if _debug_mode {
                eprintln!("DEBUG: Test file detected (Crystal pattern): {file_name}");
            }
            return true;
        }

        // Haskell: common Hspec/Tasty/QuickCheck test naming conventions
        if file_name.ends_with("Spec.hs")
            || file_name.ends_with("Spec.lhs")
            || file_name.ends_with("Test.hs")
            || file_name.ends_with("Test.lhs")
            || file_name.starts_with("Test")
                && (file_name.ends_with(".hs") || file_name.ends_with(".lhs"))
        {
            if _debug_mode {
                eprintln!("DEBUG: Test file detected (Haskell pattern): {file_name}");
            }
            return true;
        }

        // PHP: *Test.php, Test*.php
        if file_name.ends_with("Test.php")
            || file_name.starts_with("Test") && file_name.ends_with(".php")
        {
            if _debug_mode {
                eprintln!("DEBUG: Test file detected (PHP pattern): {file_name}");
            }
            return true;
        }

        // Bash: test_*.sh / *_test.sh scripts and Bats *.bats files
        if (file_name.starts_with("test_") || file_name.contains("_test."))
            && (file_name.ends_with(".sh") || file_name.ends_with(".bash"))
            || file_name.ends_with(".bats")
        {
            if _debug_mode {
                eprintln!("DEBUG: Test file detected (Bash pattern): {file_name}");
            }
            return true;
        }

        // QML: Qt Test convention tst_*.qml
        if file_name.starts_with("tst_") && file_name.ends_with(".qml") {
            if _debug_mode {
                eprintln!("DEBUG: Test file detected (QML pattern): {file_name}");
            }
            return true;
        }

        // Solidity/Foundry: *.t.sol, *Test.sol, Test*.sol
        if file_name.ends_with(".t.sol")
            || file_name.ends_with("Test.sol")
            || file_name.starts_with("Test") && file_name.ends_with(".sol")
        {
            if _debug_mode {
                eprintln!("DEBUG: Test file detected (Solidity pattern): {file_name}");
            }
            return true;
        }
    }

    // Check directory patterns. Use path components so relative paths like
    // test/foo.rb are handled the same as project/test/foo.rb.
    let has_test_dir = path.components().any(|component| {
        let name = component.as_os_str().to_string_lossy();
        matches!(
            name.as_ref(),
            "test" | "tests" | "spec" | "specs" | "__tests__" | "__test__"
        )
    });

    if has_test_dir {
        if _debug_mode {
            let path_str = path.to_string_lossy();
            eprintln!("DEBUG: Test file detected (in test directory): {path_str}");
        }
        return true;
    }

    false
}

#[cfg(test)]
mod tests {
    use super::is_test_file;
    use std::path::Path;

    #[test]
    fn detects_ruby_test_file_conventions() {
        assert!(is_test_file(Path::new("test/user_service.rb")));
        assert!(is_test_file(Path::new("test_user_service.rb")));
        assert!(is_test_file(Path::new("user_service_test.rb")));
        assert!(is_test_file(Path::new("user_service_spec.rb")));
        assert!(is_test_file(Path::new("spec/models/user_service.rb")));
    }

    #[test]
    fn does_not_overmatch_non_test_ruby_files() {
        assert!(!is_test_file(Path::new("keyword_highlighting.rb")));
        assert!(!is_test_file(Path::new("contest.rb")));
        assert!(!is_test_file(Path::new("latest.rb")));
        assert!(!is_test_file(Path::new("app/services/user_service.rb")));
    }
}

#[cfg(test)]
mod name_tests {
    use super::{csharp_test_filter, test_name};
    use std::path::Path;

    #[test]
    fn csharp_test_names_require_an_exact_suffix() {
        let is_test_file = csharp_test_filter(Path::new(""));
        for path in [
            "CodecTests.cs",
            "src/Codec.Tests/Fixtures/Sample.cs",
            "Codec.UnitTests/Setup.cs",
            "lib/Codec.IntegrationTests/Runner.cs",
            "IntegrationTests/Shared/Client.cs",
        ] {
            assert!(is_test_file(Path::new(path)), "{path}");
        }
        for path in [
            "Contest.cs",
            "Contests.cs",
            "Testability.cs",
            "CodecTests.Generated.cs",
            "Codec.Tests.Core/Service.cs",
            "OtherTests/Service.cs",
            "Codec.UnitTests/Worker.js",
            "CodecTests.py",
        ] {
            assert!(!is_test_file(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn test_markers_respect_word_boundaries() {
        for name in [
            "test",
            "testfile",
            "selftest",
            "unittest",
            "test_data",
            "runTests",
            "escapeTest",
            "Test2",
            "x_test_io",
            "TestCodec",
        ] {
            assert!(test_name(name), "{name}");
        }
        for name in [
            "latest",
            "shortestPath",
            "contest",
            "attest",
            "writestream",
            "getLatestBlock",
            "dag_shortest_paths",
            "Testimony",
        ] {
            assert!(!test_name(name), "{name}");
        }
    }
}

#[cfg(test)]
mod js_tests {
    use crate::language::factory::get_language_impl;

    #[test]
    fn test_markers_belong_to_declarations_and_registration_calls() {
        for ext in ["js", "ts"] {
            let lang = get_language_impl(ext).unwrap();
            let mut parser = tree_sitter::Parser::new();
            parser
                .set_language(&lang.get_tree_sitter_language())
                .unwrap();
            let source = b"function latestVersion() {}\nfunction testVersion() {}\nconst f = testArg => testArg;\ndescribe('suite', f);\nre.test(input);";
            let tree = parser.parse(source, None).unwrap();
            let mut stack = vec![tree.root_node()];
            let mut found = Vec::new();
            while let Some(node) = stack.pop() {
                if lang.is_test_node(&node, source) {
                    found.push(node.start_position().row);
                }
                stack.extend(node.named_children(&mut node.walk()));
            }
            found.sort_unstable();
            assert_eq!(found, [1, 3], "{ext}");
        }
    }
}
