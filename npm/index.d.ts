// TypeScript definitions for ProbeAgent SDK
import { EventEmitter } from 'events';

export interface GovernedProcessSpec {
  command: string;
  args?: string[];
  cwd?: string;
  env?: NodeJS.ProcessEnv;
  signal?: AbortSignal;
  executionTimeoutMs?: number;
  terminationGraceMs?: number;
  /** Must be greater than or equal to terminationGraceMs. */
  cleanupTimeoutMs?: number;
  stdoutByteCap?: number;
  stderrByteCap?: number;
  signalScope?: 'child' | 'process-group';
}

export interface GovernedProcessFact {
  sequence: number;
  fact: 'exit' | 'signal' | 'signal-attempt' | 'barrier' | 'spawn-error';
  [key: string]: unknown;
}

export interface GovernedProcessReceipt {
  id: string;
  classification: 'exited' | 'execution_timeout' | 'terminated' | 'aborted' | 'output_overflow' | 'spawn_error' | 'cleanup_timeout';
  reason: string | null;
  error?: string;
  stdout: string;
  stderr: string;
  stdoutBytes: number;
  stderrBytes: number;
  exitCode: number | null;
  signal: NodeJS.Signals | null;
  barriers: Readonly<{ close: boolean; stdoutEOF: boolean; stderrEOF: boolean }>;
  observed: readonly GovernedProcessFact[];
}

export interface GovernedProcessHandle {
  id: string;
  terminate(reason?: string): Promise<GovernedProcessReceipt>;
  result: Promise<GovernedProcessReceipt>;
}

export declare function spawnGovernedProcess(spec: GovernedProcessSpec): GovernedProcessHandle;

export declare const GOVERNED_CODEX_EXEC_PROTOCOL: 'probe.governed-codex-exec/v1';
export declare const GOVERNED_CODEX_EXEC_ATTESTATION_VERSION: 'probe.governed-codex-exec-attestation/v1';
export declare const GOVERNED_CODEX_EXEC_TRANSPORT: 'exec-jsonl-default-auth-v1';
export declare function buildGovernedCodexExecLaunch(options: Record<string, unknown>): Readonly<Record<string, unknown>>;
export declare function createGovernedCodexExecEngine(options: Record<string, unknown>): Promise<Readonly<{
  run(prompt?: string, options?: Record<string, unknown>): Promise<Readonly<Record<string, unknown>>>;
  query(prompt: string, options?: Record<string, unknown>): AsyncGenerator<Readonly<Record<string, unknown>>>;
  close(): Promise<void>;
  readonly launch: Readonly<Record<string, unknown>> | null;
}>>;
export declare function runGovernedCodexExec(options: Record<string, unknown>): Promise<Readonly<Record<string, unknown>>>;
export declare function formatGovernedCodexExecAttestation(input: Record<string, unknown>): Readonly<Record<string, unknown>>;
export declare const buildGovernedCodexExecAttestation: typeof formatGovernedCodexExecAttestation;
export declare function validateGovernedCodexExecAttestation(input: Record<string, unknown>): Readonly<Record<string, unknown>>;
export declare function projectGovernedCodexExecFailure(error: unknown): Readonly<Record<string, unknown>> | null;
export declare function normalizeGovernedCodexExecFailure(error: unknown, boundary: 'acquire' | 'query' | 'close'): Error;
export declare function previewGovernedCodexExecDispatch(prompt: string, systemPrompt?: string): Readonly<{ source: 'probe-host-exec'; tool: 'codex-exec'; promptDigest: `sha256:${string}`; promptBytes: number }>;

/**
 * Configuration options for creating a ProbeAgent instance
 */
export interface ProbeAgentOptions {
  /** Maximum generated tokens per turn, overriding MAX_RESPONSE_TOKENS. Omit both for SDK defaults. */
  maxResponseTokens?: number;
  /** Sampling temperature for agent turns. Defaults to 1, including on retries. */
  temperature?: number;
  /** Optional OpenAI or OpenAI-compatible chat tier. May affect pricing. */
  serviceTier?: 'auto' | 'default' | 'priority' | 'flex';
  /** Numeric values on compatible endpoints require support for numeric reasoning_effort. */
  thinkingEffort?: 'low' | 'medium' | 'high' | number;
  /** Synchronous observations for this agent only. No prompt or model text is included. */
  diagnostics?: {
    onToolTiming?: (event: { durationMs: number; success: boolean }) => void;
    onFirstChunk?: (event: { type?: string }) => void;
    onPass?: (event: { purpose: 'answer' | 'schema-repair' | 'completion' | 'length-retry' }) => void;
    onStep?: (event: { textBytes?: number; reasoningBytes?: number; toolCalls?: number; input?: number; output?: number; cached?: number; total?: number; reasoning?: number; finish?: string }) => void;
    /** A new Probe stream attempt after the first, including provider fallback. */
    onRetry?: (event: { attempt: number }) => void;
    /** Sensitive. Exact arguments and output returned to the model after truncation. */
    onToolExchange?: (event: { name: string; input: unknown; output: string; success: boolean; durationMs: number }) => void;
  };
  /** Optional session ID for the agent */
  sessionId?: string;
  /** Custom system prompt to replace the default system message */
  customPrompt?: string;
  /** Alias for customPrompt. More intuitive naming for system prompts. */
  systemPrompt?: string;
  /** Predefined prompt type (persona) */
  promptType?: 'code-explorer' | 'engineer' | 'code-review' | 'support' | 'architect';
  /** Allow the use of the 'edit' and 'create' tools for code editing */
  allowEdit?: boolean;
  /** Annotate search/extract output with line hashes for integrity verification */
  hashLines?: boolean;
  /** Architecture context filename to embed from repo root (defaults to AGENTS.md with CLAUDE.md fallback; ARCHITECTURE.md is always included when present) */
  architectureFileName?: string;
  /** Search directory path */
  path?: string;
  /** Working directory for resolving relative paths (independent of allowedFolders security) */
  cwd?: string;
  /** Force specific AI provider */
  provider?: 'anthropic' | 'openai' | 'google' | 'bedrock' | 'codex';
  /** Override model name */
  model?: string;
  /** Enable debug mode */
  debug?: boolean;
  /** Optional telemetry tracer instance */
  tracer?: any;
  /** Enable MCP (Model Context Protocol) tool integration */
  enableMcp?: boolean;
  /** Path to MCP configuration file */
  mcpConfigPath?: string;
  /** MCP configuration object (overrides mcpConfigPath) */
  mcpConfig?: any;
  /** @deprecated Use mcpConfig instead */
  mcpServers?: any[];
  /** Pluggable storage adapter for conversation history */
  storageAdapter?: StorageAdapter;
  /** Hook callbacks for event-driven integration */
  hooks?: Record<string, (data: any) => void | Promise<void>>;
  /** List of allowed tool names. Use ['*'] for all tools (default), [] or null for no tools (raw AI mode), or specific tool names like ['search', 'query', 'extract']. Supports exclusion with '!' prefix (e.g., ['*', '!bash']). */
  allowedTools?: string[] | null;
  /** Attested, fail-closed Codex runtime profile. Requires provider codex and an exact allowedTools match. */
  governedCodexProfile?: GovernedCodexProfile;
  /** Transport for an attested governed Codex profile. */
  governedCodexTransport?: 'mcp-server-v1' | 'exec-jsonl-default-auth-v1';
  /** Absolute Codex executable for the governed exec transport. */
  codexBin?: string;
  /** Caller-supplied SHA-256 for codexBin. */
  codexSha256?: string;
  /** Convenience flag to disable all tools (equivalent to allowedTools: []). Takes precedence over allowedTools if set. */
  disableTools?: boolean;
  /** Disable automatic mermaid diagram validation and fixing */
  disableMermaidValidation?: boolean;
  /** Disable automatic JSON validation and fixing (prevents infinite recursion in JsonFixingAgent) */
  disableJsonValidation?: boolean;
  /** Enable agent skills discovery and activation (disabled by default) */
  allowSkills?: boolean;
  /** @deprecated Use allowSkills instead. Enable agent skills discovery and activation (disabled by default) */
  enableSkills?: boolean;
  /** Disable agent skills (overrides allowSkills/enableSkills) */
  disableSkills?: boolean;
  /** Skill directories to scan relative to repo root */
  skillDirs?: string[];
  /** SDK-only snapshots for readDocument. Names do not resolve to paths or URLs. */
  documents?: Map<string, string | (() => Promise<string>)>;
  /** Trusted lock and optional host-selected skill. Replaces repository discovery. */
  skillBundle?: {
    root: string;
    sha256: string;
    allow?: string[];
    skills?: string[];
    plugins?: Array<string | { name: string; skills: string[] }>;
    activate?: string;
    resources?: string[];
  };
  /** Custom prompt to run after attempt_completion for validation/review (runs before mermaid/JSON validation) */
  completionPrompt?: string;
  /** Optional check before completionPrompt. No check when completionPrompt is absent. */
  completionCheck?: CompletionCheckOptions;
  /** Best effort. A shadow event may arrive after answer() returns. */
  onCompletionCheck?: (event: CompletionCheckEvent) => void;
  /** Enable task management system for tracking multi-step progress */
  enableTasks?: boolean;
  /** Timeout in ms for AI requests (default: 120000 or REQUEST_TIMEOUT env var). Used to abort hung requests. */
  requestTimeout?: number;
  /** Maximum timeout in ms for the entire operation including all retries and fallbacks (default: 300000 or MAX_OPERATION_TIMEOUT env var). */
  maxOperationTimeout?: number;
  /** Timeout behavior: 'graceful' winds down with bonus steps, 'hard' aborts immediately, 'negotiated' uses a timeout observer (separate LLM call) to decide extensions (default: 'graceful'). Env var: TIMEOUT_BEHAVIOR */
  timeoutBehavior?: 'graceful' | 'hard' | 'negotiated';
  /** Number of bonus steps during graceful timeout wind-down (default: 4, range: 1-20). Env var: GRACEFUL_TIMEOUT_BONUS_STEPS */
  gracefulTimeoutBonusSteps?: number;
  /** Total extra time budget in ms for negotiated timeout (default: 1800000 = 30 min). Env var: NEGOTIATED_TIMEOUT_BUDGET */
  negotiatedTimeoutBudget?: number;
  /** Max time extension requests for negotiated timeout (default: 3, range: 1-10). Env var: NEGOTIATED_TIMEOUT_MAX_REQUESTS */
  negotiatedTimeoutMaxRequests?: number;
  /** Max ms per extension request for negotiated timeout (default: 600000 = 10 min). Env var: NEGOTIATED_TIMEOUT_MAX_PER_REQUEST */
  negotiatedTimeoutMaxPerRequest?: number;
  /** How long to wait for subagents/MCP to wind down after observer declines (default: 45000 = 45s). Env var: GRACEFUL_STOP_DEADLINE */
  gracefulStopDeadline?: number;
  /** Retry configuration for handling transient API failures */
  retry?: any;
  /** Fallback configuration for multi-provider support */
  fallback?: any;
  /** Enable the delegate tool for task distribution to subagents */
  enableDelegate?: boolean;
  /** Enable bash tool for command execution */
  enableBash?: boolean;
}

/**
 * Tool execution event data
 */
export interface ToolCallEvent {
  /** Digest of validated arguments, or null only when an admitted call is rejected before validation. */
  argumentsDigest?: string | null;
  /** Unique tool call identifier */
  id: string;
  /** Name of the tool being called */
  name: string;
  /** Current execution status */
  status: 'pending' | 'in_progress' | 'completed' | 'failed';
  /** Tool parameters */
  params?: any;
  /** Tool execution result (when completed) */
  result?: any;
  /** Error information (when failed) */
  error?: string;
  /** Session ID */
  sessionId?: string;
  /** Execution start time */
  startTime?: number;
  /** Execution end time */
  endTime?: number;
  /** Execution duration in milliseconds */
  duration?: number;
}

/** Content-free aggregate for attested Codex-native execution capability use. */
export interface GovernedCodexNativeToolAggregate {
  name: 'exec';
  status: 'completed';
  count: number;
}

/**
 * Token usage statistics
 */
export interface TokenUsage {
  /** Size of the context window */
  contextWindow?: number;
  /** Request tokens used */
  request?: number;
  /** Response tokens generated */
  response?: number;
  /** Total tokens (request + response) */
  total?: number;
  /** Cache read tokens */
  cacheRead?: number;
  /** Cache write tokens */
  cacheWrite?: number;
  /** Total request tokens across all calls */
  totalRequest?: number;
  /** Total response tokens across all calls */
  totalResponse?: number;
  /** Total tokens across all calls */
  totalTokens?: number;
  /** Total cache read tokens across all calls */
  totalCacheRead?: number;
  /** Total cache write tokens across all calls */
  totalCacheWrite?: number;
}

/**
 * Chat message structure
 */
export interface ChatMessage {
  /** Message role */
  role: 'user' | 'assistant' | 'system';
  /** Message content */
  content: string;
  /** Optional message metadata */
  metadata?: any;
}

/**
 * Storage adapter base class for pluggable history storage
 */
export declare class StorageAdapter {
  /**
   * Load conversation history for a session
   */
  loadHistory(sessionId: string): Promise<ChatMessage[]>;

  /**
   * Save a message to storage
   */
  saveMessage(sessionId: string, message: ChatMessage): Promise<void>;

  /**
   * Clear history for a session
   */
  clearHistory(sessionId: string): Promise<void>;

  /**
   * Optional: Get session metadata
   */
  getSessionMetadata(sessionId: string): Promise<any | null>;

  /**
   * Optional: Update session activity timestamp
   */
  updateSessionActivity(sessionId: string): Promise<void>;
}

/**
 * Default in-memory storage adapter
 */
export declare class InMemoryStorageAdapter extends StorageAdapter {
  constructor();
}

/**
 * Hook types for ProbeAgent event system
 */
export declare const HOOK_TYPES: {
  readonly AGENT_INITIALIZED: 'agent:initialized';
  readonly AGENT_CLEANUP: 'agent:cleanup';
  readonly MESSAGE_USER: 'message:user';
  readonly MESSAGE_ASSISTANT: 'message:assistant';
  readonly MESSAGE_SYSTEM: 'message:system';
  readonly TOOL_START: 'tool:start';
  readonly TOOL_END: 'tool:end';
  readonly TOOL_ERROR: 'tool:error';
  readonly AI_STREAM_START: 'ai:stream:start';
  readonly AI_STREAM_DELTA: 'ai:stream:delta';
  readonly AI_STREAM_END: 'ai:stream:end';
  readonly STORAGE_LOAD: 'storage:load';
  readonly STORAGE_SAVE: 'storage:save';
  readonly STORAGE_CLEAR: 'storage:clear';
  readonly ITERATION_START: 'iteration:start';
  readonly ITERATION_END: 'iteration:end';
};

/**
 * Hook manager for event-driven integration
 */
export declare class HookManager {
  constructor();

  /**
   * Register a hook callback
   */
  on(hookName: string, callback: (data: any) => void | Promise<void>): () => void;

  /**
   * Register a one-time hook callback
   */
  once(hookName: string, callback: (data: any) => void | Promise<void>): void;

  /**
   * Unregister a hook callback
   */
  off(hookName: string, callback: (data: any) => void | Promise<void>): void;

  /**
   * Emit a hook event
   */
  emit(hookName: string, data: any): Promise<void>;

  /**
   * Clear all hooks or hooks for a specific event
   */
  clear(hookName?: string): void;
}

/**
 * Answer options
 */
export interface AnswerOptions {
  /** Response schema for structured output */
  schema?: string;
  /** Opt in to bounded correction from completed results. Never list write tools. */
  responseRecovery?: {
    instruction: string;
    validate: (text: string) => boolean;
    readOnlyTools?: readonly string[];
    /** Synchronous veto before correction or whole-stream retry, e.g. if a side effect has already occurred. */
    canRecover?: () => boolean;
  };
  /** Retry one length-limited SDK response with the original step evidence and no tools. */
  lengthRecovery?: {
    instruction: string;
    validate: (response: string, partial: string) => string | undefined;
  };
  /** Validate structured output. Retry once on cutoff or malformed output after tool results, then apply the configured completion policy. */
  schemaRecovery?: boolean;
  /** Additional context or constraints */
  context?: string;
  /** Maximum number of tool iterations */
  maxIterations?: number;
}

export interface GovernedAnswerOptions extends AnswerOptions {
  schema: string;
}

export interface GovernedInvocationAnswerOptions extends GovernedAnswerOptions {
  invocationDigest: string;
}

export interface GovernedIdentifiedAnswerOptions extends GovernedInvocationAnswerOptions {
  resultIdentity: 'probe.governed-result-identity/v1';
}

export interface GovernedAnswerDispatchOptions {
  schema: string;
}

export interface GovernedAnswerDispatch {
  readonly source: 'probe-host-tools-call';
  readonly tool: 'codex';
  readonly promptDigest: `sha256:${string}`;
  readonly promptBytes: number;
}

export interface GovernedResultIdentity {
  version: 'probe.governed-result-identity/v1';
  source: 'probe-host-schema-valid-json';
  resultDigest: string;
  canonicalBytes: number;
}

export type GovernedCodexProfile =
  { version: 'probe.governed-codex-profile/v1'; profileId: 'luna-xhigh-readonly-v1'; engine: 'codex'; model: 'gpt-5.6-luna'; reasoningEffort: 'xhigh'; sandbox: 'read-only'; approvalPolicy: 'never'; cwd: string; probeTools: ['search', 'extract', 'listFiles']; fallback: false; retries: 0; }
  /** Admits pinned-protocol `exec` inside the attested sandbox; does not claim commands are semantically safe. */
  | { version: 'probe.governed-codex-profile/v2'; profileId: 'luna-xhigh-readonly-native-exec-v1'; engine: 'codex'; model: 'gpt-5.6-luna'; reasoningEffort: 'xhigh'; sandbox: 'read-only'; approvalPolicy: 'never'; cwd: string; probeMcpTools: ['search', 'extract', 'listFiles']; codexNativeTools: ['exec']; fallback: false; retries: 0; }
  /** Admits observed native `apply_patch` and `exec` inside the configured workspace-write cwd; callers bind that cwd to an isolated worktree. */
  | { version: 'probe.governed-codex-profile/v3'; profileId: 'luna-xhigh-isolated-writer-v1'; engine: 'codex'; model: 'gpt-5.6-luna'; reasoningEffort: 'xhigh'; sandbox: 'workspace-write'; approvalPolicy: 'never'; cwd: string; probeMcpTools: ['search', 'extract', 'listFiles']; codexNativeTools: ['apply_patch', 'exec']; fallback: false; retries: 0; };

export interface GovernedCodexRuntimeAttestation {
  version: 'probe.governed-codex-attestation/v1';
  profileId: 'luna-xhigh-readonly-v1';
  requested: { profileDigest: string; cwdDigest: string; probeToolsDigest: string; model: 'gpt-5.6-luna'; reasoningEffort: 'xhigh'; sandbox: 'read-only'; approvalPolicy: 'never'; };
  observed: { source: 'session_configured'; model: 'gpt-5.6-luna'; modelProviderId: 'openai'; reasoningEffort: 'xhigh'; approvalPolicy: 'never'; cwdDigest: string; permissionProfileDigest: string; filesystem: 'restricted-read-root'; network: 'restricted'; };
  evidence: { eventCount: 1; };
  usage: { status: 'unavailable'; };
}

export interface GovernedAnswerResult {
  data: unknown;
  runtimeAttestation: GovernedCodexRuntimeAttestation | GovernedCodexRuntimeAttestationV3 | GovernedCodexExecAttestation;
}

export interface GovernedCodexRuntimeAttestationV2 {
  version: 'probe.governed-codex-attestation/v2';
  profileId: 'luna-xhigh-readonly-v1';
  requested: { profileDigest: string; cwdDigest: string; probeToolsDigest: string; model: 'gpt-5.6-luna'; reasoningEffort: 'xhigh'; sandbox: 'read-only'; approvalPolicy: 'never'; };
  observed: { source: 'session_configured'; model: 'gpt-5.6-luna'; modelProviderId: 'openai'; reasoningEffort: 'xhigh'; approvalPolicy: 'never'; cwdDigest: string; permissionProfileDigest: string; filesystem: 'restricted-read-root'; network: 'restricted'; };
  executionContext: { source: 'caller'; invocationDigest: string; };
  dispatch: { source: 'probe-host-tools-call'; tool: 'codex'; promptDigest: string; promptBytes: number; };
  evidence: { eventCount: 1; };
  usage: { status: 'unavailable'; };
}

export interface GovernedInvocationAnswerResult {
  data: unknown;
  runtimeAttestation: GovernedCodexRuntimeAttestationV2 | GovernedCodexRuntimeAttestationV3 | GovernedCodexExecAttestation;
}

export interface GovernedIdentifiedAnswerResult {
  data: unknown;
  runtimeAttestation: GovernedCodexRuntimeAttestationV2 | GovernedCodexRuntimeAttestationV3 | GovernedCodexExecAttestation;
  resultIdentity: GovernedResultIdentity;
}

export interface GovernedCodexRuntimeAttestationV3 {
  version: 'probe.governed-codex-attestation/v3';
  profileId: 'luna-xhigh-readonly-native-exec-v1' | 'luna-xhigh-isolated-writer-v1';
  requested:
    | { profileDigest: string; cwdDigest: string; probeMcpToolsDigest: string; codexNativeToolsDigest: string; probeMcpTools: ['search', 'extract', 'listFiles']; codexNativeTools: ['exec']; model: 'gpt-5.6-luna'; reasoningEffort: 'xhigh'; sandbox: 'read-only'; approvalPolicy: 'never'; }
    | { profileDigest: string; cwdDigest: string; probeMcpToolsDigest: string; codexNativeToolsDigest: string; probeMcpTools: ['search', 'extract', 'listFiles']; codexNativeTools: ['apply_patch', 'exec']; model: 'gpt-5.6-luna'; reasoningEffort: 'xhigh'; sandbox: 'workspace-write'; approvalPolicy: 'never'; };
  observed:
    | { source: 'session_configured+raw_response_item'; model: 'gpt-5.6-luna'; modelProviderId: 'openai'; reasoningEffort: 'xhigh'; approvalPolicy: 'never'; cwdDigest: string; permissionProfileDigest: string; filesystem: 'restricted-read-root'; network: 'restricted'; nativeTools: { total: number; tools: GovernedCodexNativeToolAggregate[]; }; }
    | { source: 'session_configured+raw_response_item'; model: 'gpt-5.6-luna'; modelProviderId: 'openai'; reasoningEffort: 'xhigh'; approvalPolicy: 'never'; cwdDigest: string; permissionProfileDigest: string; filesystem: 'restricted-write-cwd'; network: 'restricted'; nativeTools: { total: number; tools: GovernedCodexNativeToolAggregate[]; }; };
  executionContext?: { source: 'caller'; invocationDigest: string; };
  dispatch?: { source: 'probe-host-tools-call'; tool: 'codex'; promptDigest: string; promptBytes: number; };
  evidence: { sessionEventCount: 1; nativeCallCount: number; probeMcpCallCount: number; };
  usage: { status: 'unavailable'; };
}

export interface GovernedCodexExecAttestation {
  version: 'probe.governed-codex-exec-attestation/v1';
  profileId: 'luna-xhigh-readonly-v1' | 'luna-xhigh-readonly-native-exec-v1' | 'luna-xhigh-isolated-writer-v1';
  requested: Record<string, unknown>;
  enforced: {
    source: 'probe-host-codex-exec-argv/v1'; transport: 'exec-jsonl-default-auth-v1'; cliPath: string; cliSha256: `sha256:${string}`; cliVersion: string;
    configDigest: `sha256:${string}`; launchDigest: `sha256:${string}`; cwdDigest: string; codexHome: 'omitted';
    environmentPolicy: 'inherit-with-CODEX_HOME-omitted-v1'; ignoreUserConfig: true; ignoreRules: true; ephemeral: true; noShell: true; loopbackMcpDigest: `sha256:${string}`;
  };
  observed: { source: 'codex-exec-jsonl/v1'; threadDigest: string; streamDigest: string; terminal: 'turn.completed'; eventCount: number; completedItemCount: number; agentMessageCount: number; usedToolItems: Array<{ category: 'mcp_tool_call' | 'command_execution' | 'file_change'; name: string | null; status: 'completed'; count: number }>; probeMcpCallCount: number; finalDigest: string; finalBytes: number; processExitCode: 0; processSignal: null; };
  executionContext?: { source: 'caller'; invocationDigest: string };
  dispatch: { source: 'probe-host-exec'; tool: 'codex-exec'; promptDigest: string; promptBytes: number };
  evidence: { eventCount: number; completedItemCount: number; agentMessageCount: number; probeMcpCallCount: number };
  usage: { status: 'observed'; inputTokens: number; cachedInputTokens: number; outputTokens: number };
}

/**
 * Clone options for creating a new agent with shared history
 */
export interface CloneOptions {
  /** Session ID for the cloned agent (defaults to new UUID) */
  sessionId?: string;
  /** Remove internal messages (schema reminders, mermaid fixes, etc.) */
  stripInternalMessages?: boolean;
  /** Keep the system message in cloned history */
  keepSystemMessage?: boolean;
  /** Deep copy messages to prevent mutations */
  deepCopy?: boolean;
  /** Override any ProbeAgent constructor options */
  overrides?: Partial<ProbeAgentOptions>;
}

/**
 * ProbeAgent class - AI-powered code exploration and interaction
 */
export declare class ProbeAgent {
  maxResponseTokens?: number;
  static readonly skillBundleVersion: 1;
  static installPlugin(options: {
    name: string;
    source: string;
    cache: string;
    ref?: string;
    path?: string;
    inventory?: string;
    refreshInterval?: string;
    cacheStrategy?: 'background' | 'fresh' | 'cache-only';
    requiredSkills?: string[];
    sha256?: string;
    githubToken?: (owner: string, repo: string) => Promise<string | undefined>;
  }): Promise<{ root: string; sha256: string }>;
  static readAutomaticSkill(options: {
    root: string;
    sha256: string;
    allow: string[];
    name: string;
    plugin?: string;
    resources?: string[];
  }): Promise<string>;
  static resolveSkillCatalog(options: NonNullable<ProbeAgentOptions['skillBundle']>): Promise<string[]>;
  /** Unique session identifier */
  readonly sessionId: string;
  
  /** Current chat history */
  history: ChatMessage[];
  
  /** Event emitter for tool execution updates */
  readonly events: EventEmitter & ProbeAgentEvents;
  
  /** Whether the agent allows code editing */
  readonly allowEdit: boolean;
  
  /** Allowed search folders */
  readonly allowedFolders: string[];

  /** Working directory for resolving relative paths */
  readonly cwd: string | null;

  /** Debug mode status */
  readonly debug: boolean;
  
  /** Whether operations have been cancelled */
  cancelled: boolean;
  readonly abortSignal: AbortSignal;

  /**
   * Create a new ProbeAgent instance
   */
  constructor(options?: ProbeAgentOptions);

  /**
   * Initialize the agent asynchronously (must be called after constructor)
   * This method initializes MCP, merges MCP tools, loads history from storage,
   * and performs CLI fallback detection (claude-code/codex) when no API keys are set.
   * @returns Promise that resolves when initialization is complete
   */
  initialize(): Promise<void>;

  /**
   * Answer a question with optional image attachments
   * @param message - The question or prompt
   * @param images - Optional array of image data or paths
   * @param options - Additional options for the response
   * @returns Promise resolving to the AI response
   */
  answer(message: string, images?: any[], options?: AnswerOptions): Promise<string>;

  answerGoverned(message: string, options: GovernedIdentifiedAnswerOptions, images?: any[]): Promise<GovernedIdentifiedAnswerResult>;
  answerGoverned(message: string, options: GovernedInvocationAnswerOptions, images?: any[]): Promise<GovernedInvocationAnswerResult>;
  answerGoverned(message: string, options: GovernedAnswerOptions, images?: any[]): Promise<GovernedAnswerResult>;
  previewGovernedAnswerDispatch(message: string, options: GovernedAnswerDispatchOptions): Promise<Readonly<GovernedAnswerDispatch>>;

  /**
   * Get token usage statistics
   * @returns Current token usage information
   */
  getTokenUsage(): TokenUsage;

  /**
   * Cancel any ongoing operations
   */
  cancel(): void;

  /** Close engine subprocess and MCP resources. */ close(): Promise<void>;

  /**
   * Clear the conversation history
   */
  clearHistory(): void;

  /**
   * Add a message to the conversation history
   * @param message - Message to add
   */
  addMessage(message: ChatMessage): void;

  /**
   * Set the conversation history
   * @param messages - Array of chat messages
   */
  setHistory(messages: ChatMessage[]): void;

  /**
   * Clone this agent's session to create a new agent with shared conversation history
   * @param options - Clone options
   * @returns New agent instance with cloned history
   */
  clone(options?: CloneOptions): ProbeAgent;
}

/**
 * Search tool configuration options
 */
export interface SearchOptions {
  /** Working directory for relative paths */
  cwd?: string;
  /** Session identifier */
  sessionId?: string;
  /** Debug mode */
  debug?: boolean;
  /** Default search path */
  defaultPath?: string;
  /** Allowed search folders */
  allowedFolders?: string[];
}

/**
 * Search parameters
 */
export interface SearchParams {
  /** Search query */
  query: string;
  /** Path to search in */
  path?: string;
  /** Maximum number of results */
  maxResults?: number;
  /** Search timeout in seconds */
  timeout?: number;
  /** Allow test files in results */
  allowTests?: boolean;
  /** Session ID */
  sessionId?: string;
}

/**
 * Query tool parameters for structural code search
 */
export interface QueryParams {
  /** AST-grep pattern */
  pattern: string;
  /** Path to search in */
  path?: string;
  /** Programming language */
  language?: string;
  /** Maximum number of results */
  maxResults?: number;
  /** Session ID */
  sessionId?: string;
}

/**
 * Symbols tool parameters
 */
export interface SymbolsParams {
  /** Files to list symbols from */
  files: string[];
  /** Working directory for resolving relative paths */
  cwd?: string;
  /** Include test functions/methods */
  allowTests?: boolean;
  /** Binary options */
  binaryOptions?: {
    forceDownload?: boolean;
    version?: string;
  };
}

/**
 * A node in the symbol tree
 */
export interface SymbolNode {
  /** Symbol name */
  name: string;
  /** Symbol kind (function, struct, class, const, etc.) */
  kind: string;
  /** Clean signature without body */
  signature: string;
  /** Start line (1-indexed) */
  line: number;
  /** End line (1-indexed) */
  end_line: number;
  /** Nested symbols (methods inside classes/impl blocks, etc.) */
  children?: SymbolNode[];
}

/**
 * Symbols extracted from a single file
 */
export interface FileSymbols {
  /** File path */
  file: string;
  /** Top-level symbols with optional nesting */
  symbols: SymbolNode[];
}

/**
 * Symbols tool function type
 */
export type SymbolsTool = (options?: SearchOptions) => {
  execute(params: { file: string }): Promise<string>;
};

/**
 * Extract tool parameters
 */
export interface ExtractParams {
  /** Files and line numbers or symbols to extract */
  files?: string[];
  /** Path to a file containing unstructured text to extract file paths from */
  inputFile?: string;
  /** Content to pipe to stdin (e.g., git diff output). Alternative to inputFile or files. */
  content?: string | Buffer;
  /** Path to search in */
  path?: string;
  /** Native execution timeout in seconds. Omit or set zero for no deadline. */
  timeout?: number;
  /** Number of context lines */
  contextLines?: number;
  /** Output format */
  format?: 'markdown' | 'plain' | 'json' | 'xml' | 'color' | 'outline-xml' | 'outline-diff';
  /** Include test files */
  allowTests?: boolean;
  /** Return results as parsed JSON instead of string */
  json?: boolean;
  /** Session ID */
  sessionId?: string;
}

/**
 * Tool execution result
 */
export interface ToolResult {
  /** Whether the operation was successful */
  success: boolean;
  /** Result data */
  result?: any;
  /** Error message if failed */
  error?: string;
  /** Execution metadata */
  metadata?: any;
}

/**
 * Search tool function type
 */
export type SearchTool = (options?: SearchOptions) => {
  execute(params: SearchParams): Promise<ToolResult>;
};

/**
 * Query tool function type
 */
export type QueryTool = (options?: SearchOptions) => {
  execute(params: QueryParams): Promise<ToolResult>;
};

/**
 * Extract tool function type
 */
export type ExtractTool = (options?: SearchOptions) => {
  /** Follow a search hint with space-separated targets. Quote paths containing spaces or commas. */
  execute(params: { targets: string; allow_tests?: boolean } & (
    { exact_lines?: boolean; bounded_lines?: false } |
    { exact_lines?: false; bounded_lines?: boolean }
  )): Promise<string>;
  execute(params: ExtractParams): Promise<ToolResult>;
};

/** Options shared by the direct functions, independent of agent tool settings. */
interface DirectOptions {
  cwd?: string;
  json?: boolean;
  binaryOptions?: { forceDownload?: boolean; version?: string };
}

export interface DirectSearchOptions<Path extends string | readonly string[] = string> extends DirectOptions {
  /** For compatibility with tool clients, an array uses only its first query. */
  query: string | string[];
  /** Object calls accept a literal path or an array of roots in a single session. */
  path: Path;
  format?: 'terminal' | 'markdown' | 'plain' | 'json' | 'xml' | 'color' | 'outline' | 'outline-xml';
  /** Use 'new' to start pagination. Reuse the returned ID for the next page. */
  session?: string;
  maxTokens?: number | null;
  maxBytes?: number;
  maxResults?: number;
  timeout?: number;
  allowTests?: boolean;
  language?: string;
  lsp?: boolean;
  exact?: boolean;
  strictElasticSyntax?: boolean;
  filesOnly?: boolean;
  ignore?: string | string[];
  excludeFilenames?: boolean;
  reranker?: string;
  frequencySearch?: boolean;
  noMerge?: boolean;
  mergeThreshold?: number;
}

export interface DirectQueryOptions extends DirectOptions {
  pattern: string;
  path: string;
  format?: 'markdown' | 'plain' | 'json' | 'xml' | 'color' | 'outline-xml';
  language?: string;
  allowTests?: boolean;
  withContext?: boolean;
  ignore?: string | string[];
  maxResults?: number;
}

type LiteralRead = (
  /** Require every line of each explicit file:start-end range. */
  { exactLines: boolean; boundedLines?: false } |
  /** Allow an estimated end past EOF if the first line exists. */
  { boundedLines: boolean; exactLines?: false }
) & {
  contextLines?: 0;
  format?: Exclude<ExtractParams['format'], 'outline-diff'>;
};

type OrdinaryRead = Pick<ExtractParams, 'contextLines' | 'format'> & { exactLines?: false; boundedLines?: false };

export type DirectExtractOptions = DirectOptions &
  Pick<ExtractParams, 'allowTests' | 'timeout'> & { lsp?: boolean } & (
    (LiteralRead & { files: string[]; inputFile?: never; content?: never }) |
    (OrdinaryRead & Pick<ExtractParams, 'files' | 'inputFile' | 'content'> &
      ({ files: string[] } | { inputFile: string } | { content: string | Buffer }))
  );

/** JSON requests can return raw text if the binary replies with invalid JSON. */
export interface ProbeResponse {
  results: Array<{
    file: string;
    lines: [number, number];
    code?: string;
    content?: string;
    [field: string]: unknown;
  }>;
  summary: { count: number; total_bytes: number; total_tokens: number };
  session?: string;
  [field: string]: unknown;
}

type TextOnly<T extends { format?: string }> = T & {
  json?: false;
  format?: Exclude<T['format'], 'json'>;
};

/** Search a project. In positional calls, path defaults to the current directory. */
export declare function search(options: TextOnly<DirectSearchOptions<string | readonly string[]>>): Promise<string>;
export declare function search(options: DirectSearchOptions<string | readonly string[]>): Promise<string | ProbeResponse>;
export declare function search(
  query: string,
  path?: string,
  options?: Pick<DirectSearchOptions, 'maxResults' | 'timeout' | 'allowTests'>
): Promise<string>;

/** Run a structural query. The CLI detects the language when omitted. */
export declare function query(options: TextOnly<DirectQueryOptions>): Promise<string>;
export declare function query(options: DirectQueryOptions): Promise<string | ProbeResponse>;
export declare function query(
  pattern: string,
  path?: string,
  options?: Pick<DirectQueryOptions, 'language' | 'maxResults'>
): Promise<string>;

/**
 * Standard grep-style search that works across multiple operating systems
 *
 * Use this for searching non-code files (logs, config files, text files, etc.)
 * that are not supported by probe's semantic search. For code files, prefer
 * using the search() function which provides AST-aware semantic search.
 *
 * @param options - Grep options
 * @param options.pattern - Regular expression pattern to search for
 * @param options.paths - Path or array of paths to search in
 * @param options.ignoreCase - Case-insensitive search (-i flag)
 * @param options.lineNumbers - Show line numbers in output (-n flag)
 * @param options.count - Only show count of matches per file (-c flag)
 * @param options.filesWithMatches - Only show filenames that contain matches (-l flag)
 * @param options.filesWithoutMatches - Only show filenames that do not contain matches (-L flag)
 * @param options.invertMatch - Invert match: show lines that do NOT match (-v flag)
 * @param options.beforeContext - Number of lines of context before match (-B flag)
 * @param options.afterContext - Number of lines of context after match (-A flag)
 * @param options.context - Number of lines of context before and after match (-C flag)
 * @param options.noGitignore - Do not respect .gitignore files (--no-gitignore flag)
 * @param options.color - Colorize output: 'always', 'never', 'auto' (--color flag)
 * @param options.maxCount - Stop reading a file after N matching lines (-m flag)
 * @returns Promise resolving to grep results as string
 */
export declare function grep(options: {
  pattern: string;
  paths: string | string[];
  ignoreCase?: boolean;
  lineNumbers?: boolean;
  count?: boolean;
  filesWithMatches?: boolean;
  filesWithoutMatches?: boolean;
  invertMatch?: boolean;
  beforeContext?: number;
  afterContext?: number;
  context?: number;
  noGitignore?: boolean;
  color?: 'always' | 'never' | 'auto';
  maxCount?: number;
  binaryOptions?: {
    forceDownload?: boolean;
    version?: string;
  };
}): Promise<string>;

/**
 * List symbols (functions, structs, classes, constants, etc.) in files
 */
export declare function symbols(options: SymbolsParams): Promise<FileSymbols[]>;

type ExtractSettings = LiteralRead | OrdinaryRead;

/** Extract selectors relative to cwd (the second argument in positional calls). */
export declare function extract(options: TextOnly<DirectExtractOptions>): Promise<string>;
export declare function extract(options: DirectExtractOptions): Promise<string | ProbeResponse>;
export declare function extract(files: string[], path?: string, options?: TextOnly<ExtractSettings>): Promise<string>;
export declare function extract(files: string[], path?: string, options?: ExtractSettings): Promise<string | ProbeResponse>;

/**
 * Create search tool instance
 */
export declare function searchTool(options?: SearchOptions): ReturnType<SearchTool>;

/**
 * Create query tool instance
 */
export declare function queryTool(options?: SearchOptions): ReturnType<QueryTool>;

/**
 * Create extract tool instance
 */
export declare function extractTool(options?: SearchOptions): ReturnType<ExtractTool>;

/**
 * Create symbols tool instance
 */
export declare function symbolsTool(options?: SearchOptions): ReturnType<SymbolsTool>;

/**
 * Get the path to the probe binary
 */
export declare function getBinaryPath(): string;

/**
 * Set the path to the probe binary
 */
export declare function setBinaryPath(path: string): void;

/**
 * List files by directory level
 */
export declare function listFilesByLevel(
  path?: string,
  options?: {
    maxLevel?: number;
    includeHidden?: boolean;
  }
): Promise<any>;

/**
 * Default system message for AI interactions
 */
export declare const DEFAULT_SYSTEM_MESSAGE: string;

/**
 * Content record for a tracked symbol
 */
export interface ContentRecord {
  /** SHA-256 content hash (first 16 hex chars) */
  contentHash: string;
  /** 1-indexed start line */
  startLine: number;
  /** 1-indexed end line */
  endLine: number;
  /** Symbol name, if from a symbol extract */
  symbolName: string | null;
  /** How the content was obtained: 'extract' or 'edit' */
  source: string;
  /** When the record was created (ms since epoch) */
  timestamp: number;
}

/**
 * Result of a staleness check
 */
export interface FileCheckResult {
  /** Whether the file is safe to edit */
  ok: boolean;
  /** Reason for rejection: 'untracked' or 'stale' */
  reason?: 'untracked' | 'stale';
  /** Human-readable message explaining the rejection */
  message?: string;
}

/**
 * Compute a SHA-256 content hash for a code block.
 * Normalizes trailing whitespace per line for robustness.
 */
export declare function computeContentHash(content: string): string;

/**
 * Per-session content-aware file state tracker for safe multi-edit workflows.
 * Two-tier tracking: file-level "seen" flag + symbol-level content hashes.
 * Edits proceed when the target symbol hasn't changed, even if other parts of the file changed.
 */
export declare class FileTracker {
  constructor(options?: { debug?: boolean });

  /** Mark a file as seen (read via search/extract) */
  markFileSeen(resolvedPath: string): void;

  /** Check if a file has been seen in this session */
  isFileSeen(resolvedPath: string): boolean;

  /** Store a content hash for a symbol */
  trackSymbolContent(resolvedPath: string, symbolName: string, code: string, startLine: number, endLine: number, source?: string): void;

  /** Look up a stored content record for a symbol */
  getSymbolRecord(resolvedPath: string, symbolName: string): ContentRecord | null;

  /** Check if a symbol's current content matches what was stored */
  checkSymbolContent(resolvedPath: string, symbolName: string, currentCode: string): FileCheckResult;

  /** Track files from extract target strings (marks as seen, hashes symbol targets) */
  trackFilesFromExtract(targets: string[], cwd: string): Promise<void>;

  /** Track files from probe search/extract output text (marks as seen) */
  trackFilesFromOutput(output: string, cwd: string): Promise<void>;

  /** Check if a file is safe to edit (seen-check only) */
  checkBeforeEdit(resolvedPath: string): FileCheckResult;

  /** Mark file as seen after write, invalidate content records */
  trackFileAfterWrite(resolvedPath: string): Promise<void>;

  /** Update stored hash after successful symbol write */
  trackSymbolAfterWrite(resolvedPath: string, symbolName: string, code: string, startLine: number, endLine: number): void;

  /** Remove all content records for a file */
  invalidateFileRecords(resolvedPath: string): void;

  /** Quick sync check if a file is being tracked (alias for isFileSeen) */
  isTracked(resolvedPath: string): boolean;

  /** Clear all tracking state */
  clear(): void;
}

/**
 * Edit tool configuration options
 */
export interface EditToolOptions {
  /** Debug mode */
  debug?: boolean;
  /** Allowed directories for file operations */
  allowedFolders?: string[];
  /** Working directory for resolving relative paths */
  cwd?: string;
  /** Workspace root for relative path display */
  workspaceRoot?: string;
  /** File tracker for staleness detection (created automatically by ProbeAgent) */
  fileTracker?: FileTracker;
}

/**
 * Edit tool parameters (text mode)
 */
export interface EditTextParams {
  /** Path to the file to edit */
  file_path: string;
  /** Text to find in the file (copy verbatim) */
  old_string: string;
  /** Replacement text */
  new_string: string;
  /** Replace all occurrences (default: false) */
  replace_all?: boolean;
}

/**
 * Edit tool parameters (symbol replace mode)
 */
export interface EditSymbolReplaceParams {
  /** Path to the file to edit */
  file_path: string;
  /** Symbol name to replace (e.g. "myFunction", "MyClass.myMethod") */
  symbol: string;
  /** New code to replace the symbol with */
  new_string: string;
}

/**
 * Edit tool parameters (symbol insert mode)
 */
export interface EditSymbolInsertParams {
  /** Path to the file to edit */
  file_path: string;
  /** Symbol name to insert near */
  symbol: string;
  /** New code to insert */
  new_string: string;
  /** Insert before or after the symbol */
  position: 'before' | 'after';
}

/**
 * Line-targeted edit parameters
 */
export interface EditLineTargetedParams {
  /** Path to the file to edit */
  file_path: string;
  /** New code content */
  new_string: string;
  /** Line reference (e.g. "42" or "42:ab" with hash) */
  start_line: string;
  /** End of line range, inclusive (e.g. "55" or "55:cd"). Defaults to start_line. */
  end_line?: string;
  /** Insert before or after the line instead of replacing */
  position?: 'before' | 'after';
}

/**
 * Create tool parameters
 */
export interface CreateParams {
  /** Path where the file should be created */
  file_path: string;
  /** Content to write to the file */
  content: string;
  /** Overwrite if file exists (default: false) */
  overwrite?: boolean;
}

/**
 * Create edit tool instance
 */
export declare function editTool(options?: EditToolOptions): {
  execute(params: EditTextParams | EditSymbolReplaceParams | EditSymbolInsertParams | EditLineTargetedParams): Promise<string>;
};

/**
 * Create create tool instance
 */
export declare function createTool(options?: EditToolOptions): {
  execute(params: CreateParams): Promise<string>;
};

/**
 * Schema definitions
 */
export declare const searchSchema: any;
export declare const querySchema: any;
export declare const extractSchema: any;
export declare const symbolsSchema: any;
export declare const editSchema: any;
export declare const createSchema: any;
export declare const attemptCompletionSchema: any;

/**
 * Tool definitions for AI frameworks
 */
export declare const searchToolDefinition: any;
export declare const queryToolDefinition: any;
export declare const extractToolDefinition: any;
export declare const editToolDefinition: string;
export declare const createToolDefinition: string;
export declare const attemptCompletionToolDefinition: any;

/**
 * Parse XML tool calls
 */
export declare function parseXmlToolCall(xmlString: string): any;

/**
 * Legacy tools object (deprecated - use individual tool functions instead)
 * @deprecated Use searchTool, queryTool, extractTool functions instead
 */
export declare const tools: {
  search: ReturnType<SearchTool>;
  query: ReturnType<QueryTool>;
  extract: ReturnType<ExtractTool>;
};

/**
 * ProbeAgent Events interface
 */
export interface ProbeAgentEvents {
  on(event: 'toolCall', listener: (event: ToolCallEvent | GovernedCodexNativeToolAggregate) => void): this;
  emit(event: 'toolCall', payload: ToolCallEvent | GovernedCodexNativeToolAggregate): boolean;
  removeListener(event: 'toolCall', listener: (event: ToolCallEvent | GovernedCodexNativeToolAggregate) => void): this;
  removeAllListeners(event?: 'toolCall'): this;
}

/**
 * Simple telemetry configuration (no OpenTelemetry dependencies)
 */
export interface SimpleTelemetryOptions {
  /** Enable console logging */
  enableConsole?: boolean;
  /** Enable file logging */
  enableFile?: boolean;
  /** File path for logs */
  filePath?: string;
}

/**
 * Simple telemetry class for basic tracing without OpenTelemetry
 */
export declare class SimpleTelemetry {
  constructor(options?: SimpleTelemetryOptions);
  log(message: string, data?: any): void;
  flush(): Promise<void>;
  shutdown(): Promise<void>;
}

/**
 * Simple application tracer for basic operations
 */
export declare class SimpleAppTracer {
  constructor(telemetry?: SimpleTelemetry, sessionId?: string);
  isEnabled(): boolean;
  log(operation: string, data?: any): void;
  flush(): Promise<void>;
  shutdown(): Promise<void>;
}

/**
 * Initialize simple telemetry from options
 */
export declare function initializeSimpleTelemetryFromOptions(options: any): SimpleTelemetry;

/**
 * Full OpenTelemetry configuration options
 */
export interface TelemetryConfigOptions {
  /** Service name for tracing */
  serviceName?: string;
  /** Service version */
  serviceVersion?: string;
  /** Enable file export */
  enableFile?: boolean;
  /** Enable remote OTLP export */
  enableRemote?: boolean;
  /** Enable console export */
  enableConsole?: boolean;
  /** File path for trace export */
  filePath?: string;
  /** Remote OTLP endpoint URL */
  remoteEndpoint?: string;
}

/**
 * Full OpenTelemetry configuration class
 */
export declare class TelemetryConfig {
  constructor(options?: TelemetryConfigOptions);

  /** Initialize the OpenTelemetry SDK */
  initialize(): void;

  /** Get the tracer instance */
  getTracer(): any;

  /** Create a span with attributes */
  createSpan(name: string, attributes?: Record<string, any>): any;

  /** Wrap a function with automatic span creation */
  wrapFunction(name: string, fn: Function, attributes?: Record<string, any>): Function;

  /** Force flush all pending spans */
  forceFlush(): Promise<void>;

  /** Shutdown telemetry */
  shutdown(): Promise<void>;
}

/**
 * Application-specific tracing layer for AI operations
 */
export declare class AppTracer {
  constructor(telemetryConfig?: TelemetryConfig, sessionId?: string);

  /** Check if tracing is enabled */
  isEnabled(): boolean;

  /** Create a root span for the agent session */
  createSessionSpan(attributes?: Record<string, any>): any;

  /** Create a span for AI model requests */
  createAISpan(modelName: string, provider: string, attributes?: Record<string, any>): any;

  /** Create a span for tool calls */
  createToolSpan(toolName: string, attributes?: Record<string, any>): any;

  /** Create a span for code search operations */
  createSearchSpan(query: string, attributes?: Record<string, any>): any;

  /** Create a span for code extraction operations */
  createExtractSpan(files: string | string[], attributes?: Record<string, any>): any;

  /** Create a span for agent iterations */
  createIterationSpan(iteration: number, attributes?: Record<string, any>): any;

  /** Create a span for delegation operations */
  createDelegationSpan(task: string, attributes?: Record<string, any>): any;

  /** Create a span for JSON validation operations */
  createJsonValidationSpan(responseLength: number, attributes?: Record<string, any>): any;

  /** Create a span for Mermaid validation operations */
  createMermaidValidationSpan(diagramCount: number, attributes?: Record<string, any>): any;

  /** Create a span for schema processing operations */
  createSchemaProcessingSpan(schemaType: string, attributes?: Record<string, any>): any;

  /** Record delegation events */
  recordDelegationEvent(eventType: string, data?: Record<string, any>): void;

  /** Record JSON validation events */
  recordJsonValidationEvent(eventType: string, data?: Record<string, any>): void;

  /** Record Mermaid validation events */
  recordMermaidValidationEvent(eventType: string, data?: Record<string, any>): void;

  /** Add an event to the current span */
  addEvent(name: string, attributes?: Record<string, any>): void;

  /** Set attributes on the current span */
  setAttributes(attributes: Record<string, any>): void;

  /** Wrap a function with automatic span creation */
  wrapFunction(spanName: string, fn: Function, attributes?: Record<string, any>): Function;

  /** Execute a function within a span context */
  withSpan(spanName: string, fn: Function, attributes?: Record<string, any>): Promise<any>;

  /** Force flush all pending spans */
  flush(): Promise<void>;

  /** Shutdown tracing */
  shutdown(): Promise<void>;
}

/**
 * Initialize full OpenTelemetry telemetry from options
 */
export declare function initializeTelemetryFromOptions(options: any): TelemetryConfig;

// Default export for ES modules
export { ProbeAgent as default };

/** Follow a Git branch without changing existing checkouts. */
export declare function gitSnapshot(options: {
  cache: string;
  source: string;
  ref: string;
  refreshInterval?: string;
  cacheStrategy?: 'background' | 'fresh' | 'cache-only';
  depth?: number;
  timeout?: number;
  environment?: (dir: string) => NodeJS.ProcessEnv | Promise<NodeJS.ProcessEnv>;
  onError?: () => void;
}): Promise<{dir: string; commit: string; checkedAt: number}>;

/** Typed, single-call decisions. Requires Node.js 22.12 or newer at execution time. */
export interface DecisionConfig {
  provider: 'google' | 'fireworks' | 'typesafe';
  model: string;
  /** Name of a host environment variable containing the full decision endpoint. */
  endpoint_env?: string;
  api_key_env?: string;
  timeout_ms?: number;
}

export interface DecisionQuestion {
  type: 'boolean' | 'choice';
  instructions: string;
  options?: Record<string, string>;
}

export interface DecisionAnswer {
  type: DecisionQuestion['type'];
  /** Probability of yes, independent of confidence in the winning answer. */
  probability?: number;
  value?: string;
  probabilities?: Record<string, number>;
  confidence?: number;
}

export interface DecisionResult {
  provider: DecisionConfig['provider'];
  model: string;
  reported_model?: string;
  answers: Record<string, DecisionAnswer>;
  usage: {
    input_tokens: number;
    output_tokens: number;
    cached_input_tokens?: number;
  };
}

export declare class DecisionError extends Error {
  readonly code: 'config' | 'input' | 'timeout' | 'aborted' | 'transport' | 'http' | 'response';
  constructor(code: DecisionError['code'], message: string);
}

/** Structural validation never reads secrets or performs I/O. */
export declare function validateDecisionConfig(value: unknown): asserts value is DecisionConfig;
export declare function validateDecisionQuestions(
  value: unknown,
  provider?: DecisionConfig['provider']
): asserts value is Record<string, DecisionQuestion>;

export declare function decide(
  config: DecisionConfig,
  input: unknown,
  questions: Record<string, DecisionQuestion>,
  signal?: AbortSignal,
  fallbackConfig?: false | { providers: [DecisionConfig] }
): Promise<DecisionResult>;

export type CompletionCheckOptions =
  | { mode: 'always'; decision?: DecisionConfig; questions?: Record<string, string> }
  | {
      mode: 'shadow' | 'conditional';
      decision: DecisionConfig;
      /** Stable criterion IDs mapped to positive questions. */
      questions: Record<string, string>;
      /** Explicit, sanitized user request. Missing or blank keeps normal review. */
      request?: string;
      /** Optional, separately sanitized evidence. Never includes tool history automatically. */
      evidence?: string;
    };

export interface CompletionCheckEvent {
  mode: CompletionCheckOptions['mode'];
  outcome: 'pass' | 'fail' | 'uncertain' | 'error' | 'oversize' | 'sensitive' | 'always';
  errorCode?: DecisionError['code'] | 'internal';
  durationMs: number;
  inputTokens?: number;
  outputTokens?: number;
  review: 'skipped' | 'changed' | 'unchanged' | 'rejected' | 'error';
  reviewDurationMs: number;
  reviewInputTokens?: number;
  reviewOutputTokens?: number;
  criteria: Array<{ id: string; outcome: 'pass' | 'fail' | 'uncertain'; probability: number }>;
}

export declare function validateCompletionCheck(value: unknown): asserts value is CompletionCheckOptions;
