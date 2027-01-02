import { fileURLToPath } from 'node:url';
import { beforeEach, expect, jest, test } from '@jest/globals';

const source = name => fileURLToPath(new URL(`../../src/${name}.js`, import.meta.url));
const search = jest.fn();
const query = jest.fn();
const extract = jest.fn();
const glob = jest.fn();
const delegate = jest.fn();
jest.unstable_mockModule(source('search'), () => ({ search, searchPage: jest.fn() }));
jest.unstable_mockModule(source('query'), () => ({ query }));
jest.unstable_mockModule(source('extract'), () => ({ extract }));
jest.unstable_mockModule('glob', () => ({ glob }));
jest.unstable_mockModule(source('delegate'), () => ({ delegate }));
const { createExecutePlanTool } = await import('../../src/tools/executePlan.js');

function run(code) {
  return createExecutePlanTool({ cwd: process.cwd(), maxRetries: 0 }).execute({ code });
}

beforeEach(() => {
  jest.resetAllMocks();
  delegate.mockResolvedValue('called');
});

test.each([
  ['search("example")', search, 'Search'],
  ['query("example")', query, 'Query'],
  ['extract("example.js")', extract, 'Extract'],
  ['listFiles("*.js")', glob, 'listFiles'],
])('%s signals a failed request to the plan and LLM guard', async (call, backend, label) => {
  backend.mockRejectedValue(new Error('failed'));
  const output = await run(`
    const data = ${call};
    if (data.indexOf("ERROR:") === 0) return data;
    return "use data";
  `);
  expect(output).toBe(`Result:\nERROR: ${label} error: failed`);
  expect(await run(`return LLM("Summarize", ${call});`)).toContain('ERROR: Previous tool call failed');
  expect(delegate).not.toHaveBeenCalled();
});

test('extract without a target signals an error before running the SDK', async () => {
  expect(await run('return extract({});')).toContain('Result:\nERROR: Extract error: no file path provided');
  expect(extract).not.toHaveBeenCalled();
});

test.each([
  ['search("example")', search, 'Search error: text in a document'],
  ['query("example")', query, 'Query error: text in a document'],
  ['extract("example.js")', extract, 'Extract error: text in a document'],
])('%s preserves retrieved text resembling an error', async (call, backend, text) => {
  backend.mockResolvedValue(text);
  expect(await run(`return ${call};`)).toBe('Result:\n' + text);
  expect(await run(`return LLM("Summarize", ${call});`)).toBe('Result:\ncalled');
  expect(delegate).toHaveBeenCalledTimes(1);
});

test('listFiles still returns a sorted array of paths', async () => {
  glob.mockResolvedValue(['z.js', 'a.js']);
  expect(await run('const files = listFiles("*.js"); return files.join(",");')).toBe('Result:\na.js,z.js');
});

test.each([
  ['folder with spaces/main.ts', ['folder with spaces/main.ts']],
  ['src/"folder, name/main.ts":1-5', ['src/folder, name/main.ts:1-5']],
  ['"folder with spaces/main.ts":1-5 "a,b.ts"#run', ['folder with spaces/main.ts:1-5', 'a,b.ts#run']],
])('plan extract preserves the requested paths in %s', async (targets, files) => {
  extract.mockResolvedValue('source');
  await run('return extract(' + JSON.stringify({ targets }) + ');');
  expect(extract).toHaveBeenCalledWith(expect.objectContaining({ files }));
});
