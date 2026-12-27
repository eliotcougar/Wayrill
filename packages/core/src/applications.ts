import { jsonArray, jsonRecord } from './xrayJson';
export interface ApplicationSelector {
  kind: 'process' | 'package' | 'service';
  value: string;
  mode: 'name' | 'path' | 'folder';
  children: boolean;
  enabled: boolean;
}
function validateSelectors(raw: unknown): asserts raw is ApplicationSelector[] {
  if (!jsonArray(raw) || raw.length > 4096)
    throw new Error('Choose at most 4,096 application selectors.');
  for (const row of raw) {
    if (
      !jsonRecord(row) ||
      typeof row.kind !== 'string' ||
      typeof row.mode !== 'string' ||
      !['process', 'package', 'service'].includes(row.kind) ||
      typeof row.value !== 'string' ||
      !row.value.trim() ||
      row.value.length > 4096 ||
      [...row.value].some((character) => character.charCodeAt(0) < 32) ||
      !['name', 'path', 'folder'].includes(row.mode) ||
      typeof row.children !== 'boolean' ||
      typeof row.enabled !== 'boolean' ||
      (row.kind === 'service' && row.children) ||
      (row.kind !== 'process' && row.mode !== 'name')
    )
      throw new Error('Invalid process, Windows app or service selector.');
    if (
      row.kind === 'process' &&
      row.mode !== 'name' &&
      !/^(?:[A-Za-z]:[\\/]|\\\\)/.test(row.value)
    )
      throw new Error('Executable and folder paths must be absolute.');
  }
}
export function parseApplicationSelectors(raw: unknown): ApplicationSelector[] {
  validateSelectors(raw);
  return raw;
}
export function nativeProcessSelectors(values: string[]): ApplicationSelector[] {
  return values.map((value) => ({
    kind: 'process',
    value,
    mode:
      value.endsWith('/') || value.endsWith('\\')
        ? 'folder'
        : /[\\/]/.test(value)
          ? 'path'
          : 'name',
    children: false,
    enabled: true,
  }));
}
const normalized = (value: string) => value.trim().replaceAll('\\', '/').toLowerCase();

// Mirror capture::policy::Row and text::stem before comparing candidates.
// Name selectors accept a pasted path, and a folder may be picked via an executable.
function matcher({ kind, mode, value, children }: ApplicationSelector) {
  let path = normalized(value).replace(/^"+|"+$/g, '');
  const file = path.slice(path.lastIndexOf('/') + 1);
  const dot = file.lastIndexOf('.');
  const name = dot < 0 ? file : file.slice(0, dot);
  if (mode === 'folder' && !path.endsWith('/')) {
    path = path.endsWith('.exe') ? path.slice(0, path.length - file.length) : path + '/';
  }
  return { kind, mode, path, name, children };
}

/** False only when two scalar identities provably cannot match the same process.
 * Children/different identity kinds remain compatible; this safely over-approximates real masks. */
function compatible(a: ReturnType<typeof matcher>, b: ReturnType<typeof matcher>): boolean {
  if (a.children || b.children || a.kind !== b.kind) return true;
  if (a.kind !== 'process') return a.path === b.path;
  if (a.mode === 'folder' || b.mode === 'folder') {
    if (a.mode === 'name' || b.mode === 'name') return true;
    return (
      (a.mode === 'folder' && b.path.startsWith(a.path)) ||
      (b.mode === 'folder' && a.path.startsWith(b.path))
    );
  }
  return a.mode === 'name' || b.mode === 'name' ? a.name === b.name : a.path === b.path;
}
export function selectorKey(rows: ApplicationSelector[]): string {
  return rows
    .filter((r) => r.enabled)
    .map(({ kind, mode, children, value }) =>
      JSON.stringify([kind, mode, children, normalized(value)]),
    )
    .sort()
    .join('\n');
}
export const MAX_PROCESS_PREDICATES = 768;
export const MAX_PROCESS_PROFILES = 4096;
export function processProfiles(predicates: ApplicationSelector[][]): string[] {
  if (predicates.length > MAX_PROCESS_PREDICATES)
    throw new Error('Use at most 768 distinct Windows application conditions.');
  const digits = Math.max(1, Math.ceil(predicates.length / 4));
  const results: string[] = [];
  const groups = predicates.map((rows) => rows.filter((r) => r.enabled).map(matcher));
  const pair = groups.map((a) => groups.map((b) => a.some((x) => b.some((y) => compatible(x, y)))));
  const walk = (next: number, selected: number[], mask: bigint) => {
    results.push(mask.toString(16).padStart(digits, '0'));
    if (results.length > MAX_PROCESS_PROFILES)
      throw new Error(
        'Overlapping Windows application conditions exceed 4,096 identity profiles. Combine redundant child-process conditions.',
      );
    for (let i = next; i < predicates.length; i++)
      if (selected.every((j) => pair[i][j]))
        walk(i + 1, [...selected, i], mask | (1n << BigInt(i)));
  };
  walk(0, [], 0n);
  return results;
}
export function processMaskPattern(required: number[], count: number, width?: number): string {
  const digits = width ?? Math.max(1, Math.ceil(count / 4));
  const mask = required
    .reduce((a, i) => a | (1n << BigInt(i)), 0n)
    .toString(16)
    .padStart(digits, '0');
  const pattern = [...mask]
    .map((c) => {
      const bits = parseInt(c, 16);
      return bits === 0
        ? '[0-9a-f]'
        : '[' +
            [...'0123456789abcdef'].filter((v) => (parseInt(v, 16) & bits) === bits).join('') +
            ']';
    })
    .join('');
  return `regexp:^wr-${pattern}-[0-9a-f]{48}$`;
}
