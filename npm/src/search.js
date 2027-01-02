/**
 * Search functionality for the probe package
 * @module search
 */

import { execFile } from 'child_process';
import { promisify, stripVTControlCharacters } from 'util';
import { getBinaryPath, buildCliArgs, getCleanEnv } from './utils.js';
import { validateCwdPath } from './utils/path-validation.js';
import { ParameterError, ProbeError, TimeoutError, categorizeError } from './utils/error-types.js';

const execFileAsync = promisify(execFile);
const QUERY_HELP = 'Use a nonempty query. Quote exact identifiers and join separate terms with AND or OR.';

/**
 * Flag mapping for search options
 * Maps option keys to command-line flags
 */
const SEARCH_FLAG_MAP = {
	filesOnly: '--files-only',
	ignore: '--ignore',
	excludeFilenames: '--exclude-filenames',
	reranker: '--reranker',
	frequencySearch: '--frequency',
	exact: '--exact',
	strictElasticSyntax: '--strict-elastic-syntax',
	maxResults: '--max-results',
	maxBytes: '--max-bytes',
	maxTokens: '--max-tokens',
	allowTests: '--allow-tests',
	noMerge: '--no-merge',
	mergeThreshold: '--merge-threshold',
	session: '--session',
	timeout: '--timeout',
	language: '--language',
	format: '--format',
	lsp: '--lsp'
};

// Older binaries wrap ranked session JSON in a banner and, on later pages,
// a deduplication notice. Only accept this exact envelope for the requested
// session. Never search arbitrary output for something that looks like JSON.
function parseSearchJson(stdout, session) {
	if (typeof session !== 'string' || !stdout.startsWith('Session ID: ')) {
		return JSON.parse(stdout);
	}

	const end = stdout.indexOf('\n');
	if (end < 0) throw new SyntaxError('Incomplete session header');
	const banner = stdout.slice(0, end).replace(/\r$/, '');
	if (session === 'new' || session === '') {
		const generated = /^Session ID: ([0-9a-f]{4}) \(generated - ALWAYS USE IT in future sessions for caching\)$/.exec(banner);
		if (!generated) throw new SyntaxError('Unexpected generated session header');
		session = generated[1];
	} else if (banner !== `Session ID: ${session}`) {
		throw new SyntaxError('Unexpected session header');
	}

	const body = stdout.slice(end + 1).replace(
		/\r?\n\r?\nFiltered already-seen blocks \(session deduplication\): [1-9]\d*\r?\n?$/, ''
	);
	const page = JSON.parse(body);
	if (!Array.isArray(page?.results) || page.summary?.count !== page.results.length ||
		('session' in page && page.session !== session)) {
		throw new SyntaxError('Unexpected session search result');
	}
	return { ...page, session };
}

/**
 * Search code in a specified directory
 *
 * @param {Object} options - Search options
 * @param {string|string[]} options.path - One literal path or an array of search roots
 * @param {string} [options.cwd] - Working directory for resolving relative paths (defaults to process.cwd())
 * @param {string|string[]} options.query - Search query or queries
 * @param {string} [options.format] - Native output format. JSON responses are parsed.
 * @param {boolean} [options.filesOnly] - Only output file paths
 * @param {string[]} [options.ignore] - Patterns to ignore
 * @param {boolean} [options.excludeFilenames] - Exclude filenames from search
 * @param {string} [options.reranker] - Reranking method ('hybrid', 'hybrid2', 'bm25', 'tfidf')
 * @param {boolean} [options.frequencySearch] - Use frequency-based search
 * @param {boolean} [options.exact] - Perform exact search without tokenization (case-insensitive)
 * @param {boolean} [options.strictElasticSyntax] - Enforce strict ElasticSearch query syntax (require explicit AND/OR operators and quotes)
 * @param {number} [options.maxResults] - Maximum number of results
 * @param {number} [options.maxBytes] - Maximum bytes to return
 * @param {number} [options.maxTokens] - Maximum tokens to return
 * @param {boolean} [options.allowTests] - Include test files
 * @param {boolean} [options.noMerge] - Don't merge adjacent blocks
 * @param {number} [options.mergeThreshold] - Merge threshold
 * @param {string} [options.session] - Session ID for pagination. Use 'new' to start a session.
 *   Omit for a fresh search. Ranked session JSON includes the active ID in
 *   the top-level session field.
 * @param {number} [options.timeout] - Timeout in seconds (default: 30)
 * @param {string} [options.language] - Limit search to files of a specific programming language
 * @param {boolean} [options.lsp] - Use LSP (Language Server Protocol) for enhanced symbol information
 * @param {Object} [options.binaryOptions] - Options for getting the binary
 * @param {boolean} [options.binaryOptions.forceDownload] - Force download even if binary exists
 * @param {string} [options.binaryOptions.version] - Specific version to download
 * @param {boolean} [options.json] - Return results as parsed JSON instead of string
 * @returns {Promise<string|Object>} - Search results as string or parsed JSON
 * @throws {Error} If the search fails
 */
export async function search(options, path = '.', settings = {}) {
	if (typeof options === 'string') {
		if (typeof path !== 'string' || !path) throw new Error('Path is required');
		const { maxResults, timeout, allowTests } = settings;
		options = { query: options, path, maxResults, timeout, allowTests };
	}
	return runSearch(options);
}

// Internal to searchAll. Preserve the public SDK return type while letting
// a paged scan stop if the native command could not advance its session.
export async function searchPage(options) {
	return runSearch(options, true);
}

async function runSearch(options, paginated = false) {
	// Keep literal paths intact. An empty list would make the CLI search cwd.
	const paths = Array.isArray(options?.path) ? [...options.path] : [options?.path];
	if (!paths.length || paths.some(p => typeof p !== 'string' || !p.length)) {
		throw new Error('Path is required');
	}

	// An empty array would shift the path into the query position.
	const query = Array.isArray(options.query) ? options.query[0] : options.query;
	if (!query) {
		throw new ParameterError('Query is required', {
			suggestion: QUERY_HELP
		});
	}

	// Get the binary path
	const binaryPath = await getBinaryPath(options.binaryOptions || {});

	// Build CLI arguments from options
	const cliArgs = buildCliArgs(options, SEARCH_FLAG_MAP);
	const session = options.session;

	// Derive defaults without mutating options reused across calls.
	const wantsJson = options.format ? options.format === 'json' : Boolean(options.json);
	if (wantsJson && !options.format) cliArgs.push('--format', 'json');

	// buildCliArgs omits false, but forwards a numeric zero.
	const defaultBudget = options.maxTokens == null || options.maxTokens === false;
	const maxTokens = defaultBudget ? 20000 : options.maxTokens;
	const timeout = options.timeout || 30;
	if (defaultBudget) cliArgs.push('--max-tokens', String(maxTokens));
	if (!options.timeout) cliArgs.push('--timeout', '30');

	// Ensure language is properly passed if provided
	if (options.language) {
		// Ensure language flag is in cliArgs
		if (!cliArgs.includes('--language')) {
			cliArgs.push('--language', options.language);
		}
	}

	// Ensure exact search is properly passed if enabled
	if (options.exact) {
		// Ensure exact flag is in cliArgs
		if (!cliArgs.includes('--exact')) {
			cliArgs.push('--exact');
		}
	}

	// Get the working directory (cwd option for resolving relative paths)
	// Validate and normalize the path to prevent path traversal attacks
	const cwd = await validateCwdPath(options.cwd);

	// Create a single log record with all search parameters (only in debug mode)
	if (process.env.DEBUG === '1') {
		let logMessage = `\nSearch: query="${query}" path="${options.path}"`;
		if (options.cwd) logMessage += ` cwd="${options.cwd}"`;
		if (options.maxResults) logMessage += ` maxResults=${options.maxResults}`;
		logMessage += ` maxTokens=${maxTokens}`;
		logMessage += ` timeout=${timeout}`;
		if (options.allowTests) logMessage += " allowTests=true";
		if (options.language) logMessage += ` language=${options.language}`;
		if (options.exact) logMessage += " exact=true";
		if (options.session) logMessage += ` session=${options.session}`;
		console.error(logMessage);
	}
	// Build argument array for secure execution (no shell injection)
	const args = ['search', ...cliArgs];

	// Pass each root as one argument, even if it contains spaces or commas.
	args.push('--', query, ...paths);

	// Debug logs
	if (process.env.DEBUG === '1') {
		console.error(`Executing: ${binaryPath} ${args.join(' ')}`);
	}

	try {
		// Native DEBUG writes diagnostics to stdout, which corrupts structured
		// responses and makes identical pages differ. Direct text searches keep it.
		const env = getCleanEnv();
		if (paginated || wantsJson || options.format === 'xml' || options.format === 'outline-xml') {
			delete env.DEBUG;
		}

		// Execute with execFile (no shell, prevents command injection)
		const { stdout, stderr } = await execFileAsync(binaryPath, args, {
			cwd,
			env,
			timeout: timeout * 1000, // Convert seconds to milliseconds
			maxBuffer: 50 * 1024 * 1024 // 50MB buffer for large outputs
		});

		// Log after executing
		// console.error(`Command executed successfully`);

		if (stderr && process.env.DEBUG) {
			console.error(`stderr: ${stderr}`);
		}

		// Count results, tokens, and bytes
		let resultCount = 0;
		let tokenCount = 0;
		let bytesCount = 0;

		// Try to count results from stdout
		const lines = stdout.split('\n');
		for (const line of lines) {
			if (line.startsWith('```') && !line.includes('```language')) {
				resultCount++;
			}
		}

		// Look for the specific "Total bytes returned: X" line in the output
		const totalBytesMatch = stdout.match(/Total bytes returned:\s*(\d+)/i);
		if (totalBytesMatch && totalBytesMatch[1]) {
			bytesCount = parseInt(totalBytesMatch[1], 10);
		}

		// Look for the specific "Total tokens returned: X" line in the output
		const totalTokensMatch = stdout.match(/Total tokens returned:\s*(\d+)/i);
		if (totalTokensMatch && totalTokensMatch[1]) {
			tokenCount = parseInt(totalTokensMatch[1], 10);
		} else {
			// Try other patterns if the specific format isn't found
			const tokenMatch = stdout.match(/Tokens:?\s*(\d+)/i) ||
				stdout.match(/(\d+)\s*tokens/i) ||
				stdout.match(/token count:?\s*(\d+)/i);

			if (tokenMatch && tokenMatch[1]) {
				tokenCount = parseInt(tokenMatch[1], 10);
			} else {
				// If we still can't find the token count, use the default maxTokens value
				// This is a fallback, but the command should be returning the actual count
				tokenCount = maxTokens;
			}
		}

		// Log the results count, token count, and bytes count (only in debug mode)
		if (process.env.DEBUG === '1') {
			let resultsMessage = `\nSearch results: ${resultCount} matches, ${tokenCount} tokens`;
			if (bytesCount > 0) {
				resultsMessage += `, ${bytesCount} bytes`;
			}
			console.error(resultsMessage);
		}

		if (paginated) {
			const cacheFailed = /^Error (?:adding (?:merged )?results to cache|caching displayed results):/m.test(stderr);
			return { text: stdout, cacheFailed };
		}

		// Parse JSON if requested
		if (wantsJson) {
			try {
				return parseSearchJson(stdout, session);
			} catch (error) {
				console.error('Error parsing JSON output:', error);
				return stdout; // Fall back to string output
			}
		}

		return stdout;
	} catch (error) {
		// execFile attaches the command and partial output to the error.
		// Retain access for callers without including it in logs or JSON.
		function withOriginalError(failure) {
			Object.defineProperty(failure, 'originalError', { value: error, enumerable: false });
			return failure;
		}

		if (error.code === 'ERR_CHILD_PROCESS_STDIO_MAXBUFFER') {
			throw withOriginalError(new ProbeError(error.message, {
				recoverable: true,
				details: { code: error.code, signal: error.signal },
				suggestion: 'Narrow the search scope or reduce the result limit.'
			}));
		}
		if (error.code === 'ETIMEDOUT' || error.killed) {
			const timeoutMessage = `Search operation timed out after ${timeout} seconds`;
			console.error(timeoutMessage);
			throw withOriginalError(new TimeoutError(timeoutMessage, {
				suggestion: 'The search operation timed out. Try a more specific query, reduce the search scope, or increase the timeout.',
				details: {
					timeout,
					query: options.query,
					path: options.path
				}
			}));
		}

		// execFile embeds the command (including --timeout) in error.message.
		// Use the native diagnostic for CLI exits, never the command line.
		if (error.signal || typeof error.code === 'number') {
			const diagnostic = stripVTControlCharacters(String(error.stderr ?? '')).trim();
			if (error.signal) {
				throw withOriginalError(new ProbeError(diagnostic || `Search terminated by ${error.signal}`, {
					details: { signal: error.signal }
				}));
			}

			const message = diagnostic || `Search exited with status ${error.code}.`;
			const details = { code: error.code };
			// Clap reports usage errors with status 2, including argument
			// conflicts and diagnostics with terminal colors.
			if (error.code === 2) {
				throw withOriginalError(new ParameterError(message, { details }));
			}
			// The strict query validator runs after argument parsing and exits with status 1.
			if (error.code === 1 && options.strictElasticSyntax && (
				message === 'Error: Query cannot be empty' ||
				message.startsWith('Error: Vague query format detected. When using --strict-elastic-syntax:') ||
				(message.startsWith("Error: Term '") &&
					message.includes("' contains special characters (snake_case, camelCase, etc.) and should be wrapped in quotes."))
			)) {
				throw withOriginalError(new ParameterError(message, {
					details,
					suggestion: QUERY_HELP
				}));
			}
			if (/^[ \t]*(?:error:[ \t]+)?Search operation timed out after \d+ seconds\.?[ \t]*$/im.test(message)) {
				throw withOriginalError(new TimeoutError(message, { details }));
			}
			if (/path does not exist|no such file or directory|not a directory|permission denied/i.test(message)) {
				const pathError = categorizeError(new Error(message));
				pathError.details = details;
				throw withOriginalError(pathError);
			}
			throw withOriginalError(new ProbeError(message, { details }));
		}

		// Categorize and enhance the error
		const structuredError = categorizeError(error);
		structuredError.details = {
			...structuredError.details,
			binary: binaryPath,
			args: args.join(' '),
			cwd: cwd
		};
		throw structuredError;
	}
}
