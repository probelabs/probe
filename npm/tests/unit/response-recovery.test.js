import { afterEach, describe, expect, jest, test } from '@jest/globals';
import { MCPClientManager } from '../../src/agent/mcp/client.js';
import { guardToolBatch } from '../../src/agent/responseRecovery.js';
import { ProbeAgent } from '../../src/agent/ProbeAgent.js';

afterEach(() => jest.restoreAllMocks());

const valid = '{"text":"Evidence checked"}';
const call = (name, file) => ({ name, arguments: JSON.stringify({ file }) });
const first = call('symbols', 'A.js');
const bad = call(undefined, 'B.js');
function fixture(events, reads = [], enabled = true) {
  jest.replaceProperty(process, 'env', {
    ...process.env,
    NODE_ENV: 'development',
    USE_MOCK_AI: 'false',
    OPENAI_API_KEY: 'fixture',
    OPENAI_API_URL: 'http://127.0.0.1:1/v1',
  });
  const requests = [],
    seen = [];
  jest.spyOn(globalThis, 'fetch').mockImplementation(async (_url, init) => {
    requests.push(JSON.parse(init.body));
    const event = events[requests.length - 1];
    if (event instanceof Error) {
      const sse = 'data: ' + JSON.stringify({ error: { message: event.message, type: 'api_error' } }) + '\n\ndata: [DONE]\n\n';
      return new Response(sse, { headers: { 'content-type': 'text/event-stream' } });
    }
    const isCall = typeof event === 'object';
    const delta = isCall
      ? {
          tool_calls: [event]
            .flat()
            .map((fn, index) => ({
              id: 'id' + requests.length + '_' + index,
              index,
              type: 'function',
              function: fn,
            })),
        }
      : { content: event ?? '' };
    const sse =
      [{ role: 'assistant', ...delta }, {}]
        .map(
          (d, i) =>
            'data: ' +
            JSON.stringify({
              id: 'test',
              object: 'chat.completion.chunk',
              created: 1,
              model: 'fixture',
              choices: [{ index: 0, delta: d, finish_reason: i ? (isCall ? 'tool_calls' : 'stop') : null }],
            }) +
            '\n\n',
        )
        .join('') + 'data: [DONE]\n\n';
    return new Response(sse, { headers: { 'content-type': 'text/event-stream' } });
  });
  const agent = new ProbeAgent({
    provider: 'openai',
    model: 'fixture',
    allowedTools: ['symbols'],
    maxIterations: 10,
  });
  agent.toolImplementations.symbols.execute = async ({ file }) => {
    seen.push(file);
    return 'checked ' + file;
  };
  const run = (overrides = {}, onStream) =>
    agent.answer('Read A.js and summarize.', [], {
      onStream,
      schema: JSON.stringify({
        type: 'object',
        properties: { text: { type: 'string' } },
        required: ['text'],
      }),
      responseRecovery: enabled
        ? {
            readOnlyTools: reads,
            ...overrides,
            instruction: 'Summarize completed checks.',
            validate: (text) => text === valid,
          }
        : undefined,
    });
  return { requests, seen, agent, run };
}

test.each([
  ['nameless', bad],
  ['empty', ''],
  ['progress', 'Starting the review.'],
])('one correction with evidence for %s', async (_name, step) => {
  const { run, requests, seen, agent } = fixture([first, step, valid]);
  expect(await run()).toBe(valid);
  expect(requests).toHaveLength(3);
  expect(requests[2].tools).toBeUndefined();
  expect(requests[2].messages.at(-1).content).toContain('Summarize completed checks.');
  expect(requests[2].messages.find((m) => m.role === 'tool').content).toBe('checked A.js');
  expect(JSON.stringify(agent.history)).toContain('checked A.js');
  expect(seen).toEqual(['A.js']);
});

test('a disabled tool stays disabled even with read permissions', async () => {
  const { run, requests, seen } = fixture([first, first, first, valid], ['symbols']);
  expect(await run()).toBe(valid);
  expect(requests[2].tool_choice).toBe('none');
  expect(requests[3].tools).toBeUndefined();
  expect(seen).toEqual(['A.js', 'A.js']);
});

test('a named missing read can run once with the first result preserved', async () => {
  const { run, requests, seen } = fixture([first, bad, call('symbols', 'B.js'), valid], ['symbols']);
  expect(await run()).toBe(valid);
  expect(requests[2].tools.map((t) => t.function.name)).toEqual(['symbols']);
  expect(requests[3].messages.filter((m) => m.role === 'tool').map((m) => m.content)).toEqual([
    'checked A.js',
    'checked B.js',
  ]);
  expect(seen).toEqual(['A.js', 'B.js']);
});

test.each([
  ['repeat', first],
  ['unlisted', call('other', 'B.js')],
  ['invalid format', 'INCOMPLETE'],
  ['empty answer', ''],
])('fail closed on %s', async (_name, event) => {
  const { run, requests, seen } = fixture([first, bad, event, valid], ['symbols']);
  await expect(run()).rejects.toThrow();
  expect(requests.length).toBeLessThanOrEqual(4);
  expect(seen).toEqual(['A.js']);
});

test('no correction for the initial stream without evidence', async () => {
  const { run, requests, seen } = fixture([bad, valid]);
  await expect(run()).rejects.toThrow(/function.name/);
  expect(requests).toHaveLength(1);
  expect(seen).toEqual([]);
});

test('off by default', async () => {
  const { run, requests } = fixture([first, bad, valid], [], false);
  await expect(run()).rejects.toThrow(/function.name/);
  expect(requests).toHaveLength(2);
});

test('parallel requests cannot run multiple reads or claim success', async () => {
  const { run, seen } = fixture(
    [first, bad, [call('symbols', 'B.js'), call('symbols', 'C.js')], valid],
    ['symbols'],
  );
  await expect(run()).rejects.toThrow();
  expect(seen.length).toBeLessThanOrEqual(2);
});

test('a corrected answer cannot issue more tools', async () => {
  const { run, seen, requests } = fixture([first, bad, call('symbols', 'B.js')]);
  await expect(run()).rejects.toThrow();
  expect(requests).toHaveLength(3);
  expect(seen).toEqual(['A.js']);
});

test('a malformed call after parallel reads preserves all results', async () => {
  const { run, seen, requests } = fixture([[first, call('symbols', 'B.js')], bad, valid]);
  expect(await run()).toBe(valid);
  expect(seen).toEqual(['A.js', 'B.js']);
  expect(requests[2].messages.filter((m) => m.role === 'tool')).toHaveLength(2);
});

test('first malformed request requires one authorized read before an answer', async () => {
  const { run, requests, seen, agent } = fixture([bad, first, valid], ['symbols', 'unknown']);
  expect(await run()).toBe(valid);
  expect(requests).toHaveLength(3);
  expect(requests[1].tools.map(t => t.function.name)).toEqual(['symbols']);
  expect(requests[1].messages.at(-1).content).toContain('No tool results');
  expect(requests[2].tools).toBeUndefined();
  expect(requests[2].messages.find(m => m.role === 'tool').content).toBe('checked A.js');
  expect(JSON.stringify(agent.history)).toContain('checked A.js');
  expect(seen).toEqual(['A.js']);
});

test.each([
  ['unsupported tool', ['unknown'], valid, 1],
  ['answer without a receipt', ['symbols'], valid, 2],
  ['second missing name', ['symbols'], bad, 2],
  ['unlisted tool', ['symbols'], call('other', 'B.js'), 3],
])('first step fails closed on %s', async (_label, reads, retry, limit) => {
  const { run, requests, seen } = fixture([bad, retry, valid], reads);
  await expect(run()).rejects.toThrow();
  expect(requests.length).toBeLessThanOrEqual(limit);
  expect(seen).toEqual([]);
});

test('a failed first read cannot support an answer', async () => {
  const { run, requests, agent } = fixture([bad, first, valid], ['symbols']);
  agent.toolImplementations.symbols.execute = async () => { throw Error('unavailable'); };
  await expect(run()).rejects.toThrow();
  expect(requests.length).toBeLessThanOrEqual(3);
});

test('malformed third call discards both named siblings before one fresh read', async () => {
  const { run, requests, seen } = fixture([[first, call('symbols', 'C.js'), bad], call('symbols', 'B.js'), valid], ['symbols']);
  expect(await run()).toBe(valid);
  expect(requests).toHaveLength(3);
  expect(seen).toEqual(['B.js']);
  expect(requests[2].messages.filter(m => m.role === 'tool')).toHaveLength(1);
});

test('partial first parallel batch cannot be retried without an authorized read', async () => {
  const { run, requests, seen } = fixture([[first, bad], call('symbols', 'B.js'), valid], []);
  await expect(run()).rejects.toThrow();
  expect(requests).toHaveLength(1);
  expect(seen).not.toContain('B.js');
});

test('MCP error text is not a successful read during correction', async () => {
  const client = new MCPClientManager();
  client.tools.set('lookup', { inputSchema: { type: 'object', properties: {} } });
  client.callTool = async () => ({ isError: true, content: [{ type: 'text', text: 'unavailable' }] });
  const lookup = client.getVercelTools().lookup;
  expect(await lookup.execute({})).toBe('unavailable');
  await expect(lookup.execute({}, { recoveryRead: true })).rejects.toThrow('MCP recovery read failed');
});

test('a malformed batch after a completed step preserves only completed evidence', async () => {
  const { run, requests, seen } = fixture(
    [first, [call('symbols', 'C.js'), bad], call('symbols', 'B.js'), valid], ['symbols'],
  );
  expect(await run()).toBe(valid);
  expect(seen).toEqual(['A.js', 'B.js']);
  expect(requests[2].messages.filter(m => m.role === 'tool').map(m => m.content)).toEqual(['checked A.js']);
});

test('successful parallel calls with recovery enabled execute once in the same step', async () => {
  const { run, requests, seen } = fixture([[first, call('symbols', 'C.js')], valid], ['symbols']);
  expect(await run()).toBe(valid);
  expect(seen.sort()).toEqual(['A.js', 'C.js']);
  expect(requests).toHaveLength(2);
});

test.each(['v3', 'v4'].flatMap(version =>
  ['length', 'error', 'cancel', 'eof', 'late-error'].map(mode => [version, mode])
))('%s tool batch stays private on %s', async (version, mode) => {
  const controller = new AbortController();
  const model = guardToolBatch({
    specificationVersion: version,
    async doStream() {
      return { stream: new ReadableStream({
        start(s) {
          s.enqueue({ type: 'text-delta', delta: 'progress' });
          s.enqueue({ type: 'tool-input-start', toolName: 'write_file' });
          s.enqueue({ type: 'tool-call', toolName: 'write_file' });
          if (mode !== 'eof') s.enqueue({ type: 'finish', finishReason: { unified: mode === 'length' ? 'length' : 'tool-calls' } });
          if (mode === 'error') s.enqueue({ type: 'error', error: new Error('failed') });
          if (mode === 'cancel') controller.abort();
          if (mode === 'late-error') s.error(new Error('late error'));
          else s.close();
        }
      }) };
    },
  });
  const { stream } = await model.doStream({ prompt: [], abortSignal: controller.signal });
  const seen = [];
  await expect(stream.pipeTo(new WritableStream({ write(part) { seen.push(part.type); } }))).rejects.toThrow();
  expect(seen.filter(t => t.startsWith('tool-'))).toEqual([]);
});

test('after two malformed calls, synthesize only from the original receipts', async () => {
  const { run, seen, requests } = fixture([first, bad, bad, valid], ['symbols']);
  expect(await run()).toBe(valid);
  expect(seen).toEqual(['A.js']);
  expect(requests).toHaveLength(4);
  expect(requests[3].tools).toBeUndefined();
  expect(requests[3].messages.slice(0, -1)).toEqual(requests[2].messages.slice(0, -1));
  expect(requests[3].messages.at(-1).content).toContain('No more tools');
});

test.each([bad, 'INCOMPLETE', call('symbols', 'B.js')])(
  'final synthesis must validate and never dispatch another tool (%j)', async (last) => {
    const { run, seen, requests } = fixture([first, bad, bad, last, valid], ['symbols']);
    await expect(run()).rejects.toThrow();
    expect(seen).toEqual(['A.js']);
    expect(requests).toHaveLength(4);
  },
);

test('no synthesis without receipts or after a correction already made a read', async () => {
  for (const events of [[bad, bad, valid], [first, bad, call('symbols', 'B.js'), bad, valid]]) {
    const { run, requests } = fixture(events, ['symbols']);
    await expect(run()).rejects.toThrow();
    expect(requests).toHaveLength(events.length - 1);
    jest.restoreAllMocks();
  }
});

function mockBridge(agent) {
  const client = new MCPClientManager();
  for (const [name, serverName] of Object.entries({
    records_lookup: 'records', records_detail: 'records', records_other: 'records_v2', write: 'editor',
  })) {
    client.tools.set(name, { serverName, inputSchema: { type: 'object', properties: {file: {type: 'string'}} } });
  }
  client.callTool = jest.fn(async (name, args) => ({
    content: [{ type: 'text', text: name + ' ' + args.file }],
  }));
  agent.mcpBridge = {
    getToolNames: () => [...client.tools.keys()],
    getVercelTools: () => client.getVercelTools(),
  };
  return client.callTool;
}

test('a committed write can veto recovery and cannot be replayed or reported as success', async () => {
  const { agent, run, requests } = fixture([call('write', 'A'), bad, valid], ['symbols']);
  const execute = mockBridge(agent);
  await expect(run({ canRecover: () => execute.mock.calls.length === 0 })).rejects.toThrow(/function.name/);
  expect(execute).toHaveBeenCalledTimes(1);
  expect(requests).toHaveLength(2);
});

test('completed unrelated calls never unlock a configured correction read', async () => {
  const { agent, run, requests, seen } = fixture([first, bad, valid], ['records_lookup']);
  const execute = mockBridge(agent);
  expect(await run()).toBe(valid);
  expect(requests[0].tools.map(t => t.function.name)).toContain('records_lookup');
  expect(requests[2].tools).toBeUndefined();
  expect(execute).not.toHaveBeenCalled();
  expect(seen).toEqual(['A.js']);
});

test('only authorized reads on the same active MCP server remain available', async () => {
  const { agent, run, requests } = fixture(
    [call('records_lookup', 'A'), bad, call('records_detail', 'B'), valid],
    ['records_lookup', 'records_detail', 'records_other', 'symbols'],
  );
  const execute = mockBridge(agent);
  expect(await run()).toBe(valid);
  expect(requests[2].tools.map(t => t.function.name)).toEqual(['records_lookup', 'records_detail']);
  expect(execute.mock.calls.map(([name]) => name)).toEqual(['records_lookup', 'records_detail']);
});

test.each([true, false])('a blocked write after one verified recovery read finishes without tools (first=%s)', async firstRead => {
  const initial = firstRead ? [] : [first];
  const { agent, run, requests, seen } = fixture(
    [...initial, bad, call('symbols', 'B.js'), call('write', 'C'), valid], ['symbols'],
  );
  const execute = mockBridge(agent);
  expect(await run()).toBe(valid);
  expect(requests).toHaveLength(initial.length + 4);
  expect(requests.at(-1).tools).toBeUndefined();
  expect(requests.at(-1).messages.at(-1).content).toContain('rejected');
  const receipts = requests.at(-1).messages.filter(m => m.role === 'tool').map(m => m.content);
  expect(receipts).toEqual(firstRead ? ['checked B.js'] : ['checked A.js', 'checked B.js']);
  expect(execute).not.toHaveBeenCalled();
  expect(seen).toEqual(firstRead ? ['B.js'] : ['A.js', 'B.js']);
  expect(JSON.stringify(agent.history)).toContain('checked B.js');
});

test('no further calls if the final evidence-only response requests another write', async () => {
  const write = call('write', 'C');
  const { agent, run, requests, seen } = fixture([bad, first, write, write, valid], ['symbols']);
  const execute = mockBridge(agent);
  await expect(run()).rejects.toThrow();
  expect(requests).toHaveLength(4);
  expect(seen).toEqual(['A.js']);
  expect(execute).not.toHaveBeenCalled();
});

test('a failed read cannot authorize a fallback even if the model tries a disabled tool', async () => {
  const { agent, run, requests } = fixture([bad, first, call('write', 'C'), valid], ['symbols']);
  const execute = mockBridge(agent);
  agent.toolImplementations.symbols.execute = async () => { throw Error('unavailable'); };
  await expect(run()).rejects.toThrow();
  expect(requests.length).toBeLessThanOrEqual(3);
  expect(execute).not.toHaveBeenCalled();
});

test('invalid arguments give the model one normal step of feedback without replaying siblings', async () => {
  const { agent, run, requests, seen } = fixture([
    [call('write', 'A'), {name: 'symbols', arguments: '{}'}], first, valid,
  ]);
  const execute = mockBridge(agent);
  expect(await run()).toBe(valid);
  expect(requests[1].messages.at(-1).content).toContain('Correct only invalid requests');
  expect(execute).toHaveBeenCalledTimes(1);
  expect(seen).toEqual(['A.js']);
});

test('a transient provider failure after a write does not replay the tool loop', async () => {
  const write = call('write', 'A');
  const { agent, run, requests } = fixture([write, Error('rate limit exceeded'), write, valid]);
  agent.retryConfig = { maxRetries: 1, initialDelay: 1 };
  const execute = mockBridge(agent);
  await expect(run({ canRecover: () => !execute.mock.calls.length })).rejects.toThrow(/replay blocked/);
  expect(execute).toHaveBeenCalledTimes(1);
  expect(requests).toHaveLength(2);
});

const markup = '\n<｜DSML｜ calls>\n<｜DSML｜ invoke name="write">\n</｜DSML｜ invoke>\n</｜DSML｜ calls>';

test.each([markup, JSON.stringify({ text: markup }), '```json\n' + JSON.stringify({ answer: { text: markup } }) + '\n```'])(
  'a text tool request after a receipt is rejected even by a permissive contract (%s)',
  async text => {
    const { agent, run, requests, seen } = fixture([first, text, valid], ['symbols']);
    const stream = jest.fn();
    const result = await run({ validate: () => true }, stream);
    expect(result).toBe(valid);
    expect(requests).toHaveLength(3);
    expect(requests[2].tools).toBeUndefined();
    expect(requests[2].messages.at(-1).content).toContain('rejected');
    expect(requests[2].messages.find(m => m.role === 'tool').content).toBe('checked A.js');
    expect(JSON.stringify([agent.history, requests[2], stream.mock.calls])).not.toContain('DSML');
    expect(seen).toEqual(['A.js']);
  },
);

test.each([true, false])('one final synthesis after a verified read and a textual tool request (first=%s)', async firstRead => {
  const prior = firstRead ? [] : [first];
  const { agent, run, requests, seen } = fixture([...prior, bad, call('symbols', 'B.js'), markup, valid], ['symbols']);
  const execute = mockBridge(agent);
  expect(await run()).toBe(valid);
  expect(requests).toHaveLength(prior.length + 4);
  expect(requests.at(-1).tools).toBeUndefined();
  expect(JSON.stringify(requests.at(-1))).not.toContain('DSML');
  expect(JSON.stringify(agent.history)).not.toContain('DSML');
  expect(execute).not.toHaveBeenCalled();
  expect(seen).toEqual(firstRead ? ['B.js'] : ['A.js', 'B.js']);
});

test.each([
  [[markup, valid], 1],
  [[first, markup, markup, valid], 3],
  [[bad, first, markup, markup, valid], 4],
])('a pseudo-call without evidence or after the final attempt fails closed', async (events, limit) => {
  const { run, requests, seen } = fixture(events, ['symbols']);
  await expect(run({ validate: () => true })).rejects.toThrow(/incomplete/i);
  expect(requests).toHaveLength(limit);
  expect(seen.length).toBeLessThanOrEqual(1);
});

test('a failed correction read followed by markup does not retry', async () => {
  const { agent, run, requests } = fixture([bad, first, markup, valid], ['symbols']);
  agent.toolImplementations.symbols.execute = async () => { throw Error('no receipt'); };
  await expect(run()).rejects.toThrow();
  expect(requests.length).toBeLessThanOrEqual(3);
});

test.each([first, markup, JSON.stringify({text: markup})])(
  'schema-only recovery handles a disabled request using the existing evidence',
  async blocked => {
    const { agent, requests, seen } = fixture([first, first, blocked, valid], [], false);
    const answer = await agent.answer('Summarize A.js', [], {
      schemaRecovery: true,
      schema: JSON.stringify({type:'object', properties:{text:{type:'string'}}, required:['text']}),
    });
    expect(answer).toBe(valid);
    expect(requests).toHaveLength(4);
    expect(requests[2].tool_choice).toBe('none');
    expect(requests[3].tools).toBeUndefined();
    expect(requests[3].messages.filter(m => m.role === 'tool')).toHaveLength(2);
    expect(seen).toEqual(['A.js', 'A.js']);
  },
);

test('a schema-valid replacement that is still a tool request is rejected', async () => {
  const { agent, requests, seen } = fixture([first, markup, JSON.stringify({answer:{text:markup}}), valid], [], false);
  await expect(agent.answer('Summarize A.js', [], {
    schemaRecovery: true,
    schema: JSON.stringify({type:'object', properties:{answer:{type:'object'}}, required:['answer']}),
  })).rejects.toThrow(/incomplete/i);
  expect(requests).toHaveLength(3);
  expect(seen).toEqual(['A.js']);
});

test('a quoted example followed by prose and a second example is a valid answer', async () => {
  const answer = '```xml\n<tool_call>example</tool_call>\n```\nThe SDK reports this as follows.\n```json\n{"value":"abc"}\n```';
  const { agent, requests } = fixture([answer]);
  const stream = jest.fn();
  expect(await agent.answer('Explain the syntax', [], {
    responseRecovery: { validate: text => text === answer },
    onStream: stream,
  })).toBe(answer);
  expect(stream).toHaveBeenCalledWith(answer);
  expect(requests).toHaveLength(1);
});

test('ordinary answers without a contract can return a standalone fenced code example', async () => {
  const example = '```xml\n<tool_call>example</tool_call>\n```';
  const { agent } = fixture([example]);
  expect(await agent.answer('Show only the syntax')).toBe(example);
});

test.each([true, false])('failed results alone cannot authorize a tool-free synthesis (schema only %s)', async schemaOnly => {
  const { agent, run, requests } = fixture([first, markup, valid]);
  agent.toolImplementations.symbols.execute = async () => { throw Error('lookup failed'); };
  const answer = schemaOnly ? agent.answer('Summarize A.js', [], {
    schemaRecovery: true,
    schema: JSON.stringify({type:'object', properties:{text:{type:'string'}}, required:['text']}),
  }) : run();
  await expect(answer).rejects.toThrow(/incomplete/i);
  expect(requests).toHaveLength(2);
});

test.each(['INCOMPLETE', '{"text":"INCOMPLETE"}', '{"answer":{"text":"<tool_calls>"}}'])(
  'a permissive contract cannot accept a failed correction (%s)',
  async correction => {
    const { run, requests } = fixture([first, markup, correction, valid]);
    await expect(run({ validate: () => true })).rejects.toThrow(/incomplete/i);
    expect(requests).toHaveLength(3);
  },
);

describe('schema answers with a response recovery policy', () => {
  const body = 'Result\n```\nhello\n```\nThe value is "ok".\tDone.';
  const broken = '```json\n' + JSON.stringify({ text: body }).replaceAll('\\n', '\n').replaceAll('\\t', '\t') + '\n```';
  const options = {
    schema: JSON.stringify({ type: 'object', properties: { text: { type: 'string' } }, required: ['text'] }),
    responseRecovery: {
      instruction: 'Use text',
      validate(raw) {
        try {
          return JSON.parse(raw.trim().replace(/^```json\s*/, '').replace(/\s*```$/, '')).text === body;
        } catch {
          return false;
        }
      },
    },
  };

  test.each([false, true])('literal whitespace and nested fence, schemaRecovery=%s', async schemaRecovery => {
    const { agent, requests, seen } = fixture([first, broken, valid]);
    const result = await agent.answer('Read A.js and summarize.', [], { ...options, schemaRecovery });
    expect(JSON.parse(result).text).toBe(body);
    expect(requests).toHaveLength(2);
    expect(seen).toEqual(['A.js']);
  });

  test('repair literal whitespace in the one allowed retry', async () => {
    const { agent, requests, seen } = fixture([first, '{"text":"bad "quotes" inside"}', broken]);
    const result = await agent.answer('Read A.js and summarize.', [], options);
    expect(JSON.parse(result).text).toBe(body);
    expect(requests).toHaveLength(3);
    expect(seen).toEqual(['A.js']);
  });
});
