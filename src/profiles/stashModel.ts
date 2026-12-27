import { mapChanged } from '@wayrill/core/collections';
import type { Stash, StashEntry, StashGroup, ProfileKind } from './import';
import type { RuleNodeData, StashLink } from '../graph/types';
import { policyProfileId } from '../graph/profileIdentity';
import { jsonEqual } from '../graph/xrayJson';

export type StashEntryEdit = { entry: StashEntry; link: StashLink };
const definitionKeys = [
  'id',
  'name',
  'protocol',
  'address',
  'raw',
  'profile',
  'problem',
  'draft',
] as const;

export const DEFAULT_GROUP_ID = 'wayrill:default';
export const isPoolStashGroup = (id: string) => /^pool-[a-f0-9]{32}-/.test(id);
export const entryKind = (entry: StashEntry): ProfileKind | undefined =>
  entry.draft?.kind ?? entry.profile?.kind;
export const entryIsPrepared = (entry: StashEntry) =>
  ['policy-group', 'proxy-chain'].includes(entryKind(entry) ?? '');
export function defaultGroup(): StashGroup {
  return {
    id: DEFAULT_GROUP_ID,
    name: 'Default',
    url: '',
    userAgent: '',
    headers: {},
    allowHttp: false,
    updatedAt: null,
    entries: [],
  };
}
type StashRow = { group: StashGroup; entry: StashEntry; link: StashLink };
// Synchronization alternates between before/after snapshots. Keep those two
// indexes without retaining another full index for every Undo revision.
const indexes = new Map<
  Stash,
  { rows: StashRow[]; byLink: Map<string, StashEntry>; byEntry: Map<StashEntry, StashLink> }
>();
const key = (link: StashLink) => JSON.stringify([link.groupId, link.entryId]);
function index(stash: Stash) {
  let cached = indexes.get(stash);
  if (!cached) {
    const rows = stash.groups.flatMap((group) =>
      group.entries.map((entry) => ({
        group,
        entry,
        link: { groupId: group.id, entryId: entry.id },
      })),
    );
    cached = {
      rows,
      byLink: new Map(rows.map((r) => [key(r.link), r.entry])),
      byEntry: new Map(rows.map((r) => [r.entry, r.link])),
    };
  }
  indexes.delete(stash);
  indexes.set(stash, cached);
  if (indexes.size > 2) {
    const oldest = indexes.keys().next().value;
    if (oldest) indexes.delete(oldest);
  }
  return cached;
}
export function stashRows(stash: Stash, kind?: 'policy-group' | 'proxy-chain'): StashRow[] {
  return index(stash).rows.filter((row) =>
    kind ? entryKind(row.entry) === kind : !entryIsPrepared(row.entry),
  );
}
export function findStashEntry(stash: Stash, link: StashLink): StashEntry | undefined {
  return index(stash).byLink.get(key(link));
}
export function entryLink(stash: Stash, entry: StashEntry): StashLink {
  const link = index(stash).byEntry.get(entry);
  if (!link) throw new Error('This Stash entry changed or disappeared. Select it again.');
  return link;
}
// The immutable definition is the edit revision. Health, stars and locks may
// change independently without invalidating the editor.
export type StashWrite =
  | { target: 'new'; groupId: string; entry: StashEntry }
  | { target: 'linked'; link: StashLink; base: StashEntry; entry: StashEntry };

export function putStashEntry(
  stash: Stash,
  entry: StashEntry,
  destination?: StashLink | string,
  expected?: StashEntry,
): Stash {
  if (!destination || typeof destination === 'string')
    return putStashEntries(stash, [
      { target: 'new', groupId: destination ?? DEFAULT_GROUP_ID, entry },
    ]);
  const base = expected ?? findStashEntry(stash, destination);
  if (!base) throw new Error('This Stash entry no longer exists. Reopen it before saving.');
  return putStashEntries(stash, [{ target: 'linked', link: destination, base, entry }]);
}

/** Validate against one snapshot and copy each edited group just once. */
export function putStashEntries(stash: Stash, writes: readonly StashWrite[]): Stash {
  if (!writes.length) return stash;
  const groups = new Map(stash.groups.map((group) => [group.id, group]));
  const changes = new Map<
    string,
    { replacements: Map<string, StashEntry>; additions: StashEntry[] }
  >();
  for (const write of writes) {
    const { entry } = write;
    const groupId = write.target === 'new' ? write.groupId : write.link.groupId;
    const previous = write.target === 'linked' && findStashEntry(stash, write.link);
    if (write.target === 'linked') {
      if (!previous) throw new Error('This Stash entry no longer exists. Reopen it before saving.');
      if (
        entry.id !== previous.id ||
        (previous !== write.base &&
          definitionKeys.some((key) => !jsonEqual(previous[key], write.base[key])))
      )
        throw new Error('This Stash entry changed while editing. Reopen it before saving.');
    }
    let change = changes.get(groupId);
    if (!change) {
      change = { replacements: new Map(), additions: [] };
      changes.set(groupId, change);
    }
    if (previous) {
      change.replacements.set(previous.id, savedEntry(entry, previous));
    } else {
      if (isPoolStashGroup(groupId))
        throw new Error('Choose a local Stash group for the new outbound.');
      if (!groups.has(groupId)) {
        if (groupId !== DEFAULT_GROUP_ID)
          throw new Error('This Stash group no longer exists. Choose another group.');
        groups.set(groupId, defaultGroup());
      }
      change.additions.push(savedEntry(entry));
    }
  }
  for (const [id, { replacements, additions }] of changes) {
    const group = groups.get(id)!;
    const entries = group.entries.map((entry) => replacements.get(entry.id) ?? entry);
    for (const entry of additions) entries.push(entry);
    groups.set(id, { ...group, entries });
  }
  return { ...stash, groups: [...groups.values()] };
}

function savedEntry(entry: StashEntry, previous?: StashEntry): StashEntry {
  const next = {
    ...entry,
    ...(previous
      ? {
          starred: previous.starred,
          locked: previous.locked,
          manual: previous.manual,
          health: previous.health,
          retained: previous.retained,
          sourceCopyOf: previous.sourceCopyOf,
          sourceName: previous.sourceName ?? previous.name,
          sourceProtocol: previous.sourceProtocol ?? previous.protocol,
        }
      : { manual: true }),
  };
  if (next.health && (!next.profile || policyProfileId(next.profile) !== next.health.profileId))
    delete next.health;
  return next;
}
export function removeStashEntries(stash: Stash, links: StashLink[]): Stash {
  const byGroup = new Map<string, Set<string>>();
  for (const link of links) {
    const ids = byGroup.get(link.groupId) ?? new Set<string>();
    ids.add(link.entryId);
    byGroup.set(link.groupId, ids);
  }
  const groups = mapChanged(stash.groups, (group) => {
    const ids = byGroup.get(group.id);
    if (!ids || !group.entries.some((e) => ids.has(e.id))) return group;
    return { ...group, entries: group.entries.filter((e) => !ids.has(e.id)) };
  });
  return groups === stash.groups ? stash : { ...stash, groups };
}
export function lockStashEntry(stash: Stash, link: StashLink): Stash {
  const entry = findStashEntry(stash, link);
  if (!entry) throw new Error('This Stash entry no longer exists.');
  return {
    ...stash,
    groups: stash.groups.map((g) =>
      g.id !== link.groupId
        ? g
        : {
            ...g,
            entries: g.entries.map((e) =>
              e.id === link.entryId ? { ...e, locked: !e.locked } : e,
            ),
          },
    ),
  };
}
export type StashDraft = Pick<RuleNodeData, 'settings' | 'overrides' | 'description' | 'native'> & {
  kind: ProfileKind;
};

export function starStashEntry(stash: Stash, link: StashLink): Stash {
  if (!findStashEntry(stash, link)) throw new Error('This Stash entry no longer exists.');
  return {
    ...stash,
    groups: stash.groups.map((group) =>
      group.id !== link.groupId
        ? group
        : {
            ...group,
            entries: group.entries.map((entry) =>
              entry.id !== link.entryId
                ? entry
                : {
                    ...entry,
                    starred: !entry.starred,
                  },
            ),
          },
    ),
  };
}
