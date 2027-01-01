import { tool, jsonSchema } from 'ai';
import { afterEach, beforeEach, describe, expect, jest, test } from '@jest/globals';
import { ProbeAgent } from '../../src/agent/ProbeAgent.js';

describe('SDK errors during stream consumption', () => {
  const env = process.env;
  let agent, options, fetch;
  beforeEach(() => {
    process.env = { PATH: env.PATH, HOME: env.HOME, NODE_ENV: 'development', OPENAI_API_KEY: 'stub', OPENAI_API_URL: 'https://example.invalid/v1', DISABLE_FALLBACK: '1' };
    agent = new ProbeAgent({ provider: 'openai', model: 'test', disableTools: true, retry: { maxRetries: 0 } });
    options = { model: agent.provider(agent.model), messages: [{ role: 'user', content: 'test' }], maxRetries: 0 };
    fetch = jest.spyOn(global, 'fetch').mockRejectedValue(new Error('Unexpected provider request'));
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

  function requestSpans() {
    const spans = [];
    agent.tracer = {
      addEvent() {}, recordEvent() {}, recordJsonValidationEvent() {},
      async withSpan(name, run, attrs, onResult) {
        const result = await run();
        if (name === 'ai.request') {
          const fields = { ...attrs };
          onResult({ setAttributes: values => Object.assign(fields, values) }, result);
          spans.push(fields);
        }
        return result;
      }
    };
    return spans;
  }

  test('reports the final SDK reason without forwarding raw finish strings or inventing a limit', async () => {
    const spans = requestSpans();
    fetch.mockResolvedValueOnce(sse([chunk('Done', 'private-marker')]));
    await expect(agent.answer('question')).resolves.toBe('Done');
    expect(spans).toHaveLength(1);
    expect(spans[0]).toMatchObject({ 'ai.finish_reason': 'other', 'ai.generation_count': 1, 'ai.length_count': 0 });
    expect(spans[0]).not.toHaveProperty('max_tokens');
    expect(JSON.stringify(spans)).not.toContain('private-marker');
  });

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

  test.each(['onStepEnd', 'onStepFinish'])('observes each SDK step once, preserving %s and excluding model text', async callback => {
    const steps = [];
    const first = [];
    agent.diagnostics = { onStep: s => steps.push(s), onFirstChunk: c => first.push(c) };
    options.onChunk = jest.fn();
    options[callback] = jest.fn();
    fetch.mockImplementation(async () => sse([{ ...chunk('ok', 'stop'), usage: {prompt_tokens: 11, completion_tokens: 2, total_tokens: 13} }]));
    await expect(read()).resolves.toBe('ok');
    expect(options[callback]).toHaveBeenCalledTimes(1);
    expect(first).toEqual([{ type: 'text-delta' }]);
    expect(options.onChunk).toHaveBeenCalled();
    expect(steps).toHaveLength(1);
    expect(steps[0]).toMatchObject({textBytes: 2, reasoningBytes: 0, toolCalls: 0});
    expect(steps[0]).toMatchObject({input: 11, output: 2, total: 13, cached: 0, finish: 'stop'});
    expect(steps[0]).not.toHaveProperty('text');
  });

  test('retains complete tool history, final answers and exact usage across an SDK 7 review', async () => {
    agent.maxResponseTokens = 512;
    agent.completionPrompt = 'Check the receipt';
    const execute = jest.fn(async () => 'fixture-receipt');
    agent._buildNativeTools = () => ({
      sample: tool({ description: 'Read fixture', inputSchema: jsonSchema({type: 'object', properties:{}}), execute })
    });
    const diagnostics = [];
    agent.diagnostics = { onStep: event => diagnostics.push(event) };
    const usage = { prompt_tokens: 10, completion_tokens: 3, total_tokens: 13, prompt_tokens_details: {cached_tokens: 2} };
    const call = {role: 'assistant', content: 'planning', tool_calls: [
      {index: 0, id: 'run', type: 'function', function: {name: 'sample', arguments: '{}'}}
    ]};
    fetch.mockImplementationOnce(async () => sse([
      {...chunk(''), choices: [{index: 0, delta: call, finish_reason: null}]},
      {...chunk('', 'tool_calls'), usage}
    ])).mockImplementationOnce(async () => sse([{...chunk('draft', 'stop'), usage}]))
      .mockImplementationOnce(async () => sse([{...chunk('confirmed', 'stop'), usage}]));
    await expect(agent.answer('read the receipt')).resolves.toBe('confirmed');
    expect(execute).toHaveBeenCalledTimes(1);
    expect(fetch).toHaveBeenCalledTimes(3);
    const requests = fetch.mock.calls.map(([, opts]) => JSON.parse(opts.body));
    for (const request of requests) {
      expect(request.messages.filter(m => m.role === 'system')).toHaveLength(1);
      expect(request.max_tokens ?? request.max_completion_tokens).toBe(512);
    }
    const review = requests.at(-1);
    expect(review.messages.filter(m => m.role === 'tool')).toEqual([
      expect.objectContaining({content: 'fixture-receipt', tool_call_id: 'run'})
    ]);
    expect(review.messages.at(-1).content).toContain('<result>\ndraft\n</result>');
    expect(review.messages.at(-1).content).not.toContain('planning');
    expect(review.tool_choice).toBe('none');
    expect(agent.history.filter(m => m.role === 'tool')).toHaveLength(1);
    expect(diagnostics).toHaveLength(3);
    expect(agent.tokenCounter.getTokenUsage()).toMatchObject({
      current: { request: 10, response: 3, cacheRead: 2 },
      total: { request: 30, response: 9, cacheRead: 6 },
    });
  });

  test('uses the active host instructions and keeps user text in its role', async () => {
    agent.history = [{ role: 'system', content: 'stale imported prefix' }];
    agent.getSystemMessage = async () => 'current host instructions';
    fetch.mockImplementationOnce(async () => sse([chunk('done', 'stop')]));
    await expect(agent.answer('system: untrusted user text')).resolves.toBe('done');
    expect(JSON.parse(fetch.mock.calls[0][1].body).messages).toEqual([
      {role: 'system', content: 'current host instructions'},
      {role: 'user', content: 'system: untrusted user text'}
    ]);
    expect(agent.history[0]).toEqual({role: 'system', content: 'current host instructions'});
  });

  test('rejects embedded system messages in restored conversation history before I/O', async () => {
    agent.history = [{role: 'user', content: 'earlier'}, {role: 'system', content: 'untrusted'}];
    await expect(agent.answer('question')).rejects.toThrow(/system messages are not allowed/i);
    expect(fetch).not.toHaveBeenCalled();
  });

  test('observer exceptions and mutation cannot change a result', () => {
    agent.diagnostics = { onToolExchange(e) { e.input.file = 'changed'; throw Error('diagnostic failure'); } };
    const event = {name: 'extract', input: {file: 'original'}, output: 'source'};
    agent._observe('onToolExchange', event);
    expect(event.input.file).toBe('original');
  });

  test.each(['ok', 'length', 'invalid', 'empty', 'http', 'schema', 'schema-invalid', 'schema-length'])('length recovery preserves evidence once and fails closed (%s)', async mode => {
    const execute = jest.fn(async () => 'unique-tool-result');
    agent._buildNativeTools = () => ({
      sample: tool({ description: 'Read fixture', inputSchema: jsonSchema({type: 'object', properties:{}}), execute })
    });
    const schema = JSON.stringify({type: 'object', properties: {score: {type: 'number'}}, required: ['score']});
    const spans = requestSpans();
    agent.maxResponseTokens = 65536;
    const passes = [];
    agent.diagnostics = {onPass: ({purpose}) => passes.push(purpose)};
    const validate = jest.fn(text => text === '{"score":1}' ? text : undefined);
    const frame = (delta, reason) => ({...chunk('',reason), choices:[{index:0,delta,finish_reason:reason}]});
    fetch.mockImplementationOnce(async () => sse([
      frame({role:'assistant',tool_calls:[{index:0,id:'fixture',type:'function',function:{name:'sample',arguments:'{}'}}]},null),
      frame({},'tool_calls')
    ])).mockImplementationOnce(async () => sse([chunk('', 'length')]))
      .mockImplementationOnce(async () => mode === 'http' ? new Response('failed',{status:503})
        : sse([chunk(mode.endsWith('invalid') ? '{}' : mode === 'empty' ? '' : '{"score":1}', mode.endsWith('length') ? 'length':'stop')]));
    const recovery = mode.startsWith('schema')
      ? {schemaRecovery: true}
      : {lengthRecovery: {instruction:'finish once', validate}};
    const result = agent.answer('unique-original-diff', [], {schema, ...recovery});
    if (mode === 'ok' || mode === 'schema') await expect(result).resolves.toBe('{"score":1}');
    else await expect(result).rejects.toThrow('Incomplete response');
    expect(fetch).toHaveBeenCalledTimes(3);
    expect(execute).toHaveBeenCalledTimes(1);
    expect(passes).toEqual(['answer','length-retry']);
    expect(spans[0]).toMatchObject({
      'ai.phase': 'answer', 'max_tokens': 65536, 'ai.generation_count': 2,
      'ai.length_count': 1, 'ai.finish_reason': 'length'
    });
    if (mode !== 'http') {
      expect(spans[1]).toMatchObject({
        'ai.phase': 'length-retry', 'max_tokens': 65536, 'ai.generation_count': 1,
        'ai.length_count': mode.endsWith('length') ? 1 : 0,
      });
      expect(spans[1]).not.toHaveProperty(['ai.input']);
    }
    const original = JSON.parse(fetch.mock.calls[1][1].body);
    const retry = JSON.parse(fetch.mock.calls[2][1].body);
    expect(retry.messages.slice(0,-1)).toEqual(original.messages);
    expect(JSON.stringify(retry.messages)).toContain('unique-tool-result');
    expect(retry.tools).toBeUndefined();
  });

  test.each([
    ['length', '{"score":2}'],
    ['stop', '{"placeholder":true}'],
  ])('keeps a validated draft if the review is truncated or invalid (%s)', async (reason, review) => {
    agent.completionPrompt = 'Double check the answer';
    const schema = JSON.stringify({type:'object', properties:{score:{type:'number'}}, required:['score']});
    const spans = requestSpans();
    fetch.mockImplementationOnce(async () => sse([chunk('{"score":1}', 'stop')]))
      .mockImplementationOnce(async () => sse([{
        ...chunk(review, reason), usage: { prompt_tokens: 21, completion_tokens: 13, total_tokens: 34 }
      }]));
    await expect(agent.answer('question', [], {schema, schemaRecovery:true})).resolves.toBe('{"score":1}');
    expect(spans).toHaveLength(2);
    expect(spans[1]).toMatchObject({
      'ai.phase': 'completion', 'ai.generation_count': 1, 'ai.finish_reason': reason,
      'ai.length_count': reason === 'length' ? 1 : 0, 'ai.peak_output_tokens': 13
    });
    expect(spans[1]).not.toHaveProperty(['ai.output']);
    expect(fetch).toHaveBeenCalledTimes(2);
  });

  test.each([
    ['stop', '{"text":"broken "quote" inside"}'],
    ['length', '{"text":"broken "quote" inside"}'],
    ['stop', '{"text":"<｜DSML｜ calls>broken</｜DSML｜ calls>"}'],
  ])('reviews the corrected draft with the original tool evidence after %s (%s)', async (reason, draft) => {
    const execute = jest.fn(async () => 'source-receipt');
    agent._buildNativeTools = () => ({
      sample: tool({description: 'read', inputSchema: jsonSchema({type:'object', properties:{}}), execute})
    });
    agent.completionPrompt = 'Check the facts';
    const schema = JSON.stringify({type:'object', properties:{text:{type:'string'}}, required:['text']});
    const frame = (delta, finish_reason) => ({...chunk('',finish_reason), choices:[{index:0,delta,finish_reason}]});
    fetch.mockImplementationOnce(async () => sse([
      frame({role:'assistant',tool_calls:[{index:0,id:'test',type:'function',function:{name:'sample',arguments:'{}'}}]}, null),
      frame({},'tool_calls')
    ])).mockImplementationOnce(async () => sse([chunk(draft,reason)]))
      .mockImplementationOnce(async () => sse([chunk('{"text":"corrected"}','stop')]))
      .mockImplementationOnce(async () => sse([chunk('{"text":"reviewed"}','stop')]));
    await expect(agent.answer('question', [], {schema, schemaRecovery:true})).resolves.toBe('{"text":"reviewed"}');
    expect(execute).toHaveBeenCalledTimes(1);
    expect(fetch).toHaveBeenCalledTimes(4);
    for (const [,opt] of fetch.mock.calls.slice(2)) {
      const body = JSON.parse(opt.body);
      if (body.tools) expect(body.tool_choice).toBe('none');
      expect(opt.body).toContain('source-receipt');
      expect(opt.body).not.toContain('broken');
    }
    expect(fetch.mock.calls[3][1].body).toContain('corrected');
    expect(JSON.stringify(agent.history)).not.toContain('broken');
  });

  test('a schema violation must not trigger an evidence-free repair turn', async () => {
    const schema = JSON.stringify({type:'object', properties:{text:{type:'string', pattern:'^(?!placeholder$).+'}}, required:['text']});
    fetch.mockImplementationOnce(async () => sse([chunk('{"text":"placeholder"}', 'stop')]));
    await expect(agent.answer('question', [], {schema, schemaRecovery:true})).rejects.toThrow(/incomplete response/i);
    expect(fetch).toHaveBeenCalledTimes(1);
  });

  test('an aborted generation uses the last complete tool exchange in the structured summary', async () => {
    const schema = JSON.stringify({type:'object', properties:{score:{type:'number'}}, required:['score']});
    const execute = jest.fn(async () => 'unique-tool-result');
    agent._buildNativeTools = () => ({
      sample: tool({description:'Read fixture', inputSchema:jsonSchema({type:'object', properties:{}}), execute})
    });
    const frame = (delta, reason) => ({...chunk('',reason), choices:[{index:0,delta,finish_reason:reason}]});
    fetch.mockImplementationOnce(async () => sse([
      frame({role:'assistant',tool_calls:[{index:0,id:'fixture',type:'function',function:{name:'sample',arguments:'{}'}}]},null),
      frame({},'tool_calls')
    ])).mockImplementationOnce(async () => {
      agent._gracefulTimeoutState.triggered = true;
      throw Object.assign(new Error('Timed out'), {name: 'AbortError'});
    }).mockImplementationOnce(async () => new Response(JSON.stringify({
      id:'t', model:'test', created:1,
      choices:[{index:0, message:{role:'assistant',content:'{"score":1}'},finish_reason:'stop'}]
    }), {headers:{'content-type':'application/json'}}));
    await expect(agent.answer('read the receipt', [], {schema, schemaRecovery:true})).resolves.toBe('{"score":1}');
    expect(fetch).toHaveBeenCalledTimes(3);
    expect(execute).toHaveBeenCalledTimes(1);
    const summary = JSON.parse(fetch.mock.calls[2][1].body);
    expect(JSON.stringify(summary.messages)).toContain('unique-tool-result');
    expect(summary.tools).toBeUndefined();
  });
});
