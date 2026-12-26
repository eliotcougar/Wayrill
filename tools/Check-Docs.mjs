import { existsSync, globSync, readFileSync } from 'node:fs';
import { basename, dirname, isAbsolute, join, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

process.chdir(fileURLToPath(new URL('..', import.meta.url)));
const read = (path) => readFileSync(path, 'utf8');
const ignored = new Set(['node_modules', 'target', 'dist', '.git', '.local', '.tools']);
const scripts = JSON.parse(read('package.json')).scripts;
const headings = new Map();
function hasHeading(file, fragment) {
  if (!headings.has(file)) {
    const ids = new Set();
    for (const [, title] of read(file).matchAll(/^#+\s+(.+)$/gm)) {
      const slug = title
        .trim()
        .toLowerCase()
        .replace(/[^\p{L}\p{N}_ -]/gu, '')
        .replaceAll(' ', '-');
      let id = slug;
      for (let n = 1; ids.has(id); n++) id = slug + '-' + n;
      ids.add(id);
    }
    headings.set(file, ids);
  }
  return headings.get(file).has(fragment);
}

function report(file, problem) {
  console.error(file + ': ' + problem);
  process.exitCode = 1;
}

for (const file of globSync(['**/*.md', '.github/**/*.md'], {
  exclude: (p) => ignored.has(basename(p)),
})) {
  const body = read(file);
  for (const [, href] of body.matchAll(/(?:\]\(|^\[[^\]\n]+\]:\s+)([^\s)]+)/gm)) {
    if (/^[a-z][a-z0-9+.-]*:/i.test(href)) continue;
    const [path, fragment] = href.split('#').map(decodeURIComponent);
    const target = path ? join(dirname(file), path) : file;
    if (
      isAbsolute(path) ||
      target === '..' ||
      target.startsWith('..' + sep) ||
      !existsSync(target) ||
      (fragment && target.endsWith('.md') && !hasHeading(target, fragment))
    ) {
      report(file, 'broken local link ' + href);
    }
  }
  // Upstream build instructions in notices refer to other repositories.
  if (/notices?\.md$/i.test(file) || file.split(sep).includes('licenses')) continue;
  for (const [command] of body.matchAll(/\btools\/[\w.-]+\.(?:mjs|ps1|py)\b/g)) {
    if (!existsSync(command)) report(file, 'unknown repository tool ' + command);
  }
  for (const [, name] of body.matchAll(/\bnpm run ([\w:-]+)/g)) {
    if (!Object.hasOwn(scripts, name)) report(file, 'unknown npm script ' + name);
  }
}
