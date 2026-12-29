import { spawnSync } from 'node:child_process';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';

const probe = fileURLToPath(new URL('../../bin/probe', import.meta.url));
let directory;

beforeAll(async () => {
  directory = await mkdtemp(join(tmpdir(), 'probe-mcp-limits-'));
  for (let i = 0; i < 5; i++) {
    await writeFile(join(directory, `sample${i}.js`),
      `export function sample${i}() { return "budgetmarker"; }\n`);
  }
});

afterAll(() => rm(directory, { recursive: true, force: true }));

async function connect(args = [], env = {}) {
  const client = new Client({ name: 'search-limits-test', version: '1.0' });
  await client.connect(new StdioClientTransport({
    command: process.execPath,
    args: [probe, 'mcp', ...args],
    cwd: directory,
    env: { PROBE_PATH: process.env.PROBE_PATH, ...env },
    stderr: 'ignore',
  }));
  return client;
}

async function search(client, options = {}) {
  return client.callTool({
    name: 'search_code',
    arguments: { path: directory, query: 'budgetmarker', ...options },
  });
}

function expectLimits(result, results, tokens, files = Math.min(results, 5)) {
  expect(result.isError).toBeFalsy();
  const text = result.content[0].text;
  expect(text).toContain(`<max_results>${results}</max_results>`);
  expect(text).toContain(`<max_tokens>${tokens}</max_tokens>`);
  const used = Number(text.match(/<total_tokens>(\d+)<\/total_tokens>/)?.[1]);
  expect(used).toBeGreaterThan(0);
  expect(used).toBeLessThanOrEqual(tokens);
  expect(text.match(/<file path=/g)).toHaveLength(files);
  return used;
}

test.each([
  [[], {}, 20, 8000],
  [[], { PROBE_MAX_RESULTS: '2', PROBE_MAX_TOKENS: '1000' }, 2, 1000],
  [['--max-results', '1'], { PROBE_MAX_RESULTS: '4', PROBE_MAX_TOKENS: '900' }, 1, 900],
  [['--max-tokens', '750', '--max-results', '3'], { PROBE_MAX_TOKENS: '2000' }, 3, 750],
])('search_code uses server limits from %j and %j', async (args, env, results, tokens) => {
  const client = await connect(args, env);
  try {
    expectLimits(await search(client), results, tokens);
  } finally {
    await client.close();
  }
});

test('search_code can lower but not raise server limits for a single call', async () => {
  const client = await connect(['--max-results', '2', '--max-tokens', '1000']);
  try {
    const { tools } = await client.listTools();
    const { properties } = tools.find(tool => tool.name === 'search_code').inputSchema;
    expect(properties.maxResults.type).toBe('integer');
    expect(properties.maxTokens.type).toBe('integer');
    const oneFile = expectLimits(await search(client, { maxResults: 1, maxTokens: 500 }), 1, 500);
    expectLimits(await search(client, { maxTokens: oneFile }), 2, oneFile, 1);
    expectLimits(await search(client, { maxResults: 3, maxTokens: 1500 }), 2, 1000);
    expect((await search(client, { maxResults: 0 })).isError).toBe(true);
    expect((await search(client, { maxTokens: '500' })).isError).toBe(true);
    expectLimits(await search(client), 2, 1000);
  } finally {
    await client.close();
  }
});

test.each([
  [['--max-token', '10'], {}, '--max-token'],
  [['--format', '-Z'], {}, '--format'],
  [['--timeout', '-Z'], {}, '--timeout'],
  [['-t', '-h'], {}, '-t'],
  [['--max-results'], {}, '--max-results'],
  [['--max-tokens', '1000x'], {}, '--max-tokens'],
  [['--max-results', '0'], {}, '--max-results'],
  [[], { PROBE_MAX_TOKENS: '1.5' }, 'PROBE_MAX_TOKENS'],
])('rejects invalid startup options %j %j on stderr', (args, env, name) => {
  const result = spawnSync(process.execPath, [probe, 'mcp', ...args], {
    cwd: directory, env: { ...process.env, ...env }, encoding: 'utf8', timeout: 8000,
  });
  expect(result.status).toBe(1);
  expect(result.stderr).toContain(name);
  expect(result.stderr).not.toContain('Probe MCP server running');
  expect(result.stdout).toBe('');
});
