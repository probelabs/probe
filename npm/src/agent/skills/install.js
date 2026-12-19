import { execFile } from 'node:child_process';
import { mkdir, mkdtemp, readFile, rename, rm, writeFile, lstat } from 'node:fs/promises';
import { isAbsolute, dirname, join } from 'node:path';
import { promisify } from 'node:util';
import { buildSkillBundle } from './bundle.js';

const run = promisify(execFile);
const safe = (path) =>
  typeof path === 'string' && path.split('/').every((part) => /^[a-zA-Z0-9][a-zA-Z0-9._-]*$/.test(part));

// Explicit installation by a trusted operator. Never executed from model input.
// A verified bundle is published by rename, with no git metadata or credentials.
export async function installSkillBundle({ root, source, sha256 }, fetchFiles = checkout) {
  if (
    typeof root !== 'string' ||
    !isAbsolute(root) ||
    typeof sha256 !== 'string' ||
    typeof source?.revision !== 'string' ||
    !/^[a-f0-9]{64}$/.test(sha256) ||
    !/^[a-f0-9]{40}$/.test(source?.revision) ||
    !safe(source.path) ||
    !safe(source.repository) ||
    source.repository.split('/').length !== 2 ||
    (source.inventory !== undefined && !safe(source.inventory))
  ) {
    throw new Error('Expected a pinned repository, directory and bundle digest');
  }
  const parent = dirname(root);
  await mkdir(parent, { recursive: true, mode: 0o700 });
  const existing = await lstat(root).catch((err) => {
    if (err.code !== 'ENOENT') throw err;
  });
  const compile = async (directory, capabilities) => {
    const built = await buildSkillBundle(directory, { plugins: true, capabilities });
    if (built.sha256 !== sha256) throw new Error('Installed skills differ from the deployment pin');
    return built.index;
  };
  if (existing) {
    if (!existing.isDirectory()) throw new Error('Invalid installation directory');
    const lock = await readFile(join(root, 'skills.lock.json'), 'utf8');
    // Recompute file hashes even for cached installations. Dependency and
    // invocation metadata from the lock is authenticated by the deployment pin.
    const capabilities = JSON.parse(lock).skills.map(({ name, plugin, explicit, dependencies }) => ({
      id: name,
      plugin,
      invocation: explicit ? 'explicit' : 'automatic',
      dependencies
    }));
    if ((await compile(root, capabilities)) !== lock) throw new Error('Invalid cached lock');
    return;
  }
  const work = await mkdtemp(join(parent, '.install-'));
  try {
    await fetchFiles(work, source);
    const directory = join(work, source.path);
    const capabilities = source.inventory
      ? JSON.parse(await readFile(join(work, source.inventory), 'utf8')).capabilities
      : [];
    if (!Array.isArray(capabilities) || (source.inventory && !capabilities.length))
      throw new Error('Missing capability inventory');
    const index = await compile(directory, capabilities);
    await writeFile(join(directory, 'skills.lock.json'), index, { flag: 'wx' });
    await rename(directory, root);
  } finally {
    await rm(work, { recursive: true, force: true });
  }
}

async function checkout(cwd, { repository, revision, path, inventory }) {
  const env = { PATH: process.env.PATH, HOME: cwd, GIT_CONFIG_NOSYSTEM: '1', GIT_TERMINAL_PROMPT: '0' };
  const git = (args, extra) => run('git', args, { cwd, env: { ...env, ...extra }, timeout: 90000 });
  await git(['init', '--quiet']);
  const token = process.env.GH_TOKEN || process.env.GITHUB_TOKEN;
  const auth = token
    ? {
        GIT_CONFIG_COUNT: '1',
        GIT_CONFIG_KEY_0: 'http.https://github.com/.extraheader',
        GIT_CONFIG_VALUE_0:
          'Authorization: Basic ' + Buffer.from('x-access-token:' + token).toString('base64')
      }
    : {};
  await git(
    ['fetch', '--quiet', '--depth=1', '--no-tags', 'https://github.com/' + repository + '.git', revision],
    auth
  );
  await git([
    '-c',
    'core.symlinks=false',
    'checkout',
    '--quiet',
    revision,
    '--',
    path,
    ...(inventory ? [inventory] : [])
  ]);
}
