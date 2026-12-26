import { execFileSync } from 'node:child_process';
import { existsSync, globSync, readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import ts from 'typescript';

process.chdir(fileURLToPath(new URL('..', import.meta.url)));
const read = (path) => readFileSync(path, 'utf8');
function report(file, message) {
  console.error(file + ': ' + message);
  process.exitCode = 1;
}

// Ignore rules do not protect files already staged or committed. Check the
// project's own rules only. Release archives have no Git index to inspect.
if (existsSync('.git')) {
  const ignored = execFileSync(
    'git',
    ['ls-files', '-ci', '-z', '--exclude-per-directory=.gitignore'],
    { encoding: 'utf8' },
  );
  for (const path of ignored.split('\0'))
    if (path) report(path, 'tracked despite repository ignore rules');
}

// The shared installer handoff is the only desktop bridge in these workspaces.
// Type-only imports, re-exports and literal dynamic imports cross the same boundary.
function checkShared(name) {
  const root = 'packages/' + name;
  const pkg = JSON.parse(read(root + '/package.json'));
  const dependencies = new Set(Object.keys({ ...pkg.dependencies, ...pkg.peerDependencies }));
  for (const path of globSync(root + '/src/**/*.{ts,tsx}')) {
    if (/\.test\.tsx?$/.test(path) || relative('packages/ui/src', path) === 'browserTestSetup.ts')
      continue;
    const source = ts.createSourceFile(path, read(path), ts.ScriptTarget.Latest);
    function check(node) {
      if (!node) return;
      if (!ts.isStringLiteralLike(node)) {
        report(path, 'shared module imports must be statically resolvable');
        return;
      }
      const spec = node.text;
      const target = relative(root, resolve(dirname(path), spec));
      if (spec.startsWith('.') && !target.startsWith('..' + sep) && target !== '..') return;
      const mod = spec
        .split('/')
        .slice(0, spec.startsWith('@') ? 2 : 1)
        .join('/');
      const installer =
        relative('packages/ui/src', path) === 'useInstallerExit.ts' &&
        /^@tauri-apps\/api\/(core|event)$/.test(spec);
      if (
        dependencies.has(mod) &&
        (!mod.startsWith('@tauri-apps/') || installer) &&
        (!mod.startsWith('@wayrill/') || (name === 'ui' && mod === '@wayrill/core'))
      )
        return;
      report(path, 'import outside the shared package boundary: ' + spec);
    }
    function visit(node) {
      if (ts.isImportDeclaration(node) || ts.isExportDeclaration(node)) check(node.moduleSpecifier);
      else if (ts.isExternalModuleReference(node)) check(node.expression);
      else if (ts.isImportTypeNode(node) && ts.isLiteralTypeNode(node.argument))
        check(node.argument.literal);
      else if (
        ts.isCallExpression(node) &&
        (node.expression.kind === ts.SyntaxKind.ImportKeyword ||
          (ts.isIdentifier(node.expression) && node.expression.text === 'require'))
      )
        check(node.arguments[0]);
      ts.forEachChild(node, visit);
    }
    visit(source);
  }
}

checkShared('core');
checkShared('ui');

// Hooks and graph controls depend on the provider's actual context object.
// Satisfying the same semver range does not guarantee a single module instance.
const consumers = ['.', 'aquifer', 'packages/ui'].map((dir) =>
  createRequire(resolve(dir, 'package.json')),
);
for (const peer of ['react', 'react-dom', '@xyflow/react']) {
  const paths = new Set(consumers.map((app) => app.resolve(peer)));
  if (paths.size !== 1)
    report('packages/ui', 'multiple copies of ' + peer + ': ' + [...paths].join(', '));
}

for (const root of ['src', 'aquifer/src']) {
  const entry = root + '/styles.css';
  const imports = [
    ...read(entry)
      .replace(/\/\*[\s\S]*?\*\//g, '')
      .matchAll(/@import\s+(?:url\(\s*)?['"]?([^'"\s)]+)/g),
  ].map((m) => m[1]);
  if (imports.find((path) => !path.startsWith('@xyflow/')) !== '@wayrill/ui/styles.css') {
    report(entry, 'load the shared foundation before application styles');
  }
  if (root === 'src' && imports.at(-1) !== './accessibility.css') {
    report(entry, 'load accessibility overrides after feature styles');
  }
}
