import { isRetryableError } from '../../src/agent/RetryManager.js';
import { afterEach, beforeEach, describe, expect, jest, test } from '@jest/globals';
import { ProbeAgent } from '../../src/agent/ProbeAgent.js';
import { JsonFixingAgent, MermaidFixingAgent } from '../../src/agent/schemaUtils.js';
import { resolveAgentTarget, createLanguageModel, createProviderInstance } from '../../src/utils/provider.js';

import { EventStreamCodec } from '@smithy/eventstream-codec';

const US_ERGO = 'us.amazon.ergo-1.0';

// Synthetic ConverseStream frames exercise the real SDK decoder and its
// handling of redacted reasoning without relying on live model calls.
function converseStream() {
  const codec = new EventStreamCodec(bytes => Buffer.from(bytes).toString(), text => Buffer.from(text));
  const events = [
    ['messageStart', { role: 'assistant' }],
    ['contentBlockDelta', { contentBlockIndex: 0, delta: { reasoningContent: { redactedContent: 'YWJjZA==' } } }],
    ['contentBlockStop', { contentBlockIndex: 0 }],
    ['contentBlockDelta', { contentBlockIndex: 1, delta: { text: 'OK' } }],
    ['contentBlockStop', { contentBlockIndex: 1 }],
    ['messageStop', { stopReason: 'end_turn' }],
    ['metadata', { usage: { inputTokens: 1, outputTokens: 3, totalTokens: 4 }, metrics: { latencyMs: 2 } }]
  ];
  const frames = events.map(([event, payload]) => codec.encode({
    headers: {
      ':message-type': { type: 'string', value: 'event' },
      ':event-type': { type: 'string', value: event }
    },
    body: Buffer.from(JSON.stringify(payload))
  }));
  return new Response(Buffer.concat(frames), { headers: { 'content-type': 'application/vnd.amazon.eventstream' } });
}

describe('US Ergo bearer routing', () => {
  let original;
  beforeEach(() => {
    original = process.env;
    process.env = {
      PATH: original.PATH, HOME: original.HOME, NODE_ENV: 'development',
      AWS_REGION: 'us-west-2', AWS_BEDROCK_API_KEY: 'test-only',
      MODEL_NAME: US_ERGO, DISABLE_FALLBACK: '1'
    };
  });
  afterEach(() => {
    process.env = original;
    jest.restoreAllMocks();
  });

  test('parent, clone and output repair agents share the same model and transport', async () => {
    const parent = new ProbeAgent({ disableTools: true });
    const options = { provider: parent.clientApiProvider, model: parent.clientApiModel };
    expect(options).toEqual({ provider: 'bedrock', model: US_ERGO });
    process.env.MODEL_NAME = 'other-model';
    const agents = [parent, parent.clone()];
    for (const Fixer of [JsonFixingAgent, MermaidFixingAgent]) {
      const fixer = new Fixer(options);
      await fixer.initializeAgent();
      for (const tool of ['analyze_all', 'delegate', 'search']) {
        expect(fixer.agent.allowedTools.isEnabled(tool)).toBe(false);
      }
      agents.push(fixer.agent);
    }
    for (const agent of agents) {
      expect(agent.model).toBe(US_ERGO);
      expect(agent.provider(agent.model).provider).toBe('amazon-bedrock');
    }
    expect((await createLanguageModel('bedrock', US_ERGO)).provider).toBe('amazon-bedrock');
  });

  test('uses native Converse with tool history, redacted reasoning and an explicit limit', async () => {
    const spy = jest.spyOn(global, 'fetch').mockImplementation(async () => new Response(JSON.stringify({
      output: { message: { role: 'assistant', content: [
        { reasoningContent: { redactedContent: 'YWJjZA==' } }, { text: 'OK' }
      ] } },
      stopReason: 'end_turn', usage: { inputTokens: 1, outputTokens: 3, totalTokens: 4 }
    }), { headers: { 'content-type': 'application/json' } }));
    const model = await createLanguageModel('bedrock', US_ERGO);
    const prompt = [
      { role: 'user', content: [{ type: 'text', text: 'Check' }] },
      { role: 'assistant', content: [{ type: 'tool-call', toolCallId: 'one', toolName: 'search', input: {} }] },
      { role: 'tool', content: [{ type: 'tool-result', toolCallId: 'one', toolName: 'search', output: { type: 'text', value: 'done' } }] }
    ];
    const agent = new ProbeAgent({ disableTools: true, thinkingEffort: 'medium' });
    const tools = [{ type: 'function', name: 'search', description: 'Search', inputSchema: { type: 'object', properties: {} } }];
    const result = await model.doGenerate({ prompt, tools, temperature: 0.3, topP: 0.8, stopSequences: ['END'],
      maxOutputTokens: 9000, providerOptions: agent.clone()._buildThinkingProviderOptions(9000) });
    expect(result.content.at(-1)).toMatchObject({ type: 'text', text: 'OK' });
    const [url, init] = spy.mock.calls[0];
    expect(String(url)).toBe('https://bedrock-runtime.us-west-2.amazonaws.com/model/us.amazon.ergo-1.0/converse');
    expect(new Headers(init.headers).get('authorization')).toBe('Bearer test-only');
    expect(init.redirect).toBe('error');
    const body = JSON.parse(init.body);
    expect(body.inferenceConfig).toEqual({ maxTokens: 9000 });
    expect(body.additionalModelRequestFields.reasoning).toEqual({ effort: 'medium' });
    expect(body.messages.at(-1).content).toContainEqual(expect.objectContaining({
      toolResult: expect.objectContaining({ toolUseId: 'one' })
    }));
  });

  test.each([
    ['bedrock', US_ERGO],
    ['openai', 'fixture']
  ])('forwards the configured response budget to %s streaming requests', async (provider, model) => {
    process.env.MAX_RESPONSE_TOKENS = '16384';
    process.env.PROBE_MAX_OUTPUT_TOKENS = '4096';
    process.env.OPENAI_API_KEY = 'mock';
    process.env.OPENAI_API_URL = 'https://example.invalid/v1';
    const spy = jest.spyOn(global, 'fetch').mockImplementation(async () => {
      if (provider === 'bedrock') return converseStream();
      const chunk = { id: 't', model, created: 1, choices: [{ index: 0, delta: { content: 'OK' }, finish_reason: 'stop' }] };
      return new Response('data: ' + JSON.stringify(chunk) + '\n\ndata: [DONE]\n\n', {
        headers: { 'content-type': 'text/event-stream' }
      });
    });
    const agent = new ProbeAgent({ provider, model, disableTools: true });
    const result = await agent.streamTextWithRetryAndFallback({
      model: agent.provider(agent.model), providerOptions: agent._buildThinkingProviderOptions(16384), messages: [{ role: 'user', content: 'test' }]
    }, async stream => await stream.text);
    expect(result).toBe('OK');
    const body = JSON.parse(spy.mock.calls[0][1].body);
    if (provider === 'bedrock') {
      expect(body.inferenceConfig.maxTokens).toBe(16384);
      expect(body.additionalModelRequestFields.reasoning.effort).toBe('low');
    } else expect(body.max_tokens).toBe(16384);
    expect(agent.maxOutputTokens).toBe(4096);
  });

  test('fails closed when the key is missing or region is invalid', () => {
    delete process.env.AWS_BEDROCK_API_KEY;
    process.env.OPENAI_API_KEY = 'unrelated-stub';
    expect(() => new ProbeAgent({ provider: 'bedrock', model: US_ERGO })).toThrow('Missing credentials for forced provider');
    expect(() => createProviderInstance({ provider: 'bedrock', apiKey: 'stub', region: 'us-x.invalid', model: US_ERGO })).toThrow('US AWS_REGION');
  });

  test('retains native routing for SigV4, custom endpoints and unrelated models', () => {
    for (const config of [
      { accessKeyId: 'id', secretAccessKey: 'stub' },
      { apiKey: 'stub', baseURL: 'https://example.invalid/custom' },
      { apiKey: 'stub', model: 'another-model' }
    ]) {
      const factory = createProviderInstance({ provider: 'bedrock', model: US_ERGO, region: 'us-west-2', ...config });
      expect(factory(config.model || US_ERGO).provider).toBe('amazon-bedrock');
    }
  });
});

describe('explicit routing and provider errors', () => {
  test('passes environment selections to child tools and respects explicit options', () => {
    const env = { FORCE_PROVIDER: 'GOOGLE', MODEL_NAME: 'configured-model' };
    expect(resolveAgentTarget({}, env)).toEqual({ provider: 'google', model: env.MODEL_NAME });
    const target = { provider: 'openai', model: 'custom-model' };
    expect(resolveAgentTarget(target, env)).toEqual(target);
    expect(resolveAgentTarget({}, {})).toEqual({ provider: null, model: null });
  });
  test('numeric codes do not mask aborts or throttling errors', () => {
    expect(isRetryableError(new DOMException('aborted', 'AbortError'))).toBe(false);
    expect(isRetryableError({ code: 429 })).toBe(true);
  });
});
