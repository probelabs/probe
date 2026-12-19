import { pathToFileURL } from 'node:url';
import { beforeEach, afterEach, describe, expect, test } from '@jest/globals';
import { readdir, mkdtemp, mkdir, rm, writeFile, symlink } from 'node:fs/promises';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { ProbeAgent } from '../../../src/agent/ProbeAgent.js';
import { compactMessages } from '../../../src/agent/contextCompactor.js';
import { buildSkillBundle, BundleRegistry } from '../../../src/agent/skills/bundle.js';

let root, options, file;
const agent = (extra = {}) =>
  new ProbeAgent({
    path: root,
    allowedTools: ['listSkills', 'useSkill'],
    skillBundle: options,
    ...extra
  });
beforeEach(async () => {
  root = await mkdtemp(join(tmpdir(), 'probe-skills-'));
  for (const name of ['prepare', 'inspect', 'publish']) {
    const dir = join(root, 'sample', 'skills', name);
    await mkdir(join(dir, 'references'), { recursive: true });
    await writeFile(
      join(dir, 'SKILL.md'),
      [
        '---',
        'name: ' + name,
        'description: ' + 'A'.repeat(520),
        'disable-model-invocation: ' + (name !== 'inspect'),
        '---',
        'rules for ' + name
      ].join('\n')
    );
    await writeFile(join(dir, 'references', 'guide.md'), 'guide for ' + name);
  }
  file = join(root, 'sample/skills/prepare/references/guide.md');
  const { index, sha256 } = await buildSkillBundle(root, { plugins: true });
  await writeFile(join(root, 'skills.lock.json'), index);
  options = { root, sha256, activate: 'sample:prepare' };
});
afterEach(() => rm(root, { recursive: true, force: true }));

describe('pinned plugin skills', () => {
  test('only the entry skill enters the system prefix and survives compaction', async () => {
    const a = agent();
    const system = await a.getSystemMessage();
    expect(system).toContain('rules for prepare');
    expect(system).not.toContain('rules for inspect');
    expect(system).not.toContain('rules for publish');
    expect(system).not.toContain('guide for prepare');
    expect(await a.clone().getSystemMessage()).toContain('rules for prepare');
    const history = [{ role: 'system', content: system }];
    for (let i = 0; i < 5; i++)
      history.push({ role: 'user', content: 'question' }, { role: 'assistant', content: 'answer' });
    expect(compactMessages(history)[0].content).toBe(system);
    const withGuide = agent({ skillBundle: { ...options, resources: ['references/guide.md'] } });
    expect(await withGuide.getSystemMessage()).toContain('guide for prepare');
  });
  test('model sees automatic skills only and can read resources on demand', async () => {
    const a = agent();
    const { useSkill, listSkills } = a.toolImplementations;
    const { skills } = await listSkills.execute({});
    expect(skills.map((s) => s.name)).toEqual(['inspect']);
    expect(a._getSkillsRegistry().getSkill('prepare').description.length).toBe(520);
    await expect(useSkill.execute({ name: 'publish' })).rejects.toThrow();
    await expect(useSkill.execute({ name: 'inspect', resource: 'references/guide.md' })).rejects.toThrow();
    expect((await useSkill.execute({ name: 'sample:inspect' })).instructions).toContain('rules for inspect');
    expect((await useSkill.execute({ name: 'prepare', resource: 'references/guide.md' })).content).toBe(
      'guide for prepare'
    );
    await expect(useSkill.execute({ name: 'prepare', resource: '../SKILL.md' })).rejects.toThrow();
    expect((await useSkill.execute({ name: 'prepare' })).instructions).toBeUndefined();
  });
  test('subagents can select an automatic role, never an explicit one or a denied skill', async () => {
    const registry = new BundleRegistry(options);
    expect((await registry.forDelegate('sample:inspect', options)).activate).toBe('inspect');
    await expect(registry.forDelegate('prepare', options)).rejects.toThrow();
    const limited = new BundleRegistry({ ...options, allow: ['prepare'] });
    await expect(limited.forDelegate('inspect', options)).rejects.toThrow();
  });
  test('deny overrides tools and untrusted workspace discovery', async () => {
    const a = agent({ allowedTools: [] });
    expect(a.toolImplementations.useSkill).toBeUndefined();
    expect(a.toolImplementations.listSkills).toBeUndefined();
    await expect(
      agent({ skillBundle: { ...options, allow: ['inspect'] } }).getSystemMessage()
    ).rejects.toThrow('not permitted');
    expect(() => agent({ disableSkills: true })).toThrow();
  });
  test('check the index and individual files and reject replaced directories', async () => {
    const registry = new BundleRegistry(options);
    await registry.loadSkills();
    await writeFile(file, 'altered');
    await expect(registry.read(registry.getSkill('prepare'), 'references/guide.md')).rejects.toThrow(
      'digest'
    );
    await rm(join(file, '..'), { recursive: true });
    await symlink(root, join(file, '..'));
    await expect(registry.read(registry.getSkill('prepare'), 'references/guide.md')).rejects.toThrow(
      'directory'
    );
    await writeFile(join(root, 'skills.lock.json'), '{}');
    await expect(agent().getSystemMessage()).rejects.toThrow('digest');
  });
});

test('legacy directory discovery also respects explicit-only frontmatter', async () => {
  const a = new ProbeAgent({ path: root, allowSkills: true, skillDirs: ['sample/skills'] });
  const system = await a.getSystemMessage();
  expect(system).toContain('<name>inspect</name>');
  expect(system).not.toContain('<name>prepare</name>');
  await expect(a.toolImplementations.useSkill.execute({ name: 'prepare' })).rejects.toThrow();
});

test('inventory compiled into the lock can narrow, never widen, invocation policy', async () => {
  const capabilities = ['prepare', 'inspect', 'publish'].map((id) => ({
    plugin: 'sample',
    id,
    invocation: id === 'inspect' ? 'explicit' : 'automatic'
  }));
  const { index } = await buildSkillBundle(root, { plugins: true, capabilities });
  expect(JSON.parse(index).skills.every((s) => s.explicit)).toBe(true);
  await expect(
    buildSkillBundle(root, { plugins: true, capabilities: capabilities.slice(1) })
  ).rejects.toThrow();
  capabilities[0].dependencies = ['unknown'];
  await expect(buildSkillBundle(root, { plugins: true, capabilities })).rejects.toThrow();
});

test('catalogue discovery is lazy, and mutated skill content fails activation', async () => {
  const a = agent({ skillBundle: { ...options, activate: undefined } });
  await writeFile(join(root, 'sample/skills/inspect/SKILL.md'), 'replaced');
  const prefix = await a.getSystemMessage();
  expect(prefix).toContain('inspect');
  expect(prefix).not.toContain('rules for inspect');
  await expect(a.toolImplementations.useSkill.execute({ name: 'inspect' })).rejects.toThrow('digest');
});

test('bound permissions cannot be expanded through tool aliases or ambient MCP discovery', () => {
  const saved = process.env.ENABLE_MCP;
  process.env.ENABLE_MCP = '1';
  try {
    const a = agent({ allowedTools: ['search'] });
    expect(a._isMcpToolAllowed('search')).toBe(false);
    expect(a.enableMcp).toBe(false);
    expect(a.searchDelegate).toBe(false);
  } finally {
    if (saved === undefined) delete process.env.ENABLE_MCP;
    else process.env.ENABLE_MCP = saved;
  }
});

describe('skill and plugin selection', () => {
  async function addSkill(dir, name) {
    const folder = join(root, dir, 'skills', name);
    await mkdir(folder, { recursive: true });
    await writeFile(
      join(folder, 'SKILL.md'),
      '---\nname: ' + name + '\ndescription: Sample\n---\nbody ' + name
    );
  }
  test('whole plugins honor grants and explicit-only flags', async () => {
    await addSkill('sample', 'other');
    const { index, sha256 } = await buildSkillBundle(root, { plugins: true });
    await writeFile(join(root, 'skills.lock.json'), index);
    const all = { root, sha256, plugins: ['sample'] };
    expect(await ProbeAgent.resolveSkillCatalog(all)).toEqual(['inspect', 'other']);
    expect(await ProbeAgent.resolveSkillCatalog({ ...all, allow: ['inspect', 'publish'] })).toEqual([
      'inspect'
    ]);
    const subset = { ...all, plugins: [{ name: 'sample', skills: ['inspect'] }] };
    const registry = new BundleRegistry(subset);
    await expect(registry.forDelegate('other', subset)).rejects.toThrow();
    const role = await registry.forDelegate('inspect', subset);
    expect(await ProbeAgent.resolveSkillCatalog(role)).toEqual(['inspect']);
    expect(role.plugins).toBeUndefined();
    await expect(ProbeAgent.resolveSkillCatalog({ ...subset, allow: ['other'] })).rejects.toThrow();
  });

  test('plain skill directories work independently and alongside plugins', async () => {
    await addSkill('', 'solo');
    await addSkill('', 'second');
    for (const plugins of [false, true]) {
      const { index, sha256 } = await buildSkillBundle(root, { plugins });
      await writeFile(join(root, 'skills.lock.json'), index);
      const bundle = { root, sha256, skills: ['solo'] };
      if (plugins) bundle.plugins = [{ name: 'sample', skills: ['inspect'] }];
      expect(await ProbeAgent.resolveSkillCatalog(bundle)).toEqual(plugins ? ['inspect', 'solo'] : ['solo']);
      const { useSkill } = agent({ skillBundle: bundle }).toolImplementations;
      expect((await useSkill.execute({ name: 'solo' })).instructions).toContain('body solo');
      await expect(useSkill.execute({ name: 'second' })).rejects.toThrow();
      await expect(
        ProbeAgent.resolveSkillCatalog({
          root,
          sha256,
          plugins: [{ name: 'sample', skills: ['solo'] }]
        })
      ).rejects.toThrow();
    }
  });

  test('rejects unknown names, empty lists, duplicate plugins and explicit discovery', async () => {
    for (const selection of [
      { skills: [] },
      { skills: ['prepare'] },
      { skills: ['missing'] },
      { plugins: [] },
      { plugins: ['missing'] },
      { plugins: ['sample', 'sample'] },
      { plugins: [{ name: 'sample', skills: [] }] },
      { plugins: [{ name: 'sample' }] },
      { plugins: [{ name: 'sample', skills: ['publish'] }] }
    ])
      await expect(ProbeAgent.resolveSkillCatalog({ ...options, ...selection })).rejects.toThrow();
  });
});

test('Claude skill MCP exposes only granted readers with per-run authentication', async () => {
  const { BuiltInMCPServer } = await import('../../../src/agent/mcp/built-in-server.js');
  const a = agent({ allowedTools: ['useSkill', 'search'] });
  const server = new BuiltInMCPServer(a, { skillToken: 'test-session' });
  const { port } = await server.start();
  try {
    const url = 'http://127.0.0.1:' + port;
    expect((await fetch(url + '/mcp')).status).toBe(403);
    expect((await fetch(url + '/rpc', { headers: { authorization: 'Bearer test-session' } })).status).toBe(
      403
    );
    expect((await server.handleListTools()).tools.map((t) => t.name)).toEqual(['useSkill']);
    await expect(server.handleCallTool({ name: 'search', arguments: {} })).rejects.toThrow();
    await expect(server.handleCallTool({ name: 'listSkills', arguments: {} })).rejects.toThrow();
    const ok = await server.handleCallTool({ name: 'useSkill', arguments: { name: 'inspect' } });
    expect(ok.content[0].text).toContain('rules for inspect');
    const denied = await server.handleCallTool({ name: 'useSkill', arguments: { name: 'publish' } });
    expect(denied.isError).toBe(true);
  } finally {
    await server.stop();
  }
});

describe('assistant skill reader', () => {
  const read = (patch = {}) =>
    ProbeAgent.readAutomaticSkill({
      root,
      sha256: options.sha256,
      allow: ['inspect'],
      name: 'inspect',
      plugin: 'sample',
      ...patch
    });

  test('returns only the requested instructions and pinned resources', async () => {
    const body = await read();
    expect(body).toContain('rules for inspect');
    expect(body).not.toMatch(/guide for|rules for prepare|disable-model-invocation/);
    expect(await read({ resources: ['references/guide.md'] })).toContain('guide for inspect');
    expect(await read({ plugin: undefined })).toEqual(body);
  });

  test('fails closed on explicit skills, wrong plugin, missing grants and modified files', async () => {
    await expect(read({ name: 'publish', allow: ['publish'] })).rejects.toThrow(/automatic/);
    await expect(read({ plugin: 'other' })).rejects.toThrow(/plugin/);
    await expect(read({ allow: [] })).rejects.toThrow(/grant/);
    await expect(read({ resources: ['../outside'] })).rejects.toThrow(/Resource/);
    await expect(read({ sha256: '0'.repeat(64) })).rejects.toThrow(/digest/);
    await writeFile(join(root, 'sample/skills/inspect/SKILL.md'), 'changed');
    await expect(read()).rejects.toThrow(/digest/);
  });
});

describe('plugin sources', () => {
  const source = () => ({ name: 'sample', source: join(root, 'sample'), cache: join(root, 'cache') });
  test('directory and file URLs use the same verified snapshot and leave the source untouched', async () => {
    await writeFile(join(source().source, 'skills/inspect/run.sh'), 'never copy this script');
    const local = await ProbeAgent.installPlugin(source());
    expect(await readdir(join(local.root, 'sample/skills/inspect'))).not.toContain('run.sh');
    expect(local.sha256).toBe(options.sha256);
    const fileURL = pathToFileURL(source().source).href;
    expect(await ProbeAgent.installPlugin({ ...source(), source: fileURL })).toEqual(local);
    expect(await readdir(source().source)).toEqual(['skills']);
    await writeFile(file, 'edited locally');
    expect((await ProbeAgent.installPlugin(source())).sha256).not.toEqual(local.sha256);
    await expect(ProbeAgent.installPlugin({ ...source(), sha256: local.sha256 })).rejects.toThrow(/pin/);
  });
  test('rejects updates missing the configured skill and never floats a pin', async () => {
    const before = await ProbeAgent.installPlugin(source());
    await expect(ProbeAgent.installPlugin({
      ...source(), requiredSkills: ['missing']
    })).rejects.toThrow(/Missing configured skill/);
    expect(await ProbeAgent.installPlugin(source())).toEqual(before);
    await expect(ProbeAgent.installPlugin({
      ...source(), source: 'https://github.com/example/plugins.git', ref: 'dist',
      sha256: before.sha256, refreshInterval: '5m'
    })).rejects.toThrow(/unpinned/);
  });
  test('Git cache verifies the pin offline and rejects modified files', async () => {
    const local = await ProbeAgent.installPlugin(source());
    const git = {
      ...source(),
      source: 'https://github.com/example/plugins.git',
      ref: 'dist',
      sha256: local.sha256,
      githubToken: async () => {
        throw new Error('offline');
      }
    };
    expect(await ProbeAgent.installPlugin(git)).toEqual(local);
    expect(await ProbeAgent.installPlugin({ ...git, source: 'git@example.org:org/plugins.git' })).toEqual(
      local
    );
    await writeFile(join(local.root, 'sample/skills/inspect/references/guide.md'), 'tampered');
    await expect(ProbeAgent.installPlugin(git)).rejects.toThrow(/cache/);
  });
  test('bad digests and symlinks never leave a partial cache entry', async () => {
    await expect(ProbeAgent.installPlugin({ ...source(), sha256: 'a'.repeat(64) })).rejects.toThrow(/pin/);
    await symlink(file, join(source().source, 'skills/inspect/references/link'));
    await expect(ProbeAgent.installPlugin(source())).rejects.toThrow(/link/);
    expect(await readdir(source().cache)).toEqual([]);
  });
  test.each([
    { path: '../x' },
    { source: 'https://user:pass@example.org/a/b' },
    { source: 'ext::command' },
    { source: 'https://example.org/team/repo.git', ref: 'main' },
    { inventory: '/abs' },
    { name: '..' }
  ])('rejects unsafe source %o', async (override) => {
    await expect(ProbeAgent.installPlugin({ ...source(), ...override })).rejects.toThrow();
  });
});

describe('read-only document tool', () => {
  test('only reads registered documents and respects tool policy', async () => {
    const documents = new Map([['example/test', async () => 'hello']]);
    expect(agent({ documents })._buildNativeTools({}).readDocument).toBeUndefined();
    const a = agent({ documents, allowedTools: ['readDocument'] });
    documents.set('injected', 'secret');
    const tools = a._buildNativeTools({});
    expect(Object.keys(tools)).toEqual(['readDocument']);
    const read = async (p) => JSON.stringify(await tools.readDocument.execute(p));
    expect(await read({ filter: 'TEST' })).toContain('example/test');
    expect(await read({ name: 'example/test', offset: 1 })).toContain('ello');
    for (const name of ['injected', '../file', '/etc/passwd', 'https://example.org']) {
      expect(await read({ name })).toContain('Unknown document');
    }
    expect(a._buildNativeTools({ _disableTools: true })).toEqual({});
  });
});
