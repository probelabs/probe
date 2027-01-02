import { fileURLToPath } from 'node:url';
import { beforeEach, describe, expect, jest, test } from '@jest/globals';
import { EventEmitter } from 'node:events';
import { resolve } from 'node:path';

// Keep both schema boundaries and the Vercel adapter real. Stop at the SDK call.
const extract = jest.fn().mockResolvedValue('source');
jest.unstable_mockModule(fileURLToPath(new URL('../../src/extract.js', import.meta.url)), () => ({ extract }));
const { ProbeAgent } = await import('../../src/agent/ProbeAgent.js');
const { generateSandboxGlobals } = await import('../../src/agent/dsl/environment.js');
const { extractTool } = await import('../../src/tools/vercel.js');

const cwd = process.cwd();
const targets = '"task, queue.js:5-9", "task, queue.js:13-24"';
const file = resolve(cwd, 'task, queue.js');
const files = [`${file}:5-9`, `${file}:13-24`];

function tools() {
  // Build the actual provider-facing tools without starting a model or session.
  const agent = Object.assign(Object.create(ProbeAgent.prototype), {
    cwd,
    toolImplementations: { extract: extractTool({ cwd }) },
    events: new EventEmitter(),
    tokenCounter: { countTokens: () => 1 },
    _recordToolResultTelemetry: jest.fn(),
    _observe: jest.fn()
  });
  const native = agent._buildNativeTools({}).extract;
  const dsl = generateSandboxGlobals({ toolImplementations: agent.toolImplementations });
  return {
    agent: args => native.execute(native.inputSchema.parse(args)),
    dsl: dsl.extract
  };
}

beforeEach(() => { extract.mockClear(); });

describe.each(['agent', 'dsl'])('%s extract', client => {
  test.each([
    ['exact_lines', 'exactLines', 'boundedLines'],
    ['bounded_lines', 'boundedLines', 'exactLines']
  ])('preserves %s from a search handoff', async (flag, enabled, other) => {
    const read = tools()[client];
    await expect(read({ targets, [flag]: true })).resolves.toBe('source');
    expect(extract).toHaveBeenCalledTimes(1);
    const [options] = extract.mock.calls[0];
    expect(options).toMatchObject({ files, [enabled]: true });
    expect(options[other]).not.toBe(true);
  });

  test('ordinary ranges still request syntax blocks', async () => {
    await expect(tools()[client]({ targets })).resolves.toBe('source');
    const [options] = extract.mock.calls[0];
    expect(options.files).toEqual(files);
    expect(options.exactLines).not.toBe(true);
    expect(options.boundedLines).not.toBe(true);
  });
});

test('adding range flags preserves the positional DSL allow_tests argument', async () => {
  await expect(tools().dsl(targets, undefined, false)).resolves.toBe('source');
  expect(extract).toHaveBeenCalledWith(expect.objectContaining({ files, allowTests: false }));
});

test.each([
  ['exact_lines', 'exactLines'],
  ['bounded_lines', 'boundedLines']
])('plan and LangChain both forward %s with separate quoted selectors', async (flag, option) => {
  const { createExtractTool } = await import('../../src/tools/langchain.js');
  const { createExecutePlanTool } = await import('../../src/tools/executePlan.js');
  const input = { targets, [flag]: true };
  const lang = createExtractTool({ cwd });
  await lang.func(lang.schema.parse(input));
  const plan = createExecutePlanTool({ cwd, maxRetries: 0 });
  await plan.execute({ code: 'return extract(' + JSON.stringify(input) + ');' });
  expect(extract).toHaveBeenCalledTimes(2);
  for (const [options] of extract.mock.calls) {
    expect(options.files).toEqual(['task, queue.js:5-9', 'task, queue.js:13-24']);
    expect(options[option]).toBe(true);
  }
});

describe.each(['agent', 'dsl'])('%s literal target names', client => {
  test('preserves an apostrophe inside the file name', async () => {
    await tools()[client]({ targets: "s'rc/file.ts:1-2", exact_lines: true });
    expect(extract.mock.calls[0][0].files).toEqual([resolve(cwd, "s'rc/file.ts") + ':1-2']);
  });

  test('rejects an empty second target before any read', async () => {
    const reply = await tools()[client]({ targets: 'file.ts:1-2 ""', bounded_lines: true });
    expect(reply).toContain('file:start-end');
    expect(extract).not.toHaveBeenCalled();
  });
});
