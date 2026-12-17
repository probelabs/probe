import { afterEach, beforeEach, describe, expect, jest, test } from '@jest/globals';
import { ProbeAgent } from '../../src/agent/ProbeAgent.js';

describe('SDK errors during stream consumption', () => {
  const env = process.env;
  let agent, options, fetch;
  beforeEach(() => {
    process.env = { PATH: env.PATH, HOME: env.HOME, NODE_ENV: 'development', OPENAI_API_KEY: 'stub', OPENAI_API_URL: 'https://example.invalid/v1', DISABLE_FALLBACK: '1' };
    agent = new ProbeAgent({ provider: 'openai', model: 'test', disableTools: true, retry: { maxRetries: 0 } });
    options = { model: agent.provider(agent.model), messages: [{ role: 'user', content: 'test' }], maxRetries: 0 };
    fetch = jest.spyOn(global, 'fetch');
  });
  afterEach(() => {
    jest.restoreAllMocks();
    process.env = env;
  });

  const read = () => agent.streamTextWithRetryAndFallback(options, async result => await result.text);
  const sse = frames => new Response(frames.map(f => 'data: ' + JSON.stringify(f) + '\n\n').join('') + 'data: [DONE]\n\n',
    { headers: { 'content-type': 'text/event-stream' } });
  const chunk = (text, finish_reason = null) => ({ id: 't', model: 'test', created: 1,
    choices: [{ index: 0, delta: { content: text }, finish_reason }] });

  test.each([412, 429])('retains HTTP %i even if the SDK throws a no-output error', async status => {
    fetch.mockImplementation(async () => new Response(JSON.stringify({
      error: { message: 'Unavailable', type: 'error', code: 'test' }
    }), { status, headers: { 'content-type': 'application/json' } }));
    await expect(read()).rejects.toMatchObject({ statusCode: status });
  });

  test('rejects a partial answer followed by an in-band error and forwards onError', async () => {
    options.onError = jest.fn();
    fetch.mockImplementation(async () => sse([chunk('partial'), { error: { message: 'context deadline exceeded', type: 'api_error' } }]));
    await expect(read()).rejects.toThrow('context deadline exceeded');
    expect(options.onError).toHaveBeenCalledTimes(1);
  });

  test('a recovered attempt does not inherit the previous error', async () => {
    const retries = [];
    agent.diagnostics = { onRetry: event => retries.push(event) };
    agent.retryConfig = { maxRetries: 1, initialDelay: 1 };
    fetch.mockImplementationOnce(async () => sse([{ error: { message: 'rate limit exceeded', type: 'api_error' } }]))
      .mockImplementationOnce(async () => sse([chunk('ok', 'stop')]));
    await expect(read()).resolves.toBe('ok');
    expect(fetch).toHaveBeenCalledTimes(2);
    expect(retries).toEqual([{ attempt: 2 }]);
  });

  test('observes each SDK step once, preserving the caller callback and excluding model text', async () => {
    const steps = [];
    const first = [];
    agent.diagnostics = { onStep: s => steps.push(s), onFirstChunk: c => first.push(c) };
    options.onChunk = jest.fn();
    options.onStepFinish = jest.fn();
    fetch.mockImplementation(async () => sse([{ ...chunk('ok', 'stop'), usage: {prompt_tokens: 11, completion_tokens: 2, total_tokens: 13} }]));
    await expect(read()).resolves.toBe('ok');
    expect(options.onStepFinish).toHaveBeenCalledTimes(1);
    expect(first).toEqual([{ type: 'text-delta' }]);
    expect(options.onChunk).toHaveBeenCalled();
    expect(steps).toHaveLength(1);
    expect(steps[0]).toMatchObject({textBytes: 2, reasoningBytes: 0, toolCalls: 0});
    expect(steps[0]).toMatchObject({input: 11, output: 2, total: 13, cached: 0, finish: 'stop'});
    expect(steps[0]).not.toHaveProperty('text');
  });

  test('observer exceptions and mutation cannot change a result', () => {
    agent.diagnostics = { onToolExchange(e) { e.input.file = 'changed'; throw Error('diagnostic failure'); } };
    const event = {name: 'extract', input: {file: 'original'}, output: 'source'};
    agent._observe('onToolExchange', event);
    expect(event.input.file).toBe('original');
  });
});
