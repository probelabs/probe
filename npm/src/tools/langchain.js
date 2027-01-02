/**
 * Tools for LangChain
 * @module tools/langchain
 */

import { search } from '../search.js';
import { query } from '../query.js';
import { extract } from '../extract.js';
import { ParameterError } from '../utils/error-types.js';
import { searchSchema, querySchema, extractSchema, searchDescription, queryDescription, extractDescription, parseTargets } from './common.js';

// LangChain tool for searching code
export function createSearchTool(options = {}) {
	const { cwd } = options;

	return {
		name: 'search',
		description: searchDescription,
		schema: searchSchema,
		func: async ({ query: searchQuery, path, allow_tests, exact, maxResults, maxTokens = 20000, language, session, nextPage }) => {
			try {
				const results = await search({
					query: searchQuery,
					path,
					cwd, // Working directory for resolving relative paths
					allowTests: allow_tests ?? true,
					exact,
					json: false,
					maxResults,
					maxTokens,
					language,
					session,
					nextPage
				});

				return results;
			} catch (error) {
				console.error('Error executing search command:', error);
				return `Error executing search command: ${error.message}`;
			}
		}
	};
}

// LangChain tool for querying code
export function createQueryTool(options = {}) {
	const { cwd } = options;

	return {
		name: 'query',
		description: queryDescription,
		schema: querySchema,
		func: async ({ pattern, path, language, allow_tests }) => {
			try {
				const results = await query({
					pattern,
					path,
					cwd, // Working directory for resolving relative paths
					language,
					allowTests: allow_tests ?? true,
					json: false
				});

				return results;
			} catch (error) {
				console.error('Error executing query command:', error);
				return `Error executing query command: ${error.message}`;
			}
		}
	};
}

// LangChain tool for extracting code
export function createExtractTool(options = {}) {
	const { cwd } = options;

	return {
		name: 'extract',
		description: extractDescription,
		schema: extractSchema,
		func: async ({ targets, input_content, line, end_line, allow_tests, exact_lines, bounded_lines, context_lines, format }) => {
			try {
				if ((exact_lines || bounded_lines) && (input_content != null || !targets?.trim())) {
					return 'Literal ranges require explicit file:start-end targets without input_content.';
				}
				// Split targets on whitespace to support multiple targets in one call
				const files = parseTargets(targets, exact_lines || bounded_lines);

				const results = await extract({
					files,
					exactLines: exact_lines,
					boundedLines: bounded_lines,
					cwd, // Working directory for resolving relative paths
					allowTests: allow_tests ?? true,
					contextLines: context_lines,
					format
				});

				return results;
			} catch (error) {
				if (!(error instanceof ParameterError)) console.error('Error executing extract command:', error);
				return `Error executing extract command: ${error.message}`;
			}
		}
	};
}