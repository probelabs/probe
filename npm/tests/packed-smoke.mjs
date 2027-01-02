// Run from a fresh consumer outside the checkout. Check postinstall before
// running Probe so a download fallback cannot hide a broken package.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { accessSync, constants, createReadStream, writeFileSync } from 'node:fs';
import { basename } from 'node:path';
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

// A one-line function cannot distinguish expansion from a literal read.
// Keep sample.ts as a matching file outside the requested search roots.
const roots = ["owner's file.ts", 'second.ts'];
const body = 'export function marigold() {\n  const value = 17;\n  return value;\n}';
for (const file of roots) writeFileSync(file, body + '\n');
const target = roots[0] + ':3-3';
function checkExact(reply) {
  assert.deepEqual(reply.results[0].lines, [3, 3]);
  assert.equal(reply.results[0].code.trim(), 'return value;');
}
checkExact(JSON.parse(execFileSync(process.execPath, [cli, 'extract', target, '--exact-lines', '--format', 'json'])));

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

  const scoped = await sdk.search({ path: roots, query: 'marigold', format: 'json' });
  assert.deepEqual(scoped.results.map(hit => basename(hit.file)).sort(), roots);
  const normal = await sdk.extract([target], '.', { format: 'json' });
  assert.equal(normal.results[0].code.trim(), body);
  checkExact(await sdk.extract([target], '.', { exactLines: true, format: 'json' }));
  const bounded = await sdk.extract({ files: [roots[0] + ':3-501'], boundedLines: true, format: 'json' });
  assert.deepEqual(bounded.results[0].lines, [3, 4]);
  assert.equal(bounded.results[0].eof, true);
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
  const exact = await client.callTool({
    name: 'extract_code',
    arguments: { path: process.cwd(), files: [target], exact_lines: true, format: 'json' }
  });
  assert(!exact.isError);
  checkExact(JSON.parse(exact.content[0].text));
} finally {
  await client.close();
}
console.log('Verified packed binary, CLI, ESM, CommonJS and MCP');
