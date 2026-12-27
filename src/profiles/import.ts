import { isSettings } from '@wayrill/core/settings';
import { encodeStashGroup, decodeStashGroups } from './stashEncoding';
import {
  validCycleId,
  newTestCycle,
  validHealth,
  normalizeMaintenance,
  validMaintenance,
} from './subscriptionState';
import {
  stringArray,
  recordOrEmpty as record,
  jsonArray,
  jsonRecord,
  parseJson,
} from '../graph/xrayJson';
import { DEFAULT_GROUP_ID, type StashDraft } from './stashModel';
import { parseOverrides } from '../graph/defaults';
import { validateNativeProjection } from '@wayrill/core/nativeProjection';
import { validatePreparedProfile, remapPreparedSubscriptions } from '../graph/composites';
import { LIMITS } from '../limits';
import { getDefinition, validateSettings } from '../graph/catalog';
import { outboundProblems } from '../graph/outbounds';
import { fieldProblem } from '../graph/settingValidation';
import { normalizeUserAgent } from '../graph/trafficTuning';
import type { SettingValue } from '../graph/types';
import {
  commonKeys,
  hydrateProtocolCommon,
  isProtocolOutbound,
  specForProtocol,
} from '../graph/protocols';
import {
  createSubscriptionImporter,
  matchSubscriptionEntries,
  MAX_STASH,
  MAX_ENTRIES,
  type ImportedEntry,
  type ImportedGroup,
  type ProfileImportResult,
} from '@wayrill/core/subscriptionImport';
export type { Profile, ProfileKind } from '@wayrill/core/profileImport';
import {
  basicOutboundSettings,
  vlessLinkSettings,
  isProfile,
  isOutboundKind,
  type Profile,
  type ProfileKind,
} from '@wayrill/core/profileImport';
export { decodeBase64 } from '@wayrill/core/base64';
export { MAX_IMPORT, MAX_STASH, MAX_ENTRIES } from '@wayrill/core/subscriptionImport';
export interface StashEntry extends ImportedEntry<Profile> {
  starred?: boolean;
  sourceCopyOf?: string;
  health?: import('./subscriptionState').SubscriptionHealth;
  retained?: boolean;
  draft?: StashDraft;
}
export interface StashGroup extends ImportedGroup<StashEntry> {
  maintenancePaused?: boolean;
  maintenance?: import('./subscriptionState').SubscriptionMaintenance;
  lastTestAt?: number;
  testCycleAt?: number;
  testCycleId?: string;
}
export interface Stash {
  format: 'wayrill.stash';
  version: 3;
  groups: StashGroup[];
}
export type ImportResult = ProfileImportResult<StashGroup>;
export const MAX_STASH_GROUPS = 500;

export function checkStashCapacity(groups: readonly StashGroup[]) {
  const entries = groups.reduce((count, group) => count + group.entries.length, 0);
  if (groups.length > MAX_STASH_GROUPS || entries > MAX_ENTRIES)
    throw new Error(
      `This would create ${groups.length} groups and ${entries.toLocaleString('en-US')} entries. ` +
        `Stash supports ${MAX_STASH_GROUPS} groups and ${MAX_ENTRIES.toLocaleString('en-US')} entries. Remove unused groups or entries first.`,
    );
}
const str = (x: unknown) => (typeof x === 'string' ? x : '');
const json = (x: unknown) => JSON.stringify(x);
function checked(kind: ProfileKind, settings: Record<string, SettingValue>): Profile {
  const merged = validateSettings(kind, {
    ...getDefinition(kind).defaults,
    ...settings,
  });
  for (const field of getDefinition(kind).fields) {
    const problem = fieldProblem(field, merged);
    if (problem) throw new Error(`${field.label}: ${problem}`);
  }
  const problem = outboundProblems({
    kind,
    label: '',
    description: '',
    settings: merged,
  }).find((p) => p.severity === 'error');
  if (problem) throw new Error(problem.message);
  return { kind, settings };
}
export function vlessLink(text: string): Profile {
  return checked('vless-outbound', vlessLinkSettings(text));
}
export function xrayOutbound(raw: unknown): Profile {
  const o = record(raw);
  const protocol = str(o.protocol),
    spec = specForProtocol(protocol, 'outbound');
  if (spec && isProtocolOutbound(spec.kind)) {
    const value = { ...o };
    delete value.tag;
    const shared = hydrateProtocolCommon(o, getDefinition(spec.kind).defaults, 'outbound');
    return checked(spec.kind, {
      ...shared,
      tag: str(o.tag) || `${spec.protocol}-output`,
      json: JSON.stringify(value),
      commonBaseline: JSON.stringify(
        Object.fromEntries(commonKeys(spec.kind).map((key) => [key, shared[key]])),
      ),
    });
  }
  const { kind, settings: s } = basicOutboundSettings(o, spec?.protocol ?? protocol);
  if (kind === 'socks-outbound' || kind === 'vless-outbound') {
    const agent = normalizeUserAgent(
      { ...getDefinition(kind).defaults, ...s },
      s.network === 'raw' ? 'rawHeader' : s.network === 'xhttp' ? 'xhttpExtra' : 'headers',
    );
    if (agent.found) {
      s.userAgent = agent.settings.userAgent;
      for (const key of ['headers', 'rawHeader', 'xhttpExtra'])
        if (key in s) s[key] = agent.settings[key];
    }
  }
  return checked(kind, s);
}
export const { parseEntry, importProfiles } = createSubscriptionImporter({
  parseStash,
  vlessLink,
  xrayOutbound,
  maxConfigBytes: LIMITS.configBytes,
});
export function parseStash(text: string): Stash {
  if (new TextEncoder().encode(text).length > 64 * 1024 * 1024)
    throw new Error('Stash exceeds 64 MiB.');
  const value = parseJson(text);
  validateStash(value);
  return value;
}
export function validateStash(
  value: unknown,
  source: 'import' | 'service' = 'import',
): asserts value is Stash {
  if (!jsonRecord(value)) throw new Error('Unsupported stash file.');
  if (
    value.format === 'wayrill.stash' &&
    value.version === 4 &&
    jsonArray(value.groups) &&
    value.groups.length <= MAX_STASH_GROUPS
  ) {
    decodeStashGroups(value.groups);
    value.version = 3;
  }
  if (
    value.format !== 'wayrill.stash' ||
    value.version !== 3 ||
    !jsonArray(value.groups) ||
    value.groups.length > MAX_STASH_GROUPS
  )
    throw new Error('Unsupported stash file.');
  const ids = new Set<string>();
  let count = 0;
  for (const raw of value.groups) {
    const g = record(raw);
    if (
      typeof g.id !== 'string' ||
      ids.has(g.id) ||
      typeof g.name !== 'string' ||
      (g.updatedAt != null && typeof g.updatedAt !== 'number') ||
      typeof g.url !== 'string' ||
      !jsonArray(g.entries) ||
      typeof g.userAgent !== 'string' ||
      typeof g.allowHttp !== 'boolean' ||
      !jsonRecord(g.headers) ||
      !Object.values(g.headers).every((x) => typeof x === 'string')
    )
      throw new Error('Invalid stash group.');
    if (g.id === DEFAULT_GROUP_ID && (g.name !== 'Default' || g.url !== ''))
      throw new Error('Invalid Default group.');
    if (g.maintenance !== undefined) g.maintenance = normalizeMaintenance(g.maintenance);
    if (
      (g.maintenance !== undefined && !validMaintenance(g.maintenance)) ||
      (g.maintenancePaused !== undefined && typeof g.maintenancePaused !== 'boolean') ||
      (g.testCycleId !== undefined &&
        (g.testCycleAt === undefined || !validCycleId(g.testCycleId))) ||
      ['lastTestAt', 'testCycleAt'].some(
        (key) => g[key] !== undefined && (!Number.isSafeInteger(g[key]) || Number(g[key]) < 0),
      )
    )
      throw new Error('Invalid subscription maintenance settings.');
    g.updatedAt ??= null;
    ids.add(g.id);
    count += g.entries.length;
    const entryIds = new Set<string>();
    for (const rawEntry of g.entries) {
      const e = record(rawEntry);
      if (
        typeof e.id !== 'string' ||
        entryIds.has(e.id) ||
        ['name', 'raw', 'protocol', 'address', 'problem'].some((k) => typeof e[k] !== 'string')
      )
        throw new Error('Invalid stash entry.');
      entryIds.add(e.id);
      if (
        ['locked', 'manual', 'retained', 'starred'].some(
          (k) => e[k] !== undefined && typeof e[k] !== 'boolean',
        ) ||
        (e.health !== undefined && !validHealth(e.health)) ||
        ['sourceName', 'sip008Id', 'sourceProtocol', 'sourceCopyOf'].some(
          (k) => e[k] !== undefined && (typeof e[k] !== 'string' || String(e[k]).length > 1024),
        )
      )
        throw new Error('Invalid Stash protection metadata.');
      if (e.draft !== undefined) {
        const d = record(e.draft);
        if (
          !isOutboundKind(d.kind) ||
          typeof d.description !== 'string' ||
          d.description.length > 4096
        )
          throw new Error('Invalid Stash draft.');
        if (!isSettings(d.settings)) throw new Error('Invalid Stash draft settings.');
        if (source === 'import') {
          validateSettings(d.kind, d.settings);
          parseOverrides(d.kind, d.overrides);
        } else if (d.overrides !== undefined && !stringArray(d.overrides))
          throw new Error('Invalid Stash overrides.');
        if (d.native !== undefined) validateNativeProjection(d.native);
        if (e.profile && record(e.profile).kind !== d.kind)
          throw new Error('Stash draft and profile kinds differ.');
      }
      if (e.profile != null) {
        const p = e.profile;
        if (!isProfile(p)) throw new Error('Invalid stash node kind or settings.');
        if (source === 'service') continue;
        checked(p.kind, p.settings);
        if (p.kind === 'policy-group' || p.kind === 'proxy-chain') validatePreparedProfile(p);
      } else {
        e.profile = null;
      }
    }
  }
  if (count > MAX_ENTRIES) throw new Error('The stash supports 50,000 entries total.');
}
// History retains old Stash objects. WeakMap values would therefore retain a
// full serialized subscription for every undo snapshot. Cache only the latest
// document, reusing its unchanged groups on the next serialization.
export interface SerializedGroup {
  text: string;
  bytes: number;
}
let serialized:
  | { stash: Stash; text: string; bytes: number; groups: Map<StashGroup, SerializedGroup> }
  | undefined;
export function seedStashSerialization(stash: Stash, groups: SerializedGroup[]): void {
  const text = `{"format":"wayrill.stash","version":4,"groups":[${groups.map((g) => g.text).join(',')}]}`;
  serialized = {
    stash,
    text,
    bytes: 0,
    groups: new Map(stash.groups.map((g, i) => [g, groups[i]])),
  };
  // The fixed ASCII envelope is measured rather than coupled to its spelling.
  serialized.bytes =
    new TextEncoder().encode('{"format":"wayrill.stash","version":4,"groups":[]}').length +
    Math.max(0, groups.length - 1) +
    groups.reduce((sum, g) => sum + g.bytes, 0);
}
export function serializedStashGroups(stash: Stash): SerializedGroup[] {
  if (serialized?.stash !== stash) {
    const encoder = new TextEncoder();
    const groups = stash.groups.map((group) => {
      const cached = serialized?.groups.get(group);
      if (cached) return cached;
      const text = encodeStashGroup(group);
      return { text, bytes: encoder.encode(text).length };
    });
    seedStashSerialization(stash, groups);
  }
  return stash.groups.map((g) => serialized!.groups.get(g)!);
}
export function serializeStash(stash: Stash): string {
  serializedStashGroups(stash);
  return serialized!.text;
}
export function stashByteLength(stash: Stash): number {
  serializedStashGroups(stash);
  return serialized!.bytes;
}
export function refreshSummary(before: StashGroup, after: StashGroup) {
  const old = new Map(before.entries.map((entry) => [entry.id, entry]));
  let added = 0,
    updated = 0,
    unchanged = 0;
  for (const entry of after.entries) {
    const previous = old.get(entry.id);
    if (!previous) added++;
    else {
      if (json({ ...previous, id: '' }) === json({ ...entry, id: '' })) unchanged++;
      else updated++;
      old.delete(entry.id);
    }
  }
  return {
    added,
    updated,
    unchanged,
    removed: old.size,
    unsupported: after.entries.filter((entry) => !entry.profile).length,
  };
}
function reconcileEntries(
  old: StashEntry[],
  incoming: StashEntry[],
  protectedIds: ReadonlySet<string>,
): StashEntry[] {
  const matches = matchSubscriptionEntries(old, incoming);
  const oldIds = new Set(old.map((entry) => entry.id));
  // A Stash-format source can carry local IDs. Only a reconciled match can
  // claim an existing ID; an added entry or fork must have its own identity.
  const newEntry = (entry: StashEntry) =>
    oldIds.has(entry.id) ? { ...entry, id: crypto.randomUUID() } : entry;
  const kept = new Set<string>();
  const refreshed = incoming.map((entry, i) => {
    const { exact, candidates } = matches[i];
    const unlocked = candidates?.filter((e) => !e.locked && !e.manual);
    const copies = unlocked?.filter((e) => e.sourceCopyOf);
    const alternatives = copies?.length ? copies : unlocked?.length ? unlocked : candidates;
    const previous = exact ?? (alternatives?.length === 1 ? alternatives[0] : undefined);
    if (!previous) return newEntry(entry);
    if (!exact && (previous.locked || previous.manual))
      return { ...newEntry(entry), sourceCopyOf: previous.id };
    kept.add(previous.id);
    const next =
      previous.locked || previous.manual
        ? previous
        : {
            ...entry,
            id: previous.id,
            ...(previous.starred === undefined ? {} : { starred: previous.starred }),
            ...(previous.sourceCopyOf ? { sourceCopyOf: previous.sourceCopyOf } : {}),
            ...(exact?.health ? { health: exact.health } : {}),
            ...(previous.locked === undefined ? {} : { locked: previous.locked }),
          };
    return next === previous || json(next) === json(previous) ? previous : next;
  });
  const copies = new Map(
    refreshed.filter((entry) => entry.sourceCopyOf).map((entry) => [entry.sourceCopyOf!, entry]),
  );
  const restored = old.flatMap((entry) => {
    if (entry.locked || entry.manual || kept.has(entry.id)) return [];
    const update = copies.get(entry.id);
    if (!update) return [];
    kept.add(entry.id);
    const next = { ...update, id: entry.id, starred: entry.starred };
    delete next.sourceCopyOf;
    return [next];
  });
  const restoredIds = new Set(restored.map((entry) => entry.id));
  return [
    ...refreshed.filter(
      (entry) =>
        !entry.sourceCopyOf ||
        !restoredIds.has(entry.sourceCopyOf) ||
        entry.locked ||
        entry.manual ||
        protectedIds.has(entry.id),
    ),
    ...restored,
    ...old
      .filter((e) => (e.locked || e.manual || protectedIds.has(e.id)) && !kept.has(e.id))
      .map((e) => (e.locked || e.manual || e.retained ? e : { ...e, retained: true })),
  ];
}
/** Keep the editable and executable forms of a copied connection in the same library. */
export function remapStashEntry(
  entry: StashEntry,
  groupIds: ReadonlyMap<string, string>,
): StashEntry {
  if (!groupIds.size) return entry;
  const { profile, draft } = entry;
  return {
    ...entry,
    ...(profile ? { profile: remapPreparedSubscriptions(profile, groupIds) } : {}),
    ...(draft
      ? { draft: { ...draft, settings: remapPreparedSubscriptions(draft, groupIds).settings } }
      : {}),
  };
}

export function mergeImport(
  stash: Stash,
  result: ImportResult,
  replaceId?: string,
  protectedLinks: ReadonlySet<string> = new Set(),
): Stash {
  let groups: StashGroup[];
  const groupIds = new Map<string, string>();
  if (replaceId) {
    const old = stash.groups.find((g) => g.id === replaceId);
    if (
      !old ||
      result.groups.length !== 1 ||
      result.groups[0].url ||
      !result.groups[0].entries.length
    )
      throw new Error(
        'A subscription refresh must return one configuration list with non-empty entries. Existing entries were preserved.',
      );
    const protectedIds = new Set(
      old.entries
        .filter((e) => protectedLinks.has(JSON.stringify([old.id, e.id])))
        .map((e) => e.id),
    );
    const entries = reconcileEntries(old.entries, result.groups[0].entries, protectedIds);
    groups = stash.groups.map((g) =>
      g.id === replaceId
        ? {
            ...g,
            entries,
            updatedAt: Date.now(),
            ...(g.maintenance?.removeUnreachable ? newTestCycle() : {}),
          }
        : g,
    );
  } else {
    const ids = new Set(stash.groups.map((g) => g.id));
    groups = [
      ...stash.groups,
      ...result.groups.map((group) => {
        const id =
          ids.has(group.id) || group.id === DEFAULT_GROUP_ID ? crypto.randomUUID() : group.id;
        ids.add(id);
        groupIds.set(group.id, id);
        return { ...group, id };
      }),
    ];
  }
  checkStashCapacity(groups);
  // Every kind has a real subscription/manual-group owner. Imported group IDs
  // are remapped recursively inside prepared definitions and their edit drafts.
  const newIds = new Set(result.groups.map((g) => groupIds.get(g.id)).filter(Boolean));
  if (!replaceId)
    groups = groups.map((g) =>
      !newIds.has(g.id)
        ? g
        : {
            ...g,
            ...(g.id !== DEFAULT_GROUP_ID && g.name === 'Default'
              ? { name: 'Default (imported)' }
              : {}),
            entries: g.entries.map((entry) => remapStashEntry(entry, groupIds)),
          },
    );
  const next: Stash = { format: 'wayrill.stash', version: 3, groups };
  if (stashByteLength(next) > MAX_STASH)
    throw new Error('The stash exceeds 64 MiB. Existing groups were preserved.');
  return next;
}
