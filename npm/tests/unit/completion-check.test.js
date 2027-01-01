import { afterEach, beforeEach, expect, jest, test } from '@jest/globals';
import { ProbeAgent, validateCompletionCheck } from '../../src/index.js';

const decision = { provider: 'google', model: 'gemini-decision-2', api_key_env: 'TEST_DECISION_KEY' };
const questions = { relevant: 'Does the answer address the request?', brief: 'Is it concise?' };
const config = { mode: 'conditional', decision, questions, request: 'Check fixture.js' };
const draft = 'Draft text';
const reviewed = 'Verified text';
const expanded = 'Expanded context which must not go to the decision provider';
const pass = { type: 'choice', choice: 'pass', probabilities: { pass: 0.95, fail: 0.01, uncertain: 0.04 } };
const fail = { type: 'choice', choice: 'fail', probabilities: { pass: 0.01, fail: 0.95, uncertain: 0.04 } };
const verdict = (brief = pass) => Response.json({
  answers: { relevant: pass, brief }, usage: { total_input_tokens: 55, total_output_tokens: 2 },
});

beforeEach(() => {
  jest.replaceProperty(process, 'env', {
    ...process.env, NODE_ENV: 'development', USE_MOCK_AI: 'false',
    MAX_RESPONSE_TOKENS: '', OPENAI_API_KEY: 'fixture', OPENAI_API_URL: 'http://127.0.0.1:1/v1', TEST_DECISION_KEY: 'test-only',
  });
  jest.spyOn(globalThis, 'fetch').mockRejectedValue(new Error('Unexpected network call'));
});
afterEach(() => jest.restoreAllMocks());

function agentFor(completionCheck, overrides = {}) {
  const agent = new ProbeAgent({
    provider: 'openai', model: 'fixture', allowedTools: ['symbols'], maxIterations: 6,
    completionPrompt: 'Review evidence.', completionCheck, onCompletionCheck: jest.fn(), ...overrides,
  });
  jest.spyOn(agent, 'getSystemMessage').mockResolvedValue('Private system instructions');
  agent.toolImplementations.symbols.execute = jest.fn(async () => 'Private tool output');
  return agent;
}

// Real AI SDK 7 adapters with only the HTTP boundary replaced.
function mockNetwork(decide, responses = [draft, reviewed]) {
  const chats = [], checks = [];
  fetch.mockImplementation(async (target, init) => {
    const body = JSON.parse(init.body);
    if (String(target).endsWith('/decisions')) {
      checks.push(body);
      return decide(init);
    }
    const content = responses[chats.length];
    chats.push(body);
    if (content === undefined) throw new Error('Unexpected chat call');
    if (content instanceof Response) return content;
    const delta = content === null
      ? { role: 'assistant', tool_calls: [{ index: 0, id: 'fixture', type: 'function',
          function: { name: 'symbols', arguments: '{"file":"fixture.js"}' } }] }
      : { role: 'assistant', content };
    const stream = [delta, {}].map((part, i) => 'data: ' + JSON.stringify({
      id: 'test', object: 'chat.completion.chunk', created: 1, model: 'fixture',
      choices: [{ index: 0, delta: part, finish_reason: i ? (content === null ? 'tool_calls' : 'stop') : null }],
      ...(i && { usage: { prompt_tokens: 19, completion_tokens: 4, total_tokens: 23 } }),
    }) + '\n\n').join('') + 'data: [DONE]\n\n';
    return new Response(stream, { headers: { 'content-type': 'text/event-stream' } });
  });
  return { chats, checks };
}

test('batch once after the last tool and skip only on a clear pass', async () => {
  const { chats, checks } = mockNetwork(() => verdict(), [null, draft]);
  const agent = agentFor({ ...config, evidence: 'One file checked' });
  expect(await agent.answer(expanded)).toBe(draft);
  expect(agent.toolImplementations.symbols.execute).toHaveBeenCalledTimes(1);
  expect(chats).toHaveLength(2);
  expect(checks).toHaveLength(1);
  expect(JSON.parse(checks[0].input[0].text)).toEqual({
    request: config.request, draft, evidence: 'One file checked',
  });
  expect(Object.keys(checks[0].questions)).toEqual(Object.keys(questions));
  for (const forbidden of [expanded, 'Private', 'Review evidence.', 'test-only']) {
    expect(JSON.stringify(checks)).not.toContain(forbidden);
  }
  expect(agent.onCompletionCheck).toHaveBeenCalledTimes(1);
  expect(agent.onCompletionCheck).toHaveBeenCalledWith(expect.objectContaining({
    mode: 'conditional', outcome: 'pass', review: 'skipped', inputTokens: 55, outputTokens: 2,
    reviewDurationMs: 0, durationMs: expect.any(Number),
  }));
});

test.each([
  ['fail', () => verdict(fail)],
  ['uncertain', () => verdict({ ...pass, confidence: 0.5 })],
  ['uncertain', () => verdict({ ...pass, probabilities: { pass: 0.89, fail: 0, uncertain: 0.11 } })],
  ['uncertain', () => verdict({ ...pass, choice: 'uncertain', probabilities: { pass: 0, fail: 0, uncertain: 1 } })],
  ['error', () => Response.json({ answers: {}, usage: {} })],
  ['error', () => new Response('Private upstream error', { status: 429 })],
])('conditional %s keeps one text-only review and no tool replay', async (outcome, response) => {
  const { chats, checks } = mockNetwork(response, [null, draft, reviewed]);
  const agent = agentFor(config);
  expect(await agent.answer(expanded)).toBe(reviewed);
  expect(agent.toolImplementations.symbols.execute).toHaveBeenCalledTimes(1);
  expect(checks).toHaveLength(1);
  expect(chats).toHaveLength(3);
  expect(chats[2].tool_choice).toBe('none');
  expect(JSON.stringify(chats[2].messages)).toContain('Private tool output');
  const prompt = chats[2].messages.at(-1).content;
  expect(prompt).not.toContain(questions.relevant);
  if (outcome !== 'error') expect(prompt).toContain(questions.brief);
  const [event] = agent.onCompletionCheck.mock.calls[0];
  expect(event).toMatchObject({ outcome, review: 'changed', reviewInputTokens: 19, reviewOutputTokens: 4 });
  for (const value of [draft, reviewed, expanded, 'Private', questions.brief, config.request]) {
    expect(JSON.stringify(event)).not.toContain(value);
  }
});

test.each([
  ['always', { mode: 'always' }],
  ['uncertain', { ...config, request: undefined }],
  ['error', { ...config, questions: {} }],
  ['error', { ...config, questions: { 'bad id': 'Invalid' } }],
  ['sensitive', { ...config, request: 'Authorization: Bearer secret-token' }],
  ['sensitive', { ...config, evidence: 'Contains test-only' }],
  ['oversize', { ...config, request: '🌍'.repeat(8192) }],
  ['oversize', { ...config, evidence: 'x'.repeat(8193) }],
])('preserves review without decision dispatch for %s', async (outcome, completionCheck) => {
  const { chats, checks } = mockNetwork(() => verdict(), [draft, draft]);
  const agent = agentFor(completionCheck);
  expect(await agent.answer(expanded)).toBe(draft);
  expect(checks).toHaveLength(0);
  expect(chats).toHaveLength(2);
  expect(agent.onCompletionCheck).toHaveBeenCalledWith(expect.objectContaining({ outcome, review: 'unchanged' }));
});

test('shadow never delays or changes review and can report after the answer', async () => {
  const pending = Promise.withResolvers();
  const observed = Promise.withResolvers();
  const { chats, checks } = mockNetwork(() => pending.promise);
  const agent = agentFor({ ...config, mode: 'shadow' }, { onCompletionCheck: observed.resolve });
  expect(await agent.answer(expanded)).toBe(reviewed);
  expect(chats).toHaveLength(2);
  expect(chats[1].messages.at(-1).content).not.toContain(questions.brief);
  pending.resolve(verdict(fail));
  expect(await observed.promise).toMatchObject({
    mode: 'shadow', outcome: 'fail', review: 'changed', reviewDurationMs: expect.any(Number),
    criteria: [{ id: 'relevant', outcome: 'pass' }, { id: 'brief', outcome: 'fail' }],
  });
  expect(checks).toHaveLength(1);
});

test('failed decision deadline keeps review and does not retry', async () => {
  const { checks } = mockNetwork(({ signal }) => new Promise((_, reject) =>
    signal.addEventListener('abort', () => reject(signal.reason), { once: true })));
  const agent = agentFor({ ...config, decision: { ...decision, timeout_ms: 50 } });
  expect(await agent.answer(expanded)).toBe(reviewed);
  expect(checks).toHaveLength(1);
  expect(agent.onCompletionCheck).toHaveBeenCalledWith(expect.objectContaining({
    outcome: 'error', errorCode: 'timeout', review: 'changed',
  }));
});

test.each([null, '<tool_call>do not execute</tool_call>'])('rejects tool attempts during review', async response => {
  const { chats } = mockNetwork(() => verdict(fail), [null, draft, response]);
  const agent = agentFor(config);
  expect(await agent.answer(expanded)).toBe(draft);
  expect(chats).toHaveLength(3);
  expect(agent.toolImplementations.symbols.execute).toHaveBeenCalledTimes(1);
  // SDK 7 reports the prohibited native call as a stream error. Text that
  // imitates a call is rejected by Probe after the stream finishes.
  expect(agent.onCompletionCheck).toHaveBeenCalledWith(expect.objectContaining({
    review: response === null ? 'error' : 'rejected',
  }));
});

test.each([true, false])('in-loop stopWhen, prepareStep and post-stream share one check, pass=%s', async clear => {
  const { checks } = mockNetwork(() => verdict(clear ? pass : fail));
  const agent = agentFor(config);
  const stream = jest.spyOn(agent, 'streamTextWithRetryAndFallback').mockImplementation(async (opts, consume) => {
    const steps = [{ finishReason: 'stop', text: draft, toolCalls: [] }];
    const stop = await opts.stopWhen({ steps });
    expect(stop).toBe(clear);
    if (!stop) {
      const review = await opts.prepareStep({ steps, stepNumber: 1, messages: opts.messages });
      expect(review.toolChoice).toBe('none');
      expect(review.messages.at(-1).content).toContain(questions.brief);
      steps.push({ finishReason: 'stop', text: reviewed, toolCalls: [] });
    }
    return consume({ steps, responseMessages: [] });
  });
  expect(await agent.answer(expanded)).toBe(clear ? draft : reviewed);
  expect(stream).toHaveBeenCalledTimes(1);
  expect(checks).toHaveLength(1);
  expect(agent.onCompletionCheck).toHaveBeenCalledTimes(1);
});

test('validator and disabled completion paths', async () => {
  validateCompletionCheck(config);
  expect(() => validateCompletionCheck({ ...config, decision: { ...decision, api_key: 'not permitted' } })).toThrow();
  expect(() => validateCompletionCheck({ ...config, questions: { q: 'x'.repeat(1025) } })).toThrow();
  const { checks } = mockNetwork(() => verdict(), [draft, draft]);
  const agent = agentFor(config);
  await agent.answer(expanded, [], { _completionPromptProcessed: true });
  await agentFor(config, { completionPrompt: null }).answer(expanded);
  expect(checks).toHaveLength(0);
  expect(agent.onCompletionCheck).not.toHaveBeenCalled();
});

test('completion telemetry contains stable IDs only, and a broken observer is harmless', async () => {
  mockNetwork(() => verdict(fail));
  const tracer = {
    withSpan: async (_, run) => run(), recordEvent: jest.fn(), addEvent: jest.fn(),
  };
  const agent = agentFor(config, { tracer, onCompletionCheck: async () => { throw new Error('ignored'); } });
  expect(await agent.answer(expanded)).toBe(reviewed);
  const checks = tracer.recordEvent.mock.calls.filter(([name]) => name === 'completion.check');
  expect(checks).toHaveLength(1);
  expect(checks[0][1]).toMatchObject({
    'completion.check.mode': 'conditional', 'completion.check.outcome': 'fail',
    'completion.check.failed_ids': ['brief'], 'completion.check.review': 'changed',
    'completion.check.review_input_tokens': 19, 'completion.check.output_tokens': 2,
  });
  for (const value of [draft, reviewed, expanded, 'Private', questions.brief, config.request]) {
    expect(JSON.stringify(checks)).not.toContain(value);
  }
});

test('no decision on a timeout summary constructed from raw tool output', async () => {
  const agent = agentFor(config);
  jest.spyOn(agent, 'streamTextWithRetryAndFallback').mockImplementation(async (opts, consume) => {
    if (!consume) {
      expect(opts.toolChoice).toBe('none');
      return { text: reviewed };
    }
    agent._gracefulTimeoutState.triggered = true;
    return consume({ steps: [
      { text: '', finishReason: 'tool-calls', toolResults: [{ output: 'Private tool output' }] },
      { text: '', finishReason: 'stop' },
    ] });
  });
  expect(await agent.answer(expanded)).toBe(reviewed);
  expect(fetch).not.toHaveBeenCalled();
  expect(agent.onCompletionCheck).toHaveBeenCalledWith(expect.objectContaining({ outcome: 'uncertain' }));
});

test('in-loop review rejects native tool calls before history or a new tool-enabled turn', async () => {
  const { checks } = mockNetwork(() => verdict(fail));
  const agent = agentFor(config);
  jest.spyOn(agent, 'streamTextWithRetryAndFallback').mockImplementation(async (opts, consume) => {
    const steps = [{ finishReason: 'stop', text: draft, toolCalls: [] }];
    expect(await opts.stopWhen({ steps })).toBe(false);
    const messages = [...opts.messages, { role: 'assistant', content: draft }];
    const review = await opts.prepareStep({ steps, stepNumber: 1, messages });
    expect(review.toolChoice).toBe('none');
    steps.push({ finishReason: 'tool-calls', toolCalls: [{ toolName: 'symbols' }], text: 'bad review' });
    expect(await opts.stopWhen({ steps })).toBe(true);
    return consume({ steps, responseMessages: [{ role: 'assistant', content: 'bad review' }] });
  });
  expect(await agent.answer(expanded)).toBe(draft);
  expect(checks).toHaveLength(1);
  expect(JSON.stringify(agent.history)).not.toContain('bad review');
  expect(agent.onCompletionCheck).toHaveBeenCalledWith(expect.objectContaining({ review: 'rejected' }));
});

test('review exception keeps the candidate and reports no exception text', async () => {
  mockNetwork(() => verdict(fail));
  const agent = agentFor(config);
  jest.spyOn(agent, 'streamTextWithRetryAndFallback').mockImplementation(async (_, consume) => {
    if (!consume) throw new Error('Private review error');
    return consume({ steps: [{ text: draft, finishReason: 'stop' }] });
  });
  expect(await agent.answer(expanded)).toBe(draft);
  expect(agent.onCompletionCheck).toHaveBeenCalledWith(expect.objectContaining({ review: 'error' }));
  expect(JSON.stringify(agent.onCompletionCheck.mock.calls)).not.toContain('Private review error');
});

test('clones inherit review only and opt in with an independent request and observer', async () => {
  const { checks } = mockNetwork(() => verdict(), [draft, reviewed, draft]);
  const parent = agentFor({ ...config, evidence: 'Parent evidence' });
  const child = parent.clone();
  expect(child.completionCheck).toBeUndefined();
  expect(child.onCompletionCheck).toBeUndefined();
  expect(await child.answer('Unrelated request')).toBe(reviewed);
  expect(checks).toHaveLength(0);

  const onCompletionCheck = jest.fn();
  const completionCheck = { ...config, request: 'New request' };
  const optedIn = parent.clone({ overrides: { completionCheck, onCompletionCheck } });
  expect(await optedIn.answer('New request')).toBe(draft);
  expect(checks).toHaveLength(1);
  expect(JSON.parse(checks[0].input[0].text)).toEqual({ request: 'New request', draft });
  expect(onCompletionCheck).toHaveBeenCalledTimes(1);
  expect(parent.onCompletionCheck).not.toHaveBeenCalled();
});

test.each([
  ['length', 'rejected'],
  ['content_filter', 'rejected'],
  ['in-band error', 'error'],
  ['stop', 'changed'],
])('streaming review finishes with %s, publishes only accepted text', async (finish, status) => {
  const chunk = (delta, finish_reason) => ({
    id: 'test', object: 'chat.completion.chunk', created: 1, model: 'fixture',
    choices: [{ index: 0, delta, finish_reason }],
  });
  const frames = [chunk({ role: 'assistant', content: reviewed }, null),
    finish === 'in-band error' ? { error: { message: 'Private error', type: 'api_error' } } : chunk({}, finish)];
  const stream = frames.map(frame => 'data: ' + JSON.stringify(frame) + '\n\n').join('') + 'data: [DONE]\n\n';
  const { chats } = mockNetwork(() => verdict(fail), [draft,
    new Response(stream, { headers: { 'content-type': 'text/event-stream' } })]);
  const agent = agentFor(config);
  const onStream = jest.fn();
  const accepted = status === 'changed';
  expect(await agent.answer(expanded, [], { onStream })).toBe(accepted ? reviewed : draft);
  expect(chats).toHaveLength(2);
  expect(onStream.mock.calls.flat()).toEqual(accepted ? [draft, reviewed] : [draft]);
  expect(JSON.stringify(agent.history).includes(reviewed)).toBe(accepted);
  expect(agent.onCompletionCheck).toHaveBeenCalledWith(expect.objectContaining({ review: status }));
});

test.each(['length', 'error'])('inline review ending in %s keeps the draft without replay', async reason => {
  mockNetwork(() => verdict(fail));
  const fields = {};
  const agent = agentFor(config, { tracer: {
    addEvent() {}, recordEvent() {},
    async withSpan(name, run, attrs, onResult) {
      const result = await run();
      if (name === 'ai.request') onResult({ setAttributes: values => Object.assign(fields, attrs, values) }, result);
      return result;
    }
  } });
  const onStream = jest.fn();
  const stream = jest.spyOn(agent, 'streamTextWithRetryAndFallback').mockImplementation(async (opts, consume) => {
    const steps = [{ finishReason: 'stop', text: draft, toolCalls: [] }];
    opts.onStepEnd(steps[0]);
    expect(await opts.stopWhen({ steps })).toBe(false);
    const messages = [...opts.messages, { role: 'assistant', content: draft }];
    await opts.prepareStep({ steps, stepNumber: 1, messages });
    expect(opts.canReplay()).toBe(false);
    const partial = { finishReason: reason, text: reviewed, toolCalls: [] };
    opts.onStepEnd(partial);
    if (reason === 'error') throw new Error('Review failed');
    return consume({ steps: [...steps, partial], responseMessages: [{ role: 'assistant', content: reviewed }] });
  });
  expect(await agent.answer(expanded, [], { onStream })).toBe(draft);
  if (reason === 'length') expect(fields).toMatchObject({
    'ai.phase': 'inline-review', 'ai.generation_count': 2, 'ai.length_count': 1, 'ai.finish_reason': 'length',
  });
  expect(stream).toHaveBeenCalledTimes(1);
  expect(onStream.mock.calls.flat()).toEqual([draft]);
  expect(JSON.stringify(agent.history)).not.toContain(reviewed);
  expect(agent.onCompletionCheck).toHaveBeenCalledWith(expect.objectContaining({
    review: reason === 'error' ? 'error' : 'rejected',
  }));
});

test.each([
  ['accounts/fireworks/models/deepseek-v4p1-flash-1214', '', undefined, undefined],
  ['accounts/fireworks/routers/deepseek-v4p1-flash-1214-ultrafast', '65536', undefined, 65536],
  ['gemini-fixture', '', undefined, undefined],
  ['gpt-4-fixture', '', undefined, undefined],
  ['fixture', '65536', 8192, 8192],
  ['fixture', '393216', undefined, 393216],
])('serializes the response budget for %s (env %s, option %s)', async (model, env, maxResponseTokens, expected) => {
  process.env.MAX_RESPONSE_TOKENS = env;
  const { chats } = mockNetwork(() => verdict(), [null, draft, reviewed]);
  const agent = agentFor(undefined, { model, maxResponseTokens });
  expect(await agent.answer(expanded)).toBe(reviewed);
  expect(chats).toHaveLength(3);
  for (const body of chats) {
    if (expected === undefined) {
      expect(body).not.toHaveProperty('max_tokens');
      expect(body).not.toHaveProperty('max_completion_tokens');
    } else {
      expect(body.max_tokens ?? body.max_completion_tokens).toBe(expected);
    }
  }
});

test.each(['12k', '-1', '1.5', '0', '9007199254740992'])('rejects invalid response budget %s', value => {
  process.env.MAX_RESPONSE_TOKENS = value;
  expect(() => agentFor(undefined)).toThrow(/MAX_RESPONSE_TOKENS/);
  expect(fetch).not.toHaveBeenCalled();
});

test.each([[true, false], [false, false], [true, true], [false, true]])(
  'the decision sees only the validated replacement, skip=%s, response recovery=%s',
  async (skip, responseRecovery) => {
    const corrected = JSON.stringify({text: draft});
    const final = JSON.stringify({text: reviewed});
    const schema = JSON.stringify({type:'object', properties:{text:{type:'string'}}, required:['text']});
    const {chats, checks} = mockNetwork(() => verdict(skip ? pass : fail),
      [null, '{"text":"broken "quote" here"}', corrected, final]);
    const agent = agentFor(config);
    const options = { schema, schemaRecovery: true };
    if (responseRecovery) {
      options.responseRecovery = {
        readOnlyTools: [],
        instruction: 'Use the prior results.',
        validate: text => text === corrected || text === final,
      };
    }
    expect(await agent.answer(expanded, [], options)).toBe(skip ? corrected : final);
    if (!skip) expect(chats[3].tools).toBeUndefined();
    expect(checks).toHaveLength(1);
    expect(JSON.stringify(checks)).toContain(draft);
    expect(JSON.stringify(checks)).not.toMatch(/broken|Private tool output/);
    expect(chats).toHaveLength(skip ? 3 : 4);
    expect(chats[2].tools).toBeUndefined();
    expect(JSON.stringify(chats[2].messages)).toContain('Private tool output');
    expect(agent.toolImplementations.symbols.execute).toHaveBeenCalledTimes(1);
    expect(agent.onCompletionCheck).toHaveBeenCalledTimes(1);
  }
);

test('a multiline JSON correction still requires both schema validation and the host contract', async () => {
  const text = 'Answer "here"\r\n\twith a literal \\n and more text.';
  const valid = JSON.stringify({ text });
  const multiline = valid.replace('\\r\\n\\t', '\r\n\t');
  const schema = JSON.stringify({type:'object', properties:{text:{type:'string'}}, required:['text']});
  const {chats, checks} = mockNetwork(() => verdict(pass), [null, '{"text":"unfinished', multiline]);
  const agent = agentFor(config);
  const result = await agent.answer(expanded, [], {
    schema, schemaRecovery: true,
    responseRecovery: { readOnlyTools: [], instruction: 'Return text.', validate: raw => raw === valid },
  });
  expect(result).toBe(valid);
  expect(chats).toHaveLength(3);
  expect(checks).toHaveLength(1);
  expect(agent.toolImplementations.symbols.execute).toHaveBeenCalledTimes(1);
});

test.each([
  ['incomplete', '{"text":"two\nlines"'],
  ['wrong field', '{"wrong":"two\nlines"}'],
  ['host rejects', '{"text":"two\nlines"}'],
])('multiline recovery rejects %s without another attempt', async (kind, response) => {
  const {chats, checks} = mockNetwork(() => verdict(pass), [null, '{"text":"unfinished', response]);
  const agent = agentFor(config);
  const schema = JSON.stringify({type:'object', properties:{text:{type:'string'}}, required:['text']});
  await expect(agent.answer(expanded, [], {
    schema, schemaRecovery: true,
    responseRecovery: {
      readOnlyTools: [], instruction: 'Return text.',
      validate(raw) {
        try { JSON.parse(raw); return kind !== 'host rejects'; } catch { return false; }
      },
    },
  })).rejects.toThrow(/Incomplete response/);
  expect(chats).toHaveLength(3);
  expect(checks).toHaveLength(0);
  expect(agent.toolImplementations.symbols.execute).toHaveBeenCalledTimes(1);
});

test('literal whitespace in a valid draft does not spend the recovery call', async () => {
  const valid = JSON.stringify({ text: 'one\ntwo' });
  const {chats, checks} = mockNetwork(() => verdict(pass), [null, '{"text":"one\ntwo"}']);
  const agent = agentFor(config);
  const result = await agent.answer(expanded, [], {
    schema: JSON.stringify({type:'object', properties:{text:{type:'string'}}, required:['text']}),
    schemaRecovery: true,
    responseRecovery: { readOnlyTools: [], instruction: 'Return text.', validate: raw => raw === valid },
  });
  expect(result).toBe(valid);
  expect(chats).toHaveLength(2);
  expect(checks).toHaveLength(1);
  expect(agent.toolImplementations.symbols.execute).toHaveBeenCalledTimes(1);
});
