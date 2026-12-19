import { execFile } from 'node:child_process';
import {
  cp,
  mkdir,
  mkdtemp,
  readFile,
  readdir,
  realpath,
  rename,
  rm,
  writeFile,
  lstat
} from 'node:fs/promises';
import { isAbsolute, join, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';
import { gitSnapshot } from '../../git-snapshot.js';
import { buildSkillBundle } from './bundle.js';

const run = promisify(execFile);
const safe = (path) =>
  typeof path === 'string' && path.split('/').every((part) => /^[a-zA-Z0-9][a-zA-Z0-9._-]*$/.test(part));
const stat = (path) =>
  lstat(path).catch((error) => {
    if (error.code !== 'ENOENT') throw error;
  });

// Resolve only operator-declared sources. No revisions, paths or URLs from the model.
function remote(source) {
  if (/^git@[a-zA-Z0-9.-]+:[a-zA-Z0-9._/-]+$/.test(source)) {
    source = source.replace(/^git@([^:]+):/, 'ssh://git@$1/');
  }
  if (!/^[a-z][a-z+.-]*:/i.test(source) || isAbsolute(source)) return;
  if (!/^(https:\/\/|ssh:\/\/(?:git@)?)[a-zA-Z0-9.-]+(?::\d+)?\/[a-zA-Z0-9._/-]+$/.test(source))
    throw new Error('Use an HTTPS or SSH Git URL without credentials, or a local directory');
  const url = new URL(source);
  if (!safe(url.pathname.slice(1))) throw new Error('Invalid repository path');
  return url;
}

async function environment(cwd, url, githubToken) {
  const env = {
    PATH: process.env.PATH,
    HOME: cwd,
    GIT_CONFIG_NOSYSTEM: '1',
    GIT_TERMINAL_PROMPT: '0',
    GIT_ALLOW_PROTOCOL: url.protocol.slice(0, -1),
    GIT_SSH_COMMAND: 'ssh -oBatchMode=yes -oStrictHostKeyChecking=yes',
    ...(process.env.SSH_AUTH_SOCK ? { SSH_AUTH_SOCK: process.env.SSH_AUTH_SOCK } : {})
  };
  const match = /^https:\/\/github\.com\/([\w-]+)\/([\w.-]+)$/.exec(url.href);
  const token =
    match && githubToken ? await githubToken(match[1], match[2].replace(/\.git$/, '')) : undefined;
  const auth = token
    ? {
        GIT_CONFIG_COUNT: '1',
        GIT_CONFIG_KEY_0: 'http.https://github.com/.extraheader',
        GIT_CONFIG_VALUE_0:
          'Authorization: Basic ' + Buffer.from('x-access-token:' + token).toString('base64')
      }
    : {};
  return { ...env, ...auth };
}

async function checkout(cwd, url, ref, githubToken) {
  const env = await environment(cwd, url, githubToken);
  const git = (args) => run('git', args, { cwd, env, timeout: 90000 });
  await git(['init', '--quiet']);
  await git([
    '-c',
    'http.followRedirects=false',
    'fetch',
    '--quiet',
    '--depth=1',
    '--no-tags',
    url.href,
    ref
  ]);
  await git(['checkout', '--quiet', '--detach', 'FETCH_HEAD']);
}

// Ignore scripts, hooks and repository metadata. Never mutate a local source.
async function stage(base, path, name, output) {
  let directory = base;
  for (const part of path ? path.split('/') : []) {
    directory = join(directory, part);
    if (!(await lstat(directory)).isDirectory()) throw new Error('Expected a plugin directory');
  }
  const direct = await stat(join(directory, 'skills'));
  const plugins = direct
    ? [name]
    : (await readdir(directory, { withFileTypes: true }))
        .filter((d) => d.isDirectory() && !d.name.startsWith('.'))
        .map((d) => d.name);
  if (!plugins.includes(name)) throw new Error('Missing requested plugin');
  for (const plugin of plugins) {
    const skills = join(directory, direct ? '' : plugin, 'skills');
    if (!(await lstat(skills)).isDirectory()) throw new Error('Invalid skills folder');
    await cp(skills, join(output, plugin, 'skills'), {
      recursive: true,
      filter: async (file) => {
        const s = await lstat(file);
        if (!s.isDirectory() && !s.isFile()) throw new Error('Unexpected link or special file');
        const [, entry] = relative(skills, file).split(sep);
        return !entry || ['SKILL.md', 'references', 'assets'].includes(entry);
      }
    });
  }
}

export async function installPlugin({
  name,
  source,
  ref,
  path,
  inventory,
  sha256,
  cache,
  githubToken,
  refreshInterval,
  cacheStrategy,
  requiredSkills = []
}) {
  if (
    typeof name !== 'string' ||
    !/^[a-z0-9]+(?:-[a-z0-9]+)*$/.test(name) ||
    !source ||
    typeof source !== 'string' ||
    typeof cache !== 'string' ||
    !isAbsolute(cache) ||
    (path !== undefined && !safe(path)) ||
    (inventory !== undefined && !safe(inventory)) ||
    (sha256 !== undefined && (typeof sha256 !== 'string' || !/^[a-f0-9]{64}$/.test(sha256)))
  )
    throw new Error('Invalid plugin source or digest');
  if (source.startsWith('file:')) source = fileURLToPath(source);
  const url = remote(source);
  const tracking = refreshInterval !== undefined || cacheStrategy !== undefined;
  if (tracking && (!url || sha256)) throw new Error('Only unpinned Git branches support refresh');
  if (url && (typeof ref !== 'string' || !safe(ref) || (!tracking && !sha256 && !/^[a-f0-9]{40}$/.test(ref))))
    throw new Error('Pin a Git commit or supply a ref and reviewed digest');
  if (!url && ref !== undefined) throw new Error('A local directory does not take a Git ref');
  const cached = async (digest) => {
    if (!/^[0-9a-f]{64}$/.test(digest)) throw new Error('Invalid snapshot digest');
    const root = join(cache, digest);
    const existing = await stat(root);
    if (!existing) return;
    if (!existing.isDirectory()) throw new Error('Invalid cache directory');
    const lock = await readFile(join(root, 'skills.lock.json'), 'utf8');
    const capabilities = JSON.parse(lock).skills.map(({ name, plugin, explicit, dependencies }) => ({
      id: name,
      plugin,
      invocation: explicit ? 'explicit' : 'automatic',
      dependencies
    }));
    const built = await buildSkillBundle(root, { plugins: true, capabilities });
    if (built.sha256 !== digest || built.index !== lock) throw new Error('Invalid cached lock');
    return { root, sha256: digest };
  };
  if (url && sha256) {
    const hit = await cached(sha256);
    if (hit) return hit;
  }
  await mkdir(cache, { recursive: true, mode: 0o700 });
  if (!tracking) return build();

  const snapshot = await gitSnapshot({
    cache: join(cache, 'git'),
    source: url.href,
    ref,
    refreshInterval,
    cacheStrategy,
    scope: [name, path, inventory, requiredSkills],
    environment: (dir) => environment(dir, url, githubToken),
    async prepare(candidate) {
      return (await build(candidate)).sha256;
    }
  });
  const hit = await cached(snapshot.digest);
  if (!hit) throw new Error('Missing cached plugin');
  return hit;

  async function build(snapshot) {
    const work = await mkdtemp(join(cache, '.install-'));
    try {
      const base = url ? join(work, 'repo') : resolve(source);
      if (url) {
        await mkdir(base);
        if (snapshot) {
          await snapshot.git(['--work-tree=' + base, 'checkout', snapshot.commit, '--', '.'], {
            GIT_INDEX_FILE: join(work, 'index')
          });
        } else await checkout(base, url, ref, githubToken);
      }
      const output = join(work, 'bundle');
      await stage(base, path, name, output);
      let capabilities = [];
      if (inventory) {
        const file = join(base, inventory);
        if (!(await lstat(file)).isFile() || (await realpath(file)) !== join(await realpath(base), inventory))
          throw new Error('Expected an inventory file');
        capabilities = JSON.parse(await readFile(file, 'utf8')).capabilities;
        if (!Array.isArray(capabilities) || !capabilities.length)
          throw new Error('Missing capability inventory');
      }
      const built = await buildSkillBundle(output, { plugins: true, capabilities });
      if (requiredSkills.length) {
        const skills = JSON.parse(built.index).skills;
        for (const id of requiredSkills) {
          if (!skills.some((skill) => skill.plugin === name && skill.name === id))
            throw new Error('Missing configured skill ' + id);
        }
      }
      if (sha256 && built.sha256 !== sha256)
        throw new Error('Installed skills differ from the deployment pin');
      await writeFile(join(output, 'skills.lock.json'), built.index, { flag: 'wx' });
      const root = join(cache, built.sha256);
      try {
        await rename(output, root);
      } catch (error) {
        if (!['EEXIST', 'ENOTEMPTY'].includes(error.code)) throw error;
        const hit = await cached(built.sha256);
        if (!hit) throw error;
        return hit;
      }
      return { root, sha256: built.sha256 };
    } finally {
      await rm(work, { recursive: true, force: true });
    }
  }
}
