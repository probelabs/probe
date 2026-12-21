import { afterEach, describe, expect, jest, test } from '@jest/globals';

jest.unstable_mockModule(new URL('../../src/search.js', import.meta.url).pathname, () => ({ search: async () => 'fixture data' }));
const { ProbeAgent } = await import('../../src/agent/ProbeAgent.js');
const { createTools } = await import('../../src/agent/tools.js');

afterEach(() => jest.restoreAllMocks());

describe('shared concurrency across child agents', () => {
  const limiter = { acquire: jest.fn(), release: jest.fn() };
  const tools = (name, extra = {}) => createTools({
    cwd: process.cwd(),
    concurrencyLimiter: limiter,
    isToolAllowed: tool => tool === name,
    ...extra
  });

  test('an explicit delegate and its search agent share the same limiter', async () => {
    const seen = [];
    jest.spyOn(ProbeAgent.prototype, 'answer').mockImplementation(async function () {
      seen.push(this.concurrencyLimiter);
      if (this.promptType === 'code-searcher') {
        return JSON.stringify({ confidence: 'low', reason: 'No match', groups: [] });
      }
      return this.toolImplementations.search.execute({ query: 'fixture', path: '.' });
    });
    const parent = new ProbeAgent({ concurrencyLimiter: limiter, enableDelegate: true, searchDelegate: true });
    await parent.toolImplementations.delegate.execute({ task: 'Locate fixture', searchDelegate: true });
    expect(seen).toHaveLength(2);
    for (const childLimiter of seen) expect(childLimiter).toBe(limiter);
  });

  test('execute_plan LLM calls inherit the limiter', async () => {
    const answer = jest.spyOn(ProbeAgent.prototype, 'answer').mockResolvedValue('ok');
    const { executePlanTool } = tools('execute_plan', { enableExecutePlan: true });
    await executePlanTool.execute({ code: 'return LLM("Summarize", "sample");' });
    expect(answer).toHaveBeenCalledTimes(1);
    expect(answer.mock.contexts[0].concurrencyLimiter).toBe(limiter);
  });

  test('analyze_all passes the limiter to planning, extraction and synthesis', async () => {
    const answer = jest.spyOn(ProbeAgent.prototype, 'answer')
      .mockResolvedValueOnce('SEARCH_QUERY: fixture\nAGGREGATION: summarize\nEXTRACTION_PROMPT: Extract matches')
      .mockResolvedValue('ok');
    const { analyzeAllTool } = tools('analyze_all');
    await analyzeAllTool.execute({ question: 'Find fixture data' });
    expect(answer).toHaveBeenCalledTimes(3);
    for (const child of answer.mock.contexts) expect(child.concurrencyLimiter).toBe(limiter);
  });

  test('clones retain the limiter unless explicitly overridden', () => {
    const parent = new ProbeAgent({ concurrencyLimiter: limiter });
    expect(parent.clone().concurrencyLimiter).toBe(limiter);
    expect(parent.clone({ overrides: { concurrencyLimiter: null } }).concurrencyLimiter).toBeNull();
  });

  test.each(['doGenerate', 'doStream'])('%s skips cancelled work after acquiring a queued slot', async method => {
    const controller = new AbortController();
    const gate = { acquire: async () => controller.abort(), release: jest.fn() };
    const call = jest.fn();
    const model = ProbeAgent._wrapModelWithLimiter({ [method]: call }, gate, false);
    await expect(model[method]({ abortSignal: controller.signal })).rejects.toMatchObject({ name: 'AbortError' });
    expect(call).not.toHaveBeenCalled();
    expect(gate.release).toHaveBeenCalledTimes(1);
  });
});
