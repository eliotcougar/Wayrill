import { expect, it } from 'vitest';
import { readRuleTable, tableSettings } from './rules';
import { parseGraph, serializeGraph } from './model';
import { makeNode } from './catalog';
import { commitEditorDraft } from './editorDraft';
import { editGraphNode } from './nodeEditing';
import { factoryDefaults, resolveGraph } from './defaults';
import type { GraphState } from './types';

function routingFixture() {
  const filter = makeNode('routing-filter', { x: 0, y: 0 }, 'filter');
  filter.data.settings = tableSettings(
    {
      outputs: [
        { id: 'one', name: 'One' },
        { id: 'two', name: 'Two' },
      ],
      defaultOutput: 'two',
      rules: ['a', 'b'].map((id) => ({
        id,
        output: 'one',
        enabled: true,
        name: id,
        matchAll: false,
        conditions: { domain: id + '.test' },
      })),
    },
    filter.data.settings,
  );
  return { ...fixture(), nodes: [filter] };
}

it('merges separate routing rows and preserves changes to output order and layout', () => {
  const before = routingFixture();
  const draft = structuredClone(before),
    latest = structuredClone(before);
  const change = (graph: GraphState, index: number, name: string) => {
    const node = graph.nodes[0],
      table = readRuleTable(node.data.settings);
    table.rules[index].name = name;
    if (index === 0) table.outputs.reverse();
    node.data.settings = tableSettings(table, node.data.settings);
  };
  change(draft, 0, 'First');
  change(latest, 1, 'Second');
  latest.nodes[0].position.x = 137;
  const next = parseGraph(serializeGraph(commitEditorDraft(before, draft, latest)));
  const saved = readRuleTable(next.nodes[0].data.settings);
  expect(saved.rules.map((row) => row.name)).toEqual(['First', 'Second']);
  expect(saved.outputs.map((row) => row.id)).toEqual(['two', 'one']);
  expect(next.nodes[0].position.x).toBe(137);
  change(latest, 0, 'Competing edit');
  expect(() => commitEditorDraft(before, draft, latest)).toThrow(/changed while/);
});

it('never combines a refreshed match with a different destination chosen for the original rule', () => {
  const before = routingFixture();
  const edit = (output: string, domain: string) => {
    const graph = structuredClone(before);
    const { data } = graph.nodes[0];
    const table = readRuleTable(data.settings);
    table.rules[0].output = output;
    table.rules[0].conditions.domain = domain;
    data.settings = tableSettings(table, data.settings);
    return graph;
  };
  const draft = edit('two', 'a.test');
  const latest = edit('one', 'private.test');
  expect(() => commitEditorDraft(before, draft, latest)).toThrow(/changed while/);
});

const fixture = (): GraphState => ({
  name: 'Editor',
  nodes: [makeNode('socks-outbound', { x: 0, y: 0 }, 'outbound')],
  edges: [],
  defaults: factoryDefaults(),
});

it('preserves refreshed credentials when a modal only edits its name', () => {
  const before = fixture();
  const draft = editGraphNode(before, 'outbound', { label: 'My server' });
  const latest = editGraphNode(before, 'outbound', {
    settings: { ...before.nodes[0].data.settings, address: 'updated.example', password: 'new' },
  });
  const saved = commitEditorDraft(before, draft, latest);
  expect(saved.nodes[0].data).toMatchObject({
    label: 'My server',
    settings: { address: 'updated.example', password: 'new' },
  });
  expect(latest.nodes[0].data.label).toBe(before.nodes[0].data.label);
});

it('merges inherited defaults with independently refreshed credentials', () => {
  const before = resolveGraph(fixture());
  const draft = structuredClone(before);
  draft.defaults!.settings.muxConcurrency = 17;
  const latest = structuredClone(before);
  latest.nodes[0].data.settings.password = 'rotated';
  const next = commitEditorDraft(before, resolveGraph(draft), latest);
  expect(next.nodes[0].data.settings).toMatchObject({ muxConcurrency: 17, password: 'rotated' });
});

it('rejects a true same-field conflict without changing either draft or current graph', () => {
  const before = fixture();
  const draft = editGraphNode(before, 'outbound', {
    settings: { ...before.nodes[0].data.settings, address: 'mine.example' },
  });
  const latest = editGraphNode(before, 'outbound', {
    settings: { ...before.nodes[0].data.settings, address: 'provider.example' },
  });
  expect(() => commitEditorDraft(before, draft, latest)).toThrow(
    /changed while this editor was open/i,
  );
  expect(draft.nodes[0].data.settings.address).toBe('mine.example');
  expect(latest.nodes[0].data.settings.address).toBe('provider.example');
});

it('does not attach edited credentials to a refreshed server in an open outbound editor', () => {
  const before = fixture();
  const settings = before.nodes[0].data.settings;
  const draft = editGraphNode(before, 'outbound', { settings: { ...settings, password: 'new' } });
  const latest = editGraphNode(before, 'outbound', {
    settings: { ...settings, address: 'new.example' },
  });
  expect(() => commitEditorDraft(before, draft, latest)).toThrow(
    /changed while this editor was open/i,
  );
});
