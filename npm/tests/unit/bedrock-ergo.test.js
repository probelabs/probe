import { isRetryableError } from '../../src/agent/RetryManager.js';
import { afterEach, beforeEach, describe, expect, jest, test } from '@jest/globals';
import { ProbeAgent } from '../../src/agent/ProbeAgent.js';
import { JsonFixingAgent, MermaidFixingAgent } from '../../src/agent/schemaUtils.js';
import { resolveAgentTarget, createLanguageModel, createProviderInstance, US_ERGO } from '../../src/utils/provider.js';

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
      expect(agent.provider(agent.model).provider).toBe('bedrock-ergo.chat');
    }
    expect((await createLanguageModel('bedrock', US_ERGO)).provider).toBe('bedrock-ergo.chat');
  });

  test('uses the AWS chat endpoint and preserves tool messages and explicit limits', async () => {
    const spy = jest.spyOn(global, 'fetch').mockImplementation(async () => new Response(JSON.stringify({
      id: 'id', model: US_ERGO, created: 1,
      choices: [{ index: 0, message: { role: 'assistant', content: 'OK' }, finish_reason: 'stop' }],
      usage: { prompt_tokens: 1, completion_tokens: 1, total_tokens: 2 }
    }), { headers: { 'content-type': 'application/json' } }));
    const model = await createLanguageModel('bedrock', US_ERGO);
    const prompt = [
      { role: 'user', content: [{ type: 'text', text: 'Check' }] },
      { role: 'assistant', content: [{ type: 'tool-call', toolCallId: 'one', toolName: 'search', input: {} }] },
      { role: 'tool', content: [{ type: 'tool-result', toolCallId: 'one', toolName: 'search', output: { type: 'text', value: 'done' } }] }
    ];
    const schema = { type: 'object', required: ['issues'], properties: { issues: { type: 'array', items: { type: 'string' } } } };
    await model.doGenerate({ prompt, temperature: 0.3, topP: 0.8, maxOutputTokens: 9000,
      responseFormat: { type: 'json', schema } });
    const [url, init] = spy.mock.calls[0];
    expect(String(url)).toBe('https://bedrock-runtime.us-west-2.amazonaws.com/openai/v1/chat/completions');
    expect(new Headers(init.headers).get('authorization')).toBe('Bearer test-only');
    expect(init.redirect).toBe('error');
    const body = JSON.parse(init.body);
    expect(body).toMatchObject({ model: US_ERGO, max_completion_tokens: 9000, reasoning_effort: 'low' });
    expect(body.response_format).toMatchObject({ type: 'json_schema', json_schema: { strict: true, schema } });
    expect(body.messages.at(-1)).toMatchObject({ role: 'tool', tool_call_id: 'one' });
    for (const k of ['temperature', 'top_p', 'max_tokens']) expect(body).not.toHaveProperty(k);
  });

  test.each([
    ['bedrock', US_ERGO, 'max_completion_tokens'],
    ['openai', 'fixture', 'max_tokens']
  ])('forwards the configured response budget to %s streaming requests', async (provider, model, field) => {
    process.env.MAX_RESPONSE_TOKENS = '16384';
    process.env.PROBE_MAX_OUTPUT_TOKENS = '4096';
    process.env.OPENAI_API_KEY = 'mock';
    process.env.OPENAI_API_URL = 'https://example.invalid/v1';
    const spy = jest.spyOn(global, 'fetch').mockImplementation(async () => {
      const chunk = { id: 't', model, created: 1, choices: [{ index: 0, delta: { content: 'OK' }, finish_reason: 'stop' }] };
      return new Response('data: ' + JSON.stringify(chunk) + '\n\ndata: [DONE]\n\n', {
        headers: { 'content-type': 'text/event-stream' }
      });
    });
    const agent = new ProbeAgent({ provider, model, disableTools: true });
    const result = await agent.streamTextWithRetryAndFallback({
      model: agent.provider(agent.model), messages: [{ role: 'user', content: 'test' }]
    }, async stream => await stream.text);
    expect(result).toBe('OK');
    expect(JSON.parse(spy.mock.calls[0][1].body)[field]).toBe(16384);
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
      expect(factory(config.model || US_ERGO).provider).not.toBe('bedrock-ergo.chat');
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
