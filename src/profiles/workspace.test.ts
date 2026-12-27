import { describe, expect, it } from 'vitest';
import { makeNode } from '../graph/catalog';
import { factoryDefaults } from '../graph/defaults';
import { parseGraph, serializeGraph, updateGraphNode } from '../graph/model';
import { createPolicyExample } from '../graph/policyExample';
import { importProfiles, mergeImport, parseStash, serializeStash, type Stash } from './import';
import {
  defaultGroup,
  findStashEntry,
  putStashEntry,
  lockStashEntry,
  stashRows,
} from './stashModel';
import { rebaseGraphDraft, syncGraphEdits, syncStashEdits } from './workspace';
import { applyStashedProfile } from './graph';
import type { GraphState } from '../graph/types';
const empty = (): Stash => ({
  format: 'wayrill.stash',
  version: 3,
  groups: [defaultGroup()],
});
function setup() {
  const node = makeNode('socks-outbound', { x: 30, y: 40 }, 'first');
  Object.assign(node.data.settings, {
    address: 'old.example.net',
    port: 1080,
    tag: 'local-a',
  });
  const before: GraphState = {
    name: 'Shared',
    nodes: [],
    edges: [],
    defaults: factoryDefaults(),
  };
  return syncGraphEdits(before, { ...before, nodes: [node] }, empty());
}
it('keeps an inline credential edit separate from a simultaneous provider change', () => {
  const { graph: start, stash } = setup();
  const original = start.nodes[0].data.stashLink!;
  const graph = applyStashedProfile(
    start,
    findStashEntry(stash, original)!,
    { x: 600, y: 80 },
    undefined,
    original,
  );
  const draft = structuredClone(graph);
  draft.nodes[0].data.label = 'x'.repeat(114) + '🚀'.repeat(7);
  Object.assign(draft.nodes[0].data.settings, {
    auth: 'password',
    username: 'alice',
    password: 'local',
  });
  const refreshed = structuredClone(graph);
  refreshed.nodes[0].data.settings.address = 'new.example.net';
  const latest = syncGraphEdits(graph, refreshed, stash);
  const saved = syncGraphEdits(
    latest.graph,
    rebaseGraphDraft(graph, syncGraphEdits(graph, draft, stash).graph, latest.graph),
    latest.stash,
  );
  const fork = saved.graph.nodes[0].data.stashLink!;
  const restored = parseGraph(serializeGraph(saved.graph));
  expect(restored.nodes[0].data.label).toBe('x'.repeat(114) + ' (local edit)');
  expect(fork).not.toEqual(original);
  expect(saved.graph.nodes[1].data.stashLink).toEqual(fork);
  expect(saved.stash.groups[0].entries).toHaveLength(2);
  expect(findStashEntry(saved.stash, original)).toEqual(findStashEntry(latest.stash, original));
  expect(findStashEntry(saved.stash, fork)?.profile?.settings).toMatchObject({
    address: 'old.example.net',
    password: 'local',
  });
});
describe('Shared outbound definitions', () => {
  it('shares edits across copies while preserving tags, positions, selection and incoming wires', () => {
    let { graph, stash } = setup();
    const entry = stash.groups[0].entries[0],
      link = graph.nodes[0].data.stashLink!;
    graph = applyStashedProfile(graph, entry, { x: 600, y: 80 }, undefined, link);
    const copy = graph.nodes[1];
    graph.nodes.push(makeNode('proxy-inbound', { x: 0, y: 80 }, 'external'));
    graph.edges = [
      {
        id: 'wire',
        source: 'external',
        sourceHandle: 'data',
        target: copy.id,
        targetHandle: 'in',
      },
    ];
    const tag = copy.data.settings.tag,
      position = copy.position;
    const edited = updateGraphNode(graph, 'first', {
      label: 'Friendly 🧭',
      settings: { ...graph.nodes[0].data.settings, address: 'new.example.net' },
    });
    const next = syncGraphEdits(graph, edited, stash);
    stash = next.stash;
    expect(findStashEntry(stash, link)?.profile?.settings.address).toBe('new.example.net');
    expect(next.graph.nodes[1]).toMatchObject({
      position,
      selected: true,
      data: {
        label: 'Friendly 🧭',
        settings: { address: 'new.example.net', tag },
      },
    });
    expect(next.graph.edges).toEqual(graph.edges);
  });
  it('saves groups and chains as manual entries with portable candidate and hop definitions', () => {
    const graph = createPolicyExample();
    const chain = makeNode('proxy-chain', { x: 0, y: 0 }, 'chain');
    chain.data.settings.steps = JSON.stringify({
      version: 1,
      steps: [
        { id: 'one', outbound: { type: 'node', nodeId: 'test-first' } },
        { id: 'two', outbound: { type: 'node', nodeId: 'test-group' } },
      ],
    });
    // Canvas order can put a chain ahead of every member it refers to.
    graph.nodes.unshift(chain);
    const saved = syncGraphEdits({ ...graph, nodes: [] }, graph, empty());
    for (const kind of ['policy-group', 'proxy-chain'] as const) {
      const entry = stashRows(saved.stash, kind)[0].entry;
      expect(entry.manual).toBe(true);
      expect(entry.profile?.kind).toBe(kind);
    }
    const steps = stashRows(saved.stash, 'proxy-chain')[0].entry.profile!.settings.steps;
    const links = new Map(saved.graph.nodes.map((node) => [node.id, node.data.stashLink]));
    expect(JSON.parse(String(steps))).toMatchObject({
      steps: [
        { outbound: { source: links.get('test-first') } },
        { outbound: { source: links.get('test-group') } },
      ],
    });
    expect(parseStash(serializeStash(saved.stash))).toEqual(saved.stash);

    const local = structuredClone(saved.graph);
    const first = local.nodes.find((n) => n.id === 'test-first')!;
    first.data.settings.tag = 'instance-only';
    expect(syncGraphEdits(saved.graph, local, saved.stash).stash).toBe(saved.stash);
    first.data.settings.redirect = '127.0.0.1:19501';
    const rotated = syncGraphEdits(saved.graph, local, saved.stash);
    // Simulate shutdown between the definition write and the workspace write.
    const reopened = syncStashEdits(
      parseGraph(serializeGraph(saved.graph)),
      undefined,
      parseStash(serializeStash(rotated.stash)),
    );
    expect(reopened.nodes.find((n) => n.id === 'test-first')!.data.settings.redirect).toBe(
      '127.0.0.1:19501',
    );
    expect(reopened.nodes.find((n) => n.id === 'chain')!.data.settings.steps).toEqual(
      chain.data.settings.steps,
    );
    expect(stashRows(rotated.stash, 'proxy-chain')[0].entry.profile!.settings.steps).toContain(
      '127.0.0.1:19501',
    );
    expect(() => syncGraphEdits(saved.graph, local, rotated.stash, false, saved.stash)).toThrow(
      /changed while editing/,
    );
  });
  it('rejects stale library editor saves and does not mutate the prior snapshot', () => {
    const { stash, graph } = setup(),
      link = graph.nodes[0].data.stashLink!,
      entry = findStashEntry(stash, link)!;
    const changed = putStashEntry(
      stash,
      {
        ...entry,
        draft: { ...entry.draft!, settings: { ...entry.draft!.settings, port: 2080 } },
      },
      link,
    );
    expect(() => putStashEntry(changed, { ...entry, name: 'Stale' }, link, entry)).toThrow(
      /changed while editing/,
    );
    expect(findStashEntry(stash, link)).toBe(entry);
    expect(findStashEntry(changed, link)?.draft?.settings.port).toBe(2080);
  });
});
describe('Subscription locks', () => {
  const subscription = () => {
    const group = importProfiles(
      'socks://old.example.net:1080#Source\nsocks://gone.example.net:1080#Gone',
    ).groups[0];
    group.url = 'https://public.example.net/sub';
    return { format: 'wayrill.stash', version: 3, groups: [group] } as Stash;
  };
  it('preserves edited locked and omitted locked entries; an unlock allows a subsequent changed URL value', () => {
    let stash = subscription();
    const group = stash.groups[0],
      first = group.entries[0],
      second = group.entries[1];
    const link = { groupId: group.id, entryId: first.id };
    stash = putStashEntry(
      stash,
      {
        ...first,
        name: 'My name',
        profile: {
          ...first.profile!,
          settings: { ...first.profile!.settings, address: 'mine.example.net' },
        },
      },
      link,
    );
    stash = lockStashEntry(stash, link);
    stash = lockStashEntry(stash, { groupId: group.id, entryId: second.id });
    const result = importProfiles('socks://new.example.net:2080#Source');
    const updated = mergeImport(stash, result, group.id);
    expect(updated.groups[0].entries).toHaveLength(3);
    expect(updated.groups[0].entries.find((entry) => entry.id === first.id)).toBe(
      findStashEntry(stash, link),
    );
    expect(updated.groups[0].entries.some((entry) => entry.sourceCopyOf === first.id)).toBe(true);
    const unlocked = lockStashEntry(updated, link),
      refreshed = mergeImport(unlocked, result, group.id);
    expect(refreshed.groups[0].entries.find((entry) => entry.id === first.id)).toMatchObject({
      id: first.id,
      name: 'Source',
      profile: { settings: { address: 'new.example.net', port: 2080 } },
    });
  });
  it('refreshes linked graph nodes without altering locked nodes or deleting omitted working graph copies', () => {
    let stash = subscription();
    const group = stash.groups[0],
      locked = group.entries[0],
      link = { groupId: group.id, entryId: locked.id };
    let graph = applyStashedProfile(
      { name: 'Sub', nodes: [], edges: [], defaults: factoryDefaults() },
      locked,
      { x: 0, y: 0 },
      undefined,
      link,
    );
    stash = lockStashEntry(stash, link);
    const next = mergeImport(
      stash,
      importProfiles('socks://new.example.net:1080#Source'),
      group.id,
    );
    const updated = syncStashEdits(graph, stash, next);
    expect(updated.nodes[0].data.settings.address).toBe('old.example.net');
    const after = mergeImport(
      lockStashEntry(next, link),
      importProfiles('socks://new.example.net:1080#Source'),
      group.id,
    );
    graph = syncStashEdits(updated, next, after);
    expect(graph.nodes[0].data.settings.address).toBe('new.example.net');
  });
});
