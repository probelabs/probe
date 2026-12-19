import { afterEach, beforeEach, expect, jest, test } from '@jest/globals';
import { execFile, execFileSync } from 'node:child_process';
import { mkdtemp, mkdir, readFile, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { promisify } from 'node:util';
import { gitSnapshot } from '../../src/git-snapshot.js';

let root, source, options;
const git = (...args) => execFileSync('git', args, { cwd: source, encoding: 'utf8' }).trim();
async function commit(value) {
  await writeFile(join(source, 'file'), value);
  git('add', 'file');
  git('-c', 'user.name=Test', '-c', 'user.email=test@example.org', 'commit', '--no-gpg-sign', '-qm', value);
  return git('rev-parse', 'HEAD');
}

beforeEach(async () => {
  root = await mkdtemp(join(tmpdir(), 'snapshot-'));
  source = join(root, 'repo');
  await mkdir(source);
  git('init', '-q', '-b', 'master');
  await commit('one');
  options = { source, cache: join(root, 'cache'), ref: 'HEAD' };
});
afterEach(() => rm(root, { recursive: true, force: true }));

test('expired reads return the old commit even while preparation is blocked', async () => {
  let release, started;
  const pause = new Promise((resolve) => {
    release = resolve;
  });
  const preparing = new Promise((resolve) => {
    started = resolve;
  });
  const prepare = jest
    .fn()
    .mockResolvedValueOnce('first')
    .mockImplementation(async () => {
      started();
      await pause;
      return 'second';
    });
  const args = { ...options, prepare, refreshInterval: '1s' };
  const original = await gitSnapshot(args);
  const next = await commit('two');
  await new Promise((resolve) => setTimeout(resolve, 1050));
  expect(prepare).toHaveBeenCalledTimes(1);
  expect(await gitSnapshot(args)).toEqual(original);
  await preparing;
  try {
    const readers = await Promise.all(Array.from({ length: 20 }, () => gitSnapshot(args)));
    expect(readers.every((x) => x.commit === original.commit && x.digest === 'first')).toBe(true);
    expect(prepare).toHaveBeenCalledTimes(2);
  } finally {
    release();
  }
  expect(await gitSnapshot({ ...args, cacheStrategy: 'fresh' })).toMatchObject({
    commit: next,
    digest: 'second'
  });
  expect((await gitSnapshot(args)).commit).toBe(next);
  await gitSnapshot({ ...args, cacheStrategy: 'fresh' });
  expect(prepare).toHaveBeenCalledTimes(2);
}, 15000);

test('a broken update keeps the last complete snapshot and retries successfully', async () => {
  const fresh = { ...options, ref: 'master', cacheStrategy: 'fresh' };
  const offline = { ...fresh, cacheStrategy: 'cache-only' };
  await expect(gitSnapshot(offline)).rejects.toThrow(/No cached/);
  const first = await gitSnapshot(fresh);
  const next = await commit('two');
  await expect(
    gitSnapshot({
      ...fresh,
      prepare: () => {
        throw Error('bad bundle');
      }
    })
  ).rejects.toThrow(/bad bundle/);
  expect(await gitSnapshot(offline)).toEqual(first);
  expect((await gitSnapshot(fresh)).commit).toBe(next);
  await rm(source, { recursive: true });
  await expect(gitSnapshot(fresh)).rejects.toThrow();
  expect((await gitSnapshot(offline)).commit).toBe(next);
});

test('multiple processes share a single cold fetch and one refresh after expiration', async () => {
  const log = join(root, 'checks');
  const child = `
    import { appendFile } from 'node:fs/promises';
    import { gitSnapshot } from '${new URL('../../src/git-snapshot.js', import.meta.url).href}';
    const snapshot = await gitSnapshot({
      ...JSON.parse(process.argv[1]),
      environment: async () => {
        await appendFile(process.argv[2], 'x');
        return process.env;
      }
    });
    console.log(snapshot.commit);
  `;
  const burst = () =>
    Promise.all(
      Array.from({ length: 5 }, () =>
        promisify(execFile)(process.execPath, [
          '--input-type=module',
          '-e',
          child,
          JSON.stringify(options),
          log
        ])
      )
    );
  await burst();
  const first = await gitSnapshot(options);
  expect(await readFile(log, 'utf8')).toBe('x');
  const next = await commit('next');
  await writeFile(join(first.dir, 'snapshot.json'), JSON.stringify({ commit: first.commit, checkedAt: 0 }));
  await burst();
  expect(await readFile(log, 'utf8')).toBe('xx');
  expect((await gitSnapshot(options)).commit).toBe(next);
}, 20000);

test.each([{ refreshInterval: '0s' }, { cacheStrategy: 'unknown' }, { ref: 'a'.repeat(40) }])(
  'rejects invalid refresh configuration %o',
  async (patch) => {
    await expect(gitSnapshot({ ...options, ...patch })).rejects.toThrow();
  }
);
