// Structure to hold both limited search results and skipped files
#[derive(Debug)]
pub struct LimitedSearchResults {
    pub results: Vec<SearchResult>,
    pub skipped_files: Vec<SearchResult>,
    pub limits_applied: Option<SearchLimits>,
    pub cached_blocks_skipped: Option<usize>,
    pub files_skipped_early_termination: Option<usize>,
}

// Structure to track which limits were applied
#[derive(Debug)]
pub struct SearchLimits {
    pub max_results: Option<usize>,
    pub max_bytes: Option<usize>,
    pub max_tokens: Option<usize>,

    #[allow(dead_code)]
    pub total_bytes: usize,
    #[allow(dead_code)]
    pub total_tokens: usize,
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub struct ParentContext {
    pub node_type: String,
    pub start_line: usize,
    pub end_line: usize,
    pub context_line: String, // The actual line of code for context
    pub preceding_comments: Vec<(usize, usize, String)>, // Comments that precede this context node: (start_line, end_line, text)
}

/// The role of a block in a definition-oriented search. Ordinary matches have no role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextRole {
    Primary,
    /// A long primary implementation. Outline renderers select relevant statements.
    Focused,
    /// A ranked match whose requested owner could not be established.
    Candidate,
    /// A compact candidate retains the same line mapping as a focused result.
    CandidateOutline,
    Support,
    /// Independent evidence from a file already shown. No resolved call implied.
    Related,
    Alternative,
}

/// An AST call resolved to this supporting declaration. Locations are
/// one-based and refer to the caller's source, never an outline offset.
#[derive(Debug, Clone)]
pub struct CallSite {
    pub file: String,
    pub line: usize,
    /// An optional exact range in the callee lost during compaction.
    pub omitted_decision: Option<(usize, usize)>,
}

impl CallSite {
    pub fn at(file: &std::path::Path, line: usize) -> Box<Self> {
        Box::new(Self {
            file: file.to_string_lossy().into_owned(),
            line,
            omitted_decision: None,
        })
    }
}

/// Optional next read for evidence missing from this result. All coordinates
/// are one-based, and the target range is inclusive.
#[derive(Debug, Clone)]
pub enum DeferredRead {
    /// A matching declaration outside the displayed source, with no call claim.
    Candidate {
        /// Exactly two complementary ranges can be requested in one extract.
        paired: bool,
        reason: &'static str,
        target: String,
        symbol: String,
        range: (usize, usize),
    },
    Call {
        line: usize,
        target: String,
        symbol: String,
        range: (usize, usize),
    },
    /// A visible call and a requested same-file name, without claiming resolution.
    Named {
        line: usize,
        symbol: String,
        range: (usize, usize),
    },
    /// Hidden parts of a single compacted definition, in source order.
    Omitted {
        symbol: String,
        ranges: Vec<(usize, usize)>,
    },
}

/// Static evidence for a qualified method search. Only verified local
/// inheritance paths and the names of missing bases are exposed.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OwnerResolution {
    Inherited { chain: Vec<String> },
    UnresolvedBase { owner: String, base: String },
}

#[derive(Debug, Clone, Default)]
pub struct SearchResult {
    pub owner_resolution: Option<Box<OwnerResolution>>,
    pub deferred_reads: Box<[DeferredRead]>,
    pub call_site: Option<Box<CallSite>>,
    pub context_role: Option<ContextRole>,
    pub file: String,
    pub lines: (usize, usize),
    pub node_type: String,
    pub code: String,
    // Symbol signature (when symbols flag is used)
    pub symbol_signature: Option<String>,
    // Indicates if this result was found by filename matching
    pub matched_by_filename: Option<bool>,
    // Ranking information
    pub rank: Option<usize>,
    // Combined score from the ranking algorithm
    pub score: Option<f64>,
    // Individual TF-IDF score
    pub tfidf_score: Option<f64>,
    // Individual BM25 score
    pub bm25_score: Option<f64>,
    // TF-IDF rank (1 is most relevant)
    pub tfidf_rank: Option<usize>,
    // BM25 rank (1 is most relevant)
    pub bm25_rank: Option<usize>,
    // New score incorporating file and block metrics
    pub new_score: Option<f64>,
    // Hybrid2 rank (1 is most relevant)
    pub hybrid2_rank: Option<usize>,
    // Separate rank for combined score (useful when using different rerankers)
    pub combined_score_rank: Option<usize>,
    // Number of distinct search terms matched in the file
    pub file_unique_terms: Option<usize>,
    // Total count of matches across the file (content + filename matches)
    pub file_total_matches: Option<usize>,
    // Rank of the file based on total matches
    pub file_match_rank: Option<usize>,
    // Number of unique search terms matched in the block
    pub block_unique_terms: Option<usize>,
    // Total frequency of term matches in the block
    pub block_total_matches: Option<usize>,
    // Identifier for the parent file (used for block merging)
    pub parent_file_id: Option<String>,
    // Identifier for the individual block within a file (used for block merging)
    #[allow(dead_code)]
    pub block_id: Option<usize>,
    // The actual keywords that matched in this result
    pub matched_keywords: Option<Vec<String>>,
    // The exact line numbers (relative to result start) that contain matches
    pub matched_lines: Option<Vec<usize>>,
    /// Tokenized version of the code block with filename prepended
    #[allow(dead_code)]
    pub tokenized_content: Option<Vec<String>>,
    /// LSP-enhanced symbol information (call hierarchy, references, etc.)
    pub lsp_info: Option<serde_json::Value>,
    // Parent context chain for enhanced outline display
    pub parent_context: Option<Vec<ParentContext>>,
}

// Structure to hold node information for merging
#[derive(Debug, PartialEq, Eq, Clone)]
pub struct CodeBlock {
    pub start_row: usize,
    pub end_row: usize,
    pub start_byte: usize,
    pub end_byte: usize,
    pub node_type: String,
    // Parent node information
    pub parent_node_type: Option<String>,
    pub parent_start_row: Option<usize>,
    pub parent_end_row: Option<usize>,
    // Full parent context chain for better outline display
    pub parent_context: Option<Vec<ParentContext>>,
}
