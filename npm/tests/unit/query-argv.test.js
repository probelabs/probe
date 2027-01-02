import { fileURLToPath } from 'node:url';
import { jest, expect, test } from '@jest/globals';
import { promisify } from 'node:util';
import * as utils from '../../src/utils.js';

const binary = 'Probe tools (local)/probe';
const run = jest.fn();
const execFile = Object.assign(jest.fn(), { [promisify.custom]: run });

jest.unstable_mockModule('child_process', () => ({
  execFile,
  exec: () => { throw new Error('Unexpected shell launch'); }
}));
jest.unstable_mockModule(fileURLToPath(new URL('../../src/utils.js', import.meta.url)), () => ({
  ...utils,
  getBinaryPath: async () => binary,
  getCleanEnv: () => ({ LANG: 'C' })
}));
const { query } = await import('../../src/query.js');

test('query preserves literal flags and positionals in a relocated package', async () => {
  const options = Object.freeze({
    language: 'javascript', ignore: ['my files/*.js', '-vendor/**'],
    format: 'json', pattern: "-call($A, 'two words')", path: '-project files'
  });
  run.mockResolvedValueOnce({ stdout: '{"results":[]}', stderr: '' });
  await expect(query(options)).resolves.toEqual({ results: [] });
  expect(run).toHaveBeenCalledWith(binary, [
    'query', '--language', 'javascript', '--format', 'json',
    '--ignore=my files/*.js', '--ignore=-vendor/**', '--', options.pattern, options.path
  ], { cwd: expect.any(String), env: { LANG: 'C' } });
});

test('query propagates a failed child and keeps its diagnostic', async () => {
  run.mockRejectedValueOnce(new Error('unknown query language'));
  await expect(query({ path: '.', pattern: 'call($A)' })).rejects.toThrow('unknown query language');
});

test.each([
  { pattern: 123 }, { pattern: ['two'] }, { path: {} }, { path: ['.'] },
  { ignore: [''] }, { ignore: [false] }
])('invalid query inputs do not reach the CLI (%j)', async invalid => {
  run.mockClear();
  await expect(query({ path: '.', pattern: 'call($A)', ...invalid })).rejects.toThrow();
  expect(run).not.toHaveBeenCalled();
});
