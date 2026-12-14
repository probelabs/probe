/**
 * Shared provider/model creation utilities.
 * Single source of truth for AI SDK provider instantiation.
 * Used by FallbackManager, ProbeAgent, and lightweight LLM calls (e.g., dedup checker).
 * @module utils/provider
 */

import { createAnthropic } from '@ai-sdk/anthropic';
import { createOpenAI } from '@ai-sdk/openai';
import { createOpenAICompatible } from '@ai-sdk/openai-compatible';
import { createGoogleGenerativeAI } from '@ai-sdk/google';
import { createAmazonBedrock } from '@ai-sdk/amazon-bedrock';

export const US_ERGO = 'us.amazon.ergo-1.0';

// Snapshot the same explicit settings for the parent and the tools it builds.
// Only infer a provider for unambiguous profiles. Explicit settings win.
export function resolveAgentTarget(options = {}, env = process.env) {
	const model = options.model || env.MODEL_NAME;
	const provider = options.provider || env.FORCE_PROVIDER?.toLowerCase() ||
		(model === US_ERGO ? 'bedrock' : null);
	return { provider, model: options.model || (provider && model) || null };
}

// Bedrock Converse rejects Probe's sampling defaults for Ergo. Use AWS's
// stateless chat interface for bearer-authenticated US Ergo calls. This
// factory is shared by the parent, cloned agents, delegates and dedup checks.
function createErgoProvider(config) {
	const region = config.region || process.env.AWS_REGION;
	if (!/^us-(east|west)-[12]$/.test(region)) {
		throw new Error('US Ergo requires an explicit US AWS_REGION');
	}
	return createOpenAICompatible({
		name: 'bedrock-ergo',
		baseURL: `https://bedrock-runtime.${region}.amazonaws.com/openai/v1`,
		apiKey: config.apiKey,
		...(config.headers && { headers: config.headers }),
		supportsStructuredOutputs: true,
		includeUsage: true,
		fetch: (url, init) => fetch(url, { ...init, redirect: 'error' }),
		transformRequestBody(body) {
			if (body.model !== US_ERGO) throw new Error('Unexpected Bedrock Ergo model');
			const request = { ...body };
			delete request.temperature;
			delete request.top_p;
			delete request.max_tokens;
			request.max_completion_tokens = body.max_completion_tokens ?? body.max_tokens ?? 8192;
			request.reasoning_effort ??= 'low';
			return request;
		},
	});
}

export const DEFAULT_MODELS = {
	anthropic: 'claude-sonnet-4-6',
	openai: 'gpt-5.2',
	google: 'gemini-2.5-flash',
	bedrock: 'anthropic.claude-sonnet-4-6'
};

/**
 * Create a provider instance from a config object.
 * @param {{ provider: string, model?: string, apiKey?: string, baseURL?: string, headers?: Record<string, string> | (() => Record<string, string>), region?: string, accessKeyId?: string, secretAccessKey?: string, sessionToken?: string }} config
 * @returns {object} AI SDK provider instance
 */
export function createProviderInstance(config) {
	switch (config.provider) {
		case 'anthropic':
			return createAnthropic({
				apiKey: config.apiKey,
				...(config.baseURL && { baseURL: config.baseURL }),
				...(config.headers && { headers: config.headers })
			});

		case 'openai': {
			if (config.baseURL) {
				const provider = createOpenAICompatible({
					name: 'openai-compatible',
					baseURL: config.baseURL,
					apiKey: config.apiKey,
					...(config.headers && { headers: config.headers }),
				});
				return provider;
			}
			const openai = createOpenAI({
				compatibility: 'strict',
				apiKey: config.apiKey,
				...(config.headers && { headers: config.headers }),
			});
			const chatProvider = (modelId, settings) => openai.chat(modelId, settings);
			chatProvider.chat = openai.chat.bind(openai);
			chatProvider.responses = openai.responses.bind(openai);
			chatProvider.languageModel = openai.languageModel.bind(openai);
			return chatProvider;
		}

		case 'google':
			return createGoogleGenerativeAI({
				apiKey: config.apiKey,
				...(config.baseURL && { baseURL: config.baseURL }),
				...(config.headers && { headers: config.headers })
			});

		case 'bedrock': {
			// Never bypass a custom endpoint or replace SigV4 credentials.
			if (config.model === US_ERGO && config.apiKey && !config.baseURL) {
				return createErgoProvider(config);
			}
			const bedrockConfig = {};
			if (config.apiKey) {
				bedrockConfig.apiKey = config.apiKey;
			} else if (config.accessKeyId && config.secretAccessKey) {
				bedrockConfig.accessKeyId = config.accessKeyId;
				bedrockConfig.secretAccessKey = config.secretAccessKey;
				if (config.sessionToken) {
					bedrockConfig.sessionToken = config.sessionToken;
				}
			}
			if (config.region) bedrockConfig.region = config.region;
			if (config.baseURL) bedrockConfig.baseURL = config.baseURL;
			if (config.headers) bedrockConfig.headers = config.headers;
			return createAmazonBedrock(bedrockConfig);
		}

		default:
			throw new Error(`Unknown provider "${config.provider}"`);
	}
}

/**
 * Resolve API key for a provider from environment variables.
 * @param {string} providerName - 'anthropic' | 'openai' | 'google' | 'bedrock'
 * @returns {string|undefined}
 */
export function resolveApiKey(providerName) {
	switch (providerName) {
		case 'anthropic':
			return process.env.ANTHROPIC_API_KEY || process.env.ANTHROPIC_AUTH_TOKEN;
		case 'openai':
			return process.env.OPENAI_API_KEY;
		case 'google':
			return process.env.GOOGLE_GENERATIVE_AI_API_KEY || process.env.GOOGLE_API_KEY || process.env.GEMINI_API_KEY;
		case 'bedrock':
			return process.env.AWS_BEDROCK_API_KEY || process.env.AWS_BEARER_TOKEN_BEDROCK;
		default:
			return undefined;
	}
}

/**
 * Resolve base URL for a provider from environment variables.
 * Mirrors the env-var resolution in ProbeAgent and FallbackManager so that
 * lightweight LLM calls (dedup, etc.) route through the same API gateway.
 * @param {string} providerName
 * @returns {string|undefined}
 */
export function resolveBaseUrl(providerName) {
	const llmBaseUrl = process.env.LLM_BASE_URL;
	switch (providerName) {
		case 'anthropic':
			return process.env.ANTHROPIC_API_URL || process.env.ANTHROPIC_BASE_URL || llmBaseUrl;
		case 'openai':
			return process.env.OPENAI_API_URL || process.env.OPENAI_BASE_URL || llmBaseUrl;
		case 'google':
			return process.env.GOOGLE_API_URL || llmBaseUrl;
		case 'bedrock':
			return process.env.AWS_BEDROCK_BASE_URL || llmBaseUrl;
		default:
			return llmBaseUrl;
	}
}

/**
 * Create a language model instance from provider name + model name.
 * Resolves API keys and base URLs from environment automatically.
 * Returns null on failure (graceful degradation for optional features).
 * @param {string} providerName - 'anthropic' | 'openai' | 'google' | 'bedrock'
 * @param {string} modelName - Model identifier (e.g., 'gemini-2.0-flash')
 * @param {{ headers?: Record<string, string> | (() => Record<string, string>) }} [extra] - Additional provider options
 * @returns {Promise<object|null>} AI SDK model instance, or null
 */
export async function createLanguageModel(providerName, modelName, extra) {
	if (!providerName) return null;
	const resolvedModel = modelName || DEFAULT_MODELS[providerName];
	if (!resolvedModel) return null;
	try {
		const apiKey = resolveApiKey(providerName);
		const baseURL = resolveBaseUrl(providerName);
		const headers = extra?.headers;
		const provider = createProviderInstance({ provider: providerName, model: resolvedModel, ...(apiKey ? { apiKey } : {}), ...(baseURL ? { baseURL } : {}), ...(headers ? { headers } : {}) });
		return provider(resolvedModel);
	} catch {
		return null;
	}
}
