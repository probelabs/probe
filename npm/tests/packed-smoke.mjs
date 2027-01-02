// Run from a fresh consumer outside the checkout. Check postinstall before
// running Probe so a download fallback cannot hide a broken package.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { accessSync, constants, createReadStream, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';

const bin = 'node_modules/@probelabs/probe/bin';
const installed = `${bin}/${process.platform === 'win32' ? 'probe.exe' : 'probe-binary'}`;
async function sha(path) {
  const hash = createHash('sha256');
  for await (const chunk of createReadStream(path)) hash.update(chunk);
  return hash.digest('hex');
}
accessSync(installed, constants.X_OK);
assert.equal(await sha(installed), await sha(process.argv[2]), 'Installed binary does not match this build');

const code = 'export function marigold() { return "bloom"; }';
writeFileSync('sample.ts', code + '\n');
const check = reply => assert.equal(reply.results[0].code.trim(), code);
const cli = `${bin}/probe`;
check(JSON.parse(execFileSync(process.execPath, [cli, 'extract', 'sample.ts:1', '--format', 'json'])));

const require = createRequire(import.meta.url);
for (const sdk of [await import('@probelabs/probe'), require('@probelabs/probe')]) {
  // Extra keys on a reused settings object must not redirect a positional
  // request or silently change its declared text response to an object.
  const options = Object.freeze({ maxResults: 1, contextLines: 0, cwd: 'missing', json: true });
  assert.match(await sdk.search('marigold', 'sample.ts', options), /bloom/);
  assert.match(await sdk.query('marigold', 'sample.ts', options), /sample\.ts:1/);
  assert.match(await sdk.extract(['sample.ts:1'], '.', options), /bloom/);
  check(await sdk.extract(['sample.ts:1'], '.', { format: 'json' }));
  check(await sdk.search({ path: 'sample.ts', query: 'marigold', format: 'json' }));
  check(await sdk.extract({ files: ['sample.ts:1'], format: 'json' }));
  const query = await sdk.query({ path: 'sample.ts', pattern: 'marigold', language: 'typescript', json: true });
  assert.equal(query.results[0].content, 'marigold');
}

const client = new Client({ name: 'packed-smoke', version: '1' });
try {
  await client.connect(new StdioClientTransport({ command: process.execPath, args: [cli, 'mcp'], env: { DO_NOT_TRACK: '1' } }));
  const reply = await client.callTool({
    name: 'extract_code',
    arguments: { path: process.cwd(), files: ['sample.ts:1'], format: 'json' }
  });
  assert(!reply.isError);
  check(JSON.parse(reply.content[0].text));
} finally {
  await client.close();
}
console.log('Verified packed binary, CLI, ESM, CommonJS and MCP');
