import { createHash } from 'node:crypto';
import { globSync, readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

process.chdir(fileURLToPath(new URL('..', import.meta.url)));
const { xray } = JSON.parse(readFileSync('service/dependencies.json', 'utf8'));
const tun = JSON.parse(readFileSync('service/daemon/src/tun-core-manifest.json', 'utf8'));
if (tun.sourceCommit !== xray.sourceCommit || tun.goVersion !== xray.build.goVersion)
  throw new Error('The TUN and main Xray source/toolchain pins disagree.');

const list = process.argv.includes('--list');
if (list) console.log('Xray', xray.version, xray.sourceCommit, 'Go', tun.goVersion);
function verify(file, digest) {
  const bytes = readFileSync(file);
  if (createHash('sha256').update(bytes).digest('hex') !== digest?.toLowerCase())
    throw new Error('Unreviewed Xray source or incorrect hash: ' + file);
  return bytes;
}

const repoPaths = (pattern) =>
  globSync(pattern)
    .map((p) => p.replaceAll('\\', '/'))
    .sort();
const patches = new Set(repoPaths('service/xray-patches/*.patch'));
for (const [key, file] of Object.entries(xray.build)) {
  if (!key.endsWith('Patch')) continue;
  if (!patches.delete(file)) throw new Error('Missing or duplicate Xray patch: ' + file);
  const bytes = verify(file, xray.build[key + 'Sha256']);
  if (list) {
    console.log(file);
    for (const [, path] of bytes.toString().matchAll(/^\+\+\+ b\/([^\r\n]+)/gm))
      console.log('  ' + path);
  }
}
if (patches.size) throw new Error('Unregistered Xray patches: ' + [...patches].join(', '));

const initializers = new Set(globSync('*.go', { cwd: 'service/core-init' }));
for (const [file, digest] of Object.entries(xray.build.initializerFiles)) {
  if (!initializers.delete(file)) throw new Error('Missing initializer: ' + file);
  verify('service/core-init/' + file, digest);
}
if (initializers.size)
  throw new Error('Unregistered Xray initializers: ' + [...initializers].join(', '));
if (list) {
  for (const file of repoPaths('service/{core-init,core-control,tun-core}/*.go')) console.log(file);
}
