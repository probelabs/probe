import { execFileSync } from 'node:child_process';
import { cpSync, mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, test } from '@jest/globals';

test('a relocated CommonJS package prefers its installed binary over the fallback cache', () => {
  const root = fileURLToPath(new URL('../../', import.meta.url));
  // Build a disposable package next to the dependencies. Exercise URL escaping too.
  const tmp = mkdtempSync(join(root, '.probe cjs #'));
  try {
    for (const file of ['package.json', 'scripts/build-cjs.js', 'src']) {
      cpSync(join(root, file), join(tmp, file), { recursive: true });
    }
    execFileSync(process.execPath, ['scripts/build-cjs.js'], { cwd: tmp });
    for (const entry of ['index.cjs', 'agent/ProbeAgent.cjs']) {
      // A declaration before the strict directive disables it for the bundle.
      expect(readFileSync(join(tmp, 'cjs', entry), 'utf8')).toMatch(/^["']use strict["'];/);
    }
    // A downstream bundler (e.g. ncc) wraps modules without a local
    // __dirname parameter. It must resolve to the outer Node module.
    for (const entry of ['index.cjs', 'agent/ProbeAgent.cjs']) {
      const bundled = join(tmp, 'cjs', entry + '.bundled.cjs');
      const source = readFileSync(join(tmp, 'cjs', entry), 'utf8');
      writeFileSync(bundled, `(function (module, exports, require) {\n${source}\n})(module, exports, require);`);
      const output = execFileSync(process.execPath, ['-e',
        'const sdk = require(process.argv[1]); process.stdout.write(typeof sdk.ProbeAgent);',
        bundled,
      ], { cwd: tmp, encoding: 'utf8' });
      expect(output).toBe('function');
    }
    const binary = process.platform === 'win32' ? 'probe.exe' : 'probe-binary';
    const installed = join(tmp, 'installed');
    mkdirSync(installed);
    renameSync(join(tmp, 'cjs'), join(installed, 'cjs'));
    const fallback = join(tmp, 'fallback');
    for (const dir of [installed, fallback]) {
      mkdirSync(join(dir, 'bin'), { recursive: true });
      writeFileSync(join(dir, 'bin', binary), '');
    }
    const env = { ...process.env, PROBE_CACHE_DIR: fallback };
    delete env.PROBE_BINARY_PATH;
    delete env.PROBE_PATH;
    delete env.DEBUG;
    delete env.VERBOSE;
    const result = execFileSync(process.execPath, ['-e',
      'require("./cjs/index.cjs").getBinaryPath().then(p => process.stdout.write(p))'
    ], { cwd: installed, env, encoding: 'utf8' });
    expect(result).toBe(join(installed, 'bin', binary));

    // The agent entry is nested one directory deeper. Capture its choice before
    // running any binary. Both placeholder files are deliberately empty.
    const picked = execFileSync(process.execPath, ['-e', `
      const cp = require('node:child_process');
      cp.ChildProcess.prototype.spawn = function (options) {
        if (options.args[1] === 'search') process.stdout.write(options.file);
        throw new Error('Stop before executing a fixture');
      };
      const { ProbeAgent } = require('./cjs/agent/ProbeAgent.cjs');
      const cwd = process.cwd();
      const agent = new ProbeAgent({
        cwd, allowedFolders: [cwd], allowedTools: ['search'], enableMcp: false,
        enableDelegate: false, searchDelegate: false, sessionId: 'local-test'
      });
      agent.toolImplementations.search.execute({ query: 'needle', path: cwd }).catch(() => {});
    `], { cwd: installed, env: { ...env, HOME: tmp }, encoding: 'utf8', stdio: ['ignore','pipe','pipe'] });
    expect(picked).toBe(join(installed, 'bin', binary));
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
}, 30000);
