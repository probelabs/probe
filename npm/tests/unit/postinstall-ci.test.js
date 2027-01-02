import { execFileSync } from 'node:child_process';
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, test } from '@jest/globals';

const root = fileURLToPath(new URL('../../', import.meta.url));
const executable = process.platform === 'win32' ? 'probe.exe' : 'probe-binary';

test('release packages include archives without the host executable', () => {
  const { files } = JSON.parse(readFileSync(join(root, 'package.json'), 'utf8'));
  expect(files).toEqual(expect.arrayContaining(['bin/binaries/*.zip', 'bin/binaries/*.tar.gz']));
  for (const path of ['bin/probe-binary', 'bin/probe.exe']) expect(files).not.toContain(path);
});

// Exercise the real postinstall entry point without executing a downloaded tool.
test.each([
  ['CI', 'bundle'], ['GITHUB_ACTIONS', 'bundle'], ['CI', 'source'], ['CI', 'installed']
])('postinstall respects %s for %s', (flag, mode) => {
  const dir = mkdtempSync(join(root, '.probe install #'));
  try {
    for (const part of ['src', 'scripts', 'bin']) mkdirSync(join(dir, part));
    const file = join(dir, 'bin', executable);
    const script = join(dir, 'scripts', 'postinstall.js');
    cpSync(join(root, 'scripts', 'postinstall.js'), script);
    writeFileSync(join(dir, 'package.json'), JSON.stringify({ type: 'module', version: '1.2.3' }));
    writeFileSync(join(dir, 'src', 'downloader.js'), `
      export async function downloadProbeBinary() { process.exit(4); }
    `);
    writeFileSync(join(dir, 'src', 'extractor.js'), `
      import { writeFileSync } from 'node:fs';
      export async function extractBundledBinary(version) {
        if (version !== '1.2.3') process.exit(5);
        if (process.env.FIXTURE === 'source') throw new Error('No release archive');
        writeFileSync('bin/${executable}', version);
      }
    `);
    if (mode === 'installed') writeFileSync(file, 'existing');
    const env = { PATH: process.env.PATH, SystemRoot: process.env.SystemRoot, [flag]: 'true', FIXTURE: mode };
    execFileSync(process.execPath, [script], { cwd: dir, env });
    if (mode === 'source') {
      expect(existsSync(file)).toBe(false);
      expect(existsSync(join(dir, 'bin', 'README.md'))).toBe(false);
    } else {
      expect(readFileSync(file, 'utf8')).toBe(mode === 'installed' ? 'existing' : '1.2.3');
    }
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
