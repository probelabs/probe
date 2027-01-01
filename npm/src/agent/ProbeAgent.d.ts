import type { CompletionCheckOptions, CompletionCheckEvent } from '../../index.js';
export type { CompletionCheckOptions, CompletionCheckEvent } from '../../index.js';
// TypeScript definitions for ProbeAgent class
import { EventEmitter } from 'events';
import type { RetryOptions } from './RetryManager';
import type { FallbackOptions } from './FallbackManager';

// ============================================================================
// Timeout Configuration Constants
// ============================================================================

/**
 * Default activity timeout for engine streams (3 minutes / 180000ms).
 * This is the time allowed between stream chunks before considering the stream stalled.
 */
export const ENGINE_ACTIVITY_TIMEOUT_DEFAULT: number;

/**
 * Minimum allowed activity timeout (5 seconds / 5000ms).
 */
export const ENGINE_ACTIVITY_TIMEOUT_MIN: number;

/**
 * Maximum allowed activity timeout (10 minutes / 600000ms).
 */
export const ENGINE_ACTIVITY_TIMEOUT_MAX: number;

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
  promptType?: 'code-explorer' | 'code-searcher' | 'engineer' | 'code-review' | 'support' | 'architect';
  /** Allow the use of the 'edit' and 'create' tools for code editing */
  allowEdit?: boolean;
  /** Enable the delegate tool for task distribution to subagents */
  enableDelegate?: boolean;
  /** Architecture context filename to embed from repo root (defaults to AGENTS.md with CLAUDE.md fallback; ARCHITECTURE.md is always included when present) */
  architectureFileName?: string;
  /** Enable the execute_plan DSL orchestration tool */
  enableExecutePlan?: boolean;
  /** Enable bash tool for command execution */
  enableBash?: boolean;
  /** Bash tool configuration (allow/deny patterns) */
  bashConfig?: {
    /** Additional allowed command patterns */
    allow?: string[];
    /** Additional denied command patterns */
    deny?: string[];
    /** Disable default allow list */
    disableDefaultAllow?: boolean;
    /** Disable default deny list */
    disableDefaultDeny?: boolean;
    /** Enable debug logging for permission checks */
    debug?: boolean;
  };
  /** Working directory. An explicit allowed root also anchors native tool paths. */
  cwd?: string;
  /** Directories the agent can access, including linked project roots. */
  allowedFolders?: string[];
  /** Search directory path */
  path?: string;
  /** Use a delegated code-search subagent for the search tool (default: true) */
  searchDelegate?: boolean;
  /** Force specific AI provider */
  provider?: 'anthropic' | 'openai' | 'google' | 'bedrock' | 'codex';
  /** Override model name */
  model?: string;
  /** Custom HTTP headers added to all AI provider requests (e.g., for gateway routing/tracing). Supports static object or a function returning headers. */
  providerHeaders?: Record<string, string> | (() => Record<string, string>);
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
  /** List of allowed tool names. Use ['*'] for all tools (default), [] or null for no tools (raw AI mode), or specific tool names like ['search', 'query', 'extract']. Supports exclusion with '!' prefix (e.g., ['*', '!bash']). */
  allowedTools?: string[] | null;
  /** Attested, fail-closed Codex runtime profile. Requires provider codex and an exact allowedTools match. */
  governedCodexProfile?: GovernedCodexProfile;
  /** Transport for an attested governed Codex profile. The exec transport requires codexBin and codexSha256. */
  governedCodexTransport?: 'mcp-server-v1' | 'exec-jsonl-default-auth-v1';
  /** Absolute Codex executable used by exec-jsonl-default-auth-v1. */
  codexBin?: string;
  /** Caller-supplied SHA-256 (sha256:<64 hex> or bare 64 hex) for codexBin. */
  codexSha256?: string;
  /** Convenience flag to disable all tools (equivalent to allowedTools: []). Takes precedence over allowedTools if set. */
  disableTools?: boolean;
  /** Retry configuration for handling transient API failures */
  retry?: RetryOptions;
  /** Fallback configuration for multi-provider support */
  fallback?: FallbackOptions | { auto: boolean };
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
  /** Custom prompt to run after completion for validation/review (runs before mermaid/JSON validation) */
  completionPrompt?: string;
  /** Optional check before completionPrompt. No check when completionPrompt is absent. */
  completionCheck?: CompletionCheckOptions;
  /** Best effort. A shadow event may arrive after answer() returns. */
  onCompletionCheck?: (event: CompletionCheckEvent) => void;
  /** Enable task management system for tracking multi-step progress */
  enableTasks?: boolean;
  /** Timeout in ms for AI requests (default: 120000 or REQUEST_TIMEOUT env var). `0` disables the per-request deadline; Codex startup remains bounded. */
  requestTimeout?: number;
  /** Maximum timeout in ms for the entire operation including all retries and fallbacks (default: 300000 or MAX_OPERATION_TIMEOUT env var). `0` disables the overall operation deadline. */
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
}

/**
 * Emitted when the negotiated timeout observer grants a time extension.
 * Parent processes should listen to this event and extend their own deadlines accordingly.
 */
export interface TimeoutExtendedEvent {
  /** Duration of the granted extension in milliseconds */
  grantedMs: number;
  /** Reason the observer granted the extension */
  reason: string;
  /** Number of extensions used so far */
  extensionsUsed: number;
  /** Number of extensions remaining */
  extensionsRemaining: number;
  /** Total extra time granted across all extensions in ms */
  totalExtraTimeMs: number;
  /** Remaining budget for future extensions in ms */
  budgetRemainingMs: number;
}

/**
 * Emitted when the negotiated timeout observer declines an extension and begins wind-down.
 * After this event, the agent will produce its final answer and no more extensions will be granted.
 */
export interface TimeoutWindingDownEvent {
  /** Reason the observer declined the extension */
  reason: string;
  /** Number of extensions used before declining */
  extensionsUsed: number;
  /** Total extra time granted across all extensions in ms */
  totalExtraTimeMs: number;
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
  /** Remove internal messages (schema reminders, schema formatting prompts, mermaid fixes, etc.) */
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
  /** Returns null for an explicit-only skill unless the host supplies its exact name. */
  static readSkillInstructions(options: Parameters<typeof ProbeAgent.readAutomaticSkill>[0] & {
    activate?: string;
  }): Promise<string | null>;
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
  
  /** Debug mode status */
  readonly debug: boolean;
  
  /** Whether operations have been cancelled */
  cancelled: boolean;
  readonly abortSignal: AbortSignal;

  /** AI provider being used */
  readonly clientApiProvider?: string;
  
  /** Current AI model */
  readonly model?: string;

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
 * ProbeAgent Events interface
 */
export interface ProbeAgentEvents {
  on(event: 'toolCall', listener: (event: ToolCallEvent | GovernedCodexNativeToolAggregate) => void): this;
  emit(event: 'toolCall', event: ToolCallEvent | GovernedCodexNativeToolAggregate): boolean;
  removeListener(event: 'toolCall', listener: (event: ToolCallEvent | GovernedCodexNativeToolAggregate) => void): this;
  removeAllListeners(event?: 'toolCall'): this;
}

// Default export
export { ProbeAgent as default };
