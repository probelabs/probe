import { expect, jest, test } from '@jest/globals';
import { readFileSync } from 'node:fs';
import { createContext, SourceTextModule, SyntheticModule } from 'node:vm';
import ts from 'typescript';

// Load the actual TypeScript entry point without a build, stdio listener or native CLI.
const extract = jest.fn();
const handlers = new Map();
const mocks = {
  '../index.js': { extract, search: jest.fn(), grep: jest.fn() },
  'dotenv': { config() {} },
  '@modelcontextprotocol/sdk/server/index.js': {
    Server: class {
      setRequestHandler(schema, handler) { handlers.set(schema, handler); }
      async connect() {}
    }
  },
  '@modelcontextprotocol/sdk/server/stdio.js': { StdioServerTransport: class {} },
  '@modelcontextprotocol/sdk/types.js': {
    CallToolRequestSchema: 'call', ListToolsRequestSchema: 'list', ErrorCode: {}, McpError: Error
  }
};
const url = new URL('../../src/mcp/index.ts', import.meta.url);
const { outputText } = ts.transpileModule(readFileSync(url, 'utf8'), {
  compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2020 }
});
const context = createContext({ process: { argv: [], env: {}, on() {} }, console: { error() {} } });
const entry = new SourceTextModule(outputText, {
  context, initializeImportMeta(meta) { meta.url = url.href; }
});
await entry.link(async id => {
  const exports = mocks[id] ?? await import(id);
  return new SyntheticModule(Object.keys(exports), function () {
    for (const [name, value] of Object.entries(exports)) this.setExport(name, value);
  }, { context });
});
await entry.evaluate();

const code = 'print("Extract results: keep this line")';
const files = ['order details.py#subtotal'];
const call = (format, name = 'extract_code') => handlers.get('call')({
  params: { name, arguments: { path: 'project root', files, ...(format && { format }) } }
});

test('extract_code advertises the supported formats and default', async () => {
  const { tools } = await handlers.get('list')();
  const { inputSchema } = tools.find(tool => tool.name === 'extract_code');
  expect(inputSchema.properties.allowTests.default).toBe(true);
  expect(inputSchema.properties.contextLines.default).toBe(0);
  expect(inputSchema.properties).not.toHaveProperty('exact_lines');
  expect(inputSchema.properties).not.toHaveProperty('bounded_lines');
  for (const field of ['exactLines', 'boundedLines']) {
    expect(inputSchema.properties[field].type).toBe('boolean');
    expect(inputSchema.properties[field]).not.toHaveProperty('default');
  }
  expect(inputSchema.properties.format).toMatchObject({
    default: 'xml', enum: expect.arrayContaining(['markdown', 'plain', 'json', 'xml']),
    description: expect.stringMatching(/xml.*footer.*json/i)
  });
});

test.each([undefined, 'plain', 'markdown', 'json'])('extract_code preserves %s output', async format => {
  const result = format === 'json' ? { results: [{ code }] } : code + '\nToken Usage:\n';
  extract.mockResolvedValueOnce(result);
  const response = await call(format);
  expect(extract).toHaveBeenLastCalledWith(expect.objectContaining({
    files, cwd: 'project root', format: format ?? 'xml', suppressNativeDebug: true
  }));
  const options = extract.mock.calls.at(-1)[0];
  expect(options).not.toHaveProperty('exactLines');
  expect(options).not.toHaveProperty('boundedLines');
  expect(response.isError).toBeFalsy();
  expect(response.content).toEqual([{ type: 'text', text: format === 'json' ? JSON.stringify(result) : result }]);
});

test.each(['extract_code', 'extract'])('%s preserves legacy XML text and its usage footer', async name => {
  const text = `<probe_results><result><code><![CDATA[${code}]]></code></result></probe_results>\n\nToken Usage:\n  Request tokens: 4\n`;
  extract.mockResolvedValueOnce(text);
  const response = await call('xml', name);
  expect(extract).toHaveBeenLastCalledWith(expect.objectContaining({
    files, cwd: 'project root', format: 'xml', suppressNativeDebug: true
  }));
  expect(response.isError).toBeFalsy();
  expect(response.content).toEqual([{ type: 'text', text }]);
});

test('extract_code rejects non-JSON SDK output for JSON requests', async () => {
  extract.mockResolvedValueOnce('invalid JSON fallback');
  expect((await call('json')).isError).toBe(true);
});

test('extract_code marks SDK exceptions as tool failures', async () => {
  extract.mockRejectedValueOnce(new Error('extraction failed'));
  expect((await call('plain')).isError).toBe(true);
});

test.each(['extract_code', 'extract'])('%s passes explicit test and context options, including false', async name => {
  extract.mockResolvedValue('ok');
  for (const [options, expected] of [
    [{}, { allowTests: true, contextLines: 0 }],
    [{ allowTests: true, contextLines: 2 }, { allowTests: true, contextLines: 2 }],
    [{ allowTests: false, contextLines: 0 }, { allowTests: false, contextLines: 0 }],
  ]) {
    await handlers.get('call')({ params: { name, arguments: { path: 'project root', files, ...options } } });
    expect(extract).toHaveBeenLastCalledWith(expect.objectContaining({ format: 'xml', ...expected }));
  }
});

const ranges = ['order details.py:1-501', 'lib.py:77-77'];
const readRanges = (args, name = 'extract_code') => handlers.get('call')({
  params: { name, arguments: { path: 'project root', files: ranges, timeout: 3, ...args } }
});

test.each(['extract_code', 'extract'])('%s forwards literal ranges without changing the selectors or XML defaults', async name => {
  extract.mockResolvedValue('ok');
  for (const [args, expected] of [
    [{ exactLines: true }, { exactLines: true }],
    [{ exact_lines: true }, { exactLines: true }],
    [{ exactLines: true, exact_lines: true }, { exactLines: true }],
    [{ bounded_lines: true }, { boundedLines: true }],
    [{ boundedLines: true, contextLines: 0 }, { boundedLines: true }],
    [{ exact_lines: false, boundedLines: false }, { exactLines: false, boundedLines: false }],
  ]) {
    const response = await readRanges(args, name);
    expect(response.isError).toBeFalsy();
    const options = extract.mock.calls.at(-1)[0];
    expect(options).toMatchObject({
      cwd: 'project root', files: ranges, contextLines: 0, format: 'xml', timeout: 3, ...expected
    });
    expect(options).not.toHaveProperty('exact_lines');
    expect(options).not.toHaveProperty('bounded_lines');
    for (const flag of ['exactLines', 'boundedLines']) {
      if (!(flag in expected)) expect(options).not.toHaveProperty(flag);
    }
  }
});

test.each([
  [{ boundedLines: true, bounded_lines: false }, 'bounded_lines'],
  [{ exactLines: true, bounded_lines: true }, 'boundedLines'],
  [{ exactLines: true, exact_lines: false }, 'exact_lines'],
  [{ exactLines: false, exact_lines: true }, 'exact_lines'],
  [{ exactLines: true, boundedLines: true }, 'boundedLines'],
  [{ exact_lines: true, boundedLines: true }, 'boundedLines'],
  [{ exactLines: true, contextLines: 1 }, 'contextLines'],
  [{ boundedLines: true, contextLines: 1 }, 'contextLines'],
])('extract_code rejects conflicting options %j before extraction', async (args, field) => {
  extract.mockClear();
  const response = await readRanges(args);
  expect(response.isError).toBe(true);
  expect(response.content[0].text).toContain(field);
  expect(extract).not.toHaveBeenCalled();
});

test('extract forwards a deadline and surfaces the original error for a known tool', async () => {
  extract.mockRejectedValueOnce(new Error('Extract timed out after 1s'));
  const response = await handlers.get('call')({
    params: { name: 'extract_code', arguments: { path: 'project root', files, timeout: 1 } }
  });
  expect(extract).toHaveBeenLastCalledWith(expect.objectContaining({ timeout: 1 }));
  expect(response.isError).toBe(true);
  expect(response.content[0].text).toContain('Extract timed out after 1s');
  expect(response.content[0].text).not.toContain('MethodNotFound');
});

test('direct search advertises session pagination and forwards explicit budgets', async () => {
  const { tools } = await handlers.get('list')();
  const properties = name => tools.find(t => t.name === name).inputSchema.properties;
  expect(properties('extract_code')).not.toHaveProperty('noGitignore');
  const schema = properties('search_code');
  expect(schema).not.toHaveProperty('nextPage');
  expect(schema.session.description).toContain('next page');
  expect(schema.maxTokens).toMatchObject({ default: 8000, minimum: 1 });
  expect(schema.maxResults).toMatchObject({ default: 20, minimum: 0 });

  const search = mocks['../index.js'].search.mockResolvedValue('ok');
  for (const [args, expected] of [
    [{}, { session: 'new', maxTokens: 8000, maxResults: 20 }],
    [{ session: '1234', maxTokens: 20000, maxResults: 0 }, { session: '1234', maxTokens: 20000, maxResults: 0 }]
  ]) {
    const result = await handlers.get('call')({
      params: { name: 'search_code', arguments: { path: '.', query: 'apple', ...args } }
    });
    expect(result.isError).toBeFalsy();
    expect(search).toHaveBeenLastCalledWith(expect.objectContaining(expected));
  }
});

test.each([
  ['maxTokens', 0], ['maxTokens', 0.5], ['maxResults', -1], ['maxResults', '5']
])('direct search rejects invalid %s (%p) before launch', async (field, value) => {
  const search = mocks['../index.js'].search.mockClear();
  const result = await handlers.get('call')({
    params: { name: 'search_code', arguments: { path: '.', query: 'apple', [field]: value } }
  });
  expect(result.isError).toBe(true);
  expect(result.content[0].text).toContain(field);
  expect(result.content[0].text).not.toContain('MethodNotFound');
  expect(search).not.toHaveBeenCalled();
});
