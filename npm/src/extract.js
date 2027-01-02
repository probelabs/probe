/**
 * Extract functionality for the probe package
 * @module extract
 */

import { execFile, spawn } from 'child_process';
import { promisify } from 'util';
import { getBinaryPath, buildCliArgs, getCleanEnv } from './utils.js';
import { validateCwdPath } from './utils/path-validation.js';
import { ParameterError } from './utils/error-types.js';

const execFileAsync = promisify(execFile);

/**
 * Flag mapping for extract options
 * Maps option keys to command-line flags
 */
const EXTRACT_FLAG_MAP = {
	allowTests: '--allow-tests',
	contextLines: '--context',
	exactLines: '--exact-lines',
	boundedLines: '--bounded-lines',
	format: '--format',
	inputFile: '--input-file',
	lsp: '--lsp'
};

function rangeError(message) {
	return new ParameterError(message, {
		suggestion: 'Retry with the corrected file:start-end range and include all other targets from the original request.'
	});
}

function nativeRangeDiagnostic(error) {
	// Only inspect native validation failures. execFile's message also contains
	// the command, where an arbitrary target can look like a diagnostic.
	if (error.code !== 1 || error.signal || error.killed) return;
	const diagnostic = String(error.stderr ?? '').trim();
	if (/^Error: Invalid line range \d+-\d+$/u.test(diagnostic)) {
		return diagnostic.slice('Error: '.length);
	}
	if (/^Error: --(?:exact|bounded)-lines requires file:start-end targets, got /u.test(diagnostic)) {
		return 'Invalid file:start-end target. Use positive line numbers with start <= end.';
	}
	// Match the complete debug-quoted path before interpreting native range advice.
	const match = /^Error: Error processing file ("(?:[^"\\\r\n]|\\.)*"): (.+)$/u.exec(diagnostic);
	if (!match) return;
	const [, file, detail] = match;
	if (/^Line range \d+-\d+ exceeds the file \(last line \d+\)\. Retry with .+:\d+-\d+$/u.test(detail)) return detail;
	if (/^Line range \d+-\d+ exceeds the file \(last line \d+\)\. Search again for a current location\.$/u.test(detail) ||
		/^Target \d+ \(\d+-\d+\)(?: exceeds 256 KiB\.|: line \d+ alone exceeds 256 KiB\.)/u.test(detail) ||
		detail === 'Range starts beyond 16 MiB') {
		return file + ': ' + detail;
	}
}

/**
 * Extract code blocks from files
 *
 * @param {Object} options - Extract options
 * @param {string[]} [options.files] - Files to extract from (can include line numbers with colon, e.g., "/path/to/file.rs:10")
 * @param {string} [options.inputFile] - Path to a file containing unstructured text to extract file paths from
 * @param {string|Buffer} [options.content] - Content to pipe to stdin (e.g., git diff output). The CLI reads stdin only when inputFile and files are absent.
 * @param {string} [options.cwd] - Working directory for resolving relative file paths
 * @param {boolean} [options.allowTests] - Include test files
 * @param {number} [options.contextLines] - Number of context lines to include
 * @param {boolean} [options.exactLines] - Read file:start-end selectors literally. All requested lines must exist.
 * @param {boolean} [options.boundedLines] - Read file:start-end through end or EOF. Start must exist.
 * @param {number} [options.timeout] - Native execution deadline in seconds. Omit or set zero for none.
 * @param {boolean} [options.suppressNativeDebug] - Keep native diagnostics out of text replies (used by MCP)
 * @param {string} [options.format] - Output format ('markdown', 'plain', 'json', 'xml')
 * @param {boolean} [options.lsp] - Use LSP (Language Server Protocol) for call hierarchy and reference graphs
 * @param {Object} [options.binaryOptions] - Options for getting the binary
 * @param {boolean} [options.binaryOptions.forceDownload] - Force download even if binary exists
 * @param {string} [options.binaryOptions.version] - Specific version to download
 * @param {boolean} [options.json] - Return results as parsed JSON instead of string
 * @returns {Promise<string|Object>} - Extracted code as string or parsed JSON
 * @throws {Error} If the extraction fails
 */
export async function extract(options, path = '.', settings = {}) {
	if (Array.isArray(options)) {
		if (typeof path !== 'string' || !path) throw new Error('Path is required');
		const { contextLines, exactLines, boundedLines, format } = settings;
		options = { files: options, cwd: path, contextLines, exactLines, boundedLines, format };
	}
	if (!options) {
		throw new Error('Options object is required');
	}

	// Either files, inputFile, or content must be provided
	const hasFiles = options.files && Array.isArray(options.files) && options.files.length > 0;
	const hasInputFile = !!options.inputFile;
	const hasContent = options.content !== undefined && options.content !== null;

	for (const flag of ['exactLines', 'boundedLines']) {
		if (options[flag] !== undefined && typeof options[flag] !== 'boolean') {
			throw new TypeError(flag + ' must be a boolean');
		}
	}
	if (options.exactLines && options.boundedLines) {
		throw new ParameterError('Choose either exactLines or boundedLines.');
	}
	const literal = options.exactLines || options.boundedLines;
	if (literal) {
		const mode = options.exactLines ? 'exactLines' : 'boundedLines';
		if (!hasFiles || hasInputFile || hasContent) {
			throw rangeError(mode + ' requires explicit file:start-end selectors in files without inputFile or content');
		}
		if (!options.files.every(file => typeof file === 'string' && /^.+:\d+-\d+$/u.test(file))) {
			throw rangeError(mode + ' requires file:start-end targets. Use file:42-42 for one line.');
		}
		if (options.contextLines != null && options.contextLines !== 0) {
			throw new ParameterError(mode + ' cannot include additional contextLines');
		}
		if (options.format === 'outline-diff') throw new ParameterError(mode + ' cannot use outline-diff');
	}

	if (!hasFiles && !hasInputFile && !hasContent) {
		throw new Error('Extract requires one of: "files" (array of file paths), "inputFile" (path to input file), or "content" (string/buffer for stdin)');
	}

	const seconds = options.timeout ?? 0;
	const timeoutMs = Math.ceil(seconds * 1000);
	if (!Number.isFinite(seconds) || seconds < 0 || timeoutMs > 2147483647) {
		throw new Error('Extract timeout must be between 0 and 2147483.647 seconds');
	}

	// Get the binary path
	const binaryPath = await getBinaryPath(options.binaryOptions || {});

	// Build CLI arguments from options (excluding content which goes via stdin)
	const filteredOptions = { ...options };
	delete filteredOptions.content;
	const cliArgs = buildCliArgs(filteredOptions, EXTRACT_FLAG_MAP);

	// If json option is true, override format to json
	if (options.json && !options.format) {
		cliArgs.push('--format', 'json');
	}

	// Both execFile and spawn pass each selector directly as one argument.
	if (hasFiles) {
		// A literal range may start with a dash.
		if (literal) cliArgs.push('--');
		for (const file of options.files) {
			cliArgs.push(file);
		}
	}

	// Get the working directory (cwd option sets working directory for relative file resolution)
	// Validate and normalize the path to prevent path traversal attacks
	const cwd = await validateCwdPath(options.cwd);

	// Create a single log record with all extract parameters (only in debug mode)
	if (process.env.DEBUG === '1') {
		let logMessage = `\nExtract:`;
		if (options.files && options.files.length > 0) {
			logMessage += ` files="${options.files.join(', ')}"`;
		}
		if (options.inputFile) logMessage += ` inputFile="${options.inputFile}"`;
		if (options.content) logMessage += ` content=(${typeof options.content === 'string' ? options.content.length : options.content.byteLength} bytes)`;
		if (options.cwd) logMessage += ` cwd="${cwd}"`;
		if (options.allowTests) logMessage += " allowTests=true";
		if (options.contextLines) logMessage += ` contextLines=${options.contextLines}`;
		if (options.format) logMessage += ` format=${options.format}`;
		if (options.json) logMessage += " json=true";
		console.error(logMessage);
	}

	// Symbol extraction can print native debug messages before the response.
	// Keep them out of structured output for both launch paths.
	const env = getCleanEnv();
	if (literal || options.suppressNativeDebug || (options.format ? ['json', 'xml', 'outline-xml'].includes(options.format) : options.json)) {
		delete env.DEBUG;
	}

	// Apply an explicit deadline to the native process on both transports.
	const launch = { cwd, env };
	if (timeoutMs) launch.signal = AbortSignal.timeout(timeoutMs);
	const args = ['extract', ...cliArgs];

	try {
		if (hasContent) {
			// The CLI does not read stdin for explicit selectors or an input file.
			const stdin = hasFiles || hasInputFile ? undefined : options.content;
			return await extractWithStdin(binaryPath, cliArgs, stdin, options, launch);
		}
		// Several valid 256 KiB ranges can exceed Node's 1 MiB default.
		// Use the same buffered response limit as search for literal reads.
		if (literal) launch.maxBuffer = 50 * 1024 * 1024;
		const { stdout, stderr } = await execFileAsync(binaryPath, args, launch);

		if (stderr) {
			console.error(`stderr: ${stderr}`);
		}

		return processExtractOutput(stdout, options);
	} catch (error) {
		if (launch.signal?.aborted) {
			throw new Error(`Extract timed out after ${seconds}s`, { cause: error });
		}
		if (hasContent) throw error;
		if (literal) {
			if (error.code === 'ERR_CHILD_PROCESS_STDIO_MAXBUFFER') {
				throw new ParameterError('Literal extraction exceeded the 50 MiB SDK response limit. Split the targets into smaller batches.');
			}
			const diagnostic = nativeRangeDiagnostic(error);
			if (diagnostic) {
				if (diagnostic.includes('Search again for a current location.') ||
					diagnostic.includes('alone exceeds 256 KiB') || diagnostic.includes('beyond 16 MiB')) {
					throw new ParameterError(diagnostic);
				}
				throw rangeError(diagnostic);
			}
		}
		const command = [binaryPath, ...args].join(' ');
		const errorMessage = `Error executing extract command: ${error.message}\nCommand: ${command}\nCwd: ${cwd}`;
		throw new Error(errorMessage);
	}
}

/**
 * Extract with content piped to stdin
 * @private
 */
function extractWithStdin(binaryPath, cliArgs, content, options, launch) {
	return new Promise((resolve, reject) => {
		const childProcess = spawn(binaryPath, ['extract', ...cliArgs], {
			stdio: ['pipe', 'pipe', 'pipe'],
			...launch
		});

		let stdout = '';
		let stderr = '';

		// A child process may split a UTF-8 character across data events.
		childProcess.stdout.setEncoding('utf8').on('data', (data) => {
			stdout += data;
		});
		childProcess.stderr.setEncoding('utf8').on('data', (data) => {
			stderr += data;
		});

		// The CLI can exit before consuming the pipe. Prefer its diagnostic
		// on failure, and never report success after a failed write.
		let stdinError;
		childProcess.stdin.on('error', (error) => {
			stdinError = error;
		});

		// Handle process exit
		childProcess.on('close', (code) => {
			if (stderr && process.env.DEBUG === '1') {
				console.error(`stderr: ${stderr}`);
			}

			if (code !== 0) {
				reject(new Error(`Extract command failed with exit code ${code}: ${stderr}`));
				return;
			}

			if (stdinError) {
				reject(stdinError);
				return;
			}

			try {
				const result = processExtractOutput(stdout, options);
				resolve(result);
			} catch (error) {
				reject(error);
			}
		});

		// Handle errors
		childProcess.on('error', (error) => {
			reject(new Error(`Failed to spawn extract process: ${error.message}`));
		});

		childProcess.stdin.end(content);
	});
}

/**
 * Process extract output and add token usage information
 * @private
 */
function processExtractOutput(stdout, options) {
	// Parse the output to extract token usage information
	let tokenUsage = {
		requestTokens: 0,
		responseTokens: 0,
		totalTokens: 0
	};

	// Calculate approximate request tokens
	if (options.files && Array.isArray(options.files)) {
		tokenUsage.requestTokens = options.files.join(' ').length / 4;
	} else if (options.inputFile) {
		tokenUsage.requestTokens = options.inputFile.length / 4;
	} else if (options.content) {
		const contentLength = typeof options.content === 'string'
			? options.content.length
			: options.content.byteLength;
		tokenUsage.requestTokens = contentLength / 4;
	}

	// Use native metadata for JSON. Extracted code can contain a literal text footer.
	if (options.json || options.format === 'json') {
		try {
			const jsonOutput = JSON.parse(stdout);
			if (!jsonOutput.token_usage) {
				const count = jsonOutput.summary?.total_tokens;
				const response = Number.isSafeInteger(count) && count >= 0 ? count : 0;
				jsonOutput.token_usage = {
					request_tokens: tokenUsage.requestTokens,
					response_tokens: response,
					total_tokens: tokenUsage.requestTokens + response
				};
			}
			return jsonOutput;
		} catch (error) {
			console.error('Error parsing JSON output:', error);
			// Preserve the existing fallback for non-JSON responses.
		}
	}

	// Only read native metadata. A snippet may contain another probe response,
	// including its own usage block or a complete XML summary.
	const xml = options.format === 'xml' || options.format === 'outline-xml';
	const match = xml
		? stdout.replace(/<!\[CDATA\[[\s\S]*?\]\]>/g, '').match(/<total_tokens>(\d+)<\/total_tokens>\s*<\/summary>/)
		: stdout.match(/(?:^|\n)Total tokens returned: (\d+)\s*$/);
	const count = Number(match?.[1]);
	if (Number.isSafeInteger(count)) {
		tokenUsage.responseTokens = count;
	}
	tokenUsage.totalTokens = tokenUsage.requestTokens + tokenUsage.responseTokens;

	const usage = `\nToken Usage:\n  Request tokens: ${tokenUsage.requestTokens}\n  Response tokens: ${tokenUsage.responseTokens}\n  Total tokens: ${tokenUsage.totalTokens}\n`;
	// Keep the usage text visible without adding non-XML text after the root.
	return xml ? `${stdout}<!--${usage}-->\n` : stdout + usage;
}
