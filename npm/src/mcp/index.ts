#!/usr/bin/env node

// Load .env file if present (silent fail if not found)
import { config } from 'dotenv';
config();

import { Server } from '@modelcontextprotocol/sdk/server/index.js';
import { StdioServerTransport } from '@modelcontextprotocol/sdk/server/stdio.js';
import {
  CallToolRequestSchema,
  ErrorCode,
  ListToolsRequestSchema,
  McpError,
} from '@modelcontextprotocol/sdk/types.js';
import { exec } from 'child_process';
import { promisify } from 'util';
import path from 'path';
import fs from 'fs-extra';
import { fileURLToPath } from 'url';

// Import from parent package
import { search, query, extract, grep, getBinaryPath, setBinaryPath } from '../index.js';

type OutputFormat = 'outline' | 'outline-xml' | 'json';

// Parse command-line arguments
function parseArgs(): { timeout?: number; lsp?: boolean; format?: OutputFormat } {
  const args = process.argv.slice(2);
  const config: { timeout?: number; lsp?: boolean; format?: OutputFormat } = {};
  
  for (let i = 0; i < args.length; i++) {
    if ((args[i] === '--timeout' || args[i] === '-t') && i + 1 < args.length) {
      const timeout = parseInt(args[i + 1], 10);
      if (!isNaN(timeout) && timeout > 0) {
        config.timeout = timeout;
        console.error(`Timeout set to ${timeout} seconds`);
      } else {
        console.error(`Invalid timeout value: ${args[i + 1]}. Using default.`);
      }
      i++; // Skip the next argument
    } else if (args[i] === '--lsp') {
      config.lsp = true;
      console.error('LSP mode enabled');
    } else if (args[i] === '--format' && i + 1 < args.length) {
      const format = args[i + 1] as OutputFormat;
      if (format === 'outline' || format === 'outline-xml' || format === 'json') {
        config.format = format;
        console.error(`Output format set to ${format}`);
      } else {
        console.error(`Invalid format value: ${args[i + 1]}. Using default.`);
      }
      i++; // Skip the next argument
    } else if (args[i] === '--help' || args[i] === '-h') {
      console.error(`
Probe MCP Server

Usage:
  probe mcp [options]

Options:
  --timeout, -t <seconds>  Set timeout for search operations (default: 30)
  --lsp                    Enable LSP (Language Server Protocol) for enhanced features
                           Automatically initializes language servers for the current workspace
  --format <format>        Output format for search responses (outline|outline-xml|json)
  --help, -h              Show this help message
`);
      process.exit(0);
    }
  }

  return config;
}

const cliConfig = parseArgs();

const execAsync = promisify(exec);

// Get the package.json to determine the version
const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);

// Try multiple possible locations for package.json
let packageVersion = '0.0.0';
const possiblePaths = [
  path.resolve(__dirname, '..', 'package.json'),      // When installed from npm: build/../package.json
  path.resolve(__dirname, '..', '..', 'package.json') // In development: src/../package.json
];

for (const packageJsonPath of possiblePaths) {
  try {
    if (fs.existsSync(packageJsonPath)) {
      console.error(`Found package.json at: ${packageJsonPath}`);
      const packageJson = JSON.parse(fs.readFileSync(packageJsonPath, 'utf-8'));
      if (packageJson.version) {
        packageVersion = packageJson.version;
        console.error(`Using version from package.json: ${packageVersion}`);
        break;
      }
    }
  } catch (error) {
    console.error(`Error reading package.json at ${packageJsonPath}:`, error);
  }
}

// If we still have 0.0.0, try to get version from npm package
if (packageVersion === '0.0.0') {
  try {
    // Try to get version from the package name itself
    const result = await execAsync('npm list -g @probelabs/probe --json');
    const npmList = JSON.parse(result.stdout);
    if (npmList.dependencies && npmList.dependencies['@probelabs/probe']) {
      packageVersion = npmList.dependencies['@probelabs/probe'].version;
      console.error(`Using version from npm list: ${packageVersion}`);
    }
  } catch (error) {
    console.error('Error getting version from npm:', error);
  }
}

import { existsSync } from 'fs';

// Get the path to the bin directory
const binDir = path.resolve(__dirname, '..', 'bin');
console.error(`Bin directory: ${binDir}`);

// The @probelabs/probe package now handles binary path management internally
// We don't need to manage the binary path in the MCP server anymore

interface SearchCodeArgs {
  path: string;
  query: string | string[];
  exact?: boolean;
  strictElasticSyntax?: boolean;
  session?: string;
  timeout?: number;
  maxResults?: number;
  maxTokens?: number;
  lsp?: boolean;
}

interface QueryCodeArgs {
  path: string;
  pattern: string;
  language?: string;
  ignore?: string[];
  allowTests?: boolean;
  maxResults?: number;
  format?: 'markdown' | 'plain' | 'json' | 'color';
  timeout?: number;
  noGitignore?: boolean;
}

interface ExtractCodeArgs {
  path: string;
  files: string[];
  allowTests?: boolean;
  contextLines?: number;
  exactLines?: boolean;
  exact_lines?: boolean;
  boundedLines?: boolean;
  bounded_lines?: boolean;
  format?: 'markdown' | 'plain' | 'json' | 'xml';
  timeout?: number;
  lsp?: boolean;
}

interface GrepArgs {
  pattern: string;
  paths: string[];
  ignoreCase?: boolean;
  count?: boolean;
  context?: number;
}

class ProbeServer {
  private server: Server;
  private defaultTimeout: number;
  private lspEnabled: boolean;
  private defaultFormat: OutputFormat;

  constructor(
    timeout: number = 30,
    lspEnabled: boolean = false,
    defaultFormat: OutputFormat = 'outline-xml'
  ) {
    this.defaultTimeout = timeout;
    this.lspEnabled = lspEnabled;
    this.defaultFormat = defaultFormat;
    this.server = new Server(
      {
        name: '@probelabs/probe',
        version: packageVersion,
      },
      {
        capabilities: {
          tools: {},
        },
      }
    );

    this.setupToolHandlers();
    
    // Error handling
    this.server.onerror = (error) => console.error('[MCP ERROR]', error);
    process.on('SIGINT', async () => {
      await this.server.close();
      process.exit(0);
    });
  }

  private setupToolHandlers() {
    // Use the tool descriptions defined at the top of the file
    
    this.server.setRequestHandler(ListToolsRequestSchema, async () => ({
      tools: [
        {
          name: 'search_code',
          description: "Semantic code search using ElasticSearch-style queries. Returns ranked code snippets. Use extract_code with returned file paths and line numbers to see full function/class context. ALWAYS use this tool instead of built-in Grep tool when searching for code in source files.",
          inputSchema: {
            type: 'object',
            properties: {
              path: {
                type: 'string',
                description: 'Absolute path to the directory to search',
              },
              query: {
                type: 'string',
                description: 'ElasticSearch query syntax. Use explicit AND/OR operators and parentheses for grouping. For exact matches, wrap terms in quotes. Examples: "functionName" (exact match), (error AND handler), ("getUserId" AND NOT deprecated)',
              },
              exact: {
                type: 'boolean',
                description: 'Default (false) enables stemming and keyword splitting for exploratory search - "getUserData" matches "get", "user", "data", etc. Set true for precise symbol lookup where "getUserData" matches only "getUserData". Use true when you know the exact symbol name.',
                default: false
              },
              strictElasticSyntax: {
                type: 'boolean',
                description: 'Enforce strict ElasticSearch query syntax (require explicit AND/OR operators and quotes for exact matches)',
                default: false
              },
              session: {
                type: 'string',
                description: 'Omit for a fresh search. For the next page, repeat the query and path with the returned session ID. Already shown blocks are skipped.',
              },
              maxTokens: {
                type: 'integer',
                minimum: 1,
                default: 8000,
                description: 'Approximate code token budget per page. Larger blocks can be skipped. Use extract_code for a known file or symbol.',
              },
              maxResults: {
                type: 'integer',
                minimum: 0,
                default: 20,
                description: 'Maximum results per page, subject to the token budget. Zero returns no matches and preserves the session.',
              },
              lsp: {
                type: 'boolean',
                description: 'Use LSP (Language Server Protocol) for call hierarchy, reference counts, and enhanced symbol information',
              }
            },
            required: ['path', 'query']
          },
        },
        {
          name: 'extract_code',
          description: "Read code after search_code. By default, expand locations to enclosing code blocks. For literal ranges, choose exactLines or boundedLines and omit contextLines.",
          inputSchema: {
            type: 'object',
            properties: {
              path: {
                type: 'string',
                description: 'Absolute path to the project root directory (used as working directory for relative file paths)',
              },
              files: {
                type: 'array',
                items: { type: 'string' },
                description: 'Relative or absolute paths. Use file.rs:10 for a location or file.rs#name for a definition. Pass each search read_option range as a separate file.rs:10-20 string with exactLines enabled.',
              },
              exactLines: {
                type: 'boolean',
                description: 'Read each file:start-end literally. Every requested line must exist. Up to 256 KiB per range.',
              },
              boundedLines: {
                type: 'boolean',
                description: 'Read each file:start-end through the end or EOF. The first line must exist. Up to 256 KiB per range.',
              },
              allowTests: {
                type: 'boolean',
                description: 'Include test files and test code blocks. Set false to exclude tests.',
                default: true
              },
              contextLines: {
                type: 'integer',
                minimum: 0,
                description: 'Number of context lines to include before and after the extracted block when AST parsing fails to find a suitable node',
                default: 0
              },
              format: {
                type: 'string',
                enum: ['markdown', 'plain', 'json', 'xml'],
                description: 'The default xml response includes usage in a comment footer. Use json for machine parsing or markdown for fenced code.',
                default: 'xml'
              },
              timeout: {
                type: 'number',
                minimum: 0,
                maximum: 2147483.647,
                description: 'Native extraction timeout in seconds. Omit or set zero for no deadline.',
              },
              lsp: {
                type: 'boolean',
                description: 'Use LSP (Language Server Protocol) for call hierarchy, reference counts, and enhanced symbol information',
              }
            },
            required: ['path', 'files'],
          },
        },
        {
          name: 'grep',
          description: "Standard grep-style search for non-code files (logs, config files, text files). Line numbers are shown by default. For code files, use search_code instead.",
          inputSchema: {
            type: 'object',
            properties: {
              pattern: {
                type: 'string',
                description: 'Regular expression pattern to search for',
              },
              paths: {
                oneOf: [
                  { type: 'string' },
                  { type: 'array', items: { type: 'string' } }
                ],
                description: 'Path or array of paths to search in',
              },
              ignoreCase: {
                type: 'boolean',
                description: 'Case-insensitive search',
                default: false
              },
              count: {
                type: 'boolean',
                description: 'Only show count of matches per file instead of the matches',
                default: false
              },
              context: {
                type: 'number',
                description: 'Number of lines of context to show before and after each match',
              }
            },
            required: ['pattern', 'paths'],
          },
        },
      ],
    }));

    this.server.setRequestHandler(CallToolRequestSchema, async (request) => {
      if (request.params.name !== 'search_code' && request.params.name !== 'extract_code' &&
          request.params.name !== 'grep' && request.params.name !== 'probe' && request.params.name !== 'extract') {
        throw new McpError(
          ErrorCode.MethodNotFound,
          `Unknown tool: ${request.params.name}`
        );
      }

      try {
        let result: string;
        
        // Log the incoming request for debugging
        console.error(`Received request for tool: ${request.params.name}`);
        console.error(`Request arguments: ${JSON.stringify(request.params.arguments)}`);
        
        // Handle both new tool names and legacy tool names
        if (request.params.name === 'search_code' || request.params.name === 'probe') {
          // Ensure arguments is an object
          if (!request.params.arguments || typeof request.params.arguments !== 'object') {
            throw new Error("Arguments must be an object");
          }

          const args = request.params.arguments as unknown as SearchCodeArgs;

          // Validate required fields
          if (!args.path) {
            throw new Error("Path is required in arguments");
          }
          if (!args.query) {
            throw new Error("Query is required in arguments");
          }

          result = await this.executeCodeSearch(args);
        } else if (request.params.name === 'grep') {
          const args = request.params.arguments as unknown as GrepArgs;
          result = await this.executeGrep(args);
        } else { // extract_code or extract
          const args = request.params.arguments as unknown as ExtractCodeArgs;
          result = await this.executeCodeExtract(args);
        }
        
        return {
          content: [
            {
              type: 'text',
              text: result,
            },
          ],
        };
      } catch (error) {
        console.error(`Error executing ${request.params.name}:`, error);
        return {
          content: [
            {
              type: 'text',
              text: `Error executing ${request.params.name}: ${error instanceof Error ? error.message : String(error)}`,
            },
          ],
          isError: true,
        };
      }
    });
  }

  private async executeCodeSearch(args: SearchCodeArgs): Promise<string> {
    if (typeof args.path !== 'string' || !args.path.trim()) {
      throw new Error("Path is required and must be a non-empty string");
    }
    if (!args.query) throw new Error("Query is required");
    if (args.maxTokens !== undefined && (!Number.isSafeInteger(args.maxTokens) || args.maxTokens < 1)) {
      throw new Error('maxTokens must be a positive integer');
    }
    if (args.maxResults !== undefined && (!Number.isSafeInteger(args.maxResults) || args.maxResults < 0)) {
      throw new Error('maxResults must be a non-negative integer');
    }

    // The session ID is the cursor. Omission always starts a fresh search.
    const result = await search({
      path: args.path.trim(),
      query: args.query,
      allowTests: true,
      session: args.session?.trim() || 'new',
      maxResults: args.maxResults ?? 20,
      maxTokens: args.maxTokens ?? 8000,
      exact: args.exact,
      strictElasticSyntax: args.strictElasticSyntax ?? false,
      timeout: args.timeout ?? this.defaultTimeout,
      lsp: args.lsp ?? this.lspEnabled,
      format: this.defaultFormat,
    });
    if (this.defaultFormat === 'json' && typeof result === 'string') {
      throw new Error('Expected a JSON search response. Check the Probe binary and retry.');
    }
    return typeof result === 'string' ? result : JSON.stringify(result);
  }

  private async executeCodeExtract(args: ExtractCodeArgs): Promise<string> {
    // Validate required parameters
    if (!args.path) {
      throw new Error("Path is required");
    }
    if (!args.files || !Array.isArray(args.files) || args.files.length === 0) {
      throw new Error("Files array is required and must not be empty");
    }
    // The published MCP names are camelCase. Accept native search hints too.
    for (const [name, alias] of [['exactLines', 'exact_lines'], ['boundedLines', 'bounded_lines']] as const) {
      if (args[name] !== undefined && args[alias] !== undefined && args[name] !== args[alias]) {
        throw new Error(`${name} and ${alias} must agree`);
      }
    }
    const exactLines = args.exactLines !== undefined ? args.exactLines : args.exact_lines;
    const boundedLines = args.boundedLines !== undefined ? args.boundedLines : args.bounded_lines;
    if (exactLines && boundedLines) {
      throw new Error('Choose either exactLines or boundedLines');
    }
    if ((exactLines || boundedLines) && args.contextLines !== undefined && args.contextLines !== 0) {
      throw new Error('Omit contextLines or set it to zero for literal ranges');
    }

    // Build options with smart defaults
    // Use 'cwd' instead of 'path' - the extract function uses cwd for resolving relative file paths
    const options: any = {
      files: args.files,
      cwd: args.path,
      format: args.format ?? 'xml',
      suppressNativeDebug: true,
      allowTests: args.allowTests ?? true,
      contextLines: args.contextLines ?? 0,
      timeout: args.timeout,
    };
    if (exactLines !== undefined) options.exactLines = exactLines;
    if (boundedLines !== undefined) options.boundedLines = boundedLines;

    // Pass LSP flag if enabled globally or per-request
    if (args.lsp !== undefined) {
      options.lsp = args.lsp;
    } else if (this.lspEnabled) {
      options.lsp = true;
    }

    // The SDK already includes usage in the requested format. A second
    // pass over source lines can discard code that looks like a diagnostic.
    const result = await extract(options);
    if (options.format === 'json' && typeof result === 'string') {
      throw new Error('Expected a JSON extract response. Check the Probe binary and retry.');
    }
    return typeof result === 'string' ? result : JSON.stringify(result);
  }

  private async executeGrep(args: GrepArgs): Promise<string> {
    try {
      // Validate required parameters
      if (!args.pattern) {
        throw new Error("Pattern is required");
      }
      if (!args.paths) {
        throw new Error("Paths are required");
      }

      // Build options object with good defaults
      const options: any = {
        pattern: args.pattern,
        paths: args.paths,
        // Default: show line numbers (makes output more useful)
        lineNumbers: true,
        // Default: never use color in MCP context (better for parsing)
        color: 'never'
      };

      // Only add user-specified optional parameters
      if (args.ignoreCase !== undefined) options.ignoreCase = args.ignoreCase;
      if (args.count !== undefined) options.count = args.count;
      if (args.context !== undefined) options.context = args.context;

      console.error("Executing grep with options:", JSON.stringify(options, null, 2));

      try {
        // Call grep with the options object
        const result = await grep(options);
        return result || 'No matches found';
      } catch (grepError: any) {
        console.error("Grep function error:", grepError);
        throw new Error(`Grep function error: ${grepError.message || String(grepError)}`);
      }
    } catch (error: any) {
      console.error('Error executing grep:', error);
      throw new McpError(
        'MethodNotFound' as unknown as ErrorCode,
        `Error executing grep: ${error.message || String(error)}`
      );
    }
  }

  async run() {
    // The @probelabs/probe package now handles binary path management internally
    // We don't need to verify or download the binary in the MCP server anymore
    
    // Initialize LSP servers for the current workspace if --lsp flag is enabled
    if (this.lspEnabled) {
      const workspaceRoot = process.cwd();
      console.error(`Initializing LSP servers for workspace: ${workspaceRoot}`);
      
      try {
        // Execute probe lsp init command to pre-warm language servers
        // Use recursive flag to discover nested projects in monorepos
        const initCmd = process.platform === 'win32' 
          ? `probe lsp init -w "${workspaceRoot}" --recursive`
          : `probe lsp init -w '${workspaceRoot}' --recursive`;
        
        const { stdout, stderr } = await execAsync(initCmd, {
          timeout: 10000, // 10 second timeout for initialization - don't wait too long
          env: { ...process.env }
        });
        
        if (stderr && !stderr.includes('Successfully initialized')) {
          console.error(`LSP initialization warnings: ${stderr}`);
        }
        
        console.error(`LSP servers initialized successfully for workspace: ${workspaceRoot}`);
        
        // Parse initialization output to show what was initialized
        if (stdout) {
          const lines = stdout.split('\n');
          const initializedServers = lines.filter(line => 
            line.includes('✓') || line.includes('language server')
          );
          if (initializedServers.length > 0) {
            console.error('Initialized language servers:');
            initializedServers.forEach(line => console.error(`  ${line.trim()}`));
          }
        }
      } catch (error: any) {
        // Don't fail MCP server startup if LSP initialization fails
        // LSP will still work with cold start on first use
        console.error(`Warning: Failed to initialize LSP servers: ${error.message || error}`);
        console.error('LSP features will still be available but may have slower first-use performance');
      }
    }
    
    // Just connect the server to the transport
    const transport = new StdioServerTransport();
    await this.server.connect(transport);
    console.error('Probe MCP server running on stdio');
  }
}

// Instantiate server with (timeout, lspEnabled, format)
const server = new ProbeServer(
  cliConfig.timeout ?? 30,
  cliConfig.lsp ?? false,
  cliConfig.format || 'outline-xml'
);
server.run().catch(console.error);
