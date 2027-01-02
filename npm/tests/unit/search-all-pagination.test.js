import { jest, describe, test, expect, beforeEach } from '@jest/globals';

import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const delegate = jest.fn();
jest.unstable_mockModule(fileURLToPath(new URL('../../src/delegate.js', import.meta.url)), () => ({ delegate }));
const search = jest.fn();
const searchPage = jest.fn(async options => ({ text: await search(options), cacheFailed: false }));
jest.unstable_mockModule(fileURLToPath(new URL('../../src/search.js', import.meta.url)), () => ({ search, searchPage }));
const { searchSchema, searchAllSchema } = await import('../../src/tools/common.js');
const { createExecutePlanTool, getExecutePlanToolDefinition } = await import('../../src/tools/executePlan.js');

const first = [
  'Pattern: example', 'Session ID: test', '---', 'File: example.py',
  '1    print("No results found")', '2    # No matching code blocks found',
  'Found 1 search results',
  '💡 More results may be available. Stop when you see "All results retrieved".'
].join('\n');
const next = 'File: more.py\n1    print("more")\nFound 1 search results';
const end = '✓ All results retrieved for this query. No need to search again with this session.';

function run(maxPages) {
  const plan = createExecutePlanTool({ cwd: process.cwd(), sessionId: 'parent', maxRetries: 0 });
  return plan.execute({ code: `return searchAll({query:"example", maxPages:${maxPages}});` });
}

describe('execute_plan searchAll', () => {
  test('keeps separate roots on every plan search and searchAll page', async () => {
    const cwd = process.cwd();
    const plan = createExecutePlanTool({ cwd, maxRetries: 0 });
    search.mockResolvedValueOnce(first).mockResolvedValueOnce(first).mockResolvedValueOnce(end);
    const args = JSON.stringify({ query: 'example', path: '"a,b", other' });
    await plan.execute({ code: `return search(${args});` });
    await plan.execute({ code: `return searchAll(${args});` });
    const roots = [resolve(cwd, 'a,b'), resolve(cwd, 'other')];
    expect(search.mock.calls.map(([options]) => options.path)).toEqual([roots, roots, roots]);
    expect(searchPage).toHaveBeenCalledTimes(2);
  });

  test('describes the actual budget and paging constraints in tool and repair prompts', async () => {
    const llmCall = jest.fn(async () => 'return "ok";');
    const plan = createExecutePlanTool({ toolImplementations: {}, llmCall, maxRetries: 1 });
    await plan.execute({ code: 'return neverDefined();' });
    expect(llmCall).toHaveBeenCalledTimes(1);
    expect(llmCall.mock.calls[0][0]).toContain('listFiles() returns an array');
    for (const text of [getExecutePlanToolDefinition(), llmCall.mock.calls[0][0]]) {
      expect(text).toContain('maxTokens to null keeps the default');
      expect(text).toContain('maxPages');
      expect(text).toContain('Large blocks may be skipped');
      expect(text).not.toMatch(/for unlimited|retrieve ALL matching results/);
    }
    expect(searchSchema.shape.maxTokens.description).toContain('configured default');
    expect(searchAllSchema.shape.maxTokensPerPage.description).toContain('Large blocks may be skipped');
  });

  beforeEach(() => {
    delegate.mockReset();
    search.mockReset();
    searchPage.mockClear();
  });

  test('stops on the configured zero-result hint without reporting a stalled cache', async () => {
    const hint = 'The result limit is zero. Set --max-results to 1 or higher to see matches.';
    search.mockResolvedValue('Session ID: test\n' + hint + '\n');
    const result = await run(4);
    expect(searchPage).toHaveBeenCalledTimes(1);
    expect(result).toContain(hint);
    expect(result).not.toContain('[Warning:');
  });

  test('continues past source that quotes the zero-limit hint', async () => {
    search.mockResolvedValueOnce(first + '\n3    The result limit is zero. Set --max-results to 1 or higher to see matches.')
      .mockResolvedValueOnce(end);
    expect(await run(3)).toContain(end);
    expect(searchPage).toHaveBeenCalledTimes(2);
  });

  test('keeps the first page and warns if the session could not be saved', async () => {
    searchPage.mockResolvedValueOnce({ text: first, cacheFailed: true });
    const result = await run(4);
    expect(searchPage).toHaveBeenCalledTimes(1);
    expect(result).toContain('example.py');
    expect(result).toContain('Unable to save search progress');
    expect(result).not.toContain('maximum page limit');
  });

  test('does not append an identical page twice when the cursor stalls', async () => {
    search.mockResolvedValue(first);
    const result = await run(4);
    expect(search).toHaveBeenCalledTimes(2);
    expect(result.match(/example\.py/g)).toHaveLength(1);
    expect(result).toContain('Search repeated a page');
  });

  test.each([0, -1, 1.5])('rejects invalid page count %j before searching', async cap => {
    expect(await run(cap)).toContain('Result:\nERROR: SearchAll error: maxPages must be a positive integer');
    expect(searchPage).not.toHaveBeenCalled();
  });

  test.each([0, -1, 1.5])('rejects invalid page budget %j before searching', async cap => {
    const plan = createExecutePlanTool({ cwd: process.cwd(), maxRetries: 0 });
    const result = await plan.execute({ code: `return searchAll({query:"example", maxTokensPerPage:${cap}});` });
    expect(result).toContain('Result:\nERROR: SearchAll error: maxTokensPerPage must be a positive integer');
    expect(searchPage).not.toHaveBeenCalled();
  });

  test('keeps every successful page once if the next request fails', async () => {
    search.mockResolvedValueOnce(first).mockResolvedValueOnce(next).mockRejectedValueOnce(new Error('failed'));
    const result = await run(5);
    expect(search).toHaveBeenCalledTimes(3);
    expect(result).toBe('Result:\n' + first + '\n\n' + next + '\n\n[Warning: A later search request failed. Results may be incomplete. Retry the search.]');
  });

  test('distinguishes blank output from a confirmed no-match result', async () => {
    search.mockResolvedValueOnce(' ');
    expect(await run(2)).toContain('Result:\nERROR: SearchAll error: Empty response');
    search.mockResolvedValueOnce(first).mockResolvedValueOnce(' ');
    const result = await run(2);
    expect(result).toContain('example.py');
    expect(result).toContain('Warning: Empty search response');
    expect(search).toHaveBeenCalledTimes(3);
  });

  test('returns the original first-page error', async () => {
    search.mockRejectedValueOnce(new Error('invalid input'));
    expect(await run(2)).toContain('Result:\nERROR: SearchAll error: invalid input');
    expect(search).toHaveBeenCalledTimes(1);
  });

  test('the documented prefix check handles a failed scan before processing data', async () => {
    search.mockRejectedValueOnce(new Error('invalid input'));
    const plan = createExecutePlanTool({ cwd: process.cwd(), maxRetries: 0 });
    const result = await plan.execute({ code: `
      const data = searchAll("example");
      if (data.indexOf("ERROR:") === 0) return "retry";
      return "use data";
    ` });
    expect(result).toContain('Result:\nretry');
  });

  test('the DSL blocks a failed scan passed directly to LLM', async () => {
    search.mockRejectedValueOnce(new Error('invalid input'));
    const plan = createExecutePlanTool({ cwd: process.cwd(), maxRetries: 0 });
    const result = await plan.execute({ code: 'return LLM("Summarize", searchAll("example"));' });
    expect(delegate).not.toHaveBeenCalled();
    expect(result).toContain('ERROR: Previous tool call failed');
  });

  test('uses one session through hints, quoted statuses and final exhaustion', async () => {
    search.mockResolvedValueOnce(first).mockResolvedValueOnce(next).mockResolvedValueOnce(end);
    const result = await run(3);
    expect(search).toHaveBeenCalledTimes(3);
    const ids = search.mock.calls.map(([options]) => options.session);
    expect(ids[0]).toBeTruthy();
    expect(new Set(ids).size).toBe(1);
    expect(result).toContain('example.py');
    expect(result).toContain('more.py');
    expect(result).not.toContain('maximum page limit');
  });

  test.each(['No results found.', 'No matching code blocks found.', 'Matches skipped by search limits. No matching code blocks found within budget.', '✓ All results retrieved.', end])(
    'stops without a false limit warning on %j', async status => {
      search.mockResolvedValueOnce(status);
      const result = await run(1);
      expect(search).toHaveBeenCalledTimes(1);
      expect(result).not.toContain('maximum page limit');
    });

  test('does not inherit or consume the cursor of another scan in the same plan', async () => {
    const plan = createExecutePlanTool({ cwd: process.cwd(), sessionId: 'parent', maxRetries: 0 });
    search.mockResolvedValueOnce(first)
      .mockResolvedValueOnce(next).mockResolvedValueOnce(end)
      .mockResolvedValueOnce(next).mockResolvedValueOnce(end)
      .mockResolvedValueOnce(next);
    await plan.execute({ code: `
      const a = search("example");
      const b = searchAll("example");
      const c = searchAll("example");
      return search("example");
    ` });
    const ids = search.mock.calls.map(([options]) => options.session);
    expect(ids).toHaveLength(6);
    expect(ids[0]).toBe(ids[5]);
    expect(ids[1]).toBe(ids[2]);
    expect(ids[3]).toBe(ids[4]);
    expect(new Set(ids).size).toBe(3);
  });

  test('warns when the configured page limit stops pagination', async () => {
    search.mockResolvedValueOnce(first).mockResolvedValueOnce(next);
    const result = await run(1);
    expect(search).toHaveBeenCalledTimes(1);
    expect(result).toContain('example.py');
    expect(result).toContain('maximum page limit (1)');
  });
});
