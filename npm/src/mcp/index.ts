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

interface ServerConfig {
  timeout: number;
  lsp: boolean;
  format: OutputFormat;
  maxResults: number;
  maxTokens: number;
}

function usageError(message: string): never {
  console.error(`probe mcp: ${message}. See 'probe mcp --help'.`);
  process.exit(1);
}

function optionValue(option: string, value: string | undefined): string {
  if (!value || value.startsWith('-')) usageError(`Missing value for ${option}`);
  return value;
}

function parseLimit(name: string, value: string): number {
  const limit = Number(value);
  if (!/^\d+$/.test(value) || !Number.isSafeInteger(limit) || limit < 1) {
    usageError(`${name} requires a positive integer`);
  }
  return limit;
}

// Parse command-line arguments
function parseArgs(): ServerConfig {
  const args = process.argv.slice(2);
  const config: Partial<ServerConfig> = {};

  for (let i = 0; i < args.length; i++) {
    const arg = args[i];
    if (arg === '--max-results' || arg === '--max-tokens') {
      const key = arg === '--max-results' ? 'maxResults' : 'maxTokens';
      config[key] = parseLimit(arg, optionValue(arg, args[++i]));
    } else if (arg === '--timeout' || arg === '-t') {
      const value = optionValue(arg, args[++i]);
      const timeout = parseInt(value, 10);
      if (!isNaN(timeout) && timeout > 0) {
        config.timeout = timeout;
        console.error(`Timeout set to ${timeout} seconds`);
      } else {
        console.error(`Invalid timeout value: ${value}. Using default.`);
      }
    } else if (arg === '--lsp') {
      config.lsp = true;
      console.error('LSP mode enabled');
    } else if (arg === '--format') {
      const format = optionValue(arg, args[++i]);
      if (format === 'outline' || format === 'outline-xml' || format === 'json') {
        config.format = format;
        console.error(`Output format set to ${format}`);
      } else {
        console.error(`Invalid format value: ${format}. Using default.`);
      }
    } else if (arg === '--help' || arg === '-h') {
      console.error(`
Probe MCP Server

Usage:
  probe mcp [options]

Options:
  --timeout, -t <seconds>  Set timeout for search operations (default: 30)
  --max-results <n>        Search result limit (PROBE_MAX_RESULTS, default: 20)
  --max-tokens <n>         Search token limit (PROBE_MAX_TOKENS, default: 8000)
  --lsp                    Enable LSP (Language Server Protocol) for enhanced features
                           Automatically initializes language servers for the current workspace
  --format <format>        Output format for search responses (outline|outline-xml|json)
  --help, -h               Show this help message

Search limits must be positive integers. Flags override environment variables.
`);
      process.exit(0);
    } else {
      usageError(`Unknown option: ${arg}`);
    }
  }

  return {
    timeout: config.timeout ?? 30,
    lsp: config.lsp ?? false,
    format: config.format ?? 'outline-xml',
    maxResults: config.maxResults ?? parseLimit('PROBE_MAX_RESULTS', process.env.PROBE_MAX_RESULTS ?? '20'),
    maxTokens: config.maxTokens ?? parseLimit('PROBE_MAX_TOKENS', process.env.PROBE_MAX_TOKENS ?? '8000'),
  };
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
  maxResults?: number;
  maxTokens?: number;
  exact?: boolean;
  strictElasticSyntax?: boolean;
  session?: string;
  timeout?: number;
  noGitignore?: boolean;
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
  format?: 'markdown' | 'plain' | 'json';
  timeout?: number;
  noGitignore?: boolean;
  lsp?: boolean;
}

interface GrepArgs {
  pattern: string;
  paths: string[];
  ignoreCase?: boolean;
  count?: boolean;
  context?: number;
}

function searchLimit(name: string, requested: number | undefined, cap: number): number {
  if (requested === undefined) return cap;
  if (!Number.isSafeInteger(requested) || requested < 1) {
    throw new Error(`${name} must be a positive integer`);
  }
  return Math.min(requested, cap);
}

class ProbeServer {
  private server: Server;

  constructor(private readonly config: ServerConfig) {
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
              maxResults: {
                type: 'integer',
                minimum: 1,
                description: `Maximum search results for this call, capped at ${this.config.maxResults}.`,
              },
              maxTokens: {
                type: 'integer',
                minimum: 1,
                description: `Maximum search result tokens for this call, capped at ${this.config.maxTokens}.`,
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
                description: 'Session ID for result caching and pagination. Pass the session ID from a previous search to get additional results (next page). Results already shown in a session are automatically excluded. Omit for a fresh search.',
              },
              nextPage: {
                type: 'boolean',
                description: 'Skip .gitignore files (will use PROBE_NO_GITIGNORE environment variable if not set)',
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
          description: "Extract code blocks from files using tree-sitter AST parsing. Typically used after search_code to expand on search results and see complete code blocks. Each file path can include optional line numbers or symbol names to extract specific code blocks.",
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
                description: 'Files and lines or sybmbols to  extract from: /path/to/file.rs:10, /path/to/file.rs#func_name Path should be absolute.',
              },
              allowTests: {
                type: 'boolean',
                description: 'Allow test files and test code blocks in results (disabled by default)',
              },
              contextLines: {
                type: 'number',
                description: 'Number of context lines to include before and after the extracted block when AST parsing fails to find a suitable node',
                default: 0
              },
              format: {
                type: 'string',
                enum: ['markdown', 'plain', 'json'],
                description: 'Output format for the extracted code',
                default: 'markdown'
              },
              timeout: {
                type: 'number',
                description: 'Timeout for the extract operation in seconds (default: 30)',
              },
              noGitignore: {
                type: 'boolean',
                description: 'Skip .gitignore files (will use PROBE_NO_GITIGNORE environment variable if not set)',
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
    try {
      // Ensure path is included in the options and is a non-empty string
      if (!args.path || typeof args.path !== 'string' || args.path.trim() === '') {
        throw new Error("Path is required and must be a non-empty string");
      }

      // Ensure query is included in the options
      if (!args.query) {
        throw new Error("Query is required");
      }

      // Build options with smart defaults
      const options: any = {
        path: args.path.trim(),
        query: args.query,
        // Smart defaults for MCP usage
        allowTests: true,          // Include test files by default
        session: args.session || "new", // Use provided session for pagination, or start fresh
        maxResults: searchLimit('maxResults', args.maxResults, this.config.maxResults),
        maxTokens: searchLimit('maxTokens', args.maxTokens, this.config.maxTokens),
        strictElasticSyntax: false, // Relaxed syntax by default in MCP mode
      };

      // Only override defaults if user explicitly set them
      if (args.exact !== undefined) options.exact = args.exact;
      if (args.strictElasticSyntax !== undefined) options.strictElasticSyntax = args.strictElasticSyntax;
      // Note: nextPage is a semantic hint for AI clients - no special handling needed

      // Handle format based on server default
      if (this.config.format === 'json') {
        options.json = true;
      } else {
        options.format = this.config.format;
      }
      if (args.session !== undefined && args.session.trim() !== '') {
        options.session = args.session;
      } else {
        options.session = "new";
      }
      // Use timeout from args, or fall back to instance default
      options.timeout = args.timeout ?? this.config.timeout;
      // Pass LSP flag if enabled globally or per-request
      if (args.lsp !== undefined) {
        options.lsp = args.lsp;
      } else if (this.config.lsp) {
        options.lsp = true;
      }
      
      console.error("Executing search with options:", JSON.stringify(options, null, 2));
      
      try {
        // Call search with the options object
        const result = await search(options);
        return result;
      } catch (searchError: any) {
        console.error("Search function error:", searchError);
        throw new Error(`Search function error: ${searchError.message || String(searchError)}`);
      }
    } catch (error: any) {
      console.error('Error executing code search:', error);
      throw new McpError(
        'MethodNotFound' as unknown as ErrorCode,
        `Error executing code search: ${error.message || String(error)}`
      );
    }
  }


  private async executeCodeExtract(args: ExtractCodeArgs): Promise<string> {
    try {
      // Validate required parameters
      if (!args.path) {
        throw new Error("Path is required");
      }
      if (!args.files || !Array.isArray(args.files) || args.files.length === 0) {
        throw new Error("Files array is required and must not be empty");
      }

      // Build options with smart defaults
      // Use 'cwd' instead of 'path' - the extract function uses cwd for resolving relative file paths
      const options: any = {
        files: args.files,
        cwd: args.path,
        format: 'xml',
        allowTests: true,  // Include test files by default
      };
      
      // Use noGitignore from args, or fall back to PROBE_NO_GITIGNORE environment variable
      if (args.noGitignore !== undefined) {
        options.noGitignore = args.noGitignore;
      } else if (process.env.PROBE_NO_GITIGNORE) {
        options.noGitignore = process.env.PROBE_NO_GITIGNORE === 'true';
      }
      // Pass LSP flag if enabled globally or per-request
      if (args.lsp !== undefined) {
        options.lsp = args.lsp;
      } else if (this.config.lsp) {
        options.lsp = true;
      }
      
      // Call extract with the complete options object
      try {
        // Track request size for token usage
        const requestSize = JSON.stringify(args).length;
        const requestTokens = Math.ceil(requestSize / 4); // Approximate token count
        
        // Execute the extract command
        const result = await extract(options);
        
        // Parse the result to extract token information if available
        let responseTokens = 0;
        let totalTokens = 0;
        
        // Try to extract token information from the result
        if (typeof result === 'string') {
          const tokenMatch = result.match(/Total tokens returned: (\d+)/);
          if (tokenMatch && tokenMatch[1]) {
            responseTokens = parseInt(tokenMatch[1], 10);
            totalTokens = requestTokens + responseTokens;
          }
          
          // Remove spinner debug output lines
          const cleanedLines = result.split('\n').filter(line =>
            !line.match(/^⠙|^⠹|^⠧|^⠇|^⠏/) &&
            !line.includes('Thinking...Extract:') &&
            !line.includes('Extract results:')
          );
          
          // Add token usage information if not already present
          if (!result.includes('Token Usage:')) {
            cleanedLines.push('');
            cleanedLines.push('Token Usage:');
            cleanedLines.push(`  Request tokens: ${requestTokens}`);
            cleanedLines.push(`  Response tokens: ${responseTokens}`);
            cleanedLines.push(`  Total tokens: ${totalTokens}`);
          }
          
          return cleanedLines.join('\n');
        }
        
        return result;
      } catch (error: any) {
        console.error(`Error extracting:`, error);
        return `Error extracting: ${error.message || String(error)}`;
      }
    } catch (error: any) {
      console.error('Error executing code extract:', error);
      throw new McpError(
        'MethodNotFound' as unknown as ErrorCode,
        `Error executing code extract: ${error.message || String(error)}`
      );
    }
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
    if (this.config.lsp) {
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

const server = new ProbeServer(cliConfig);
server.run().catch(console.error);
