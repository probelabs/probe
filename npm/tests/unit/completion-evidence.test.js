import { afterEach, expect, jest, test } from '@jest/globals';
import { ProbeAgent } from '../../src/agent/ProbeAgent.js';

afterEach(() => {
  jest.restoreAllMocks();
});

// Exercise the real streaming adapter including its asynchronous response getter.
async function review(revised) {
  jest.replaceProperty(process, "env", { ...process.env, NODE_ENV: "development", USE_MOCK_AI: "false", OPENAI_API_KEY: "fixture", OPENAI_API_URL: "http://127.0.0.1:1/v1" });
  const requests = [];
  jest.spyOn(globalThis, 'fetch').mockImplementation(async (_url, init) => {
    requests.push(JSON.parse(init.body));
    const first = requests.length === 1;
    const delta = first
      ? { role: 'assistant', tool_calls: [{ index: 0, id: 'fixture', type: 'function',
          function: { name: 'symbols', arguments: '{"file":"fixture.js"}' } }] }
      : { role: 'assistant', content: requests.length === 2 ? '[SILENT]' : revised };
    const stream = [delta, {}].map((part, i) => 'data: ' + JSON.stringify({
      id: 'test', object: 'chat.completion.chunk', created: 1, model: 'fixture',
      choices: [{ index: 0, delta: part, finish_reason: i ? (first ? 'tool_calls' : 'stop') : null }]
    }) + '\n\n').join('') + 'data: [DONE]\n\n';
    return new Response(stream, { headers: { 'content-type': 'text/event-stream' } });
  });
  const agent = new ProbeAgent({ provider: 'openai', model: 'fixture', allowedTools: ['symbols'],
    maxIterations: 5, completionPrompt: 'Review the evidence.' });
  agent.toolImplementations.symbols.execute = jest.fn(async () => 'fixture-success');
  const answer = await agent.answer('Check fixture.js');
  expect(agent.toolImplementations.symbols.execute).toHaveBeenCalledTimes(1);
  expect(requests).toHaveLength(3);
  expect(requests[2].tool_choice).toBe('none');
  expect(requests[2].messages.filter(m => m.role === 'tool')).toEqual([
    expect.objectContaining({ content: 'fixture-success', tool_call_id: 'fixture' })
  ]);
  return { answer, history: JSON.stringify(agent.history) };
}

test('text-only review sees tool results and can correct the draft', async () => {
  const { answer, history } = await review('Corrected answer');
  expect(answer).toBe('Corrected answer');
  expect(history).toContain('Corrected answer');
});

test.each(['<tool_call>{"name":"symbols"}</tool_call>', '{"text":"<tool_call>bad</tool_call>"}'])(
  'discard a pseudo-call from the reviewer without storing or executing it: %s',
  async response => {
    const { answer, history } = await review(response);
    expect(answer).toBe('[SILENT]');
    expect(history).not.toContain('<tool_call>');
  }
);

test.each(['<｜DSML｜ calls>', '{"answer":{"text":"<|DSML| invoke name=foo>"}}'])(
  'a textual request from the reviewer cannot replace a valid draft (%s)',
  async response => {
    const { answer, history } = await review(response);
    expect(answer).toBe('[SILENT]');
    expect(history).not.toContain('DSML');
  }
);

test('explaining a quoted marker is a valid answer', async () => {
  const text = 'The parser rejects `<tool_call>` and `<｜DSML｜ calls>` in raw replies.';
  expect((await review(text)).answer).toBe(text);
});
