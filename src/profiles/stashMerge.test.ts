import { expect, it } from 'vitest';
import { mergeStashDocuments, confirmStashSave } from './stashMerge';
import { importProfiles, parseStash, serializeStash, type Stash } from './import';
import { policyProfileId } from '../graph/profileIdentity';

const example = (): Stash => ({
  format: 'wayrill.stash',
  version: 3,
  groups: importProfiles('socks://192.0.2.1:1080#Example').groups,
});
const merge = (base: Stash, local: Stash, remote: Stash) =>
  parseStash(
    mergeStashDocuments(serializeStash(base), serializeStash(local), serializeStash(remote)),
  );
it('never combines a password edit with a concurrent change of server', () => {
  const base = {
    ...example(),
    groups: importProfiles('socks://alice:old@192.0.2.1:1080#Example').groups,
  };
  const entry = base.groups[0].entries[0];
  const local = structuredClone(base);
  local.groups[0].entries[0].profile!.settings.password = 'edited';
  const remote = structuredClone(base);
  const moved = remote.groups[0].entries[0];
  moved.address = moved.profile!.settings.address = '192.0.2.2';
  expect(() => merge(base, local, remote)).toThrow(/same subscription item/);
  expect(() => merge(base, remote, local)).toThrow(/same subscription item/);
  expect(
    confirmStashSave(serializeStash(base), serializeStash(local), serializeStash(remote)),
  ).toBe('conflict');
  expect(entry.profile!.settings.password).toBe('old');
});

it('merges independent metadata without transferring stale health to a new definition', () => {
  const base = example();
  const local = structuredClone(base);
  const edited = local.groups[0].entries[0];
  edited.starred = true;
  const remote = structuredClone(base);
  const tested = remote.groups[0].entries[0];
  tested.health = {
    status: 'alive',
    checkedAt: 123,
    profileId: policyProfileId(tested.profile!),
    latencyMs: 12,
  };
  expect(merge(base, local, remote).groups[0].entries[0]).toMatchObject({
    starred: true,
    health: tested.health,
  });
  edited.profile!.settings.port = 2080;
  const saved = merge(base, local, remote);
  expect(saved.groups[0].entries[0]).toEqual(edited);
  const sameEdit = structuredClone(local);
  sameEdit.groups[0].name = 'Updated';
  expect(merge(base, local, sameEdit)).toEqual(sameEdit);
});

it('keeps a new scan intact when the previous scan finishes during a refresh', () => {
  const base = example();
  base.groups[0].testCycleAt = 100;
  base.groups[0].testCycleId = 'a'.repeat(32);
  const local = structuredClone(base);
  local.groups[0].testCycleId = 'b'.repeat(32);
  const remote = structuredClone(base);
  delete remote.groups[0].testCycleAt;
  delete remote.groups[0].testCycleId;
  remote.groups[0].lastTestAt = 90;
  const saved = merge(base, local, remote).groups[0];
  expect(saved.testCycleId).toBe(local.groups[0].testCycleId);
  expect(saved.testCycleAt).toBe(100);
  expect(saved.lastTestAt).toBe(90);
});

it('keeps the subscription URL together with its request headers', () => {
  const base = example();
  base.groups[0].url = 'https://original.example/';
  const local = structuredClone(base);
  local.groups[0].headers = { Authorization: 'local' };
  const remote = structuredClone(base);
  remote.groups[0].url = 'https://new.example/';
  expect(() => merge(base, local, remote)).toThrow(/same subscription item/);
});

it('does not resurrect a concurrently deleted entry', () => {
  const base = example(),
    local = structuredClone(base),
    remote = structuredClone(base);
  local.groups[0].name = 'Renamed';
  remote.groups[0].entries = [];
  expect(merge(base, local, remote).groups[0].entries).toHaveLength(0);
});
it('protects a concurrently locked connection and keeps the provider update as a copy', () => {
  const base = example(),
    local = structuredClone(base),
    remote = structuredClone(base);
  local.groups[0].entries[0].locked = true;
  remote.groups[0].entries[0].profile!.settings.port = 2080;
  const saved = merge(base, local, remote);
  const entries = saved.groups[0].entries;
  expect(confirmStashSave(serializeStash(base), serializeStash(local), serializeStash(saved))).toBe(
    'applied',
  );
  expect(
    confirmStashSave(serializeStash(base), serializeStash(local), serializeStash(remote)),
  ).toBe('conflict');
  expect(entries).toHaveLength(2);
  expect(entries[0]).toMatchObject({ id: base.groups[0].entries[0].id, locked: true });
  expect(entries[0].profile!.settings.port).toBe(1080);
  expect(entries[1]).toMatchObject({ locked: false, sourceCopyOf: entries[0].id });
  expect(entries[1].id).not.toBe(entries[0].id);
  expect(entries[1].profile!.settings.port).toBe(2080);
  // Another editor locking its own version is not a provider refresh.
  const otherEdit = structuredClone(remote);
  otherEdit.groups[0].entries[0].locked = true;
  expect(() => merge(base, local, otherEdit)).toThrow(/same subscription item/);
  expect(() => merge(base, remote, local)).toThrow(/same subscription item/);
});

it('locks the original source when an unsupported subscription item changes', () => {
  const base = example();
  Object.assign(base.groups[0].entries[0], {
    profile: null,
    raw: 'unknown://old',
    problem: 'Unsupported protocol',
  });
  const local = structuredClone(base);
  local.groups[0].entries[0].locked = true;
  const remote = structuredClone(base);
  remote.groups[0].entries[0].raw = 'unknown://new';
  expect(merge(base, local, remote).groups[0].entries).toMatchObject([
    { raw: 'unknown://old', locked: true },
    { raw: 'unknown://new', locked: false },
  ]);
});

it('confirms a lost save reply despite independent provider updates, rejecting true conflicts', () => {
  const base = example(),
    local = structuredClone(base),
    remote = structuredClone(base);
  local.groups[0].name = 'Mine';
  remote.groups[0].entries.push({ ...remote.groups[0].entries[0], id: 'new-server' });
  const text = (value: Stash) => serializeStash(value);
  expect(confirmStashSave(text(base), text(local), text(remote))).toBe('not-applied');
  remote.groups[0].name = 'Mine';
  expect(confirmStashSave(text(base), text(local), text(remote))).toBe('applied');
  remote.groups[0].name = 'Another edit';
  expect(confirmStashSave(text(base), text(local), text(remote))).toBe('conflict');
});
