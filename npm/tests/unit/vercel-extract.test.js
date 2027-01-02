import { expect, jest, test } from '@jest/globals';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { extractSchema } from '../../src/tools/common.js';

const extract = jest.fn(async () => 'source');
jest.unstable_mockModule(fileURLToPath(new URL('../../src/extract.js', import.meta.url)), () => ({ extract }));
const { extractTool } = await import('../../src/tools/vercel.js');

test('Vercel accepts exact_lines and resolves each quoted search target once', async () => {
  const cwd = resolve('project');
  const tool = extractTool({ cwd });
  const targets = '"lib/task & queue.py:3-3" "lib/task & queue.py:8-94" "a,b.js:1-2"';
  const input = tool.inputSchema.parse({ targets, exact_lines: true });
  expect(extractSchema.shape).toHaveProperty('exact_lines');
  expect(tool.inputSchema.safeParse({ targets, exact_lines: 'true' }).success).toBe(false);
  await expect(tool.execute(input)).resolves.toBe('source');
  expect(extract).toHaveBeenLastCalledWith(expect.objectContaining({
    cwd, exactLines: true, allowTests: true,
    files: ['lib/task & queue.py:3-3', 'lib/task & queue.py:8-94', 'a,b.js:1-2']
      .map(target => resolve(cwd, target))
  }));
});

test.each([undefined, false])('ordinary extraction keeps block semantics with exact_lines=%s', async exact_lines => {
  const tool = extractTool();
  await tool.execute(tool.inputSchema.parse({ targets: 'file.js:3-3', exact_lines, allow_tests: false }));
  expect(extract.mock.lastCall[0].exactLines).toBeFalsy();
  expect(extract.mock.lastCall[0].allowTests).toBe(false);
});

test('exact_lines rejects unstructured content before creating a temporary file', async () => {
  extract.mockClear();
  const tool = extractTool();
  const input = tool.inputSchema.parse({ exact_lines: true, input_content: 'file.js:3-3' });
  const response = await tool.execute(input);
  expect(response).toContain('<error type="parameter_error" recoverable="true">');
  expect(response).toContain('exact_lines requires explicit targets');
  expect(response).toContain('file:start-end');
  expect(extract).not.toHaveBeenCalled();
});

test.each([
  { targets: '   ' },
  { targets: 'a.js:1-2', input_content: '' },
  {}
])('exact_lines requires explicit selectors only: %j', async params => {
  extract.mockClear();
  const tool = extractTool();
  const input = tool.inputSchema.parse({ ...params, exact_lines: true });
  await expect(tool.execute(input)).resolves.toContain('exact_lines requires explicit targets');
  expect(extract).not.toHaveBeenCalled();
});

test('passes native line errors back to the caller without an expanded retry', async () => {
  extract.mockClear();
  extract.mockRejectedValueOnce(new Error('Target extends past end of file'));
  const tool = extractTool();
  const input = tool.inputSchema.parse({ targets: 'a.js:1-42', exact_lines: true });
  await expect(tool.execute(input)).resolves.toContain('past end of file');
  expect(extract).toHaveBeenCalledTimes(1);
});

test('exact read does not redirect an absent target to a different workspace', async () => {
  const cwd = resolve('absent-workspace');
  const alternate = resolve('src');
  const tool = extractTool({ cwd, allowedFolders: [alternate] });
  const targets = 'extract.js:3-3';
  await tool.execute({ targets, exact_lines: true });
  expect(extract.mock.lastCall[0].files).toEqual([resolve(cwd, targets)]);
  await tool.execute({ targets });
  expect(extract.mock.lastCall[0].files).toEqual([resolve(alternate, targets)]);
});

test('single-quoted ranges preserve commas and spaces', async () => {
  const cwd = resolve('project');
  const tool = extractTool({ cwd });
  await tool.execute({ targets: "'a b,c.js:1-2'", exact_lines: true });
  expect(extract.mock.lastCall[0].files).toEqual([resolve(cwd, 'a b,c.js:1-2')]);
});
