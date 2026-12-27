import {
  parseStash,
  serializeStash,
  type Stash,
  type ImportResult,
  type StashEntry,
  type StashGroup,
} from './import';
import { policyProfileId } from '../graph/profileIdentity';
import { jsonEqual } from '../graph/xrayJson';
import { maintenanceDefaults, type SubscriptionMaintenance } from './subscriptionState';

function conflict(): never {
  throw new Error(
    'The same subscription item changed in the service. Reload it before saving; your edits were preserved.',
  );
}

function choose<T>(base: T, local: T, remote: T, onConflict: () => T = conflict): T {
  if (jsonEqual(local, base)) return remote;
  if (jsonEqual(remote, base) || jsonEqual(local, remote)) return local;
  return onConflict();
}

function fields<T extends object>(base: T, local: T, remote: T) {
  return <K extends keyof T>(key: K, onConflict?: () => T[K]) =>
    choose(base[key], local[key], remote[key], onConflict);
}

// Entries and groups have stable IDs. Keep provider order unless the user changed it.
function mergeRows<T extends { id: string }>(
  base: T[],
  local: T[],
  remote: T[],
  combine: (before: T, edited: T, latest: T | undefined) => T[],
): T[] {
  const index = (rows: T[]) => new Map(rows.map((row) => [row.id, row]));
  const before = index(base),
    edits = index(local),
    current = index(remote);
  const unchangedOrder = jsonEqual([...before.keys()], [...edits.keys()]);
  const order = new Set(
    unchangedOrder ? [...current.keys(), ...edits.keys()] : [...edits.keys(), ...current.keys()],
  );
  return [...order].flatMap((id) => {
    const original = before.get(id),
      edited = edits.get(id),
      latest = current.get(id);
    if (jsonEqual(original, edited)) return latest ? [latest] : [];
    if (jsonEqual(original, latest) || jsonEqual(edited, latest)) return edited ? [edited] : [];
    if (!original || !edited) return conflict();
    return combine(original, edited, latest);
  });
}

// Only these attributes are independent. An executable profile, its editor draft
// and its source text must always come from the same author.
function connection({
  name: _name,
  starred: _starred,
  locked: _locked,
  retained: _retained,
  health: _health,
  ...definition
}: StashEntry) {
  return definition;
}

function mergeEntry(
  base: StashEntry,
  local: StashEntry,
  remote: StashEntry | undefined,
  copyId: () => string,
): StashEntry[] {
  // A second editor may have locked the version it saw in the meantime.
  // Neither replace that version nor turn it into an unlocked provider copy.
  if (
    remote?.locked &&
    !base.locked &&
    (local.locked || !jsonEqual(connection(base), connection(local))) &&
    !jsonEqual(connection(local), connection(remote))
  )
    return conflict();
  // A new lock protects the connection the user saw. Keep a concurrent
  // provider replacement separately, just as a refresh after the lock would.
  if (local.locked && !base.locked) {
    if (!remote) return [local];
    // For an unsupported item the raw source is its only definition.
    const replacement = remote.profile ?? remote.raw;
    if (
      !jsonEqual(base.profile ?? base.raw, replacement) &&
      !jsonEqual(local.profile ?? local.raw, replacement)
    )
      return [
        local,
        { ...remote, id: copyId(), sourceCopyOf: base.id, locked: false, starred: undefined },
      ];
  }
  if (!remote) return conflict();
  const field = fields(base, local, remote);
  return [
    {
      ...choose(connection(base), connection(local), connection(remote)),
      name: field('name'),
      starred: field('starred'),
      locked: field('locked'),
      retained: field('retained'),
      health: field('health', () => local.health && remote.health),
    },
  ];
}

function subscriptionSource({ url, headers, userAgent, allowHttp }: StashGroup) {
  return { url, headers, userAgent, allowHttp };
}

function mergeMaintenance(
  base?: SubscriptionMaintenance,
  local?: SubscriptionMaintenance,
  remote?: SubscriptionMaintenance,
) {
  return choose(base, local, remote, () => {
    if (!base || !local || !remote) return conflict();
    const field = fields(base, local, remote);
    return {
      autoRefresh: field('autoRefresh'),
      refreshMinutes: field('refreshMinutes'),
      removeUnreachable: field('removeUnreachable'),
      maxRetries: field('maxRetries'),
      viaProxy: field('viaProxy'),
    };
  });
}

// A concurrent save must never pair one scan's identifier with another scan's
// start time, including a refresh in the same millisecond as a completed scan.
const testCycle = ({ testCycleAt, testCycleId }: StashGroup) => ({ testCycleAt, testCycleId });

function mergeGroup(
  base: StashGroup,
  local: StashGroup,
  remote: StashGroup | undefined,
  copyId: () => string,
): StashGroup[] {
  if (!remote) return conflict();
  const field = fields(base, local, remote);
  const entries = mergeRows(base.entries, local.entries, remote.entries, (b, l, r) =>
    mergeEntry(b, l, r, copyId),
  );
  return [
    {
      id: base.id,
      ...choose(subscriptionSource(base), subscriptionSource(local), subscriptionSource(remote)),
      name: field('name'),
      maintenance: mergeMaintenance(base.maintenance, local.maintenance, remote.maintenance),
      maintenancePaused: field('maintenancePaused'),
      lastTestAt: field('lastTestAt', () => remote.lastTestAt),
      ...choose(testCycle(base), testCycle(local), testCycle(remote), () =>
        testCycle(remote.testCycleId ? remote : local),
      ),
      updatedAt: field('updatedAt'),
      entries,
    },
  ];
}

function mergeStash(original: Stash, edited: Stash, current: Stash, copyId: () => string): Stash {
  const groups = mergeRows(original.groups, edited.groups, current.groups, (b, l, r) =>
    mergeGroup(b, l, r, copyId),
  );
  const stash = parseStash(JSON.stringify({ ...current, groups }));
  const before = new Map(original.groups.map((group) => [group.id, group]));
  const changes = new Map(edited.groups.map((group) => [group.id, group]));
  for (const group of stash.groups) {
    const previous = before.get(group.id),
      changed = changes.get(group.id);
    // Turning removal off ends an unfinished scan while preserving diagnostic results.
    const stopScan =
      changed?.maintenance?.removeUnreachable === false &&
      (previous?.maintenance ?? maintenanceDefaults).removeUnreachable;
    if (stopScan) {
      delete group.testCycleAt;
      delete group.testCycleId;
    }
    for (const entry of group.entries)
      if (
        entry.health &&
        (!entry.profile || entry.health.profileId !== policyProfileId(entry.profile))
      )
        delete entry.health;
  }
  return stash;
}

export function mergeStashDocuments(base: string, local: string, remote: string): string {
  if (local === base) return remote;
  if (remote === base || local === remote) return local;
  return serializeStash(
    mergeStash(parseStash(base), parseStash(local), parseStash(remote), () => crypto.randomUUID()),
  );
}

/** A replay that needs to invent a provider copy cannot prove a save succeeded. */
export function confirmStashSave(base: string, local: string, remote: string) {
  const current = parseStash(remote),
    edited = parseStash(local);
  if (jsonEqual(current, edited)) return 'applied';
  try {
    const original = parseStash(base);
    if (jsonEqual(mergeStash(original, edited, current, conflict), current)) return 'applied';
    if (jsonEqual(mergeStash(edited, original, current, conflict), current)) return 'not-applied';
  } catch {
    // A changed authored field is a real conflict, not evidence of cancellation.
  }
  return 'conflict';
}

/** A save acknowledgement is not a new library edit or an Undo point. */
export function mergeLibraryUpdate(
  base: string,
  local: Stash,
  remote: string,
): ImportResult | null {
  const authored = serializeStash(local);
  const merged = mergeStashDocuments(base, authored, remote);
  if (merged === authored) return null;
  return { ...parseStash(merged), duplicates: 0, rejected: 0, problems: [] };
}
