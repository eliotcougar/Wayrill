// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { beforeEach, afterEach, expect, it, vi } from 'vitest';
import RuleTableEditor from './RuleTableEditor';
import { makeNode } from '../graph/catalog';
import { createDnsExample } from '../graph/example';
import { readRuleTable, tableSettings } from '../graph/rules';
import { updateGraphNode } from '../graph/model';
import fixture from '../graph/fixtures/v2rayN-lab-routing.json';
const download = vi.hoisted(() => vi.fn());
vi.mock('../routingDownload', () => ({ downloadRoutingRules: download }));
let root: Root, host: HTMLDivElement;
beforeEach(() => {
  (globalThis as unknown as { IS_REACT_ACT_ENVIRONMENT: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  HTMLDialogElement.prototype.showModal = function () {
    this.open = true;
  };
  host = document.createElement('div');
  document.body.append(host);
  root = createRoot(host);
  download.mockReset();
});
afterEach(async () => {
  await act(() => root.unmount());
  host.remove();
});
const button = (name: string) =>
  [...host.querySelectorAll<HTMLButtonElement>('button')].find(
    (b) => b.textContent.trim() === name,
  )!;
async function file(value: string | Promise<ArrayBuffer>) {
  const input = host.querySelector<HTMLInputElement>('[aria-label="Routing file"]')!;
  Object.defineProperty(input, 'files', {
    configurable: true,
    value: [
      {
        size: 1024,
        name: 'routing.json',
        arrayBuffer: () =>
          typeof value === 'string'
            ? Promise.resolve(new TextEncoder().encode(value).buffer)
            : value,
      },
    ],
  });
  await act(async () => {
    input.dispatchEvent(new Event('change', { bubbles: true }));
    await Promise.resolve();
  });
}
async function editor(graph = createDnsExample(), tab = 'Import') {
  const node = graph.nodes.find((n) => n.data.kind === 'routing-filter')!,
    apply = vi.fn();
  await act(() =>
    root.render(<RuleTableEditor node={node} graph={graph} onApply={apply} onClose={vi.fn()} />),
  );
  await act(() => button(tab).click());
  return { graph, node, apply };
}
it.each(['preset', 'file', 'proxy chain'])(
  'maps a %s import to the intended proxy connection',
  async (source) => {
    const graph = createDnsExample();
    const filter = graph.nodes.find((n) => n.id === 'routes')!;
    const table = readRuleTable(filter.data.settings);
    table.outputs.push({ id: 'intended', name: source === 'preset' ? 'Proxy' : 'Office' });
    Object.assign(filter.data.settings, tableSettings(table));
    const proxy = makeNode(
      source === 'proxy chain' ? 'proxy-chain' : 'vless-outbound',
      { x: 0, y: 0 },
      'office',
    );
    if (source === 'file') proxy.data.settings.tag = 'proxy';
    if (source === 'proxy chain')
      graph.edges = graph.edges.filter((edge) => edge.id !== 'routes-preferred');
    graph.nodes.push(proxy);
    graph.edges.push({
      id: 'routes-office',
      source: filter.id,
      sourceHandle: 'intended',
      target: proxy.id,
      targetHandle: 'in',
    });
    const { apply } = await editor(graph, source === 'preset' ? 'Presets' : 'Import');
    if (source !== 'preset') {
      await file(JSON.stringify([{ domain: ['full:office.example'], outboundTag: 'proxy' }]));
    }
    await act(() => button(source === 'preset' ? 'Import preset' : 'Import rules').click());
    await act(() => button('Apply changes').click());
    const imported = readRuleTable(apply.mock.calls[0][1].settings);
    expect(imported.rules.some((rule) => rule.output === 'intended')).toBe(true);
    expect(imported.rules.some((rule) => rule.output === 'preferred')).toBe(false);
  },
);
it('requires a choice for competing label and tag matches, and remembers it on refresh', async () => {
  const graph = createDnsExample();
  const filter = graph.nodes.find((n) => n.id === 'routes')!;
  const table = readRuleTable(filter.data.settings);
  table.outputs.find((o) => o.id === 'blocked')!.name = 'Proxy';
  filter.data.settings = tableSettings(table, filter.data.settings);
  graph.nodes.find((n) => n.id === 'preferred')!.data.settings.tag = 'proxy';
  const { apply } = await editor(graph);
  const input = JSON.stringify([{ id: 'test', domain: ['test.example'], outboundTag: 'proxy' }]);
  const selection = () =>
    host.querySelector<HTMLSelectElement>('[aria-label="Imported output: proxy"]')!;
  const choose = async (id: string) =>
    act(() => {
      const select = selection();
      select.value = id;
      select.dispatchEvent(new Event('change', { bubbles: true }));
    });
  await file(input);
  expect(selection().value).toBe('');
  expect(button('Import rules').disabled).toBe(true);
  await choose('preferred');
  await act(() => button('Import rules').click());
  await act(() => button('Import').click());
  await act(() => button('Update from source').click());
  await file(input);
  expect(selection().value).toBe('preferred');
  await choose('blocked');
  await act(() => button('Update rules').click());
  await act(() => button('Apply changes').click());
  const saved = readRuleTable(apply.mock.calls[0][1].settings);
  expect(saved.rules[0].output).toBe('blocked');
  expect(saved.source?.bindings['outbound:proxy']).toBe('blocked');
});

it('stages an imported block rule and preserves existing connections on apply', async () => {
  const { graph, node, apply } = await editor(),
    original = structuredClone(graph);
  await file(JSON.stringify([{ domain: ['full:blocked.example'], outboundTag: 'block' }]));
  expect(host.querySelector('[aria-label="Imported rule preview"]')).not.toBeNull();
  await act(() => button('Import rules').click());
  expect(graph).toEqual(original);
  expect(apply).not.toHaveBeenCalled();
  expect(button('Apply changes').disabled).toBe(false);
  await act(() => button('Apply changes').click());
  const next = updateGraphNode(graph, node.id, apply.mock.calls[0][1]);
  expect(next.edges).toEqual(original.edges);
  const table = readRuleTable(next.nodes.find((n) => n.id === node.id)!.data.settings);
  expect(table.rules).toContainEqual(
    expect.objectContaining({
      output: 'blocked',
      conditions: expect.objectContaining({ domain: 'full:blocked.example' }),
    }),
  );
  expect(table.defaultOutput).toBe('default');
});
it('ignores an older file read after a newer selection completes', async () => {
  await editor();
  let resolve!: (v: ArrayBuffer) => void;
  await file(
    new Promise((r) => {
      resolve = r;
    }),
  );
  await file(JSON.stringify(fixture));
  await act(async () =>
    resolve(
      new TextEncoder().encode('[{"domain":["stale.example"],"outboundTag":"proxy"}]').buffer,
    ),
  );
  expect(host.querySelector('h3')?.textContent).toContain('12 source rules');
  expect(host.textContent).not.toContain('stale.example');
});

it('keeps a file source through save/reopen and merges a manual update with local domain entries', async () => {
  const { graph, node, apply } = await editor();
  const source = (domain: string[]) =>
    JSON.stringify([{ id: 'web', remarks: 'Web', domain, outboundTag: 'proxy' }]);
  await file(source(['domain:source.example']));
  await act(() => button('Import rules').click());
  const domains = host.querySelector<HTMLTextAreaElement>(
    '[data-diagnostic-field="domain"] textarea',
  )!;
  await act(() => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
      domains,
      'domain:source.example\ndomain:local.example',
    );
    domains.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await act(() => button('Apply changes').click());
  const next = updateGraphNode(graph, node.id, apply.mock.calls[0][1]);
  await act(() =>
    root.render(
      <RuleTableEditor
        key="reopen"
        node={next.nodes.find((n) => n.id === node.id)!}
        graph={next}
        onApply={apply}
        onClose={vi.fn()}
      />,
    ),
  );
  await act(() => button('Import').click());
  expect(host.querySelector('[aria-label="Current rule source"]')?.textContent).toContain(
    'routing.json',
  );
  await act(() => button('Update from source').click());
  await file(source(['domain:new.example', 'domain:local.example', 'domain:local.example']));
  await act(() => button('Update rules').click());
  expect(
    host.querySelector<HTMLTextAreaElement>('[data-diagnostic-field="domain"] textarea')!.value,
  ).toBe('domain:new.example\ndomain:local.example');
  await act(() => button('Apply changes').click());
  const updated = updateGraphNode(next, node.id, apply.mock.calls[1][1]);
  expect(updated.edges).toEqual(graph.edges);
  expect(
    readRuleTable(updated.nodes.find((n) => n.id === node.id)!.data.settings).rules[0].source?.edits
      .domain?.added,
  ).toEqual(['domain:local.example']);
});

it('reuses saved URL download options on Update and allows detaching without discarding rules', async () => {
  const { graph, node, apply } = await editor();
  const input = host.querySelector<HTMLInputElement>('[aria-label="Routing URL"]')!;
  await act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(
      input,
      'https://example.net/rules',
    );
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  download.mockResolvedValue(
    JSON.stringify([{ id: 'web', domain: ['one.example'], outboundTag: 'proxy' }]),
  );
  await act(async () => button('Load URL').click());
  await act(() => button('Import rules').click());
  await act(() => button('Import').click());
  download.mockResolvedValue(
    JSON.stringify([{ id: 'web', domain: ['two.example'], outboundTag: 'proxy' }]),
  );
  await act(async () => button('Update from source').click());
  expect(download.mock.lastCall?.slice(0, 3)).toEqual(['https://example.net/rules', false, false]);
  await act(() => button('Update rules').click());
  await act(() => button('Import').click());
  await act(() => button('Detach source').click());
  await act(() => button('Apply changes').click());
  const next = updateGraphNode(graph, node.id, apply.mock.calls[0][1]);
  const table = readRuleTable(next.nodes.find((n) => n.id === node.id)!.data.settings);
  expect(table.source).toBeUndefined();
  expect(table.rules[0].source).toBeUndefined();
  expect(table.rules[0].conditions.domain).toBe('two.example');
});
