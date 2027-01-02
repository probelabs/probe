// Put the runner's debug binary in the layout expected by the release installer.
// This checks archive selection and installation, not the Linux musl build.
import assert from 'node:assert/strict';
import { copyFileSync, existsSync, mkdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import AdmZip from 'adm-zip';
import tar from 'tar';

const windows = process.platform === 'win32';
const arch = { x64: 'x86_64', arm64: 'aarch64' }[process.arch];
const platform = { linux: 'unknown-linux-musl', darwin: 'apple-darwin', win32: 'pc-windows-msvc' }[process.platform];
assert(arch && platform, 'Unsupported CI runner');
const { version } = JSON.parse(readFileSync('package.json', 'utf8'));
const name = `probe-v${version}-${arch}-${platform}`;
const archive = `bin/binaries/${name}.${windows ? 'zip' : 'tar.gz'}`;
const binary = windows ? 'probe.exe' : 'probe';
const app = process.argv[2];
const source = join('..', 'target', 'debug', binary);
assert(!existsSync(archive), `Refusing to replace ${archive}`);
mkdirSync(join(app, name));
copyFileSync(source, join(app, name, binary));
if (windows) {
  const zip = new AdmZip();
  zip.addLocalFile(source, name);
  zip.writeZip(archive);
} else {
  await tar.create({ file: archive, gzip: true, cwd: app }, [name]);
}
console.log(archive);
