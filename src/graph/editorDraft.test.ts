import { expect, it } from 'vitest';
import { makeNode } from './catalog';
import { commitEditorDraft } from './editorDraft';
import { editGraphNode } from './nodeEditing';
import { factoryDefaults, resolveGraph } from './defaults';
import type { GraphState } from './types';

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
