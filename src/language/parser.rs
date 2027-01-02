use anyhow::{Context, Result};
use dashmap::DashMap;
use once_cell::sync::Lazy;
use std::collections::{HashMap, HashSet};
use tree_sitter::{Node, Parser as TSParser};

use probe_code::language::factory::get_language_impl;
use probe_code::language::language_trait::LanguageImpl;
use probe_code::language::tree_cache;
use probe_code::models::CodeBlock;

/// Node type priority for deterministic selection when multiple important types match same content
/// Higher index = higher priority (more specific types should win)
const NODE_TYPE_PRIORITY: &[&str] = &[
    "compilation_unit", // Lowest priority - most general
    "function_declaration",
    "method_declaration",
    "function_item",
    "impl_item",
    "type_declaration",
    "struct_item",
    "class",             // Class keyword node should have high priority
    "class_declaration", // Class declarations should have high priority
    "global_attribute",  // Highest priority - most specific
];

/// Select the highest priority node type from a list of candidates
/// This ensures deterministic behavior when multiple important node types match the same content
#[allow(dead_code)]
fn select_priority_node_type<'a>(node_types: &'a [&'a str]) -> &'a str {
    // Find the node type with the highest priority (rightmost in the array)
    let mut best_priority = -1;
    let mut best_type = *node_types.first().unwrap_or(&"unknown");

    for &node_type in node_types {
        if let Some(priority) = NODE_TYPE_PRIORITY.iter().position(|&t| t == node_type) {
            if priority as i32 > best_priority {
                best_priority = priority as i32;
                best_type = node_type;
            }
        }
    }

    // If no priority found, use lexicographic ordering for complete determinism
    if best_priority == -1 {
        node_types.iter().min().unwrap_or(&"unknown")
    } else {
        best_type
    }
}

// Define a static cache for sparse line maps
static LINE_MAP_CACHE: Lazy<DashMap<String, SparseLineMap>> = Lazy::new(DashMap::new);

/// Sparse line map that only stores mappings for lines that are actually needed
/// This dramatically reduces memory usage and construction time compared to dense Vec approach
#[derive(Clone, Debug)]
#[allow(dead_code)]
struct SparseLineMap {
    /// Only stores mappings for lines that have been processed
    mappings: HashMap<usize, CachedNodeInfo>,
    /// Track which line ranges have been populated to avoid redundant work
    populated_ranges: Vec<(usize, usize)>,
    /// Base offset used when this sparse map was created (for cache key consistency)
    base_offset: usize,
}

impl SparseLineMap {
    fn new(base_offset: usize) -> Self {
        Self {
            mappings: HashMap::new(),
            populated_ranges: Vec::new(),
            base_offset,
        }
    }

    /// Insert a mapping for a specific line
    fn insert(&mut self, line: usize, info: CachedNodeInfo) {
        self.mappings.insert(line, info);
    }

    /// Get mapping for a specific line
    fn get(&self, line: usize) -> Option<&CachedNodeInfo> {
        self.mappings.get(&line)
    }

    /// Mark a range as populated
    fn mark_populated(&mut self, start: usize, end: usize) {
        self.populated_ranges.push((start, end));
    }

    /// Check if a line is within any populated range
    fn is_populated(&self, line: usize) -> bool {
        // build_sparse_line_map records disjoint ranges in ascending order.
        let i = self
            .populated_ranges
            .partition_point(|&(_, end)| end < line);
        self.populated_ranges
            .get(i)
            .is_some_and(|&(start, _)| start <= line)
    }

    /// Get total number of mappings stored
    fn len(&self) -> usize {
        self.mappings.len()
    }
}

/// Calculate a deterministic hash of the content for cache validation
///
/// This uses a fast, deterministic hash function to ensure consistent cache keys
/// across program runs, fixing the inconsistent search results issue caused by
/// DefaultHasher's non-deterministic behavior.
///
/// The hash function is based on FNV-1a algorithm which is fast and provides
/// good distribution while being deterministic.
fn calculate_content_hash(content: &str) -> u64 {
    // FNV-1a hash algorithm - fast and deterministic
    // Constants for 64-bit FNV-1a
    const FNV_OFFSET_BASIS: u64 = 14695981039346656037;
    const FNV_PRIME: u64 = 1099511628211;

    let mut hash = FNV_OFFSET_BASIS;
    for byte in content.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// Tree-sitter ends are exclusive. A node ending at column zero does
/// not cover the next line, even if that line is past EOF. Keep empty
/// nodes on their own row. Both line maps and cached spans use inclusive rows.
pub(crate) fn inclusive_end_row(node: Node<'_>) -> usize {
    let end = node.end_position();
    if end.column == 0 && end.row > node.start_position().row {
        end.row - 1
    } else {
        end.row
    }
}

/// Keep the raw span for choosing between overlapping nodes. For example,
/// a file that includes a trailing newline is wider than its only declaration,
/// even when both cover the same physical lines.
fn node_specificity(node: Node<'_>, start_row: usize) -> usize {
    let rows = node.end_position().row.saturating_sub(start_row) + 1;
    let bytes = node.end_byte().saturating_sub(node.start_byte());
    rows * 1000 + bytes / 100
}

/// A version of NodeInfo without lifetimes for caching
#[derive(Clone, Debug)]
struct CachedNodeInfo {
    // Original node info
    start_byte: usize,
    end_byte: usize,
    start_row: usize,
    end_row: usize,
    node_kind: String,
    is_comment: bool,
    is_test: bool,                     // Test status of the original node
    original_node_is_acceptable: bool, // Was the original node an acceptable parent type?
    // Context node info (if any)
    context_node_bytes: Option<(usize, usize)>,
    context_node_rows: Option<(usize, usize)>,
    context_node_kind: Option<String>,
    context_node_is_test: Option<bool>, // Test status of the context node (if any)
    specificity: usize,
    // Parent function info (if applicable)
    parent_node_type: Option<String>,
    parent_start_row: Option<usize>,
    parent_end_row: Option<usize>,
    // Representative node info - REMOVED (unused)
    // representative_start_byte: usize,
    // representative_end_byte: usize,
    // representative_start_row: usize,
    // representative_end_row: usize,
    // representative_node_kind: String,
    // is_merged_comment: bool, // Flag if this represents a merged comment+context block - REMOVED (unused)
}

impl CachedNodeInfo {
    /// Create a CachedNodeInfo from a NodeInfo and determine the representative node
    fn from_node_info(
        info: &NodeInfo<'_>,
        language_impl: &dyn LanguageImpl,
        context_test: Option<bool>,
        allow_tests: bool,
    ) -> Self {
        let mut rep_node = info.node;
        if (info.is_comment || !info.is_test) && !allow_tests && context_test == Some(false) {
            if let Some(ctx) = info.context_node {
                rep_node = ctx;
            }
        }

        // Get parent function info if applicable (e.g., for struct_type nodes)
        let parent_info = if rep_node.kind() == "struct_type" {
            language_impl
                .find_parent_function(rep_node)
                .map(|parent_node| {
                    let parent_type = parent_node.kind().to_string();
                    let parent_start = parent_node.start_position().row;
                    let parent_end = inclusive_end_row(parent_node);
                    (parent_type, parent_start, parent_end)
                })
        } else {
            None
        };

        // Check if original node is acceptable
        let original_acceptable = language_impl.is_acceptable_parent(&info.node);

        CachedNodeInfo {
            // Original node details
            start_byte: info.node.start_byte(),
            end_byte: info.node.end_byte(),
            start_row: info.node.start_position().row,
            end_row: inclusive_end_row(info.node),
            node_kind: info.node.kind().to_string(),
            is_comment: info.is_comment,
            is_test: info.is_test, // Original node test status
            original_node_is_acceptable: original_acceptable,
            // Context node details
            context_node_bytes: info.context_node.map(|n| (n.start_byte(), n.end_byte())),
            context_node_rows: info
                .context_node
                .map(|n| (n.start_position().row, inclusive_end_row(n))),
            context_node_kind: info.context_node.map(|n| n.kind().to_string()),
            context_node_is_test: context_test, // Context node test status
            specificity: info.specificity,
            // Parent function info
            parent_node_type: parent_info.as_ref().map(|(t, _, _)| t.clone()),
            parent_start_row: parent_info.as_ref().map(|(_, s, _)| *s),
            parent_end_row: parent_info.as_ref().map(|(_, _, e)| *e),
            // Representative node details - REMOVED (unused)
            // representative_start_byte: rep_node.start_byte(),
            // representative_end_byte: rep_node.end_byte(),
            // representative_start_row: rep_node.start_position().row,
            // representative_end_row: rep_node.end_position().row,
            // representative_node_kind: rep_node.kind().to_string(),
            // is_merged_comment: is_merged,
        }
    }
}

/// Structure to hold node information for a specific line
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct NodeInfo<'a> {
    node: Node<'a>,
    is_comment: bool,
    context_node: Option<Node<'a>>, // Represents the nearest acceptable ancestor if node itself isn't one
    is_test: bool,
    specificity: usize,
}

/// Helper function to determine if we should update the line map for a given line
#[allow(dead_code)]
fn should_update_line_map<'a>(
    line_map: &[Option<NodeInfo<'a>>],
    line: usize,
    node: Node<'a>,
    is_comment: bool,
    context_node: Option<Node<'a>>,
    specificity: usize,
) -> bool {
    match &line_map[line] {
        None => true, // No existing node, always update
        Some(current) => {
            // Special case: If current node is a comment with context, and new node is the context,
            // don't replace it (preserve the comment+context relationship)
            if current.is_comment && current.context_node.is_some() {
                if let Some(ctx) = current.context_node {
                    if ctx.id() == node.id() {
                        return false;
                    }
                }
            }

            // Special case: If new node is a comment with context, and current node is the context,
            // replace it (comment with context is more specific)
            if is_comment && context_node.is_some() {
                if let Some(ctx) = context_node {
                    if ctx.id() == current.node.id() {
                        return true;
                    }
                }
            }

            // Otherwise use specificity to decide
            specificity < current.specificity
        }
    }
}

/// Find first acceptable node in a subtree
fn find_acceptable_child<'a>(node: Node<'a>, language_impl: &dyn LanguageImpl) -> Option<Node<'a>> {
    // Walk descendants in preorder. A comment can precede a deeply
    // nested expression, even when the selected rows themselves are flat.
    let mut cursor = node.walk();
    if !cursor.goto_first_child() {
        return None;
    }
    loop {
        let child = cursor.node();
        if language_impl.is_acceptable_parent(&child) {
            return Some(child);
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() || cursor.node() == node {
                return None;
            }
        }
    }
}

fn is_comment(node: Node<'_>) -> bool {
    matches!(
        node.kind(),
        "comment" | "line_comment" | "block_comment" | "doc_comment" | "//"
    )
}

fn acceptable_context<'tree>(
    node: Node<'tree>,
    language: &dyn LanguageImpl,
) -> Option<Node<'tree>> {
    if language.is_acceptable_parent(&node) {
        Some(node)
    } else {
        find_acceptable_child(node, language)
    }
}

/// Child traversal visits comments in source order. Reuse the first eligible
/// declaration to their right until traversal reaches it. An exhausted scan
/// stays exhausted, even for flat error trees with thousands of siblings.
/// Tree-sitter's next_sibling() can walk from the parent for every lookup.
struct CommentContexts<'nodes, 'tree> {
    children: &'nodes [Node<'tree>],
    parent: Node<'tree>,
    ancestor: Option<Node<'tree>>,
    next: usize,
    target: Option<Node<'tree>>,
}

impl<'nodes, 'tree> CommentContexts<'nodes, 'tree> {
    fn new(
        children: &'nodes [Node<'tree>],
        parent: Node<'tree>,
        ancestor: Option<Node<'tree>>,
    ) -> Self {
        Self {
            children,
            parent,
            ancestor,
            next: 0,
            target: None,
        }
    }

    fn for_comment(&mut self, index: usize, language: &dyn LanguageImpl) -> Option<Node<'tree>> {
        // Prefer the first following non-comment sibling or its first
        // acceptable descendant. Skip intervening annotations and punctuation.
        if self.next <= index {
            self.next = index + 1;
            self.target = None;
            while let Some(&candidate) = self.children.get(self.next) {
                if !is_comment(candidate) {
                    self.target = acceptable_context(candidate, language);
                    if self.target.is_some() {
                        break;
                    }
                }
                self.next += 1;
            }
        }
        if self.target.is_some() {
            return self.target;
        }

        // Only a trailing comment may attach to the preceding sibling.
        let immediate = self.children.get(index + 1).copied();
        if immediate.is_none() && index > 0 {
            if let Some(previous) = acceptable_context(self.children[index - 1], language) {
                return Some(previous);
            }
        }
        // The traversal already carries the nearest acceptable ancestor.
        // As a last resort inspect the immediate sibling or the parent's next.
        self.ancestor.or_else(|| {
            immediate
                .or_else(|| self.parent.next_sibling())
                .and_then(|node| acceptable_context(node, language))
        })
    }
}

/// Map only the requested rows. Traversal still sees ancestors and all siblings
/// for comment attachment, even when their own rows are outside the map.
#[allow(clippy::too_many_arguments)]
fn build_sparse_line_map<'a>(
    root_node: Node<'a>,
    line_numbers: &HashSet<usize>,
    language_impl: &dyn LanguageImpl,
    content: &[u8],
    allow_tests: bool,
    debug_mode: bool,
    extract_functions: bool,
) -> SparseLineMap {
    // The lookup and cache coverage checks use zero-based rows.
    let mut rows: Vec<_> = line_numbers
        .iter()
        .map(|line| line.saturating_sub(1))
        .collect();
    rows.sort_unstable();
    let mut target_ranges: Vec<(usize, usize)> = Vec::new();
    for row in rows {
        match target_ranges.last_mut() {
            Some((_, end)) if row <= *end + 1 => *end = row,
            _ => target_ranges.push((row, row)),
        }
    }

    let base_offset = target_ranges.first().map(|(start, _)| *start).unwrap_or(0);
    let mut sparse_map = SparseLineMap::new(base_offset);

    if debug_mode {
        eprintln!(
            "DEBUG: SPARSE OPTIMIZATION - Target ranges: {target_ranges:?}, base_offset: {base_offset}"
        );
    }

    // Process only nodes that intersect with target ranges
    process_node_sparse(
        root_node,
        &mut sparse_map,
        language_impl,
        content,
        allow_tests,
        debug_mode,
        &target_ranges,
        extract_functions,
    );

    // Mark all target ranges as populated
    for &(start, end) in &target_ranges {
        sparse_map.mark_populated(start, end);
    }

    if debug_mode {
        eprintln!("DEBUG: SPARSE OPTIMIZATION - Built sparse line map with {} mappings (vs full file approach)", sparse_map.len());
    }

    sparse_map
}

/// Traverse in source order without using one stack frame per AST level.
/// Target ranges are sorted and disjoint.
#[allow(clippy::too_many_arguments)]
fn process_node_sparse(
    root: Node<'_>,
    sparse_map: &mut SparseLineMap,
    language_impl: &dyn LanguageImpl,
    content: &[u8],
    allow_tests: bool,
    debug_mode: bool,
    target_ranges: &[(usize, usize)],
    extract_functions: bool,
) {
    let mut context_tests = HashMap::new();
    let mut pending = vec![(root, None, None, 0, false)];
    let mut children = Vec::new();
    while let Some((node, current_ancestor, comment_context, first, inside_test)) = pending.pop() {
        let start_row = node.start_position().row;
        let end_row = inclusive_end_row(node);
        let ranges = &target_ranges[first..];
        if ranges.first().is_none_or(|&(start, _)| start > end_row) {
            if debug_mode {
                eprintln!(
                    "DEBUG: SPARSE - Skipping node '{}' at lines {}-{} (no intersection)",
                    node.kind(),
                    start_row + 1,
                    end_row + 1
                );
            }
            continue;
        }
        let comment_node = is_comment(node);
        let acceptable = language_impl.is_acceptable_parent(&node);

        let is_test = inside_test || (!allow_tests && language_impl.is_test_node(&node, content));
        let specificity = node_specificity(node, start_row);

        // Determine context node
        let context_node = if comment_node {
            comment_context
        } else if !acceptable {
            // A module-level JS/TS binding starts with const/let/var.
            // Use its direct callable as the context for the header only.
            // Leave other bindings, exports and nested hits unchanged.
            current_ancestor.or_else(|| {
                if extract_functions || !matches!(node.kind(), "const" | "let" | "var") {
                    return None;
                }
                let decl = node.parent()?;
                if !matches!(decl.kind(), "lexical_declaration" | "variable_declaration")
                    || decl.parent()?.kind() != "program"
                {
                    return None;
                }
                super::javascript::callable_name(decl)?;
                let value = super::javascript::callable_value(decl.named_child(0)?)?;
                (value.start_position().row == start_row).then_some(value)
            })
        } else {
            None
        };

        // Iterate only the intersections. Deep nodes often span the same
        // thousands of lines while just a few requested rows are relevant.
        for &(lo, hi) in ranges.iter().take_while(|&&(lo, _)| lo <= end_row) {
            for line in start_row.max(lo)..=end_row.min(hi) {
                // Preserve the first equally specific node, except that a
                // contextual comment takes precedence over ordinary code.
                let should_update = sparse_map.get(line).is_none_or(|existing| {
                    (comment_node
                        && context_node.is_some()
                        && !(existing.is_comment && existing.context_node_kind.is_some()))
                        || specificity < existing.specificity
                });
                if should_update {
                    // Many comments and descendant lines share a single context.
                    // Classifying it can require walking every preceding attribute.
                    // Keep the memo local to this traversal and tree.
                    let context_test = context_node.map(|ctx| {
                        *context_tests
                            .entry(ctx)
                            .or_insert_with(|| language_impl.is_test_node(&ctx, content))
                    });
                    // A comment can point into a filtered declaration even
                    // when the comment itself is outside that declaration.
                    let context_node = context_node.filter(|_| {
                        !extract_functions
                            || allow_tests
                            || !(is_test || context_test == Some(true))
                    });
                    let cached_info = CachedNodeInfo::from_node_info(
                        &NodeInfo {
                            node,
                            is_comment: comment_node,
                            context_node,
                            is_test,
                            specificity,
                        },
                        language_impl,
                        context_test,
                        allow_tests,
                    );
                    sparse_map.insert(line, cached_info);

                    if debug_mode {
                        eprintln!(
                            "DEBUG: SPARSE - Stored mapping for line {}: type='{}', is_comment={}, context={:?}",
                            line + 1,
                            node.kind(),
                            comment_node,
                            context_node.map(|n| n.kind())
                        );
                    }
                }
            }
        }

        // Determine ancestor for children
        let next_ancestor = if acceptable {
            Some(node)
        } else {
            current_ancestor
        };

        if node.child_count() == 0 {
            continue;
        }
        children.clear();
        children.extend(node.children(&mut node.walk()));
        children.sort_by_key(|child| (child.start_byte(), child.end_byte()));
        let mut contexts = CommentContexts::new(&children, node, next_ancestor);
        // Look up comment targets in ascending sibling order to preserve the
        // forward-only context cache, then push for left-to-right depth first.
        let base = pending.len();
        let mut offset = first;
        for (index, &child) in children.iter().enumerate() {
            // Child start positions are monotone. Keep all siblings available
            // to comment lookup, but queue only intersecting subtrees.
            let row = child.start_position().row;
            if target_ranges.get(offset).is_some_and(|&(_, end)| end < row) {
                offset += target_ranges[offset..].partition_point(|&(_, end)| end < row);
            }
            if target_ranges
                .get(offset)
                .is_none_or(|&(start, _)| start > inclusive_end_row(child))
            {
                if debug_mode {
                    pending.push((
                        child,
                        next_ancestor,
                        None,
                        offset,
                        extract_functions && is_test,
                    ));
                }
                continue;
            }
            let comment = if is_comment(child) {
                // A trailing comment on the callable's opening line belongs
                // to that callable, even when its first statement contains
                // a more specific property or nested function.
                next_ancestor
                    .filter(|owner| {
                        extract_functions
                            && (owner.start_position().row == row
                                || (node.kind() == "statement_block"
                                    && node.start_position().row == row))
                            && (matches!(
                                owner.kind(),
                                "function_definition"
                                    | "method_definition"
                                    | "function_declaration"
                                    | "function_expression"
                                    | "arrow_function"
                                    | "generator_function"
                                    | "generator_function_declaration"
                            ) || super::javascript::callable_name(*owner).is_some())
                    })
                    .or_else(|| contexts.for_comment(index, language_impl))
            } else {
                None
            };
            pending.push((
                child,
                next_ancestor,
                comment,
                offset,
                extract_functions && is_test,
            ));
        }
        pending[base..].reverse();
    }
}

/// Process a node and its children in a single pass, building a comprehensive line-to-node map.
/// This version passes the nearest acceptable ancestor context down the tree.
/// OPTIMIZATION: Added line range filtering to skip AST nodes that don't intersect with requested lines.
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)]
fn process_node<'a>(
    node: Node<'a>,
    line_map: &mut Vec<Option<NodeInfo<'a>>>,
    _extension: &str, // Keep extension if needed by language_impl methods, otherwise remove
    language_impl: &dyn LanguageImpl,
    content: &[u8],
    allow_tests: bool,
    debug_mode: bool,
    current_ancestor: Option<Node<'a>>, // The nearest acceptable ancestor found so far
    siblings: Option<(&mut CommentContexts<'_, 'a>, usize)>,
    target_line_ranges: &[(usize, usize)], // OPTIMIZATION: Ranges of lines we actually need to process
    line_map_base_offset: usize,           // OPTIMIZATION: Base offset for the line_map indexing
) {
    let start_row = node.start_position().row;
    let end_row = inclusive_end_row(node);

    // OPTIMIZATION: Early filtering - skip nodes that don't intersect with any target line ranges
    let mut intersects_target = false;
    for &(range_start, range_end) in target_line_ranges {
        // Check if node's line range [start_row, end_row] intersects with target range [range_start, range_end]
        if start_row <= range_end && end_row >= range_start {
            intersects_target = true;
            break;
        }
    }

    if !intersects_target {
        if debug_mode {
            eprintln!(
                "DEBUG: AST Node filtering - skipping node '{}' at lines {}-{} (no intersection with target ranges)",
                node.kind(),
                start_row + 1,
                end_row + 1
            );
        }
        return; // Skip this entire subtree - no intersection with requested lines
    }

    // Skip nodes that are outside the line_map bounds (adjusted for optimization)
    let adjusted_start_row = start_row.saturating_sub(line_map_base_offset);
    let adjusted_end_row = end_row.saturating_sub(line_map_base_offset);
    if adjusted_start_row >= line_map.len() {
        return;
    }

    // Determine node type and test status
    let is_comment = is_comment(node);

    // Check if the node itself represents test code
    let is_test = !allow_tests && language_impl.is_test_node(&node, content);

    // Calculate node specificity (smaller is more specific)
    let specificity = node_specificity(node, start_row);

    // Determine the context_node for this node
    let context_node = if is_comment {
        // For comments, find the related code node (e.g., the function it documents)
        siblings.and_then(|(contexts, index)| contexts.for_comment(index, language_impl))
    } else {
        // For non-comments, if the node itself isn't an acceptable block boundary,
        // use the ancestor context passed down. Otherwise, it defines its own context (None).
        if !language_impl.is_acceptable_parent(&node) {
            current_ancestor
        } else {
            None // This node is an acceptable parent, it starts a new context.
        }
    };

    // Update the line map for each line covered by this node (using adjusted indexing)
    // Ensure end_row does not exceed line_map bounds
    let effective_end_row = std::cmp::min(adjusted_end_row, line_map.len().saturating_sub(1));
    for adjusted_line in adjusted_start_row..=effective_end_row {
        // Convert back to original line number for should_update_line_map call
        let original_line = adjusted_line + line_map_base_offset;

        // Skip if original line is outside target ranges (additional safety check)
        let mut line_in_target = false;
        for &(range_start, range_end) in target_line_ranges {
            if original_line >= range_start && original_line <= range_end {
                line_in_target = true;
                break;
            }
        }
        if !line_in_target {
            continue;
        }

        // Determine if this node is a better fit for the line than the current entry
        let should_update = should_update_line_map(
            line_map,
            adjusted_line,
            node,
            is_comment,
            context_node,
            specificity,
        );

        if should_update {
            // Store info about the node covering this line
            line_map[adjusted_line] = Some(NodeInfo {
                node,
                is_comment,
                context_node, // Store the determined context (parent ancestor or None)
                is_test,      // Store the test status of this specific node
                specificity,
            });
        }
    }

    // Determine the ancestor context to pass down to children
    let next_ancestor = if language_impl.is_acceptable_parent(&node) {
        // If this node is an acceptable parent, it becomes the context for its children
        Some(node)
    } else {
        // Otherwise, children inherit the same context as this node
        current_ancestor
    };

    // Process children recursively (depth-first traversal)
    // IMPORTANT: Collect and sort children to ensure deterministic processing order
    // This fixes the non-deterministic search results issue caused by inconsistent
    // node traversal order across program runs.
    let mut cursor = node.walk();
    let mut children: Vec<Node> = node.children(&mut cursor).collect();

    // Sort children by their byte positions to ensure consistent processing order
    children.sort_by_key(|child| (child.start_byte(), child.end_byte()));

    let mut contexts = CommentContexts::new(&children, node, next_ancestor);
    for (index, &child) in children.iter().enumerate() {
        process_node(
            child,
            line_map,
            _extension,
            language_impl,
            content,
            allow_tests,
            debug_mode,
            next_ancestor,
            Some((&mut contexts, index)),
            target_line_ranges,   // OPTIMIZATION: Pass target ranges for filtering
            line_map_base_offset, // OPTIMIZATION: Pass base offset for indexing
        );
    }
}

// Tree-sitter spans omit indentation and may stop before a trailing
// comment. Search charges the full physical rows, including both.
fn fits_source_lines(source: &str, block: &CodeBlock, limit: usize) -> bool {
    if limit == 0 || block.end_byte.saturating_sub(block.start_byte) > limit {
        return false;
    }
    let bytes = source.as_bytes();
    let start = bytes[..block.start_byte]
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |n| n + 1);
    let end = bytes[block.end_byte..]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(bytes.len(), |n| block.end_byte + n);
    end - start <= limit
}

/// Process a sparse line map to extract code blocks
/// This function works with the new sparse line map format for better performance
fn process_sparse_line_map(
    sparse_line_map: &SparseLineMap,
    line_numbers: &HashSet<usize>,
    content: &str,
    short_body_bytes: usize,
    allow_tests: bool,
    debug_mode: bool,
) -> Result<Vec<CodeBlock>> {
    let mut code_blocks: Vec<CodeBlock> = Vec::new();
    let mut seen_block_spans: HashSet<(usize, usize)> = HashSet::new();

    // Sort line numbers for deterministic processing order
    let mut sorted_lines: Vec<usize> = line_numbers.iter().cloned().collect();
    sorted_lines.sort();

    for line in sorted_lines {
        let line_idx = line.saturating_sub(1); // Adjust for 0-based indexing

        if debug_mode {
            eprintln!("DEBUG: Processing line {line} from sparse cache");
        }

        if let Some(info) = sparse_line_map.get(line_idx) {
            if debug_mode {
                eprintln!(
                    "DEBUG: Found sparse cached node info for line {}: original_type='{}', original_lines={}-{}, is_comment={}, is_test={}, context_kind={:?}, context_lines={:?}, context_is_test={:?}",
                    line,
                    info.node_kind,
                    info.start_row + 1,
                    info.end_row + 1,
                    info.is_comment,
                    info.is_test,
                    info.context_node_kind,
                    info.context_node_rows.map(|(s, e)| (s + 1, e + 1)),
                    info.context_node_is_test
                );
            }

            // Use the same logic as the dense cached line map processing
            // ... (this will be the same block processing logic)

            // Determine which block to potentially create based on cached info
            let mut potential_block: Option<CodeBlock> = None;
            let mut block_key: Option<(usize, usize)> = None;

            // Handle Comments
            if info.is_comment {
                if debug_mode {
                    eprintln!("DEBUG: Sparse Cache: Handling comment node at line {line}");
                }
                // Check for context node
                if let (Some(ctx_rows), Some(ctx_bytes), Some(ctx_kind), Some(ctx_is_test)) = (
                    info.context_node_rows,
                    info.context_node_bytes,
                    &info.context_node_kind,
                    info.context_node_is_test,
                ) {
                    // For comments, always use parent context regardless of test status
                    // For non-comments, respect the allow_tests setting for the context node
                    let should_use_context = info.is_comment || allow_tests || !ctx_is_test;

                    if !should_use_context {
                        if debug_mode {
                            eprintln!(
                                "DEBUG: Sparse Cache: Skipping test context node at lines {}-{}, type: {}",
                                ctx_rows.0 + 1,
                                ctx_rows.1 + 1,
                                ctx_kind
                            );
                        }
                    } else {
                        // Create a merged block
                        let merged_start_row = std::cmp::min(info.start_row, ctx_rows.0);
                        let merged_end_row = std::cmp::max(info.end_row, ctx_rows.1);
                        let merged_start_byte = std::cmp::min(info.start_byte, ctx_bytes.0);
                        let merged_end_byte = std::cmp::max(info.end_byte, ctx_bytes.1);

                        block_key = Some((merged_start_row, merged_end_row));
                        if !seen_block_spans.contains(&block_key.unwrap()) {
                            potential_block = Some(CodeBlock {
                                start_row: merged_start_row,
                                end_row: merged_end_row,
                                start_byte: merged_start_byte,
                                end_byte: merged_end_byte,
                                node_type: ctx_kind.clone(),
                                parent_node_type: None,
                                parent_start_row: None,
                                parent_end_row: None,
                                parent_context: None,
                            });
                            if debug_mode {
                                eprintln!(
                                    "DEBUG: Sparse Cache: Potential merged block (comment + context) at lines {}-{}, type: {}",
                                    merged_start_row + 1, merged_end_row + 1, ctx_kind
                                );
                            }
                        }
                        if seen_block_spans.contains(&block_key.unwrap())
                            || potential_block.is_some()
                        {
                            seen_block_spans.insert(block_key.unwrap());
                            seen_block_spans.insert((info.start_row, info.end_row));
                            if let Some(block) = potential_block {
                                // Filter out complete test function blocks when allow_tests=false
                                // Only filter if this is a complete test function block (merged from comment + full test context)
                                // and NOT just a comment that happens to have test context
                                let should_filter = !allow_tests
                                    && ctx_is_test
                                    && block.node_type == "function_item"
                                    && block.start_row == ctx_rows.0
                                    && block.end_row == ctx_rows.1
                                    && (block.end_row - block.start_row) > 10; // Only filter large function blocks, not small comments

                                if should_filter {
                                    if debug_mode {
                                        eprintln!(
                                            "DEBUG: Sparse Cache: Filtering out complete test function block at lines {}-{}, type: {}",
                                            block.start_row + 1, block.end_row + 1, block.node_type
                                        );
                                    }
                                    // Skip adding this block
                                } else {
                                    code_blocks.push(block);
                                }
                            }
                            continue;
                        }
                    }
                }

                // Add individual comment if not merged
                if potential_block.is_none() {
                    block_key = Some((info.start_row, info.end_row));
                    if !seen_block_spans.contains(&block_key.unwrap()) {
                        potential_block = Some(CodeBlock {
                            start_row: info.start_row,
                            end_row: info.end_row,
                            start_byte: info.start_byte,
                            end_byte: info.end_byte,
                            node_type: info.node_kind.clone(),
                            parent_node_type: None,
                            parent_start_row: None,
                            parent_end_row: None,
                            parent_context: None,
                        });
                        if debug_mode {
                            eprintln!(
                                "DEBUG: Sparse Cache: Potential individual comment block at lines {}-{}",
                                info.start_row + 1,
                                info.end_row + 1
                            );
                        }
                    }
                }
            }
            // Handle Non-Comments
            else {
                // Skip original test nodes if not allowed
                if !allow_tests && info.is_test {
                    if debug_mode {
                        eprintln!(
                            "DEBUG: Sparse Cache: Skipping original test node at lines {}-{}",
                            info.start_row + 1,
                            info.end_row + 1
                        );
                    }
                    continue;
                }

                // Check for context node (ancestor)
                if let (Some(ctx_rows), Some(ctx_bytes), Some(ctx_kind), Some(ctx_is_test)) = (
                    info.context_node_rows,
                    info.context_node_bytes,
                    &info.context_node_kind,
                    info.context_node_is_test,
                ) {
                    if !allow_tests && ctx_is_test {
                        if debug_mode {
                            eprintln!(
                                "DEBUG: Sparse Cache: Skipping test context node (ancestor) at lines {}-{}",
                                ctx_rows.0 + 1, ctx_rows.1 + 1
                            );
                        }
                    } else {
                        // Use context node
                        block_key = Some((ctx_rows.0, ctx_rows.1));
                        if !seen_block_spans.contains(&block_key.unwrap()) {
                            potential_block = Some(CodeBlock {
                                start_row: ctx_rows.0,
                                end_row: ctx_rows.1,
                                start_byte: ctx_bytes.0,
                                end_byte: ctx_bytes.1,
                                node_type: ctx_kind.clone(),
                                parent_node_type: info.parent_node_type.clone(),
                                parent_start_row: info.parent_start_row,
                                parent_end_row: info.parent_end_row,
                                parent_context: None,
                            });
                            if debug_mode {
                                eprintln!(
                                    "DEBUG: Sparse Cache: Potential context node (ancestor) block at lines {}-{}",
                                    ctx_rows.0 + 1, ctx_rows.1 + 1
                                );
                            }
                        }
                        if seen_block_spans.contains(&block_key.unwrap())
                            || potential_block.is_some()
                        {
                            seen_block_spans.insert(block_key.unwrap());
                            if let Some(block) = potential_block {
                                code_blocks.push(block);
                            }
                            continue;
                        }
                    }
                }

                // Check if original node itself is acceptable
                if potential_block.is_none() && info.original_node_is_acceptable {
                    block_key = Some((info.start_row, info.end_row));
                    if !seen_block_spans.contains(&block_key.unwrap()) {
                        potential_block = Some(CodeBlock {
                            start_row: info.start_row,
                            end_row: info.end_row,
                            start_byte: info.start_byte,
                            end_byte: info.end_byte,
                            node_type: info.node_kind.clone(),
                            parent_node_type: info.parent_node_type.clone(),
                            parent_start_row: info.parent_start_row,
                            parent_end_row: info.parent_end_row,
                            parent_context: None,
                        });
                        if debug_mode {
                            eprintln!(
                                "DEBUG: Sparse Cache: Potential acceptable original node block at lines {}-{}",
                                info.start_row + 1, info.end_row + 1
                            );
                        }
                    }
                }
            }

            // Add the potential block if one was determined
            if let (Some(block), Some(key)) = (potential_block, block_key) {
                if !seen_block_spans.contains(&key) {
                    seen_block_spans.insert(key);
                    if debug_mode {
                        eprintln!(
                            "DEBUG: Sparse Cache: Added new block at lines {}-{}, type: {}",
                            key.0 + 1,
                            key.1 + 1,
                            block.node_type
                        );
                    }
                    code_blocks.push(block);
                }
            }
        } else if debug_mode {
            eprintln!("DEBUG: Sparse Cache: No cached node info found for line {line}");
        }
    }

    Ok(deduplicate_sparse_blocks(
        code_blocks,
        line_numbers,
        content,
        short_body_bytes,
    ))
}

fn is_comment_block(block: &CodeBlock) -> bool {
    block.node_type.contains("comment") || matches!(block.node_type.as_str(), "/*" | "*/")
}

fn is_important_block(block: &CodeBlock) -> bool {
    matches!(
        block.node_type.as_str(),
        "function_declaration"
            | "method_declaration"
            | "function_item"
            | "impl_item"
            | "type_declaration"
            | "struct_item"
            | "compilation_unit"
            | "global_attribute"
    )
}

/// Keep comments unconditionally, before code on the same row. For code, compare
/// only against earlier blocks that still reach the current row. A filename hit
/// can select every line, so rescanning all accepted blocks here is quadratic.
fn deduplicate_sparse_blocks(
    mut blocks: Vec<CodeBlock>,
    line_numbers: &HashSet<usize>,
    content: &str,
    short_body_bytes: usize,
) -> Vec<CodeBlock> {
    blocks.sort_by_key(|b| (b.start_row, !is_comment_block(b)));
    let mut keep = vec![true; blocks.len()];
    let mut active: Vec<usize> = Vec::new();

    for (i, block) in blocks.iter().enumerate() {
        if is_comment_block(block) {
            continue;
        }
        active.retain(|&j| blocks[j].end_row >= block.start_row);
        for &j in &active {
            let previous = &blocks[j];
            // Start rows are sorted. If the new block extends beyond an
            // earlier one, only a shared start makes this containment.
            let nested = block.end_row <= previous.end_row;
            if !nested && previous.start_row != block.start_row {
                keep[i] = false;
                break;
            }

            // A nested statement must not replace a directly matched short
            // function. Nested functions still compete as separate definitions.
            if nested
                && previous.node_type == "function_definition"
                && block.start_row > previous.start_row
                && matches!(
                    block.node_type.as_str(),
                    "block" | "expression_statement" | "assignment"
                )
                && previous.end_row - previous.start_row < 48
                && line_numbers.contains(&(previous.start_row + 1))
                && fits_source_lines(content, previous, short_body_bytes)
            {
                keep[i] = false;
                break;
            }

            match (is_important_block(block), is_important_block(previous)) {
                (true, false) => continue, // keep both
                (false, true) => {
                    keep[i] = false;
                    break;
                }
                _ => {}
            }
            let priority =
                |b: &CodeBlock| NODE_TYPE_PRIORITY.iter().position(|&t| t == b.node_type);
            // For unranked nodes the inner block wins, including equal spans.
            let replace = match (priority(block), priority(previous)) {
                (Some(current), Some(old)) => current > old,
                _ => nested,
            };
            if !replace {
                keep[i] = false;
                break;
            }
            keep[j] = false;
        }
        // Preserve earlier replacements even if a later comparison rejected i.
        active.retain(|&j| keep[j]);
        if keep[i] {
            active.push(i);
        }
    }
    blocks
        .into_iter()
        .zip(keep)
        .filter_map(|(block, keep)| keep.then_some(block))
        .collect()
}

/// Process a cached line map to extract code blocks (LEGACY - for compatibility)
#[allow(dead_code)]
fn process_cached_line_map(
    cached_line_map: &[Option<CachedNodeInfo>],
    line_numbers: &HashSet<usize>,
    _language_impl: &dyn LanguageImpl, // Not used directly, logic relies on cached info
    _content: &str,                    // Not used directly, logic relies on cached info
    allow_tests: bool,
    debug_mode: bool,
) -> Result<Vec<CodeBlock>> {
    let mut code_blocks: Vec<CodeBlock> = Vec::new();
    // Use a HashSet to track the start/end rows of blocks already added
    let mut seen_block_spans: HashSet<(usize, usize)> = HashSet::new();

    // Process each line number using the cached map
    // Sort line numbers for deterministic processing order to fix non-deterministic behavior
    let mut sorted_lines: Vec<usize> = line_numbers.iter().cloned().collect();
    sorted_lines.sort();

    for line in sorted_lines {
        let line_idx = line.saturating_sub(1); // Adjust for 0-based indexing

        if debug_mode {
            eprintln!("DEBUG: Processing line {line} from cache");
        }

        if line_idx >= cached_line_map.len() {
            if debug_mode {
                eprintln!("DEBUG: Line {line} is out of bounds (Cache)");
            }
            continue;
        }

        if let Some(info) = &cached_line_map[line_idx] {
            if debug_mode {
                eprintln!(
                    "DEBUG: Found cached node info for line {}: original_type='{}', original_lines={}-{}, is_comment={}, is_test={}, context_kind={:?}, context_lines={:?}",
                    line,
                    info.node_kind,
                    info.start_row + 1,
                    info.end_row + 1,
                    info.is_comment,
                    info.is_test,
                    info.context_node_kind,
                    info.context_node_rows.map(|(s, e)| (s + 1, e + 1))
                );
            }

            // Determine which block to potentially create based on cached info
            let mut potential_block: Option<CodeBlock> = None;
            let mut block_key: Option<(usize, usize)> = None; // Key for seen_block_spans

            // --- Replicate Cache Miss Logic using CachedNodeInfo ---

            // 1. Handle Comments
            if info.is_comment {
                if debug_mode {
                    eprintln!("DEBUG: Cache: Handling comment node at line {line}");
                }
                // Check for context node
                if let (Some(ctx_rows), Some(ctx_bytes), Some(ctx_kind), Some(ctx_is_test)) = (
                    info.context_node_rows,
                    info.context_node_bytes,
                    &info.context_node_kind,
                    info.context_node_is_test,
                ) {
                    // Check test status of the context node
                    if !allow_tests && ctx_is_test {
                        if debug_mode {
                            eprintln!(
                                "DEBUG: Cache: Skipping test context node at lines {}-{}, type: {}",
                                ctx_rows.0 + 1,
                                ctx_rows.1 + 1,
                                ctx_kind
                            );
                        }
                        // Fall through to potentially add individual comment if context is skipped
                    } else {
                        // Create a merged block
                        let merged_start_row = std::cmp::min(info.start_row, ctx_rows.0);
                        let merged_end_row = std::cmp::max(info.end_row, ctx_rows.1);
                        let merged_start_byte = std::cmp::min(info.start_byte, ctx_bytes.0);
                        let merged_end_byte = std::cmp::max(info.end_byte, ctx_bytes.1);

                        block_key = Some((merged_start_row, merged_end_row));
                        if !seen_block_spans.contains(&block_key.unwrap()) {
                            potential_block = Some(CodeBlock {
                                start_row: merged_start_row,
                                end_row: merged_end_row,
                                start_byte: merged_start_byte,
                                end_byte: merged_end_byte,
                                node_type: ctx_kind.clone(), // Use context kind for merged block
                                parent_node_type: None, // Consistent with original miss path logic
                                parent_start_row: None,
                                parent_end_row: None,
                                parent_context: None,
                            });
                            if debug_mode {
                                eprintln!(
                                    "DEBUG: Cache: Potential merged block (comment + context) at lines {}-{}, type: {}",
                                    merged_start_row + 1, merged_end_row + 1, ctx_kind
                                );
                            }
                        }
                        // If we created a merged block, we don't add the individual comment later
                        // So we continue the outer loop here if the block_key was already seen or if we created a potential block
                        if seen_block_spans.contains(&block_key.unwrap())
                            || potential_block.is_some()
                        {
                            if seen_block_spans.contains(&block_key.unwrap()) && debug_mode {
                                eprintln!(
                                    "DEBUG: Cache: Merged block span {}-{} already seen",
                                    block_key.unwrap().0 + 1,
                                    block_key.unwrap().1 + 1
                                );
                            }
                            // Add the key even if block wasn't added, to prevent reprocessing context
                            seen_block_spans.insert(block_key.unwrap());
                            // Also mark original comment span as seen if merged
                            seen_block_spans.insert((info.start_row, info.end_row));
                            if let Some(block) = potential_block {
                                code_blocks.push(block);
                            }
                            continue; // Move to next line number
                        }
                    }
                }

                // Add individual comment if not merged or if context was skipped
                if potential_block.is_none() {
                    block_key = Some((info.start_row, info.end_row));
                    if !seen_block_spans.contains(&block_key.unwrap()) {
                        potential_block = Some(CodeBlock {
                            start_row: info.start_row,
                            end_row: info.end_row,
                            start_byte: info.start_byte,
                            end_byte: info.end_byte,
                            node_type: info.node_kind.clone(),
                            parent_node_type: None,
                            parent_start_row: None,
                            parent_end_row: None,
                            parent_context: None,
                        });
                        if debug_mode {
                            eprintln!(
                                "DEBUG: Cache: Potential individual comment block at lines {}-{}",
                                info.start_row + 1,
                                info.end_row + 1
                            );
                        }
                    } else if debug_mode {
                        eprintln!(
                            "DEBUG: Cache: Individual comment span {}-{} already seen",
                            block_key.unwrap().0 + 1,
                            block_key.unwrap().1 + 1
                        );
                    }
                }
            }
            // 2. Handle Non-Comments
            else {
                // Skip original test nodes if not allowed
                if !allow_tests && info.is_test {
                    if debug_mode {
                        eprintln!(
                            "DEBUG: Cache: Skipping original test node at lines {}-{}",
                            info.start_row + 1,
                            info.end_row + 1
                        );
                    }
                    continue; // Move to next line number
                }

                // Check for context node (ancestor)
                if let (Some(ctx_rows), Some(ctx_bytes), Some(ctx_kind), Some(ctx_is_test)) = (
                    info.context_node_rows,
                    info.context_node_bytes,
                    &info.context_node_kind,
                    info.context_node_is_test,
                ) {
                    // Check test status of the context node
                    if !allow_tests && ctx_is_test {
                        if debug_mode {
                            eprintln!(
                                "DEBUG: Cache: Skipping test context node (ancestor) at lines {}-{}",
                                ctx_rows.0 + 1, ctx_rows.1 + 1
                            );
                        }
                        // Fall through to check original node if context is skipped
                    } else {
                        // Use context node
                        block_key = Some((ctx_rows.0, ctx_rows.1));
                        if !seen_block_spans.contains(&block_key.unwrap()) {
                            potential_block = Some(CodeBlock {
                                start_row: ctx_rows.0,
                                end_row: ctx_rows.1,
                                start_byte: ctx_bytes.0,
                                end_byte: ctx_bytes.1,
                                node_type: ctx_kind.clone(),
                                // Parent info comes from CachedNodeInfo, which derived it based on the representative node (potentially the context)
                                parent_node_type: info.parent_node_type.clone(),
                                parent_start_row: info.parent_start_row,
                                parent_end_row: info.parent_end_row,
                                parent_context: None,
                            });
                            if debug_mode {
                                eprintln!(
                                    "DEBUG: Cache: Potential context node (ancestor) block at lines {}-{}",
                                    ctx_rows.0 + 1, ctx_rows.1 + 1
                                );
                            }
                        } else if debug_mode {
                            eprintln!(
                                "DEBUG: Cache: Context node span {}-{} already seen",
                                block_key.unwrap().0 + 1,
                                block_key.unwrap().1 + 1
                            );
                        }
                        // If we used the context node (or it was already seen), skip checking the original node
                        if seen_block_spans.contains(&block_key.unwrap())
                            || potential_block.is_some()
                        {
                            seen_block_spans.insert(block_key.unwrap()); // Mark context as seen
                            if let Some(block) = potential_block {
                                code_blocks.push(block);
                            }
                            continue; // Move to next line number
                        }
                    }
                }

                // Check if original node itself is acceptable (and wasn't skipped as test)
                // This check happens if there was no context node, or if the context node was skipped (e.g., test)
                if potential_block.is_none() && info.original_node_is_acceptable {
                    block_key = Some((info.start_row, info.end_row));
                    if !seen_block_spans.contains(&block_key.unwrap()) {
                        potential_block = Some(CodeBlock {
                            start_row: info.start_row,
                            end_row: info.end_row,
                            start_byte: info.start_byte,
                            end_byte: info.end_byte,
                            node_type: info.node_kind.clone(),
                            // Parent info comes from CachedNodeInfo, derived based on representative node (original node in this case)
                            parent_node_type: info.parent_node_type.clone(),
                            parent_start_row: info.parent_start_row,
                            parent_end_row: info.parent_end_row,
                            parent_context: None,
                        });
                        if debug_mode {
                            eprintln!(
                                "DEBUG: Cache: Potential acceptable original node block at lines {}-{}",
                                info.start_row + 1, info.end_row + 1
                            );
                        }
                    } else if debug_mode {
                        eprintln!(
                            "DEBUG: Cache: Original acceptable node span {}-{} already seen",
                            block_key.unwrap().0 + 1,
                            block_key.unwrap().1 + 1
                        );
                    }
                }
            }

            // Add the potential block if one was determined, applying priority-based selection for overlapping spans
            if let (Some(block), Some(key)) = (potential_block, block_key) {
                if seen_block_spans.contains(&key) {
                    // Span already seen - check if current block has higher priority
                    if let Some(existing_idx) = code_blocks
                        .iter()
                        .position(|b| (b.start_row, b.end_row) == key)
                    {
                        let existing_node_type = code_blocks[existing_idx].node_type.clone();

                        let current_priority = NODE_TYPE_PRIORITY
                            .iter()
                            .position(|&t| t == block.node_type.as_str());
                        let existing_priority = NODE_TYPE_PRIORITY
                            .iter()
                            .position(|&t| t == existing_node_type.as_str());

                        match (current_priority, existing_priority) {
                            (Some(cur_pri), Some(exist_pri)) if cur_pri > exist_pri => {
                                // Replace with higher priority node
                                if debug_mode {
                                    eprintln!(
                                        "DEBUG: Cache: Replaced block at lines {}-{} with higher priority type: {} > {}",
                                        key.0 + 1, key.1 + 1, block.node_type, existing_node_type
                                    );
                                }
                                code_blocks[existing_idx] = block;
                            }
                            _ => {
                                // Keep existing (higher or equal priority)
                                if debug_mode {
                                    eprintln!(
                                        "DEBUG: Cache: Keeping existing block at lines {}-{} with priority: {} >= {}",
                                        key.0 + 1, key.1 + 1,
                                        existing_node_type, block.node_type
                                    );
                                }
                            }
                        }
                    }
                } else {
                    // New span - add it
                    seen_block_spans.insert(key);
                    if debug_mode {
                        eprintln!(
                            "DEBUG: Cache: Added new block at lines {}-{}, type: {}",
                            key.0 + 1,
                            key.1 + 1,
                            block.node_type
                        );
                    }
                    code_blocks.push(block);
                }
            }
        } else if debug_mode {
            eprintln!("DEBUG: Cache: No cached node info found for line {line}");
        }
    }

    // Removed extra closing brace that was here

    // Sort the blocks generated from the cache
    code_blocks.sort_by_key(|block| block.start_row);

    // --- Apply the exact same deduplication logic as the cache miss path ---
    let mut final_code_blocks: Vec<CodeBlock> = Vec::new();

    // Add comments first
    for block in code_blocks
        .iter()
        .filter(|b| b.node_type.contains("comment") || b.node_type == "/*" || b.node_type == "*/")
    {
        final_code_blocks.push(block.clone());
    }

    // Add non-comments, using the improved deduplication logic
    for block in code_blocks
        .iter() // Use iter() here as we pushed clones earlier
        .filter(|b| !b.node_type.contains("comment") && b.node_type != "/*" && b.node_type != "*/")
    {
        let mut should_add = true;
        let mut blocks_to_remove: Vec<usize> = Vec::new();

        // Define important block types that should be preserved
        let important_block_types = [
            "function_declaration",
            "method_declaration",
            "function_item",
            "impl_item",
            "type_declaration",
            "struct_item",
            "block_comment", // Keep this? Seems odd for non-comment filter but matches original
            "compilation_unit", // Root-level AST node - critical for content extraction
            "global_attribute", // Assembly-level attributes - critical for C# code
        ];
        let is_important = important_block_types.contains(&block.node_type.as_str());

        // Check if this block overlaps with any of the previous blocks in final_code_blocks
        for (idx, prev_block) in final_code_blocks.iter().enumerate() {
            if prev_block.node_type.contains("comment")
                || prev_block.node_type == "/*"
                || prev_block.node_type == "*/"
            {
                continue; // Skip comments already added
            }

            let prev_is_important = important_block_types.contains(&prev_block.node_type.as_str());

            // Check if blocks overlap
            if block.start_row <= prev_block.end_row && block.end_row >= prev_block.start_row {
                // Case 1: Current block is contained within previous block
                if block.start_row >= prev_block.start_row && block.end_row <= prev_block.end_row {
                    if debug_mode {
                        eprintln!(
                            "DEBUG: Cache Dedupe: Current block contained: type='{}', lines={}-{} (in type='{}', lines={}-{})",
                            block.node_type, block.start_row + 1, block.end_row + 1,
                            prev_block.node_type, prev_block.start_row + 1, prev_block.end_row + 1
                        );
                    }
                    if is_important && !prev_is_important {
                        if debug_mode {
                            eprintln!("DEBUG: Cache Dedupe: Keeping important contained block");
                        }
                        // Keep both - don't remove, don't skip add
                    } else if !is_important && prev_is_important {
                        if debug_mode {
                            eprintln!(
                                "DEBUG: Cache Dedupe: Skipping non-important contained block"
                            );
                        }
                        should_add = false;
                        break;
                    } else {
                        // Both important or both not - use priority-based selection for determinism
                        let current_priority = NODE_TYPE_PRIORITY
                            .iter()
                            .position(|&t| t == block.node_type.as_str());
                        let prev_priority = NODE_TYPE_PRIORITY
                            .iter()
                            .position(|&t| t == prev_block.node_type.as_str());

                        match (current_priority, prev_priority) {
                            (Some(cur_pri), Some(prev_pri)) => {
                                if cur_pri > prev_pri {
                                    // Current block has higher priority - keep it, remove previous
                                    if debug_mode {
                                        eprintln!("DEBUG: Cache Dedupe: Replacing block with higher priority type: {} > {}",
                                                block.node_type, prev_block.node_type);
                                    }
                                    blocks_to_remove.push(idx);
                                } else {
                                    // Previous block has higher or equal priority - keep previous, skip current
                                    if debug_mode {
                                        eprintln!("DEBUG: Cache Dedupe: Skipping block in favor of higher priority type: {} >= {}",
                                                prev_block.node_type, block.node_type);
                                    }
                                    should_add = false;
                                    break;
                                }
                            }
                            _ => {
                                // Fallback: prefer contained (current) block for consistency
                                if debug_mode {
                                    eprintln!("DEBUG: Cache Dedupe: Replacing outer block with contained block (no priority)");
                                }
                                blocks_to_remove.push(idx);
                            }
                        }
                    }
                }
                // Case 2: Previous block is contained within current block
                else if prev_block.start_row >= block.start_row
                    && prev_block.end_row <= block.end_row
                {
                    if debug_mode {
                        eprintln!(
                            "DEBUG: Cache Dedupe: Previous block contained: type='{}', lines={}-{} (contains type='{}', lines={}-{})",
                            block.node_type, block.start_row + 1, block.end_row + 1,
                            prev_block.node_type, prev_block.start_row + 1, prev_block.end_row + 1
                        );
                    }
                    if is_important && !prev_is_important {
                        if debug_mode {
                            eprintln!("DEBUG: Cache Dedupe: Keeping important outer block");
                        }
                        // Keep both - don't skip add, continue checking
                    } else if !is_important && prev_is_important {
                        if debug_mode {
                            eprintln!("DEBUG: Cache Dedupe: Skipping non-important outer block");
                        }
                        should_add = false;
                        break;
                    } else {
                        // Both important or both not - use priority-based selection for determinism
                        let current_priority = NODE_TYPE_PRIORITY
                            .iter()
                            .position(|&t| t == block.node_type.as_str());
                        let prev_priority = NODE_TYPE_PRIORITY
                            .iter()
                            .position(|&t| t == prev_block.node_type.as_str());

                        match (current_priority, prev_priority) {
                            (Some(cur_pri), Some(prev_pri)) => {
                                if cur_pri > prev_pri {
                                    // Current block has higher priority - keep it, remove previous
                                    if debug_mode {
                                        eprintln!("DEBUG: Cache Dedupe: Replacing contained block with higher priority type: {} > {}",
                                                block.node_type, prev_block.node_type);
                                    }
                                    blocks_to_remove.push(idx);
                                } else {
                                    // Previous block has higher or equal priority - keep previous, skip current
                                    if debug_mode {
                                        eprintln!("DEBUG: Cache Dedupe: Skipping outer block in favor of higher priority contained type: {} >= {}",
                                                prev_block.node_type, block.node_type);
                                    }
                                    should_add = false;
                                    break;
                                }
                            }
                            _ => {
                                // Fallback: prefer contained (previous) block for consistency
                                if debug_mode {
                                    eprintln!("DEBUG: Cache Dedupe: Skipping outer block (already have contained, no priority)");
                                }
                                should_add = false;
                                break;
                            }
                        }
                    }
                }
                // Case 3: Blocks partially overlap
                else {
                    if debug_mode {
                        eprintln!(
                            "DEBUG: Cache Dedupe: Partial overlap: type='{}', lines={}-{} (overlaps type='{}', lines={}-{})",
                            block.node_type, block.start_row + 1, block.end_row + 1,
                            prev_block.node_type, prev_block.start_row + 1, prev_block.end_row + 1
                        );
                    }
                    // Skip current block in case of partial overlap (consistent with miss path)
                    should_add = false;
                    break;
                }
            }
        }

        // Remove blocks marked for removal (in reverse order)
        for idx in blocks_to_remove.iter().rev() {
            final_code_blocks.remove(*idx);
        }

        // Add the current block if it wasn't skipped
        if should_add {
            final_code_blocks.push(block.clone());
        }
    }

    // Final sort to maintain correct order after deduplication
    final_code_blocks.sort_by_key(|block| block.start_row);
    Ok(final_code_blocks)
} // Added missing closing brace for process_cached_line_map
  // Removed unexpected closing brace that was here

/// Function to parse a file and extract code blocks for the given line numbers
pub fn parse_file_for_code_blocks(
    content: &str,
    extension: &str,
    line_numbers: &HashSet<usize>,
    allow_tests: bool,
    _term_matches: Option<&HashMap<usize, HashSet<usize>>>, // Query index to line numbers
) -> Result<Vec<CodeBlock>> {
    let (extension, tree) = tree_cache::extraction_header(extension, content)?;
    parse_file_for_code_blocks_with_tree(
        content,
        extension,
        line_numbers,
        allow_tests,
        _term_matches,
        tree,
    )
}

/// Function to parse a file and extract code blocks with an optional pre-parsed tree
pub fn parse_file_for_code_blocks_with_tree(
    content: &str,
    extension: &str,
    line_numbers: &HashSet<usize>,
    allow_tests: bool,
    _term_matches: Option<&HashMap<usize, HashSet<usize>>>, // Query index to line numbers
    pre_parsed_tree: Option<tree_sitter::Tree>,
) -> Result<Vec<CodeBlock>> {
    parse_blocks(
        content,
        extension,
        line_numbers,
        allow_tests,
        pre_parsed_tree,
        false,
        0,
    )
}

// Search uses compact statements. For a line read, keep the enclosing
// function's signature and control flow, but leave module and class bindings
// independently selectable. A nested class starts a new declaration scope.
struct FunctionExtraction(Box<dyn LanguageImpl>);

impl LanguageImpl for FunctionExtraction {
    fn get_tree_sitter_language(&self) -> tree_sitter::Language {
        self.0.get_tree_sitter_language()
    }

    #[allow(deprecated)]
    fn get_extension(&self) -> &'static str {
        self.0.get_extension()
    }

    fn is_test_node(&self, node: &Node, source: &[u8]) -> bool {
        if let Some(function) = super::header_recovery::template_function(*node) {
            return super::header_recovery::template_test(function, source);
        }
        self.0.is_test_node(node, source)
    }

    fn is_acceptable_parent(&self, node: &Node) -> bool {
        if matches!(node.kind(), "template_declaration" | "function_definition")
            && node
                .parent()
                .and_then(super::header_recovery::template_function)
                .is_some()
        {
            return false;
        }
        if node.kind() == "lambda_expression"
            || super::header_recovery::template_function(*node).is_some()
        {
            return true;
        }
        if !self.0.is_acceptable_parent(node) {
            return false;
        }
        if matches!(
            node.kind(),
            "assignment" | "expression_statement" | "block" | "declaration"
        ) {
            let mut next = node.parent();
            while let Some(parent) = next {
                match parent.kind() {
                    "function_definition" | "lambda_expression" => return false,
                    "class_definition" | "class_specifier" | "struct_specifier" => break,
                    _ => next = parent.parent(),
                }
            }
        }
        true
    }
}

pub(crate) fn parse_for_extraction(
    content: &str,
    extension: &str,
    line_numbers: &HashSet<usize>,
    allow_tests: bool,
) -> Result<Vec<CodeBlock>> {
    let header = extension == "h" && line_numbers.len() == 1;
    let (mut extension, mut tree) = tree_cache::extraction_header(extension, content)?;
    if header
        && extension == "c"
        && content.contains("template")
        && tree.as_ref().is_some_and(|t| t.root_node().has_error())
    {
        if let (Some(&line), Ok(cpp)) = (
            line_numbers.iter().next(),
            tree_cache::get_or_parse_tree_pooled("extract:cpp", content, "cpp"),
        ) {
            if super::header_recovery::template_at(cpp.root_node(), content, line).is_some() {
                extension = "cpp";
                tree = Some(cpp);
            }
        }
    }
    let extract_functions = matches!(
        extension,
        "js" | "jsx"
            | "mjs"
            | "cjs"
            | "ts"
            | "tsx"
            | "py"
            | "c"
            | "h"
            | "cpp"
            | "cc"
            | "cxx"
            | "hpp"
            | "hh"
            | "hxx"
    );
    let metadata = match extension {
        "rs" => content.contains('#'),
        "py" | "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" => content.contains('@'),
        _ => false,
    };
    if !metadata {
        let cpp_tree = if header && extension == "cpp" {
            tree.clone()
        } else {
            None
        };
        let mut blocks = parse_blocks(
            content,
            extension,
            line_numbers,
            allow_tests,
            tree,
            extract_functions,
            0,
        )?;
        // A macro can disrupt the namespace that normally identifies a
        // C++ header. Retry only a missed location, leaving the grammar
        // used for search and ordinary declarations unchanged.
        if header && blocks.is_empty() && content.contains("::") {
            if let Some(parsed) = cpp_tree.or_else(|| {
                tree_cache::get_or_parse_tree_pooled("extract:cpp", content, "cpp").ok()
            }) {
                if let Some(&line) = line_numbers.iter().next() {
                    blocks.extend(super::header_recovery::recover(
                        parsed.root_node(),
                        content,
                        line,
                        allow_tests,
                    ));
                }
            }
        }
        return Ok(blocks);
    }

    // Reuse the same tree for sparse selection and declaration bounds. Do
    // this outside the shared cache so search keeps its own block boundaries.
    let tree =
        tree_cache::get_or_parse_tree_pooled(&format!("file_{extension}"), content, extension)?;
    let root = tree.root_node();
    let resolved = (extension != "py")
        .then(|| super::declaration::declaration_lines(root, content, line_numbers));
    let mut blocks = parse_blocks(
        content,
        extension,
        resolved.as_ref().unwrap_or(line_numbers),
        allow_tests,
        Some(tree.clone()),
        extract_functions,
        0,
    )?;
    for block in &mut blocks {
        if let Some(node) = root.named_descendant_for_byte_range(block.start_byte, block.end_byte) {
            if node.start_byte() == block.start_byte && node.end_byte() == block.end_byte {
                let first = super::declaration::start(node);
                block.start_byte = first.start_byte();
                block.start_row = first.start_position().row;
            }
        }
    }
    Ok(blocks)
}

/// Use the same declaration and test rules for ordinary and resolved extracts.
pub(crate) fn extraction_language(extension: &str) -> Option<Box<dyn LanguageImpl>> {
    Some(match extension {
        "ts" | "tsx" => Box::new(super::typescript::TypeScriptLanguage::for_extraction(
            extension == "tsx",
        )),
        "js" | "jsx" | "mjs" | "cjs" => Box::new(super::javascript::JavaScriptExtraction),
        _ => Box::new(FunctionExtraction(get_language_impl(extension)?)),
    })
}

pub(crate) fn parse_blocks(
    content: &str,
    extension: &str,
    line_numbers: &HashSet<usize>,
    allow_tests: bool,
    pre_parsed_tree: Option<tree_sitter::Tree>,
    extract_functions: bool,
    short_body_bytes: usize,
) -> Result<Vec<CodeBlock>> {
    // Check for debug mode
    let debug_mode = std::env::var("PROBE_DEBUG").unwrap_or_default() == "1";

    let language = if extract_functions {
        extraction_language(extension)
    } else {
        get_language_impl(extension)
    };
    let Some(language_impl) = language else {
        // Return empty blocks to trigger fallback to literal extraction.
        if debug_mode {
            eprintln!("DEBUG: File extension '{extension}' not supported for AST parsing, returning empty blocks for fallback");
        }
        return Ok(Vec::new());
    };

    // Calculate content hash for cache key
    let content_hash = calculate_content_hash(content);
    let cache_key = format!("{extension}_{content_hash}_{allow_tests}_{extract_functions}");

    // Content identity does not imply that a previous sparse pass visited
    // these lines. The map uses zero-based rows, just like process_sparse_line_map.
    if let Some(cached_entry) = LINE_MAP_CACHE.get(&cache_key).filter(|map| {
        line_numbers
            .iter()
            .all(|line| map.is_populated(line.saturating_sub(1)))
    }) {
        if debug_mode {
            eprintln!("DEBUG: Sparse cache hit for line_map key: {cache_key}");
        }

        // Process the sparse cached line map
        return process_sparse_line_map(
            cached_entry.value(),
            line_numbers,
            content,
            short_body_bytes,
            allow_tests,
            debug_mode,
        );
    }

    if debug_mode {
        eprintln!(
            "DEBUG: Sparse cache miss for line_map key: {cache_key}. Building sparse line map..."
        );
    }

    // Get the tree - either use pre-parsed or parse it
    let tree = if let Some(pre_parsed) = pre_parsed_tree {
        if debug_mode {
            eprintln!("DEBUG: Using pre-parsed tree, skipping redundant parsing");
        }
        pre_parsed
    } else {
        // Get the tree-sitter language
        let language = language_impl.get_tree_sitter_language();

        // Parse the file
        let mut parser = TSParser::new();
        parser.set_language(&language)?;

        // Use the tree cache to get or parse the tree
        let tree_cache_key = format!("file_{extension}");
        tree_cache::get_or_parse_tree(&tree_cache_key, content, &mut parser)
            .context("Failed to parse the file")?
    };

    let root_node = tree.root_node();

    if debug_mode {
        eprintln!("DEBUG: SPARSE OPTIMIZATION - Parsing file with extension: {extension}");
        eprintln!(
            "DEBUG: SPARSE OPTIMIZATION - Root node type: {}",
            root_node.kind()
        );
    }

    // OPTIMIZATION: Build sparse line map that only processes intersecting nodes
    let sparse_line_map = build_sparse_line_map(
        root_node,
        line_numbers,
        language_impl.as_ref(),
        content.as_bytes(),
        allow_tests,
        debug_mode,
        extract_functions,
    );

    if debug_mode {
        eprintln!(
            "DEBUG: SPARSE OPTIMIZATION - Sparse line map built with {} entries",
            sparse_line_map.len()
        );
    }

    // Generate code blocks from the sparse line map
    let code_blocks = process_sparse_line_map(
        &sparse_line_map,
        line_numbers,
        content,
        short_body_bytes,
        allow_tests,
        debug_mode,
    )?;
    // Store the sparse line map in cache for future requests
    LINE_MAP_CACHE.insert(cache_key.clone(), sparse_line_map);
    if debug_mode {
        eprintln!("DEBUG: SPARSE OPTIMIZATION - Stored sparse line map in cache key: {cache_key}");
    }

    Ok(code_blocks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn sparse_block(start_row: usize, end_row: usize, kind: &str) -> CodeBlock {
        CodeBlock {
            start_row,
            end_row,
            node_type: kind.to_owned(),
            start_byte: 0,
            end_byte: 0,
            parent_node_type: None,
            parent_start_row: None,
            parent_end_row: None,
            parent_context: None,
        }
    }

    #[test]
    fn sparse_sweep_preserves_overlap_and_comment_rules() {
        let blocks = vec![
            sparse_block(9, 15, "class"),
            sparse_block(1, 3, "mapping"),
            sparse_block(1, 20, "block_comment"),
            sparse_block(1, 4, "outer"),
            sparse_block(2, 3, "scalar"),
            sparse_block(3, 5, "partial"),
            sparse_block(4, 4, "value"),
            sparse_block(9, 9, "/*"),
            sparse_block(9, 15, "class_declaration"),
            sparse_block(10, 11, "function_declaration"),
            sparse_block(10, 11, "method_declaration"),
            // This unranked node replaces the outer class before the
            // method rejects it. The replacement still takes effect.
            sparse_block(11, 11, "value"),
            sparse_block(12, 13, "function_item"),
            sparse_block(15, 16, "partial"),
            sparse_block(16, 16, "*/"),
        ];
        let result = deduplicate_sparse_blocks(blocks, &HashSet::new(), "", 0);
        let kinds: Vec<_> = result.iter().map(|b| b.node_type.as_str()).collect();
        assert_eq!(
            kinds,
            [
                "block_comment",
                "scalar",
                "value",
                "/*",
                "method_declaration",
                "function_item",
                "partial",
                "*/"
            ]
        );
    }

    #[test]
    fn sparse_sweep_keeps_all_disjoint_filename_hits() {
        let blocks = (0..35_490).map(|i| sparse_block(i, i, "scalar")).collect();
        let result = deduplicate_sparse_blocks(blocks, &HashSet::new(), "", 0);
        assert_eq!(result.len(), 35_490);
        assert!(result.iter().enumerate().all(|(i, b)| i == b.start_row));
    }

    #[test]
    fn method_headers_use_distinct_sparse_maps_for_search_and_extract() {
        let source = "class Box {\n  take() {\n    return this.value;\n  }\n}\n";
        let lines = HashSet::from([2]);
        for _ in 0..2 {
            let compact = parse_file_for_code_blocks(source, "js", &lines, false, None).unwrap();
            assert_eq!((compact[0].start_row, compact[0].end_row), (1, 1));
            let full = parse_for_extraction(source, "js", &lines, false).unwrap();
            assert_eq!((full[0].start_row, full[0].end_row), (1, 3));
        }
    }

    #[test]
    fn javascript_search_and_extract_do_not_share_statement_boundaries() {
        let source = "function calculate() {\n  if (ready) {\n    compute();\n  }\n}\n";
        let lines = HashSet::from([3]);
        let search = || parse_file_for_code_blocks(source, "js", &lines, false, None).unwrap();
        let extract = || parse_for_extraction(source, "js", &lines, false).unwrap();
        let first = search();
        assert_eq!(first.len(), 1);
        assert!(first[0].start_row > 0);
        let enclosing = extract();
        assert_eq!(enclosing.len(), 1);
        assert_eq!((enclosing[0].start_row, enclosing[0].end_row), (0, 4));
        assert_eq!(search()[0].start_row, first[0].start_row);
        assert_eq!(extract()[0].start_row, 0);
    }

    #[test]
    fn local_declarations_keep_compact_search_spans_after_extraction() {
        let lines = HashSet::from([2]);
        for (extension, source) in [
            ("py", "def read(x):\n    value = x + 1\n    return value\n"),
            (
                "c",
                "int read(int x) {\n    int value = x + 1;\n    return value;\n}\n",
            ),
            (
                "cpp",
                "int read(int x) {\n    auto value = x + 1;\n    return value;\n}\n",
            ),
        ] {
            let extract = || parse_for_extraction(source, extension, &lines, false).unwrap();
            assert_eq!(extract()[0].start_row, 0);
            let search =
                parse_file_for_code_blocks(source, extension, &lines, false, None).unwrap();
            assert_eq!((search[0].start_row, search[0].end_row), (1, 1));
            assert_eq!(extract()[0].start_row, 0);
        }
    }

    #[test]
    fn cached_windows_do_not_hide_other_requested_lines() {
        let source = format!(
            "fn alpha() {{\n    work();\n}}\n{}fn beta() {{\n    done();\n}}\n",
            "\n".repeat(80)
        );
        let lookup = |lines: &[usize]| {
            let targets = lines.iter().copied().collect();
            let blocks = parse_file_for_code_blocks(&source, "rs", &targets, false, None).unwrap();
            let mut spans: Vec<_> = blocks.iter().map(|b| (b.start_row, b.end_row)).collect();
            spans.sort();
            spans
        };
        assert_eq!(lookup(&[2]), [(0, 2)]);
        assert_eq!(lookup(&[2, 85]), [(0, 2), (83, 85)]);
        assert_eq!(lookup(&[85]), [(83, 85)]);
    }

    #[test]
    fn sparse_sibling_filter_keeps_comment_targets_outside_requested_rows() {
        let mut content = String::new();
        let mut targets = HashSet::new();
        for i in 0..64 {
            targets.insert(i * 32);
            content.push_str(&format!(
                "// describe value {i}\n{}int value_{i};\n{}",
                "\n".repeat(12),
                "\n".repeat(18)
            ));
        }
        let language = get_language_impl("c").unwrap();
        let mut parser = TSParser::new();
        parser
            .set_language(&language.get_tree_sitter_language())
            .unwrap();
        let tree = parser.parse(&content, None).unwrap();
        let map = build_sparse_line_map(
            tree.root_node(),
            &targets.iter().map(|row| row + 1).collect(),
            language.as_ref(),
            content.as_bytes(),
            true,
            false,
            false,
        );
        assert_eq!(map.len(), targets.len());
        for line in targets {
            assert!(map.is_populated(line));
            assert!(!map.is_populated(line + 1));
            assert_eq!(
                map.get(line).unwrap().context_node_rows,
                Some((line + 13, line + 13))
            );
            assert!(map.get(line + 13).is_none());
        }
    }

    #[test]
    fn deep_method_chains_preserve_the_enclosing_block() {
        let content = format!(
            "def evaluate():\n    return (factory(){}\n    )\n",
            "\n        .step()".repeat(4000)
        );
        let language = get_language_impl("py").unwrap();
        let mut parser = TSParser::new();
        parser
            .set_language(&language.get_tree_sitter_language())
            .unwrap();
        let tree = parser.parse(&content, None).unwrap();
        assert!(!tree.root_node().has_error());
        let map = build_sparse_line_map(
            tree.root_node(),
            &HashSet::from([2, 2002, 4002]),
            language.as_ref(),
            content.as_bytes(),
            true,
            false,
            false,
        );
        for line in [1, 2001, 4001] {
            let item = map.get(line).unwrap();
            assert_eq!(item.context_node_kind.as_deref(), Some("block"));
        }
        assert!(map.get(1000).is_none());
    }

    #[test]
    fn sparse_comments_follow_the_next_declaration_and_keep_trailing_context() {
        let content = "// a\n// b\nint first;\n// c\nint second;\n// trailing\n";
        let language = get_language_impl("c").unwrap();
        let mut parser = TSParser::new();
        parser
            .set_language(&language.get_tree_sitter_language())
            .unwrap();
        let tree = parser.parse(content, None).unwrap();
        let map = build_sparse_line_map(
            tree.root_node(),
            &HashSet::from([1, 2, 4, 6]),
            language.as_ref(),
            content.as_bytes(),
            true,
            false,
            false,
        );
        for (comment, target) in [(0, 2), (1, 2), (3, 4), (5, 4)] {
            let info = map.get(comment).unwrap();
            assert!(info.is_comment);
            assert_eq!(info.context_node_kind.as_deref(), Some("declaration"));
            assert_eq!(info.context_node_rows, Some((target, target)));
        }
    }

    #[test]
    fn repeated_contexts_are_classified_once_per_tree_walk() {
        // Count work instead of relying on timing. Each declaration can be
        // classified once as a context and once on its own visit.
        struct Classifier(std::cell::Cell<usize>);
        impl LanguageImpl for Classifier {
            fn get_tree_sitter_language(&self) -> tree_sitter::Language {
                tree_sitter_c::LANGUAGE.into()
            }
            fn get_extension(&self) -> &'static str {
                "c"
            }
            fn is_acceptable_parent(&self, node: &Node) -> bool {
                node.kind() == "declaration"
            }
            fn is_test_node(&self, node: &Node, source: &[u8]) -> bool {
                if node.kind() != "declaration" {
                    return false;
                }
                self.0.set(self.0.get() + 1);
                node.utf8_text(source).unwrap().contains("fixture")
            }
        }
        let language = Classifier(std::cell::Cell::new(0));
        let comments = "// documented\n".repeat(100);
        let src = format!("{comments}int fixture;\n{comments}int ordinary;\n");
        let mut parser = TSParser::new();
        parser
            .set_language(&language.get_tree_sitter_language())
            .unwrap();
        let tree = parser.parse(&src, None).unwrap();
        for allow in [true, false] {
            language.0.set(0);
            let map = build_sparse_line_map(
                tree.root_node(),
                &(1..=202).collect(),
                &language,
                src.as_bytes(),
                allow,
                false,
                false,
            );
            for i in [0, 52, 99, 101, 171, 200] {
                assert_eq!(map.get(i).unwrap().context_node_is_test, Some(i < 100));
            }
            assert_eq!(language.0.get(), if allow { 2 } else { 4 });
        }
    }

    #[test]
    fn comment_lookup_scans_an_unmatched_sibling_suffix_only_once() {
        // Count inspected nodes instead of imposing a wall-clock limit.
        struct NoDeclarations(std::cell::Cell<usize>);
        impl LanguageImpl for NoDeclarations {
            fn get_tree_sitter_language(&self) -> tree_sitter::Language {
                tree_sitter_c::LANGUAGE.into()
            }
            fn get_extension(&self) -> &'static str {
                "c"
            }
            fn is_acceptable_parent(&self, _: &Node) -> bool {
                self.0.set(self.0.get() + 1);
                false
            }
            fn is_test_node(&self, _: &Node, _: &[u8]) -> bool {
                false
            }
        }

        let language = NoDeclarations(std::cell::Cell::new(0));
        let mut parser = TSParser::new();
        parser
            .set_language(&language.get_tree_sitter_language())
            .unwrap();
        let source = "// docs\nint item;\n".repeat(128);
        let tree = parser.parse(&source, None).unwrap();
        let root = tree.root_node();
        let children: Vec<_> = root.children(&mut root.walk()).collect();
        let mut contexts = CommentContexts::new(&children, root, Some(root));
        assert_eq!(contexts.for_comment(0, &language), Some(root));
        let first_scan = language.0.get();
        assert!(first_scan >= 128);
        let mut count = 1;
        for (index, &node) in children.iter().enumerate().skip(1) {
            if is_comment(node) {
                assert_eq!(contexts.for_comment(index, &language), Some(root));
                count += 1;
            }
        }
        assert_eq!(count, 128);
        assert_eq!(language.0.get(), first_scan);
    }

    #[test]
    fn test_parse_file_unsupported_language_returns_empty() {
        // Test that parsing an unsupported language returns empty blocks instead of error
        let content = r#"
        # Terraform configuration
        resource "aws_instance" "example" {
          ami           = "ami-0c55b159cbfafe1f0"
          instance_type = "t2.micro"
        }
        "#;

        let mut line_numbers = HashSet::new();
        line_numbers.insert(3); // Line with 'resource'

        // .tf extension is not supported by tree-sitter
        let result = parse_file_for_code_blocks(
            content,
            "tf", // Terraform extension, not supported
            &line_numbers,
            false, // allow_tests
            None,  // term_matches
        );

        // Should return Ok with empty vector, not an error
        assert!(result.is_ok(), "Should not error for unsupported language");
        let blocks = result.unwrap();
        assert_eq!(
            blocks.len(),
            0,
            "Should return empty blocks for unsupported language"
        );
    }

    #[test]
    fn test_parse_file_supported_language_returns_blocks() {
        // Test that parsing a supported language returns appropriate blocks
        let content = r#"fn main() {
    println!("Hello, world!");
}

fn test_function() {
    assert_eq!(1, 1);
}"#;

        let mut line_numbers = HashSet::new();
        line_numbers.insert(2); // Line inside main function

        let result = parse_file_for_code_blocks(
            content,
            "rs", // Rust extension, supported
            &line_numbers,
            false, // allow_tests
            None,  // term_matches
        );

        assert!(result.is_ok(), "Should succeed for supported language");
        let blocks = result.unwrap();
        assert!(
            !blocks.is_empty(),
            "Should return code blocks for supported language"
        );

        // Check that we found a function block
        let has_function = blocks
            .iter()
            .any(|b| b.node_type == "function_item" || b.node_type == "function");
        assert!(has_function, "Should find a function block");
    }
}
