use clap::{Parser as ClapParser, Subcommand};
use probe_code::lsp_integration::LspSubcommands;
use std::path::PathBuf;

#[derive(ClapParser, Debug)]
#[command(
    author,
    version,
    about = "AI-friendly, fully local, semantic code search tool for large codebases",
    long_about = "Search and read local code.\n\n\
    probe search NAME [PATH]          Find an implementation. Add --exact to see uses.\n\
    probe search NAME [PATH] -C 2     Read two lines around each literal hit. Use -C 0 for hits alone.\n\
    probe search 'NAME OTHER' --graph Trace relationships in one directory or file.\n\
    probe extract FILE#SYMBOL         Read the enclosing definition.\n\
    probe extract --bounded-lines --keep-going FILE:START-END ...\n\
    Read independent ranges of up to 400 lines each. Check omissions. Omit --keep-going when every range is required."
)]
pub struct Args {
    /// Search pattern (used when no subcommand is provided)
    #[arg(value_name = "PATTERN")]
    pub pattern: Option<String>,

    /// Files or directories to search (used when no subcommand is provided)
    #[arg(value_name = "PATH")]
    pub paths: Vec<PathBuf>,

    /// Skip AST parsing and just output unique files
    #[arg(short, long = "files-only")]
    pub files_only: bool,

    /// Custom patterns to ignore (in addition to .gitignore and common patterns)
    #[arg(short, long)]
    pub ignore: Vec<String>,

    /// Exclude files whose names match query words (filename matching is enabled by default)
    #[arg(short = 'n', long = "exclude-filenames")]
    pub exclude_filenames: bool,

    /// Ranking strategy: bm25 automatically focuses implementation queries, definitions prefers functions, lexical keeps exploratory results. BERT models (ms-marco-*) require --features bert-reranker
    #[arg(short = 'r', long = "reranker", default_value = "bm25", value_parser = ["bm25", "definitions", "lexical", "hybrid", "hybrid2", "tfidf", "ms-marco-tinybert", "ms-marco-minilm-l6", "ms-marco-minilm-l12"])]
    pub reranker: String,

    /// Use frequency-based search with stemming and stopword removal (enabled by default)
    #[arg(short = 's', long = "frequency", default_value = "true")]
    pub frequency_search: bool,

    /// Match the whole pattern as one case-insensitive literal, including operators and filters
    #[arg(short = 'e', long = "exact")]
    pub exact: bool,

    /// Maximum number of results to return
    #[arg(long = "max-results")]
    pub max_results: Option<usize>,

    /// Maximum total bytes of code content to return
    #[arg(long = "max-bytes")]
    pub max_bytes: Option<usize>,

    /// Maximum total tokens in code content to return (for AI usage)
    #[arg(long = "max-tokens")]
    pub max_tokens: Option<usize>,

    /// Allow test files and test code blocks in search results
    #[arg(long = "allow-tests")]
    pub allow_tests: bool,

    /// Do not respect .gitignore files and patterns (gitignore is respected by default)
    #[arg(long = "no-gitignore")]
    pub no_gitignore: bool,

    /// Disable merging of adjacent code blocks after ranking (merging enabled by default)
    #[arg(long = "no-merge", default_value = "false")]
    pub no_merge: bool,

    /// Maximum number of lines between code blocks to consider them adjacent for merging (default: 5)
    #[arg(long = "merge-threshold")]
    pub merge_threshold: Option<usize>,

    /// Output only file names and line numbers without full content
    #[arg(long = "dry-run")]
    pub dry_run: bool,

    /// Output format (default: outline)
    /// Use 'json' or 'xml' for machine-readable output
    #[arg(short = 'o', long = "format", default_value = "outline", value_parser = ["terminal", "markdown", "plain", "json", "xml", "color", "outline", "outline-xml"])]
    pub format: String,

    /// Use new to start paging. Copy a printed new:… value to continue a limited outline once, then reuse the returned session ID.
    #[arg(long = "session")]
    pub session: Option<String>,

    /// Timeout in seconds for search operation (default: 30)
    #[arg(long = "timeout", default_value = "30")]
    pub timeout: u64,

    /// Question to guide an optional batch of exact reads for a keyword outline, or BERT reranking
    #[arg(long = "question")]
    pub question: Option<String>,

    /// Resolve a visible member call using a running LSP daemon when possible
    #[arg(long = "lsp")]
    pub lsp: bool,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

impl Args {
    fn add_recovery_hint(error: &mut clap::Error) {
        use clap::{
            error::{ContextKind, ContextValue, ErrorKind},
            CommandFactory,
        };

        let text = |kind| match error.get(kind) {
            Some(ContextValue::String(value)) => value.as_str(),
            _ => "",
        };
        let arg = text(ContextKind::InvalidArg);
        let value = text(ContextKind::InvalidValue);
        let (command, tip) = match (error.kind(), arg, value) {
            (ErrorKind::UnknownArgument, "-p" | "--path", _) => (
                "search",
                "put the path after the pattern, e.g. probe search NAME FILE. \
                 For a basename, use probe search 'NAME filename:FILE.ext' for the implementation \
                 or probe search '+\"NAME\" filename:FILE.ext' for literal uses, without --exact. \
                 For a leading dash put -- before the full pattern, e.g. probe search --exact -- --path",
            ),
            (ErrorKind::UnknownArgument, "--file", _) => (
                "search",
                "pass a known file path after the pattern with probe search NAME FILE. To match a filename at any depth use probe search 'NAME file:**/FILE.ext' without --exact. For the literal pattern use probe search --exact -- --file",
            ),
            (ErrorKind::UnknownArgument, "--filter", _) => (
                "search",
                "use query globs without --exact. Match a filename at any depth with probe search 'NAME file:**/FILE.ext' or a directory with probe search 'NAME file:tests/*' --allow-tests. For the literal pattern use probe search --exact -- --filter",
            ),
            (ErrorKind::UnknownArgument, "--line-numbers", _) => (
                "extract",
                "omit --line-numbers. Use probe extract FILE:LINE --format json for the source and its line range",
            ),
            (ErrorKind::InvalidValue, "--format <FORMAT>", "outline") => (
                "extract",
                "use probe extract FILE:LINE --format plain for source or --format outline-xml for XML",
            ),
            _ => return,
        };

        // Only on a matching error, let Clap identify the subcommand. A command
        // name in argv might instead be an option value or follow `--`.
        let Ok(partial) = Self::command().ignore_errors(true).try_get_matches() else {
            return;
        };
        if partial.subcommand_matches(command).is_none() {
            return;
        }
        // A partial parse can stop before the mode flag. Do not recommend
        // ordinary query filters where they would be treated as source text.
        let mut tip = tip;
        if command == "search" {
            for flag in std::env::args_os().take_while(|arg| arg != "--") {
                let Some(flag) = flag.to_str() else {
                    continue;
                };
                if flag == "--graph" {
                    return;
                }
                if matches!(
                    flag.split('=').next(),
                    Some(
                        "--regex"
                            | "--context"
                            | "--after-context"
                            | "--before-context"
                            | "--per-file"
                            | "--include"
                            | "--glob"
                    )
                ) || ["-A", "-B", "-C", "-g"]
                    .iter()
                    .any(|prefix| flag.starts_with(*prefix))
                {
                    tip = "put paths after the pattern, e.g. probe search NAME src -C 2 --include '*.rs'. Line search takes paths separately and treats query filters as pattern text";
                }
            }
        }
        if arg == "--file" {
            // Clap proposes --files-only and builds its usage around it.
            // That flag would suppress the source the reader asked for.
            error.remove(ContextKind::SuggestedArg);
            error.remove(ContextKind::Usage);
        }
        error.remove(ContextKind::SuggestedValue);
        error.insert(
            ContextKind::Suggested,
            ContextValue::StyledStrs(vec![tip.into()]),
        );
    }

    /// Normalize graph search before applying ordinary search defaults. Validate
    /// explicit flags only, so newly added filters cannot silently be ignored.
    pub fn parse_cli() -> anyhow::Result<Self> {
        use clap::{parser::ValueSource, CommandFactory, FromArgMatches};
        let mut command = Self::command();
        let mut matches = command
            .try_get_matches_from_mut(std::env::args_os())
            .unwrap_or_else(|mut error| {
                Self::add_recovery_hint(&mut error);
                error.exit()
            });
        if let Some(search) = matches.subcommand_matches("search") {
            // Only concrete arguments count here. Clap also sets synthetic
            // argument group IDs when their members are present.
            let invalid = |cmd: &clap::Command, m: &clap::ArgMatches, allowed: &[&str]| {
                cmd.get_arguments().any(|arg| {
                    let id = arg.get_id().as_str();
                    m.value_source(id) == Some(ValueSource::CommandLine) && !allowed.contains(&id)
                })
            };
            if search.get_flag("graph") {
                anyhow::ensure!(
                    !invalid(&command, &matches, &[])
                        && !invalid(
                            command.find_subcommand("search").unwrap(),
                            search,
                            &["pattern", "paths", "graph", "max_tokens", "graph_files", "graph_file"]
                        ),
                    "search --graph takes only a query, one directory or source file, --max-tokens and optional --graph-files or --graph-file after search"
                );
            } else if [
                "regex",
                "context",
                "before_context",
                "after_context",
                "per_file",
            ]
            .iter()
            .any(|id| search.value_source(id) == Some(ValueSource::CommandLine))
            {
                let allowed = [
                    "pattern",
                    "paths",
                    "regex",
                    "context",
                    "before_context",
                    "after_context",
                    "per_file",
                    "include",
                    "max_tokens",
                    "max_bytes",
                    "max_results",
                    "exact",
                    "allow_tests",
                    "language",
                    "ignore",
                    "no_gitignore",
                    "timeout",
                ];
                anyhow::ensure!(
                    !invalid(&command, &matches, &[]) && !invalid(command.find_subcommand("search").unwrap(), search, &allowed),
                    "Line search accepts a pattern, paths, -A/-B/-C, --per-file, limits, language and file options after search. Omit --session and output or ranking flags."
                );
            } else if search.value_source("include") == Some(ValueSource::CommandLine) {
                anyhow::bail!("--include (-g, --glob) requires numbered line search. Add -C 0 for a literal or --regex for a regular expression. For ranked search use a file: filter in the query.");
            }
        }
        let mut args = Self::from_arg_matches_mut(&mut matches).unwrap_or_else(|e| e.exit());
        // Normalize explicit root arguments before applying search-only defaults.
        if let (
            Some(Commands::Extract {
                max_tokens,
                keep_input,
                lsp,
                ..
            }),
            Some(limit),
        ) = (&mut args.command, args.max_tokens)
        {
            if max_tokens.is_some() {
                command
                    .error(
                        clap::error::ErrorKind::ArgumentConflict,
                        "Pass --max-tokens only once for extract.",
                    )
                    .exit();
            }
            // clap checks subcommand conflicts only for flags after "extract".
            if *keep_input || *lsp {
                let flag = if *keep_input { "--keep-input" } else { "--lsp" };
                command
                    .error(
                        clap::error::ErrorKind::ArgumentConflict,
                        format!(
                            "the argument '--max-tokens <MAX_TOKENS>' cannot be used with '{flag}'"
                        ),
                    )
                    .exit();
            }
            *max_tokens = Some(std::num::NonZeroUsize::new(limit).unwrap_or_else(|| {
                command
                    .error(
                        clap::error::ErrorKind::ValueValidation,
                        "extract --max-tokens requires a positive integer.",
                    )
                    .exit()
            }));
        }
        if let Some(Commands::Search {
            graph: true,
            graph_files,
            graph_file,
            pattern,
            paths,
            max_tokens,
            ..
        }) = &mut args.command
        {
            anyhow::ensure!(
                paths.len() == 1,
                "search --graph requires one directory or source file"
            );
            anyhow::ensure!(
                !pattern.split_whitespace().any(|word| word.starts_with("--")),
                "Graph search takes identifiers. For a literal option starting with --, use probe search --exact -- --batch-size."
            );
            anyhow::ensure!(
                !pattern.contains('$'),
                "Graph search does not support names containing $. Omit --graph and its file flags. Keep the $ and the original scope. In a POSIX shell, try probe search '$item load' ."
            );
            anyhow::ensure!(
                pattern.split_whitespace().all(|word| {
                    !matches!(word, "AND" | "OR" | "NOT")
                        && word.starts_with(|c: char| c == '_' || c.is_alphabetic())
                }),
                "To trace connections, use space-separated identifiers, e.g. probe search 'load clear' --graph. For operators, omit --graph, e.g. probe search 'load OR clear'."
            );
            args.command = Some(Commands::Related {
                query: std::mem::take(pattern),
                root: std::mem::take(&mut paths[0]),
                max_tokens: max_tokens.unwrap_or(2000),
                graph_files: *graph_files,
                graph_file: std::mem::take(graph_file),
                after_stdin: false,
                shared_only: false,
            });
        }
        Ok(args)
    }
}

#[derive(clap::Args, Debug, Default)]
pub struct LineArgs {
    /// Search each line with a case-sensitive Rust regex. Use (?i) for case-insensitive matching.
    #[arg(long, conflicts_with = "exact")]
    pub regex: bool,
    /// Include N lines after each match. Without --regex the whole pattern is literal.
    #[arg(short = 'A', long, value_name = "N")]
    pub after_context: Option<usize>,
    /// Include N lines before each literal or --regex match. Combine with -A.
    #[arg(short = 'B', long, value_name = "N")]
    pub before_context: Option<usize>,
    /// Show N lines on each side. Use -C 0 to locate literal occurrences.
    #[arg(short='C',long,value_name="N",conflicts_with_all=["before_context","after_context"])]
    pub context: Option<usize>,
    /// Limit matched lines per file. This selects line search, using a literal unless --regex is set.
    #[arg(long, value_name = "N")]
    pub per_file: Option<usize>,
    /// Filter numbered lines only. Use with -C 0, -A, -B, --per-file or --regex.
    /// Quote the glob, e.g. -g '*.rs'. Prefix with ./ for direct children only.
    /// A name matches at any depth. Paths are relative to each search directory.
    /// Explicit files match by basename. Repeat for alternatives. Use --ignore for exclusions.
    #[arg(short = 'g', long, visible_alias = "glob", value_name = "GLOB")]
    pub include: Vec<String>,
}

impl LineArgs {
    pub fn active(&self) -> bool {
        self.regex
            || self.after_context.is_some()
            || self.before_context.is_some()
            || self.context.is_some()
            || self.per_file.is_some()
    }
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Rank source linking two or more identifiers, without advancing a search session
    Related {
        /// Supply 2–12 distinct space-separated terms. Without --after-stdin,
        /// Type.method or Type::method counts as one term and expands to two
        /// names for ranking. Use at most 12 unique names after expansion.
        query: String,
        /// Project directory or single source file. Directory results use relative paths.
        /// For a file inside the working directory, paths are relative to the working directory.
        /// Files elsewhere use absolute paths. History requires a directory.
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Limit the whole reply, including paths and line numbers (256 to 20000)
        #[arg(long, default_value_t = 2000)]
        max_tokens: usize,
        /// Read a JSON array of earlier text replies on stdin and omit visible lines
        #[arg(long)]
        after_stdin: bool,
        /// Limit additional context to files shown in those replies
        #[arg(long, requires = "after_stdin")]
        shared_only: bool,
        /// List the graph page's paths and matching names without source
        #[arg(long, conflicts_with_all = ["graph_file","after_stdin"])]
        graph_files: bool,
        /// Return only excerpts for this exact path on the graph page. Repeat for more files.
        /// A limit marker applies to the entire graph page.
        #[arg(long, value_name = "PATH", conflicts_with = "after_stdin")]
        graph_file: Vec<String>,
    },
    /// Search code using patterns with intelligent ranking
    ///
    /// Search an unquoted name for its implementation. To see uses across files, run
    /// probe search NAME --exact. To inspect what happens after a known call,
    /// try probe search 'NAME(' . --exact. Include the opening parenthesis only
    /// when it immediately follows the name in source. Use probe extract FILE:LINE
    /// if the deciding branch is missing. To trace behavior across files from likely
    /// identifiers, try probe search 'load retry' . --graph --max-tokens 10000 first.
    /// Use ordinary search for discovery without names, literals and filters.
    /// For likely calls, search 'caller:NAME'. If you know the receiver, use
    /// 'caller:object.method' for same-line calls ending in that spelling.
    /// To check one definition, use 'caller:src/file.py#NAME' from one root for static direct
    /// calls. Use probe extract FILE:LINE to inspect the caller.
    /// For more matches, start with --session new and repeat with the returned ID.
    ///
    /// For independent gaps, use probe extract --bounded-lines --keep-going a.rs:10-40 b.rs:5-20.
    /// Read up to 400 lines per range, stopping at EOF. Check reported omissions.
    /// Omit --keep-going when every target must succeed. Use --exact-lines alone
    /// when even a shortened range would be invalid.
    ///
    /// To locate text before reading a definition, use probe search NAME -C 0.
    /// For context around alternatives, use probe search --regex 'load|save' src -B 2 -A 12.
    /// Line search (-A, -B, -C, --per-file or --regex) uses numbered lines in path order.
    /// Give paths separately. Without --regex the pattern is one case-insensitive literal.
    /// No query filters, ranking or sessions. Read a result with probe extract FILE:LINE.
    /// A colon marks a match and a dash marks context. Default limit 20000 tokens.
    /// If lines are omitted, narrow the paths or raise the limits.
    ///
    /// Keep requested scopes. Use file: only for a known root-relative file.
    /// Use filename: for a basename or dir: for a directory.
    /// - ext:<extension>: Filter by file extension (e.g., "ext:rs")
    /// - file:<pattern> or path:<pattern>: Match a file relative to the search root
    ///   (e.g., "file:src/app.py") or use a glob for a subtree (e.g., "path:src/**/*")
    /// - dir:<pattern>: Search a directory tree (e.g., "dir:src/api") or match
    ///   a directory name anywhere (e.g., "dir:tests")
    /// - filename:<name>: Match a filename anywhere (e.g., "filename:app.py")
    /// - type:<filetype>: Filter by ripgrep file type (e.g., "type:rust")
    /// - lang:<language>: Filter by programming language (e.g., "lang:javascript")
    ///
    /// Example: probe search "function AND ext:rs" ./
    Search {
        /// Connect 2–12 distinct space-separated terms in one directory or file, e.g.
        /// probe search 'Client.load retry' . --graph. Type.method or Type::method
        /// counts as one term. Use at most 12 unique names after expansion.
        /// A file limits the graph to that source. Omit --graph for a single name
        /// or a Boolean query like 'load OR clear'.
        /// Defaults to 2000 tokens.
        /// No session, filters or pagination. Use ordinary search for hyphenated options
        /// and names containing $. In POSIX shells, single-quote the query to preserve $.
        #[arg(long)]
        graph: bool,
        /// List graph paths and matching names without source. Use --graph-file with the same query and budget to read.
        #[arg(long, requires = "graph", conflicts_with = "graph_file")]
        graph_files: bool,
        /// Show only this exact path from the graph page. Repeat for more files.
        /// A limit marker applies to the entire graph page.
        #[arg(long, value_name = "PATH", requires = "graph")]
        graph_file: Vec<String>,

        #[command(flatten)]
        lines: LineArgs,

        /// Words or a Boolean query. For literal alternatives use '".load(" OR ".save("'
        /// without --exact. Slash-delimited regular expressions are unsupported.
        #[arg(value_name = "PATTERN")]
        pattern: String,

        /// Files or directories to search (defaults to current directory)
        #[arg(value_name = "PATH", default_value = ".")]
        paths: Vec<PathBuf>,

        /// Skip AST parsing and just output unique files
        #[arg(short, long = "files-only")]
        files_only: bool,

        /// Custom patterns to ignore (in addition to .gitignore and common patterns)
        #[arg(short, long)]
        ignore: Vec<String>,

        /// Exclude files whose names match query words (filename matching is enabled by default)
        #[arg(short = 'n', long = "exclude-filenames")]
        exclude_filenames: bool,

        /// Ranking strategy: bm25 automatically focuses implementation queries, definitions prefers functions, lexical keeps exploratory results. BERT models (ms-marco-*) require --features bert-reranker
        #[arg(short = 'r', long = "reranker", default_value = "bm25", value_parser = ["bm25", "definitions", "lexical", "hybrid", "hybrid2", "tfidf", "ms-marco-tinybert", "ms-marco-minilm-l6", "ms-marco-minilm-l12"])]
        reranker: String,

        /// Use frequency-based search with stemming and stopword removal (enabled by default)
        #[arg(short = 's', long = "frequency", default_value = "true")]
        frequency_search: bool,

        /// Match the whole pattern as one case-insensitive literal, including operators and filters
        #[arg(short = 'e', long = "exact")]
        exact: bool,

        /// Enforce strict ElasticSearch query syntax (require explicit AND/OR operators and quotes for exact matches)
        #[arg(long = "strict-elastic-syntax")]
        strict_elastic_syntax: bool,

        /// Programming language to limit search to specific file extensions
        #[arg(short = 'l', long = "language", value_parser = [
            "rust", "rs",
            "javascript", "js", "jsx",
            "typescript", "ts", "tsx",
            "python", "py",
            "go",
            "c", "h",
            "cpp", "cc", "cxx", "hpp", "hxx",
            "java",
            "ruby", "rb",
            "php",
            "swift",
            "solidity", "sol",
            "crystal", "cr",
            "haskell", "hs", "lhs",
            "csharp", "cs",
            "yaml", "yml",
            "bash", "sh",
            "qml"
        ])]
        language: Option<String>,

        /// Maximum number of results to return
        #[arg(long = "max-results")]
        max_results: Option<usize>,

        /// Maximum total bytes of code content to return
        #[arg(long = "max-bytes")]
        max_bytes: Option<usize>,

        /// Maximum source tokens. Without explicit limits, outlines containing
        /// lexical matches stop at 20000 source tokens after ranking.
        #[arg(long = "max-tokens")]
        max_tokens: Option<usize>,

        /// Allow test files and test code blocks in search results
        #[arg(long = "allow-tests")]
        allow_tests: bool,

        /// Do not respect .gitignore files and patterns (gitignore is respected by default)
        #[arg(long = "no-gitignore")]
        no_gitignore: bool,

        /// Disable merging of adjacent code blocks after ranking (merging enabled by default)
        #[arg(long = "no-merge", default_value = "false")]
        no_merge: bool,

        /// Maximum number of lines between code blocks to consider them adjacent for merging (default: 5)
        #[arg(long = "merge-threshold")]
        merge_threshold: Option<usize>,

        /// Output only file names and line numbers without full content
        #[arg(long = "dry-run")]
        dry_run: bool,

        /// Output format (default: outline)
        /// Use 'json' or 'xml' for machine-readable output with structured data
        #[arg(short = 'o', long = "format", default_value = "outline", value_parser = ["terminal", "markdown", "plain", "json", "xml", "color", "outline", "outline-xml"])]
        format: String,

        /// Use new to start paging. Copy a printed new:… value to continue a limited outline once, then reuse the returned session ID.
        #[arg(long = "session")]
        session: Option<String>,

        /// Timeout in seconds for search operation (default: 30)
        #[arg(long = "timeout")]
        timeout: Option<u64>,

        /// Question to guide an optional batch of exact reads for a keyword outline, or BERT reranking
        #[arg(long = "question")]
        question: Option<String>,

        /// Resolve a visible member call using a running LSP daemon when possible
        #[arg(long = "lsp")]
        lsp: bool,
    },

    /// Extract code blocks from files
    ///
    /// Read a whole file, a definition (file.rs#symbol), or the enclosing block at file.rs:10.
    /// For independent ranges, use probe extract --bounded-lines --keep-going a.rs:10-40 b.rs:5-20.
    /// Request up to 400 lines per range and check reported omissions.
    /// Omit --keep-going when every target must succeed. Use --exact-lines alone
    /// when even a shortened range at EOF would be invalid.
    Extract {
        /// Files to extract from (can include line numbers with colon, e.g., file.rs:10, or symbol names with hash, e.g., file.rs#function_name)
        #[arg(value_name = "FILES")]
        files: Vec<String>,

        /// Follow a name at FILE:LINE to its local declaration using an active LSP daemon.
        /// Use FILE:LINE:COLUMN for repeated names (1-based UTF-16).
        /// Returns numbered source or JSON. Oversize declarations get a marked
        /// preview. The default source budget is 5000 tokens.
        /// Find a call with probe search '"client.send(msg)"' first.
        /// Then try probe extract --definition send src/client.ts:42
        #[arg(long, value_name = "NAME", conflicts_with_all = [
            "exact_lines", "bounded_lines", "diff", "from_clipboard", "input_file",
            "to_clipboard", "dry_run", "keep_input", "prompt", "instructions", "lsp",
            "include_stdlib", "no_gitignore", "context_lines"
        ])]
        definition: Option<String>,

        /// Custom patterns to ignore (in addition to .gitignore and common patterns)
        #[arg(short, long)]
        ignore: Vec<String>,

        /// Do not respect .gitignore files and patterns (gitignore is respected by default)
        #[arg(long = "no-gitignore")]
        no_gitignore: bool,

        /// Read file:start-end literally, up to 400 lines and 256 KiB per target.
        #[arg(long, conflicts_with_all = ["diff", "from_clipboard", "input_file"])]
        exact_lines: bool,

        /// Read file:start-end through end or EOF. Start must exist. Up to 400 lines and 256 KiB per target.
        #[arg(long, conflicts_with_all = ["exact_lines", "diff", "from_clipboard", "input_file"])]
        bounded_lines: bool,

        /// With --bounded-lines, report missing files and return the other ranges.
        /// At least one range must succeed. All other errors still fail the batch.
        #[arg(long, requires = "bounded_lines", conflicts_with_all = ["exact_lines", "diff", "from_clipboard", "input_file"])]
        skip_missing: bool,

        /// With --bounded-lines, keep valid ranges when files are missing, starts are past
        /// EOF or requests exceed 400 lines. Report omissions by target number. At least
        /// one target must succeed. Malformed ranges, filters and read errors still fail.
        #[arg(long, requires = "bounded_lines", conflicts_with_all = ["skip_missing", "exact_lines", "diff", "from_clipboard", "input_file"])]
        keep_going: bool,

        /// Maximum source tokens across all returned blocks, excluding metadata and prompts.
        /// Fails without returning source if the batch exceeds the limit. Never trims a range.
        /// Very long lines may require a conservative byte bound. Dry runs return no source.
        /// Incompatible with --keep-input, --lsp and --format outline-diff.
        #[arg(long, conflicts_with_all = ["keep_input", "lsp"])]
        max_tokens: Option<std::num::NonZeroUsize>,

        /// Number of context lines to include before and after the extracted block
        #[arg(short = 'c', long = "context", default_value = "0")]
        context_lines: usize,

        /// Output format (default: color)
        /// Use 'json' or 'xml' for machine-readable output with structured data
        /// Use 'outline-diff' for semantically enhanced git diff output
        #[arg(short = 'o', long = "format", default_value = "color", value_parser = ["markdown", "plain", "json", "xml", "color", "outline-xml", "outline-diff"])]
        format: String,

        /// Read input from clipboard instead of files
        #[arg(short = 'f', long = "from-clipboard")]
        from_clipboard: bool,
        /// Read input from a file (treats file content like stdin or clipboard)
        #[arg(short = 'F', long = "input-file")]
        input_file: Option<String>,

        /// Write output to clipboard
        #[arg(short = 't', long = "to-clipboard")]
        to_clipboard: bool,

        /// Preview source ranges and matching symbols without returning source code
        #[arg(long = "dry-run")]
        dry_run: bool,

        /// Parse input as git diff format
        #[arg(long = "diff")]
        diff: bool,

        /// Allow test files and test code blocks in extraction results
        #[arg(long = "allow-tests")]
        allow_tests: bool,

        /// Keep and display the original, unstructured input content
        #[arg(short = 'k', long = "keep-input")]
        keep_input: bool,

        /// System prompt template for LLM models (engineer, architect, code-review, code-review-template, or path to file)
        #[arg(long = "prompt")]
        prompt: Option<String>,

        /// User instructions for LLM models
        #[arg(long = "instructions")]
        instructions: Option<String>,

        /// Enable LSP integration for call hierarchy and reference graphs
        #[arg(long = "lsp")]
        lsp: bool,

        /// Include standard library references in LSP results (when using --lsp flag)
        #[arg(long = "include-stdlib")]
        include_stdlib: bool,
    },

    /// List symbols (functions, structs, classes, constants, etc.) in files
    ///
    /// This command provides a table-of-contents view of a file's symbols using tree-sitter
    /// AST parsing. It shows functions, structs, classes, constants, type aliases, and other
    /// definitions with their line numbers and nesting (e.g., methods inside impl blocks).
    Symbols {
        /// Files to list symbols from
        #[arg(value_name = "FILES")]
        files: Vec<String>,

        /// Output format (default: text)
        #[arg(short = 'o', long = "format", default_value = "text", value_parser = ["text", "json"])]
        format: String,

        /// Include test functions/methods
        #[arg(long = "allow-tests")]
        allow_tests: bool,

        /// Restore strict AST-only behavior for unsupported extensions
        #[arg(long = "strict")]
        strict: bool,

        /// Treat the given extension as plain text (repeatable, with or without leading dot)
        #[arg(long = "text-extension", value_name = "EXT")]
        text_extensions: Vec<String>,
    },

    /// Search code using AST patterns for precise structural matching
    ///
    /// This command uses ast-grep to search for structural patterns in code.
    /// It allows for more precise code searching based on the Abstract Syntax Tree,
    /// which is particularly useful for finding specific code structures regardless
    /// of variable names or formatting. This is more powerful than regex for
    /// certain types of code searches.
    Query {
        /// AST pattern to search for (e.g., "fn $NAME() { $$$BODY }")
        #[arg(value_name = "PATTERN")]
        pattern: String,

        /// Files or directories to search (defaults to current directory)
        #[arg(value_name = "PATH", default_value = ".")]
        path: PathBuf,

        /// Programming language to use for parsing (auto-detected if not specified)
        #[arg(short = 'l', long = "language", value_parser = [
            "rust", "rs",
            "javascript", "js", "jsx",
            "typescript", "ts", "tsx",
            "python", "py",
            "go",
            "c", "h",
            "cpp", "cc", "cxx", "hpp", "hxx",
            "java",
            "ruby", "rb",
            "php",
            "swift",
            "solidity", "sol",
            "crystal", "cr",
            "haskell", "hs", "lhs",
            "csharp", "cs",
            "yaml", "yml",
            "bash", "sh",
            "qml"
        ])]
        language: Option<String>,

        /// Custom patterns to ignore (in addition to .gitignore and common patterns)
        #[arg(short, long)]
        ignore: Vec<String>,

        /// Allow test files in search results
        #[arg(long = "allow-tests")]
        allow_tests: bool,

        /// Do not respect .gitignore files and patterns (gitignore is respected by default)
        #[arg(long = "no-gitignore")]
        no_gitignore: bool,

        /// Maximum number of results to return
        #[arg(long = "max-results")]
        max_results: Option<usize>,

        /// Include owning source-block context in JSON output
        #[arg(long = "with-context", alias = "owner-context")]
        with_context: bool,

        /// Restore strict AST-only behavior for unsupported extensions
        #[arg(long = "strict")]
        strict: bool,

        /// Treat the given extension as plain text (repeatable, with or without leading dot)
        #[arg(long = "text-extension", value_name = "EXT")]
        text_extensions: Vec<String>,

        /// Output format (default: color)
        /// Use 'json' or 'xml' for machine-readable output with structured data
        #[arg(short = 'o', long = "format", default_value = "color", value_parser = ["markdown", "plain", "json", "xml", "color", "outline-xml"])]
        format: String,
    },

    /// Run performance benchmarks
    ///
    /// This command runs comprehensive performance benchmarks using the Criterion framework.
    /// It tests various aspects of the search engine including search patterns, result limits,
    /// different options, timing infrastructure, and language parsing performance.
    /// Results are saved to the target/criterion directory.
    Benchmark {
        /// Specific benchmark to run (default: all)
        #[arg(long = "bench", value_parser = ["all", "search", "timing", "parsing"])]
        bench: Option<String>,

        /// Number of iterations for each benchmark (default: auto)
        #[arg(long = "sample-size")]
        sample_size: Option<usize>,

        /// Benchmark output format
        #[arg(long = "format", default_value = "pretty", value_parser = ["pretty", "json", "csv"])]
        format: String,

        /// Save benchmark results to file
        #[arg(long = "output")]
        output: Option<String>,

        /// Compare with previous benchmark results
        #[arg(long = "compare")]
        compare: bool,

        /// Baseline to compare against
        #[arg(long = "baseline")]
        baseline: Option<String>,

        /// Run only fast benchmarks (shorter duration)
        #[arg(long = "fast")]
        fast: bool,
    },

    /// Search for patterns in files (ripgrep-style output)
    ///
    /// This command provides grep/ripgrep-compatible output format.
    /// It searches for regex patterns in files and displays results in the classic
    /// grep format: filename:line_number:matching_line
    ///
    /// Unlike the 'search' command which uses AST parsing and semantic ranking,
    /// this command performs simple line-based pattern matching with fast output.
    Grep {
        /// Pattern to search for (regex supported)
        #[arg(value_name = "PATTERN")]
        pattern: String,

        /// Files or directories to search (defaults to current directory)
        #[arg(value_name = "PATH", default_value = ".")]
        paths: Vec<PathBuf>,

        /// Case-insensitive search
        #[arg(short = 'i', long = "ignore-case")]
        ignore_case: bool,

        /// Show line numbers (enabled by default)
        #[arg(short = 'n', long = "line-number", default_value = "true")]
        line_number: bool,

        /// Count matching lines per file instead of showing matches
        #[arg(short = 'c', long = "count")]
        count: bool,

        /// Show only filenames with matches
        #[arg(short = 'l', long = "files-with-matches")]
        files_with_matches: bool,

        /// Show only filenames without matches
        #[arg(short = 'L', long = "files-without-match")]
        files_without_match: bool,

        /// Invert match (show non-matching lines)
        #[arg(short = 'v', long = "invert-match")]
        invert_match: bool,

        /// Show NUM lines before each match
        #[arg(short = 'B', long = "before-context", value_name = "NUM")]
        before_context: Option<usize>,

        /// Show NUM lines after each match
        #[arg(short = 'A', long = "after-context", value_name = "NUM")]
        after_context: Option<usize>,

        /// Show NUM lines before and after each match
        #[arg(short = 'C', long = "context", value_name = "NUM")]
        context: Option<usize>,

        /// Custom patterns to ignore (in addition to .gitignore)
        #[arg(long = "ignore")]
        ignore: Vec<String>,

        /// Do not respect .gitignore files
        #[arg(long = "no-gitignore")]
        no_gitignore: bool,

        /// Enable colored output
        #[arg(long = "color", value_parser = ["auto", "always", "never"], default_value = "auto")]
        color: String,

        /// Maximum number of matches to show
        #[arg(short = 'm', long = "max-count")]
        max_count: Option<usize>,
    },

    /// Manage LSP daemon and language servers
    ///
    /// This command provides tools for managing the LSP daemon that powers
    /// call hierarchy and reference graph features. Use it to check daemon status,
    /// restart servers, or troubleshoot LSP integration issues.
    Lsp {
        #[command(subcommand)]
        subcommand: LspSubcommands,
    },

    /// Manage probe configuration
    ///
    /// This command provides tools for managing probe's configuration settings.
    /// Use it to view the current configuration, validate config files, or
    /// see what environment variables and config file settings are in effect.
    Config {
        #[command(subcommand)]
        subcommand: ConfigSubcommands,
    },
}

#[derive(Subcommand, Debug)]
pub enum ConfigSubcommands {
    /// Show the current effective configuration
    Show {
        /// Output format
        #[arg(short = 'o', long = "format", default_value = "json", value_parser = ["json", "env"])]
        format: String,
    },

    /// Validate the configuration file
    Validate {
        /// Path to config file to validate (defaults to ~/.config/probe/config.json)
        #[arg(short = 'f', long = "file")]
        file: Option<String>,
    },

    /// Set a configuration value
    Set {
        /// Configuration key in dot notation (e.g., "search.max_results", "lsp.enable_lsp")
        key: String,

        /// Value to set (will be parsed based on the key type)
        value: String,

        /// Configuration scope
        #[arg(short = 's', long = "scope", default_value = "user", value_parser = ["user", "project", "local"])]
        scope: String,

        /// Force creation of config file if it doesn't exist
        #[arg(short = 'f', long = "force")]
        force: bool,
    },

    /// Get a specific configuration value
    Get {
        /// Configuration key in dot notation (e.g., "search.max_results", "lsp.enable_lsp")
        key: String,

        /// Show the source of the configuration value
        #[arg(long = "show-source")]
        show_source: bool,
    },

    /// Reset configuration to defaults
    Reset {
        /// Configuration scope to reset
        #[arg(short = 's', long = "scope", default_value = "user", value_parser = ["user", "project", "local", "all"])]
        scope: String,

        /// Force reset without confirmation
        #[arg(short = 'f', long = "force")]
        force: bool,
    },
}

#[cfg(test)]
mod search_args_tests {
    use super::*;

    #[test]
    fn search_timeout_distinguishes_thirty_seconds_from_an_omitted_option() {
        for extra in [vec![], vec!["-C0"]] {
            for seconds in [None, Some(30u64), Some(5)] {
                let mut args = vec!["probe", "search", "term"];
                args.extend(extra.iter().copied());
                let value = seconds.unwrap_or_default().to_string();
                if seconds.is_some() {
                    args.extend(["--timeout", &value]);
                }
                let parsed = Args::try_parse_from(args).unwrap();
                let Some(Commands::Search { timeout, .. }) = parsed.command else {
                    panic!("expected search");
                };
                assert_eq!(timeout, seconds);
            }
        }
    }
}
