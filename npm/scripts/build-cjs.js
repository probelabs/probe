#!/usr/bin/env node

import { promises as fs } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';
import esbuild from 'esbuild';

const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);
const npmDir = join(__dirname, '..');
const cjsDir = join(npmDir, 'cjs');

// Clean CJS directory
try {
  await fs.rm(cjsDir, { recursive: true, force: true });
} catch (err) {
  // Directory might not exist
}

// Create CJS directory structure
await fs.mkdir(cjsDir, { recursive: true });
await fs.mkdir(join(cjsDir, 'agent'), { recursive: true });

console.log('Building CommonJS modules...');

// AI SDK 7 is ESM-only. Bundle it and its providers into both CommonJS entry
// points so consumers never need to require an ESM dependency.
// The bundled SDK resolves ../bin from its module URL. Both CommonJS
// entry points must use the installed package's cjs/ directory as that base.
function sdkLocation(relativeEntry) {
  return {
    // Keep esbuild's hoisted __dirname locals out of the path lookup.
    // A downstream bundler can wrap this file without Node's __dirname parameter.
    banner: {
      js: `"use strict";\nconst probeBundleUrl = require('node:url').pathToFileURL(require('node:path').resolve(__dirname, ${JSON.stringify(relativeEntry)})).href;\n(() => {`
    },
    footer: { js: '})();' },
    define: { 'import.meta.url': 'probeBundleUrl' }
  };
}

// Build main index file
await esbuild.build({
  entryPoints: [join(npmDir, 'src/index.js')],
  bundle: true,
  platform: 'node',
  format: 'cjs',
  outfile: join(cjsDir, 'index.cjs'),
  external: [
    '@modelcontextprotocol/sdk',
    '@opentelemetry/*',
    'axios',
    'fs-extra',
    'tar',
    'crypto',
    'fs',
    'path',
    'events',
    'child_process',
    'stream',
    'util',
    'os'
  ],
  ...sdkLocation('index.cjs')
});

// Build ProbeAgent separately
await esbuild.build({
  entryPoints: [join(npmDir, 'src/agent/ProbeAgent.js')],
  bundle: true,
  platform: 'node',
  format: 'cjs',
  outfile: join(cjsDir, 'agent/ProbeAgent.cjs'),
  external: [
    '@modelcontextprotocol/sdk',
    '@opentelemetry/*',
    'axios',
    'fs-extra',
    'tar',
    'crypto',
    'fs',
    'path',
    'events',
    'child_process',
    'stream',
    'util',
    'os'
  ],
  ...sdkLocation('../index.cjs')
});

// Build simpleTelemetry module
await esbuild.build({
  entryPoints: [join(npmDir, 'src/agent/simpleTelemetry.js')],
  bundle: true,
  platform: 'node',
  format: 'cjs',
  outfile: join(cjsDir, 'agent/simpleTelemetry.cjs'),
  external: [
    '@opentelemetry/*',
    'crypto',
    'fs',
    'path',
    'os'
  ],
  define: {
    'import.meta.url': '"file:///"'
  }
});

// Note: telemetry.js removed - using simpleTelemetry.js instead

// Create package.json for CJS directory
const cjsPackageJson = {
  type: 'commonjs'
};

await fs.writeFile(
  join(cjsDir, 'package.json'),
  JSON.stringify(cjsPackageJson, null, 2)
);

console.log('✅ CommonJS build completed');
console.log(`   📁 Built to: ${cjsDir}`);
console.log('   📦 Main: cjs/index.cjs');
console.log('   🤖 Agent: cjs/agent/ProbeAgent.cjs');
console.log('   📊 Simple Telemetry: cjs/agent/simpleTelemetry.cjs');
console.log('   📈 Full Telemetry: cjs/agent/telemetry.cjs');