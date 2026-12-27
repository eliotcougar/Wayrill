// @vitest-environment node
import { invoke } from '@tauri-apps/api/core';
import { expect, it, vi } from 'vitest';
import { bundledExamples } from '../graph/examples';
import { readRuleTable } from '../graph/rules';
import { parseTransfer, type PoolTransfer } from './layers';
import { capturePoolBundle, poolInputs } from './model';
import {
  deliveryPending,
  getLayer,
  mayHaveDelivery,
  putLayer,
  removeLayer,
  reserveDelivery,
  setLayerUsers,
} from './management';
import type { Member, Publisher } from './publisher';
import { createPoolInvite, reconcileDelivery, recoverDelivery } from './publisher';
import { changeDeliveries } from './deliveries';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));

function fixture() {
  const graph = bundledExamples.find((item) => item.id === 'traffic')!.create();
  const filter = graph.nodes.find((node) => node.data.kind === 'routing-filter')!;
  const input = poolInputs(graph)[0].id;
  const bundle = capturePoolBundle(
    'Base',
    graph,
    { format: 'wayrill.stash', version: 3, groups: [] },
    [],
    input,
  );
  const layer: PoolTransfer = {
    name: 'Override',
    kind: 'traffic',
    filter: { nodeId: filter.id, table: readRuleTable(filter.data.settings) },
  };
  const user: Member = {
    id: 'alice',
    name: 'Alice',
    configurationId: 'base',
    invite: 'fixture',
    publishedAt: 123,
    publication: 2,
  };
  const pool: Publisher = {
    id: 'pool',
    name: 'Pool',
    folder: 'C:\\Pool',
    configurations: [
      { id: 'base', bundle },
      { id: 'second', bundle },
    ],
    members: [user, { ...user, id: 'bob' }],
  };
  return { pool: putLayer(pool, 'filter', layer), filter, layer, user };
}

it('recovers delivery status only from the recorded file states and preserves later edits', () => {
  const { user } = fixture();
  const publishing: Member = {
    ...user,
    publication: 3,
    deliveryChanged: true,
    deliveryTransition: {
      phase: 'publishing',
      before: 'old',
      digest: 'new',
      accounts: 'snapshot',
      at: 500,
    },
  };
  const completed = reconcileDelivery(publishing, 'new');
  expect(completed).toMatchObject({
    publication: 3,
    publishedDigest: 'new',
    publishedAt: 500,
    publishedAccounts: 'snapshot',
    deliveryChanged: true,
  });
  expect(completed.deliveryTransition).toBeUndefined();
  expect(reconcileDelivery(publishing, 'old')).toMatchObject({
    publication: 3,
    publishedDigest: 'old',
    publishedAt: 123,
    deliveryChanged: true,
  });
  expect(() => reconcileDelivery(publishing, 'external')).toThrow('publishing folder');
  const withdrawing: Member = {
    ...completed,
    deliveryTransition: { phase: 'withdrawing', before: 'new' },
  };
  expect(reconcileDelivery(withdrawing, null)).toMatchObject({
    withdrawn: true,
    publishedDigest: null,
    deliveryTransition: undefined,
  });
  expect(() => reconcileDelivery(withdrawing, 'external')).toThrow('publishing folder');
});

it('does not republish a withdrawn file after an interrupted replacement', async () => {
  const { pool, user } = fixture();
  const before = 'a'.repeat(64);
  const replacing: Member = {
    ...user,
    invite: createPoolInvite(),
    publishedDigest: before,
    deliveryTransition: {
      phase: 'publishing',
      before,
      digest: 'b'.repeat(64),
      accounts: '',
      at: 500,
    },
  };
  const native = vi.mocked(invoke).mockReset().mockResolvedValue(null);
  await expect(recoverDelivery(pool, replacing)).rejects.toThrow('publishing folder');
  await expect(recoverDelivery(pool, replacing, 'change')).rejects.toThrow('publishing folder');
  const checked = await recoverDelivery(pool, replacing, 'check');
  expect(checked.withdrawn).toBe(true);
  expect(deliveryPending(checked, [])).toBe(false);
  expect(native.mock.calls.some(([method]) => method === 'pool_publish')).toBe(false);
});

it('requires an authenticated check before replacing a newer delivery from another publisher', async () => {
  const { pool, user } = fixture();
  const old = {
    ...user,
    invite: createPoolInvite(),
    publication: 6,
    publishedDigest: 'a'.repeat(64),
  };
  const digest = 'b'.repeat(64);
  pool.members = [old];
  const native = vi.mocked(invoke).mockReset();
  const save = vi.fn<(value: Publisher) => Promise<void>>().mockResolvedValue(undefined);
  const publish = { kind: 'publish' as const, servers: [] };
  for (const action of [publish, { kind: 'withdraw' as const }, { kind: 'rotate' as const }]) {
    native.mockResolvedValueOnce(digest).mockResolvedValueOnce(9);
    const blocked = await changeDeliveries(pool, pool.members, action, save);
    expect(blocked.completed).toBe(0);
    expect(String(blocked.failures[0].reason)).toContain('Check delivery');
  }
  native.mockResolvedValueOnce(digest).mockRejectedValueOnce(new Error('Wrong access key'));
  expect((await changeDeliveries(pool, pool.members, { kind: 'recover' }, save)).completed).toBe(0);
  expect(save).not.toHaveBeenCalled();
  expect(native.mock.calls.some(([method]) => method === 'pool_publish')).toBe(false);

  native.mockResolvedValueOnce(digest).mockResolvedValueOnce(9);
  const checked = await changeDeliveries(pool, pool.members, { kind: 'recover' }, save);
  expect(checked.pool.members[0]).toMatchObject({
    publication: 9,
    publishedDigest: digest,
    deliveryChanged: true,
  });
  native.mockResolvedValueOnce(digest).mockResolvedValueOnce(undefined);
  const next = await changeDeliveries(checked.pool, pool.members, publish, save);
  expect(native).toHaveBeenLastCalledWith(
    'pool_publish',
    expect.objectContaining({ expected: digest }),
  );
  expect(next.pool.members[0]).toMatchObject({
    publication: 10,
    publishedDigest: expect.stringMatching(/^[a-f0-9]{64}$/),
  });
  expect(next.pool.members[0].publishedDigest).not.toBe(digest);

  // A legacy workspace has no digest, but its version must still be checked.
  native.mockResolvedValueOnce(digest).mockResolvedValueOnce(9);
  await expect(
    recoverDelivery(pool, { ...old, publishedDigest: undefined }, 'change'),
  ).rejects.toThrow(/Check delivery/);
  native.mockResolvedValueOnce(digest).mockResolvedValueOnce(6);
  await expect(
    recoverDelivery(pool, { ...old, publishedDigest: undefined }, 'change'),
  ).resolves.toMatchObject({ publication: 6, publishedDigest: digest });
  native.mockResolvedValueOnce(null);
  await expect(
    recoverDelivery(pool, { ...old, publishedDigest: undefined }, 'change'),
  ).rejects.toThrow(/missing/);
  native.mockResolvedValueOnce(null);
  await expect(
    recoverDelivery(pool, { ...old, publishedDigest: undefined }, 'check'),
  ).resolves.toMatchObject({
    publication: 6,
    publishedDigest: null,
    publishedAt: undefined,
    withdrawn: true,
  });
  native.mockReset();
});

it('journals a publication batch before writing and retains only the conflicted intent', async () => {
  const { pool } = fixture();
  const previous = 'a'.repeat(64);
  pool.members = pool.members.map((member) => ({
    ...member,
    publishedDigest: previous,
    invite: createPoolInvite(),
  }));
  const native = vi.mocked(invoke).mockReset();
  const checkpoints: Publisher[] = [];
  const writes: number[] = [];
  native
    .mockResolvedValueOnce(previous)
    .mockResolvedValueOnce(previous)
    .mockImplementationOnce(async () => {
      writes.push(checkpoints.length);
      throw new Error('Concurrent change');
    })
    .mockImplementationOnce(async () => {
      writes.push(checkpoints.length);
      return undefined;
    });
  const result = await changeDeliveries(
    pool,
    pool.members,
    { kind: 'publish', servers: [] },
    async (next) => {
      checkpoints.push(next);
    },
  );
  expect(writes).toEqual([1, 1]);
  expect(checkpoints).toHaveLength(2);
  const [alice, bob] = checkpoints[0].members;
  expect([alice, bob].map((m) => m.deliveryTransition?.phase)).toEqual([
    'publishing',
    'publishing',
  ]);
  expect(result.failures.map((f) => f.member.id)).toEqual([alice.id]);
  expect(checkpoints[1].members[0]).toEqual(alice);
  expect(checkpoints[1].members[1]).toMatchObject({
    invite: bob.invite,
    publication: 3,
    deliveryTransition: undefined,
    deliveryChanged: false,
  });

  native.mockReset().mockResolvedValue(previous);
  await expect(
    changeDeliveries(pool, pool.members, { kind: 'withdraw' }, async () => {
      throw new Error('Vault unavailable');
    }),
  ).rejects.toThrow('Vault unavailable');
  expect(native.mock.calls.some(([method]) => method === 'pool_publish')).toBe(false);
  native.mockReset();
});

it('keeps a user withdrawn when recovery finishes a pending invitation rotation', async () => {
  const { pool, user } = fixture();
  const invite = createPoolInvite();
  const rotating: Member = {
    ...user,
    invite: createPoolInvite(),
    deliveryTransition: { phase: 'rotating', before: 'previous', invite },
  };
  pool.members = [rotating];
  const native = vi.mocked(invoke).mockReset().mockResolvedValue(null);
  const checkpoints: Publisher[] = [];
  const result = await changeDeliveries(pool, [rotating], { kind: 'withdraw' }, async (next) => {
    checkpoints.push(next);
  });
  expect(result.failures).toEqual([]);
  const saved = checkpoints.at(-1)!.members[0];
  expect(saved.invite).toBe(invite);
  expect(saved.withdrawn).toBe(true);
  expect(deliveryPending(saved, [])).toBe(false);
  expect(native.mock.calls.some(([method]) => method === 'pool_publish')).toBe(false);
  native.mockReset();
});

it('resumes rotation on either side of withdrawal using the same new invitation', async () => {
  const { pool, user } = fixture();
  const recipient = 'a'.repeat(32);
  const invite = `wp1.${'b'.repeat(32)}.${'c'.repeat(64)}`;
  const rotating: Member = {
    ...user,
    invite: `wp1.${recipient}.${'d'.repeat(64)}`,
    deliveryTransition: { phase: 'rotating', before: 'old-digest', invite },
  };
  const native = vi.mocked(invoke);
  native.mockResolvedValueOnce('old-digest').mockResolvedValueOnce(undefined);
  const before = await recoverDelivery(pool, rotating);
  expect(native).toHaveBeenLastCalledWith('pool_publish', {
    folder: pool.folder,
    recipient,
    text: null,
    expected: 'old-digest',
  });
  native.mockResolvedValueOnce(null);
  const after = await recoverDelivery(pool, rotating);
  expect(after).toEqual(before);
  expect(after).toMatchObject({ invite, withdrawn: false, publishedAt: undefined });
  expect(deliveryPending(after, [])).toBe(true);
  native.mockResolvedValueOnce('different-file');
  await expect(recoverDelivery(pool, rotating)).rejects.toThrow('publishing folder');
  expect(native.mock.calls.filter(([method]) => method === 'pool_publish')).toHaveLength(1);
});

it('keeps the last delivery when bulk assigning, detaching and replacing layers', () => {
  const { pool, filter } = fixture();
  const assigned = setLayerUsers(pool, 'filter', new Map([['alice', filter.id]]));
  expect(assigned.members[0]).toMatchObject({
    publishedAt: 123,
    deliveryChanged: true,
    assignments: [{ id: 'filter', target: filter.id }],
  });
  expect(assigned.members[1]).toBe(pool.members[1]);
  const replacement = removeLayer(assigned, 'base', 'second');
  expect(replacement.members[0]).toMatchObject({
    configurationId: 'second',
    assignments: [{ id: 'filter', target: filter.id }],
  });
  const removed = removeLayer(replacement, 'filter');
  expect(removed.members[0]).toMatchObject({ publishedAt: 123, assignments: [] });
  const unassigned = removeLayer(removed, 'second').members[0];
  expect(unassigned.configurationId).toBe('');
  expect(deliveryPending(unassigned, [])).toBe(true);
  expect(mayHaveDelivery(unassigned)).toBe(true);
  expect(deliveryPending({ ...unassigned, withdrawn: true }, [])).toBe(false);
  expect(mayHaveDelivery({ ...unassigned, withdrawn: true })).toBe(false);
  expect(reserveDelivery(unassigned).publishedAt).toBe(123);
  const resumed = reserveDelivery({ ...unassigned, withdrawn: true });
  expect(resumed).toMatchObject({ publication: 3, publishedAt: 123, withdrawn: true });
  expect(mayHaveDelivery(resumed)).toBe(false);
  expect(deliveryPending(resumed, [])).toBe(false);
});

it('rejects malformed saved layer files before they can replace a layer', () => {
  const { pool, layer } = fixture();
  const graph = getLayer(pool, 'base')!;
  expect(parseTransfer(JSON.stringify(graph))).toEqual(graph);
  if (graph.kind !== 'graph') throw new Error('Unexpected fixture');
  expect(() =>
    parseTransfer(
      JSON.stringify({ ...graph, bundle: { ...graph.bundle, routes: { data: 'missing' } } }),
    ),
  ).toThrow('valid entry path');
  expect(() =>
    parseTransfer(
      JSON.stringify({
        ...layer,
        filter: { ...layer.filter, table: { ...layer.filter.table, defaultOutput: 'missing' } },
      }),
    ),
  ).toThrow('existing default output');
});
