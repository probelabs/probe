import { execFile } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdir, readFile, rename, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { promisify } from 'node:util';
import lockfile from 'proper-lockfile';

const run = promisify(execFile);
const pending = new Map();

function intervalMs(value) {
  const match = typeof value === 'string' && /^([1-9]\d*)(s|m|h)$/.exec(value);
  const ms = match && Number(match[1]) * { s: 1000, m: 60000, h: 3600000 }[match[2]];
  if (!Number.isSafeInteger(ms)) throw Error('Expected a refresh interval such as 5m');
  return ms;
}

// The timestamp is checked on access. No worker, timer or credentials survive
// a completed refresh. The manifest is the only publication point.
export async function gitSnapshot({
  cache,
  source,
  ref,
  refreshInterval = '5m',
  cacheStrategy = 'background',
  depth = 1,
  scope,
  prepare,
  environment = () => process.env,
  timeout = 90000,
  onError = () => console.warn('Git refresh failed. Keeping the last validated snapshot.')
}) {
  const delay = intervalMs(refreshInterval);
  if (!['background', 'fresh', 'cache-only'].includes(cacheStrategy))
    throw Error('Invalid Git cache strategy');
  if (
    typeof ref !== 'string' ||
    !/^(?!.*\.\.)[a-zA-Z0-9][a-zA-Z0-9._/-]*$/.test(ref) ||
    /^[a-f0-9]{40}$/i.test(ref)
  )
    throw Error('Refresh requires a branch or HEAD');
  if (!Number.isSafeInteger(depth) || depth < 0) throw Error('Invalid fetch depth');
  if (!source || typeof source !== 'string' || source.startsWith('-')) throw Error('Invalid Git source');
  if (/^https?:\/\/[^/]*@/i.test(source)) throw Error('Do not embed credentials in Git URLs');
  const key = createHash('sha256')
    .update(JSON.stringify([source, ref, depth, scope]))
    .digest('hex');
  const dir = join(cache, key + '.git');
  const manifest = join(dir, 'snapshot.json');

  async function read() {
    try {
      const data = JSON.parse(await readFile(manifest, 'utf8'));
      if (!/^[a-f0-9]{40}$/.test(data.commit) || !Number.isFinite(data.checkedAt))
        throw Error('Invalid Git snapshot');
      return { ...data, dir };
    } catch (error) {
      if (error.code !== 'ENOENT') throw error;
    }
  }

  const cached = await read();
  if (cacheStrategy === 'cache-only') {
    if (!cached) throw Error('No cached Git snapshot');
    return cached;
  }
  const background = cached && cacheStrategy === 'background';
  if (background && Date.now() - cached.checkedAt < delay) return cached;

  // Join local callers before competing for the cross-process lock. Cold
  // readers and explicit fresh requests wait. Warm readers never queue.
  let job = pending.get(dir);
  if (!job) {
    job = refresh().finally(() => pending.delete(dir));
    pending.set(dir, job);
    if (background)
      job.catch((error) => {
        if (error.code !== 'ELOCKED') onError();
      });
  }
  if (background) return cached;
  // A fresh reader may have joined a background check which yielded
  // to a different process. In that case wait for that process instead.
  return job.catch((error) => {
    if (error.code === 'ELOCKED' && cached) return refresh();
    throw error;
  });

  async function refresh() {
    await mkdir(dir, { recursive: true, mode: 0o700 });
    let compromised = false;
    const release = await lockfile.lock(dir, {
      stale: 30000,
      retries: background
        ? 0
        : { retries: 320, minTimeout: 50, maxTimeout: 1000, factor: 1.5, randomize: true },
      onCompromised: () => {
        compromised = true;
      }
    });
    try {
      // Another process may have published while we waited.
      const previous = await read();
      if (previous && previous.checkedAt !== cached?.checkedAt) return previous;
      const candidate = await fetchCandidate(previous);
      const data = { ...candidate, checkedAt: Date.now() };
      const tmp = manifest + '.' + process.pid;
      await writeFile(tmp, JSON.stringify(data));
      if (compromised) throw Error('Lost Git refresh lock');
      await rename(tmp, manifest);
      return { ...data, dir };
    } finally {
      if (!compromised) await release();
    }
  }

  async function fetchCandidate(previous) {
    const env = await environment(dir);
    const git = async (args, extra) => {
      const { stdout } = await run('git', args, {
        cwd: dir,
        timeout,
        env: { ...env, ...extra, GIT_TERMINAL_PROMPT: '0' }
      });
      return stdout.trim();
    };
    if (!previous) {
      await git(['init', '--bare', '--quiet']);
      await git(['config', 'remote.origin.url', source]);
      await git(['config', 'remote.origin.fetch', '+refs/heads/*:refs/remotes/origin/*']);
    }
    const branch = ref === 'HEAD' ? ref : 'refs/heads/' + ref;
    const heads = await git(['-c', 'http.followRedirects=false', 'ls-remote', '--exit-code', source, branch]);
    const commit = heads
      .split('\n')
      .map((line) => line.split('\t'))
      .find(([, name]) => name === branch)?.[0];
    if (!commit || !/^[0-9a-f]{40}$/.test(commit)) throw Error('Missing Git branch');
    if (commit === previous?.commit) return { commit, digest: previous.digest };

    // Fetch exactly the advertised object. Never use a shared FETCH_HEAD.
    await git([
      '-c',
      'http.followRedirects=false',
      'fetch',
      '--no-write-fetch-head',
      '--no-tags',
      ...(depth ? ['--depth=' + depth] : []),
      source,
      commit
    ]);
    await git(['cat-file', '-e', commit + '^{commit}']);
    const digest = await prepare?.({ dir, commit, git });
    // Keep the object reachable across GC. Readers use the manifest's SHA.
    await git(['update-ref', 'refs/visor/current', commit]);
    return { commit, digest };
  }
}
