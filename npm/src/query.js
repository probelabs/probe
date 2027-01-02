/**
 * Query functionality for the probe package
 * @module query
 */

import { execFile } from 'child_process';
import { promisify } from 'util';
import { getBinaryPath, buildCliArgs, getCleanEnv } from './utils.js';
import { validateCwdPath } from './utils/path-validation.js';

const execFileAsync = promisify(execFile);

/**
 * Flag mapping for query options
 * Maps option keys to command-line flags
 */
const QUERY_FLAG_MAP = {
	language: '--language',
	allowTests: '--allow-tests',
	withContext: '--with-context',
	maxResults: '--max-results',
	format: '--format'
};

/**
 * Query code in a specified directory using tree-sitter patterns
 * 
 * @param {Object} options - Query options
 * @param {string} options.path - Path to search in
 * @param {string} [options.cwd] - Working directory for resolving relative paths (defaults to process.cwd())
 * @param {string} options.pattern - The ast-grep pattern to search for
 * @param {string} [options.language] - Programming language to search in
 * @param {string[]} [options.ignore] - Patterns to ignore
 * @param {boolean} [options.allowTests] - Include test files
 * @param {boolean} [options.withContext] - Include owning source-block context in JSON output
 * @param {number} [options.maxResults] - Maximum number of results
 * @param {string} [options.format] - Output format ('markdown', 'plain', 'json', 'color')
 * @param {Object} [options.binaryOptions] - Options for getting the binary
 * @param {boolean} [options.binaryOptions.forceDownload] - Force download even if binary exists
 * @param {string} [options.binaryOptions.version] - Specific version to download
 * @param {boolean} [options.json] - Return results as parsed JSON instead of string
 * @returns {Promise<string|Object>} - Query results as string or parsed JSON
 * @throws {Error} If the query fails
 */
export async function query(options, path = '.', settings = {}) {
	if (typeof options === 'string') {
		const { language, maxResults } = settings;
		options = { pattern: options, path, language, maxResults };
	}
	if (typeof options?.path !== 'string' || !options.path) {
		throw new Error('Path is required');
	}

	if (typeof options.pattern !== 'string' || !options.pattern) {
		throw new Error('Pattern is required');
	}

	const ignore = options.ignore == null ? [] :
		(Array.isArray(options.ignore) ? options.ignore : [options.ignore]);
	if (ignore.some(pattern => typeof pattern !== 'string' || !pattern)) {
		throw new TypeError('Ignore patterns must be non-empty strings');
	}

	// Get the binary path
	const binaryPath = await getBinaryPath(options.binaryOptions || {});

	// Build CLI arguments from options
	const cliArgs = buildCliArgs(options, QUERY_FLAG_MAP);

	// Keep each pattern intact, including leading dashes and spaces.
	for (const pattern of ignore) cliArgs.push(`--ignore=${pattern}`);

	// If json option is true, override format to json
	if (options.json && !options.format) {
		cliArgs.push('--format', 'json');
	}

	// Keep patterns and paths literal, even when they start with a dash.
	const args = ['query', ...cliArgs, '--', options.pattern, options.path];

	// Get the working directory (cwd option for resolving relative paths)
	// Validate and normalize the path to prevent path traversal attacks
	const cwd = await validateCwdPath(options.cwd);

	// Create a single log record with all query parameters (only in debug mode)
	if (process.env.DEBUG === '1') {
		let logMessage = `Query: pattern="${options.pattern}" path="${options.path}"`;
		if (options.cwd) logMessage += ` cwd="${options.cwd}"`;
		if (options.language) logMessage += ` language=${options.language}`;
		if (options.maxResults) logMessage += ` maxResults=${options.maxResults}`;
		if (options.allowTests) logMessage += " allowTests=true";
		console.error(logMessage);
	}

	try {
		const { stdout, stderr } = await execFileAsync(binaryPath, args, { cwd, env: getCleanEnv() });

		if (stderr) {
			console.error(`stderr: ${stderr}`);
		}

		// Count results
		let resultCount = 0;

		// Try to count results from stdout
		const lines = stdout.split('\n');
		for (const line of lines) {
			if (line.startsWith('```') && !line.includes('```language')) {
				resultCount++;
			}
		}

		// Log the results count (only in debug mode)
		if (process.env.DEBUG === '1') {
			console.error(`Query results: ${resultCount} matches`);
		}

		// Parse JSON if requested or if format is json
		if (options.json || options.format === 'json') {
			try {
				return JSON.parse(stdout);
			} catch (error) {
				console.error('Error parsing JSON output:', error);
				return stdout; // Fall back to string output
			}
		}

		return stdout;
	} catch (error) {
		// Enhance error message with command details
		const errorMessage = `Error executing query command: ${error.message}\nCommand: ${binaryPath} ${args.join(' ')}\nCwd: ${cwd}`;
		throw new Error(errorMessage);
	}
}
